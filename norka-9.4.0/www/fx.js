/* ═══════════════════════════════════════════════════════════════════════
   norka — фон и след под курсором.

   Одна канва под всем содержимым. Половина разрешения экрана, тридцать
   кадров в секунду, ни одного обработчика на элементах страницы: всё
   рисуется здесь.

   Во время воспроизведения видео канва останавливается — иначе телефон
   греется вдвое, а декодеру не хватает процессора.
   ═══════════════════════════════════════════════════════════════════════ */

(function () {
  'use strict';

  var cv = document.getElementById('bg');
  if (!cv) return;

  var reduce = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (reduce) { cv.style.display = 'none'; return; }

  var ctx = cv.getContext('2d');
  if (!ctx) return;

  var body = document.body;
  var FX = (body.className.match(/\bfx-([a-z]+)\b/) || [])[1] || '';
  var TRAIL = (body.className.match(/\btr-([a-z]+)\b/) || [])[1] || '';

  var SPEED = parseInt(body.getAttribute('data-speed'), 10);
  var DENSITY = parseInt(body.getAttribute('data-density'), 10);
  var BLUR = parseInt(body.getAttribute('data-blur'), 10);
  if (isNaN(SPEED)) SPEED = 40;
  if (isNaN(DENSITY)) DENSITY = 50;
  if (isNaN(BLUR)) BLUR = 60;

  var accent = '#ff3355';
  try {
    var m = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim();
    if (m) accent = m;
  } catch (e) {}
  document.addEventListener('norka-accent', function (event) {
    if (event.detail) accent = event.detail;
  });

  var W = 0, H = 0, DPR = 1;

  function resize() {
    DPR = Math.min(window.devicePixelRatio || 1, 2) * 0.5; // половина разрешения
    W = Math.max(1, Math.floor(window.innerWidth * DPR));
    H = Math.max(1, Math.floor(window.innerHeight * DPR));
    cv.width = W;
    cv.height = H;
    cv.style.width = '100%';
    cv.style.height = '100%';
    if (TRAIL) makeTrailCanvas();
  }

  /* ── капли ─────────────────────────────────────────────────────── */

  var drops = [];
  var splats = [];
  var MAXDROPS = Math.round(6 + DENSITY * 0.55); // 6..61
  var BASEVY = 0.35 + SPEED / 55;                // 0.35..2.2

  function newDrop(seed) {
    return {
      x: Math.random() * W,
      y: seed ? Math.random() * H : -20 - Math.random() * H * 0.4,
      vy: (0.4 + Math.random() * 0.9) * BASEVY,
      len: (10 + Math.random() * 60) * DPR,
      w: (0.8 + Math.random() * 1.8) * DPR,
      a: 0.12 + Math.random() * 0.5,
      wob: Math.random() * Math.PI * 2
    };
  }

  function initDrops() {
    drops = [];
    for (var i = 0; i < MAXDROPS; i++) drops.push(newDrop(true));
  }

  function stepBlood(dt) {
    ctx.clearRect(0, 0, W, H);

    // Капля: тонкая полоса с ярким кончиком внизу.
    for (var i = 0; i < drops.length; i++) {
      var d = drops[i];
      d.y += d.vy * dt * 60;
      d.wob += 0.02;
      var x = d.x + Math.sin(d.wob) * 2 * DPR;

      var g = ctx.createLinearGradient(x, d.y - d.len, x, d.y);
      g.addColorStop(0, 'rgba(0,0,0,0)');
      g.addColorStop(1, hexA(accent, d.a));
      ctx.strokeStyle = g;
      ctx.lineWidth = d.w;
      ctx.beginPath();
      ctx.moveTo(x, d.y - d.len);
      ctx.lineTo(x, d.y);
      ctx.stroke();

      // Кончик.
      ctx.fillStyle = hexA(accent, Math.min(0.85, d.a + 0.2));
      ctx.beginPath();
      ctx.arc(x, d.y, d.w * 1.3, 0, Math.PI * 2);
      ctx.fill();

      if (d.y - d.len > H) {
        // Долетела до низа — оставляет пятно и рождается заново сверху.
        if (splats.length < 40 && Math.random() < 0.5) {
          splats.push({ x: x, y: H - Math.random() * 4, r: d.w * (2 + Math.random() * 5),
                        a: 0.35, life: 1 });
        }
        drops[i] = newDrop(false);
      }
    }

    // Пятна на «полу» постепенно впитываются.
    for (var j = splats.length - 1; j >= 0; j--) {
      var s = splats[j];
      s.life -= dt * 0.22;
      s.r += dt * 6 * DPR;
      if (s.life <= 0) { splats.splice(j, 1); continue; }
      ctx.fillStyle = hexA(accent, s.a * s.life);
      ctx.beginPath();
      ctx.arc(s.x, s.y, s.r, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  /* ── след под курсором ─────────────────────────────────────────── */

  var parts = [];
  var lastX = -999, lastY = -999;

  function spawnTrail(x, y) {
    if (Math.abs(x - lastX) < 3 && Math.abs(y - lastY) < 3) return;
    lastX = x; lastY = y;
    if (parts.length > 60) return;
    parts.push({
      x: x * DPR, y: y * DPR,
      vx: (Math.random() - 0.5) * 0.6,
      vy: Math.random() * 0.5,
      r: (1 + Math.random() * 2.4) * DPR,
      life: 1
    });
  }

  if (TRAIL && TRAIL !== 'none') {
    window.addEventListener('mousemove', function (e) { spawnTrail(e.clientX, e.clientY); }, { passive: true });
  }

  function stepTrail(dt) {
    for (var i = parts.length - 1; i >= 0; i--) {
      var p = parts[i];
      p.x += p.vx * dt * 60;
      p.y += p.vy * dt * 60;
      p.vy += 0.05;
      p.life -= dt * 0.9;
      if (p.life <= 0) { parts.splice(i, 1); continue; }
      ctx.fillStyle = hexA(accent, p.life * 0.55);
      ctx.beginPath();
      ctx.arc(p.x, p.y, p.r * p.life, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  /* ── остальные фоны (сохранены, но не выбраны по умолчанию) ────── */

  function stepBlobs(dt) {
    ctx.clearRect(0, 0, W, H);
    var t = performance.now() / 1000;
    var n = 5;
    for (var i = 0; i < n; i++) {
      var x = W * (0.5 + 0.35 * Math.sin(t * 0.11 + i * 2.1));
      var y = H * (0.5 + 0.3 * Math.cos(t * 0.09 + i * 1.7));
      var r = Math.min(W, H) * (0.18 + 0.06 * i);
      var g = ctx.createRadialGradient(x, y, 0, x, y, r);
      g.addColorStop(0, hexA(accent, 0.1));
      g.addColorStop(1, 'rgba(0,0,0,0)');
      ctx.fillStyle = g;
      ctx.fillRect(x - r, y - r, r * 2, r * 2);
    }
  }

  function stepScan(dt) {
    ctx.clearRect(0, 0, W, H);
    ctx.fillStyle = hexA(accent, 0.05);
    for (var y = 0; y < H; y += 4 * DPR) ctx.fillRect(0, y, W, 1);
    var t = performance.now() / 1000;
    var yy = (t * SPEED * 3) % H;
    var g = ctx.createLinearGradient(0, yy - 60, 0, yy + 60);
    g.addColorStop(0, 'rgba(0,0,0,0)');
    g.addColorStop(0.5, hexA(accent, 0.12));
    g.addColorStop(1, 'rgba(0,0,0,0)');
    ctx.fillStyle = g;
    ctx.fillRect(0, yy - 60, W, 120);
  }

  function stepWater(dt) {
    ctx.clearRect(0, 0, W, H);
    var t = performance.now() / 1000;
    for (var i = 0; i < 3; i++) {
      ctx.strokeStyle = hexA(accent, 0.07);
      ctx.lineWidth = 1.5 * DPR;
      ctx.beginPath();
      for (var x = 0; x <= W; x += 6) {
        var y = H * (0.6 + i * 0.13) + Math.sin(x * 0.012 + t * (0.7 + i * 0.3)) * 14 * DPR;
        if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      }
      ctx.stroke();
    }
  }

  function stepInk(dt) {
    ctx.clearRect(0, 0, W, H);
    if (Math.random() < 0.4) {
      ctx.fillStyle = 'rgba(20,20,20,0.5)';
      ctx.beginPath();
      ctx.arc(Math.random() * W, Math.random() * H, Math.random() * 2 * DPR, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  function stepNone() {}

  var steppers = {
    blood: stepBlood,
    blobs: stepBlobs,
    scan: stepScan,
    water: stepWater,
    ink: stepInk,
    '': stepNone
  };

  var step = steppers[FX] || stepNone;

  /* ── цикл ──────────────────────────────────────────────────────── */

  var last = 0;
  var ACC = 1000 / 30;

  function frame(now) {
    requestAnimationFrame(frame);

    // Видео играет — не тратим процессор.
    var vids = document.getElementsByTagName('video');
    for (var i = 0; i < vids.length; i++) {
      if (!vids[i].paused && !vids[i].ended) return;
    }
    if (document.hidden) return;

    var dt = (now - last) / 1000;
    if (dt < ACC / 1000) return;
    last = now;
    if (dt > 0.25) dt = 0.25;

    if (FX) step(dt); else ctx.clearRect(0, 0, W, H);
    if (TRAIL && TRAIL !== 'none') stepTrail(dt);
  }

  /* ── утилита: hex в rgba ───────────────────────────────────────── */

  function hexA(hex, a) {
    var h = hex.replace('#', '');
    if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
    var n = parseInt(h, 16);
    if (isNaN(n)) return 'rgba(255,51,85,' + a + ')';
    return 'rgba(' + ((n >> 16) & 255) + ',' + ((n >> 8) & 255) + ',' + (n & 255) + ',' + a + ')';
  }

  function makeTrailCanvas() { /* зарезервировано */ }

  /* ── запуск ────────────────────────────────────────────────────── */

  var rt = null;
  window.addEventListener('resize', function () {
    clearTimeout(rt);
    rt = setTimeout(function () { resize(); if (FX === 'blood') initDrops(); }, 200);
  }, { passive: true });

  resize();
  if (FX === 'blood') initDrops();
  requestAnimationFrame(frame);
})();
