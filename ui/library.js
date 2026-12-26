/* Library window controller.
 *
 * Reads the catalogue from the Rust SQLite index (library_list) and asks the deck to pick an
 * album onto the existing shelf (pickup_album). Covers are fetched lazily, one at a time per
 * visible card, because the catalogue can hold thousands of albums and a cover is a data URL.
 */
(function () {
  'use strict';

  var T = window.__TAURI__ || null;
  var HAS_BRIDGE = !!(T && T.core && typeof T.core.invoke === 'function');
  var $ = function (id) { return document.getElementById(id); };

  var els = {
    btnAddRoot: $('btnAddRoot'),
    btnRescan: $('btnRescan'),
    btnOff: $('btnOff'),
    roots: $('roots'),
    search: $('search'),
    status: $('status'),
    artistCount: $('artistCount'),
    artistList: $('artistList'),
    content: $('content'),
    toast: $('toast')
  };

  var state = {
    roots: [],
    albums: [],
    shelfLen: 0,
    selectedArtist: '',
    query: '',
    status: {}
  };

  function call(cmd, args) {
    if (!HAS_BRIDGE) return Promise.reject(new Error('no bridge'));
    return T.core.invoke(cmd, args || {});
  }

  var toastTimer = 0;
  function toast(msg, isErr) {
    els.toast.textContent = msg;
    els.toast.classList.toggle('err', !!isErr);
    els.toast.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () { els.toast.classList.remove('show'); }, 3200);
  }

  function baseName(p) {
    if (!p) return '';
    var s = String(p).replace(/[/\\]+$/, '');
    var i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
    return i >= 0 ? s.slice(i + 1) : s;
  }

  function fmtDuration(ms) {
    var s = Math.round((ms || 0) / 1000);
    var h = Math.floor(s / 3600);
    var m = Math.floor((s % 3600) / 60);
    var r = s % 60;
    if (h) return h + ':' + (m < 10 ? '0' : '') + m + ':' + (r < 10 ? '0' : '') + r;
    return m + ':' + (r < 10 ? '0' : '') + r;
  }

  function lower(s) { return String(s || '').toLowerCase(); }

  // ------------------------------------------------------------------ derived lists

  function buildArtists() {
    var map = Object.create(null);
    state.albums.forEach(function (al) {
      var name = (al.album_artist || '').trim() || 'Unknown Artist';
      var a = map[name];
      if (!a) { a = map[name] = { name: name, albums: [] }; }
      a.albums.push(al);
    });
    var list = Object.keys(map).map(function (k) { return map[k]; });
    list.forEach(function (a) {
      a.albums.sort(function (x, y) {
        var xv = x.year || 0, yv = y.year || 0;
        if (xv !== yv) return xv - yv;
        return lower(x.album_title).localeCompare(lower(y.album_title));
      });
    });
    list.sort(function (a, b) { return lower(a.name).localeCompare(lower(b.name)); });
    return list;
  }

  function artistMatches(a, q) {
    if (!q) return true;
    if (lower(a.name).indexOf(q) >= 0) return true;
    return a.albums.some(function (al) {
      return lower(al.album_title).indexOf(q) >= 0 ||
        (al.year && String(al.year).indexOf(q) >= 0) ||
        lower(al.format_label).indexOf(q) >= 0;
    });
  }

  function albumsForArtist(a, q) {
    if (!q || lower(a.name).indexOf(q) >= 0) return a.albums;
    return a.albums.filter(function (al) {
      return lower(al.album_title).indexOf(q) >= 0 ||
        (al.year && String(al.year).indexOf(q) >= 0) ||
        lower(al.format_label).indexOf(q) >= 0;
    });
  }

  function ensureSelection(artists) {
    var q = lower(state.query).trim();
    var visible = artists.filter(function (a) { return artistMatches(a, q); });
    var found = visible.some(function (a) { return a.name === state.selectedArtist; });
    if (!found) {
      state.selectedArtist = visible.length ? visible[0].name : '';
    }
    return { visible: visible, selected: visible.filter(function (a) { return a.name === state.selectedArtist; })[0] || null };
  }

  // ------------------------------------------------------------------ covers

  var coverCache = new Map();
  var coverWaiters = new Map();
  var coverQueue = [];
  var coverActive = 0;
  var coverObserver = null;

  function pumpCovers() {
    while (coverActive < 4 && coverQueue.length) {
      var path = coverQueue.shift();
      coverActive += 1;
      call('cover_art', { dir: path }).then(function (url) {
        coverCache.set(path, url || null);
      }).catch(function () {
        coverCache.set(path, null);
      }).then(function () {
        coverActive -= 1;
        var waiters = coverWaiters.get(path) || [];
        coverWaiters.delete(path);
        var url = coverCache.get(path);
        waiters.forEach(function (cb) { cb(url || null); });
        pumpCovers();
      });
    }
  }

  function wantCover(path, cb) {
    if (coverCache.has(path)) { cb(coverCache.get(path)); return; }
    var waiters = coverWaiters.get(path);
    if (waiters) { waiters.push(cb); return; }
    coverWaiters.set(path, [cb]);
    coverQueue.push(path);
    pumpCovers();
  }

  function bindCover(img, card) {
    if (!img) return;
    var path = img.getAttribute('data-path');
    if (!path) return;
    var apply = function (url) {
      if (!url) return;
      img.src = url;
      card.classList.add('has-art');
    };
    if (coverCache.has(path)) {
      apply(coverCache.get(path));
      return;
    }
    if (coverObserver) {
      coverObserver.observe(img);
    } else {
      wantCover(path, apply);
    }
  }

  // ------------------------------------------------------------------ render

  function renderRoots() {
    els.roots.textContent = '';
    state.roots.forEach(function (r) {
      var chip = document.createElement('span');
      chip.className = 'root' + (r.status === 'unavailable' ? ' unavailable' : '');
      chip.title = r.path + (r.status === 'unavailable' ? '\nnot mounted right now' : '');
      var dot = document.createElement('span');
      dot.className = 'dot';
      var p = document.createElement('span');
      p.className = 'rpath';
      p.textContent = r.path;
      var x = document.createElement('button');
      x.className = 'x';
      x.type = 'button';
      x.textContent = '×';
      x.title = 'remove this library folder';
      x.addEventListener('click', function (ev) {
        ev.stopPropagation();
        if (x.dataset.armed === '1') {
          call('library_remove_root', { id: r.id }).then(function () {
            scheduleRefresh(120);
          }).catch(function (e) { toast(String(e), true); });
        } else {
          x.dataset.armed = '1';
          x.textContent = '×?';
          x.title = 'click again to remove';
          setTimeout(function () {
            x.dataset.armed = '';
            x.textContent = '×';
            x.title = 'remove this library folder';
          }, 2600);
        }
      });
      chip.appendChild(dot);
      chip.appendChild(p);
      chip.appendChild(x);
      els.roots.appendChild(chip);
    });
  }

  function renderArtists(artists, info) {
    var list = els.artistList;
    var keepScroll = list.scrollTop;
    list.textContent = '';
    info.visible.forEach(function (a) {
      var li = document.createElement('li');
      li.className = 'artist' + (info.selected && a.name === info.selected.name ? ' sel' : '');
      li.title = a.name;
      var nm = document.createElement('span');
      nm.className = 'nm';
      nm.textContent = a.name;
      var ct = document.createElement('span');
      ct.className = 'ct';
      ct.textContent = String(albumsForArtist(a, lower(state.query).trim()).length);
      li.appendChild(nm);
      li.appendChild(ct);
      li.addEventListener('click', function () {
        if (state.selectedArtist === a.name) return;
        state.selectedArtist = a.name;
        var next = ensureSelection(artists);
        renderArtists(artists, next);
        renderContent(artists, next);
      });
      list.appendChild(li);
    });
    list.scrollTop = keepScroll;
    els.artistCount.textContent = info.visible.length ? String(info.visible.length) : '';
  }

  function makeCard(al) {
    var card = document.createElement('button');
    card.type = 'button';
    card.className = 'card' + (al.on_shelf ? ' on-shelf' : '');
    card.title = al.album_title + '\n' + al.format_label + '\n' + al.path +
      (al.on_shelf ? '\nON THE SHELF' : '\nclick to put it on the shelf');

    var cover = document.createElement('div');
    cover.className = 'cover';
    var fb = document.createElement('span');
    fb.className = 'fallback';
    fb.textContent = al.album_title || baseName(al.path);
    var img = document.createElement('img');
    img.alt = '';
    img.setAttribute('data-path', al.path);
    img.addEventListener('load', function () { card.classList.add('has-art'); });
    var badge = document.createElement('span');
    badge.className = 'badge';
    badge.textContent = 'ON SHELF';
    cover.appendChild(fb);
    cover.appendChild(img);
    cover.appendChild(badge);

    var meta = document.createElement('span');
    meta.className = 'meta';
    var title = document.createElement('span');
    title.className = 'atitle';
    title.textContent = al.album_title || baseName(al.path);
    var sub = document.createElement('span');
    sub.className = 'asub';
    var bits = [];
    if (al.year) bits.push(String(al.year));
    bits.push((al.track_count || 0) + ' track' + (al.track_count === 1 ? '' : 's'));
    bits.push(fmtDuration(al.duration_ms));
    sub.textContent = bits.join(' · ');
    meta.appendChild(title);
    meta.appendChild(sub);

    card.appendChild(cover);
    card.appendChild(meta);

    card.addEventListener('click', function () { pickup(al, card); });
    bindCover(img, card);
    return card;
  }

  function renderContent(artists, info) {
    var keepScroll = els.content.scrollTop;
    els.content.textContent = '';
    if (coverObserver) { coverObserver.disconnect(); coverObserver = null; }

    if (!state.albums.length) {
      var empty = document.createElement('div');
      empty.className = 'empty';
      if (!state.roots.length) {
        empty.innerHTML = '<strong>No library folders yet</strong>Add a music folder to index your collection.';
      } else if (state.status && state.status.scanning) {
        empty.innerHTML = '<strong>Indexing your collection…</strong>Albums will appear here as they are read.';
      } else {
        empty.innerHTML = '<strong>No albums found</strong>Check that the library folders hold audio files, then press Rescan.';
      }
      els.content.appendChild(empty);
      return;
    }

    var a = info.selected;
    if (!a) {
      var none = document.createElement('div');
      none.className = 'empty';
      none.innerHTML = '<strong>No matches</strong>Nothing in the catalogue matches that search.';
      els.content.appendChild(none);
      return;
    }

    var q = lower(state.query).trim();
    var albums = albumsForArtist(a, q);

    var head = document.createElement('div');
    head.className = 'artisthead';
    var h2 = document.createElement('h2');
    h2.textContent = a.name;
    var hinfo = document.createElement('span');
    hinfo.className = 'info';
    hinfo.textContent = albums.length + ' album' + (albums.length === 1 ? '' : 's');
    head.appendChild(h2);
    head.appendChild(hinfo);
    els.content.appendChild(head);

    var groups = Object.create(null);
    albums.forEach(function (al) {
      var key = al.format_key || al.format_label || 'mixed';
      if (!groups[key]) groups[key] = { key: key, label: al.format_label || 'Mixed', albums: [] };
      groups[key].albums.push(al);
    });
    var order = Object.keys(groups).map(function (k) { return groups[k]; });
    order.sort(function (x, y) { return lower(x.label).localeCompare(lower(y.label)); });

    order.forEach(function (g) {
      var sec = document.createElement('section');
      sec.className = 'fmtgroup';
      var h3 = document.createElement('h3');
      var lab = document.createElement('span');
      lab.textContent = g.label;
      var ct = document.createElement('span');
      ct.className = 'ct';
      ct.textContent = g.albums.length + ' album' + (g.albums.length === 1 ? '' : 's');
      h3.appendChild(lab);
      h3.appendChild(ct);
      var grid = document.createElement('div');
      grid.className = 'grid';
      g.albums.forEach(function (al) { grid.appendChild(makeCard(al)); });
      sec.appendChild(h3);
      sec.appendChild(grid);
      els.content.appendChild(sec);
    });

    if (window.IntersectionObserver) {
      coverObserver = new IntersectionObserver(function (entries) {
        entries.forEach(function (entry) {
          if (!entry.isIntersecting) return;
          var img = entry.target;
          coverObserver.unobserve(img);
          var card = img.closest ? img.closest('.card') : img.parentElement.parentElement;
          var path = img.getAttribute('data-path');
          var apply = function (url) {
            if (!url) return;
            img.src = url;
            if (card) card.classList.add('has-art');
          };
          if (coverCache.has(path)) apply(coverCache.get(path));
          else wantCover(path, apply);
        });
      }, { root: els.content, rootMargin: '240px 0px' });
      var imgs = els.content.querySelectorAll('img[data-path]');
      for (var i = 0; i < imgs.length; i++) coverObserver.observe(imgs[i]);
    }
    els.content.scrollTop = keepScroll;
  }

  function renderStatus() {
    var st = state.status || {};
    var artists = buildArtists();
    if (st.error) {
      els.status.textContent = 'Library error: ' + st.error;
      els.status.className = 'status err';
      return;
    }
    if (st.scanning) {
      var changed = st.changed || 0;
      var parts = [];
      if (changed > 0) {
        parts.push('Indexing ' + changed + ' changed album' + (changed === 1 ? '' : 's') + '…');
      } else {
        parts.push('Checking folders…');
      }
      if (st.done) parts.push(st.done + ' checked');
      if (st.current) parts.push('· ' + baseName(st.current));
      els.status.textContent = parts.join(' ');
      els.status.className = 'status busy';
      return;
    }
    els.status.className = 'status';
    if (!state.roots.length) {
      els.status.textContent = 'library off? add a folder to start';
      return;
    }
    var unavailable = state.roots.filter(function (r) { return r.status === 'unavailable'; }).length;
    var line = state.albums.length + ' album' + (state.albums.length === 1 ? '' : 's') +
      ' · ' + artists.length + ' artist' + (artists.length === 1 ? '' : 's') +
      ' · shelf ' + state.shelfLen + '/15';
    if (unavailable) line += ' · ' + unavailable + ' folder' + (unavailable === 1 ? '' : 's') + ' unavailable';
    els.status.textContent = line;
  }

  function renderAll() {
    var artists = buildArtists();
    var q = lower(state.query).trim();
    var info = ensureSelection(artists);
    renderRoots();
    renderArtists(artists, info);
    renderContent(artists, info);
    renderStatus();
  }

  // ------------------------------------------------------------------ data

  var refreshTimer = 0;
  var refreshing = false;
  var refreshAgain = false;
  var lastScanRefresh = 0;

  function scheduleRefresh(ms) {
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(function () { refreshNow(); }, ms || 0);
  }

  function refreshNow() {
    if (refreshing) { refreshAgain = true; return; }
    refreshing = true;
    Promise.all([call('library_list'), call('library_status')]).then(function (arr) {
      var list = arr[0] || {};
      state.roots = list.roots || [];
      state.albums = list.albums || [];
      state.shelfLen = typeof list.shelf_len === 'number' ? list.shelf_len : state.albums.filter(function (a) { return a.on_shelf; }).length;
      state.status = arr[1] || {};
      renderAll();
    }).catch(function (e) {
      els.status.textContent = 'could not read the library: ' + e;
      els.status.className = 'status err';
    }).then(function () {
      refreshing = false;
      if (refreshAgain) { refreshAgain = false; scheduleRefresh(0); }
    });
  }

  // ------------------------------------------------------------------ actions

  function pickup(al, card) {
    if (al.on_shelf) { toast('already on the shelf'); return; }
    call('pickup_album', { path: al.path }).then(function (res) {
      res = res || {};
      if (res.status === 'added') {
        al.on_shelf = true;
        state.shelfLen = (res.shelf || []).length;
        card.classList.add('on-shelf');
        var artists = buildArtists();
        renderArtists(artists, ensureSelection(artists));
        renderStatus();
        toast('added to shelf — ' + state.shelfLen + '/' + (res.limit || 15));
      } else if (res.status === 'duplicate') {
        al.on_shelf = true;
        state.shelfLen = (res.shelf || []).length;
        card.classList.add('on-shelf');
        renderStatus();
        toast('already on the shelf');
      } else if (res.status === 'full') {
        toast('shelf is full (' + (res.limit || 15) + ') — take one off the deck first', true);
      }
    }).catch(function (e) { toast(String(e), true); });
  }

  function addRoots() {
    call('library_pick_folders').then(function (paths) {
      if (!paths || !paths.length) return;
      var chain = Promise.resolve();
      paths.forEach(function (p) {
        chain = chain.then(function () {
          return call('library_add_root', { path: p });
        });
      });
      return chain.then(function () {
        scheduleRefresh(200);
        toast(paths.length + ' folder' + (paths.length === 1 ? '' : 's') + ' added — indexing');
      });
    }).catch(function (e) {
      var msg = String(e);
      if (msg.indexOf('picker closed') < 0) toast(msg, true);
    });
  }

  function rescan() {
    call('library_rescan').then(function () {
      toast('rescanning library…');
      scheduleRefresh(250);
    }).catch(function (e) { toast(String(e), true); });
  }

  function turnOff() {
    call('library_set_enabled', { enabled: false }).then(function () {
      // The Rust side hides this window; the deck's LIBRARY button turns it back on.
    }).catch(function (e) { toast(String(e), true); });
  }

  // ------------------------------------------------------------------ bind + boot

  els.btnAddRoot.addEventListener('click', addRoots);
  els.btnRescan.addEventListener('click', rescan);
  els.btnOff.addEventListener('click', turnOff);
  els.search.addEventListener('input', function () {
    state.query = els.search.value || '';
    var artists = buildArtists();
    var info = ensureSelection(artists);
    renderArtists(artists, info);
    renderContent(artists, info);
  });

  function bindEvents() {
    if (!T || !T.event) return;
    T.event.listen('audioflow://library-status', function (ev) {
      state.status = ev.payload || {};
      renderStatus();
      if (state.status.scanning) {
        var now = Date.now();
        if (now - lastScanRefresh > 2500) {
          lastScanRefresh = now;
          scheduleRefresh(40);
        }
      }
    });
    T.event.listen('audioflow://library-changed', function () {
      scheduleRefresh(180);
    });
    T.event.listen('audioflow://library-shown', function () {
      scheduleRefresh(40);
    });
    window.addEventListener('focus', function () { scheduleRefresh(60); });
    T.event.listen('audioflow://shelf', function (ev) {
      var p = ev.payload || {};
      if (p.origin === 'library') return;
      scheduleRefresh(150);
    });
  }

  function boot() {
    if (!HAS_BRIDGE) {
      els.status.textContent = 'bridge unavailable';
      els.content.innerHTML = '<div class="empty"><strong>No bridge</strong>Open this window from AudioFlow.</div>';
      return;
    }
    bindEvents();
    refreshNow();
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
