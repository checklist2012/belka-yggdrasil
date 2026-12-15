/* norka — админка: цвет, ползунки, защита от двойной отправки. */
(function () {
  'use strict';

  // Поле цвета и текстовое поле hex — одно и то же значение в двух видах.
  var color = document.getElementById('accent');
  var hex = document.getElementById('accenthex');

  function norm(v) {
    v = (v || '').trim().toLowerCase();
    if (!v.startsWith('#')) v = '#' + v;
    return v;
  }

  if (color && hex) {
    color.addEventListener('input', function () { hex.value = color.value; });
    hex.addEventListener('input', function () {
      var v = norm(hex.value);
      if (/^#[0-9a-f]{6}$/.test(v)) color.value = v;
    });
  }

  var reset = document.querySelector('[data-reset-accent]');
  if (reset) {
    reset.addEventListener('click', function () {
      // Пустая строка в поле значит «взять цвет темы».
      if (hex) hex.value = '';
      if (color) color.value = getComputedStyle(document.documentElement)
        .getPropertyValue('--accent').trim() || '#ff3355';
    });
  }

  // Ползунки показывают число рядом с подписью.
  document.querySelectorAll('input[type=range]').forEach(function (r) {
    var out = document.querySelector('[data-out="' + r.name + '"]');
    if (!out) return;
    var upd = function () { out.textContent = r.value; };
    r.addEventListener('input', upd);
    upd();
  });

  // Двойная отправка формы даёт два сохранения подряд; на медленном
  // роутере второе приходит, когда первое ещё пишет файл.
  document.querySelectorAll('form').forEach(function (f) {
    f.addEventListener('submit', function () {
      var btn = f.querySelector('button[type=submit]');
      if (!btn) return;
      setTimeout(function () { btn.disabled = true; }, 0);
      setTimeout(function () { btn.disabled = false; }, 4000);
    });
  });
})();
