/* Общие интерфейсные мелочи и переходы без перезагрузки документа. */
(function () {
  'use strict';

  var main = document.getElementById('main');
  if (!main) return;
  var navigationId = 0;
  var accentInput = document.getElementById('norka-accent');
  // Акцент папки задаёт админ на сервере (страница приходит с готовым
  // --accent), а выбор пользователя в шапке хранится локально именно для
  // этой папки. Раньше при отсутствии локального значения сюда ставился
  // белый — и серверный цвет папки перекрывался на каждой странице.
  function accentScope() {
    var path = location.pathname;
    if (/^\/(w|c)\//.test(path)) path = path.replace(/\/[^/]*$/, '');
    return path || '/';
  }
  function serverAccent() {
    try {
      var value = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim();
      if (/^#[a-f0-9]{6}$/i.test(value)) return value;
    } catch (_) {}
    return '#ffffff';
  }
  function applyAccent(value) {
    if (!/^#[a-f0-9]{6}$/i.test(value || '')) value = serverAccent();
    var luminance = value.slice(1).match(/../g).reduce(function (sum, byte, index) {
      var c = parseInt(byte, 16) / 255;
      var linear = c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
      return sum + linear * [0.2126, 0.7152, 0.0722][index];
    }, 0);
    document.documentElement.style.setProperty('--accent', value);
    document.documentElement.style.setProperty('--accent-ink', luminance >= 0.179 ? '#000000' : '#ffffff');
    if (accentInput) accentInput.value = value;
    document.dispatchEvent(new CustomEvent('norka-accent', { detail: value }));
  }
  function initAccent() {
    var saved = null;
    try { saved = localStorage.getItem('norka:accent:' + accentScope()); } catch (_) {}
    applyAccent(saved);
  }
  if (accentInput) {
    initAccent();
    accentInput.addEventListener('input', function () {
      applyAccent(accentInput.value);
      try { localStorage.setItem('norka:accent:' + accentScope(), accentInput.value); } catch (_) {}
    });
  }

  async function showPage(url, documentText, pushHistory) {
    var parsed = new DOMParser().parseFromString(documentText, 'text/html');
    var incoming = parsed.getElementById('main');
    if (!incoming) throw new Error('В ответе нет содержимого страницы');

    if (typeof window.norkaPageCleanup === 'function') {
      try { window.norkaPageCleanup(); } catch (_) {}
      window.norkaPageCleanup = null;
    }

    var pageScripts = Array.prototype.slice.call(incoming.querySelectorAll('script[src]'))
      .map(function (script) { return script.getAttribute('src'); });
    incoming.querySelectorAll('script').forEach(function (script) { script.remove(); });
    main.innerHTML = incoming.innerHTML;

    var musicWasOpen = document.body.classList.contains('music-open');
    document.body.className = parsed.body.className;
    if (musicWasOpen) document.body.classList.add('music-open');
    ['data-speed', 'data-density', 'data-blur'].forEach(function (key) {
      if (parsed.body.hasAttribute(key)) document.body.setAttribute(key, parsed.body.getAttribute(key));
      else document.body.removeAttribute(key);
    });
    document.title = parsed.title;

    var incomingVars = parsed.getElementById('page-vars');
    var currentVars = document.getElementById('page-vars');
    if (incomingVars && currentVars) currentVars.textContent = incomingVars.textContent;
    // Новая папка — новый серверный акцент, если пользователь для неё
    // локально ничего не выбирал.
    document.documentElement.style.removeProperty('--accent');
    initAccent();

    var oldSearch = document.querySelector('.find input');
    var newSearch = parsed.querySelector('.find input');
    if (oldSearch && newSearch) oldSearch.value = newSearch.value;

    if (pushHistory) history.pushState({ norka: true }, '', url);
    window.scrollTo(0, 0);

    for (var i = 0; i < pageScripts.length; i++) {
      await new Promise(function (resolve) {
        var script = document.createElement('script');
        script.src = new URL(pageScripts[i], url).href;
        script.async = false;
        script.onload = function () { script.remove(); resolve(); };
        script.onerror = function () { script.remove(); resolve(); };
        document.body.appendChild(script);
      });
    }
    document.dispatchEvent(new CustomEvent('norka:page-ready'));
  }

  async function navigate(url, pushHistory) {
    var requestId = ++navigationId;
    try {
      var response = await fetch(url, {
        credentials: 'same-origin',
        headers: { 'X-Requested-With': 'Norka' }
      });
      if (!response.ok) throw new Error('HTTP ' + response.status);
      var html = await response.text();
      if (requestId !== navigationId) return;
      await showPage(response.url || url, html, pushHistory);
    } catch (error) {
      // Если роутер временно недоступен, обычная загрузка остаётся запасным путём.
      if (pushHistory) location.assign(url);
      else console.warn('Не удалось восстановить страницу:', error);
    }
  }

  window.norkaNavigate = function (url) { navigate(url, true); };

  document.addEventListener('click', function (event) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    var link = event.target.closest('a[href]');
    if (!link || link.hasAttribute('download') || link.target || link.origin !== location.origin) return;
    var url = new URL(link.href);
    if (/^\/(f|s|sub|cbz|cinfo|z|api)(\/|$)/.test(url.pathname)) return;
    if (url.hash && url.pathname === location.pathname) return;
    event.preventDefault();
    navigate(url.href, true);
  });

  document.addEventListener('submit', function (event) {
    var form = event.target;
    if (!(form instanceof HTMLFormElement) || form.target || form.dataset.nativeSubmit === 'true') return;
    var action = new URL(form.action || location.href, location.href);
    if (action.origin !== location.origin) return;

    var method = (form.method || 'get').toUpperCase();
    if (method === 'GET') {
      event.preventDefault();
      var query = new URLSearchParams(new FormData(form)).toString();
      action.search = query;
      navigate(action.href, true);
      return;
    }
    if (method !== 'POST' || !action.pathname.startsWith('/admin/')) return;

    event.preventDefault();
    var body = new URLSearchParams(new FormData(form));
    fetch(action.href, {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8',
        'X-Requested-With': 'Norka'
      },
      body: body.toString()
    }).then(function (response) {
      if (!response.ok) throw new Error('HTTP ' + response.status);
      return response.text().then(function (html) {
        return showPage(response.url || action.href, html, true);
      });
    }).catch(function () {
      // Отправка обычной формой надёжнее, если fetch/сеть не сработали.
      form.dataset.nativeSubmit = 'true';
      form.submit();
    });
  });

  window.addEventListener('popstate', function () { navigate(location.href, false); });

  // "/" ставит курсор в поиск, не перехватывая ввод в текстовых полях.
  document.addEventListener('keydown', function (event) {
    if (event.key !== '/') return;
    var tag = (event.target.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select') return;
    var search = document.querySelector('.find input');
    if (search) { search.focus(); event.preventDefault(); }
  });

  document.addEventListener('error', function (event) {
    var image = event.target;
    if (!image || !image.classList || !image.classList.contains('rd-page')) return;
    image.style.minHeight = '120px';
    image.alt = 'страница не открылась';
  }, true);
})();
