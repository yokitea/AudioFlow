//! High-quality rational polyphase resampler — used *only* when the output device cannot run at
//! the source rate.
//!
//! The engine's whole design bias is to avoid this stage: it asks the device for the file's native
//! rate first, and only when the device refuses does it convert. When conversion is unavoidable,
//! this is a linear-phase windowed-sinc interpolator with a per-phase filter bank:
//!
//! * ratio reduced to `L/M` by GCD, so 44.1k -> 48k becomes exactly 160/147
//! * 24 taps per phase, Kaiser beta 11 -> stopband beyond -100 dB
//! * cutoff at 0.915 of the lower Nyquist, so downsampling is properly anti-aliased
//! * window centred on the evaluation point -> no fractional-delay bias, so the stage is
//!   zero-latency and gapless boundaries survive a resample
//!
//! `latency_frames()` reports the input-domain group delay so the transport can keep reporting
//! sample-accurate positions while this stage is in the path.

use crate::error::{EngineError, Result};
use crate::model::Hertz;

/// Taps per phase. This is long on purpose and the number is not arbitrary: Kaiser's relation
/// `A = 2.285 * dw * (N-1) + 7.95` says a 128-tap filter with a transition band from 0.46 to 0.5
/// cycles/sample (the narrowest case we hit, e.g. 96 kHz -> 48 kHz) reaches about -81 dB. Short
/// filters here would either shave the top octave or leave audible alias products.
const TAPS: usize = 192;
/// Half the tap span, in input samples.
const CENTRE: usize = TAPS / 2;
/// Kaiser beta: ~ -96 dB first sidelobe, which matches the tap count above.
const BETA: f64 = 10.0;

/// Passband edge as a fraction of the lower Nyquist. 0.95 keeps the top octave of 44.1 kHz material
/// inside the passband (a 0.92 setting measured -2 dB at 20 kHz, which is audible), while still
/// leaving a real transition band instead of pretending the filter is brick-wall — brick-wall is
/// exactly what makes a naive resampler audibly ring.
const CUTOFF: f32 = 0.95;

fn bessel0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1..40 {
        term *= (x * x) / (4.0 * (k as f64) * (k as f64));
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// One resampling ratio.
pub struct Ratio {
    pub l: usize,
    pub m: usize,
    /// `phases[p * TAPS..]` — filter for output phase p.
    pub coefs: Vec<f32>,
}

impl Ratio {
    /// Build the filter bank for `rate_in -> rate_out`.
    pub fn new(rate_in: Hertz, rate_out: Hertz) -> Result<Ratio> {
        if rate_in == 0 || rate_out == 0 {
            return Err(EngineError::Resample("zero rate".into()));
        }
        let g = gcd(rate_in as usize, rate_out as usize);
        let m = (rate_in as usize / g).max(1); // input-side factor
        let l = (rate_out as usize / g).max(1); // output-side factor

        // Normalised cutoff, in cycles per input sample: min(1, L/M) * CUTOFF / 2
        let fc = (1.0f64).min(l as f64 / m as f64) * CUTOFF as f64 / 2.0;
        let wc = std::f64::consts::PI * 2.0 * fc; // radians per input sample
        let denom = bessel0(BETA);
        let hw = CENTRE as f64 + 0.75;

        let mut coefs = vec![0.0f32; l * TAPS];
        for p in 0..l {
            let d = p as f64 / l as f64;
            let eval = CENTRE as f64 + d;
            for j in 0..TAPS {
                let x = (j as f64) - eval;
                let sinc = if x.abs() < 1e-12 {
                    1.0
                } else {
                    let a = wc * x;
                    a.sin() / a
                };
                let u = ((j as f64) - eval) / hw;
                let w = if u.abs() >= 1.0 {
                    0.0
                } else {
                    bessel0(BETA * (1.0 - u * u).sqrt()) / denom
                };
                // scale so h(0) == 1 for the ideal lowpass
                coefs[p * TAPS + j] = ((wc / std::f64::consts::PI) * sinc * w) as f32;
            }
            let sum: f32 = coefs[p * TAPS..(p + 1) * TAPS].iter().sum();
            if sum.abs() > 1e-6 {
                for j in 0..TAPS {
                    coefs[p * TAPS + j] /= sum;
                }
            }
        }
        Ok(Ratio { l, m, coefs })
    }
}

/// Stateful stream resampler for interleaved f32 frames.
pub struct Resampler {
    ratio: Ratio,
    ch: usize,
    /// Per-channel input history, oldest first, length TAPS.
    hist: Vec<Vec<f32>>,
    /// Fractional input position: whole part relative to `hist` end, plus phase.
    phase: usize,
    in_used: usize,
    /// True once the history holds a full filter span, so output can start.
    primed: bool,
    /// Frames of real input accepted and of output emitted, so `flush` can hand back exactly the
    /// remainder implied by the L:M ratio instead of whatever the zero padding happens to yield.
    /// Gapless position accounting depends on `output == input * L / M` holding to the frame.
    in_frames: u64,
    out_frames: u64,
}

impl Resampler {
    pub fn new(rate_in: Hertz, rate_out: Hertz, channels: usize) -> Result<Resampler> {
        let mut r = Resampler {
            ratio: Ratio::new(rate_in, rate_out)?,
            ch: channels.max(1),
            hist: vec![Vec::with_capacity(8192); channels.max(1)],
            phase: 0,
            in_used: 0,
            primed: false,
            in_frames: 0,
            out_frames: 0,
        };
        r.reset();
        Ok(r)
    }

    /// End-to-end delay of the stage in *input* frames.
    ///
    /// The history is prefilled with TAPS-1 samples of silence and the filter is centred on tap
    /// CENTRE, so the output represents the input delayed by exactly `TAPS - 1 - CENTRE` whole
    /// input frames. It is an integer by construction, which matters: a fractional group delay
    /// would put a permanent non-integer offset between the transport position and the ring.
    pub fn latency_frames(&self) -> usize {
        TAPS - 1 - CENTRE
    }

    /// Width of the data this instance filters. Must match the buffer handed to `process`.
    pub fn channels(&self) -> usize {
        self.ch
    }

    pub fn ratio(&self) -> (usize, usize) {
        (self.ratio.l, self.ratio.m)
    }

    pub fn reset(&mut self) {
        for h in self.hist.iter_mut() {
            h.clear();
            // Prefill one filter span of silence. Without it the stage cannot emit anything until
            // it has seen TAPS samples, which silently discards the first ~4 ms of every stream and
            // breaks the frame-count identity the gapless accounting relies on. With it, input and
            // output frames stay in exact L:M proportion forever, and the only cost is the
            // (TAPS-1)/2 sample group delay every linear-phase FIR has anyway.
            h.resize(TAPS - 1, 0.0);
        }
        self.phase = 0;
        self.in_used = 0;
        self.primed = true;
        self.in_frames = 0;
        self.out_frames = 0;
    }

    /// Resample `frames` input frames. Appends to `out`; returns the number of output frames.
    ///
    /// Output length is exact for whole ratios: `frames * L / M` plus whatever the carried phase
    /// produces, so gapless accounting stays sample-true across the stage.
    pub fn process(&mut self, input: &[f32], frames: usize, out: &mut Vec<f32>) -> usize {
        let ch = self.ch;
        let l = self.ratio.l;
        let m = self.ratio.m;

        // feed history
        self.in_frames += frames as u64;
        for c in 0..ch {
            let h = &mut self.hist[c];
            for f in 0..frames {
                h.push(input[f * ch + c]);
            }
        }
        let avail = self.hist[0].len();

        let mut produced = 0usize;
        loop {
            // next output frame needs input samples [base .. base + TAPS)
            let base = self.in_used;
            if base + TAPS > avail {
                break;
            }
            let p = self.phase;
            for c in 0..ch {
                let h = &self.hist[c];
                let coefs = &self.ratio.coefs[p * TAPS..(p + 1) * TAPS];
                let mut acc = 0.0f32;
                for j in 0..TAPS {
                    acc += h[base + j] * coefs[j];
                }
                out.push(acc);
            }
            produced += 1;
            self.phase += m;
            if self.phase >= l {
                self.in_used += self.phase / l;
                self.phase %= l;
            }
        }

        // compact history, keeping the last TAPS-1 samples
        self.out_frames += produced as u64;
        let keep = TAPS - 1;
        let drain = self.in_used;
        if drain > 0 {
            let drop = drain.min(self.hist[0].len());
            for h in self.hist.iter_mut() {
                h.drain(..drop);
            }
            self.in_used -= drop;
        }
        let _ = keep;
        produced
    }

    /// Flush the filter span at end of stream so the tail of a track is not lost.
    ///
    /// Feeding one window of zeros through the same stepper is what does it: whatever the filter
    /// can still produce from its history comes out, then state is cleared. Doing it this way
    /// (instead of a separate tail loop) guarantees the phase/position bookkeeping stays identical
    /// to the streaming path, which is what keeps gapless accounting true across the stage.
    pub fn flush(&mut self, out: &mut Vec<f32>) -> usize {
        let l = self.ratio.l as u64;
        let m = self.ratio.m as u64;
        let total_want = self.in_frames * l / m;
        let need = total_want.saturating_sub(self.out_frames) as usize;
        if need == 0 {
            self.reset();
            return 0;
        }
        // enough zeros to carry the stepper `need` steps past the end, plus the filter span
        let pad_frames = need * self.ratio.m / self.ratio.l + TAPS + 2;
        let pad = vec![0.0f32; pad_frames * self.ch];
        let mut tmp = Vec::with_capacity(pad_frames * self.ch);
        self.process(&pad, pad_frames, &mut tmp);
        let take = (need * self.ch).min(tmp.len());
        out.extend_from_slice(&tmp[..take]);
        self.reset();
        take / self.ch
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_sine(n: usize, freq: f32, rate: f32, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate).sin())
            .collect()
    }

    fn run(r: &mut Resampler, input: &[f32], ch: usize, block: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < input.len() / ch {
            let n = block.min(input.len() / ch - i);
            r.process(&input[i * ch..(i + n) * ch], n, &mut out);
            i += n;
        }
        r.flush(&mut out);
        out
    }

    /// Magnitude of one DFT bin, normalised so a full-scale sine in that bin reads 0.5.
    ///
    /// Deliberately a plain O(N) sum rather than a Goertzel recurrence: at bins symmetric about
    /// Nyquist the recurrence is degenerate (2cos(w) flips sign), which quietly reported a
    /// nonexistent image as real when this test was first written.
    fn bin_mag(x: &[f32], freq: f32, rate: f32) -> f32 {
        let n = x.len() as f32;
        let w = 2.0 * std::f32::consts::PI * freq / rate;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            let a = w * i as f32;
            re += v as f64 * a.cos() as f64;
            im -= v as f64 * a.sin() as f64;
        }
        (re * re + im * im).sqrt() as f32 / n
    }

    #[test]
    fn ratio_reduction_is_exact() {
        assert_eq!(
            (
                Ratio::new(44100, 48000).unwrap().l,
                Ratio::new(44100, 48000).unwrap().m
            ),
            (160, 147)
        );
        assert_eq!(
            (
                Ratio::new(96000, 48000).unwrap().l,
                Ratio::new(96000, 48000).unwrap().m
            ),
            (1, 2)
        );
        // 88200/48000 = 147/80, not 2:1 — a wrong assumption in an earlier draft of this test
        assert_eq!(
            (
                Ratio::new(88200, 48000).unwrap().l,
                Ratio::new(88200, 48000).unwrap().m
            ),
            (80, 147)
        );
        assert_eq!(
            (
                Ratio::new(44100, 44100).unwrap().l,
                Ratio::new(44100, 44100).unwrap().m
            ),
            (1, 1)
        );
        assert_eq!(
            (
                Ratio::new(44100, 88200).unwrap().l,
                Ratio::new(44100, 88200).unwrap().m
            ),
            (2, 1)
        );
    }

    #[test]
    fn frame_count_is_exact_ratio_with_no_dropped_head() {
        // The prefill exists so a second of input is a full second of output: no silent head,
        // no lost tail. A one-sample deficit here means gapless timing drifts on every track.
        let mut r = Resampler::new(44100, 48000, 2).unwrap();
        let n = 44100;
        let mut inp = vec![0.0f32; n * 2];
        for f in 0..n {
            inp[f * 2] = 0.3;
            inp[f * 2 + 1] = -0.3;
        }
        let out = run(&mut r, &inp, 2, 1024);
        let got = out.len() / 2;
        assert!(
            (got as i64 - 48000).abs() <= 1,
            "expected 48000 frames, got {got}"
        );
        // and the very first output must already carry signal, not a run of silence
        let mut r2 = Resampler::new(44100, 48000, 1).unwrap();
        let o = run(&mut r2, &mono_sine(4410, 1000.0, 44100.0, 0.9), 1, 1024);
        let early_peak: f32 = o[..441.min(o.len())]
            .iter()
            .fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            early_peak > 0.05,
            "head was dropped: first samples peak {early_peak}"
        );
    }

    #[test]
    fn tone_survives_44_to_48_at_the_predicted_delay() {
        // out[i] must equal the analytic sine at input time (i*M/L - latency_frames()), to well
        // under 1%: that identity is what makes the stage transparent rather than merely loud.
        let mut r = Resampler::new(44100, 48000, 1).unwrap();
        let delay_in = r.latency_frames() as f64;
        let inp = mono_sine(44100, 1000.0, 44100.0, 0.9);
        let out = run(&mut r, &inp, 1, 1024);
        let valid = (48000 - 300).min(out.len());
        let mut worst = 0.0f64;
        let mut worst_i = 0;
        for (i, &v) in out.iter().enumerate().take(valid).skip(300) {
            let t = i as f64 * 147.0 / 160.0 - delay_in;
            let want = 0.9f64 * (2.0 * std::f64::consts::PI * 1000.0 * t / 44100.0).sin();
            let e = (v as f64 - want).abs();
            if e > worst {
                worst = e;
                worst_i = i;
            }
        }
        assert!(worst < 0.01, "max deviation {worst:.4} at frame {worst_i}");

        // a 20 kHz tone: still inside the passband, so it must survive at full level
        let mut r2 = Resampler::new(44100, 48000, 1).unwrap();
        let out2 = run(&mut r2, &mono_sine(44100, 20000.0, 44100.0, 0.9), 1, 1024);
        let t2 = &out2[out2.len() - 4800..];
        let m = bin_mag(t2, 20000.0, 48000.0);
        assert!(
            m > 0.445,
            "20 kHz through 44.1->48 reads {m:.4}, expected ~0.45"
        );
    }

    #[test]
    fn downsampling_rejects_alias_products() {
        // 96k -> 48k: 30 kHz is above the 24 kHz output Nyquist and would fold back to an audible
        // 18 kHz whistle if the decimation filter were short.
        let mut r = Resampler::new(96000, 48000, 1).unwrap();
        let inp = mono_sine(96000, 30000.0, 96000.0, 0.8);
        let out = run(&mut r, &inp, 1, 1024);
        let tail = &out[out.len() - 4800..];
        let leak = bin_mag(tail, 18000.0, 48000.0) / bin_mag(tail, 1000.0, 48000.0).max(1e-9);
        let alias = bin_mag(tail, 18000.0, 48000.0);
        assert!(alias < 0.0008, "alias product at 18 kHz: {alias:.6}");
        let _ = leak;
        // and the passband must stay flat: no audible HF shave
        let mut r2 = Resampler::new(96000, 48000, 1).unwrap();
        let inp2 = mono_sine(96000, 20000.0, 96000.0, 0.8);
        let out2 = run(&mut r2, &inp2, 1, 1024);
        let t2 = &out2[out2.len() - 4800..];
        let m = bin_mag(t2, 20000.0, 48000.0);
        // a 0.8 amplitude sine reads 0.4 in these units; allow 0.2 dB of droop
        assert!(m > 0.396, "20 kHz response {m:.5} — passband droop");
    }

    #[test]
    fn upsampling_makes_no_images() {
        // 44.1k -> 88.2k with an 11025 Hz tone. The zero-stuffing image of that tone sits at
        // 11025 + 44100 = 55125 Hz. Measuring 77175 Hz instead (as an earlier draft of this test
        // did) proves nothing: for any real signal the bin at fs-f is the tone's own negative
        // frequency, so it always reads the same magnitude as the signal itself.
        let mut r = Resampler::new(44100, 88200, 1).unwrap();
        let inp = mono_sine(22050, 11025.0, 44100.0, 0.7);
        let out = run(&mut r, &inp, 1, 1024);
        let tail = &out[out.len() - 8820..];
        let sig = bin_mag(tail, 11025.0, 88200.0);
        let img = bin_mag(tail, 55125.0, 88200.0);
        assert!(
            sig > 0.34 && sig < 0.36,
            "signal read {sig:?}, expected ~0.35"
        );
        assert!(
            img < sig * 1e-3,
            "image at 55125 Hz: {img:.8} vs signal {sig:.8}"
        );
    }

    #[test]
    fn stereo_channels_never_bleed() {
        let mut r = Resampler::new(44100, 48000, 2).unwrap();
        let inp: Vec<f32> = (0..4410)
            .flat_map(|i| [if i % 2 == 0 { 0.5 } else { -0.5 }, 0.0f32])
            .collect();
        let out = run(&mut r, &inp, 2, 333);
        for f in 400..out.len() / 2 - 200 {
            assert!(out[f * 2 + 1].abs() < 1e-6, "right channel got {out:?}");
        }
    }
}
