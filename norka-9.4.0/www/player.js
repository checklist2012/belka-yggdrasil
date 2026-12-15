/* Нативный плеер оригинальных файлов. Сервер не запускает ffmpeg. */
(function () {
  'use strict';

  var root = document.getElementById('np');
  var video = document.getElementById('np-v');
  if (!root || !video) return;
  var $ = function (id) { return document.getElementById(id); };
  var source = '/s/' + root.getAttribute('data-rel');
  var next = root.getAttribute('data-next') || '';
  var playButton = $('np-play');
  var message = $('np-msg');
  var ccButton = $('np-cc');
  var ccMenu = $('np-ccmenu');
  var audioButton = $('np-audio');
  var audioMenu = $('np-audiomenu');
  var audioOptions = $('np-audio-options');
  var audioEmpty = $('np-audio-empty');
  var speedButton = $('np-speed');
  var started = false;
  var savedVolume = 0.5;
  var currentSubtitleUrl = '';
  var currentSubtitleStyled = false;
  var userMuted = false;
  var preferredAudio = audioOptions && audioOptions.querySelector('[data-preferred="1"]:not([data-index="0"])');
  var captionRevision = 0;
  var assTextCache = new Map();
  function fetchAssText(url) {
    if (!assTextCache.has(url)) {
      if (assTextCache.size > 40) assTextCache.delete(assTextCache.keys().next().value);
      assTextCache.set(url, fetch(url + '&format=ass').then(function (res) {
        if (!res.ok) throw new Error('ASS');
        return res.text();
      }).catch(function (err) { assTextCache.delete(url); throw err; }));
    }
    return assTextCache.get(url);
  }
  var subtitleSelected = false;
  var styledCaptions = null;
  var assLibrary = null;

  function timeText(value) {
    if (!isFinite(value) || value < 0) value = 0;
    var seconds = Math.floor(value);
    var hours = Math.floor(seconds / 3600);
    var minutes = Math.floor((seconds % 3600) / 60);
    var remainder = seconds % 60;
    return hours ? hours + ':' + String(minutes).padStart(2, '0') + ':' + String(remainder).padStart(2, '0')
      : minutes + ':' + String(remainder).padStart(2, '0');
  }

  function tell(text, linkText, linkHref) {
    if (!message) return;
    message.textContent = text + ' ';
    if (linkText && linkHref) {
      var link = document.createElement('a');
      link.href = linkHref;
      link.textContent = linkText;
      link.className = 'player-fallback-link';
      link.download = (root.dataset.path || 'video').split('/').pop();
      message.appendChild(link);
    }
    message.hidden = false;
    message.classList.add('bad');
  }

  function toggle() {
    if (video.paused) {
      if (preferredAudio && !started) {
        var firstTrack = preferredAudio;
        preferredAudio = null;
        if (firstTrack.dataset.kind === 'audio') selectAudio(firstTrack);
      }
      $('np-big').hidden = true;
      message.hidden = true;
      video.play().catch(function () {
        $('np-big').hidden = false;
        tell('Не удалось начать воспроизведение. Нажмите ещё раз или откройте оригинал.', 'Открыть файл', '/f/' + root.getAttribute('data-rel'));
      });
    } else {
      video.pause();
    }
  }

  function update() {
    var duration = isFinite(video.duration) ? video.duration : 0;
    var position = video.currentTime || 0;
    $('np-cur').textContent = timeText(position);
    $('np-dur').textContent = timeText(duration);
    var progress = duration ? position / duration * 100 : 0;
    $('np-fill').style.width = progress + '%';
    $('np-knob').style.left = progress + '%';
    if (video.buffered.length && duration) {
      var end = video.buffered.end(video.buffered.length - 1);
      $('np-buf').style.width = Math.min(100, end / duration * 100) + '%';
    }
    playButton.textContent = video.paused ? '▶' : 'Ⅱ';
    $('np-volfill').style.width = (userMuted ? 0 : video.volume * 100) + '%';
  }

  function seekAt(event) {
    var rect = $('np-seek').getBoundingClientRect();
    var ratio = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    if (isFinite(video.duration)) video.currentTime = ratio * video.duration;
  }

  function fullscreen() {
    if (document.fullscreenElement) document.exitFullscreen().catch(function () {});
    else if (root.requestFullscreen) root.requestFullscreen().catch(function () {});
    else if (video.webkitEnterFullscreen) video.webkitEnterFullscreen();
  }

  /* Позиционный фолбэк рендера ASS: когда SubtitlesOctopus недоступен
     (воркер не поднялся), раньше оставался голый WebVTT и все реплики
     падали вниз стопкой, а одновременные просто перекрывались.
     Здесь реплики с \an8/\pos/\move ставятся туда, куда их ставил автор. */
  var customSubsEl = null;
  var customRaf = 0;
  var customCues = [];

  function disposeCustomSubtitles() {
    if (customRaf) cancelAnimationFrame(customRaf);
    customRaf = 0;
    customCues = [];
    customSubsEl?.remove();
    customSubsEl = null;
  }

  function parseAssTime(value) {
    var m = /^(\d+):(\d+):(\d+)\.(\d+)$/.exec((value || '').trim());
    if (!m) return null;
    return Number(m[1]) * 3600 + Number(m[2]) * 60 + Number(m[3]) + Number(m[4]) / 100;
  }

  function parseAssForPositioning(text) {
    var playResX = 384, playResY = 288;
    var xr = /PlayResX:\s*(\d+)/.exec(text); if (xr) playResX = Number(xr[1]);
    var yr = /PlayResY:\s*(\d+)/.exec(text); if (yr) playResY = Number(yr[1]);
    var format = ['Layer', 'Start', 'End', 'Style', 'Name', 'MarginL', 'MarginR', 'MarginV', 'Effect', 'Text'];
    var cues = [];
    var inEvents = false;
    for (const line of text.replace(/\r\n/g, '\n').split('\n')) {
      var trimmed = line.trim();
      if (trimmed.startsWith('[')) { inEvents = trimmed.toLowerCase() === '[events]'; continue; }
      if (!inEvents) continue;
      if (trimmed.startsWith('Format:')) {
        var fields = trimmed.slice(7).split(',').map((f) => f.trim().toLowerCase());
        if (fields.includes('start') && fields.includes('text')) format = trimmed.slice(7).split(',').map((f) => f.trim());
        continue;
      }
      if (!trimmed.startsWith('Dialogue:')) continue;
      var get = (name) => {
        var at = format.findIndex((f) => f.toLowerCase() === name);
        return at >= 0 ? (parts[at] ?? '') : '';
      };
      var textAt = format.findIndex((f) => f.toLowerCase() === 'text');
      if (textAt < 0) continue;
      // splitn вручную: Text последний и может содержать запятые.
      var parts = [];
      var raw = trimmed.slice(9);
      var collected = [];
      var rest = raw;
      for (var i = 0; i < textAt; i++) {
        var comma = rest.indexOf(',');
        if (comma < 0) { collected = null; break; }
        collected.push(rest.slice(0, comma));
        rest = rest.slice(comma + 1);
      }
      if (!collected) continue;
      collected.push(rest);
      parts = collected;
      var start = parseAssTime(get('start'));
      var end = parseAssTime(get('end'));
      if (start === null || end === null) continue;
      var body = get('text');
      var an = 2, pos = null, move = null;
      var tagMatch = body.match(/\{([^}]*)\}/g) || [];
      for (const tag of tagMatch) {
        var anm = /\\an([1-9])/.exec(tag); if (anm) an = Number(anm[1]);
        var pom = /\\pos\(\s*([\d.]+)\s*,\s*([\d.]+)\s*\)/.exec(tag);
        if (pom) pos = [Number(pom[1]), Number(pom[2])];
        var mom = /\\move\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+)\s*,\s*([\d.]+))?\s*\)/.exec(tag);
        if (mom) move = mom;
      }
      var clean = body.replace(/\{[^}]*\}/g, '').replace(/\\N|\\n/g, '\n').replace(/\\h/g, ' ').trim();
      if (!clean) continue;
      cues.push({ start, end, text: clean, an, pos, move, playResX, playResY });
    }
    return cues;
  }

  function applyPositionedSubtitles(url) {
    var revision = captionRevision;
    fetch(url + '&format=ass').then((res) => {
      if (!res.ok) throw new Error('ASS');
      return res.text();
    }).then((text) => {
      if (revision !== captionRevision || !root.isConnected) return;
      customCues = parseAssForPositioning(text);
      if (!customCues.length) throw new Error('empty');
      disposeCustomSubtitles();
      // disposeCustomSubtitles сбросил cues — переустанавливаем после чистки.
      customCues = parseAssForPositioning(text);
      customSubsEl = document.createElement('div');
      customSubsEl.className = 'np-subs-custom';
      root.appendChild(customSubsEl);
      var nodes = new Map();
      var lastSignature = '';
      var tick = () => {
        if (revision !== captionRevision || !customSubsEl?.isConnected) return;
        customRaf = requestAnimationFrame(tick);
        var now = video.currentTime || 0;
        // Окно кандидатов: реплики отсортированы, идём бинарным поиском
        // к первой ещё не кончившейся и дальше только пока не началась следующая.
        var lo = 0, hi = customCues.length;
        while (lo < hi) {
          var mid = (lo + hi) >> 1;
          if (customCues[mid].end <= now) lo = mid + 1; else hi = mid;
        }
        var active = new Set();
        var signature = '';
        for (var ci = lo; ci < customCues.length; ci++) {
          var cue = customCues[ci];
          if (cue.start > now) break;
          if (now >= cue.end) continue;
          signature += ci + (cue.move ? ':' + Math.round(now * 10) : '') + ';';
          active.add(cue);
          var node = nodes.get(cue);
          if (!node) {
            node = document.createElement('div');
            node.className = 'np-subs-cue';
            node.textContent = cue.text;
            nodes.set(cue, node);
            customSubsEl.appendChild(node);
          }
          var x = null, y = null;
          if (cue.move) {
            var m = cue.move;
            var t1 = m[5] ? Number(m[5]) / 1000 : cue.start;
            var t2 = m[6] ? Number(m[6]) / 1000 : cue.end;
            var k = t2 > t1 ? Math.max(0, Math.min(1, (now - t1) / (t2 - t1))) : 1;
            x = Number(m[1]) + (Number(m[3]) - Number(m[1])) * k;
            y = Number(m[2]) + (Number(m[4]) - Number(m[2])) * k;
          } else if (cue.pos) {
            x = cue.pos[0]; y = cue.pos[1];
          }
          if (x !== null) {
            node.style.left = `${(x / cue.playResX) * 100}%`;
            node.style.top = `${(y / cue.playResY) * 100}%`;
            node.style.transform = 'translate(-50%,-50%)';
            node.style.textAlign = 'center';
          } else {
            var col = (cue.an - 1) % 3; // 0 слева, 1 центр, 2 справа
            var rowPos = Math.floor((cue.an - 1) / 3); // 0 низ, 1 середина, 2 верх
            node.style.top = rowPos === 2 ? '4%' : rowPos === 1 ? '50%' : '';
            node.style.bottom = rowPos === 0 ? '4%' : '';
            node.style.transform = rowPos === 1 ? 'translateY(-50%)' : '';
            if (col === 0) { node.style.left = '3%'; node.style.transform += ' translateX(0)'; node.style.textAlign = 'left'; }
            else if (col === 2) { node.style.right = '3%'; node.style.left = ''; node.style.textAlign = 'right'; }
            else { node.style.left = '50%'; node.style.transform += ' translateX(-50%)'; node.style.textAlign = 'center'; }
          }
        }
        if (signature === lastSignature) return;
        lastSignature = signature;
        for (const [cue, node] of nodes) {
          if (!active.has(cue)) { node.remove(); nodes.delete(cue); }
        }
      };
      customRaf = requestAnimationFrame(tick);
    }).catch(() => {
      if (revision === captionRevision) applySubtitle(url, false, null);
    });
  }

  function applySubtitle(url, styled, nativeTrack) {
    var revision = ++captionRevision;
    disposeCustomSubtitles();
    if (styledCaptions) {
      if (styledCaptions.worker) styledCaptions.dispose();
      styledCaptions = null;
    }
    currentSubtitleUrl = url || '';
    currentSubtitleStyled = Boolean(styled && url);
    video.querySelectorAll('track[data-norka-external]').forEach(function (track) { track.remove(); });
    if (video.textTracks) {
      for (var i = 0; i < video.textTracks.length; i++) {
        var track = video.textTracks[i];
        track.mode = track === nativeTrack ? 'showing' : 'disabled';
      }
    }
    if (!url) {
      if (ccButton) ccButton.classList.toggle('on', Boolean(nativeTrack));
      return;
    }
    if (styled && window.Worker) {
      assLibrary = assLibrary || new Promise(function (resolve, reject) {
        if (window.SubtitlesOctopus) { resolve(); return; }
        var script = document.createElement('script');
        script.src = '/www/ass/subtitles-octopus.js';
        script.onload = resolve;
        script.onerror = reject;
        document.head.appendChild(script);
      });
      Promise.all([assLibrary, fetchAssText(url)]).then(function (result) {
        if (revision !== captionRevision || !root.isConnected) return;
        styledCaptions = new window.SubtitlesOctopus({
          video: video, subContent: result[1], targetFps: 24,
          workerUrl: '/www/ass/subtitles-octopus-worker.js',
          legacyWorkerUrl: '/www/ass/subtitles-octopus-worker-legacy.js',
          fallbackFont: '/www/ass/Fallback.ttf',
          onError: function () {
            setTimeout(function () { if (revision === captionRevision) applyPositionedSubtitles(url); }, 0);
          }
        });
        if (ccButton) ccButton.classList.add('on');
      }).catch(function () { if (revision === captionRevision) applyPositionedSubtitles(url); });
      return;
    }
    var element = document.createElement('track');
    element.kind = 'subtitles';
    element.label = 'Субтитры';
    element.srclang = 'ru';
    element.dataset.norkaExternal = '1';
    element.src = url;
    element.addEventListener('load', function () {
      if (revision === captionRevision) element.track.mode = 'showing';
    });
    element.addEventListener('error', function () {
      if (revision !== captionRevision) return;
      tell('Субтитры не загрузились или их формат не поддержан.');
      if (ccButton) ccButton.classList.remove('on');
    });
    video.appendChild(element);
    element.track.mode = 'showing';
    if (ccButton) ccButton.classList.add('on');
  }

  function refreshEmbeddedSubtitles() {
    if (!ccMenu) return;
    ccMenu.querySelectorAll('.cc-item.native').forEach(function (item) { item.remove(); });
    if (!ccMenu.querySelector('.embedded-sub[data-url]')) {
      var external = video.querySelector('track[data-norka-external]');
      var tracks = video.textTracks;
      for (var i = 0; tracks && i < tracks.length; i++) {
        var track = tracks[i];
        if (external && track === external.track) continue;
        if (track.kind !== 'subtitles' && track.kind !== 'captions') continue;
        var item = document.createElement('button');
        item.type = 'button';
        item.className = 'cc-item native' + (track.mode === 'showing' ? ' cur' : '');
        item.nativeTrack = track;
        item.textContent = track.label || track.language || ('Встроенные · дорожка ' + (i + 1));
        ccMenu.appendChild(item);
      }
    }
    var available = ccMenu.querySelectorAll('.cc-item[data-url]:not([data-url=""]), .cc-item.native');
    if (ccButton) ccButton.textContent = available.length ? 'CC ' + available.length : 'CC';
    var empty = ccMenu.querySelector('.cc-empty');
    if (empty) empty.hidden = available.length > 0 || Boolean(ccMenu.querySelector('.cc-item.off'));
    if (!subtitleSelected && available.length) selectSubtitle(available[0]);
  }

  function selectSubtitle(item) {
    subtitleSelected = true;
    ccMenu.querySelectorAll('.cc-item').forEach(function (button) { button.classList.remove('cur'); });
    item.classList.add('cur');
    applySubtitle(item.dataset.url, item.hasAttribute('data-ass'), item.nativeTrack);
  }

  function refreshAudioTracks() {
    if (!audioOptions || !audioEmpty) return;
    audioOptions.querySelectorAll('.native-audio').forEach(function (item) { item.remove(); });
    var listedTracks = audioOptions.querySelectorAll('.audio-option[data-url]').length;
    var tracks;
    try { tracks = video.audioTracks; } catch (_) { tracks = null; }
    // Метаданные ffprobe дают полный список даже в браузерах без AudioTrackList.
    // Нативный список используем как запасной вариант, если сервер его не смог получить.
    if (!listedTracks && tracks && tracks.length) for (var i = 0; i < tracks.length; i++) {
      (function (index) {
        var track = tracks[index];
        var item = document.createElement('button');
        item.type = 'button';
        item.className = 'cc-item audio-option native-audio' + (track.enabled ? ' cur' : '');
        var label = track.label || track.language || ('Озвучка ' + (index + 1));
        item.textContent = label;
        item.addEventListener('click', function () {
          for (var j = 0; j < tracks.length; j++) tracks[j].enabled = (j === index);
          audioOptions.querySelectorAll('.cc-item').forEach(function (button) { button.classList.remove('cur'); });
          item.classList.add('cur');
          audioMenu.hidden = true;
        });
        audioOptions.appendChild(item);
      })(i);
    }
    var count = audioOptions.querySelectorAll('.audio-option').length;
    audioEmpty.hidden = count > 0;
    audioEmpty.textContent = 'Браузер не предоставил список встроенных озвучек';
    audioButton.title = count ? ('Озвучки · ' + count) : 'Список озвучек недоступен';
    audioButton.textContent = count ? ('♫ ' + count) : '♫';
  }

  /* ── встроенная озвучка без ffmpeg ───────────────────────────────────────
     Когда на устройстве нет ffmpeg, сервер не может переложить контейнер.
     Тогда дорожка вынимается нативно и приходит как обычный аудиофайл
     (/atrack/). Играем её отдельным <audio>, а видео глушим — иначе звучали
     бы две дорожки сразу. Синхронизация держится по timeupdate и seeks:
     расхождение больше четверти секунды поправляем принудительно. */
  var trackAudio = null;

  function setMuted(muted) {
    userMuted = muted;
    video.muted = muted || !!trackAudio;
    if (trackAudio) trackAudio.muted = muted;
  }

  function ensureTrackAudio() {
    if (trackAudio) return trackAudio;
    trackAudio = document.createElement('audio');
    trackAudio.preload = 'auto';
    trackAudio.className = 'np-track-audio';
    root.appendChild(trackAudio);

    var sync = function () {
      if (!trackAudio || !trackAudio.src || trackAudio.readyState < 1 || trackAudio.seeking) return;
      var drift = Math.abs((trackAudio.currentTime || 0) - video.currentTime);
      if (drift > 0.45) {
        try { trackAudio.currentTime = video.currentTime; } catch (_) {}
      }
    };
    function playTrack() {
      sync();
      if (trackAudio && trackAudio.src && !video.paused && !video.seeking && video.readyState >= 2) {
        trackAudio.play().catch(function () {});
      }
    }
    function pauseTrack() {
      if (trackAudio) trackAudio.pause();
    }
    if (!root._norkaTrackEvents) {
      root._norkaTrackEvents = true;
      ['playing', 'seeked'].forEach(function (name) { video.addEventListener(name, playTrack); });
      ['pause', 'waiting', 'seeking', 'ended'].forEach(function (name) { video.addEventListener(name, pauseTrack); });
      video.addEventListener('timeupdate', sync);
      video.addEventListener('ratechange', function () {
        if (trackAudio) trackAudio.playbackRate = video.playbackRate;
      });
      video.addEventListener('volumechange', function () {
        if (trackAudio) trackAudio.volume = video.volume;
      });
    }
    trackAudio.addEventListener('loadedmetadata', playTrack);
    trackAudio.addEventListener('error', function () {
      var failed = this.src;
      dropTrackAudio();
      fetch(failed, { headers: { Range: 'bytes=0-0' } }).then(function (response) {
        return response.ok ? 'Браузер не смог открыть выбранную озвучку.' : response.text();
      }).catch(function () { return 'Озвучка не загрузилась.'; }).then(function (reason) {
        if (!trackAudio) tell(reason || 'Озвучка недоступна.');
      });
    });
    return trackAudio;
  }

  function dropTrackAudio() {
    if (!trackAudio) return;
    trackAudio.pause();
    trackAudio.removeAttribute('src');
    trackAudio.load();
    trackAudio.remove();
    trackAudio = null;
    video.muted = userMuted;
  }

  function switchAudioTrack(url) {
    var audio = ensureTrackAudio();
    video.muted = true; // иначе слышно две дорожки одновременно
    audio.src = url;
    audio.volume = video.volume;
    audio.muted = userMuted;
    audio.playbackRate = video.playbackRate;
    if (!video.paused) audio.play().catch(function () {});
  }

  function selectAudio(item) {
    var tracks = video.audioTracks;
    var index = item.getAttribute('data-index');
    if (tracks && index !== null && tracks.length > 1 && tracks[Number(index)]) {
      dropTrackAudio();
      for (var i = 0; i < tracks.length; i++) tracks[i].enabled = i === Number(index);
    } else if (item.getAttribute('data-kind') === 'audio') switchAudioTrack(item.getAttribute('data-url'));
    else switchAudioSource(item.getAttribute('data-url'));
  }

  function switchAudioSource(url) {
    dropTrackAudio();
    if (!url || video.src.endsWith(url)) return;
    var resumeAt = video.currentTime || 0;
    var wasPlaying = !video.paused;
    video.pause();
    $('np-spin').hidden = false;
    var restore = function () {
      video.removeEventListener('loadedmetadata', restore);
      if (isFinite(video.duration) && video.duration > 0) {
        try { video.currentTime = Math.min(resumeAt, Math.max(0, video.duration - 0.5)); } catch (_) {}
      }
      if (currentSubtitleUrl) applySubtitle(currentSubtitleUrl, currentSubtitleStyled);
      if (wasPlaying) video.play().catch(function () {});
    };
    video.addEventListener('loadedmetadata', restore, { once: true });
    video.src = url;
    video.load();
  }

  if (ccButton && ccMenu) {
    ccButton.addEventListener('click', function (event) {
      event.stopPropagation();
      ccMenu.hidden = !ccMenu.hidden;
    });
    ccMenu.addEventListener('click', function (event) {
      var item = event.target.closest('.cc-item');
      if (!item || item.disabled) return;
      selectSubtitle(item);
      ccMenu.hidden = true;
    });
  }
  if (video.textTracks) {
    video.textTracks.addEventListener('addtrack', refreshEmbeddedSubtitles);
    video.textTracks.addEventListener('removetrack', refreshEmbeddedSubtitles);
  }
  if (audioButton && audioMenu) {
    audioButton.addEventListener('click', function (event) {
      event.stopPropagation();
      refreshAudioTracks();
      audioMenu.hidden = !audioMenu.hidden;
    });
  }
  if (audioOptions && audioMenu) {
    audioOptions.addEventListener('click', function (event) {
      var item = event.target.closest('.audio-option[data-url]');
      if (!item) return;
      audioOptions.querySelectorAll('.audio-option').forEach(function (button) { button.classList.remove('cur'); });
      item.classList.add('cur');
      preferredAudio = null;
      message.hidden = true;
      selectAudio(item);
      audioMenu.hidden = true;
    });
  }
  video.addEventListener('loadedmetadata', function () {
    refreshEmbeddedSubtitles();
    refreshAudioTracks();
  });
    var closeMenus = function (event) {
      if (ccMenu && !ccMenu.hidden && !ccMenu.contains(event.target) && event.target !== ccButton) ccMenu.hidden = true;
      if (audioMenu && !audioMenu.hidden && !audioMenu.contains(event.target) && event.target !== audioButton) audioMenu.hidden = true;
    };
    document.addEventListener('click', closeMenus);
    root._norkaCloseMenus = closeMenus;

  playButton.addEventListener('click', toggle);
  $('np-big').addEventListener('click', toggle);
  video.addEventListener('click', toggle);
  video.addEventListener('dblclick', fullscreen);
  $('np-fs').addEventListener('click', fullscreen);
  $('np-seek').addEventListener('keydown', function (event) {
    if (event.key === 'ArrowRight') video.currentTime = Math.min(video.duration || Infinity, video.currentTime + 10);
    if (event.key === 'ArrowLeft') video.currentTime = Math.max(0, video.currentTime - 10);
  });
  $('np-mute').addEventListener('click', function () {
    if (userMuted || video.volume === 0) {
      setMuted(false);
      video.volume = savedVolume || 0.5;
    } else {
      savedVolume = video.volume;
      setMuted(true);
    }
    update();
  });
  $('np-vol').addEventListener('click', function (event) {
    var rect = event.currentTarget.getBoundingClientRect();
    video.volume = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    setMuted(video.volume === 0);
    savedVolume = video.volume || savedVolume;
    update();
  });
  var speeds = [1, 1.25, 1.5, 2, 0.75];
  var speedIndex = 0;
  try {
    var savedSpeed = Number(localStorage.getItem('nk.speed'));
    var savedIndex = speeds.indexOf(savedSpeed);
    if (savedIndex >= 0) speedIndex = savedIndex;
  } catch (_) {}
  video.playbackRate = speeds[speedIndex];
  speedButton.textContent = speeds[speedIndex] + '×';
  speedButton.addEventListener('click', function () {
    speedIndex = (speedIndex + 1) % speeds.length;
    video.playbackRate = speeds[speedIndex];
    speedButton.textContent = speeds[speedIndex] + '×';
    try { localStorage.setItem('nk.speed', String(speeds[speedIndex])); } catch (_) {}
  });

  // ── Индикатор загрузки ───────────────────────────────────────
  // 'waiting' приходит и на долю секунды (переоткрытие потока, seek),
  // поэтому спиннер показываем только если ожидание затянулось. Гасим его
  // по любому признаку живого видео: 'playing', 'canplay', 'canplaythrough'
  // и просто по сдвигу позиции.
  var spinTimer = null;
  var recoveryTimer = null;
  var retried = false;
  function recoverLater() {
    if (recoveryTimer || retried || (video.paused && !video.seeking)) return;
    var position = video.currentTime;
    recoveryTimer = setTimeout(function () {
      recoveryTimer = null;
      if (!root.isConnected || video.ended || video.error || (video.paused && !video.seeking)) return;
      if (!video.seeking && video.readyState >= 3 && Math.abs(video.currentTime - position) > 0.1) return;
      retried = true;
      var playing = !video.paused;
      var target = video.currentTime;
      video.addEventListener('loadedmetadata', function () {
        if (isFinite(target)) video.currentTime = Math.min(target, video.duration || target);
        if (playing) video.play().catch(function () {});
      }, { once: true });
      video.load();
    }, 12000);
  }
  function stopRecovery() {
    clearTimeout(recoveryTimer);
    recoveryTimer = null;
  }
  function showSpin() {
    if (spinTimer) return;
    spinTimer = setTimeout(function () {
      spinTimer = null;
      var spin = $('np-spin');
      // readyState 3+ — данные уже есть, крутить индикатор нельзя.
      if (spin && video.readyState < 3 && !video.paused) spin.hidden = false;
    }, 350);
  }
  function hideSpin() {
    clearTimeout(spinTimer);
    spinTimer = null;
    var spin = $('np-spin');
    if (spin && !spin.hidden) spin.hidden = true;
  }

  video.addEventListener('playing', function () {
    stopRecovery();
    retried = false;
    started = true;
    root.classList.add('started');
    hideSpin();
    $('np-big').hidden = true;
    scheduleHideControls();
    update();
  });
  video.addEventListener('waiting', showSpin);
  video.addEventListener('waiting', recoverLater);
  video.addEventListener('stalled', recoverLater);
  video.addEventListener('canplay', hideSpin);
  video.addEventListener('canplaythrough', hideSpin);
  video.addEventListener('loadeddata', hideSpin);
  video.addEventListener('seeking', showSpin);
  video.addEventListener('seeking', recoverLater);
  video.addEventListener('seeked', function () {
    hideSpin();
    if (video.readyState >= 2) stopRecovery();
  });
  var lastTick = -1;
  video.addEventListener('timeupdate', function () {
    update();
    if (!video.paused && video.currentTime !== lastTick) {
      lastTick = video.currentTime;
      hideSpin();
    }
  });
  video.addEventListener('durationchange', update);
  video.addEventListener('pause', update);
  video.addEventListener('ended', function () {
    if (next) {
      if (window.norkaNavigate) window.norkaNavigate(next);
      else location.href = next;
    }
    else $('np-big').hidden = false;
  });
  video.addEventListener('error', function () {
    $('np-spin').hidden = true;
    if (video.error && video.error.code === 4) {
      tell('Этот браузер не умеет воспроизводить данный контейнер или HEVC. Norka отдаёт оригинал без конвертации.', 'Скачать оригинал', '/f/' + root.getAttribute('data-rel'));
    } else {
      tell('Не удалось прочитать видео. Можно открыть исходный файл во внешнем плеере.', 'Открыть оригинал', '/f/' + root.getAttribute('data-rel'));
    }
    $('np-big').hidden = false;
  });

  var seek = $('np-seek');
  var dragging = false;
  seek.addEventListener('pointerdown', function (event) {
    dragging = true;
    seek.setPointerCapture(event.pointerId);
  });
  seek.addEventListener('pointerup', function (event) {
    if (dragging) seekAt(event);
    dragging = false;
  });
  seek.addEventListener('pointercancel', function () { dragging = false; });

  var onKeydown = function (event) {
    var tag = (event.target.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || event.target.isContentEditable) return;
    if (event.key === ' ' || event.key.toLowerCase() === 'k') { toggle(); event.preventDefault(); }
    else if (event.key === 'ArrowRight') { video.currentTime = Math.min(video.duration || Infinity, video.currentTime + 10); event.preventDefault(); }
    else if (event.key === 'ArrowLeft') { video.currentTime = Math.max(0, video.currentTime - 10); event.preventDefault(); }
    else if (event.key === 'ArrowUp') { video.volume = Math.min(1, video.volume + 0.05); setMuted(false); update(); event.preventDefault(); }
    else if (event.key === 'ArrowDown') { video.volume = Math.max(0, video.volume - 0.05); setMuted(video.volume === 0); update(); event.preventDefault(); }
    else if (event.key.toLowerCase() === 'f') { fullscreen(); event.preventDefault(); }
    else if (event.key.toLowerCase() === 'm') { $('np-mute').click(); event.preventDefault(); }
    else if (event.key.toLowerCase() === 'c' && ccButton) { ccButton.click(); event.preventDefault(); }
    else if (event.key.toLowerCase() === 'a' && audioButton) { audioButton.click(); event.preventDefault(); }
    else if (event.key.toLowerCase() === 'n' && next) {
      if (window.norkaNavigate) window.norkaNavigate(next);
      else location.href = next;
    }
  };
  document.addEventListener('keydown', onKeydown);

  var hideControlsTimer = null;
  function showControls() {
    root.classList.add('show-ctl');
    root.classList.remove('idle');
    clearTimeout(hideControlsTimer);
    if (!video.paused) scheduleHideControls();
  }
  function scheduleHideControls() {
    clearTimeout(hideControlsTimer);
    // Панель и курсор прячутся по бездействию. Раньше в CSS было правило
    // «:hover → панель видна», а в полном экране курсор всегда над плеером,
    // поэтому панель не скрывалась никогда.
    hideControlsTimer = setTimeout(function () {
      if (video.paused) return;
      root.classList.remove('show-ctl');
      if (document.fullscreenElement === root) root.classList.add('idle');
    }, 2200);
  }
  root.addEventListener('pointermove', showControls, { passive: true });
  root.addEventListener('pointerdown', showControls, { passive: true });
  root.addEventListener('touchstart', showControls, { passive: true });
  video.addEventListener('pause', showControls);

  /* В полноэкранном режиме мышь может стоять неподвижно: без этого обработчика
     интерфейс оставался видимым, потому что таймер прятал его только после
     движения указателя. */
  document.addEventListener('fullscreenchange', function () {
    root.classList.remove('idle');
    root.classList.add('show-ctl');
    if (document.fullscreenElement === root) scheduleHideControls();
  });

  try {
    var stored = localStorage.getItem('nk.vol');
    var oldVolume = Number(stored);
    if (stored !== null && isFinite(oldVolume) && oldVolume >= 0 && oldVolume <= 1) savedVolume = oldVolume;
  } catch (_) {}
  video.volume = savedVolume;

  var saveTimer = setInterval(function () {
    update();
    try { localStorage.setItem('nk.vol', String(video.volume)); } catch (_) {}
  }, 1000);

  // Браузер загружает исходный MKV как есть: никакого конвертера на роутере.
  video.src = preferredAudio && preferredAudio.dataset.kind === 'video' ? preferredAudio.dataset.url : source;
  video.load();
  update();
  refreshEmbeddedSubtitles();

  window.norkaPageCleanup = function () {
    if (video.textTracks) {
      video.textTracks.removeEventListener('addtrack', refreshEmbeddedSubtitles);
      video.textTracks.removeEventListener('removetrack', refreshEmbeddedSubtitles);
    }
    applySubtitle('');
    dropTrackAudio();
    clearInterval(saveTimer);
    stopRecovery();
    hideSpin();
    clearTimeout(hideControlsTimer);
    document.removeEventListener('keydown', onKeydown);
    if (root._norkaCloseMenus) document.removeEventListener('click', root._norkaCloseMenus);
    if (document.fullscreenElement === root) document.exitFullscreen().catch(function () {});
    video.pause();
    video.removeAttribute('src');
    video.load();
  };
})();
