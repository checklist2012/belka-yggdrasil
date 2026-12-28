'use strict';

const BelkaMedia = (() => {
    const MIC = 0;
    const CAMERA = 1;
    const SCREEN = 2;
    const SCREEN_AUDIO = 3;
    const RATE = 24000;
    const MAX_PAYLOAD = 55 * 1024;
    const sources = new Map();
    let context = null;
    let worklet = null;
    let socket = null;
    let reconnect = null;
    let room = null;
    let ticket = null;
    let ready = false;
    let keys = null;
    let error = '';
    let mediaPeers = null;

    // Браузер без AudioWorklet/captureStream (старый Safari) не тянет
    // websocket-медиа: тогда интерфейс откатывается на WebRTC-путь.
    const mediaSupported = () => typeof window.AudioWorkletNode === 'function'
        && typeof (window.AudioContext || window.webkitAudioContext) === 'function';
    // Умный выбор транспорта: серверная настройка webrtc — только для клиентов,
    // которые WebRTC тянут; у кого его нет, остаётся websocket-релей.
    const webrtcCapable = () => typeof RTCPeerConnection !== 'undefined'
        && !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia);
    const enabled = () => {
        // При включённом WebRTC релей всё равно нужен: через него Android
        // (где нативного WebRTC нет) слышит звук ПК. Мост включается сервером.
        if (rtcConfig.bridgeWebRtcToWs) return mediaSupported();
        if (rtcConfig.mediaTransport === 'webrtc') return !webrtcCapable() && mediaSupported();
        return mediaSupported();
    };

    function resume() {
        const AudioContextCtor = window.AudioContext || window.webkitAudioContext;
        if (!AudioContextCtor) return;
        if (!context) {
            context = new AudioContextCtor({ latencyHint: 'balanced' });
            context.onstatechange = renderVoiceUi;
        }
        context.resume().catch(() => {});
    }

    function status() {
        if (error) return error;
        if (!ready || [...peerConnections.values()].some((peer) => peer.media && !peer.media.key)) {
            return 'Подключаем звук и видео…';
        }
        if (context?.state === 'suspended') return 'Нажмите «Включить звук звонка»';
        return '';
    }

    function stop(suspend = true) {
        clearTimeout(reconnect);
        const previous = socket;
        socket = null;
        previous?.close();
        ready = false;
        room = ticket = keys = null;
        mediaPeers = null;
        error = '';
        for (const source of sources.values()) source.stop();
        sources.clear();
        // На реконнекте не проигрываем кадры, пришедшие до смены тикета.
        for (const peer of peerConnections.values()) peer.media?.queues?.clear();
        if (suspend) context?.suspend().catch(() => {});
    }

    function join(id, mediaTicket) {
        if (room === id && ticket === mediaTicket && socket) return;
        stop(false);
        room = id;
        ticket = mediaTicket;
        resume();
        // Chrome часто держит AudioContext suspended, потому что join пришёл
        // после await на getUserMedia и жест браузера уже не засчитан: без
        // этого звук ждёт первого клика где угодно (а то и минутами).
        window.addEventListener('pointerdown', resume, { once: true });
        window.addEventListener('keydown', resume, { once: true });
        if (!context?.audioWorklet) {
            error = 'Браузер не поддерживает звук и видео Belka';
            renderVoiceUi();
            return;
        }
        worklet ??= context.audioWorklet.addModule('/voice-capture.js?v=6').catch((err) => {
            worklet = null;
            throw err;
        });
        // Preserve the peer's advertised camera/screen and watch state, but
        // discard all old media queues on a new seat/ticket.
        for (const [peerId, peer] of peerConnections) {
            closePeer(peer);
            peer.videos = {};
            addPeer(peerId, peer);
        }
        sync();
        connect();
    }

    function connect() {
        if (!ticket) return;
        if (!wsConnected) {
            // Раньше connect просто возвращался и медиа не поднималось,
            // пока сокет не закроется сам — отсюда «долго переподключается».
            clearTimeout(reconnect);
            reconnect = setTimeout(connect, 400);
            return;
        }
        const connection = new WebSocket(`${location.origin.replace(/^http/, 'ws')}/voice-media/${room}`);
        socket = connection;
        connection.binaryType = 'arraybuffer';
        connection.onopen = () => connection.send(ticket);
        connection.onmessage = ({ data }) => {
            if (socket !== connection) return;
            if (data === 'ready') {
                ready = true;
                renderVoiceUi();
            } else if (typeof data === 'string' && data.startsWith('peers:')) {
                mediaPeers = new Map(data.slice(6).split(',').filter(Boolean).map(entry => {
                    const [id, hq] = entry.split(':');
                    return [Number(id), hq === '1'];
                }).filter(([id]) => Number.isSafeInteger(id) && id > 0));
                for (const id of mediaPeers.keys()) {
                    if (!peerConnections.has(id)) connectVoicePeer(id, myId > id);
                    else if (!peerConnections.get(id).media) addPeer(id, peerConnections.get(id));
                    voicePeers.add(id);
                }
            } else if (data instanceof ArrayBuffer) {
                receive(data);
            }
        };
        connection.onclose = () => {
            if (socket !== connection) return;
            socket = null;
            ready = false;
            mediaPeers = null;
            for (const peer of peerConnections.values()) {
                for (const output of peer.media?.audio.values() || []) output.node?.port.postMessage({reset:true});
            }
            renderVoiceUi();
            reconnect = setTimeout(connect, 1200);
        };
    }

    async function peerKey(id) {
        const activeRoom = room;
        keys ??= conversationKeys(activeRoom).catch(() => null);
        let members = await keys;
        if (room !== activeRoom) throw new Error('Вызов завершён');
        if (!members?.some((member) => Number(member.user_id) === Number(id))) {
            keys = conversationKeys(activeRoom).catch(() => null);
            members = await keys;
        }
        const member = members?.find((entry) => Number(entry.user_id) === Number(id));
        if (!member || room !== activeRoom) throw new Error('Не удалось получить ключ участника звонка');
        return BelkaCrypto.pairKey(cryptoSession, member);
    }

    function addPeer(id, peer) {
        peer.media = { key: null, queues: new Map(), pending: new Set(), audioSend: new Map(), audio: new Map(), video: new Map() };
        const media = peer.media;
        const loadKey = (attempt = 0) => peerKey(id).then((key) => {
            if (peer.media !== media) return;
            media.key = key;
            error = '';
            if (peerConnections.get(id) === peer) renderVoiceUi();
        }).catch((failure) => {
            if (peerConnections.get(id) !== peer || peer.media !== media) return;
            if (attempt < 5) {
                keys = null;
                setTimeout(() => { if (peer.media === media && peerConnections.get(id) === peer) loadKey(attempt + 1); }, 800 * (attempt + 1));
                return;
            }
            error = failure.message;
            renderVoiceUi();
        });
        loadKey();
    }

    function closePeer(peer) {
        for (const output of peer.media?.audio.values() || []) {
            output.node?.port.close();
            output.node?.disconnect();
            output.destination.disconnect();
        }
        for (const output of peer.media?.video.values() || []) output.track?.stop();
        peer.audio.srcObject = peer.screenAudio.srcObject = null;
    }

    // Видео не должно душить голос: у аудио запас на отправку большой,
    // у видео — маленький, кадры при отставании лучше просто терять.
    // ВАЖНО: звук экрана (SCREEN_AUDIO) — это аудио, а не видео: раньше он
    // попадал в лимит 48 КБ вместе с кадрами демки, и пока очередь сокета
    // была занята видео, publish() молча не отправлял звук экрана — он
    // появлялся короткими всплесками при дренировании очереди.
    function bufferedLimit(kind) {
        return (kind === MIC || kind === SCREEN_AUDIO) ? 12 * 1024 : 4 * 1024;
    }

    function targets(kind) {
        if (!ready || socket?.bufferedAmount > bufferedLimit(kind)) return [];
        return [...peerConnections].filter(([id, peer]) => (!mediaPeers || mediaPeers.has(id)) && peer.media?.key
            && (kind < SCREEN || peer.watchesScreen) && ((kind === MIC || kind === SCREEN_AUDIO) || !peer.media.pending.has(kind)));
    }

    function publish(kind, bytes) {
        if (bytes.byteLength > MAX_PAYLOAD) return;
        if (kind === MIC || kind === SCREEN_AUDIO) {
            const pcm = new Int16Array(bytes);
            let peak = 0;
            for (let i = 0; i < pcm.length; i++) {
                const v = pcm[i] < 0 ? -pcm[i] : pcm[i];
                if (v > peak) peak = v;
            }
            if (kind === MIC) BelkaVoice.relayMicLevel(peak);

        }
        const compact = kind === MIC || kind === SCREEN_AUDIO;
        const full = compact ? BelkaVoiceCodec.encode(bytes, kind) : bytes;
        const connection = socket;
        const activeRoom = room;
        for (const [id, peer] of targets(kind)) {
            // Захватываем объект media: addPeer мог заменить его, пока seal летел,
            // и finally чистил pending уже нового объекта.
            const media = peer.media;
            const audio = kind === MIC || kind === SCREEN_AUDIO;
            const send = async () => {
                if (socket !== connection || !ready || connection.bufferedAmount > bufferedLimit(kind)
                    || peerConnections.get(id) !== peer || peer.media !== media
                    || (kind >= SCREEN && !peer.watchesScreen)) return;
                if (audio && !sources.get(kind)?.track.enabled) return;
                const { iv, ciphertext } = await BelkaCrypto.sealMedia(media.key, activeRoom, myId, id, kind, full);
                if (socket !== connection || !ready || connection.bufferedAmount > bufferedLimit(kind)
                    || peerConnections.get(id) !== peer || peer.media !== media
                    || (kind >= SCREEN && !peer.watchesScreen)) return;
                if (audio && !sources.get(kind)?.track.enabled) return;
                const packet = new Uint8Array(21 + ciphertext.byteLength);
                new DataView(packet.buffer).setBigInt64(0, BigInt(id));
                packet[8] = kind;
                packet.set(iv, 9);
                packet.set(new Uint8Array(ciphertext), 21);
                connection.send(packet);
            };
            if (audio) {
                let lane = media.audioSend.get(kind);
                if (!lane) {
                    lane = { tail: Promise.resolve(), count: 0 };
                    media.audioSend.set(kind, lane);
                }
                if (lane.count >= 5) continue;
                lane.count++;
                const at = performance.now();
                lane.tail = lane.tail.then(() => {
                    if (performance.now() - at < 120) return send();
                }).catch(() => {}).finally(() => lane.count--);
            } else {
                media.pending.add(kind);
                send().catch(() => {}).finally(() => media.pending.delete(kind));
            }
        }
    }

    function setSource(kind, track) {
        if (sources.get(kind)?.track === track) return;
        sources.get(kind)?.stop();
        sources.delete(kind);
        if (!track) return;
        const source = { track, stop() {} };
        sources.set(kind, source);
        if (kind === MIC || kind === SCREEN_AUDIO) {
            worklet.then(() => {
                if (sources.get(kind) !== source) return;
                const input = context.createMediaStreamSource(new MediaStream([track]));
                const node = new AudioWorkletNode(context, 'belka-capture', { numberOfOutputs: 1, outputChannelCount: [1], processorOptions: { softNoise: kind === MIC && mediaSettings.noise, normalize: kind === MIC } });
                node.port.onmessage = ({ data }) => {
                    if (sources.get(kind) !== source) return;
                    if (track.enabled) publish(kind, data);
                    // The audio clock continues when background-tab timers are throttled.
                    if (kind === MIC) {
                        sources.get(CAMERA)?.pump?.();
                        sources.get(SCREEN)?.pump?.();
                    }
                };
                const silent = context.createGain();
                silent.gain.value = 0;
                input.connect(node);
                node.connect(silent).connect(context.destination);
                source.stop = () => {
                    input.disconnect();
                    node.disconnect();
                    silent.disconnect();
                    node.port.close();
                };
            }).catch(() => {
                if (sources.get(kind) !== source) return;
                error = 'Не удалось запустить захват звука';
                renderVoiceUi();
            });
        } else {
            const video = document.createElement('video');
            video.muted = video.playsInline = true;
            video.srcObject = new MediaStream([track]);
            video.play().catch(() => {});
            const canvas = document.createElement('canvas');
            const draw = canvas.getContext('2d', { alpha: false });
            // A track processor delivers frames independently of tab rendering
            // when the browser supports it; rVFC/timer/audio-clock remain fallback.
            let latestFrame = null, reader = null;
            if (typeof MediaStreamTrackProcessor !== 'undefined') {
                try {
                    reader = new MediaStreamTrackProcessor({track}).readable.getReader();
                    const readFrames = async () => {
                        try {
                            while (sources.get(kind) === source) {
                                const {value, done} = await reader.read();
                                if (done || sources.get(kind) !== source) { value?.close(); break; }
                                latestFrame?.close();
                                latestFrame = value;
                                source.pump?.();
                            }
                        } catch (_) {}
                    };
                    readFrames();
                } catch (_) { reader = null; }
            }
            let encoding = false;
            const isScreen = kind === SCREEN;
            const maxWidth = isScreen ? 854 : 640;
            const maxHeight = isScreen ? 480 : 360;
            const frameLimit = 50 * 1024;
            // Keep moving and small-detail frames; bounded traffic, not a static-frame gate.
            const budgetRate = isScreen ? 900 * 1024 : 700 * 1024;
            let tokens = budgetRate;
            let quality = 1;
            let lastAdapt = performance.now();
            let tokensAt = performance.now();
            const pump = () => {
                if (encoding || (!latestFrame && (video.readyState < 2 || !video.videoWidth))) return;
                const budgetNow = performance.now();
                if (budgetNow - lastAdapt >= 300) {
                    const queued = socket?.bufferedAmount || 0;
                    quality = queued > 4096 ? Math.max(0.35, quality * 0.75) : Math.min(1, quality + 0.05);
                    lastAdapt = budgetNow;
                }
                if (!targets(kind).length) return;
                tokens = Math.min(budgetRate, tokens + (budgetNow - tokensAt) / 1000 * budgetRate);
                tokensAt = budgetNow;
                if (tokens < 4096) return;
                const sourceWidth = latestFrame?.displayWidth || video.videoWidth;
                const sourceHeight = latestFrame?.displayHeight || video.videoHeight;
                const scale = Math.min(1, maxWidth / sourceWidth, maxHeight / sourceHeight) * Math.max(0.65, quality);
                const width = Math.max(1, Math.round(sourceWidth * scale));
                const height = Math.max(1, Math.round(sourceHeight * scale));
                if (canvas.width !== width || canvas.height !== height) {
                    canvas.width = width;
                    canvas.height = height;
                }
                draw.drawImage(latestFrame || video, 0, 0, width, height);
                encoding = true;
                const encode = (quality) => new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', quality));
                encode(Math.max(0.3, (tokens < budgetRate * 0.45 ? 0.4 : 0.65) * quality)).then(async (blob) => {
                    if (blob?.size > frameLimit) blob = await encode(0.3);
                    if (blob?.size > frameLimit && sources.get(kind) === source) {
                        canvas.width = Math.max(1, Math.round(width * 0.66));
                        canvas.height = Math.max(1, Math.round(height * 0.66));
                        draw.drawImage(latestFrame || video, 0, 0, canvas.width, canvas.height);
                        blob = await encode(0.3);
                    }
                    if (!blob || blob.size > MAX_PAYLOAD) return;
                    const bytes = await blob.arrayBuffer();
                    const now = performance.now();
                    tokens = Math.min(budgetRate, tokens + (now - tokensAt) / 1000 * budgetRate);
                    tokensAt = now;
                    if (bytes.byteLength > tokens) return;
                    tokens -= bytes.byteLength;
                    if (sources.get(kind) === source) publish(kind, bytes);
                }).catch(() => {}).finally(() => { encoding = false; });
            // 30 fps timer; the encoder flag drops overlapping frames and the
            // token bucket keeps the outgoing bitrate bounded.
            };
            let lastPump = 0;
            source.pump = () => {
                const now = performance.now();
                if (now - lastPump < 32 / Math.max(0.4, quality)) return;
                lastPump = now;
                pump();
            };
            const timer = setInterval(source.pump, 33);
            let callback;
            const onFrame = () => {
                if (sources.get(kind) !== source) return;
                source.pump();
                callback = video.requestVideoFrameCallback(onFrame);
            };
            if (video.requestVideoFrameCallback) callback = video.requestVideoFrameCallback(onFrame);
            source.stop = () => {
                clearInterval(timer);
                reader?.cancel().catch(() => {});
                latestFrame?.close(); latestFrame = null;
                if (callback != null) video.cancelVideoFrameCallback?.(callback);
                video.pause();
                video.srcObject = null;
            };
        }
    }

    function sync() {
        if (!ticket || !worklet) return;
        setSource(MIC, localVoiceStream?.getAudioTracks()[0] || null);
        setSource(CAMERA, visualTracks.camera);
        setSource(SCREEN, visualTracks.screen);
        setSource(SCREEN_AUDIO, screenAudioTrack);
    }

    function receive(data) {
        if (!(data instanceof ArrayBuffer) || data.byteLength < 38) return;
        const packet = new Uint8Array(data);
        const id = Number(new DataView(data).getBigInt64(0));
        if (id === Number(myId)) return;
        const kind = packet[8];
        const peer = peerConnections.get(id);
        if (!peer?.media?.key || kind > SCREEN_AUDIO) return;
        // Keep decryption and playback in arrival order for each track, with
        // a small queue so a late frame cannot build up seconds of delay.
        const queues = peer.media.queues;
        const queue = queues.get(kind) || [];
        const cap = (kind === MIC || kind === SCREEN_AUDIO) ? 12 : 3;
        if (queue.length >= cap) return;
        // Вместе с кадром храним время получения: просроченные кадры
        // выбрасываются, иначе после обрыва они проигрываются пачкой.
        queue.push({ packet, at: performance.now() });
        queues.set(kind, queue);
        if (queue.length === 1) drain(id, peer, kind, queue);
    }

    async function drain(id, peer, kind, queue) {
        const activeRoom = room;
        const media = peer.media;
        while (peer.media === media && queue.length && peerConnections.get(id) === peer && room === activeRoom) {
            // Жёсткая граница 150 мс, как в Android: не ускоряем старый звук.
            while (queue.length && performance.now() - queue[0].at > ((kind === MIC || kind === SCREEN_AUDIO) ? 250 : 150)) queue.shift();
            if (!queue.length) break;
            try {
                const data = await BelkaCrypto.openMedia(peer.media.key, activeRoom, id, myId, kind, queue[0].packet);
                if (peerConnections.get(id) !== peer || room !== activeRoom || peer.media !== media) break;
                if (kind === MIC || kind === SCREEN_AUDIO) play(peer, kind, data);
                else await draw(id, peer, kind, data, media);
            } catch (_) { /* Malformed or unauthenticated media packet. */ }
            queue.shift();
        }
        queue.length = 0;
    }

    function play(peer, kind, data) {
        if (context.state !== 'running') return;
        data = BelkaVoiceCodec.decode(data, kind);
        if (!data) { error = "Несовместимый формат звука"; renderVoiceUi(); return; }
        const media = peer.media;
        let output = media.audio.get(kind);
        if (!output) {
            const destination = context.createMediaStreamDestination();
            output = { destination, pending: [], node: null };
            media.audio.set(kind, output);
            const sink = kind === MIC ? peer.audio : peer.screenAudio;
            sink.srcObject = destination.stream;
            worklet.then(() => {
                if (peer.media !== media || media.audio.get(kind) !== output
                    || ![...peerConnections.values()].includes(peer)) return;
                const node = new AudioWorkletNode(context, 'belka-playback', {
                    numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [1],
                });
                output.node = node;
                node.connect(destination);
                for (const pcm of output.pending) node.port.postMessage(pcm, [pcm]);
                output.pending.length = 0;
                BelkaVoice.render();
            }).catch(console.error);
        }
        // Copy because decryptors may return a view into a larger packet.
        const pcm = new Int16Array(data).slice().buffer;
        if (output.node) output.node.port.postMessage(pcm, [pcm]);
        else {
            if (output.pending.length >= 8) output.pending.shift();
            output.pending.push(pcm);
        }
    }

    async function draw(id, peer, kind, data, media) {
        const bitmap = await createImageBitmap(new Blob([data], { type: 'image/jpeg' }));
        try {
            if (peerConnections.get(id) !== peer || peer.media !== media || bitmap.width > 960 || bitmap.height > 540) return;
            let output = peer.media.video.get(kind);
            if (!output) {
                const canvas = document.createElement('canvas');
                canvas.width = bitmap.width;
                canvas.height = bitmap.height;
                if (!canvas.captureStream) return;
                let track = canvas.captureStream(0).getVideoTracks()[0];
                if (!track?.requestFrame) {
                    track?.stop();
                    track = canvas.captureStream(30).getVideoTracks()[0];
                }
                if (!track) return;
                output = { canvas, track, context: canvas.getContext('2d', { alpha: false }) };
                peer.media.video.set(kind, output);
                peer.videos[kind === CAMERA ? 'camera' : 'screen'] = track;
                BelkaVoice.render();
            }
            // Собеседник повернул экран (портрет <-> ландшафт): канвас обязан
            // принять размер нового кадра, иначе captureStream-трек навсегда
            // остаётся в старой ориентации, а картинка растягивается в старый
            // прямоугольник. Resize очищает канвас — рисуем сразу после.
            if (output.canvas.width !== bitmap.width || output.canvas.height !== bitmap.height) {
                output.canvas.width = bitmap.width;
                output.canvas.height = bitmap.height;
            }
            output.context.drawImage(bitmap, 0, 0, output.canvas.width, output.canvas.height);
            output.track.requestFrame?.();
        } finally {
            bitmap.close();
        }
    }

    return { enabled, join, stop, addPeer, closePeer, sync, resume, status,
        needsAudio: () => enabled() && context?.state === 'suspended' && room !== null };
})();
