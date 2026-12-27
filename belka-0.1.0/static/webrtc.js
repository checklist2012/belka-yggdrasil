'use strict';
// Belka WebRTC (экспериментально). Сигналинг идёт через уже существующий
// серверный канал voice_signal — новый протокол на сервере не нужен.
// При недоступности WebRTC звонок остаётся на websocket-релее.
const BelkaRtc = (() => {
    let localStream = null;
    let room = null;
    let myId = null;
    let send = null;
    const peers = new Map(); // user_id -> RTCPeerConnection
    const candidates = new Map(); // user_id -> IceCandidateInit[] (до SDP)
    const remotes = new Map(); // user_id -> HTMLAudioElement
    const caps = new Map(); // user_id -> {send, recv} из сигналинга
    const watchdogs = new Map(); // user_id -> timer перепуска offer

    const mediaConstraints = { audio: true, video: false };
    const activeAudio = new Map();

    function checkAudio(id, connection, track, audio) {
        const previous = activeAudio.get(id);
        if (previous) clearInterval(previous);
        let lastPackets = 0;
        let lastReceived = -Infinity;
        let muted = false;
        const timer = setInterval(async () => {
            if (peers.get(id) !== connection || activeAudio.get(id) !== timer) return;
            try {
                const reports = await connection.getStats(track);
                if (activeAudio.get(id) !== timer) return;
                let packets = 0;
                for (const report of reports.values()) {
                    if (report.type === 'inbound-rtp' && (report.kind || report.mediaType) === 'audio') {
                        packets += report.packetsReceived || 0;
                    }
                }
                if (packets > lastPackets) lastReceived = performance.now();
                lastPackets = packets;
                const receiving = caps.get(id)?.send === true && !track.muted
                    && connection.connectionState === 'connected' && !audio.paused
                    && !audio.error && performance.now() - lastReceived < 1500;
                if (receiving !== muted) {
                    muted = receiving;
                    relay(id, muted);
                }
            } catch (_) {
                if (muted) { muted = false; relay(id, false); }
            }
        }, 250);
        activeAudio.set(id, timer);
    }

    function clearAudio(id) {
        clearInterval(activeAudio.get(id));
        activeAudio.delete(id);
        relay(id, false);
    }

    function iceServers() {
        const rows = Array.isArray(rtcConfig?.iceServers) ? rtcConfig.iceServers : [];
        return rows.map((row) => ({
            urls: Array.isArray(row.urls) ? row.urls : [row.urls],
            username: row.username || '',
            credential: row.credential || row.credentialLongTerm || '',
        })).filter((s) => s.urls.length);
    }

    function signal(target, data) {
        if (!send || !room || !target) return;
        const body = {
            ...data,
            // Клиент обязан сообщить, передаёт ли он звук через RTC. Android
            // пока только принимает RTC, поэтому его флаг send=false и WS-релей
            // у него не заглушается (иначе микrophone просто пропадает).
            caps: { send: Boolean(localStream?.getAudioTracks().length), recv: true },
        };
        send({ type: 'voice_signal', conversation_id: room, target_user: target, signal: { rtc: body } });
    }

    // Копия из websocket-релея заглушается только когда_webRTC реально
    // приносит звук. Одно состояние 'connected' этому не доказательство.
    function relay(id, muted) {
        document.dispatchEvent(new CustomEvent('belka-rtc-audio', {
            detail: { user_id: id, muted },
        }));
    }

    function clearWatchdog(id) {
        const timer = watchdogs.get(id);
        if (timer) clearTimeout(timer);
        watchdogs.delete(id);
    }

    // Сигнал мог быть выброшен сервером во время reconnecting пира. Без
    // повторного offer соединение навсегда остаётся в have-local-offer.
    function watchOffer(id, connection) {
        clearWatchdog(id);
        watchdogs.set(id, setTimeout(() => {
            if (peers.get(id) !== connection || connection.connectionState === 'connected') return;
            try {
                connection.restartIce();
                connection.createOffer({ iceRestart: true }).then((sdp) => {
                    if (peers.get(id) !== connection) return;
                    return connection.setLocalDescription(sdp).then(() => {
                        signal(id, { sdp });
                        watchOffer(id, connection);
                    });
                }).catch(() => {});
            } catch (_) {}
        }, 5000));
    }

    function offer(id, connection) {
        if (!(myId > id) || connection.localDescription) return;
        connection.createOffer(mediaConstraints).then((sdp) => {
            if (peers.get(id) !== connection) return;
            return connection.setLocalDescription(sdp).then(() => {
                signal(id, { sdp });
                watchOffer(id, connection);
            });
        }).catch((error) => console.error('BelkaRtc offer:', error));
    }

    function ensurePeer(id, initiator) {
        let connection = peers.get(id);
        if (!connection) {
            connection = new RTCPeerConnection({ iceServers: iceServers() });
            peers.set(id, connection);
            connection.onicecandidate = (event) => {
                if (event.candidate) signal(id, { ice: event.candidate.toJSON() });
            };
            connection.ontrack = (event) => {
                if (event.track?.kind !== 'audio') return;
                let audio = remotes.get(id);
                if (!audio) {
                    audio = new Audio();
                    audio.autoplay = true;
                    audio.dataset.belkaRtc = String(id);
                    audio.play().catch(() => {});
                    remotes.set(id, audio);
                    document.body.append(audio);
                }
                // Native senders may use streamless tracks.
                audio.srcObject = event.streams[0] || new MediaStream([event.track]);
                applyAudioOutput(audio);
                BelkaVoice.render();
                checkAudio(id, connection, event.track, audio);
            };
            connection.onconnectionstatechange = () => {
                const state = connection.connectionState;
                if (peers.get(id) !== connection) return;
                if (state === 'connected') {
                    clearWatchdog(id);
                    // Не глушим релей здесь: WebRTC может быть «connected»
                    // без единого RTP-пакета (пир не шлёт звук /协定 потерян).
                    return;
                }
                if (state === 'failed' || state === 'closed' || state === 'disconnected') {
                    relay(id, false);
                    if (state !== 'disconnected') {
                        clearAudio(id);
                        clearWatchdog(id);
                        peers.delete(id);
                        connection.close();
                        const audio = remotes.get(id);
                        if (audio) { audio.pause(); audio.srcObject = null; audio.remove(); }
                        remotes.delete(id);
                        candidates.delete(id);
                        if (state === 'failed' && Number(myId) > id) {
                            setTimeout(() => {
                                if (room && voicePeers.has(id) && !peers.has(id)) ensurePeer(id, true);
                            }, 1000);
                        }
                    }
                }
            };
            const track = localStream?.getAudioTracks()[0];
            const slot = connection.addTransceiver(track || 'audio', {
                direction: 'sendrecv',
                ...(track ? { streams: [localStream] } : {}),
            });
            connection.belkaMicrophone = slot.sender;
        }
        if (initiator) offer(id, connection);
        return connection;
    }

    async function onSignal(data) {
        const from = Number(data.from_user);
        const body = data.signal?.rtc;
        if (!room || !from || Number(from) === Number(myId) || !body
            || Number(data.conversation_id) !== Number(room)) return;
        if (body.caps) caps.set(from, body.caps);
        const connection = ensurePeer(from, false);
        try {
            if (body.sdp) {
                await connection.setRemoteDescription(body.sdp);
                clearWatchdog(from);
                const pending = candidates.get(from) || [];
                for (const candidate of pending) {
                    try { await connection.addIceCandidate(candidate); } catch (_) {}
                }
                candidates.delete(from);
                if (body.sdp.type === 'offer') {
                    const answer = await connection.createAnswer(mediaConstraints);
                    await connection.setLocalDescription(answer);
                    signal(from, { sdp: answer });
                }
            } else if (body.ice) {
                // ICE может прийти раньше SDP — буферизуем.
                if (!connection.remoteDescription) {
                    const list = candidates.get(from) || [];
                    list.push(body.ice);
                    candidates.set(from, list);
                } else {
                    await connection.addIceCandidate(body.ice);
                }
            }
        } catch (error) {
            console.error('BelkaRtc signal:', error);
        }
    }

    return {
        supported: () => typeof RTCPeerConnection !== 'undefined',
        start(conversationId, stream, userId, sendFn) {
            if (!this.supported()) return false;
            room = conversationId;
            localStream = stream;
            myId = userId;
            send = sendFn;
            return true;
        },
        onRoster(ids) {
            if (!room) return;
            for (const id of ids) if (Number(id) !== Number(myId)) ensurePeer(Number(id), true);
        },
        onSignal,
        remove(id) {
            const connection = peers.get(Number(id));
            clearWatchdog(Number(id));
            clearAudio(Number(id));
            peers.delete(Number(id));
            if (connection) connection.close();
            candidates.delete(Number(id));
            caps.delete(Number(id));
            const audio = remotes.get(Number(id));
            if (audio) { audio.pause(); audio.srcObject = null; audio.remove(); }
            remotes.delete(Number(id));
        },
        async syncMicrophone() {
            const track = localStream?.getAudioTracks()[0] || null;
            await Promise.allSettled([...peers].map(async ([id, connection]) => {
                await connection.belkaMicrophone.replaceTrack(track);
                signal(id, {});
            }));
        },
        remoteAudios() {
            const out = new Map();
            for (const [id, audio] of remotes) out.set(id, audio);
            return out;
        },
        stop() {
            for (const id of [...peers.keys()]) this.remove(id);
            room = null; localStream = null; send = null;
        },
    };
})();
