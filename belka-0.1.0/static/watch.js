'use strict';

window.BelkaWatch = (() => {
    const $ = (selector) => document.querySelector(selector);
    let room = null;
    let panelVisible = false;
    let revision = 0;
    let session = null;
    let receivedAt = 0;
    let iframe = null;
    let lastFrameTime = null;
    let lastFrameAt = 0;
    let lastLocalSyncAt = 0;
    let expectSeekUntil = 0;
    let frameSession = null;
    let frameOrigin = '';
    let frameReady = false;
    let frameTime = null;
    let joined = false;
    let ending = null;

    function parse(raw) {
        const url = new URL(raw);
        const host = url.hostname.toLowerCase().replace(/^www\./, '');
        if (url.protocol !== 'https:' || url.username || url.password || url.port) throw new Error('Вставьте HTTPS-ссылку на видео.');
        if (['youtube.com', 'm.youtube.com', 'youtu.be', 'youtube-nocookie.com'].includes(host)) {
            const id = host === 'youtu.be' ? url.pathname.slice(1)
                : url.searchParams.get('v') || url.pathname.match(/^\/(?:embed|shorts|live)\/([\w-]+)\/?$/)?.[1];
            if (/^[\w-]{11}$/.test(id ?? '')) return { provider: 'youtube', id };
        }
        if (host === 'rutube.ru') {
            const id = url.pathname.match(/^\/(?:video|play\/embed)\/([a-f0-9]{32})\/?$/i)?.[1];
            if (id) return { provider: 'rutube', id, key: url.searchParams.get('p') };
        }
        if (['vkvideo.ru', 'm.vkvideo.ru', 'vk.com', 'm.vk.com'].includes(host)) {
            const match = url.pathname.match(/^\/video(-?\d+)_(\d+)\/?$/);
            const embed = /^\/video_e(?:xt|mbed)\.php$/.test(url.pathname);
            const owner = Number(match?.[1] ?? (embed && url.searchParams.get('oid')));
            const id = Number(match?.[2] ?? (embed && url.searchParams.get('id')));
            if (Number.isSafeInteger(owner) && owner && Number.isSafeInteger(id) && id > 0) {
                return { provider: 'vkvideo', owner, id, hash: embed ? url.searchParams.get('hash') : null };
            }
        }
        throw new Error('Нужна ссылка на видео YouTube, Rutube или VK Видео.');
    }

    function embed(video) {
        let url;
        if (video.provider === 'youtube') {
            url = new URL(`https://www.youtube-nocookie.com/embed/${video.id}`);
            url.search = new URLSearchParams({ enablejsapi: '1', origin: location.origin, playsinline: '1', rel: '0' });
        } else if (video.provider === 'rutube') {
            url = new URL(`https://rutube.ru/play/embed/${video.id}`);
            if (video.key) url.searchParams.set('p', video.key);
        } else {
            url = new URL('https://vkvideo.ru/video_ext.php');
            url.search = new URLSearchParams({ oid: video.owner, id: video.id, js_api: '1', hd: '2' });
            if (video.hash) url.searchParams.set('hash', video.hash);
        }
        return url;
    }

    function position() {
        return session.position + (session.playing ? (performance.now() - receivedAt) / 1000 : 0);
    }

    function send(data) {
        iframe?.contentWindow?.postMessage(session.video.provider === 'vkvideo' ? data : JSON.stringify(data), frameOrigin);
    }

    function connectPlayer() {
        if (!iframe || frameReady) return;
        if (session.video.provider === 'youtube') {
            send({ event: 'listening', id: 'belka-watch-frame', channel: 'widget' });
        } else if (session.video.provider === 'vkvideo') send({ method: 'init' });
    }

    function reportSync(at, playing) {
        // Двусторонняя синхронизация: пауза/перемотка любого зрителя (не
        // только ведущего) уходит на сервер и расходится всем остальным.
        const now = performance.now();
        if (!session || now - lastLocalSyncAt < 2000) return;
        lastLocalSyncAt = now;
        command({ action: 'sync', position: at, playing }).catch(() => {});
    }

    function synchronize(force = false) {
        if (!iframe || !session || ending === session) return;
        if (!frameReady) { connectPlayer(); return; }
        const time = position();
        const drift = Number.isFinite(frameTime) ? Math.abs(time - frameTime) : 0;
        const warning = document.querySelector('#watch-drift');
        // Рассинхрон чиним перемоткой, а пока она применяется — честно
        // предупреждаем, вместо того чтобы молча догонять.
        if (warning) warning.classList.toggle('hidden', drift <= 3);
        const seek = force || drift > 3;
        if (seek) expectSeekUntil = performance.now() + 1800;
        if (session.video.provider === 'youtube') {
            if (seek) send({ event: 'command', func: 'seekTo', args: [time, true] });
            send({ event: 'command', func: session.playing ? 'playVideo' : 'pauseVideo', args: [] });
        } else if (session.video.provider === 'rutube') {
            if (seek) send({ type: 'player:setCurrentTime', data: { time } });
            send({ type: session.playing ? 'player:play' : 'player:pause', data: {} });
        } else {
            if (seek) send({ method: 'seek', time });
            send({ method: session.playing ? 'play' : 'pause' });
        }
    }

    window.addEventListener('message', (event) => {
        if (!iframe || event.source !== iframe.contentWindow || !session) return;
        if (event.origin !== frameOrigin && !(session.video.provider === 'vkvideo' && event.origin === 'https://vk.com')) return;
        let data;
        try { data = typeof event.data === 'string' ? JSON.parse(event.data) : event.data; } catch (_) { return; }
        if (!data || typeof data !== 'object') return;
        const provider = session.video.provider;
        const ended = provider === 'youtube'
            ? (data.event === 'onStateChange' && data.info === 0) || data.info?.playerState === 0
            : provider === 'rutube'
                ? data.type === 'player:playComplete' || data.type === 'player:changeState' && data.data?.state === 'ended'
                : data.event === 'ended' || data.event === 'playbackEnded';
        if (ended && session.host === myId && ending !== session) {
            const finished = session;
            ending = finished;
            command({ action: 'stop', session: finished.id }).finally(() => {
                if (ending === finished) ending = null;
            });
            return;
        }
        const ready = provider === 'youtube' ? ['onReady', 'initialDelivery', 'infoDelivery'].includes(data.event)
            : provider === 'rutube' ? data.type === 'player:ready' : data.event === 'inited';
        const time = provider === 'youtube' ? data.info?.currentTime
            : provider === 'rutube' ? data.type === 'player:currentTime' && data.data?.time : data.time;
        if (typeof time === 'number' && Number.isFinite(time)) {
            // Резкий скачок времени в чужом плеере = ручная перемотка:
            // повторяем её всем через сервер, а не боремся синхронизацией.
            if (lastFrameTime !== null && Math.abs(time - lastFrameTime) > 2.5
                && performance.now() - lastFrameAt < 4000
                && performance.now() > expectSeekUntil) {
                reportSync(time, session.playing);
            }
            lastFrameTime = time;
            lastFrameAt = performance.now();
            frameTime = time;
        }
        // Пауза/продолжение в любом плеере синхронизируется для всех.
        const localPlaying = provider === 'youtube'
            ? (data.info?.playerState === 1 ? true : data.info?.playerState === 2 ? false : null)
            : provider === 'rutube'
                ? (data.type === 'player:changeState' && data.data?.state === 'playing' ? true
                    : data.type === 'player:changeState' && data.data?.state === 'paused' ? false : null)
                : (data.event === 'playing' || data.event === 'play' ? true
                    : data.event === 'paused' || data.event === 'pause' ? false : null);
        if (localPlaying !== null && localPlaying !== session.playing
            && Number.isFinite(frameTime) && performance.now() > expectSeekUntil) {
            reportSync(frameTime, localPlaying);
        }
        if (ready && !frameReady) {
            frameOrigin = event.origin;
            frameReady = true;
            synchronize(true);
        }
    });

    function draw() {
        const panel = $('#watch-panel');
        const host = session?.host === myId;
        $('#watch-open').classList.toggle('hidden', room === null || !panelVisible);
        $('#watch-open').setAttribute('aria-pressed', String(Boolean(session)));
        panel.classList.toggle('hidden', room === null || !panelVisible || !session);
        $('#watch-join').classList.toggle('hidden', joined || !session);
        $('#watch-hide').classList.toggle('hidden', !joined);
        // Пауза и перемотка доступны всем участникам, стоп — только ведущему.
        $('#watch-host-controls').classList.toggle('hidden', !session);
        $('#watch-stop').classList.toggle('hidden', !host);
        $('#watch-play').textContent = session?.playing ? 'Пауза' : 'Воспроизвести';
        if (!session || (!joined && !host)) {
            iframe?.remove();
            iframe = null;
            frameSession = null;
            return;
        }
        $('#watch-player').classList.toggle('hidden', !joined);
        const source = embed(session.video);
        if (iframe?.src === source.href && frameSession === session.id) return;
        iframe?.remove();
        frameReady = false;
        frameTime = null;
        frameOrigin = source.origin;
        iframe = document.createElement('iframe');
        frameSession = session.id;
        iframe.id = 'belka-watch-frame';
        iframe.title = 'Совместный просмотр';
        iframe.allow = 'autoplay; fullscreen; encrypted-media; picture-in-picture';
        iframe.allowFullscreen = true;
        iframe.referrerPolicy = 'strict-origin-when-cross-origin';
        iframe.onload = connectPlayer;
        iframe.src = source.href;
        $('#watch-player').replaceChildren(iframe);
    }

    function adopt(value) {
        if (value && session && value.server_time < session.server_time) return;
        if (!value) {
            joined = false;
            ending = null;
        }
        session = value;
        receivedAt = performance.now();
        draw();
        synchronize(true);
    }

    async function refresh() {
        if (room === null) return;
        const id = room;
        const stamp = revision;
        try {
            const res = await api(`/conversations/${id}/watch`);
            if (!res.ok) return;
            const value = await res.json();
            if (room === id && revision === stamp) adopt(value);
        } catch (_) {}
    }

    function setRoom(id, visible) {
        const visibilityChanged = panelVisible !== visible;
        panelVisible = visible;
        if (room === id) {
            if (visibilityChanged) draw();
            return;
        }
        revision += 1;
        room = id;
        adopt(null);
        refresh();
    }

    function onEvent(event) {
        if (event.type === 'watch_changed' && event.data.conversation_id === room) {
            revision += 1;
            adopt(event.data.watch);
        }
        if (event.type === 'voice_roster' && event.data.conversation_id === room) refresh();
    }

    async function command(data, show = false) {
        const id = room;
        if (id === null) return;
        const stamp = revision;
        try {
            const res = await api(`/conversations/${id}/watch`, 'POST', data);
            if (!res.ok) throw new Error(await errorText(res));
            const value = await res.json();
            if (room !== id) return;
            if (revision !== stamp && (!value || value.id !== session?.id)) return;
            if (show) joined = true;
            adopt(value);
        } catch (error) { $('#message-status').textContent = error.message; }
    }

    $('#watch-open').onclick = async () => {
        if (session && session.host !== myId) {
            joined = true;
            draw();
            return;
        }
        const id = room;
        const url = await BelkaUI.prompt({ title: 'Совместный просмотр', label: 'Ссылка на YouTube, Rutube или VK Видео', maxlength: 750 });
        if (!url || room !== id) return;
        try { await command({ action: 'load', video: parse(url.trim()) }, true); }
        catch (error) { $('#message-status').textContent = error.message; }
    };
    $('#watch-join').onclick = () => { joined = true; draw(); };
    $('#watch-hide').onclick = () => { joined = false; draw(); };
    $('#watch-stop').onclick = () => command({ action: 'stop' });
    $('#watch-play').onclick = () => {
        if (session) command({ action: 'sync', position: position(), playing: !session.playing });
    };
    $('#watch-seek').onsubmit = (event) => {
        event.preventDefault();
        if (session) command({ action: 'sync', position: Number($('#watch-time').value), playing: session.playing });
    };
    setInterval(() => synchronize(), 3500);
    return { setRoom, onEvent };
})();
