//! Metering: what the analogue needles on the deck are driven from.
//!
//! Measured **after** every processing stage, i.e. on the exact samples handed to the DAC, so the
//! needles cannot lie about what the listener is about to hear. All state is updated inside the
//! audio callback; publication to the UI thread happens through relaxed atomics so there is no
//! lock, no allocation and no risk of a priority inversion on the audio path.
//!
//! Three scales, because a tape deck has all three:
//!
//! * `vu`  — RMS envelope with asymmetric ballistics (rise ~20 ms, fall ~300 ms). This is the
//!   classic moving-coil response: it reads programme loudness, and it swings like a real meter.
//! * `ppm` — quasi-peak, 5 ms integration with a long 1.5 s decay, as used in broadcast.
//! * `peak`/`true_peak` — fast sample peak with a 1.2 s hold, and the inter-sample estimate.
//!
//! The UI adds needle inertia (a critically-damped spring) on top, which is a *drawing* concern,
//! not a measurement one.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::limiter::true_peak;
use crate::model::{lin_to_db, Meters};

const MAX_CH: usize = 8;

/// Time constants, in seconds, for each scale.
const VU_RISE: f32 = 0.020;
const VU_FALL: f32 = 0.300;
const PPM_RISE: f32 = 0.005;
const PPM_FALL: f32 = 1.500;
const PEAK_HOLD: f64 = 1.2;
const PEAK_DECAY_DB_PER_S: f32 = 40.0;
const OVER_HOLD_S: f64 = 0.35;

#[inline]
fn one_pole(tau_s: f32, dt_s: f32) -> f32 {
    if tau_s <= 0.0 {
        1.0
    } else {
        (-dt_s / tau_s).exp()
    }
}

/// Lock-free cell array the UI thread reads.
pub struct MeterCells {
    vu: [AtomicU32; MAX_CH],
    ppm: [AtomicU32; MAX_CH],
    peak: [AtomicU32; MAX_CH],
    tpeak: [AtomicU32; MAX_CH],
    red: AtomicU32,
    caught: AtomicU64,
    over: AtomicBool,
    channels: AtomicU32,
}

impl Default for MeterCells {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterCells {
    pub fn new() -> MeterCells {
        // `from_fn` rather than `[const; N]`: an atomic in a named constant is clippy's
        // `declare_interior_mutable_const` (each array element would share the const's identity),
        // and constructing each cell keeps the intent obvious.
        let floor = || AtomicU32::new((-144.0f32).to_bits());
        MeterCells {
            vu: std::array::from_fn(|_| floor()),
            ppm: std::array::from_fn(|_| floor()),
            peak: std::array::from_fn(|_| floor()),
            tpeak: std::array::from_fn(|_| floor()),
            red: AtomicU32::new(0),
            caught: AtomicU64::new(0),
            over: AtomicBool::new(false),
            channels: AtomicU32::new(2),
        }
    }

    /// Snapshot for a UI frame. `Meters` only carries the first two channels, which is what the
    /// deck draws; multichannel sources still meter correctly internally.
    pub fn snapshot(&self) -> Meters {
        let rd = |a: &AtomicU32| f32::from_bits(a.load(Ordering::Relaxed));
        let mut m = Meters {
            vu_l: rd(&self.vu[0]),
            vu_r: rd(&self.vu[1]),
            ppm_l: rd(&self.ppm[0]),
            ppm_r: rd(&self.ppm[1]),
            peak_l: rd(&self.peak[0]),
            peak_r: rd(&self.peak[1]),
            true_peak_l: rd(&self.tpeak[0]),
            true_peak_r: rd(&self.tpeak[1]),
            block_peak_l: rd(&self.peak[0]),
            block_peak_r: rd(&self.peak[1]),
            gain_reduction_db: rd(&self.red),
            over: self.over.load(Ordering::Relaxed),
            caught_peaks: self.caught.load(Ordering::Relaxed),
        };
        if m.vu_l == 0.0 {
            m.vu_l = -144.0;
        }
        if m.vu_r == 0.0 {
            m.vu_r = -144.0;
        }
        m
    }

    fn set(a: &AtomicU32, v: f32) {
        // Never publish raw 0.0 bits (that reads as "no meter"): -144 dB is the floor.
        a.store(v.max(-144.0).to_bits(), Ordering::Relaxed);
    }
}

/// Sample-domain meter bank driven from the audio callback.
pub struct MeterBank {
    ch: usize,
    sq: Vec<f32>,
    vu: Vec<f32>,
    ppm: Vec<f32>,
    peak: Vec<f32>,
    peak_hold_until: Vec<f64>,
    tp: Vec<f32>,
    scratch: Vec<f32>,
    now: f64,
    rate: f32,
    over_until: f64,
    pub cells: std::sync::Arc<MeterCells>,
}

impl MeterBank {
    pub fn new(channels: usize, rate: u32) -> MeterBank {
        let ch = channels.clamp(1, MAX_CH);
        let r = rate.max(8000) as f32;
        let mut b = MeterBank {
            ch,
            sq: vec![0.0; ch],
            vu: vec![-144.0; ch],
            ppm: vec![-144.0; ch],
            peak: vec![-144.0; ch],
            peak_hold_until: vec![0.0; ch],
            tp: vec![-144.0; ch],
            scratch: Vec::with_capacity(8192),
            now: 0.0,
            rate: r,

            over_until: 0.0,
            cells: std::sync::Arc::new(MeterCells::new()),
        };
        b.cells.channels.store(ch as u32, Ordering::Relaxed);
        b.set_rate(rate);
        b
    }

    /// Remember the rate for reporting. Ballistics deliberately do *not* come from here: they are
    /// derived from the block duration passed to `process`, so needle timing survives a device that
    /// changes callback size under us.
    pub fn set_rate(&mut self, rate: u32) {
        self.rate = rate.max(8000) as f32;
    }

    pub fn set_channels(&mut self, channels: usize) {
        let ch = channels.clamp(1, MAX_CH);
        if ch != self.ch {
            self.ch = ch;
            self.sq = vec![0.0; ch];
            self.vu = vec![-144.0; ch];
            self.ppm = vec![-144.0; ch];
            self.peak = vec![-144.0; ch];
            self.peak_hold_until = vec![0.0; ch];
            self.tp = vec![-144.0; ch];
            self.cells.channels.store(ch as u32, Ordering::Relaxed);
        }
    }

    pub fn channels(&self) -> usize {
        self.ch
    }

    /// Publish "silence": needles fall to the floor. Called when transport stops.
    pub fn publish_silence(&mut self) {
        for c in 0..self.ch {
            self.sq[c] = 0.0;
            self.vu[c] = -144.0;
            self.ppm[c] = -144.0;
            self.tp[c] = -144.0;
            self.peak_hold_until[c] = 0.0;
        }
        self.push(0);
    }

    /// Fold one block of interleaved frames into the meters.
    ///
    /// `dt_s` is the block duration in seconds. Ballistics coefficients are derived from it, so the
    /// needle timing is independent of the callback buffer size (which cpal may pick as 256 or 4096
    /// samples depending on the device).
    pub fn process(
        &mut self,
        data: &[f32],
        frames: usize,
        dt_s: f32,
        gain_reduction_db: f32,
        caught: u64,
    ) {
        let ch = self.ch;
        self.now += dt_s as f64;
        let dt = dt_s.max(1e-6);
        let atk = one_pole(VU_RISE, dt);
        let rel = one_pole(VU_FALL, dt);
        let pk_atk = one_pole(PPM_RISE, dt);
        let pk_rel = one_pole(PPM_FALL, dt);

        for c in 0..ch {
            // sample peak + energy over the block
            let mut sp = 0.0f32;
            let mut sum = 0.0f32;
            self.scratch.clear();
            self.scratch.reserve(frames);
            for f in 0..frames {
                let v = data.get(f * ch + c).copied().unwrap_or(0.0);
                self.scratch.push(v);
                let a = v.abs();
                if a > sp {
                    sp = a;
                }
                sum += v * v;
            }
            let ms = if frames > 0 { sum / frames as f32 } else { 0.0 };
            let rms = ms.sqrt();
            let (tpk, _) = if frames >= 8 {
                true_peak(&self.scratch)
            } else {
                (sp, sp)
            };

            // VU: RMS envelope, asymmetric in dB
            let target = lin_to_db(rms.max(1e-12));
            let prev = self.vu[c];
            self.vu[c] = if target > prev {
                atk * prev + (1.0 - atk) * target
            } else {
                // fast-ish fall but never upward
                let v = rel * prev + (1.0 - rel) * target;
                v.min(prev)
            };

            // PPM: quasi-peak
            let ptarget = lin_to_db(sp.max(1e-12));
            let pprev = self.ppm[c];
            self.ppm[c] = if ptarget > pprev {
                pk_atk * pprev + (1.0 - pk_atk) * ptarget
            } else {
                (pk_rel * pprev + (1.0 - pk_rel) * ptarget).min(pprev)
            };

            // peak hold then linear decay
            let cur = lin_to_db(sp.max(1e-12));
            if cur >= self.peak[c] || self.now >= self.peak_hold_until[c] {
                if cur > self.peak[c] {
                    self.peak[c] = cur;
                    self.peak_hold_until[c] = self.now + PEAK_HOLD;
                } else {
                    // decaying
                    self.peak[c] = (self.peak[c] - PEAK_DECAY_DB_PER_S * dt_s).max(cur);
                }
            }

            // true peak: slow-decaying hold of the block estimate
            let tcur = lin_to_db(tpk.max(1e-12));
            self.tp[c] = if tcur > self.tp[c] {
                tcur
            } else {
                (self.tp[c] - PEAK_DECAY_DB_PER_S * dt_s * 0.5).max(tcur)
            };

            if sp > 0.999 {
                self.over_until = self.now + OVER_HOLD_S;
            }
        }

        self.push(caught);
        MeterCells::set(&self.cells.red, gain_reduction_db);
    }

    fn push(&mut self, caught: u64) {
        for c in 0..MAX_CH {
            if c < self.ch {
                MeterCells::set(&self.cells.vu[c], self.vu[c]);
                MeterCells::set(&self.cells.ppm[c], self.ppm[c]);
                MeterCells::set(&self.cells.peak[c], self.peak[c]);
                MeterCells::set(&self.cells.tpeak[c], self.tp[c]);
            } else {
                let floor = (-144.0f32).to_bits();
                self.cells.vu[c].store(floor, Ordering::Relaxed);
                self.cells.ppm[c].store(floor, Ordering::Relaxed);
                self.cells.peak[c].store(floor, Ordering::Relaxed);
                self.cells.tpeak[c].store(floor, Ordering::Relaxed);
            }
        }
        self.cells
            .over
            .store(self.now < self.over_until, Ordering::Relaxed);
        if caught > 0 {
            self.cells.caught.fetch_add(caught, Ordering::Relaxed);
        }
    }

    /// Move the needles toward the floor without any audio (used while paused).
    pub fn decay(&mut self, dt_s: f32) {
        self.now += dt_s as f64;
        for c in 0..self.ch {
            self.vu[c] -= 12.0 * dt_s;
            self.ppm[c] -= 30.0 * dt_s;
            self.tp[c] -= 20.0 * dt_s;
            if self.now >= self.peak_hold_until[c] {
                self.peak[c] -= PEAK_DECAY_DB_PER_S * dt_s;
            }
            for v in [
                &mut self.vu[c],
                &mut self.ppm[c],
                &mut self.tp[c],
                &mut self.peak[c],
            ] {
                if *v < -144.0 {
                    *v = -144.0;
                }
            }
        }
        self.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(frames: usize, ch: usize, amp: f32) -> Vec<f32> {
        vec![amp; frames * ch]
    }

    #[test]
    fn vu_reads_a_full_scale_sine_at_its_rms_value() {
        let rate = 44100u32;
        let mut m = MeterBank::new(2, rate);
        // 1 kHz sine at 0.9 linear: RMS = 0.9/sqrt(2) -> -3.93 dBFS, sample peak -0.92 dBFS.
        let n = 1024;
        for i in 0..400 {
            let t0 = (i * n) as f32;
            let mut b = vec![0.0f32; n * 2];
            for f in 0..n {
                let s = 0.9
                    * (2.0 * std::f32::consts::PI * 1000.0 * (t0 + f as f32) / rate as f32).sin();
                b[f * 2] = s;
                b[f * 2 + 1] = s;
            }
            m.process(&b, n, n as f32 / rate as f32, 0.0, 0);
        }
        let s = m.cells.snapshot();
        assert!(s.vu_l > -4.3 && s.vu_l < -3.6, "vu_l {}", s.vu_l);
        assert!(s.peak_l > -1.1 && s.peak_l < -0.8, "peak_l {}", s.peak_l);
        assert!(s.true_peak_l >= s.peak_l - 0.05, "tp {}", s.true_peak_l);
        assert!(!s.over, "0.9 linear must not flag an over");
    }

    #[test]
    fn needles_fall_when_the_signal_stops() {
        let mut m = MeterBank::new(2, 44100);
        for _ in 0..200 {
            m.process(&fill(1024, 2, 0.9), 1024, 1024.0 / 44100.0, 0.0, 0);
        }
        let hot = m.cells.snapshot().vu_l;
        for _ in 0..400 {
            m.process(&fill(128, 2, 0.0), 128, 128.0 / 44100.0, 0.0, 0);
        }
        let cold = m.cells.snapshot().vu_l;
        assert!(hot > -6.0, "hot {hot}");
        assert!(cold < -30.0, "cold {cold}");
    }

    #[test]
    fn over_flag_latches_then_releases() {
        let mut m = MeterBank::new(2, 44100);
        m.process(&fill(1024, 2, 1.0), 1024, 1024.0 / 44100.0, 0.0, 0);
        assert!(m.cells.snapshot().over, "should flag an over");
        for _ in 0..40 {
            m.process(&fill(1024, 2, 0.0), 1024, 1024.0 / 44100.0, 0.0, 0);
        }
        assert!(!m.cells.snapshot().over, "over should time out");
    }

    #[test]
    fn mono_bank_keeps_unused_right_channel_at_floor() {
        let mut m = MeterBank::new(1, 48000);
        for _ in 0..200 {
            m.process(&fill(1024, 1, 0.5), 1024, 1024.0 / 48000.0, 0.0, 0);
        }
        let s = m.cells.snapshot();
        assert!(s.vu_l > -20.0, "vu_l {}", s.vu_l);
        assert_eq!(s.vu_r, -144.0);
        assert_eq!(s.ppm_r, -144.0);
        assert_eq!(s.peak_r, -144.0);
        assert_eq!(s.true_peak_r, -144.0);
        assert_eq!(s.block_peak_r, -144.0);
    }
}
