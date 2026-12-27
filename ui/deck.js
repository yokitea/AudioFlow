/* Deck controller.
 *
 * One rAF loop drives every moving part (needles, reels, counter, lamps) from the last snapshot.
 * Polling `snapshot` at ~30 Hz and animating at display rate is deliberate: it keeps the IPC
 * frequency independent from the frame rate, so the meter needles stay smooth without shipping
 * 60 JSON round trips a second, and the engine never has to know when the UI painted.
 *
 * `?demo=1` (or opening ui/index.html in a plain browser, where window.__TAURI__ is absent) runs the
 * deck against a synthesised programme instead of the engine. Same code path after the source, so
 * the instrument can be inspected without a device or a library.
 */
(function () {
  'use strict';

  var T = window.__TAURI__ || null;
  var HAS_BRIDGE = !!(T && T.core && typeof T.core.invoke === 'function');
  var DEMO = !HAS_BRIDGE || /(^|[?&])demo=1/.test(location.search);

  var $ = function (id) { return document.getElementById(id); };
  var els = {
    vuL: $('vuL'), vuR: $('vuR'),
    bandL: $('bandL'), bandR: $('bandR'),
    spokeL: $('spokeL'), spokeR: $('spokeR'),
    reelL: $('reelL'), reelR: $('reelR'),
    srcFormat: $('srcFormat'), srcRate: $('srcRate'), devRate: $('devRate'), latency: $('latency'),
    counter: $('counter'), guardfill: $('guardfill'), guardval: $('guardval'),
    lampPower: $('lampPower'), lampBit: $('lampBit'), lampGuard: $('lampGuard'),
    lampOverL: $('lampOverL'), lampOverR: $('lampOverR'),
    lampClipL: $('lampClipL'), lampClipR: $('lampClipR'),
    nowPlaying: $('nowPlaying'), tElapsed: $('tElapsed'), tTotal: $('tTotal'),
    scrubTrack: $('scrubTrack'), scrubFill: $('scrubFill'), scrubMark: $('scrubMark'),
    scrubBub: $('scrubBub'),
    stDecode: $('stDecode'), stSrc: $('stSrc'), stTrim: $('stTrim'), stGuard: $('stGuard'),
    stFold: $('stFold'), stOut: $('stOut'), pathTail: $('pathTail'),
    kPlay: $('kPlay'), kPause: $('kPause'), kStop: $('kStop'), kNext: $('kNext'), kPrev: $('kPrev'),
    kRew: $('kRew'), kRev: $('kRev'),
    rack: $('rack'), btnShelf: $('btnShelf'), btnShelfClose: $('btnShelfClose'),
    albumList: $('albumList'), trackList: $('trackList'), contFlag: $('contFlag'),
    coverTitle: $('coverTitle'), coverArtist: $('coverArtist'), coverArt: $('coverArt'),
    scanInfo: $('scanInfo'), btnOpen: $('btnOpen'), btnLibrary: $('btnLibrary'), btnMini: $('btnMini'),
    btnClear: $('btnClear'), reelEnd: $('reelEnd'), reelEndName: $('reelEndName'),
    btnReplay: $('btnReplay'), btnEndClear: $('btnEndClear'), dropzone: $('dropzone'),
    side: $('side'), drawerTabs: $('drawerTabs'), touchHint: $('touchHint'),
    deviceSel: $('deviceSel'), deviceLabel: $('deviceLabel'), btnExcl: $('btnExcl'),
    trim: $('trim'), trimVal: $('trimVal'),
    gainKnob: $('gainKnob'), gainDial: $('gainDial'), gainVal: $('gainVal'),
    guardPreset: $('guardPreset'), guardFields: $('guardFields'),
    limCeil: $('limCeil'), limLook: $('limLook'), limRel: $('limRel'),
    vuRef: $('vuRef'), bufMs: $('bufMs'),
    toast: $('toast')
  };

  function khzOf(r) { return r >= 1000 ? Math.round(r / 1000) : r; }
  var BITS = { S16: '16', S20: '20', S24: '24', S32: '32', F32: '32f', Dsd: 'DSD', Unknown: '??' };

  var vuL = new window.VuMeter(els.vuL, 'L');
  var vuR = new window.VuMeter(els.vuR, 'R');

  var state = {
    reels: [],
    album: -1,          // selected album index
    snapshot: null,     // last {deck, meters}
    devices: [],
    currentDevice: '',
    deviceName: '',
    shelf: [],
    selectedDir: '',   // reel dir to keep selected across a rescan; '' means "first album"
    wantDir: '',       // dir that must end up selected once the scan reaches it (a drop)
    ended: false,      // end-of-reel strip currently shown
    eofAlbum: -1,      // which album ran out; the offer dies as soon as another one is picked
    loadedDir: '',     // folder of the reel the engine actually holds (not just what is selected)
    prevTransport: 'Stopped',
    transport: 'Stopped',
    scrubbing: false, // pointer is dragging the playhead; paint must not fight the preview

    angleL: 0,
    angleR: 0,
    elapsed: 0,
    total: 0,
    guard: 0,
    vuAlign: -18,
    volumeDb: 0,     // engine-side gain, attenuation only; 0 dB is unity
    autoRev: false,  // at end of reel, continue with the next album on the shelf
    platform: '',    // from app_info: 'macos', 'linux', 'windows'
    exclusive: false, // hog/WASAPI exclusive is really held (engine reads the device back)
    prevDevice: '',  // device to return to when exclusive mode is switched off
    busy: false
  };

  // ------------------------------------------------------------------ helpers

  var toastTimer = 0;
  var infoTimer = 0;
  var infoHome = 'no shelf yet';
  function toast(msg, isErr) {
    // Informational lines go to the status field, where nothing is covered. Only errors float, and
    // only briefly: a deck panel is a place where overlapping text is worse than a small delay.
    if (!isErr) {
      els.scanInfo.textContent = msg;
      clearTimeout(infoTimer);
      infoTimer = setTimeout(function () { els.scanInfo.textContent = infoHome; }, 2600);
      return;
    }
    els.toast.textContent = msg;
    els.toast.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () { els.toast.classList.remove('show'); }, 4200);
  }

  function fmtTime(s) {
    if (!isFinite(s) || s < 0) s = 0;
    var m = Math.floor(s / 60), r = Math.floor(s % 60);
    return m + ':' + (r < 10 ? '0' : '') + r;
  }

  function call(cmd, args) {
    if (!HAS_BRIDGE) return Promise.reject(new Error('no bridge'));
    return T.core.invoke(cmd, args || {});
  }

  // ------------------------------------------------------------------ reels

  function buildSpokes(g, cx, cy) {
    while (g.firstChild) g.removeChild(g.firstChild);
    for (var i = 0; i < 3; i++) {
      var a = (i * 120 - 90) * Math.PI / 180;
      var ln = document.createElementNS('http://www.w3.org/2000/svg', 'line');
      ln.setAttribute('x1', cx + Math.cos(a) * 26);
      ln.setAttribute('y1', cy + Math.sin(a) * 26);
      ln.setAttribute('x2', cx + Math.cos(a) * 60);
      ln.setAttribute('y2', cy + Math.sin(a) * 60);
      g.appendChild(ln);
      var c = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
      c.setAttribute('cx', cx + Math.cos(a) * 46);
      c.setAttribute('cy', cy + Math.sin(a) * 46);
      c.setAttribute('r', 8);
      g.appendChild(c);
    }
  }
  buildSpokes(els.spokeL, 96, 95);
  buildSpokes(els.spokeR, 424, 95);

  // Tape thickness: the wound band shrinks on the left and grows on the right as the reel plays.
  function setReels(progress) {
    var p = Math.max(0, Math.min(1, progress || 0));
    var lo = 30, hi = 64;
    els.bandL.setAttribute('r', (hi - (hi - lo) * p).toFixed(2));
    els.bandL.setAttribute('stroke-width', (13 + 22 * p).toFixed(2));
    els.bandR.setAttribute('r', (lo + (hi - lo) * p).toFixed(2));
    els.bandR.setAttribute('stroke-width', (13 + 22 * (1 - p)).toFixed(2));
  }

  // ------------------------------------------------------------------ render one frame

  function paint(dt) {
    var snap = state.snapshot;
    var playing = state.transport === 'Playing';

    // reel rotation: angular speed rises as the flange empties, which is what a real deck does
    var lineSpeed = playing ? 34 : (state.transport === 'Seeking' ? 150 : 0);
    // Reel geometry follows the album, not the scrub bar (which is per track).
    var p = state.albumProgress || 0;
    var rL = 64 - 34 * p, rR = 30 + 34 * p;
    state.angleL += (lineSpeed / Math.max(12, rL)) * dt * 3;
    state.angleR += (lineSpeed / Math.max(12, rR)) * dt * 3;
    // `angle` is kept in radians because the angular speed is a physical ratio; SVG rotate()
    // takes degrees, so convert once here. Without the 180/pi the reels crawled at ~2 degrees
    // per second - visually "not spinning" - instead of a calm quarter turn per second.
    var degL = state.angleL * 180 / Math.PI;
    var degR = state.angleR * 180 / Math.PI;
    els.reelL.setAttribute('transform', 'rotate(' + (-degL % 360).toFixed(2) + ' 96 95)');
    els.reelR.setAttribute('transform', 'rotate(' + (-degR % 360).toFixed(2) + ' 424 95)');
    setReels(p);

    // meters
    vuL.tick(dt);
    vuR.tick(dt);
    vuL.draw();
    vuR.draw();

    // guard (gain reduction) bar, right-anchored so it reads as "how much was taken"
    var g = Math.max(-24, Math.min(0, state.guard || 0));
    els.guardfill.style.width = ((-g / 24) * 100).toFixed(1) + '%';
    els.guardval.textContent = g <= -0.05 ? g.toFixed(1) : '0.0';

    // counter: album elapsed as MMSS on a 4 digit wheel
    var mm = Math.floor(state.elapsed / 60), ss = Math.floor(state.elapsed % 60);
    els.counter.textContent = (mm < 10 ? '0' : '') + mm + (ss < 10 ? '0' : '') + ss;

    // transport-dependent chrome. While the playhead is being dragged the preview owns these
    // three, otherwise the next snapshot would snap them back under the pointer.
    if (!state.scrubbing) {
      els.scrubFill.style.width = (state.total > 0 ? (state.elapsed / state.total) * 100 : 0).toFixed(3) + '%';
      els.scrubMark.style.left = (state.total > 0 ? (state.elapsed / state.total) * 100 : 0).toFixed(3) + '%';
      els.tElapsed.textContent = fmtTime(state.elapsed);
    }
    els.tTotal.textContent = fmtTime(state.total);

    els.kPlay.classList.toggle('down', playing);
    els.kPause.classList.toggle('down', state.transport === 'Paused');

    // The tape ran out: offer the two things worth doing next, and keep offering them until the
    // transport moves again. The offer belongs to the album that actually ended — picking another
    // one, or dropping one in, retires it instead of leaving a Replay that would start the wrong
    // reel (the engine still holds the old one until something loads another). Only computed on a
    // transport change; this runs every frame.
    if (state.transport !== state.prevTransport) {
      state.prevTransport = state.transport;
      state.eofAlbum = state.transport === 'Eof' ? state.album : -1;
      // Auto-reverse: the reel ran out with another album lined up behind it, so the next one
      // takes over instead of stopping. It happens only on the transition, so turning the switch
      // on while the deck already sits at the end does not start anything by itself.
      if (state.transport === 'Eof' && state.autoRev) autoReverse();
    }
    var ended = !DEMO && state.transport === 'Eof' && state.reels.length > 0 &&
      state.album === state.eofAlbum;
    if (ended !== state.ended) {
      state.ended = ended;
      els.reelEnd.hidden = !ended;
      if (ended) {
        var a = state.reels[state.album];
        els.reelEndName.textContent = a ? (a.album || 'untitled') : '';
      }
    }

    if (snap) {
      var m = snap.meters, d = snap.deck, f = d.pipeline;
      // LIMIT and BIT PERFECT are mutually exclusive: once the guard catches a peak, the samples
      // reaching the DAC are no longer the ones from the file. `m.over` can latch on a hot moment
      // before gain reduction starts, so it counts as "guard lit" for the same reason.
      var guardLit = !!f.limiter_engaged || !!m.over;
      paintPath(d, m, f);
      els.lampPower.classList.toggle('on', state.transport !== 'Stopped');
      // DSD reaching the DAC is the result of filtering, so the transparency lamp stays off even
      // when the device happens to run at the decimator's own rate.
      // Three states, not two: exact samples through a shared OS mixer are not the same
      // promise as exact samples handed straight to the device. Same-rate shared output is
      // necessary but not sufficient (system volume and other clients can still mix in).
      var exact = !!f.bit_perfect && !f.dsd && !guardLit;
      var direct = outputDirect();
      els.lampBit.textContent = exact && !direct ? 'SHARED' : 'BIT\u00a0PERFECT';
      els.lampBit.classList.toggle('on', exact && direct);
      els.lampBit.classList.toggle('shared', exact && !direct);
      els.lampGuard.classList.toggle('on', guardLit);
      els.lampOverL.classList.toggle('on', m.vu_l > -55);
      els.lampOverR.classList.toggle('on', m.vu_r > -55);
      var ceil = parseFloat(els.limCeil.value || '-1');
      els.lampClipL.classList.toggle('on', m.true_peak_l > ceil - 0.5);
      els.lampClipR.classList.toggle('on', m.true_peak_r > ceil - 0.5);

      // An idle DeckState carries placeholder geometry (rate 44100, 0 channels). Showing it reads
      // as a broken device, so the plate goes to dashes until something is actually loaded.
      var loaded = state.transport !== 'Stopped' || f.source_rate > 0 || d.channels > 0;
      if (!loaded) {
        els.srcFormat.textContent = '—';
        els.srcRate.textContent = '—';
        els.devRate.textContent = state.deviceName || '—';
        els.latency.textContent = '—';
      } else {
        if (f.dsd) {
          // the decimator already divided the bit rate by 8, so say what went in and what came out
          els.srcFormat.textContent = 'DSD \u2192 ' + khzOf(f.source_rate) + 'k PCM';
        } else {
          els.srcFormat.textContent = (BITS[f.source_bits] || '??') + ' bit ' + (f.resampled ? 'SRC' : 'native');
        }
        els.srcRate.textContent = f.source_rate
          ? (f.dsd ? '2.8 MHz bits' : f.source_rate + ' Hz')
          : '—';
        els.devRate.textContent = f.device_rate + ' Hz · ' + d.channels + 'ch';
        els.latency.textContent = d.latency_frames ? Math.round((d.latency_frames / Math.max(1, d.device_rate)) * 1000) + ' ms' : '—';
      }
    }
  }

  var TIME_BUCKET_LABELS = ['<=2', '2-5', '5-10', '10-20', '20-50', '50-100', '100-250', '>250'];
  function timingBuckets(hist) {
    if (!hist || hist.length < 2) return '';
    var out = [];
    for (var i = 1; i < hist.length; i++) {
      if (hist[i] > 0) out.push(TIME_BUCKET_LABELS[i] + 'ms:' + hist[i]);
    }
    return out.join(' ');
  }

  // The path strip is the honest version of a "bit perfect" badge: each block lights only if a
  // sample actually passed through it this second, so an all-dark row between DECODE and DAC is
  // the claim being demonstrated rather than asserted.
  function paintPath(d, m, f) {
    var active = state.transport !== 'Stopped';
    var guardLit = !!f.limiter_engaged || !!m.over;
    els.stDecode.classList.toggle('act', active);
    els.stDecode.classList.toggle('cold', active);
    els.stSrc.classList.toggle('act', active && !!f.resampled);
    els.stTrim.classList.toggle('act', active && !!f.gain_applied);
    els.stGuard.classList.toggle('act', active && guardLit);
    els.stGuard.classList.toggle('red', active && guardLit);
    els.stFold.classList.toggle('act', active && !!f.channel_adapted);
    els.stOut.classList.toggle('act', active);
    els.stOut.classList.toggle('cold', active);
    // Two things that make the deck lie to the ear while every meter still looks healthy: the DAC's
    // clock disagreeing with the feed rate (everything shifts in pitch), and the ring running dry
    // (silence stitched into the music). Neither shows up in a VU needle, so both get said in words.
    var clockBad = d.device_clock_hz > 0 && d.device_clock_hz !== f.device_rate;
    els.stOut.classList.toggle('warn', clockBad);
    if (d.underrun_frames > 0) els.stFold.classList.add('warn');
    if (!active) { els.pathTail.textContent = 'idle'; return; }
    if (clockBad) {
      els.pathTail.textContent = 'CLOCK ' + (d.device_clock_hz / 1000).toFixed(1) + ' kHz \u00b7 feed '
        + (f.device_rate / 1000).toFixed(1) + ' kHz \u2014 pitch will be off';
      return;
    }
    if (f.dsd) {
      els.stDecode.classList.add('act');
      els.pathTail.textContent = 'DSD \u2192 PCM \u00b7 CIC5 \u00b7 ' + f.source_rate + ' Hz';
    } else if (f.bit_perfect && !guardLit) {
      var route = d.exclusive_error ? ' \u00b7 EXCL refused'
        : (!outputDirect() ? ' \u00b7 shared output' : '');
      els.pathTail.textContent = 'bit-exact \u00b7 ' + f.source_rate + ' Hz \u2192 ' + f.device_rate + ' Hz' + route;
    } else if (f.resampled) {
      els.pathTail.textContent = 'polyphase SRC \u00b7 ' + f.source_rate + ' \u2192 ' + f.device_rate + ' Hz';
    } else if (f.gain_applied) {
      els.pathTail.textContent = 'trim applied';
    } else if (f.volume_applied) {
      els.pathTail.textContent = 'volume ' + state.volumeDb.toFixed(1) + ' dB';
    } else if (f.channel_adapted) {
      els.pathTail.textContent = 'channel fold';
    } else {
      els.pathTail.textContent = m.over ? 'guard at ceiling' : 'guard armed, silent';
    }
    if (d.underrun_frames > 0) {
      els.pathTail.textContent += ' \u00b7 lost ' + Math.round(d.underrun_frames / (f.device_rate || 1) * 100) / 100 + ' s';
    }
    // The ring running dry and the audio thread missing its period are different faults and need
    // different names on the deck. Both used to live only in a log the listener never opens,
    // which is how a scheduling problem got blamed on the disc.
    if (d.cb_late > 0) {
      els.pathTail.textContent += ' \u00b7 device late ' + d.cb_late + ' (max '
        + Math.round(d.cb_late_max_us / 1000) + ' ms)';
    }
    if (d.read_slow > 0) {
      els.pathTail.textContent += ' \u00b7 slow IO ' + d.read_slow + ' (max '
        + Math.round(d.read_slow_max_us / 1000) + ' ms)';
    }
    // The thresholds above only see gross faults. A deck can be 10 ms late on every callback,
    // or do a run of 40 ms reads, and still show zero in both counters — the buckets say it.
    var jitter = timingBuckets(d.cb_hist);
    var reads = timingBuckets(d.io_hist);
    if (jitter) els.pathTail.textContent += ' \u00b7 jitter ' + jitter;
    if (reads) els.pathTail.textContent += ' \u00b7 reads ' + reads;
  }

  var lastT = performance.now();
  function frame(now) {
    var dt = Math.min(0.1, (now - lastT) / 1000);
    lastT = now;
    if (DEMO) demoStep(dt);
    paint(dt);
    requestAnimationFrame(frame);
  }

  // ------------------------------------------------------------------ snapshot plumbing

  function applySnapshot(s) {
    if (!s || !s.deck) return;
    state.snapshot = s;
    var d = s.deck, m = s.meters;
    state.transport = d.transport;
    // Exclusive mode only exists while a stream does. Before any reel is loaded the button is a
    // preference, so a stopped deck must not turn it back off; once a reel is held, the engine's
    // answer is the truth (a busy device refuses and this goes back to false).
    if (state.loadedDir && !!d.exclusive !== state.exclusive) {
      state.exclusive = !!d.exclusive;
      paintExcl();
    }
    state.elapsed = d.track_elapsed_secs || 0;
    // The scrub bar is per track. `duration_secs` from the engine is the whole
    // album, so using it here made the bar crawl and reset on every track.
    var tr = currentTrack();
    state.total = (tr && tr.duration_secs) || 0;
    state.albumProgress = d.duration_secs > 0 ? (d.elapsed_secs || 0) / d.duration_secs : 0;
    state.guard = m.gain_reduction_db || 0;
    vuL.set(m.vu_l, m.over, m.true_peak_l);
    vuR.set(m.vu_r, m.over, m.true_peak_r);
    var label = 'no reel loaded';
    if (d.track_frames_total > 0 || state.reels.length) {
      var t = currentTrack();
      if (t) {
        label = (t.track_no ? t.track_no + '. ' : '') + (t.title || 'untitled') +
          '  —  ' + (t.artist || '');
      }
    }
    els.nowPlaying.textContent = label;
    markPlaying(d.track_index);
  }

  function currentTrack() {
    var a = state.reels[state.album];
    if (!a) return null;
    var idx = state.snapshot && state.snapshot.deck ? state.snapshot.deck.track_index : 0;
    return a.tracks[idx] || a.tracks[0] || null;
  }

  function startPolling() {
    if (!HAS_BRIDGE || DEMO) return;
    var tick = function () {
      call('snapshot').then(applySnapshot).catch(function () { /* engine busy; next tick */ });
      // 60 Hz: the meters are read from atomics, so a poll costs a mutex and a JSON reply. At
      // 30 Hz the needle visibly trailed transients by the time it was drawn.
      setTimeout(tick, 16);
    };
    tick();
  }

  // ------------------------------------------------------------------ library

  function renderAlbums() {
    els.albumList.textContent = '';
    state.reels.forEach(function (r, i) {
      var li = document.createElement('li');
      li.className = 'album' + (i === state.album ? ' sel' : '');
      // The column is ~130 px wide, so album names are cut short on purpose; the tooltip is where
      // the rest of the name and the folder live.
      var where = /^(\/|[A-Za-z]:\\|~)/.test(r.dir || '') ? r.dir : '';
      li.title = (r.album || 'untitled') + (where ? '\n' + where : '');
      var title = document.createElement('span');
      title.className = 'nm';
      title.textContent = r.album || 'untitled';
      var sub = document.createElement('span');
      sub.className = 'sub';
      // Reel.sample_rate arrives in Hz; the plate wants kHz. An earlier draft printed "0.096k".
      var khz = r.sample_rate > 1000 ? Math.round(r.sample_rate / 100) / 10 : r.sample_rate;
      sub.textContent = (r.artist || '—') + (r.year ? ' · ' + r.year : '');
      var mt = document.createElement('span');
      mt.className = 'mt';
      mt.textContent = r.tracks.length + 't · ' + khz + 'k/' + r.bits + 'b';
      // one image + sheet: the boundaries are sectors inside a file, not file joins
      if (r.tracks.some(function (t) { return t.range; })) {
        var b = document.createElement('span');
        b.className = 'cue';
        b.textContent = 'CUE';
        b.title = 'tracks carved from one image file by a cue sheet';
        mt.appendChild(b);
      }
      // declared before use: appending to `line` above its declaration threw inside the forEach
      // callback, which an event listener swallows, so the shelf rendered as an empty list while
      // the header still reported the albums that had arrived
      var line = document.createElement('span');
      var rm = document.createElement('button');
      rm.className = 'rm';
      rm.title = 'take this album off the shelf';
      rm.textContent = '×';
      rm.addEventListener('click', function (ev) {
        ev.stopPropagation();
        removeFromShelf(i);
      });
      // The × rides on the title line: the metadata line below already runs out of room at this
      // panel width, and a delete affordance pushed past the right edge is not an affordance.
      var head = document.createElement('span');
      head.className = 'head';
      head.appendChild(title);
      head.appendChild(rm);
      line.appendChild(sub);
      line.appendChild(mt);
      li.appendChild(head);
      li.appendChild(line);
      li.addEventListener('click', function () {
        selectAlbum(i);
        // On a phone the tracks live behind their own tab: picking an album is asking for them.
        if (phoneLayout()) setDrawerTab('reel');
      });
      els.albumList.appendChild(li);
    });
    if (!state.reels.length) {
      var empty = document.createElement('li');
      empty.className = 'empty';
      empty.textContent = 'Add albums… to line up a shelf';
      empty.style.cursor = 'default';
      empty.style.color = '#6b6157';
      els.albumList.appendChild(empty);
    }
    paintCover();
  }

  /// The sleeve carries the loaded album's cover when the files have one, and the album's name and
  /// artist when they do not. Real artwork replaces the placeholder entirely.
  function paintCover() {
    var r = state.reels[state.album];
    els.coverTitle.textContent = r ? (r.album || 'untitled') : 'no reel loaded';
    var by = r ? [r.artist, r.year].filter(Boolean).join(' · ') : '';
    els.coverArtist.textContent = by;
    loadCover(r ? r.dir : '');
  }

  // One request at a time: covers are big, and clicking through the shelf quickly must not let an
  // older album's picture land on the new selection.
  var coverSeq = 0;
  function showCover(url) {
    var sleeve = els.coverArt.parentElement;
    if (url) {
      els.coverArt.src = url;
      sleeve.classList.add('has-art');
    } else {
      sleeve.classList.remove('has-art');
      els.coverArt.removeAttribute('src');
    }
  }
  function loadCover(dir) {
    var seq = ++coverSeq;
    if (!dir || DEMO) { showCover(null); return; }
    call('cover_art', { dir: dir }).then(function (url) {
      if (seq !== coverSeq) return;
      showCover(url || null);
    }).catch(function () {
      if (seq === coverSeq) showCover(null);
    });
  }

  /// Which panel the phone drawer shows. On a phone the drawer is one long scroll; tabs keep
  /// the reel list one tap away instead of two screens down. On the desktop the drawer is the
  /// second column where every panel is visible, so these classes only act in the phone media
  /// query.
  function setDrawerTab(t) {
    if (!els.side) return;
    els.side.classList.remove('tab-shelf', 'tab-reel', 'tab-cover');
    els.side.classList.add('tab-' + t);
    if (!els.drawerTabs) return;
    var btns = els.drawerTabs.querySelectorAll('.tab');
    for (var i = 0; i < btns.length; i++) {
      btns[i].classList.toggle('on', btns[i].getAttribute('data-tab') === t);
    }
  }

  function phoneLayout() {
    return !!(window.matchMedia && window.matchMedia('(max-width: 700px)').matches);
  }

  function setShelfOpen(open) {
    els.rack.classList.toggle('shelf-open', !!open);
  }

  function selectAlbum(i) {
    state.album = i;
    var r = state.reels[i];
    state.selectedDir = r ? (r.dir || '') : '';
    renderAlbums();
    renderTracks();
    // Choosing an album is not playing it: the drawer stays open so the listener can pick which
    // track starts the reel. It closes when a track is actually played (see playTrack), which is
    // the moment the needles and the transport should be visible again on a phone.
  }

  /// Index of the reel whose folder is `dir`, or -1. The shelf and the engine are re-read together,
  /// so a rescan can reorder the list; selection follows the folder, not the position.
  function indexOfDir(dir) {
    if (!dir) return -1;
    for (var i = 0; i < state.reels.length; i++) {
      if (state.reels[i].dir === dir) return i;
    }
    return -1;
  }

  function renderTracks() {
    els.trackList.textContent = '';
    var a = state.reels[state.album];
    if (!a) { state.busy = false; return; }
    els.contFlag.classList.toggle('on', !!a.continuous);
    a.tracks.forEach(function (t, i) {
      var li = document.createElement('li');
      li.dataset.i = String(i);
      var num = document.createElement('span');
      num.className = 'num';
      num.textContent = (t.track_no || (i + 1));
      var nm = document.createElement('span');
      nm.className = 'nm';
      nm.textContent = t.title || t.path.split('/').pop();
      var mt = document.createElement('span');
      mt.className = 'mt';
      mt.textContent = fmtTime(t.duration_secs) + ' ' + (BITS[t.bit_depth] || '??');
      li.appendChild(num); li.appendChild(nm); li.appendChild(mt);
      li.addEventListener('click', function () { playTrack(i); });
      els.trackList.appendChild(li);
    });
  }

  function markPlaying(idx) {
    var kids = els.trackList.children;
    for (var i = 0; i < kids.length; i++) {
      kids[i].classList.toggle('playing', i === idx);
    }
  }

  /// Play one row of the reel — the single click, and the second click of a double click, both land
  /// here. Two things keep it quick: the reel is loaded only when the engine is not already holding
  /// it, and an immediate repeat of the row just asked for is dropped. Loading tears the stream
  /// down and reopens the file, and on a slow disc that is half a second of silence per click —
  /// twice per double click, which is exactly how this felt: click a track, wait, click again.
  function playTrack(i) {
    if (state.album < 0) return;
    var r = state.reels[state.album];
    if (!r) return;
    var now = Date.now();
    if (state.album === playTrack.at_album && i === playTrack.at_i && now - playTrack.at_ms < 400) return;
    playTrack.at_album = state.album;
    playTrack.at_i = i;
    playTrack.at_ms = now;
    // A track starting is the moment to show the deck again on a phone.
    if (window.matchMedia && window.matchMedia('(max-width: 700px)').matches) setShelfOpen(false);
    var dir = r.dir || '';
    if (DEMO) { state.loadedDir = dir; demoLoad(i); return; }
    var seek = function () { return call('seek_track', { track: i, frame: 0 }); };
    if (state.loadedDir === dir) {
      seek().catch(function (e) { toast(String(e), true); });
      return;
    }
    call('load_reel', { index: state.album }).then(function () {
      state.loadedDir = dir;
      // Req::Load already starts at track 0, frame 0. Seeking there again flushes the
      // ring that just started playing, which is an audible stop-and-restart.
      if (i === 0) return;
      return seek();
    }).catch(function (e) { toast(String(e), true); });
  }

  // ------------------------------------------------------------------ transport

  function transport(which) {
    if (DEMO) return demoTransport(which);
    call('transport', { which: which }).catch(function (e) { toast(String(e), true); });
  }

  /// Tape-deck auto-reverse: the next album on the shelf takes over when this reel ends.
  function autoReverse() {
    if (state.album < 0 || state.album + 1 >= state.reels.length) return;
    selectAlbum(state.album + 1);
    playTrack(0);
    transport('play');
  }

  /// PLAY starts whatever the deck shows. Two cases need a load first: nothing was ever loaded
  /// ("empty reel" otherwise), and the engine still holds an album that has since been replaced on
  /// the shelf — after the end of a reel, picking another album must not replay the old one.
  function playSelected() {
    var d = state.snapshot && state.snapshot.deck;
    var loaded = d && (d.track_frames_total > 0 || d.transport !== 'Stopped');
    var stale = state.loadedDir !== state.selectedDir;
    if (!DEMO && (!loaded || stale) && state.album >= 0 && state.reels[state.album]) {
      playTrack(0);
      return;
    }
    transport('play');
  }
  els.kPlay.addEventListener('click', playSelected);
  els.kPause.addEventListener('click', function () { transport('pause'); });
  els.kStop.addEventListener('click', function () { transport('stop'); });
  els.kNext.addEventListener('click', function () { transport('next'); });
  els.kPrev.addEventListener('click', function () { transport('prev'); });
  els.kRev.addEventListener('click', function () {
    state.autoRev = !state.autoRev;
    els.kRev.classList.toggle('on', state.autoRev);
    els.kRev.setAttribute('aria-pressed', String(state.autoRev));
    toast(state.autoRev ? 'auto-reverse on: the next album follows this reel' : 'auto-reverse off');
  });

  els.kRew.addEventListener('click', function () {
    if (DEMO) { demo.pos = 0; return; }
    var d = state.snapshot && state.snapshot.deck;
    if (!d) return;
    if (d.track_elapsed_secs > 3) {
      call('seek_track', { track: d.track_index, frame: 0 }).catch(function (e) { toast(String(e), true); });
    } else {
      transport('prev');
    }
  });

  // The playhead is draggable again as of 0.1.2 (0.1.1 deliberately removed click-to-seek).
  // While dragging only a preview is painted; the engine is asked once, on release, because
  // every seek costs a ring flush and a decoder restart.
  (function bindScrub() {
    if (!els.scrubTrack) return;
    var drag = false;
    var frac = 0;

    function fracAt(ev) {
      var r = els.scrubTrack.getBoundingClientRect();
      return Math.max(0, Math.min(1, (ev.clientX - r.left) / Math.max(1, r.width)));
    }

    function paintPreview(f) {
      els.scrubFill.style.width = (f * 100).toFixed(3) + '%';
      els.scrubMark.style.left = (f * 100).toFixed(3) + '%';
      els.tElapsed.textContent = fmtTime(f * state.total);
      // Time bubble riding the playhead: the waveform is gone, so this is the one honest
      // preview of where the seek will land. Clamped at the edges so it stays readable.
      var pct = f * 100;
      els.scrubBub.hidden = false;
      els.scrubBub.textContent = fmtTime(f * state.total);
      els.scrubBub.style.left = pct.toFixed(2) + '%';
      els.scrubBub.style.transform =
        'translateX(' + (pct < 4 ? '0' : pct > 96 ? '-100%' : '-50%') + ')';
    }

    // The reel the engine actually holds: the selected album in the shelf may differ from
    // what is playing, and the seek needs the playing track's own sample rate.
    function loadedReel() {
      if (state.loadedDir) {
        for (var i = 0; i < state.reels.length; i++) {
          if (state.reels[i].dir === state.loadedDir) return state.reels[i];
        }
      }
      return state.reels[state.album] || null;
    }

    function commit() {
      var d = state.snapshot && state.snapshot.deck;
      var reel = loadedReel();
      var t = reel && d ? reel.tracks[d.track_index] : null;
      var secs = frac * (state.total || 0);
      if (DEMO) { demo.pos = secs; return; }
      if (!d || !t) return;
      var rate = t.sample_rate || d.device_rate || 44100;
      call('seek_track', { track: d.track_index, frame: Math.round(secs * rate) })
        .catch(function (e) { toast(String(e), true); });
    }

    els.scrubTrack.addEventListener('pointerdown', function (ev) {
      if (!state.total) return;
      ev.preventDefault();
      drag = true;
      state.scrubbing = true;
      els.scrubTrack.setPointerCapture(ev.pointerId);
      frac = fracAt(ev);
      paintPreview(frac);
    });
    els.scrubTrack.addEventListener('pointermove', function (ev) {
      if (!drag) return;
      frac = fracAt(ev);
      paintPreview(frac);
    });
    function end(ev) {
      if (!drag) return;
      drag = false;
      state.scrubbing = false;
      els.scrubBub.hidden = true;
      if (ev && ev.pointerId !== undefined && els.scrubTrack.hasPointerCapture(ev.pointerId)) {
        els.scrubTrack.releasePointerCapture(ev.pointerId);
      }
      commit();
    }
    els.scrubTrack.addEventListener('pointerup', end);
    els.scrubTrack.addEventListener('pointercancel', function () {
      drag = false;
      state.scrubbing = false;
      els.scrubBub.hidden = true;
    });
  })();

  document.addEventListener('keydown', function (ev) {
    if (ev.target && /INPUT|SELECT|TEXTAREA/.test(ev.target.tagName)) return;
    if (ev.code === 'Space') { ev.preventDefault(); if (state.transport === 'Playing') transport('pause'); else playSelected(); }
    else if (ev.key === 'ArrowRight') transport('next');
    else if (ev.key === 'ArrowLeft') transport('prev');
    else if (ev.key === 's' || ev.key === 'S') transport('stop');
  });

  // ------------------------------------------------------------------ settings

  // Nothing may be written to the preference file until the previous session has actually been
  // read back. `applyConfig()` runs during restore, and at that moment the shelf is still the empty
  // starting value — so saving there wrote an empty shelf over the one just loaded, and every
  // launch quietly erased the folders the user had put on it.
  var prefsLoaded = false;
  function savePrefs() {
    if (DEMO || !HAS_BRIDGE || !prefsLoaded) return;
    // The shelf and library switch are Rust-owned now; save_prefs only writes config/device and
    // preserves whatever shelf the library window may have changed in the meantime.
    call('save_prefs', {
      prefs: {
        config: cfgFromForm(),
        device_id: state.currentDevice
      }
    }).catch(function () { /* non-fatal: the deck still works, it just forgets */ });
  }

  // The guard's three numbers are one decision, not three: a listener thinks "catch true overs"
  // or "be safe when I transcode", not "ceiling −2 dBTP with a 5 ms look-ahead". Presets set the
  // fields; Custom reveals them for the rare case where a number actually matters.
  var GUARD_PRESETS = {
    safe:   { ceiling_dbtp: -1.0, lookahead_ms: 3, release_ms: 120 },
    strict: { ceiling_dbtp: -2.0, lookahead_ms: 5, release_ms: 200 }
  };

  function guardPresetFromCfg(c) {
    if (!c.limiter_enabled) return 'off';
    for (var k in GUARD_PRESETS) {
      var p = GUARD_PRESETS[k];
      if (Math.abs((c.ceiling_dbtp || 0) - p.ceiling_dbtp) < 1e-6 &&
          Math.abs((c.lookahead_ms || 0) - p.lookahead_ms) < 1e-6 &&
          Math.abs((c.release_ms || 0) - p.release_ms) < 1e-6) return k;
    }
    return 'custom';
  }

  function paintGuardPreset() {
    els.guardFields.hidden = els.guardPreset.value !== 'custom';
  }

  function cfgFromForm() {
    return {
      trim_db: parseFloat(els.trim.value || '0'),
      volume_db: state.volumeDb,
      limiter_enabled: els.guardPreset.value !== 'off',
      ceiling_dbtp: parseFloat(els.limCeil.value || '-1'),
      lookahead_ms: parseFloat(els.limLook.value || '3'),
      release_ms: parseFloat(els.limRel.value || '120'),
      vu_reference_db: parseFloat(els.vuRef.value || '-18'),
      buffer_ms: parseInt(els.bufMs.value || '250', 10),
      exclusive: !!state.exclusive
    };
  }

  function applyConfig() {
    var c = cfgFromForm();
    state.vuAlign = c.vu_reference_db;
    vuL.setReference(c.vu_reference_db);
    vuR.setReference(c.vu_reference_db);
    if (!DEMO) call('set_config', { cfg: c }).catch(function (e) { toast(String(e), true); });
    savePrefs();
  }

  // ------------------------------------------------------------------ volume

  // The knob is gain inside the engine, not the system mixer: the OS volume can stay at whatever
  // the rest of the machine wants and the deck still has its own level. It only attenuates, so it
  // can never push a master past the ceiling the guard is holding.
  var VOL_MIN = -60;
  var volumeSentAt = 0;

  function dbFromTaper(p) {
    var q = 1 - Math.max(0, Math.min(1, p));
    return VOL_MIN * q * q;
  }

  function taperFromDb(db) {
    return 1 - Math.sqrt(Math.max(0, Math.min(1, -db / -VOL_MIN)));
  }

  function paintVolume() {
    var deg = -135 + 270 * taperFromDb(state.volumeDb);
    els.gainDial.style.transform = 'rotate(' + deg.toFixed(2) + 'deg)';
    els.gainVal.textContent = state.volumeDb.toFixed(1);
    els.gainKnob.setAttribute('aria-valuenow', state.volumeDb.toFixed(1));
    els.gainKnob.setAttribute('aria-valuetext', state.volumeDb.toFixed(1) + ' dB');
  }

  // `commit` forces a send (pointer release) and writes the preference file, so a drag does not
  // hammer the engine channel and the saved level is the one the knob ended on.
  function setVolume(db, commit) {
    db = Math.max(VOL_MIN, Math.min(0, db));
    if (db > -0.05) db = 0;   // do not show "-0.0" when the knob is all the way up
    if (!commit && Math.abs(db - state.volumeDb) < 1e-4) return;
    state.volumeDb = db;
    paintVolume();
    if (DEMO) return;
    var now = Date.now();
    if (commit || now - volumeSentAt > 60) {
      volumeSentAt = now;
      call('set_volume', { db: db }).catch(function (e) { toast(String(e), true); });
    }
    if (commit) savePrefs();
  }

  (function bindVolume() {
    var drag = null;
    var lastTapAt = 0;
    els.gainKnob.addEventListener('pointerdown', function (ev) {
      ev.preventDefault();
      // preventDefault stops the browser focusing a plain div, and the arrow keys need that
      els.gainKnob.focus();
      drag = { y: ev.clientY, p: taperFromDb(state.volumeDb), moved: false };
      els.gainKnob.classList.add('drag');
      els.gainKnob.setPointerCapture(ev.pointerId);
    });
    els.gainKnob.addEventListener('pointermove', function (ev) {
      if (!drag) return;
      if (Math.abs(ev.clientY - drag.y) > 3) drag.moved = true;
      // vertical travel, because a 46 px circle is not a comfortable rotary target; Shift is fine
      var span = ev.shiftKey ? 600 : 150;
      setVolume(dbFromTaper(drag.p + (drag.y - ev.clientY) / span), false);
    });
    function release(ev) {
      if (!drag) return;
      var wasTap = !drag.moved;
      drag = null;
      els.gainKnob.classList.remove('drag');
      if (ev && ev.pointerId !== undefined && els.gainKnob.hasPointerCapture(ev.pointerId)) {
        els.gainKnob.releasePointerCapture(ev.pointerId);
      }
      setVolume(state.volumeDb, true);
      // A touch screen has neither wheel nor double click: two taps on the knob are the way to
      // put it back to 0 dB.
      if (wasTap) {
        var now = Date.now();
        if (now - lastTapAt < 350) { setVolume(0, true); lastTapAt = 0; }
        else lastTapAt = now;
      } else {
        lastTapAt = 0;
      }
    }
    els.gainKnob.addEventListener('pointerup', release);
    els.gainKnob.addEventListener('pointercancel', release);
    els.gainKnob.addEventListener('wheel', function (ev) {
      ev.preventDefault();
      // one notch is half a dB, like a detented knob: predictable at any point of the travel
      setVolume(state.volumeDb - Math.sign(ev.deltaY) * 0.5, true);
    }, { passive: false });
    els.gainKnob.addEventListener('dblclick', function () { setVolume(0, true); });
    els.gainKnob.addEventListener('keydown', function (ev) {
      var step = ev.shiftKey ? 0.1 : 0.5;
      var move = {
        ArrowUp: step, ArrowRight: step,
        ArrowDown: -step, ArrowLeft: -step,
        PageUp: 3, PageDown: -3
      };
      if (ev.key === 'Home') { setVolume(0, true); ev.preventDefault(); return; }
      if (ev.key === 'End') { setVolume(VOL_MIN, true); ev.preventDefault(); return; }
      if (!(ev.key in move)) return;
      ev.preventDefault();
      setVolume(state.volumeDb + move[ev.key], true);
    });
    paintVolume();
  })();

  els.trim.addEventListener('input', function () {
    var v = parseFloat(els.trim.value);
    els.trimVal.textContent = (v >= 0 ? '+' : '') + v.toFixed(1) + ' dB';
  });
  // No Apply button: every console change goes to the engine as it is made. Coalesced because a
  // number input fires once per spinner step, and a buffer change rebuilds the stream.
  var applyTimer = 0;
  function applySoon(ms) {
    clearTimeout(applyTimer);
    applyTimer = setTimeout(applyConfig, ms || 150);
  }
  els.trim.addEventListener('change', function () { applySoon(150); });
  [els.limCeil, els.limLook, els.limRel, els.vuRef].forEach(function (el) {
    el.addEventListener('change', function () { applySoon(150); });
  });
  // A ring change tears the stream down and reopens it, so give the value time to settle
  // instead of rebuilding once per spinner step.
  els.bufMs.addEventListener('change', function () { applySoon(600); });
  els.guardPreset.addEventListener('change', function () {
    var p = GUARD_PRESETS[els.guardPreset.value];
    if (p) {
      els.limCeil.value = p.ceiling_dbtp;
      els.limLook.value = p.lookahead_ms;
      els.limRel.value = p.release_ms;
    }
    paintGuardPreset();
    applyConfig();
  });
  paintGuardPreset();

  function refreshDevices() {
    if (DEMO) {
      state.devices = [
        { id: 'demo-1', name: 'Studio DAC (USB)', host: 'CoreAudio', manufacturer: '', rates: [44100, 48000, 88200, 96000, 192000], channels: [2], formats: ['F32'], is_default: true }
      ];
      state.currentDevice = 'demo-1';
      renderDevices();
      return;
    }
    call('list_devices').then(function (r) {
      state.devices = (r && r.devices) || [];
      state.currentDevice = (r && r.current) || '';
      renderDevices();
    }).catch(function (e) { toast(String(e), true); });
  }

  function renderDevices() {
    els.deviceSel.textContent = '';
    var maxRate = function (d) {
      var m = 0;
      (d.rates || []).forEach(function (r) { if (r > m) m = r; });
      return m;
    };
    state.devices.forEach(function (d) {
      var o = document.createElement('option');
      o.value = d.id;
      // rates arrive in Hz; the plate wants 192k, not 192000k
      var khz = maxRate(d) ? (Math.round(maxRate(d) / 100) / 10) + 'k' : 'no rates';
      o.textContent = d.name + (d.id === state.currentDevice ? '  \u25cf' : (d.is_default ? '  (default)' : '')) +
        ' \u00b7 ' + khz + ' max \u00b7 ' + (d.formats || []).join('/');
      els.deviceSel.appendChild(o);
    });
    if (state.currentDevice) {
      els.deviceSel.value = state.currentDevice;
      var cur = state.devices.filter(function (d) { return d.id === state.currentDevice; })[0];
      if (cur) state.deviceName = cur.name;
    }
    // On a phone the selector is replaced by this one line: one output, no exclusive mode.
    var shown = state.devices.filter(function (d) { return d.id === state.currentDevice; })[0] || state.devices[0];
    els.deviceLabel.textContent = shown
      ? shown.name + ' \u00b7 ' + (shown.formats || []).join('/')
      : 'no output device';
    els.deviceSel.onchange = function () {
      if (DEMO) return;
      call('set_device', { id: els.deviceSel.value }).then(function () {
        state.currentDevice = els.deviceSel.value;
        toast('output device changed');
        renderDevices();
        savePrefs();
      }).catch(function (e) {
        toast(String(e), true);
        // the engine kept the old device; put the selector back where it belongs
        renderDevices();
      });
    };
    paintExcl();
  }

  // Exclusive mode is not a second audio path. On Linux it opens the hardware PCM (hw:) instead
  // of the mixer-backed default, because ALSA's hw device talks to the card directly. On macOS
  // there is only one device id: exclusivity is CoreAudio hog mode, a property the engine sets on
  // that device, so the button asks the engine and the engine reads the device back. On Windows
  // it is WASAPI exclusive mode - same shape as hog: one device id, engine-driven, read back.
  function isExclusive(id) { return /:hw:/.test(id || ''); }

  function exclOn() {
    if (state.platform === 'macos' || state.platform === 'windows') return !!state.exclusive;
    return isExclusive(state.currentDevice);
  }

  /// The hw: device on the same card as `id`, so switching does not silently change DACs.
  function hwCounterpart(id) {
    var m = /CARD=([^,]+)/.exec(id || '');
    var card = m ? m[1] : '';
    var hw = state.devices.filter(function (d) {
      return isExclusive(d.id) && (!card || d.id.indexOf('CARD=' + card) >= 0);
    });
    if (hw.length) return hw[0].id;
    // "default" names no card: the first hardware PCM is the best guess.
    hw = state.devices.filter(function (d) { return isExclusive(d.id); });
    return hw.length ? hw[0].id : '';
  }

  function paintExcl() {
    var on = exclOn();
    els.btnExcl.classList.toggle('on', on);
    els.btnExcl.setAttribute('aria-pressed', String(on));
  }

  // Is the OS handing our samples straight to the device with nothing else mixed in?
  // macOS answers with the real hog state, Windows with the real WASAPI exclusive state,
  // Linux with a direct hw: PCM; Android has no exclusive output in this engine.
  function outputDirect() {
    var d = state.snapshot && state.snapshot.deck;
    if (state.platform === 'macos' || state.platform === 'windows') return !!(d && d.exclusive);
    if (state.platform === 'linux') return isExclusive(state.currentDevice);
    return false;
  }

  function chooseDevice(id, quiet) {
    return call('set_device', { id: id }).then(function () {
      state.currentDevice = id;
      renderDevices();
      savePrefs();
      if (!quiet) toast('output: ' + id);
    });
  }

  els.btnExcl.addEventListener('click', function () {
    if (DEMO) { toast('exclusive mode needs the engine'); return; }
    // macOS (hog) and Windows (WASAPI exclusive) are engine-driven: the button asks, the
    // engine negotiates with the device and answers with what it actually got.
    if (state.platform === 'macos' || state.platform === 'windows') {
      var want = !state.exclusive;
      var c = cfgFromForm();
      c.exclusive = want;
      call('set_config', { cfg: c }).then(function () {
        state.exclusive = want;
        paintExcl();
        savePrefs();
        toast(want ? 'exclusive access on' : 'exclusive access off');
      }).catch(function (e) {
        // The engine tried, was refused (usually another player holding the device), resumed
        // without it, and said why. The button keeps reading the device, not the wish.
        toast(String(e), true);
        paintExcl();
      });
      return;
    }
    if (isExclusive(state.currentDevice)) {
      var back = state.prevDevice ||
        (state.devices.filter(function (d) { return d.is_default; })[0] || {}).id ||
        (state.devices[0] || {}).id || '';
      state.prevDevice = '';
      chooseDevice(back).catch(function (e) { toast(String(e), true); });
      return;
    }
    var hw = hwCounterpart(state.currentDevice);
    if (!hw) { toast('no hardware device for this output', true); return; }
    state.prevDevice = state.currentDevice;
    chooseDevice(hw).catch(function (e) {
      // a busy hw: device is the usual failure: another player holds it exclusively
      state.prevDevice = '';
      toast(String(e), true);
      renderDevices();
    });
  });

  els.btnLibrary.addEventListener('click', function () {
    if (DEMO) { toast('library window runs in the desktop app'); return; }
    if (state.platform === 'android') { toast('library is not available on Android yet', true); return; }
    call('library_open').catch(function (e) { toast(String(e), true); });
  });

  els.btnMini.addEventListener('click', function () {
    if (DEMO) { toast('mini player runs in the desktop app'); return; }
    if (state.platform === 'android') { toast('mini player is not available on Android yet', true); return; }
    call('mini_open').catch(function (e) { toast(String(e), true); });
  });

  els.btnOpen.addEventListener('click', function () {
    if (DEMO) { demoLibrary(); return; }
    // The picker is a Rust command: see pick_album_folders for why not the JS guest binding.
    call('pick_album_folders')
      .then(function (add) {
        if (!add || !add.length) return;
        var next = state.shelf.slice();
        var skipped = 0;
        add.forEach(function (p) {
          if (next.indexOf(p) >= 0) return;
          if (next.length >= 15) { skipped += 1; return; }
          next.push(p);
        });
        if (skipped) toast('shelf is full (15) — ' + skipped + ' folder' + (skipped === 1 ? '' : 's') + ' not added', true);
        if (next.length === state.shelf.length) return;
        return setShelf(next);
      })
      .catch(function (e) { toast(String(e), true); });
  });

  /// Replace the shelf and re-read it. Cheap by design: one folder is a dozen file opens, so even
  /// ten albums is a fraction of a second, and re-reading keeps the engine's reel list and this
  /// list's indexes identical (which `load_reel` depends on).
  function setShelf(dirs) {
    state.shelf = dirs;
    infoHome = dirs.length ? dirs.length + ' folder' + (dirs.length > 1 ? 's' : '') + ' on the shelf' : 'no shelf yet';
    els.scanInfo.textContent = dirs.length ? 'reading ' + dirs.length + ' folder(s) …' : 'clearing the deck …';
    els.btnClear.hidden = dirs.length === 0;
    if (DEMO || !HAS_BRIDGE) return Promise.resolve();
    var persist = prefsLoaded
      ? call('set_shelf', { shelf: dirs, origin: 'main' }).then(function (clean) {
          if (Array.isArray(clean)) state.shelf = clean;
        })
      : Promise.resolve();
    return persist.then(function () {
      return call('scan_shelf', { roots: state.shelf });
    }).then(function () {
      els.scanInfo.textContent = infoHome;
    }).catch(function (e) {
      toast(String(e), true);
    });
  }

  // A pickup made in the library window (or another window) changes the canonical shelf in Rust.
  // Re-scan the shelf quietly: `scan_shelf` updates the engine's reel list without loading a reel,
  // so whatever is playing keeps playing. Coalesce bursts of clicks into one scan.
  var externalShelfTimer = 0;
  function refreshShelfFromRust(shelf) {
    state.shelf = shelf;
    infoHome = shelf.length ? shelf.length + ' folder' + (shelf.length > 1 ? 's' : '') + ' on the shelf' : 'no shelf yet';
    els.scanInfo.textContent = shelf.length ? 'reading ' + shelf.length + ' folder(s) …' : 'clearing the deck …';
    els.btnClear.hidden = shelf.length === 0;
    clearTimeout(externalShelfTimer);
    externalShelfTimer = setTimeout(function () {
      if (DEMO || !HAS_BRIDGE) return;
      call('scan_shelf', { roots: state.shelf })
        .then(function () { els.scanInfo.textContent = infoHome; })
        .catch(function (e) { toast(String(e), true); });
    }, 140);
  }

  function removeFromShelf(i) {
    var r = state.reels[i];
    if (!r) return;
    if (DEMO) {
      // no engine to re-read from: drop the reel and repaint
      state.reels.splice(i, 1);
      if (state.album === i) {
        state.album = -1;
        els.contFlag.classList.remove('on');
        renderTracks();
      }
      else if (state.album > i) state.album -= 1;
      renderAlbums();
      return;
    }
    var next = state.shelf.filter(function (d) { return d !== r.dir; });
    if (state.album === i) state.album = -1;
    setShelf(next);
  }

  /// Take every album off the shelf, stop the tape and leave the deck empty. This is the "open
  /// something else" gesture: the shelf is one list, so clearing it is how you make room.
  function clearShelf() {
    if (!state.shelf.length && !state.reels.length) return;
    if (DEMO) {
      state.reels = [];
      state.album = -1;
      state.selectedDir = '';
      renderAlbums();
      renderTracks();
      els.btnClear.hidden = true;
      state.wantDir = '';
      state.loadedDir = '';
      toast('shelf cleared');
      return;
    }
    transport('stop');
    state.shelf = [];
    state.album = -1;
    state.selectedDir = '';
    state.wantDir = '';
    state.loadedDir = '';
    setShelf([]);
    toast('shelf cleared');
  }

  /// Two-step confirmation on a destructive button: the first click arms it, the second does it,
  /// and it disarms itself after a few seconds so a stray click cannot clear the shelf later.
  function bindDangerButton(btn, label, fn) {
    var timer = null;
    function disarm() {
      if (timer) { clearTimeout(timer); timer = null; }
      btn.dataset.armed = '';
      btn.classList.remove('armed');
      btn.textContent = label;
    }
    btn.addEventListener('click', function () {
      if (btn.dataset.armed === '1') { disarm(); fn(); return; }
      btn.dataset.armed = '1';
      btn.classList.add('armed');
      btn.textContent = 'Sure?';
      timer = setTimeout(disarm, 3200);
    });
  }

  // ------------------------------------------------------------------ drop a folder on the deck

  /// Tauri hands over the paths of whatever was dragged in; `album_folders` turns a dropped file
  /// into its album folder. Nothing is read here that a click could not also do.
  function addDropped(paths) {
    if (!paths.length) return;
    call('album_folders', { paths: paths })
      .then(function (dirs) {
        if (!dirs || !dirs.length) { toast('that drop had no folder in it', true); return; }
        var next = state.shelf.slice();
        var fresh = 0;
        var skipped = 0;
        dirs.forEach(function (d) {
          if (next.indexOf(d) >= 0) return;
          if (next.length >= 15) { skipped += 1; return; }
          next.push(d);
          fresh += 1;
        });
        // open what was just dropped, once the scan gets to it
        state.wantDir = dirs[0];
        if (!fresh && !skipped) toast('already on the shelf');
        if (skipped) toast('shelf is full (15) — ' + skipped + ' folder' + (skipped === 1 ? '' : 's') + ' not added', true);
        if (!fresh) return;
        return setShelf(next).then(function () {
          if (fresh) toast(fresh + ' album folder' + (fresh === 1 ? '' : 's') + ' added');
        });
      })
      .catch(function (e) { toast(String(e), true); });
  }

  function showDrop(on) {
    els.dropzone.hidden = !on;
  }

  function bindDrop() {
    var wv = T && T.webview && typeof T.webview.getCurrentWebview === 'function'
      ? T.webview.getCurrentWebview() : null;
    if (!wv || typeof wv.onDragDropEvent !== 'function') return;
    wv.onDragDropEvent(function (ev) {
      var p = ev.payload || {};
      if (p.type === 'enter' || p.type === 'over') { showDrop(true); return; }
      showDrop(false);
      if (p.type === 'drop') addDropped(p.paths || []);
    }).catch(function (e) { toast('drag & drop unavailable: ' + e, true); });
  }

  els.btnShelf.addEventListener('click', function () { setShelfOpen(true); });
  els.btnShelfClose.addEventListener('click', function () { setShelfOpen(false); });

  if (els.drawerTabs) {
    els.drawerTabs.addEventListener('click', function (ev) {
      var t = ev.target && ev.target.closest ? ev.target.closest('.tab') : null;
      if (t) setDrawerTab(t.getAttribute('data-tab'));
    });
  }

  // Touch has no hover, so the `title` explanations never show. Keep the one line that says what
  // STOP twice and REV do, until the listener taps it away.
  if (els.touchHint) {
    try {
      if (localStorage.getItem('af.hint.dismissed') === '1') els.touchHint.hidden = true;
    } catch (e) { /* storage unavailable: just show it */ }
    els.touchHint.addEventListener('click', function () {
      els.touchHint.hidden = true;
      try { localStorage.setItem('af.hint.dismissed', '1'); } catch (e) { }
    });
  }
  bindDangerButton(els.btnClear, 'Clear', clearShelf);
  bindDangerButton(els.btnEndClear, 'Clear shelf', clearShelf);
  els.btnReplay.addEventListener('click', function () { transport('play'); });
  bindDrop();

  function bindEvents() {
    if (!T || !T.event) return;
    T.event.listen('audioflow://reels', function (ev) {
      var p = ev.payload || {};
      state.reels = p.reels || [];
      infoHome = p.albums + ' album' + (p.albums === 1 ? '' : 's') + ' · ' + p.tracks +
        ' tracks · ' + (p.seconds || 0).toFixed(2) + ' s';
      els.scanInfo.textContent = infoHome;
      // A rescan used to jump back to the first album, which made adding or dropping anything
      // feel like the shelf had been thrown away. Keep the folder that was open; fall back to the
      // first one when it is gone (removed, or a fresh drop that arrived later).
      //
      // The scan is progressive: one `reels` event per folder, so the album that was just dropped
      // arrives in the last event, not the first. `wantDir` therefore survives the partial events,
      // and only the fallback below may move the selection in the meantime.
      var want = indexOfDir(state.wantDir);
      var keep = indexOfDir(state.selectedDir);
      if (state.reels.length) {
        if (want >= 0) { state.wantDir = ''; selectAlbum(want); }
        else if (keep >= 0) selectAlbum(keep);
        else selectAlbum(Math.min(Math.max(state.album, 0), state.reels.length - 1));
      } else {
        state.album = -1;
        state.selectedDir = '';
        renderAlbums();
        renderTracks();
      }
      els.btnClear.hidden = state.shelf.length === 0;
    });

    T.event.listen('audioflow://shelf', function (ev) {
      var p = ev.payload || {};
      if (!Array.isArray(p.shelf)) return;
      if (p.origin === 'main') return;
      if (DEMO || !HAS_BRIDGE || !prefsLoaded) { state.shelf = p.shelf; return; }
      refreshShelfFromRust(p.shelf);
    });

    T.event.listen('audioflow://scan', function (ev) {
      var p = ev.payload || {};
      if (p.state === 'error') {
        els.scanInfo.textContent = 'could not read a folder';
        toast((p.folder || '') + ': ' + (p.error || 'folder unreadable'), true);
      } else if (p.state === 'skipped') {
        // Informational, not an error: the album is still on the shelf, just without the files
        // this build cannot decode. The note comes from the scanner so the wording stays honest.
        toast((p.folder || '') + ': ' + (p.note || 'some files were skipped'), false);
      }
    });
    T.event.listen('audioflow://fatal', function (ev) {
      toast(String(ev.payload || 'engine error'), true);
    });
  }

  // ------------------------------------------------------------------ demo programme

  var demo = { pos: 0, dur: 0, track: 0, playing: false, t: 0, order: [], rate: 96 };

  function demoLibrary() {
    var mk = function (name, n, secs) {
      var out = [];
      for (var i = 0; i < n; i++) out.push({
        path: '/demo/' + name + '/' + (i + 1) + '.flac',
        title: ['On the Run', 'Breathe', 'Time', 'Us and Them', 'The Great Gig', 'Money'][i % 6] + ' ' + (i + 1),
        artist: 'Demo Ensemble', album: name, track_no: i + 1, track_total: n,
        duration_secs: secs[i], duration_frames: Math.round(secs[i] * 96000),
        sample_rate: 96000, bit_depth: 'S24', codec: 'Flac', channels: 2, disc_no: 1, year: 1973, genre: 'Rock'
      });
      return {
        album: name, artist: 'Demo Ensemble', year: 1973, genre: 'Rock', dir: '/demo/' + name,
        tracks: out, duration_secs: secs.reduce(function (a, b) { return a + b; }, 0),
        sample_rate: 96000, bits: '24', codec: 'flac', continuous: true
      };
    };
    state.reels = [
      mk('Dark Side of the Moon', 8, [3.2, 4.1, 5.0, 3.4, 2.9, 4.4, 3.1, 2.5]),
      mk('Wish You Were Here', 5, [4.4, 3.2, 5.1, 4.0, 3.6]),
      mk('Animals', 5, [3.3, 4.7, 5.2, 3.9, 4.4])
    ];
    renderAlbums();
    selectAlbum(0);
    demoLoad(0);
    toast('demo library loaded — no engine needed');
  }

  function demoLoad(i) {
    var a = state.reels[state.album];
    demo.track = i;
    demo.dur = a.tracks[i].duration_secs;
    demo.pos = 0;
    demo.playing = true;
    demo.order = a.tracks.map(function (t) { return t.duration_secs; });
    state.album = state.album;
    applySnapshot(demo.snap());
  }

  function demoTransport(which) {
    if (which === 'play') demo.playing = true;
    if (which === 'pause') demo.playing = false;
    if (which === 'stop') { demo.playing = false; demo.pos = 0; }
    if (which === 'next') { demo.track = Math.min(demo.track + 1, 7); demo.pos = 0; }
    if (which === 'prev') { demo.track = Math.max(demo.track - 1, 0); demo.pos = 0; }
  }

  demo.snap = function () {
    var a = state.reels[state.album];
    var rate = 96000;
    var demoGuard = (demo.guarding || 0) < -0.05;
    return {
      deck: {
        transport: demo.playing ? 'Playing' : 'Paused',
        track_index: demo.track,
        album_position_frames: Math.round(demo.pos * rate),
        track_position_frames: Math.round(demo.pos * rate),
        device_rate: rate,
        channels: 2,
        album_frames_total: Math.round((a ? a.duration_secs : 0) * rate),
        track_frames_total: Math.round(demo.dur * rate),
        elapsed_secs: demo.pos,
        track_elapsed_secs: demo.pos,
        duration_secs: demo.dur,
        lookahead_frames: 24000,
        latency_frames: 1180,
        pipeline: {
          resampled: false, gain_applied: Math.abs(parseFloat(els.trim.value)) > 0.001,
          volume_applied: Math.abs(state.volumeDb) > 0.001,
          limiter_engaged: demoGuard, channel_adapted: false,
          bit_perfect: !demoGuard && Math.abs(parseFloat(els.trim.value)) < 0.001 &&
            Math.abs(state.volumeDb) < 0.001,
          source_rate: rate, device_rate: rate, source_bits: 'S24'
        }
      },
      meters: {
        vu_l: demo.vuL, vu_r: demo.vuR,
        ppm_l: demo.vuL + 4, ppm_r: demo.vuR + 4,
        peak_l: demo.vuL + 7, peak_r: demo.vuR + 7,
        true_peak_l: demo.tpL, true_peak_r: demo.tpR,
        block_peak_l: demo.vuL + 5, block_peak_r: demo.vuR + 5,
        gain_reduction_db: demo.guarding || 0,
        over: (demo.tpL > -1 || demo.tpR > -1),
        caught_peaks: demo.caught || 0
      }
    };
  };

  function demoStep(dt) {
    demo.t += dt;
    var a = state.reels[state.album];
    if (!a) { vuL.set(-80, false, -80); vuR.set(-80, false, -80); return; }
    if (demo.playing) {
      demo.pos += dt;
      if (demo.pos > demo.dur) {
        demo.pos = 0;
        demo.track = Math.min(demo.track + 1, a.tracks.length - 1);
        demo.dur = a.tracks[demo.track].duration_secs;
      }
    }
    // a plausible orchestration of levels: slow form, faster phrasing, random transients
    var t = demo.t;
    // the demo programme follows the knob too, so the needles and the readout tell one story
    var form = state.volumeDb - 16 + 5 * Math.sin(t * 0.21) + 2.5 * Math.sin(t * 0.73 + 1.1);
    var phrase = 3.2 * Math.sin(t * 1.9) + 1.6 * Math.sin(t * 3.7 + 0.4);
    var hit = (Math.random() < 0.035) ? 6 + Math.random() * 8 : 0;
    demo.vuL = form + phrase + hit * 0.5;
    demo.vuR = form + phrase * 0.8 - 1.2 + hit * 0.7;
    demo.tpL = demo.vuL + 7 + hit * 0.6;
    demo.tpR = demo.vuR + 7 + hit * 0.5;
    demo.guarding = demo.tpL > -1 ? -1 - (demo.tpL + 1) * 0.6 : 0;
    demo.caught = (demo.caught || 0) + (demo.guarding < -0.2 ? 1 : 0);
    var snap = demo.snap();
    applySnapshot(snap);
  }

  // ------------------------------------------------------------------ boot

  function fillForm(c) {
    setVolume(typeof c.volume_db === 'number' ? c.volume_db : 0, false);
    els.trim.value = c.trim_db || 0;
    els.trimVal.textContent = ((c.trim_db || 0) >= 0 ? '+' : '') + (c.trim_db || 0).toFixed(1) + ' dB';
    els.limCeil.value = c.ceiling_dbtp;
    els.limLook.value = c.lookahead_ms;
    els.limRel.value = c.release_ms;
    els.guardPreset.value = guardPresetFromCfg(c);
    paintGuardPreset();
    els.vuRef.value = c.vu_reference_db;
    els.bufMs.value = c.buffer_ms;
    state.exclusive = !!c.exclusive;
    paintExcl();
  }

  function boot() {
    applyConfig();
    bindEvents();
    startPolling();
    if (DEMO) {
      demoLibrary();
      infoHome = 'demo mode — no engine attached';
      els.scanInfo.textContent = infoHome;
    } else {
      // Restore last session first (config, device, library), then fall back to the environment.
      call('load_prefs').then(function (pr) {
        if (pr && pr.config) {
          fillForm(pr.config);
          state.currentDevice = pr.device_id || state.currentDevice;
          applyConfig();
        }
        prefsLoaded = true;
        var rawShelf = (pr && pr.shelf) || [];
        var shelf = rawShelf.slice(0, 15);
        if (rawShelf.length > 15) toast('shelf capped at 15 albums', false);
        if (shelf.length) {
          return setShelf(shelf);
        }
        // nothing saved yet: fall back to the environment, then to a single album folder if that
        // is what it points at
        return call('default_library').then(function (p) {
          if (!p) return;
          return setShelf([p]);
        });
      }).catch(function () { prefsLoaded = true; });
      call('app_info').then(function (i) {
        state.platform = i.platform || '';
        // Exclusive access is ALSA hw: / CoreAudio hog mode / WASAPI exclusive mode.
        // Android has no equivalent through AAudio, so the button would be a lie there.
        if (state.platform === 'android') {
          els.btnLibrary.hidden = true;
          els.btnMini.hidden = true;
          els.btnExcl.hidden = true;
          // One output device and no exclusive mode: a one-item dropdown is just wasted space.
          els.deviceSel.hidden = true;
          els.deviceLabel.hidden = false;
        }
        paintExcl();
        infoHome = 'v' + i.version + ' · ' + i.platform + ' · ' + i.profile;
        els.scanInfo.textContent = infoHome;
      }).catch(function () { });
    }
    refreshDevices();
    requestAnimationFrame(frame);
    window.addEventListener('resize', function () {
      vuL.resize();
      vuR.resize();
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();


// Custom titlebar: the windows run undecorated, so these buttons stand in for the WM's
// minimize/maximize/close and the invisible edge grips hand resize drags to the window manager.
// NOTE: WebKitGTK ignores -webkit-app-region, so the drag itself is driven from JS
// (win.startDragging on mousedown) — that path works on every platform; the CSS region is
// kept as a no-op hint for browsers that do understand it.
(function () {
  var T = window.__TAURI__;
  if (!T || !T.window) return;
  var getWin = T.window.getCurrentWindow || T.window.getCurrent;
  if (typeof getWin !== 'function') return;
  var win = getWin();
  if (!win) return;
  // Window-control calls are ACL-gated (core:window:allow-*); surface denials instead of
  // swallowing them, so a missing permission shows up in the console rather than as a dead button.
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
  // Drag the window from anywhere on the titlebar that is not a button. The drag is
  // deliberately deferred by a beat: starting it on the first mousedown hands GTK a
  // pointer grab that swallows the second click of a double-click, so the maximize
  // gesture never arrives. A quick double-click maximizes instead; holding past the
  // delay starts the move drag.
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
      // Second press of a double-click: cancel the pending drag so it cannot fight
      // the maximize gesture, and do NOT toggle here. The one and only toggle lives
      // in the dblclick handler below. Toggling on both the second mousedown and the
      // dblclick fires twice per gesture — and because the first toggle's window-state
      // update lands before the second runs, restoring from maximized would instantly
      // re-maximize (the classic "maximizes but never restores" bug). (After a real
      // drag, a fresh press starts the gesture over.)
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
  // The single maximize toggle for a double-click. It runs here — and only here — so
  // each gesture toggles exactly once and a restore from maximized sticks instead of
  // being undone by a second, stale-state toggle.
  tb.addEventListener('dblclick', function (ev) {
    if (isButtonTarget(ev)) return;
    if (dragTimer) { clearTimeout(dragTimer); dragTimer = null; }
    pressed = false;
    run(function () { return win.toggleMaximize(); });
  });
})();
