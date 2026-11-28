//! Does the device-bound stream still contain the right pitch?
//!
//! Runs the real feeder thread against a real ring, pops the ring exactly the way the cpal callback
//! does, and writes what would have reached the DAC as a WAV. Then the frequency of a known tone can
//! be measured outside the process. A resampler ratio applied the wrong way is invisible in the
//! meters and unmistakable in a spectrum.
//!
//!     cargo run -p audioflow-engine --release --example pitch_probe -- <file> <device_rate> <out.wav> [tone_hz]

use std::fs::File;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use audioflow_engine::library;
use audioflow_engine::model::{EngineConfig, Transport};
use audioflow_engine::pipeline::{self, FeedStatus, Feeder, RingHandles};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: pitch_probe <file> <device_rate> <out.wav> [tone_hz]");
    let dev_rate: u32 = args
        .next()
        .map(|s| s.parse().expect("device rate"))
        .unwrap_or(96_000);
    let out = args.next().unwrap_or_else(|| "/tmp/probe.wav".into());
    let seconds = 3.0f64;

    let ti = library::inspect(std::path::Path::new(&path), 0).expect("inspect");
    println!(
        "source: {} Hz, {} ch, {} frames ({:.2} s)",
        ti.sample_rate, ti.channels, ti.duration_frames, ti.duration_secs
    );

    let ch = ti.channels as usize;
    let cap = pipeline::ring_capacity(dev_rate, 250);
    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = RingHandles::new(ch, cap);
    let status = FeedStatus::new();
    let (_ctx, crx) = std::sync::mpsc::channel();
    let feeder = Feeder {
        reel: vec![ti.clone()],
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config: EngineConfig::default(),
        device_rate: dev_rate,
        device_channels: ch as u16,
    };

    let h = std::thread::spawn(move || pipeline::run(feeder));

    // drain like the callback: fixed blocks, counted against wall clock
    let block = 512usize;
    let mut inter = vec![0.0f32; block * ch];
    let mut all: Vec<f32> = Vec::new();
    let mut underrun_frames = 0usize;
    let t0 = Instant::now();
    let want_frames = (dev_rate as f64 * seconds) as usize;
    while all.len() / ch < want_frames && t0.elapsed() < Duration::from_secs(20) {
        let (got, _) = rx.pop_partial_slice(&mut inter);
        let frames = got.len() / ch;
        if frames == 0 {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        if frames < block {
            underrun_frames += block - frames;
        }
        all.extend_from_slice(&got);
        // pace: the feeder only runs ahead as far as the ring lets it
        if rx.slots() > capacity_samples - block * ch {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let produced = all.len() / ch;
    status.set_transport(Transport::Stopped);
    let _ = status;
    println!(
        "popped {} device frames in {:.2} s = {:.0} Hz (asked for {} Hz)",
        produced,
        elapsed,
        produced as f64 / elapsed,
        dev_rate
    );
    println!(
        "source frames consumed: {} (file position {}), underrun-padded frames: {}",
        status.pos.load(Ordering::Relaxed),
        produced,
        underrun_frames
    );
    let ratio = produced as f64 / ti.duration_secs.min(elapsed).max(0.001) as f64;
    println!(
        "if the tone inside was {} Hz, the device stream holds it at about {:.1} Hz when the \
         feeder ran {:.3}x the device rate",
        "measured",
        ratio,
        (produced as f64 / elapsed) / dev_rate as f64
    );

    write_wav(&out, &all, dev_rate as u32, ch as u16);
    println!(
        "wrote {out} ({} s) — measure the tone there",
        produced / dev_rate as usize
    );
    let _ = h;
}

fn write_wav(path: &str, samples: &[f32], rate: u32, channels: u16) {
    // 24-bit to keep the resolution the device would have received
    let bits = 24u16;
    let bytes_per = (bits / 8) as usize;
    let data_len = samples.len() * bytes_per;
    let mut f = File::create(path).expect("create");
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&((36 + data_len) as u32).to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&(rate * channels as u32 * bits as u32 / 8).to_le_bytes());
    hdr[32..34].copy_from_slice(&(channels * bits / 8).to_le_bytes());
    hdr[34..36].copy_from_slice(&bits.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&(data_len as u32).to_le_bytes());
    f.write_all(&hdr).unwrap();
    let mut buf = Vec::with_capacity(samples.len() * bytes_per);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        let b = v.to_le_bytes();
        buf.extend_from_slice(&b[0..3]);
    }
    f.write_all(&buf).unwrap();
}
