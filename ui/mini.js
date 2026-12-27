/* Mini player window controller.
 *
 * Shows only the shelf and the transport, both driven by the same engine commands the deck
 * uses (load_reel, transport, seek_track, set_volume). What is actually playing comes from
 * NowPlaying — the engine is the only witness of the loaded reel, because DeckState carries
 * no album identity — so this window stays honest even when playback was started from the
 * deck, the media keys, or MPRIS.
 */
(function () {
  'use strict';

  var T = window.__TAURI__ || null;
  var HAS_BRIDGE = !!(T && T.core && typeof T.core.invoke === 'function');
  var $ = function (id) { return document.getElementById(id); };

  var els = {
    nowTitle: $('nowTitle'),
    nowMeta: $('nowMeta'),
    scrub: $('scrub'),
    scrubFill: $('scrubFill'),
    tCur: $('tCur'),
    tTot: $('tTot'),
    btnPrev: $('btnPrev'),
    btnPlay: $('btnPlay'),
    btnStop: $('btnStop'),
    btnNext: $('btnNext'),
    vol: $('vol'),
    shelves: $('shelves'),
    shelfCount: $('shelfCount'),
    status: $('status')
  };

  var state = {
    reels: [],        // from audioflow://reels; index into load_reel
    shelf: [],        // folder paths, for the boot scan and the count
    loadedDir: '',    // shelf identity of the loaded reel (Reel.dir)
    np: null,         // latest NowPlaying answer
    booted: false,
    volumeDb: 0,
    volSentAt: 0,
    scrubbing: false,
    scrubFrac: 0
  };

  function call(name, args) {
    return T.core.invoke(name, args || {});
  }

  var statusTimer = 0;
  function status(msg, isErr) {
    els.status.textContent = msg || '';
    els.status.classList.toggle('err', !!isErr);
    clearTimeout(statusTimer);
    if (msg && !isErr) {
      statusTimer = setTimeout(function () {
        els.status.textContent = '';
        els.status.classList.remove('err');
      }, 4000);
    }
  }
  function toast(msg, isErr) { status(msg, isErr); }

  function fmt(secs) {
    secs = Math.max(0, secs || 0);
    var m = Math.floor(secs / 60);
    var s = Math.floor(secs % 60);
    return m + ':' + (s < 10 ? '0' : '') + s;
  }

  // ---------------------------------------------------------------- volume

  // Same taper as the deck's knob: the slider is linear in feel, the engine's dB curve is
  // quadratic, and VOL_MIN matches the deck (-60 dB is silence for every practical purpose).
  var VOL_MIN = -60;
  function dbFromTaper(p) {
    var q = 1 - Math.max(0, Math.min(1, p));
    return VOL_MIN * q * q;
  }
  function taperFromDb(db) {
    return 1 - Math.sqrt(Math.max(0, Math.min(1, -db / -VOL_MIN)));
  }

  function paintVolume() {
    els.vol.value = String(Math.round(100 * taperFromDb(state.volumeDb)));
    els.vol.title = 'volume ' + state.volumeDb.toFixed(1) + ' dB';
  }

  // The engine only attenuates; committing writes the preference file so the level survives
  // a restart (same config path the deck uses: save_prefs keeps the stored shelf intact).
  function setVolume(db, commit) {
    db = Math.max(VOL_MIN, Math.min(0, db));
    if (db > -0.05) db = 0;
    if (!commit && Math.abs(db - state.volumeDb) < 1e-4) return;
    state.volumeDb = db;
    paintVolume();
    var now = Date.now();
    if (commit || now - state.volSentAt > 60) {
      state.volSentAt = now;
      call('set_volume', { db: db }).catch(function (e) { toast(String(e), true); });
    }
    if (commit) {
      call('load_prefs')
        .then(function (p) {
          var cfg = (p && p.config) ? Object.assign({}, p.config) : {};
          cfg.volume_db = db;
          return call('save_prefs', {
            prefs: { config: cfg, device_id: (p && p.device_id) || '' }
          });
        })
        .catch(function () { /* non-fatal: the level still applies, it just may not persist */ });
    }
  }

  (function bindVolume() {
    els.vol.addEventListener('input', function () {
      setVolume(dbFromTaper(parseFloat(els.vol.value) / 100), false);
    });
    els.vol.addEventListener('change', function () {
      setVolume(state.volumeDb, true);
    });
  })();

  // ---------------------------------------------------------------- transport

  function transport(which) {
    call('transport', { which: which }).catch(function (e) { toast(String(e), true); });
  }

  function paintPlayButton(playing) {
    // U+275A HEAVY VERTICAL BAR exists in DejaVu; the glyph pair reads as a pause bars.
    els.btnPlay.innerHTML = playing ? '&#10074;&#10074;' : '&#9654;';
    els.btnPlay.title = playing ? 'pause' : 'play';
    els.btnPlay.setAttribute('aria-label', playing ? 'pause' : 'play');
  }

  els.btnPlay.addEventListener('click', function () {
    var playing = !!(state.np && state.np.playing);
    transport(playing ? 'pause' : 'play');
    // Flip the glyph immediately; the NowPlaying poll confirms it within 250 ms.
    paintPlayButton(!playing);
  });
  els.btnPrev.addEventListener('click', function () { transport('prev'); });
  els.btnNext.addEventListener('click', function () { transport('next'); });
  els.btnStop.addEventListener('click', function () { transport('stop'); });

  // ---------------------------------------------------------------- scrub

  function paintScrub(frac) {
    els.scrubFill.style.width = (Math.max(0, Math.min(1, frac)) * 100).toFixed(2) + '%';
  }

  function fracAt(ev) {
    var r = els.scrub.getBoundingClientRect();
    return Math.max(0, Math.min(1, (ev.clientX - r.left) / Math.max(1, r.width)));
  }

  (function bindScrub() {
    function release(ev) {
      if (!state.scrubbing) return;
      state.scrubbing = false;
      var np = state.np;
      if (np && np.length_secs > 0 && np.src_rate > 0) {
        var frame = Math.round(state.scrubFrac * np.length_secs * np.src_rate);
        call('seek_track', { track: np.track, frame: frame })
          .catch(function (e) { toast(String(e), true); });
      }
      if (ev && els.scrub.releasePointerCapture && ev.pointerId !== undefined &&
          els.scrub.hasPointerCapture && els.scrub.hasPointerCapture(ev.pointerId)) {
        els.scrub.releasePointerCapture(ev.pointerId);
      }
    }
    els.scrub.addEventListener('pointerdown', function (ev) {
      var np = state.np;
      if (!np || !np.length_secs) return;
      ev.preventDefault();
      state.scrubbing = true;
      state.scrubFrac = fracAt(ev);
      paintScrub(state.scrubFrac);
      if (els.scrub.setPointerCapture) els.scrub.setPointerCapture(ev.pointerId);
    });
    els.scrub.addEventListener('pointermove', function (ev) {
      if (!state.scrubbing) return;
      state.scrubFrac = fracAt(ev);
      paintScrub(state.scrubFrac);
      els.tCur.textContent = fmt(state.scrubFrac * state.np.length_secs);
    });
    els.scrub.addEventListener('pointerup', release);
    els.scrub.addEventListener('pointercancel', release);
  })();

  // ---------------------------------------------------------------- shelf

  function baseName(dir) {
    var s = String(dir || '').replace(/[\/]+$/, '');
    var i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
    return i >= 0 ? s.slice(i + 1) : s;
  }

  function renderShelf() {
    els.shelves.textContent = '';
    els.shelfCount.textContent = state.reels.length
      ? state.reels.length + ' album' + (state.reels.length === 1 ? '' : 's')
      : '';
    if (!state.reels.length) {
      var empty = document.createElement('div');
      empty.className = 'empty';
      empty.textContent = state.shelf.length
        ? 'reading ' + state.shelf.length + ' folder(s) …'
        : 'no shelf yet — use the deck to add albums';
      els.shelves.appendChild(empty);
      return;
    }
    for (var i = 0; i < state.reels.length; i++) {
      (function (reel, index) {
        var btn = document.createElement('button');
        btn.className = 'row' + (reel.dir && reel.dir === state.loadedDir ? ' on' : '');
        btn.type = 'button';
        var t = document.createElement('span');
        t.className = 'rtitle';
        t.textContent = reel.album || baseName(reel.dir);
        var m = document.createElement('span');
        m.className = 'rmeta';
        var meta = [];
        if (reel.artist) meta.push(reel.artist);
        if (reel.tracks && reel.tracks.length) {
          meta.push(reel.tracks.length + (reel.tracks.length === 1 ? ' track' : ' tracks'));
        }
        if (reel.sample_rate) meta.push((reel.sample_rate / 1000).toFixed(1) + ' kHz');
        m.textContent = meta.join(' · ');
        btn.appendChild(t);
        btn.appendChild(m);
        btn.addEventListener('click', function () {
          // Req::Load starts playback at track 0, frame 0 — same as clicking an album on
          // the deck's shelf. The NowPlaying poll then confirms the selection.
          state.loadedDir = reel.dir || '';
          renderShelf();
          call('load_reel', { index: index }).catch(function (e) { toast(String(e), true); });
        });
        els.shelves.appendChild(btn);
      })(state.reels[i], i);
    }
  }

  function markLoaded(dir) {
    if (dir === state.loadedDir) return;
    state.loadedDir = dir || '';
    renderShelf();
  }

  // ---------------------------------------------------------------- now playing

  function applyNowPlaying(np) {
    state.np = np;
    var loaded = !!(np.dir || np.title);
    if (loaded) markLoaded(np.dir);

    if (!loaded) {
      els.nowTitle.textContent = 'nothing loaded';
      els.nowMeta.textContent = 'pick an album on the shelf below';
      paintPlayButton(false);
      if (!state.scrubbing) { paintScrub(0); els.tCur.textContent = '0:00'; }
      els.tTot.textContent = '0:00';
      return;
    }

    els.nowTitle.textContent = np.title || np.album || 'unknown title';
    var meta = [];
    if (np.artist) meta.push(np.artist);
    if (np.album && np.album !== np.title) meta.push(np.album);
    meta.push('track ' + (np.track + 1));
    els.nowMeta.textContent = meta.join(' · ');

    paintPlayButton(!!np.playing);
    var frac = (np.length_secs > 0) ? np.position_secs / np.length_secs : 0;
    if (!state.scrubbing) {
      paintScrub(frac);
      els.tCur.textContent = fmt(np.position_secs);
    }
    els.tTot.textContent = fmt(np.length_secs);
  }

  function poll() {
    if (!HAS_BRIDGE || !state.booted) return;
    call('now_playing').then(applyNowPlaying).catch(function () { /* engine busy */ });
  }

  // ---------------------------------------------------------------- boot + events

  function bindEvents() {
    if (!T || !T.event) return;
    T.event.listen('audioflow://reels', function (ev) {
      var p = ev.payload || {};
      state.reels = p.reels || [];
      // The engine is the witness of the loaded reel; keep the highlight in step.
      if (state.np) markLoaded(state.np.dir); else renderShelf();
    });
    T.event.listen('audioflow://shelf', function (ev) {
      var p = ev.payload || {};
      if (!Array.isArray(p.shelf)) return;
      if (p.origin === 'main') return;   // the deck window drives its own scan
      state.shelf = p.shelf;
      renderShelf();
    });
    // Re-read the saved level when the window comes back: the deck's knob may have moved
    // while this window was hidden.
    window.addEventListener('focus', function () {
      if (!HAS_BRIDGE || !state.booted) return;
      call('load_prefs').then(function (p) {
        if (!p || !p.config || typeof p.config.volume_db !== 'number') return;
        if (Math.abs(p.config.volume_db - state.volumeDb) > 1e-4 &&
            document.activeElement !== els.vol) {
          state.volumeDb = p.config.volume_db;
          paintVolume();
        }
      }).catch(function () { /* stale is fine */ });
    });
  }

  function boot() {
    if (!HAS_BRIDGE) {
      els.nowTitle.textContent = 'bridge unavailable';
      els.nowMeta.textContent = 'open this window from AudioFlow';
      return;
    }
    bindEvents();
    call('load_prefs').then(function (p) {
      if (p) {
        state.shelf = Array.isArray(p.shelf) ? p.shelf : [];
        if (p.config && typeof p.config.volume_db === 'number') {
          state.volumeDb = Math.max(VOL_MIN, Math.min(0, p.config.volume_db));
        }
      }
      paintVolume();
      // Paint the shelf immediately: with folders on it but no reels yet, the list must
      // say "reading N folder(s) …" instead of the static "no shelf yet" HTML, or the
      // window looks broken for the whole duration of the boot scan.
      renderShelf();
      // Prefer the app's cached scan result: the deck scans at boot, so a cached list means
      // the shelf can be shown at once. Only when nothing is cached (first launch, or the
      // deck's own scan is still running) does this window ask for a scan of its own.
      return call('current_reels').then(function (list) {
        if (list && list.length) {
          state.reels = list;
          renderShelf();
          return;
        }
        if (state.shelf.length) {
          return call('scan_shelf', { roots: state.shelf });
        }
      });
    }).catch(function (e) {
      toast(String(e), true);
    }).then(function () {
      state.booted = true;
      poll();
      setInterval(poll, 250);
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();

// Custom titlebar: same treatment as the deck and library windows — undecorated window,
// these buttons stand in for the WM's controls, and the drag is driven from JS because
// WebKitGTK ignores -webkit-app-region. The deferred drag keeps the double-click maximize
// gesture alive; the one and only toggle lives in the dblclick handler.
(function () {
  var T = window.__TAURI__;
  if (!T || !T.window) return;
  var getWin = T.window.getCurrentWindow || T.window.getCurrent;
  if (typeof getWin !== 'function') return;
  var win = getWin();
  if (!win) return;
  function run(fn) {
    try {
      var p = fn();
      if (p && typeof p.catch === 'function') p.catch(function (e) { console.warn('titlebar:', e); });
    } catch (e) { console.warn('titlebar:', e); }
  }
  function bind(name, fn) {
    var el = document.querySelector('[data-win="' + name + '"]');
    if (el) el.addEventListener('click', function (ev) { ev.stopPropagation(); run(fn); });
  }
  bind('min', function () { return win.minimize(); });
  bind('max', function () { return win.toggleMaximize(); });
  bind('close', function () { return win.close(); });
  var edges = document.querySelectorAll('.edge[data-edge]');
  for (var i = 0; i < edges.length; i++) {
    (function (el) {
      var dir = el.getAttribute('data-edge');
      el.addEventListener('mousedown', function (ev) {
        if (ev.button !== 0) return;
        ev.preventDefault();
        run(function () { return win.startResizeDragging(dir); });
      });
    })(edges[i]);
  }
  var tb = document.querySelector('.titlebar');
  if (!tb) return;
  var DRAG_DELAY_MS = 260;
  var dragTimer = null;
  var pressed = false;
  var wasDrag = false;
  function isButtonTarget(ev) {
    return !!(ev.target && ev.target.closest && ev.target.closest('.tbbtns'));
  }
  tb.addEventListener('mousedown', function (ev) {
    if (ev.button !== 0) return;
    if (isButtonTarget(ev)) return;
    ev.preventDefault();
    pressed = true;
    if (ev.detail >= 2) {
      if (wasDrag) { wasDrag = false; }
      if (dragTimer) { clearTimeout(dragTimer); dragTimer = null; }
      return;
    }
    if (dragTimer) clearTimeout(dragTimer);
    dragTimer = setTimeout(function () {
      dragTimer = null;
      if (pressed) { wasDrag = true; run(function () { return win.startDragging(); }); }
    }, DRAG_DELAY_MS);
  });
  tb.addEventListener('mouseup', function () { pressed = false; });
  tb.addEventListener('dblclick', function (ev) {
    if (isButtonTarget(ev)) return;
    if (dragTimer) { clearTimeout(dragTimer); dragTimer = null; }
    pressed = false;
    run(function () { return win.toggleMaximize(); });
  });
})();
