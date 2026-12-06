/* Analog VU dial on a canvas.
 *
 * Three things here are deliberate rather than decorative:
 *
 * 1. The needle is smoothed in the display layer with a short time constant. The engine already
 *    applies real 300 ms VU ballistics, but publishes at the poll rate (~30 Hz). Drawing straight
 *    from that would make the needle step; a 40 ms display filter removes the steps without
 *    pretending to be extra metering.
 * 2. 0 on the dial is the *alignment level* (vu_reference_db, default -18 dBFS), which is what a VU
 *    meter has always meant. The engine's measurement stays absolute dBFS; only the dial is
 *    re-zeroed. A tape op reading +3 VU must see +3 VU, not -15.
 * 3. The dial face (ticks, numerals, red zone, glass) is static, so it is painted once into an
 *    offscreen canvas and blitted; only the needle is redrawn per frame.
 */
(function (global) {
  'use strict';

  var DB_MIN = -24;                     // left stop of the dial, in VU decibels
  var DB_MAX = 4;                       // right stop (past the red)
  var A0 = -50 * Math.PI / 180;         // needle angle at DB_MIN
  var A1 = 50 * Math.PI / 180;          // needle angle at DB_MAX

  // A moving-coil VU movement deflects in proportion to *amplitude*, not to decibels, which is why
  // a real dial has -20 and -10 far apart and -3, -2, -1, 0 crowded near the top. Mapping the needle
  // linearly in dB (as an earlier draft here did) produces a dial that no tape operator recognises,
  // and it jams every numeral in the top octave on top of the wordmark.
  var AMIN = Math.pow(10, DB_MIN / 20);
  var AMAX = Math.pow(10, DB_MAX / 20);
  var LABELS = [-20, -10, -5, -3, 0, 3];

  function clamp(v, a, b) { return v < a ? a : (v > b ? b : v); }

  function angleFor(db) {
    var a = Math.pow(10, clamp(db, DB_MIN, DB_MAX) / 20);
    var t = (a - AMIN) / (AMAX - AMIN);
    return A0 + t * (A1 - A0);
  }

  function roundRect(g, x, y, w, h, r) {
    g.beginPath();
    g.moveTo(x + r, y);
    g.arcTo(x + w, y, x + w, y + h, r);
    g.arcTo(x + w, y + h, x, y + h, r);
    g.arcTo(x, y + h, x, y, r);
    g.arcTo(x, y, x + w, y, r);
    g.closePath();
  }

  function VuMeter(canvas, name) {
    this.c = canvas;
    this.ctx = canvas.getContext('2d');
    this.name = name || 'L';
    this.target = -80;      // dBFS, as published by the engine
    this.shown = -80;
    this.over = false;
    this.ref = -18;         // dBFS that reads 0 VU on this dial
    this.peakDb = -80;      // true peak, dBTP, for the corner readout
    this.w = 0; this.h = 0; this.dpr = 1;
    this.px = 0; this.py = 0; this.R = 1;
    this._cache = null;
    this.resize();
  }

  VuMeter.prototype.resize = function () {
    var dpr = Math.max(1, Math.min(3, global.devicePixelRatio || 1));
    var w = this.c.clientWidth || 300;
    var h = this.c.clientHeight || 176;
    if (w === this.w && h === this.h && dpr === this.dpr) return;
    this.w = w; this.h = h; this.dpr = dpr;
    this.c.width = Math.round(w * dpr);
    this.c.height = Math.round(h * dpr);
    this.px = w / 2;
    this.py = h * 0.955;
    this.R = Math.min(w * 0.47, h * 0.86);
    this._stale = true;
  };

  VuMeter.prototype.set = function (dbfs, over, peakDb) {
    this.target = clamp(dbfs, -80, 12);
    if (typeof over === 'boolean') this.over = over;
    if (typeof peakDb === 'number') this.peakDb = clamp(peakDb, -80, 12);
  };

  VuMeter.prototype.setReference = function (dbfs) {
    var r = clamp(dbfs, -40, 0);
    if (r !== this.ref) { this.ref = r; this._stale = true; }
  };

  VuMeter.prototype.tick = function (dt) {
    // Short on purpose: the engine already applies real VU ballistics (20 ms rise, 300 ms
    // fall). A long display filter here added ~40 ms of lag on every transient on top of it,
    // which read as the needle arriving after the sound. This only removes the 30 Hz steps.
    var tau = 0.010;
    var k = 1 - Math.exp(-dt / tau);
    var d = this.target - this.shown;
    if (Math.abs(d) < 0.004) this.shown = this.target;
    else this.shown += d * k;
  };

  VuMeter.prototype.vu = function (dbfs) { return dbfs - this.ref; };

  // ---------------------------------------------------------------- face

  VuMeter.prototype.paintFace = function (g) {
    var w = this.w, h = this.h, px = this.px, py = this.py, R = this.R;

    var bg = g.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#f1e8d2');
    bg.addColorStop(0.55, '#e7dbc1');
    bg.addColorStop(1, '#d9caa9');
    roundRect(g, 0.5, 0.5, w - 1, h - 1, 10);
    g.fillStyle = bg;
    g.fill();

    var sh = g.createLinearGradient(0, 0, 0, h * 0.45);
    sh.addColorStop(0, 'rgba(60,45,25,0.22)');
    sh.addColorStop(1, 'rgba(60,45,25,0)');
    g.fillStyle = sh;
    g.fill();

    g.lineCap = 'butt';
    g.lineWidth = 3.4;
    g.strokeStyle = '#a8261f';
    g.beginPath();
    g.arc(px, py, R * 0.905, angleFor(0.4) - Math.PI / 2, angleFor(DB_MAX) - Math.PI / 2);
    g.stroke();

    g.textAlign = 'center';
    g.textBaseline = 'middle';
    var nf = Math.max(8, Math.min(12, Math.round(w * 0.034)));
    for (var db = DB_MIN; db <= DB_MAX + 0.001; db += 1) {
      var a = angleFor(db) - Math.PI / 2;   // canvas: 0 rad points right
      var major = LABELS.indexOf(db) >= 0;
      var r0 = R * (major ? 0.70 : 0.80);
      var r1 = R * 0.885;
      g.beginPath();
      g.strokeStyle = db >= 0 ? '#8d1f19' : '#3a3128';
      g.lineWidth = major ? 1.8 : 0.9;
      g.moveTo(px + Math.cos(a) * r0, py + Math.sin(a) * r0);
      g.lineTo(px + Math.cos(a) * r1, py + Math.sin(a) * r1);
      g.stroke();
      if (major) {
        var rt = R * 0.60;
        g.fillStyle = db >= 0 ? '#8d1f19' : '#2f2820';
        g.font = (db === 0 ? '700 ' : '') + nf + 'px ui-monospace, "SF Mono", Menlo, monospace';
        g.fillText(String(db), px + Math.cos(a) * rt, py + Math.sin(a) * rt);
      }
    }

    g.beginPath();
    g.strokeStyle = 'rgba(58,49,40,0.5)';
    g.lineWidth = 1;
    g.arc(px, py, R * 0.885, A0 - Math.PI / 2, A1 - Math.PI / 2);
    g.stroke();

    // The wordmark sits inside the arc's empty centre; anything placed near the tick radius
    // collides with the numerals, which is exactly what an earlier draft of this did.
    // Wordmark and calibration line live in the dial's empty centre, inside the numeral ring.
    g.fillStyle = '#4a3f33';
    g.font = '600 ' + Math.max(11, Math.round(w * 0.052)) + 'px Georgia, "Times New Roman", serif';
    g.fillText('VU', px, py - R * 0.44);
    g.font = Math.max(7, Math.round(w * 0.026)) + 'px ui-monospace, Menlo, monospace';
    g.fillStyle = '#6b5c49';
    g.fillText(this.name + ' \u00b7 0 VU = ' + this.ref.toFixed(0) + ' dBFS', px, py - R * 0.345);

    var gl = g.createLinearGradient(0, 0, w * 0.55, h * 0.9);
    gl.addColorStop(0, 'rgba(255,255,255,0.34)');
    gl.addColorStop(0.4, 'rgba(255,255,255,0.06)');
    gl.addColorStop(1, 'rgba(255,255,255,0)');
    roundRect(g, 0.5, 0.5, w - 1, h - 1, 10);
    g.fillStyle = gl;
    g.fill();

    roundRect(g, 0.5, 0.5, w - 1, h - 1, 10);
    g.strokeStyle = 'rgba(30,24,18,0.55)';
    g.lineWidth = 1;
    g.stroke();
  };

  VuMeter.prototype.ensureFace = function () {
    if (this._cache && !this._stale) return;
    if (!this._cache) this._cache = document.createElement('canvas');
    this._cache.width = this.c.width;
    this._cache.height = this.c.height;
    var cg = this._cache.getContext('2d');
    cg.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    this.paintFace(cg);
    this._stale = false;
  };

  // ---------------------------------------------------------------- frame

  VuMeter.prototype.draw = function () {
    this.ensureFace();
    var g = this.ctx, w = this.w, h = this.h, px = this.px, py = this.py, R = this.R;

    g.setTransform(1, 0, 0, 1, 0, 0);
    g.clearRect(0, 0, this.c.width, this.c.height);
    g.drawImage(this._cache, 0, 0);
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);

    // angleFor() returns 0 = straight up; the needle is drawn along -y, so no extra -pi/2 here
    // (the face ticks use cos/sin of a-90deg, which lands on the same ray).
    var a = angleFor(this.vu(this.shown));

    g.save();
    g.translate(px + 1.6, py + 2.2);
    g.rotate(a);
    g.strokeStyle = 'rgba(40,30,20,0.20)';
    g.lineWidth = 2.6;
    g.lineCap = 'round';
    g.beginPath();
    g.moveTo(0, 0);
    g.lineTo(0, -R * 0.93);
    g.stroke();
    g.restore();

    g.save();
    g.translate(px, py);
    g.rotate(a);
    var ng = g.createLinearGradient(0, 0, 0, -R);
    ng.addColorStop(0, '#2c2521');
    ng.addColorStop(0.8, '#191512');
    ng.addColorStop(1, '#7a1f18');
    g.strokeStyle = ng;
    g.lineWidth = 2.1;
    g.lineCap = 'round';
    g.beginPath();
    g.moveTo(0, R * 0.055);
    g.lineTo(0, -R * 0.93);
    g.stroke();
    g.restore();

    g.beginPath();
    g.arc(px, py, 6.5, 0, Math.PI * 2);
    var pg = g.createRadialGradient(px - 2, py - 2, 1, px, py, 7.5);
    pg.addColorStop(0, '#867a70');
    pg.addColorStop(1, '#1d1916');
    g.fillStyle = pg;
    g.fill();

    // corner readouts: needle value in VU, and true peak in dBTP
    g.textBaseline = 'alphabetic';
    g.font = '600 10px ui-monospace, Menlo, monospace';
    g.textAlign = 'left';
    g.fillStyle = '#4a3f33';
    var vu = this.vu(this.shown);
    // below the dial's left stop the number is meaningless; a real meter just says "off scale"
    g.fillText(this.shown <= -70 ? '\u2212\u221e VU' : (vu >= 0 ? '+' : '') + vu.toFixed(1) + ' VU', 8, h - 7);
    g.textAlign = 'right';
    g.fillStyle = this.over ? '#a8261f' : '#6b5c49';
    g.fillText(this.peakDb <= -79.5 ? 'TP  -\u221e' : 'TP  ' + this.peakDb.toFixed(1), w - 8, h - 7);

    if (this.over) {
      g.beginPath();
      g.arc(px, py - R * 0.16, 3.2, 0, Math.PI * 2);
      g.fillStyle = 'rgba(205,45,32,0.95)';
      g.fill();
    }
  };

  global.VuMeter = VuMeter;
})(window);
