/* Читалка CBZ: полноэкранный режим, тихий счётчик и листание клавишами. */
(function () {
  'use strict';

  var box = document.getElementById('reader');
  if (!box) return;
  var pages = Array.prototype.slice.call(box.querySelectorAll('.rd-page'));
  var current = document.getElementById('rd-cur');
  var count = document.getElementById('reader-count');
  var fullButton = document.getElementById('reader-fs');
  if (!pages.length) return;

  var hideTimer = null;
  var activeIndex = 0;

  function update() {
    var best = 0;
    var distance = Infinity;
    for (var i = 0; i < pages.length; i++) {
      var rect = pages[i].getBoundingClientRect();
      var d = Math.abs(rect.top);
      if (d < distance) { distance = d; best = i; }
    }
    activeIndex = best;
    if (current) current.textContent = String(best + 1);
  }

  function showControls() {
    box.classList.add('reader-awake');
    clearTimeout(hideTimer);
    hideTimer = setTimeout(function () { box.classList.remove('reader-awake'); }, 1800);
  }

  /* Полный экран запрашиваем у <html>, а не у #reader. Причина: панель музыки
     (#music-drawer) и её подложка живут в <body>; в режиме, где вселенным
     элементом выбран #reader, браузер рисует только его и потомков, поэтому
     восьмушка открывала панель за кадром — клик срабатывал, звука не было
     видно и нечего было нажимать. На <html> в кадр попадает весь документ. */
  function fullscreenTarget() {
    return document.documentElement || box;
  }

  function isReaderFullscreen() {
    var element = document.fullscreenElement || document.webkitFullscreenElement;
    return !!element && element === fullscreenTarget();
  }

  function fullscreen() {
    if (isReaderFullscreen()) {
      var exit = document.exitFullscreen || document.webkitExitFullscreen;
      if (exit) {
        var result = exit.call(document);
        if (result && result.catch) result.catch(function () {});
      }
      return;
    }
    var target = fullscreenTarget();
    var enter = target.requestFullscreen || target.webkitRequestFullscreen || box.requestFullscreen;
    if (enter) {
      var started = enter.call(target);
      if (started && started.catch) started.catch(function () { showControls(); });
    } else {
      showControls();
    }
  }

  function goTo(index) {
    index = Math.max(0, Math.min(pages.length - 1, index));
    pages[index].scrollIntoView({ behavior: 'smooth', block: 'start' });
    showControls();
  }

  var onScroll = update;
  var onResize = update;
  window.addEventListener('scroll', onScroll, { passive: true });
  window.addEventListener('resize', onResize, { passive: true });
  if (fullButton) fullButton.addEventListener('click', fullscreen);

  /* Восьмушка открывает панель музыки из общего макета. Панель одна на всю
     страницу (#music-drawer), поэтому второй плеер здесь не заводим: просто
     нажимаем её же кнопку. Если панель уже открыта — повторное нажатие её не
     закрывает. */
  var musicButton = document.getElementById('reader-music');
  if (musicButton) {
    musicButton.addEventListener('click', function (event) {
      event.preventDefault();
      event.stopPropagation();
      var drawer = document.getElementById('music-drawer');
      if (drawer && drawer.classList.contains('open')) return;
      var toggle = document.getElementById('music-toggle');
      if (toggle) toggle.click();
    });
  }
  box.addEventListener('pointermove', showControls, { passive: true });
  box.addEventListener('touchstart', showControls, { passive: true });

  var onFullscreenChange = function () {
    var inside = isReaderFullscreen();
    if (fullButton) {
      fullButton.textContent = inside ? '×' : '⛶';
      fullButton.setAttribute('aria-label', inside ? 'Выйти из полноэкранного режима' : 'На весь экран');
    }
    document.body.classList.toggle('reader-fullscreen', inside);
    showControls();
    update();
  };
  document.addEventListener('fullscreenchange', onFullscreenChange);
  document.addEventListener('webkitfullscreenchange', onFullscreenChange);

  var onKeydown = function (event) {
    var tag = (event.target.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select') return;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown' || event.key === 'PageDown') {
      goTo(activeIndex + 1);
      event.preventDefault();
    } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp' || event.key === 'PageUp') {
      goTo(activeIndex - 1);
      event.preventDefault();
    } else if (event.key.toLowerCase() === 'f') {
      fullscreen();
      event.preventDefault();
    }
  };
  document.addEventListener('keydown', onKeydown);

  window.norkaPageCleanup = function () {
    clearTimeout(hideTimer);
    window.removeEventListener('scroll', onScroll);
    window.removeEventListener('resize', onResize);
    document.removeEventListener('fullscreenchange', onFullscreenChange);
    document.removeEventListener('webkitfullscreenchange', onFullscreenChange);
    document.removeEventListener('keydown', onKeydown);
    if (isReaderFullscreen()) document.exitFullscreen().catch(function () {});
  };

  update();
  showControls();
})();
