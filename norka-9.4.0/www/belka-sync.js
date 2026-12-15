/* Мост для страницы Norka, открытой внутри Belka. Воспроизведение остаётся в
   Norka: Belka присылает и принимает только состояние (время, пауза, скорость,
   номер страницы), а сама ничего не проигрывает.

   Рукопожатие устроено так, чтобы Belka могла отличить три разных случая:
     - мост есть, всё на месте   → norka-party-ready с present: true
     - мост есть, но не та страница → present: false и причина
     - моста нет вовсе           → Belka вообще ничего не получит
   Раньше любой из трёх случаев выглядел одинаково, и Belka писала «нужна
   сборка Norka с поддержкой Belka» даже когда проблема была в адресе, в https
   или в том, что открыта не та страница. */
(function () {
  'use strict';
  if (window.parent === window) return;
  const params = new URLSearchParams(location.search);
  const origin = params.get('belka_origin');
  const channel = params.get('belka_channel');
  const mode = params.get('belka_mode');
  if (!origin || !/^https?:\/\/[^/]+$/.test(origin) || origin === location.origin) return;
  // Канал — случайный идентификатор из Belka. Принимаем uuid и обычный hex,
  // чтобы смена формата на стороне Belka не ломала мост молча.
  if (!channel || !/^[0-9a-zA-Z._-]{8,64}$/.test(channel)) return;
  if (!['music', 'video', 'manga'].includes(mode)) return;

  const send = (type, data) => {
    try {
      window.parent.postMessage({ type, channel, ...data }, origin);
    } catch (_) {
      // Закрытая или уже выгруженная родительская страница — не ошибка.
    }
  };

  const audio = mode === 'music' ? document.getElementById('music-audio') : null;
  const video = mode === 'video' ? document.getElementById('np-v') : null;
  const media = audio || video;
  const manga = mode === 'manga' ? document.getElementById('reader') : null;
  const pages = manga ? manga.querySelectorAll('.rd-page') : null;

  if (!media && !manga) {
    // Мост жив, страница просто не та: например, открыли каталог вместо плеера.
    send('norka-party-ready', { present: false, mode, reason: 'no-player' });
    window.addEventListener('message', (event) => {
      if (event.source !== window.parent || event.origin !== origin) return;
      if (event.data && event.data.type === 'belka-party-ping') {
        send('norka-party-ready', { present: false, mode, reason: 'no-player' });
      }
    });
    return;
  }
  if (manga && !pages.length) {
    send('norka-party-ready', { present: false, mode, reason: 'no-pages' });
    return;
  }
  let latest = null;
  let applying = false;
  let pending = null;

  function snapshot() {
    if (manga) {
      // Scroll callbacks can be delayed in background tabs. Measure the actual page.
      let page = 1;
      let nearest = Infinity;
      for (let index = 0; index < pages.length; index += 1) {
        const bounds = pages[index].getBoundingClientRect();
        if (bounds.height === 0) continue;
        const distance = Math.abs(bounds.top);
        if (distance > nearest) break;
        nearest = distance;
        page = index + 1;
      }
      return { page };
    }
    const state = {
      position: media.currentTime || 0,
      paused: media.paused,
      rate: media.playbackRate || 1,
    };
    if (audio) {
      const source = audio.getAttribute('src');
      if (source) {
        const url = new URL(source, location.href);
        if (url.origin !== location.origin) return null;
        state.track = url.pathname + url.search;
      } else {
        state.track = '';
      }
    }
    return state;
  }

  function report() {
    const state = snapshot();
    if (state) send('norka-party-state', { state });
  }

  async function apply(state) {
    if (manga) {
      if (!Number.isInteger(state.page) || state.page === snapshot().page) return;
      pages[state.page - 1]?.scrollIntoView({ block: 'start', behavior: 'instant' });
      return;
    }
    if (audio) {
      if (typeof state.track !== 'string') return;
      if (!state.track) {
        audio.pause();
        return;
      }
      if (!await window.norkaBelkaSelectTrack?.(state.track)) return;
    }
    if (state.paused) media.pause();
    if (!media.readyState) {
      pending = state;
      return;
    }
    if (typeof state.paused !== 'boolean' || !Number.isFinite(state.position)
        || !Number.isFinite(state.rate) || state.rate < 0.25 || state.rate > 4) return;
    media.playbackRate = state.rate;
    const target = Math.max(0, Math.min(media.duration || Infinity, state.position));
    if (Math.abs(media.currentTime - target) > (state.paused ? 0.15 : 0.8)) media.currentTime = target;
    if (!state.paused && media.paused) {
      media.play().catch(() => send('norka-party-status', { blocked: true }));
    }
  }

  async function flush() {
    if (applying) return;
    applying = true;
    try {
      while (latest) {
        const state = latest;
        latest = null;
        pending = null;
        await apply(state);
      }
    } finally {
      applying = false;
    }
  }

  window.addEventListener('message', (event) => {
    if (event.source !== window.parent || event.origin !== origin
        || event.data?.channel !== channel) return;
    // Belka перепроверяет мост, если первый ready потерялся при загрузке iframe.
    if (event.data.type === 'belka-party-ping') {
      send('norka-party-ready', { present: true, mode });
      return;
    }
    if (event.data.type === 'belka-party-pause' && media) {
      latest = { ...snapshot(), paused: true };
      flush().catch(() => {});
      return;
    }
    if (event.data.type !== 'belka-party-apply' || !event.data.state || typeof event.data.state !== 'object') return;
    latest = event.data.state;
    flush().catch(() => {});
  });
  media?.addEventListener('loadedmetadata', () => {
    if (pending && !latest) latest = pending;
    flush().catch(() => {});
  });
  for (const name of ['play', 'pause', 'seeked', 'ratechange']) media?.addEventListener(name, report);
  if (manga) {
    let scrollTimer;
    window.addEventListener('scroll', () => {
      clearTimeout(scrollTimer);
      scrollTimer = setTimeout(report, 180);
    }, { passive: true });
  }
  setInterval(report, 2500);
  send('norka-party-ready', { present: true, mode });
  report();
})();
