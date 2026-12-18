'use strict';
// Применяем сохранённую тему до отрисовки страницы, чтобы не мигала светлая тема.
try {
    const accent = localStorage.getItem('belka:accent-v2');
    if (/^#[0-9a-f]{6}$/i.test(accent || '')) document.documentElement.style.setProperty('--accent', accent);
    if (localStorage.getItem('belka:square') === '1') document.body.classList.add('square-ui');
} catch (_) {}
