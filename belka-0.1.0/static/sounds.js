'use strict';

// Рингтон и уведомления играем через WebAudio-буферы: decodeAudioData
// приводит файл ровно к частоте системного устройства (AudioContext без
// заданной частоты), а loop у BufferSource бесшовный — HTMLAudioElement
// с файлом 44.1 КГц на 48-килогерцовом устройстве трещал на стыке цикла
// и ресемплилась браузером как попало.
const BelkaSounds = (() => {
    const button = document.getElementById('notification-sound');
    let muted = false;
    try { muted = localStorage.getItem('belka:sound-muted') === '1'; } catch (_) {}
    let ctx = null;
    let ringBuffer = null;
    let notifBuffer = null;
    // Собственные отправки не должны давать звук уведомления.
    let ownSendUntil = 0;
    let loading = null;
    let ringSource = null;
    let ringing = false;
    let lastNotice = 0;

    function ensureContext() {
        if (!ctx) ctx = new (window.AudioContext || window.webkitAudioContext)();
        return ctx;
    }

    function loadBuffers() {
        if (ringBuffer && notifBuffer) return Promise.resolve(true);
        loading ??= (async () => {
            const c = ensureContext();
            const ext = document.createElement('audio').canPlayType('audio/ogg; codecs=opus') ? 'ogg' : 'mp3';
            const load = async (name) => {
                // Ogg/MP3: если выбранный формат недоступен, пробуем другой,
                // иначе оба звука молчали из-за одного 404.
                for (const candidate of ext === 'ogg' ? ['ogg', 'mp3'] : ['mp3', 'ogg']) {
                    try {
                        const res = await fetch(`/${name}.${candidate}?v=2`);
                        if (!res.ok) continue;
                        return await c.decodeAudioData(await res.arrayBuffer());
                    } catch (error) {
                        console.warn('BelkaSounds:', name, candidate, error);
                    }
                }
                throw new Error(`звук ${name} недоступен`);
            };
            ringBuffer = await load('ring');
            notifBuffer = await load('notif');
            return true;
        })().catch((error) => { loading = null; console.warn('BelkaSounds load:', error); return false; });
        return loading;
    }

    async function startRingSource() {
        if (!ringing || muted || ringSource) return;
        if (!await loadBuffers() || !ringing || muted || ringSource) return;
        const c = ensureContext();
        await c.resume().catch(() => {});
        if (c.state !== 'running' || !ringing || muted || ringSource) return;
        const src = c.createBufferSource();
        src.buffer = ringBuffer;
        src.loop = true;
        const gain = c.createGain();
        gain.gain.value = 0.9;
        src.connect(gain);
        gain.connect(c.destination);
        src.start();
        ringSource = src;
    }

    function stopRingSource() {
        if (!ringSource) return;
        try { ringSource.stop(); } catch (_) {}
        ringSource.disconnect();
        ringSource = null;
    }

    function ring() {
        ringing = true;
        if (!muted) void startRingSource();
    }

    function stopRing() {
        ringing = false;
        stopRingSource();
    }

    async function notify() {
        if (Date.now() < ownSendUntil) return;
        if (muted || ringing || Date.now() - lastNotice < 800) return;
        lastNotice = Date.now();
        if (!await loadBuffers() || muted || ringing) return;
        const c = ensureContext();
        await c.resume().catch(() => {});
        if (c.state !== 'running' || muted || ringing) return;
        const src = c.createBufferSource();
        src.buffer = notifBuffer;
        const gain = c.createGain();
        gain.gain.value = 0.9;
        src.connect(gain);
        gain.connect(c.destination);
        src.start();
    }

    function render() {
        button.setAttribute('aria-pressed', String(muted));
        button.title = muted ? 'Включить звуки уведомлений' : 'Отключить звуки уведомлений';
    }

    button.onclick = () => {
        muted = !muted;
        try { localStorage.setItem('belka:sound-muted', muted ? '1' : '0'); } catch (_) {}
        if (muted) {
            stopRingSource();
        } else {
            void enable();
            if (ringing) ring();
        }
        render();
    };
    /** Явное включение звука в ответе на жест пользователя. */
    async function enable() {
        const c = ensureContext();
        await c.resume().catch(() => {});
        await loadBuffers();
        if (ringing && !ringSource) void startRingSource();
    }
    // Первый жест пользователя: создаём и РАЗБЛОКИРУЕМ контекст. Без resume()
    // здесь оба звука молчали, потому что позже resume звался уже вне жеста.
    document.addEventListener('pointerdown', () => {
        void enable();
    }, { capture: true });
    render();
    function suppressOwn(ms = 1500) { ownSendUntil = Date.now() + ms; }
    return { ring, stopRing, notify, suppressOwn };
})();
