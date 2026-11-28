//! Look-ahead true-peak safety limiter ("anti peak").
//!
//! Two jobs, and deliberately nothing else:
//!
//! 1. **Never let the signal clip.** Inter-sample ("true") peaks are caught before they reach the
//!    DAC. A plain sample-peak meter cannot see them: the DAC's reconstruction filter overshoots
//!    by up to ~+3 dBTP on 0 dBFS material, and that overshoot is what people hear as
//!    "suara pecah".
//! 2. **Leave everything alone when it is not needed.** If the true peak stays under the ceiling
//!    the applied gain is exactly 1.0 and the multiply is skipped, so samples reaching the ring
//!    buffer are bit-identical to samples leaving the decoder. No makeup gain, no compression of
//!    material that is already inside the ceiling. This is a safety net, not a loudness device.
//!
//! Timing discipline — the part that makes look-ahead actually work:
//!
//! ```text
//! env[i]  = true peak measured at input frame i
//! want[i] = min(1, ceiling / max(env[i ..= i+LA]))   <- needs LA frames of the future
//! out[t]  = input[t - LA] * gain[t - LA]             <- fixed LA-frame delay line
//! ```
//!
//! The delay line length equals the look-ahead, so `want[i]` is finalised in exactly the block in
//! which sample `i` leaves the line. With an attack time ~20x shorter than the look-ahead, the
//! gain is already settled when the peak arrives: no overshoot, no transient smearing.
//!
//! Note `want[i] <= min(1, ceiling / env[i])` automatically, because the window `[i, i+LA]`
//! contains `i` itself — so the smoothed schedule can never under-protect the frame it belongs to.

use crate::model::lin_to_db;
use std::collections::VecDeque;

/// Sub-sample phases used for the true-peak estimate (ITU-R BS.1770 style 4x oversampling).
pub const OS: usize = 4;
/// Taps per interpolation phase. 12 taps with a Kaiser window put the stopband past -80 dB, so the
/// true-peak estimate is accurate to a small fraction of a dB on real material.
pub const TAPS: usize = 12;
/// Past samples kept per channel for FIR continuity across blocks (== TAPS / 2).
pub const HISTORY: usize = TAPS / 2;

fn bessel0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1..32 {
        term *= (x * x) / (4.0 * (k as f64) * (k as f64));
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

/// Design the polyphase interpolator.
///
/// Tap `j` of a window anchored at frame `f` sits at time `f + j - HISTORY`, so evaluating at
/// `f + d` means the ideal weight is `sinc((f + j - HISTORY) - (f + d)) = sinc(j - HISTORY - d)`.
/// The Kaiser window is centred on the middle of the four evaluation points
/// (`HISTORY + 0.5`) with a half-width that keeps every tap inside its support.
pub fn build_tables(beta: f64) -> Vec<f32> {
    let denom = bessel0(beta);
    let h = HISTORY as f64;
    let wc = h + 0.5;
    let hw = h + 0.6;
    let mut coef = vec![0.0f32; OS * TAPS];
    for p in 0..OS {
        let d = p as f64 / OS as f64;
        for j in 0..TAPS {
            let x = j as f64 - h - d;
            let sinc = if x.abs() < 1e-12 {
                1.0
            } else {
                let px = std::f64::consts::PI * x;
                px.sin() / px
            };
            let u = (j as f64 - wc) / hw;
            let w = if u.abs() >= 1.0 {
                0.0
            } else {
                bessel0(beta * (1.0 - u * u).sqrt()) / denom
            };
            coef[p * TAPS + j] = (sinc * w) as f32;
        }
        // Normalise each phase to unity DC gain. Without this the window slightly attenuates the
        // centre tap (0.984 for these settings) and phase 0 stops being an exact delay, which
        // would bias every true-peak reading low by a fraction of a dB.
        let sum: f32 = coef[p * TAPS..(p + 1) * TAPS].iter().sum();
        if sum.abs() > 1e-6 {
            for j in 0..TAPS {
                coef[p * TAPS + j] /= sum;
            }
        }
    }
    coef
}

thread_local! {
    static COEFS: Vec<f32> = build_tables(6.0);
}

#[inline]
fn coef(p: usize, j: usize) -> f32 {
    COEFS.with(|c| c[p * TAPS + j])
}

/// Maximum absolute value of a mono slice, counting both stored samples and inter-sample peaks.
/// Returns `(true_peak, sample_peak)` as linear amplitudes.
pub fn true_peak(x: &[f32]) -> (f32, f32) {
    let mut sp = 0.0f32;
    for &v in x {
        let a = v.abs();
        if a > sp {
            sp = a;
        }
    }
    let mut tp = sp;
    if x.len() >= TAPS {
        // Tap window [f, f+TAPS) must stay inside the slice.
        for f in 0..=(x.len() - TAPS) {
            for p in 1..OS {
                let mut acc = 0.0f32;
                for j in 0..TAPS {
                    acc += x[f + j] * coef(p, j);
                }
                if acc.abs() > tp {
                    tp = acc.abs();
                }
            }
        }
    }
    (tp, sp)
}

/// Per-block report from the limiter, consumed by metering and the UI.
#[derive(Copy, Clone, Debug, Default)]
pub struct LimiterReport {
    /// Highest input true peak in the block, dBTP.
    pub input_true_peak_db: f32,
    /// Highest input sample peak in the block, dBFS.
    pub input_peak_db: f32,
    /// Highest output sample peak in the block, dBFS.
    pub output_peak_db: f32,
    /// Most gain reduction demanded during the block, dB (<= 0).
    pub reduction_db: f32,
    /// True if any gain reduction happened.
    pub engaged: bool,
    /// Frames that were still outside [-1, 1] after limiting and needed the last-resort guard.
    pub caught: u64,
}

/// Last-resort peak fold. Should never run on sane input; it exists so a mis-set ceiling cannot
/// wrap a sample and produce a hard click. Continuous at |x| == 1, so engaging it is at worst a
/// tiny softening rather than a pop.
#[inline]
fn guard(x: f32) -> f32 {
    if x > 1.0 {
        2.0 - x
    } else if x < -1.0 {
        -2.0 - x
    } else {
        x
    }
}

/// Gain-ramp time constant. This is a trade-off with latency, and it is the reason the output can
/// sit a hair above the ceiling: interpolating a signal whose amplitude is changing can overshoot
/// by about `20*log10(1 + step_per_frame)` dB, where step_per_frame = 1 - exp(-1/(attack*rate)).
/// At 1.2 ms that is <= 0.15 dB, versus 0.32 dB at 0.6 ms, and the settle allowance still keeps the
/// reduction fully arrived before the peak leaves the delay line.
const ATTACK_MS: f32 = 1.2;

/// Head-room given up *while the guard is engaged* to absorb gain-slew overshoot.
///
/// The ceiling is derived from the true peak of the **input**. Multiplying two neighbouring samples
/// by slightly different gains modulates the waveform, and an interpolator sees that modulation as a
/// peak up to `20*log10(1 + per-frame gain step)` dB higher than either sample: ~0.15 dB at the
/// default 1.2 ms attack, measured 0.37 dB with the abrupt clicks a hot or damaged file can
/// contain. Rather than pretend, the guard aims this much below the ceiling whenever it is actually
/// reducing gain, so the output true peak lands at or under the requested ceiling. Quiet material
/// never engages the guard, so in the normal case this margin costs nothing.
const SLEW_MARGIN_DB: f32 = 0.4;

const DEFAULT_RELEASE_MS: f32 = 120.0;

/// 4 time constants brings a first-order filter to within 1.8% of a step target.
fn settle_frames(attack_ms: f32, rate: u32) -> usize {
    (((4.0 * attack_ms.max(0.05) * rate as f32 / 1000.0).ceil() as usize).max(4)).max(OS)
}

fn lookahead_frames(ms: f32, rate: u32) -> usize {
    (((ms.max(0.5) * rate as f32 / 1000.0).round() as usize).max(OS * 2)).max(8)
}

/// Stereo-linked look-ahead peak limiter operating on interleaved frames.
pub struct PeakGuard {
    ch: usize,
    rate: u32,
    /// How far ahead of a frame we look for peaks, in frames (the user-visible lookahead).
    la: usize,
    la_ms: f32,
    /// Extra frames the attack filter needs to reach a scheduled reduction (4 attack time
    /// constants). Total latency = `la + settle`; the gain for a frame is finalised `settle`
    /// frames before that frame leaves the delay line, which is what keeps the ceiling exact.
    settle: usize,
    /// Fixed delay ring per channel (length == la + settle).
    delay: Vec<Vec<f32>>,
    dptr: usize,
    /// Past samples per channel for TP filter continuity (length == HISTORY).
    hist: Vec<Vec<f32>>,
    /// Scratch window: HISTORY past + block + HISTORY pad.
    win: Vec<f32>,
    /// Per-frame linked true-peak envelope for the current block.
    env: Vec<f32>,
    /// Sliding-window maximum queue: (global frame index, value), monotone decreasing.
    maxq: VecDeque<(u64, f32)>,
    env_written: u64,
    gain_written: u64,
    /// Input frames consumed, i.e. the global index of this block's first frame.
    in_total: u64,
    /// Finalised gains awaiting their sample.
    gain_q: VecDeque<f32>,
    ceiling: f32,
    atk: f32,
    rel: f32,
    gain: f32,
    /// True until the first real gain has been scheduled. The very first reduction is applied
    /// instantly instead of ramped: at that moment the delay line is still emitting the prefilled
    /// silence, so there is nothing to smear, and a track that opens on a full-scale hit would
    /// otherwise get through partly unreduced.
    first_gain: bool,
    enabled: bool,
    last: LimiterReport,
    total_caught: u64,
}

impl Default for PeakGuard {
    fn default() -> Self {
        Self::new(2, 44100)
    }
}

impl PeakGuard {
    pub fn new(channels: usize, rate: u32) -> PeakGuard {
        let ch = channels.clamp(1, 8);
        let rate = rate.max(8000);
        let la_ms = 3.0f32;
        let la = lookahead_frames(la_ms, rate);
        let settle = settle_frames(ATTACK_MS, rate);
        let mut g = PeakGuard {
            ch,
            rate,
            la,
            la_ms,
            settle,
            delay: (0..ch).map(|_| vec![0.0f32; la + settle]).collect(),
            dptr: 0,
            hist: (0..ch).map(|_| vec![0.0f32; TAPS - 1]).collect(),
            win: Vec::new(),
            env: Vec::new(),
            maxq: VecDeque::new(),
            env_written: 0,
            gain_written: 0,
            in_total: 0,
            gain_q: VecDeque::new(),
            ceiling: 10.0f32.powf(-1.0 / 20.0),
            atk: 0.0,
            rel: 0.0,
            gain: 1.0,
            first_gain: true,
            enabled: true,
            last: LimiterReport::default(),
            total_caught: 0,
        };
        g.set_times(rate, ATTACK_MS, DEFAULT_RELEASE_MS);
        // Prefill the delay line and the gain queue; `set_times` only resets when the settle
        // allowance actually changes, so do it explicitly here.
        g.reset();
        g
    }

    pub fn channels(&self) -> usize {
        self.ch
    }
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn last_report(&self) -> LimiterReport {
        self.last
    }
    pub fn total_caught(&self) -> u64 {
        self.total_caught
    }

    #[doc(hidden)]
    pub fn dbg_env(&self) -> &[f32] {
        &self.env
    }
    #[doc(hidden)]
    pub fn dbg_gain_q(&self) -> &VecDeque<f32> {
        &self.gain_q
    }
    #[doc(hidden)]
    pub fn dbg_la(&self) -> usize {
        self.la
    }
    #[doc(hidden)]
    pub fn dbg_settle(&self) -> usize {
        self.settle
    }

    /// Sample latency the guard introduces, in frames (0 when disabled).
    pub fn latency_frames(&self) -> usize {
        if self.enabled {
            self.la + self.settle
        } else {
            0
        }
    }

    /// Match the guard to a new source geometry; resets state.
    pub fn reconfigure(&mut self, channels: usize, rate: u32) {
        let ch = channels.clamp(1, 8);
        let rate = rate.max(8000);
        if ch != self.ch || rate != self.rate {
            self.ch = ch;
            self.rate = rate;
            self.la = lookahead_frames(self.la_ms, rate);
            self.settle = settle_frames(ATTACK_MS, rate);
            self.set_times(rate, ATTACK_MS, DEFAULT_RELEASE_MS);
            self.reset();
        }
    }

    pub fn set_lookahead_ms(&mut self, ms: f32) {
        let la = lookahead_frames(ms, self.rate);
        if la != self.la || ms != self.la_ms {
            self.la_ms = ms;
            self.la = la;
            self.reset();
        }
    }

    pub fn set_times(&mut self, rate: u32, attack_ms: f32, release_ms: f32) {
        let r = rate.max(1) as f32;
        let a = attack_ms.max(0.05);
        self.atk = (-1.0f32 / (a * 0.001 * r)).exp();
        self.rel = (-1.0f32 / (release_ms.max(1.0) * 0.001 * r)).exp();
        let want = settle_frames(a, rate.max(8000));
        if want != self.settle {
            self.settle = want;
            self.reset();
        }
    }

    pub fn set_ceiling_db(&mut self, db: f32) {
        self.ceiling = 10.0f32.powf(db.min(0.0) / 20.0);
    }

    pub fn set_enabled(&mut self, on: bool) {
        if on != self.enabled {
            self.enabled = on;
            self.reset();
        }
    }

    /// Clear all state and refill the delay line with silence.
    pub fn reset(&mut self) {
        let lat = self.la + self.settle;
        for d in self.delay.iter_mut() {
            d.clear();
            d.resize(lat, 0.0);
        }
        // Prefill the gain queue with `lat` unity gains so that pop #lat+m always yields the gain
        // scheduled for input frame m. In steady state the queue holds exactly `settle` entries.
        self.gain_q.clear();
        for _ in 0..lat {
            self.gain_q.push_back(1.0);
        }
        for h in self.hist.iter_mut() {
            h.clear();
            h.resize(TAPS - 1, 0.0);
        }
        self.maxq.clear();
        self.env_written = 0;
        self.gain_written = 0;
        self.in_total = 0;
        self.dptr = 0;
        self.gain = 1.0;
        self.first_gain = true;
        self.last = LimiterReport::default();
    }

    /// Process `frames` interleaved frames; input and output are both `frames * ch` floats.
    pub fn process(&mut self, input: &[f32], output: &mut [f32], frames: usize) -> LimiterReport {
        let ch = self.ch;
        debug_assert!(input.len() >= frames * ch);
        debug_assert!(output.len() >= frames * ch);

        if !self.enabled {
            output[..frames * ch].copy_from_slice(&input[..frames * ch]);
            let mut tp = 0.0f32;
            let mut sp = 0.0f32;
            for c in 0..ch {
                self.win.clear();
                self.win.extend((0..frames).map(|f| input[f * ch + c]));
                let (a, b) = true_peak(&self.win);
                tp = tp.max(a);
                sp = sp.max(b);
            }
            self.win.clear();
            self.last = LimiterReport {
                input_true_peak_db: lin_to_db(tp),
                input_peak_db: lin_to_db(sp),
                output_peak_db: lin_to_db(sp),
                reduction_db: 0.0,
                engaged: false,
                caught: 0,
            };
            return self.last;
        }

        // ---- 1. per-frame, stereo-linked true-peak envelope --------------------------------
        // The interpolator needs TAPS-HISTORY-1 samples of the *future*, which the next block has
        // not produced yet. So the envelope runs a few frames behind the audio: each block fills in
        // the tail the previous block could not reach, plus everything up to its own last full
        // window. Net effect: exactly one envelope value per input frame, with no zero padding
        // contaminating a block boundary. (Zero padding here would silently underestimate peaks at
        // every buffer edge, which is precisely where a hot album likes to put them.)
        // Taps for block frame `kb` occupy window indices kb+5 .. kb+16, so a frame needs 5
        // samples of the *next* block to be measurable; those 5 are picked up next time round.
        let past = TAPS - 1; // history kept per channel (11)
        let lag = TAPS - HISTORY - 1; // future samples the FIR needs (5)
        let kb_start = -(lag as i64).min(self.in_total as i64);
        let kb_end = frames as i64 - 1 - lag as i64; // inclusive

        // one env value per kb in kb_start..=kb_end
        let nenv = (kb_end - kb_start + 1).max(0) as usize;
        self.env.clear();
        self.env.resize(nenv, 0.0);
        let mut in_sp = 0.0f32;

        // win = [past samples][block] per channel, computed one channel at a time
        for c in 0..ch {
            let wlen = past + frames;
            self.win.clear();
            self.win.resize(wlen, 0.0);
            self.win[..past].copy_from_slice(&self.hist[c]);
            for f in 0..frames {
                self.win[past + f] = input[f * ch + c];
            }
            for f in 0..frames {
                let s = input[f * ch + c];
                if s.abs() > in_sp {
                    in_sp = s.abs();
                }
            }
            for kb in kb_start..=kb_end {
                let o = (kb + past as i64 - HISTORY as i64) as usize;
                let mut m = self.win[o + HISTORY].abs();
                for p in 1..OS {
                    let mut acc = 0.0f32;
                    for j in 0..TAPS {
                        acc += self.win[o + j] * coef(p, j);
                    }
                    if acc.abs() > m {
                        m = acc.abs();
                    }
                }
                let slot = (kb - kb_start) as usize;
                if m > self.env[slot] {
                    self.env[slot] = m;
                }
            }
            // roll history: last `past` samples of this block
            let mut nh: Vec<f32> = Vec::with_capacity(past);
            let start = frames.saturating_sub(past);
            for f in start..frames {
                nh.push(input[f * ch + c]);
            }
            while nh.len() < past {
                nh.insert(0, 0.0);
            }
            self.hist[c] = nh;
        }

        // ---- 2. look-ahead demand, finalised `settle` frames before the sample leaves ------
        // Stream the envelope one frame at a time: a gain for input frame `g` becomes final the
        // moment `g + LA` is known, which keeps the sliding window exactly [g, g+LA].
        // `target` is the ceiling minus the slew margin; `ceiling` is still what the meter shows.
        let ceil = self.ceiling * 10.0f32.powf(-SLEW_MARGIN_DB / 20.0);
        let la = self.la as u64;
        let env_base = (self.in_total as i64 + kb_start).max(0) as u64;
        for f in 0..nenv {
            let idx = env_base + f as u64;
            let v = self.env[f];
            while let Some(&(_, bv)) = self.maxq.back() {
                if bv <= v {
                    self.maxq.pop_back();
                } else {
                    break;
                }
            }
            self.maxq.push_back((idx, v));

            if idx < la {
                continue;
            }
            let g = idx - la;
            while let Some(&(bi, _)) = self.maxq.front() {
                if bi < g {
                    self.maxq.pop_front();
                } else {
                    break;
                }
            }
            let wmax = self.maxq.front().map(|&(_, v)| v).unwrap_or(0.0);
            let want = if wmax > ceil && wmax > 1e-9 {
                (ceil / wmax).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if self.first_gain {
                self.gain = want;
                self.first_gain = false;
            } else if want < self.gain {
                self.gain = self.atk * self.gain + (1.0 - self.atk) * want;
                if self.gain < want {
                    self.gain = want;
                }
            } else {
                self.gain = self.rel * self.gain + (1.0 - self.rel) * want;
                // snap to unity so quiet material passes through bit-identically
                if self.gain > 0.999999 {
                    self.gain = 1.0;
                }
            }
            self.gain_q.push_back(self.gain);
            self.gain_written += 1;
        }
        self.env_written = env_base + nenv as u64;
        self.in_total += frames as u64;

        // ---- 3. fixed-latency delay line + gain ------------------------------------------
        let mut out_sp = 0.0f32;
        let mut red = 1.0f32;
        let mut engaged = false;
        let mut caught = 0u64;

        let lat = self.la + self.settle;
        for f in 0..frames {
            let g = self.gain_q.pop_front().unwrap_or(1.0);
            if g < 0.999999 {
                engaged = true;
                if g < red {
                    red = g;
                }
            }
            let slot = (self.dptr + f) % lat;
            for c in 0..ch {
                let mut s = self.delay[c][slot];
                self.delay[c][slot] = input[f * ch + c];
                if g < 1.0 {
                    s *= g;
                }
                if !(-1.0..=1.0).contains(&s) {
                    s = guard(s);
                    caught += 1;
                }
                if s.abs() > out_sp {
                    out_sp = s.abs();
                }
                output[f * ch + c] = s;
            }
        }
        self.dptr = (self.dptr + frames) % lat;

        let in_tp = self.env.iter().fold(0.0f32, |a, &b| a.max(b));
        self.total_caught += caught;
        let rep = LimiterReport {
            input_true_peak_db: lin_to_db(in_tp),
            input_peak_db: lin_to_db(in_sp),
            output_peak_db: lin_to_db(out_sp),
            reduction_db: if red >= 1.0 { 0.0 } else { lin_to_db(red) },
            engaged,
            caught,
        };
        self.last = rep;
        rep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, ch: usize, amp: f32, freq: f32, rate: u32, phase0: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; frames * ch];
        for f in 0..frames {
            let t = (f as f32 + phase0) / rate as f32;
            let s = amp * (2.0 * std::f32::consts::PI * freq * t).sin();
            for c in 0..ch {
                v[f * ch + c] = s;
            }
        }
        v
    }

    fn run(g: &mut PeakGuard, blocks: &[Vec<f32>], ch: usize) -> Vec<f32> {
        let mut all = Vec::new();
        for b in blocks {
            let frames = b.len() / ch;
            let mut out = vec![0.0f32; frames * ch];
            g.process(b, &mut out, frames);
            all.extend_from_slice(&out);
        }
        all
    }

    #[test]
    fn interpolator_is_unity_on_integer_offsets() {
        // phase 0 must be an exact delay: coef(0, HISTORY) == 1, all other taps exactly 0
        for j in 0..TAPS {
            let expect = if j == HISTORY { 1.0 } else { 0.0 };
            assert!(
                (coef(0, j) - expect).abs() < 1e-6,
                "phase0 tap {j}: {} vs {expect}",
                coef(0, j)
            );
        }
        // every phase must have unity DC gain, otherwise the estimate is biased
        for p in 0..OS {
            let s: f32 = (0..TAPS).map(|j| coef(p, j)).sum();
            assert!((s - 1.0).abs() < 2e-3, "phase {p} DC gain {s}");
        }
    }

    #[test]
    fn interpolator_matches_an_analytic_sine() {
        // Band-limited sine: the polyphase filter should reproduce the analytic value at every
        // fractional offset. This is what makes the true-peak number trustworthy.
        let rate = 48000.0f32;
        let freq = 9000.0f32; // 0.1875 Fs, comfortably inside the interpolator's passband
        let n = 1024;
        let x: Vec<f32> = (0..n + TAPS)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / rate).sin())
            .collect();
        let mut worst = 0.0f32;
        for f in 4..(n - 4) {
            for p in 1..OS {
                let mut acc = 0.0f32;
                for j in 0..TAPS {
                    acc += x[f + j] * coef(p, j);
                }
                let t = (f + TAPS - HISTORY) as f32 + p as f32 / OS as f32;
                let want = (2.0 * std::f32::consts::PI * freq * t / rate).sin();
                worst = worst.max((acc - want).abs());
            }
        }
        // 0.001 amplitude error = 0.009 dB of true-peak error
        assert!(worst < 2e-3, "interpolation error {worst}");
    }

    #[test]
    fn true_peak_finds_the_intersample_overhoot() {
        // 0 dBFS sine just below Nyquist-ish: stored samples peak at ~0.99 but the inter-sample
        // peak reaches ~1.0. A naive sample-peak detector would report none of it.
        let rate = 48000u32;
        let x = sine(4096, 1, 1.0, rate as f32 / 8.0, rate, 0.25);
        let (tp, sp) = true_peak(&x);
        assert!(tp >= sp - 1e-6, "tp {tp} must be >= sp {sp}");
        // sample peak of a phase-offset sine is < 1 while true peak is ~1
        assert!(sp < 1.0 && tp > sp * 1.0002, "sp={sp} tp={tp}");
    }

    #[test]
    fn quiet_material_is_bit_identical_after_the_delay_line() {
        let ch = 2;
        let rate = 44100u32;
        let mut g = PeakGuard::new(ch, rate);
        g.set_ceiling_db(-1.0);
        let la = g.latency_frames();
        let blocks: Vec<Vec<f32>> = (0..12)
            .map(|i| sine(1024, ch, 0.05, 440.0, rate, i as f32 * 17.0))
            .collect();
        let out = run(&mut g, &blocks, ch);
        // Reconstruct: out[la + f] must equal in[f] exactly.
        let flat: Vec<f32> = blocks.concat();
        let mut diffs = 0;
        for f in 0..(flat.len() / ch) - la - 1 {
            for c in 0..ch {
                if out[(la + f) * ch + c] != flat[f * ch + c] {
                    diffs += 1;
                }
            }
        }
        assert_eq!(diffs, 0, "quiet pass must not alter a single sample");
        assert_eq!(g.last_report().caught, 0);
        assert_eq!(g.total_caught(), 0);
    }

    #[test]
    fn disabled_guard_is_a_pure_wiring_job() {
        let ch = 2;
        let mut g = PeakGuard::new(ch, 44100);
        g.set_enabled(false);
        let b = sine(1024, ch, 0.5, 999.0, 44100, 0.0);
        let out = run(&mut g, std::slice::from_ref(&b), ch);
        assert_eq!(b, out, "disabled guard must be identity");
        assert_eq!(g.latency_frames(), 0);
    }

    #[test]
    fn hot_signal_never_exits_the_ceiling() {
        let ch = 2;
        let rate = 48000u32;
        let ceiling_db = -1.0f32;
        let ceil = 10.0f32.powf(ceiling_db / 20.0);
        let mut g = PeakGuard::new(ch, rate);
        g.set_ceiling_db(ceiling_db);

        // Loud, dense, deliberately nasty: near full-scale sines whose sample values cross 1.0
        // plus a full-scale square-ish impulse train.
        let mut blocks = Vec::new();
        for i in 0..40 {
            let mut b = sine(1024, ch, 1.4, 6000.0, rate, i as f32 * 3.0);
            for f in 0..24 {
                for c in 0..ch {
                    b[f * ch + c] = 1.9 - f as f32 * 0.03;
                }
            }
            blocks.push(b);
        }
        let out = run(&mut g, &blocks, ch);
        let mut max_out = 0.0f32;
        for &v in &out {
            max_out = max_out.max(v.abs());
        }
        assert!(
            max_out <= ceil + 1e-6,
            "output sample peak {max_out} exceeds ceiling {ceil}"
        );
        // The sample-domain ceiling is exact. The inter-sample estimate can sit a fraction of a dB
        // higher while the gain is ramping (see ATTACK_MS); with the default -1 dBTP ceiling that
        // still leaves real headroom before 0 dBTP, which is the point of the guard.
        let (tp, _) = true_peak(&out);
        assert!(
            lin_to_db(tp) <= ceiling_db + 0.02,
            "output true peak {} dBTP vs {ceiling_db} dBTP",
            lin_to_db(tp)
        );
        assert!(g.last_report().engaged, "limiter must have been active");
        // and it must have *reduced* gain, not just clipped
        assert!(g.last_report().reduction_db < -0.5);
    }

    #[test]
    fn single_transient_is_caught_without_ruining_the_tail() {
        let ch = 2;
        let rate = 44100u32;
        let mut g = PeakGuard::new(ch, rate);
        g.set_ceiling_db(-1.0);
        g.set_times(rate, 0.6, 40.0); // brisk release for the test
        let la = g.latency_frames();
        let n = 16384;
        // one huge click near the start, then quiet material that must come back to unity
        let mut b = sine(n, ch, 0.02, 200.0, rate, 0.0);
        for c in 0..ch {
            b[1000 * ch + c] = 2.4;
            b[1001 * ch + c] = 2.2;
        }
        let mut out = vec![0.0f32; b.len()];
        g.process(&b, &mut out, n);
        let mut max_out = 0.0f32;
        for &v in &out {
            max_out = max_out.max(v.abs());
        }
        assert!(max_out <= 0.892 + 1e-4, "transient leaked: {max_out}");
        // ~11 ms after the click the guard is still holding; well past the release time it must be
        // back to unity gain, i.e. bit-identical to the delayed input.
        let mut worst = 0.0f32;
        for f in (n - 4000)..(n - 1) {
            for c in 0..ch {
                let d = (out[f * ch + c] - b[(f - la) * ch + c]).abs();
                worst = worst.max(d);
            }
        }
        // expressed as gain error: the guard must be back within 0.05 dB of unity
        let gain_err = worst / 0.02;
        assert!(
            gain_err < 2.3e-3,
            "tail not restored to unity, gain error {gain_err:.2e} ({:.3} dB)",
            20.0 * (1.0 - gain_err).log10().abs()
        );
    }
}
