'use strict';

const BelkaVoice = (() => {
    // Увеличение камеры — чисто локальное состояние, другим не рассылается.
    const zoomedCameras = new Set();
    let members = [];
    let focus = null;
    let cameraFocus = null;
    let showCameraGrid = false;
    let analyser = null;
    let timer = null;
    let audioContext = null;
    let micSource = null;
    let lastSpeaking = false;
    const meter = new Uint8Array(512);
    const mixes = new Map();
    // WebRTC уже доставляет звук этого участника: релейная копия глушится,
    // чтобы не было двойного звука. Список живёт здесь, чтобы render()
    // применял его вместе с остальными правилами мьютинга.
    const rtcMuted = new Set();
    const microphoneOff = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 10V6a3 3 0 0 1 6 0v5m4-1v2a7 7 0 0 1-1 3.6M5 10v2a7 7 0 0 0 11.6 5.3M12 19v3m-4 0h8M3 3l18 18"/></svg>';
    const headphonesOff = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 15v-3a9 9 0 0 1 1-4m3-3.5A9 9 0 0 1 21 12v3"/><rect x="3" y="13" width="5" height="7" rx="2"/><rect x="16" y="13" width="5" height="7" rx="2"/><path d="M3 3l18 18"/></svg>';

    function muteIcon(member) {
        const mutedLocally = mixes.get(member.user_id)?.muted;
        if (!(member.deafened || member.self_muted || member.admin_muted || mutedLocally)) return null;
        const icon = document.createElement('span');
        icon.className = member.admin_muted ? 'voice-mute-icon voice-admin-muted' : 'voice-mute-icon';
        icon.innerHTML = member.deafened ? headphonesOff : microphoneOff;
        icon.title = member.deafened ? 'Выключил звук и микрофон'
            : member.admin_muted ? 'Микрофон выключен модератором'
                : member.self_muted ? 'Выключил микрофон' : 'Выключен для тебя';
        icon.setAttribute('role', 'img');
        icon.setAttribute('aria-label', icon.title);
        return icon;
    }

    function participantMenu(member) {
        const id = member.user_id;
        if (id === myId || voiceConversationId === null) return;
        const channel = voiceConversationId;
        const mix = mixes.get(id) || { volume: 1, muted: false };
        mixes.set(id, mix);
        const body = document.createElement('div');
        body.className = 'voice-mix';
        const label = document.createElement('label');
        label.textContent = 'Громкость для тебя';
        const volume = document.createElement('input');
        volume.type = 'range';
        volume.min = '0';
        volume.max = '100';
        volume.value = String(Math.round(mix.volume * 100));
        label.append(volume);
        body.append(label);
        volume.oninput = () => { mix.volume = Number(volume.value) / 100; render(); };
        const actions = [
            { label: 'Закрыть', value: null },
            { label: mix.muted ? 'Вернуть звук для меня' : 'Выключить звук для меня', value: 'local' },
        ];
        if (channel === voiceChannelView && servers.find(({ id }) => id === activeServerId)?.permissions?.kick) {
            actions.push({ label: member.admin_muted ? 'Снять мут в канале' : 'Выключить микрофон в канале', value: 'admin' });
        }
        BelkaUI.modal({ title: member.display_name || member.username, body, actions }).then(async (action) => {
            if (action === 'local') { mix.muted = !mix.muted; renderVoiceUi(); }
            if (action !== 'admin' || voiceConversationId !== channel) return;
            try {
                const res = await api(`/voice/${channel}/mute/${id}`, 'POST', { muted: !voiceMember(id)?.admin_muted });
                if (!res.ok) throw new Error(await errorText(res));
            } catch (error) { toast(error.message, 'error'); }
        });
    }

    function voiceMember(user) {
        return members.find((member) => member.user_id === user);
    }

    function presence(event) {
        if (voiceConversationId !== event.conversation_id) return;
        members = event.members;
        for (const id of [...mixes.keys()]) {
            if (!members.some((member) => member.user_id === id)) mixes.delete(id);
        }
        for (const member of members) {
            if (member.reconnecting && member.user_id !== myId) closeVoicePeer(member.user_id);
        }
        applyMicState();
        renderVoiceUi();
    }

    // Лёгкое обновление «говорит» без полного ростера с сервера и без полного
    // перерендера плиток: только класс аватара (CSS :has подсвечивает плитку).
    function speaking(conversationId, userId, flag) {
        if (voiceConversationId !== conversationId) return;
        const member = members.find((entry) => entry.user_id === userId);
        if (!member || member.speaking === flag) return;
        member.speaking = flag;
        const avatar = document.querySelector(`[data-tile="user-${userId}"] .voice-avatar`);
        if (avatar) avatar.classList.toggle('speaking', flag);
        else renderVoiceUi();
    }

    function selectScreen(next) {
        if (focus === next) {
            // Повторный клик по уже выбранному экрану: первая попытка play()
            // могла упереться в autoplay-blocked — клик сейчас и есть жест,
            // повторяем запуск звука обоих потоков собеседника.
            const peer = peerConnections.get(next);
            if (peer) { playAudio(peer.audio, true); playAudio(peer.screenAudio, true); }
            return;
        }
        if (focus !== null && focus !== myId) sendVoiceSignal(focus, { type: 'screen_watch', enabled: false });
        focus = next;
        if (focus !== null && focus !== myId) sendVoiceSignal(focus, { type: 'screen_watch', enabled: true });
        render();
        // render() зовёт playAudio без retry, а элемент мог уже получить
        // autoplay-blocked от ранней попытки не по жесту. Этот клик — жест:
        // повторяем запуск звука сразу, не дожидаясь кнопки «Включить звук».
        const peer = peerConnections.get(next);
        if (peer) { playAudio(peer.audio, true); playAudio(peer.screenAudio, true); }
    }

    function bindTrack(video, track) {
        // Плитка демки подстраивается под ориентацию кадра собеседника:
        // повернул телефон — аспект плитки меняется вместе с videoWidth/Height,
        // а не остаётся фикс 16/9 с обрезанной (cover) картинкой.
        const updateAspect = () => {
            const tile = video.closest('.voice-tile-screen');
            if (!tile) return;
            if (track && video.videoWidth && video.videoHeight) {
                tile.style.aspectRatio = `${video.videoWidth} / ${video.videoHeight}`;
            } else if (!track) {
                tile.style.aspectRatio = '';
            }
        };
        video.onresize = updateAspect;
        if ((video.srcObject?.getVideoTracks()[0] || null) === track) { updateAspect(); return; }
        const stream = track ? new MediaStream([track]) : null;
        const label = video.parentElement.querySelector('.voice-screen-wait');
        video.classList.add('awaiting-frame');
        label?.classList.remove('hidden');
        video.onloadeddata = video.onplaying = () => {
            if (!stream || video.srcObject !== stream || !video.videoWidth || video.readyState < 2) return;
            video.classList.remove('awaiting-frame');
            label?.classList.add('hidden');
            updateAspect();
        };
        video.srcObject = stream;
        if (stream) video.play().catch(() => {});
        updateAspect();
    }

    function remoteAudio() {
        const relay = [...peerConnections.values()].flatMap(({ audio, screenAudio }) => [audio, screenAudio]);
        const rtc = typeof BelkaRtc !== 'undefined' ? [...BelkaRtc.remoteAudios().values()] : [];
        return [...relay, ...rtc];
    }

    const playButton = document.getElementById('voice-play-audio');
    function updatePlayButton() {
        playButton.classList.toggle('hidden', !BelkaMedia.needsAudio() && !remoteAudio().some((audio) =>
            !audio.muted && audio.dataset.playback === 'blocked'));
    }

    function playAudio(audio, retry = false) {
        if (!audio.srcObject || audio.muted || !audio.paused || audio.dataset.playback === 'pending') return;
        if (!retry && audio.dataset.playback === 'blocked') return;
        audio.dataset.playback = 'pending';
        audio.play().then(() => {
            delete audio.dataset.playback;
        }, (error) => {
            audio.dataset.playback = error.name === 'NotAllowedError' ? 'blocked' : '';
        }).finally(updatePlayButton);
    }

    playButton.onclick = () => {
        if (BelkaMedia.enabled()) BelkaMedia.resume();
        for (const audio of remoteAudio()) playAudio(audio, true);
    };

    function tile(container, key, member, screen, track) {
        let tile = container.querySelector(`[data-tile="${key}"]`);
        if (!tile) {
            tile = document.createElement(screen ? 'button' : 'article');
            tile.className = `voice-tile${screen ? ' voice-tile-screen' : ''}`;
            tile.dataset.tile = key;
            const photo = document.createElement('span');
            photo.className = 'voice-avatar';
            const video = document.createElement('video');
            video.autoplay = video.playsInline = video.muted = true;
            video.classList.add('awaiting-frame');
            const name = document.createElement('span');
            name.className = 'voice-tile-name';
            const nick = screen ? document.createElement('span') : BelkaDirectory.link(member.user_id, member.display_name || member.username);
            nick.classList.add('voice-tile-nick');
            name.append(nick);
            tile.append(photo, video, name);
            if (!screen) {
                const loading = document.createElement('span');
                loading.className = 'voice-reconnect-dots';
                loading.setAttribute('aria-hidden', 'true');
                loading.append(document.createElement('i'), document.createElement('i'), document.createElement('i'));
                tile.append(loading);
            }
            if (!screen) {
                const expand = document.createElement('button');
                expand.type = 'button';
                expand.className = 'voice-camera-expand hidden';
                expand.setAttribute('aria-label', `Развернуть камеру: ${member.display_name || member.username}`);
                expand.onclick = () => {
                    if (zoomedCameras.has(member.user_id)) {
                        zoomedCameras.delete(member.user_id);
                    } else {
                        zoomedCameras.add(member.user_id);
                    }
                    const zoomed = zoomedCameras.has(member.user_id);
                    tile.classList.toggle('zoomed', zoomed);
                    expand.classList.toggle('zoomed', zoomed);
                    expand.setAttribute('aria-label', (zoomed ? 'Уменьшить камеру: ' : 'Развернуть камеру: ') + (member.display_name || member.username));
                };
                tile.insertBefore(expand, name);
            }
            container.append(tile);
        }
        const avatar = tile.querySelector('.voice-avatar');
        avatar.textContent = screen ? '▣' : (member.avatar_emoji || '👤');
        avatar.classList.toggle('speaking', Boolean(member.speaking && !screen));
        const reconnecting = !screen && (member.reconnecting || (member.user_id === myId && !wsConnected));
        tile.classList.toggle('voice-reconnecting', reconnecting);
        tile.setAttribute('aria-busy', String(reconnecting));
        const tag = tile.querySelector('.voice-tile-name');
        const nick = tag.querySelector('.voice-tile-nick');
        const label = screen ? `Смотреть экран · ${member.display_name || member.username}` : member.display_name || member.username;
        if (nick.dataset.label !== label) {
            nick.textContent = label;
            nick.dataset.label = label;
        }
        const indicator = !screen && muteIcon(member);
        tag.querySelector('.voice-mute-icon')?.remove();
        if (indicator) tag.append(indicator);
        tile.oncontextmenu = !screen && member.user_id !== myId && voiceConversationId !== null ? (event) => {
            event.preventDefault();
            participantMenu(member);
        } : null;
        if (screen) tile.onclick = () => selectScreen(member.user_id);
        else tile.querySelector('.voice-camera-expand').classList.toggle('hidden', !track || focus !== null);
        tile.classList.toggle('voice-tile-video', Boolean(track) || screen);
        tile.classList.toggle('zoomed', !screen && zoomedCameras.has(member.user_id));
        bindTrack(tile.querySelector('video'), track);
        return key;
    }

    // Перископ-стиль: несколько разноцветных сердечек за один клик.
    const REACTION_COLORS = ['#ff4d6d', '#ff8fab', '#ffd166', '#8ce99a', '#74c0fc', '#e599f7'];
    function launchReaction(emoji, color, kind) {
        const layer = document.getElementById('voice-reaction-fx');
        if (!layer || !emoji) return;
        const count = kind === 'heart' ? 7 : 4;
        for (let i = 0; i < count; i += 1) {
            const span = document.createElement('span');
            span.className = 'voice-reaction-fly';
            span.textContent = emoji;
            span.style.setProperty('--x', `${8 + Math.random() * 84}%`);
            span.style.setProperty('--dx', `${Math.round((Math.random() - .5) * 140)}px`);
            span.style.setProperty('--spin', `${Math.round((Math.random() - .5) * 120)}deg`);
            span.style.setProperty('--reaction-color', color || REACTION_COLORS[i % REACTION_COLORS.length]);
            span.style.animationDelay = `${i * 60}ms`;
            layer.append(span);
            const remove = () => span.remove();
            span.addEventListener('animationend', remove, { once: true });
            setTimeout(remove, 2600);
        }
        while (layer.childElementCount > 60) layer.firstElementChild.remove();
    }

    function react(emoji, button) {
        const palette = REACTION_COLORS;
        const current = button?.style.getPropertyValue('--reaction-color') || palette[0];
        const color = palette[(palette.indexOf(current.trim()) + 1 + palette.length) % palette.length];
        if (button) button.style.setProperty('--reaction-color', color);
        launchReaction(emoji, color, button?.dataset.kind);
        if (typeof sendWsCommand === 'function') {
            sendWsCommand({ type: 'voice_reaction', conversation_id: voiceConversationId, emoji, color,
                kind: button?.dataset.kind || 'heart' });
        }
    }

    function receiveReaction(emoji, color, kind) {
        launchReaction(emoji, color, kind);
    }

    function initReactions() {
        const root = document.getElementById('voice-reactions');
        if (!root) return;
        root.querySelectorAll('[data-emoji]').forEach((button) => {
            button.onclick = () => react(button.dataset.emoji, button);
        });
    }
    initReactions();

    function render() {
        const inCall = callState === 'active' && voiceConversationId === callConversationId
            && activeConversationId === callConversationId;
        const room = voiceConversationId !== null && voiceChannelView === voiceConversationId;
        const available = activeConversationKind === 'group' && availableCalls.get(activeConversationId);
        const preview = callState === 'idle' && Boolean(available?.group);
        const panel = $('#video-panel');
        const tiles = $('#voice-tiles');
        const spotlight = $('#voice-focus');
        $('.chat').classList.toggle('voice-room-open', room);
        panel.classList.toggle('hidden', !room && !inCall && !preview);
    const stageReactions = Boolean(stage) && (room || inCall);
    document.getElementById('voice-reactions')?.classList.toggle('hidden', !stageReactions);
        panel.classList.toggle('voice-dm', inCall || preview);
        panel.classList.toggle('voice-preview', preview);
        $('#voice-join-group').classList.toggle('hidden', !preview);
        $('#voice-join-group').disabled = callState !== 'idle' || !wsConnected;
        const me = voiceMember(myId) || {
            user_id: myId, username: cryptoSession?.username || 'Вы', avatar_emoji: '',
        };
        const current = preview ? (available.members || [])
            : voiceConversationId !== null ? [me, ...members.filter((m) => m.user_id !== myId)] : [];
        const keys = new Set();
        const screenTrack = (id) => id === myId ? visualTracks.screen : peerConnections.get(id)?.videos.screen || null;
        const screenOn = (id) => !preview && (id === myId ? Boolean(visualTracks.screen) : Boolean(peerConnections.get(id)?.visible.screen));
        const cameraOn = (id) => !preview && (id === myId ? Boolean(visualTracks.camera) : Boolean(peerConnections.get(id)?.visible.camera));
        const cameraTrack = (id) => id === myId ? visualTracks.camera
            : peerConnections.get(id)?.videos.camera || null;
        if (focus !== null && !screenOn(focus)) focus = null;
        if (cameraFocus !== null && !cameraOn(cameraFocus)) cameraFocus = null;
        const cameras = current.filter(({ user_id }) => cameraOn(user_id));
        if (!cameras.length) showCameraGrid = false;
        const automaticCamera = inCall && !showCameraGrid
            ? (cameras.find(({ user_id }) => user_id !== myId) || cameras[0])?.user_id ?? null : null;
        const camera = cameraFocus ?? automaticCamera;
        const stage = focus !== null ? 'screen' : camera !== null ? 'camera' : null;
        const target = focus ?? camera;
        const ordered = stage ? [...current.slice(1), ...current.slice(0, 1)] : current;
        for (const member of ordered) {
            const id = member.user_id;
            keys.add(tile(tiles, `user-${id}`, member, false, cameraOn(id) ? cameraTrack(id) : null));
            if (screenOn(id) && focus !== id) {
                keys.add(tile(tiles, `screen-${id}`, member, true, id === myId ? screenTrack(id) : null));
            }
        }
        let next = tiles.firstElementChild;
        for (const key of keys) {
            const tile = tiles.querySelector(`[data-tile="${key}"]`);
            if (next !== tile) tiles.insertBefore(tile, next);
            next = tile.nextElementSibling;
        }
        for (const child of [...tiles.children]) if (!keys.has(child.dataset.tile)) child.remove();
        const stageKey = `${stage}:${target}`;
        if (spotlight.dataset.focus !== stageKey) {
            spotlight.dataset.focus = stageKey;
            spotlight.dataset.kind = stage ?? '';
            spotlight.replaceChildren();
            if (stage) {
                const video = document.createElement('video');
                video.autoplay = video.playsInline = video.muted = true;
                video.classList.add('awaiting-frame');
                const waiting = document.createElement('span');
                waiting.className = 'voice-screen-wait';
                waiting.textContent = 'Ждём изображение…';
                const close = document.createElement('button');
                close.type = 'button';
                close.className = 'ui-button';
                close.className = 'voice-button voice-focus-close';
                const collapse = stage === 'screen' ? 'Свернуть демонстрацию' : 'Все участники';
                close.setAttribute('aria-label', collapse);
                close.title = collapse;
                close.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/></svg>';
                close.onclick = () => {
                    if (stage === 'screen') selectScreen(null);
                    else {
                        cameraFocus = null;
                        showCameraGrid = true;
                        render();
                    }
                };
                spotlight.append(video, waiting, close);
            }
        }
        spotlight.classList.toggle('hidden', !stage);
        panel.classList.toggle('voice-focused', Boolean(stage));
        if (stage) bindTrack(spotlight.querySelector('video'), stage === 'screen' ? screenTrack(target) : cameraTrack(target));
        for (const [id, peer] of peerConnections) {
            const mix = mixes.get(id);
            const relayMuted = rtcMuted.has(id);
            peer.audio.volume = peer.screenAudio.volume = mix?.volume ?? 1;
            peer.audio.muted = relayMuted || deafened || Boolean(mix?.muted || voiceMember(id)?.admin_muted);
            // Звук экрана слышен сразу, как только демка видна: раньше он был
            // заглушён, пока экран не кликнут в фокус, и пользователь мог
            // смотреть демку минутами без звука. Мьютим только когда фокус
            // занят экраном другого участника (несколько демок одновременно).
            peer.screenAudio.muted = relayMuted || deafened || Boolean(mix?.muted) || (focus !== null && focus !== id);
            playAudio(peer.audio);
            playAudio(peer.screenAudio);
        }
        if (typeof BelkaRtc !== 'undefined') {
            for (const [id, audio] of BelkaRtc.remoteAudios()) {
                const mix = mixes.get(id);
                audio.volume = mix?.volume ?? 1;
                audio.muted = deafened || Boolean(mix?.muted || voiceMember(id)?.admin_muted);
                if (!audio.muted) playAudio(audio);
            }
        }
        updatePlayButton();
    }

    // Measure locally; raw audio levels never leave the browser. A short hold
    // prevents the ring flickering between syllables.
    function monitor(stream) {
        if (!(window.AudioContext || window.webkitAudioContext) || !stream.getAudioTracks().length) return;
        audioContext ??= new (window.AudioContext || window.webkitAudioContext)();
        audioContext.resume().catch(() => {});
        micSource?.disconnect();
        micSource = audioContext.createMediaStreamSource(stream);
        analyser = audioContext.createAnalyser();
        analyser.fftSize = meter.length;
        micSource.connect(analyser);
        clearInterval(timer);
        let lastVoice = -Infinity;
        timer = setInterval(() => {
            if (voiceConversationId === null || !wsConnected) return;
            analyser.getByteTimeDomainData(meter);
            const energy = meter.reduce((sum, sample) => sum + (sample - 128) ** 2, 0) / meter.length;
            const enabled = localVoiceStream?.getAudioTracks()[0]?.enabled;
            if (enabled && energy > 8) lastVoice = performance.now();
            const speaking = Boolean(enabled && performance.now() - lastVoice < 350);
            if (speaking !== lastSpeaking && sendWsCommand({
                type: 'voice_activity', conversation_id: voiceConversationId, speaking,
            })) lastSpeaking = speaking;
        }, 155);
    }

    // Поворот окна/планшета: перерендер плиток под новую геометрию, без
    // пересоздания DOM (tile() переиспользует элементы по data-tile).
    let layoutQueued = false;
    const layoutChanged = () => {
        if (layoutQueued) return;
        layoutQueued = true;
        requestAnimationFrame(() => { layoutQueued = false; render(); });
    };
    window.addEventListener('resize', layoutChanged);
    window.addEventListener('orientationchange', layoutChanged);

    function resetActivity() { lastSpeaking = false; }

    function reset() {
        clearInterval(timer);
        micSource?.disconnect();
        micSource = null;
        audioContext?.suspend().catch(() => {});
        members = [];
        mixes.clear();
        focus = null;
        cameraFocus = null;
        showCameraGrid = false;
        resetActivity();
        render();
    }

    function setRtcMuted(id, muted) {
        if (muted) rtcMuted.add(id);
        else rtcMuted.delete(id);
        render();
    }

    return { monitor, presence, speaking, render, reset, resetActivity, voiceMember, muteIcon, participantMenu, setRtcMuted, react, receiveReaction };
})();
