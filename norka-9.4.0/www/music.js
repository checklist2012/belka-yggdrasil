/* Музыкальная панель: список формируется из аудиофайлов на USB-накопителе. */
(function () {
  'use strict';

  var drawer = document.getElementById('music-drawer');
  var backdrop = document.getElementById('music-backdrop');
  var audio = document.getElementById('music-audio');
  var list = document.getElementById('music-list');
  if (!drawer || !audio || !list) return;

  var tracks = [];
  var visibleTracks = [];
  var current = -1;
  var shuffled = false;
  var repeat = false;
  var loaded = false;
  var $ = function (id) { return document.getElementById(id); };

  function open() {
    drawer.classList.add('open');
    drawer.setAttribute('aria-hidden', 'false');
    backdrop.classList.add('open');
    document.body.classList.add('music-open');
    if (!loaded) loadTracks();
  }

  function close() {
    drawer.classList.remove('open');
    drawer.setAttribute('aria-hidden', 'true');
    backdrop.classList.remove('open');
    document.body.classList.remove('music-open');
  }

  function loadTracks() {
    list.innerHTML = '<p class="music-empty">Читаю аудиофайлы с флешки…</p>';
    return fetch('/api/music', { credentials: 'same-origin' })
      .then(function (response) {
        if (!response.ok) throw new Error('Не удалось получить список');
        return response.json();
      })
      .then(function (data) {
        tracks = Array.isArray(data.tracks) ? data.tracks : [];
        visibleTracks = tracks.slice();
        loaded = true;
        $('music-count').textContent = tracks.length + ' записей';
        renderList();
      })
      .catch(function () {
        list.innerHTML = '<p class="music-empty">Не удалось загрузить список. Проверьте подключение флешки.</p>';
        $('music-count').textContent = 'ошибка';
      });
  }

  function renderList() {
    list.textContent = '';
    if (!visibleTracks.length) {
      list.innerHTML = '<p class="music-empty">' + (tracks.length ? 'Ничего не найдено.' : 'Аудиофайлы не найдены.') + '</p>';
      return;
    }
    visibleTracks.forEach(function (track) {
      var index = tracks.indexOf(track);
      var button = document.createElement('button');
      button.type = 'button';
      button.className = 'music-item' + (index === current ? ' active' : '');
      button.setAttribute('aria-label', 'Воспроизвести ' + track.name);
      var mark = document.createElement('span');
      mark.className = 'music-item-mark';
      mark.textContent = index === current && !audio.paused ? '♫' : '♪';
      var copy = document.createElement('span');
      copy.className = 'music-item-copy';
      var title = document.createElement('strong');
      title.textContent = track.name || track.file || 'Без названия';
      var artist = document.createElement('small');
      artist.textContent = track.artist || 'Аудиозапись';
      copy.appendChild(title);
      copy.appendChild(artist);
      button.appendChild(mark);
      button.appendChild(copy);
      button.addEventListener('click', function () { playIndex(index); });
      list.appendChild(button);
    });
  }

  function playIndex(index, autoplay) {
    if (!tracks.length) return;
    current = (index + tracks.length) % tracks.length;
    var track = tracks[current];
    audio.src = track.url;
    $('music-title').textContent = track.name || track.file || 'Без названия';
    $('music-artist').textContent = track.artist || 'Аудиозапись';
    if (autoplay !== false) {
      audio.play().catch(function () {
        $('music-artist').textContent = 'Нажмите ▶, чтобы начать воспроизведение';
      });
    }
    renderList();
  }

  if (window.parent !== window && new URLSearchParams(location.search).get('belka_mode') === 'music') {
    var pendingTracks;
    window.norkaBelkaSelectTrack = async function (url) {
      if (!loaded) {
        if (!pendingTracks) pendingTracks = loadTracks().finally(function () { pendingTracks = null; });
        await pendingTracks;
      }
      var index = tracks.findIndex(function (track) { return track.url === url; });
      if (index < 0) return false;
      if (current !== index) playIndex(index, false);
      return true;
    };
  }

  function step(direction) {
    if (!tracks.length) return;
    var next = current < 0 ? 0 : (current + direction + tracks.length) % tracks.length;
    if (shuffled && direction > 0 && tracks.length > 1) {
      next = Math.floor(Math.random() * tracks.length);
      if (next === current) next = (next + 1) % tracks.length;
    }
    playIndex(next);
  }

  function timeText(value) {
    if (!isFinite(value) || value < 0) value = 0;
    var minutes = Math.floor(value / 60);
    var seconds = Math.floor(value % 60);
    return minutes + ':' + String(seconds).padStart(2, '0');
  }

  $('music-toggle').addEventListener('click', open);
  $('music-close').addEventListener('click', close);
  backdrop.addEventListener('click', close);
  $('music-play').addEventListener('click', function () {
    if (current < 0) { playIndex(0); return; }
    if (audio.paused) audio.play().catch(function () {});
    else audio.pause();
  });
  $('music-prev').addEventListener('click', function () {
    if (audio.currentTime > 3) audio.currentTime = 0;
    else step(-1);
  });
  $('music-next').addEventListener('click', function () { step(1); });
  $('music-shuffle').addEventListener('click', function () {
    shuffled = !shuffled;
    $('music-shuffle').classList.toggle('selected', shuffled);
  });
  $('music-repeat').addEventListener('click', function () {
    repeat = !repeat;
    audio.loop = repeat;
    $('music-repeat').classList.toggle('selected', repeat);
  });
  $('music-volume').addEventListener('input', function (event) {
    audio.volume = Number(event.target.value);
    localStorage.setItem('nk.music-volume', event.target.value);
  });
  $('music-seek').addEventListener('input', function (event) {
    if (audio.duration) audio.currentTime = Number(event.target.value) / 1000 * audio.duration;
  });
  $('music-filter').addEventListener('input', function (event) {
    var query = event.target.value.trim().toLocaleLowerCase();
    visibleTracks = tracks.filter(function (track) {
      return (track.name + ' ' + track.artist + ' ' + track.file).toLocaleLowerCase().includes(query);
    });
    renderList();
  });
  audio.addEventListener('timeupdate', function () {
    if (!audio.duration) return;
    $('music-time').textContent = timeText(audio.currentTime);
    $('music-duration').textContent = timeText(audio.duration);
    $('music-seek').value = String(Math.floor(audio.currentTime / audio.duration * 1000));
  });
  audio.addEventListener('play', function () {
    $('music-play').textContent = 'Ⅱ';
    $('music-play').setAttribute('aria-label', 'Пауза');
    renderList();
  });
  audio.addEventListener('pause', function () {
    $('music-play').textContent = '▶';
    $('music-play').setAttribute('aria-label', 'Воспроизвести');
    renderList();
  });
  audio.addEventListener('ended', function () {
    if (!repeat) step(1);
  });
  audio.addEventListener('error', function () {
    $('music-artist').textContent = 'Формат аудио не поддержан этим браузером';
  });
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape' && drawer.classList.contains('open')) close();
  });

  try {
    var savedVolume = localStorage.getItem('nk.music-volume');
    if (savedVolume !== null) {
      audio.volume = Number(savedVolume);
      $('music-volume').value = savedVolume;
    } else {
      audio.volume = 0.8;
    }
  } catch (_) {}
})();
