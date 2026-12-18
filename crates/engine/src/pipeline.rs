//! The gapless stream: reel → decode → channel adapt → [resample] → [trim] → limit → read-ahead → ring.
//!
//! The read-ahead is not decoration. The ring is sized in the device's clock (a quarter second by
//! default), which is plenty of slack for a late thread and none whatsoever for a slow disc: the
//! drives this app reads from answer in tens of microseconds almost always and then stall for
//! 300–600 ms when a head re-seeks or the NTFS driver flushes. With the ring as the only buffer,
//! every one of those stalls is a hole in the music. So the feeder decodes seconds ahead into RAM
//! and hands frames to the ring only as the device takes them; a stalled read then costs nothing,
//! because what the listener hears was decoded a while ago.
//!
//! Gapless is structural, not a trick played at the boundary. One producer thread walks the reel
//! and writes into a single continuous ring buffer; when a file runs out it opens the next file and
//! keeps writing into the same stream. The audio path has no concept of "end of track", which is
//! exactly how a continuous album (*Dark Side of the Moon*, *The Wall*, any live set) is meant to
//! behave — the tape does not stop between tracks.
//!
//! Threading:
//!
//! * **feeder thread** — all heavy work (file IO, decode, DSP). May block; never runs in the audio
//!   callback.
//! * **audio callback** — drains the ring, converts to the device sample format, advances the
//!   position and feeds the meters. Lock-free: `rtrb` plus relaxed atomics.
//!
//! Counters, deliberately separate because they answer different questions:
//!
//! * `seq_written` / `seq_consumed` — monotonic ring cursors. Used for queue depth and for the
//!   seek flush handshake. Never reset.
//! * `pos` — album position in output frames of what the listener is hearing. A seek sets this
//!   directly, which is why the ring cursors cannot double as position.
//! * `starts[i]` — album position where track *i* begins, recorded by the feeder as it crosses the
//!   boundary, so the seek bar and the tape counter agree with the sound even after the reel has
//!   been rewound.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use rtrb::{Consumer, Producer, RingBuffer};

use crate::decoder::Source;
use crate::limiter::{LimiterReport, PeakGuard};
use crate::model::{
    db_to_lin, EngineConfig, Hertz, PipelineFacts, TrackInfo, Transport, TIME_BUCKETS,
    TIME_BUCKETS_US,
};
use crate::resampler::Resampler;

/// Frames pulled from the decoder per iteration: ~23 ms at 44.1 kHz, comfortably larger than the
/// limiter's look-ahead so every gain schedule is computed from real future samples.
pub const BLOCK_FRAMES: usize = 1024;

/// How much decoded audio the feeder keeps ready ahead of the ring, in milliseconds.
///
/// Twelve seconds at 44.1 kHz stereo is 4 MB of RAM, and it is the difference between a disc that
/// occasionally takes half a second to answer and a disc that is audible. It also covers the joins:
/// opening the next file costs one cold read, which is exactly where the stalls cluster.
pub const AHEAD_MS: u64 = 12_000;

/// An IO wait shorter than this is not worth a log line, but it can still become a hole when the
/// read-ahead has not filled yet (startup, the first seconds after a seek). The old 250 ms
/// threshold counted none of those, which is why a deck that stuttered reported a clean bill of
/// health. Everything past this is counted; only the reads that outlasted a whole ring are logged.
const IO_STALL_US: u64 = 80_000;
const IO_LOG_US: u64 = 250_000;

/// A fixed-size, allocation-free timing histogram. One relaxed atomic per bucket: the audio
/// callback can record into it without a lock, and the UI can snapshot it without disturbing
/// the writer. Counts are cumulative for the life of the `FeedStatus` (i.e. one reel).
pub struct TimingHistogram {
    pub buckets: [AtomicU32; TIME_BUCKETS],
}

impl Default for TimingHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl TimingHistogram {
    pub fn new() -> Self {
        TimingHistogram {
            buckets: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    #[inline]
    pub fn record(&self, us: u64) {
        let i = TIME_BUCKETS_US
            .iter()
            .position(|&edge| us <= edge)
            .unwrap_or(TIME_BUCKETS_US.len());
        self.buckets[i].fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> [u32; TIME_BUCKETS] {
        std::array::from_fn(|i| self.buckets[i].load(Ordering::Relaxed))
    }
}

/// Commands from the UI thread to the feeder.
#[derive(Clone, Debug)]
pub enum Cmd {
    Quit,
    Pause,
    Resume,
    /// Jump to (track index, frame within that track).
    Seek {
        track: usize,
        frame: u64,
    },
    Config(EngineConfig),
}

/// Shared status between feeder, callback and UI.
pub struct FeedStatus {
    pub transport: AtomicU8,
    pub seq_written: AtomicU64,
    pub seq_consumed: AtomicU64,
    /// Generation of the most recent flush request, raised by the feeder on every seek.
    pub flush_seq: AtomicU64,
    /// Generation the callback has finished draining the ring for. The feeder may only hand new
    /// audio over once this has caught up with `flush_seq`.
    pub flushed_seq: AtomicU64,
    pub pos: AtomicU64,
    pub track: AtomicU32,
    pub device_rate: AtomicU32,
    pub channels: AtomicU32,
    /// DSP latency in output frames (limiter delay line + resampler group delay).
    pub latency_frames: AtomicU32,
    pub limiter_red_db: AtomicU32,
    pub limiter_in_tp_db: AtomicU32,
    pub limiter_engaged: AtomicBool,
    /// Linear gain of the listening knob, owned by the UI thread and read by the audio callback.
    /// Applied at the very end so turning the knob never has to flush the read-ahead or restart
    /// the decoder — the way an analog level control behaves.
    pub volume_gain: AtomicU32,
    pub caught_peaks: AtomicU64,
    /// Device frames the callback had to pad with silence because the ring was short. This is the
    /// number that turns "the feed thread is too slow" into something visible: a callback rate of
    /// exactly `device_rate` looks perfectly healthy while half of it is zeros.
    pub underrun_frames: AtomicU64,
    /// Set whenever the producer starts a stream from nothing (first play, seek, replay). The ring
    /// is legitimately empty for the first callback or two while it refills, and counting that as
    /// a dropout would report a deliberate jump as "lost" audio. Cleared by the callback as soon
    /// as real samples arrive.
    pub rewarm: AtomicBool,
    /// Frames available in the ring the last time the callback asked, so the deck can show whether
    /// the feeder is keeping ahead of the DAC instead of just keeping up.
    pub ring_fill_frames: AtomicU32,
    /// Lateness of the hardware callback past its own period.
    ///
    /// A ring cannot absorb a stall in the one thread that empties it, and a callback that never
    /// ran cannot count the silence it did not write — so a stream the OS stops scheduling looks
    /// perfectly healthy in every other counter. This one times the callbacks themselves.
    pub cb_late: AtomicU32,
    /// Set when the device stream is (re)started. The gap since the last callback then spans a
    /// pause where the device pulled nothing, so the callback must reset its clock instead of
    /// reporting the pause as a multi-second stall that never happened.
    pub late_reset: AtomicBool,
    pub cb_late_max_us: AtomicU64,
    /// Decoded frames waiting in the read-ahead, i.e. how long a storage stall can last before the
    /// listener hears it. The ring alone answers "how much slack does the scheduler have"; this
    /// answers "how much slack does the disc have", and it is the second number that matters on a
    /// drive that sometimes takes half a second to answer.
    pub ahead_frames: AtomicU64,
    /// File IO that outlasted the ring. Storage is the one stall the ring cannot ride out at 250 ms
    /// of buffer, and a slow read is otherwise indistinguishable from "the DAC glitched".
    pub read_slow: AtomicU32,
    pub read_slow_max_us: AtomicU64,
    /// Distribution of how late each audio callback was against its own period. The single
    /// `cb_late` threshold only saw the tail; the buckets can show a deck that is consistently
    /// 10 ms late without ever crossing it.
    pub cb_hist: TimingHistogram,
    pub cb_total: AtomicU64,
    /// Distribution of every file IO duration, not just the ones past `IO_STALL_US`. A run of
    /// 40–70 ms reads looks healthy by the old counter and still eats a small reserve.
    pub io_hist: TimingHistogram,
    pub starts: parking_lot::Mutex<Vec<u64>>,
    pub facts: parking_lot::Mutex<PipelineFacts>,
    pub error: parking_lot::Mutex<Option<String>>,
}

impl FeedStatus {
    pub fn new() -> Arc<FeedStatus> {
        Arc::new(FeedStatus {
            transport: AtomicU8::new(Transport::Stopped as u8),
            seq_written: AtomicU64::new(0),
            seq_consumed: AtomicU64::new(0),
            flush_seq: AtomicU64::new(0),
            flushed_seq: AtomicU64::new(0),
            pos: AtomicU64::new(0),
            track: AtomicU32::new(0),
            device_rate: AtomicU32::new(44100),
            channels: AtomicU32::new(2),
            latency_frames: AtomicU32::new(0),
            limiter_red_db: AtomicU32::new(0.0f32.to_bits()),
            limiter_in_tp_db: AtomicU32::new((-144.0f32).to_bits()),
            limiter_engaged: AtomicBool::new(false),
            volume_gain: AtomicU32::new(1.0f32.to_bits()),
            caught_peaks: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            rewarm: AtomicBool::new(false),
            ring_fill_frames: AtomicU32::new(0),
            cb_late: AtomicU32::new(0),
            late_reset: AtomicBool::new(false),
            cb_late_max_us: AtomicU64::new(0),
            ahead_frames: AtomicU64::new(0),
            read_slow: AtomicU32::new(0),
            read_slow_max_us: AtomicU64::new(0),
            cb_hist: TimingHistogram::new(),
            cb_total: AtomicU64::new(0),
            io_hist: TimingHistogram::new(),
            starts: parking_lot::Mutex::new(vec![0]),
            facts: parking_lot::Mutex::new(PipelineFacts::default()),
            error: parking_lot::Mutex::new(None),
        })
    }

    pub fn transport(&self) -> Transport {
        match self.transport.load(Ordering::Relaxed) {
            1 => Transport::Playing,
            2 => Transport::Paused,
            3 => Transport::Seeking,
            4 => Transport::Eof,
            _ => Transport::Stopped,
        }
    }

    pub fn set_transport(&self, t: Transport) {
        self.transport.store(t as u8, Ordering::Relaxed);
    }

    pub fn position_frames(&self) -> u64 {
        self.pos.load(Ordering::Relaxed)
    }

    pub fn lookahead_frames(&self) -> u64 {
        self.seq_written
            .load(Ordering::Relaxed)
            .saturating_sub(self.seq_consumed.load(Ordering::Relaxed))
    }

    /// Set the listening gain from the UI thread. One relaxed store; the next callback picks it up.
    pub fn set_volume_db(&self, db: f32) {
        self.volume_gain
            .store(db_to_lin(db).to_bits(), Ordering::Relaxed);
    }

    pub fn volume_gain(&self) -> f32 {
        f32::from_bits(self.volume_gain.load(Ordering::Relaxed))
    }

    pub fn reset_meters(&self) {
        self.limiter_red_db
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        self.limiter_in_tp_db
            .store((-144.0f32).to_bits(), Ordering::Relaxed);
        self.limiter_engaged.store(false, Ordering::Relaxed);
    }
}

/// Convert a frame count between two rates.
#[inline]
pub fn frames_at(frames: u64, rate_in: Hertz, rate_out: Hertz) -> u64 {
    if rate_in == 0 {
        frames
    } else {
        (frames * rate_out as u64) / rate_in as u64
    }
}

/// Ring endpoints, split across the thread boundary.
/// A single interleaved ring holds the whole multichannel stream.
///
/// Interleaved beats per-channel rings here for two reasons: every push and pop is one contiguous
/// copy, and because both ends always move in multiples of the channel count, a partially written
/// frame cannot swap channels — the alignment is a property of the stream, not of the buffer.
pub struct RingHandles {
    pub tx: Producer<f32>,
    pub rx: Consumer<f32>,
    pub capacity_samples: usize,
}

impl RingHandles {
    pub fn new(channels: usize, capacity_frames: usize) -> RingHandles {
        let cap = (capacity_frames.max(1024) * channels.max(1)).next_power_of_two();
        let (tx, rx) = RingBuffer::<f32>::new(cap);
        RingHandles {
            tx,
            rx,
            capacity_samples: cap,
        }
    }
}

/// Everything the feeder thread owns.
pub struct Feeder {
    pub reel: Vec<TrackInfo>,
    pub status: Arc<FeedStatus>,
    pub producer: Producer<f32>,
    pub ring_capacity_samples: usize,
    pub rx: std::sync::mpsc::Receiver<Cmd>,
    pub config: EngineConfig,
    pub device_rate: Hertz,
    pub device_channels: u16,
}

/// A resampler matched to one source rate feeding `rate_out` on `channels`-wide data.
///
/// The channel count must be the width of the data handed to `process`, which is the *device*
/// channel count: `adapt` has already mixed down by then. Building it from the source's channel
/// count instead makes it index the buffer with the wrong stride, which turns a surround file on a
/// stereo output into shuffled samples.
fn resampler_for(cur_rate: Hertz, rate_out: Hertz, channels: usize) -> Option<Resampler> {
    if cur_rate == rate_out {
        None
    } else {
        Resampler::new(cur_rate, rate_out, channels.max(1)).ok()
    }
}

/// Run the feeder until told to quit.
pub fn run(mut f: Feeder) {
    let status = f.status.clone();
    status.set_transport(Transport::Playing);
    status.device_rate.store(f.device_rate, Ordering::Relaxed);
    status
        .channels
        .store(f.device_channels as u32, Ordering::Relaxed);

    let ch = f.device_channels as usize;
    // The ring is addressed in samples but everything above it counts frames. Comparing one against
    // the other (as an earlier draft did) made the throttle fire at twice the fill it meant on a
    // stereo device, so the writer was already past full by the time it paused — and every block
    // that did not fit was silently dropped. Music with holes punched in it sounds sped up and
    // shredded, while every counter in the deck still reads exactly right.

    let mut current: Option<Source> = None;
    let mut cur_rate: Hertz = f.device_rate;
    let mut cur_ch: usize = ch;
    let mut track_ix: usize = 0;
    let mut raw: Vec<f32> = Vec::with_capacity(BLOCK_FRAMES * 8);
    let mut adapted: Vec<f32> = Vec::with_capacity(BLOCK_FRAMES * 8);
    let mut staged: Vec<f32> = Vec::with_capacity(BLOCK_FRAMES * 8);
    let mut limited: Vec<f32> = vec![0.0; BLOCK_FRAMES * 8];
    let mut limiter = PeakGuard::new(ch.max(1), f.device_rate);
    limiter.set_enabled(f.config.limiter_enabled);
    limiter.set_ceiling_db(f.config.ceiling_dbtp);
    limiter.set_lookahead_ms(f.config.lookahead_ms);
    let mut resampler: Option<Resampler> = None;
    // The read-ahead: decoded frames waiting for room in the ring. `head` is how many samples at the
    // front have already been handed over. Nothing is ever discarded for lack of room — the tail
    // waits here until the device has taken what came before it, which is the whole point.
    let mut queue: Vec<f32> = Vec::new();
    let mut head: usize = 0;
    let ahead_frames = (f.device_rate as u64 * AHEAD_MS / 1000).max(BLOCK_FRAMES as u64 * 4);

    let mut seq: u64 = status.seq_written.load(Ordering::Relaxed);
    // Where the decoder is, in output frames: everything appended to the read-ahead. Track
    // boundaries are recorded here, because that is where the boundary actually is — a table built
    // from what has reached the ring would place each start twelve seconds too early.
    let mut decoded: u64 = status.pos.load(Ordering::Relaxed);
    let mut fails = 0usize;
    // A command that arrives while the feeder is busy draining the guard tail (end of reel)
    // cannot be handled there without dropping it; park it and pick it up at the top of the loop.
    let mut deferred: Option<Cmd> = None;
    // Liveness valve for the flush handshake: a seek sent while no callback is running must not
    // park the feeder forever. In a live stream the acknowledgement arrives within one period.
    let mut flush_wait: Option<std::time::Instant> = None;

    'outer: loop {
        // ---------- control --------------------------------------------------------
        while let Some(cmd) = deferred.take().or_else(|| f.rx.try_recv().ok()) {
            match cmd {
                Cmd::Quit => break 'outer,
                Cmd::Pause => status.set_transport(Transport::Paused),
                Cmd::Resume => status.set_transport(Transport::Playing),
                Cmd::Config(cfg) => {
                    let changed = cfg.limiter_enabled != f.config.limiter_enabled
                        || (cfg.ceiling_dbtp - f.config.ceiling_dbtp).abs() > 1e-4
                        || (cfg.lookahead_ms - f.config.lookahead_ms).abs() > 1e-3;
                    f.config = cfg;
                    if changed {
                        limiter.set_enabled(cfg.limiter_enabled);
                        limiter.set_ceiling_db(cfg.ceiling_dbtp);
                        limiter.set_lookahead_ms(cfg.lookahead_ms);
                    }
                    refresh_facts(&status, &f.config, resampler.is_some(), &limiter);
                }
                Cmd::Seek { track, frame } => {
                    let track = track.min(f.reel.len().saturating_sub(1));
                    let Some(ti) = f.reel.get(track).cloned() else {
                        continue;
                    };
                    let new_stream = match Source::open(&ti) {
                        Ok(s) => s,
                        Err(e) => {
                            *status.error.lock() = Some(format!("seek: {e}"));
                            continue;
                        }
                    };
                    let src_rate = new_stream.sample_rate();
                    let src_ch = new_stream.channels();
                    let base = track_start_out(&status, &f.reel, track, f.device_rate);
                    let target = base + frames_at(frame, src_rate, f.device_rate);

                    if limiter.channels() != ch {
                        limiter.reconfigure(ch, f.device_rate);
                    }
                    // The guard's delay line still holds the tail of the old position: drop it,
                    // otherwise a seek would play audio from where the listener used to be.
                    limiter.reset();
                    if frame > 0 {
                        let _ = new_stream.position();
                    }
                    let mut stream = new_stream;
                    if frame > 0 {
                        let _ = stream.seek_frame(frame);
                    }
                    current = Some(stream);
                    cur_rate = src_rate;
                    cur_ch = src_ch;
                    // A seek starts a fresh filter run on purpose: the old history belongs to audio
                    // the listener has moved away from.
                    resampler = resampler_for(src_rate, f.device_rate, ch);
                    track_ix = track;
                    status.track.store(track as u32, Ordering::Relaxed);

                    // Discard everything the ring still holds from the old position, then resume
                    // counting album position from the target. A block the ring refused belongs
                    // to the old position too, so it must not be written after the seek.
                    queue.clear();
                    head = 0;
                    // Ask the callback to throw the whole ring away in one go. It acknowledges by
                    // advancing `flushed_seq`, and the hand-over below waits for that before
                    // writing anything. The old barrier drained the ring at the device's own pace,
                    // so a seek cost up to a full ring (~370 ms at the default 250 ms buffer) of
                    // silence that no counter could see.
                    status.flush_seq.fetch_add(1, Ordering::Relaxed);
                    flush_wait = Some(std::time::Instant::now());
                    status.rewarm.store(true, Ordering::Relaxed);
                    decoded = target;
                    status.pos.store(target, Ordering::Relaxed);
                    // Record the track's real start, never the seek target: `starts` is what
                    // `audible_track` (track identity, NEXT/PREV) and the track-local position
                    // subtract, so storing the target there made every later seek relative to the
                    // previous jump. When the track was never opened this fills in its start from
                    // the reel geometry, which is what makes a seek to a later track show up.
                    status.starts.lock().record(track, base);
                    fails = 0;
                    refresh_facts(&status, &f.config, resampler.is_some(), &limiter);
                    // The transport is the player's to move, not the feeder's. Setting it here meant
                    // STOP (which sends a seek back to the top of the reel) lit PLAY again over a
                    // device that had just been paused: a deck that says it is playing and makes no
                    // sound. `Player::seek_track` raises it after this command, where it belongs.
                }
            }
        }

        let t = status.transport();
        if t == Transport::Paused || t == Transport::Stopped {
            std::thread::sleep(std::time::Duration::from_millis(4));
            continue;
        }

        // ---------- hand-over -------------------------------------------------------
        // Decoded audio leaves the read-ahead only as fast as the device takes it. Whatever does not
        // fit stays queued, which is what makes this a buffer rather than a burst: a stalled read
        // downstream of here costs the listener nothing, because seconds of material are already
        // sitting in RAM. Reading while a tail was still owed used to throw the freshly processed
        // block away — the producer runs far ahead of the DAC, so almost every block after a partial
        // write was dropped and a 20 s track came out shredded.
        if flush_pending(&status, &mut flush_wait) {
            // The old audio is still in the ring. Writing now would queue the new samples behind
            // it, and the callback's flush would throw them away along with the old position.
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        if head < queue.len() {
            let n = write_ring(&mut f.producer, &queue[head..], ch);
            if n > 0 {
                head += n * ch;
                seq += n as u64;
                status.seq_written.store(seq, Ordering::Relaxed);
            }
            head = compact(&mut queue, head);
        }

        // ---------- throttle --------------------------------------------------------
        // Diperiksa SEBELUM decode. Kalau read-ahead sudah penuh (ring penuh atau
        // device lambat), satu blok lagi per iterasi akan menambah antrean terus
        // menerus - dulu ~1 MB/s saat ring penuh, dan RSS soak naik tanpa batas.
        status
            .ahead_frames
            .store(((queue.len() - head) / ch.max(1)) as u64, Ordering::Relaxed);
        if ((queue.len() - head) / ch.max(1)) as u64 >= ahead_frames {
            std::thread::sleep(std::time::Duration::from_millis(2));
            continue;
        }

        // ---------- source ----------------------------------------------------------
        if current.is_none() {
            if track_ix >= f.reel.len() {
                if status.lookahead_frames() == 0 {
                    status.set_transport(Transport::Eof);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let ti = f.reel[track_ix].clone();
            let t_open = std::time::Instant::now();
            let opened = Source::open(&ti);
            note_io(
                &status,
                "open",
                &ti.path,
                t_open.elapsed(),
                ((queue.len() - head) / ch.max(1)) as u64,
            );
            match opened {
                Ok(s) => {
                    cur_rate = s.sample_rate();
                    cur_ch = s.channels();
                    current = Some(s);
                    fails = 0;
                    status.starts.lock().record(track_ix, decoded);
                    // Only build a resampler when there is not one already running at this ratio.
                    // Replacing it would zero the filter history, and the first dozen or so frames of
                    // the new track would be the filter settling instead of music: an audible hiccup
                    // on every join, which is precisely what gapless is supposed to prevent. The end
                    // of track pass above already flushed and dropped it when the ratio changed.
                    // Compare reduced ratios: `ratio()` answers "2 in, 1 out" for 192 kHz to
                    // 96 kHz, not the raw numbers, so comparing against the rates never matches and
                    // every join silently rebuilt the filter.
                    let want = crate::resampler::Ratio::new(cur_rate, f.device_rate)
                        .ok()
                        .map(|r| (r.l, r.m));
                    let keep = match (resampler.as_ref(), want) {
                        (Some(r), Some(w)) => r.ratio() == w && r.channels() == ch,
                        (None, _) => cur_rate == f.device_rate,
                        (_, None) => false,
                    };
                    if !keep {
                        resampler = resampler_for(cur_rate, f.device_rate, ch);
                    }
                    if limiter.channels() != ch {
                        limiter.reconfigure(ch, f.device_rate);
                    }
                    refresh_facts(&status, &f.config, resampler.is_some(), &limiter);
                }
                Err(e) => {
                    fails += 1;
                    *status.error.lock() = Some(format!("{}: {e}", ti.path));
                    if fails >= 4 {
                        status.set_transport(Transport::Stopped);
                        break 'outer;
                    }
                    track_ix += 1;
                    continue;
                }
            }
        }

        // ---------- read ------------------------------------------------------------
        let got = {
            let s = current.as_mut().unwrap();
            raw.clear();
            let t_read = std::time::Instant::now();
            let out = s.read_frames(&mut raw, BLOCK_FRAMES);
            note_io(
                &status,
                "read",
                &f.reel[track_ix.min(f.reel.len().saturating_sub(1))].path,
                t_read.elapsed(),
                ((queue.len() - head) / ch.max(1)) as u64,
            );
            match out {
                Ok(n) => n,
                Err(e) => {
                    *status.error.lock() = Some(format!("decode: {e}"));
                    0
                }
            }
        };

        if got == 0 {
            // --- end of file ---------------------------------------------------------
            // The resampler is only flushed when the *next* track needs a different ratio,
            // because flushing resets the filter history and would drop the join. Staying in one
            // continuous filter run across a boundary is what keeps a resampled album gapless:
            // the last samples of track 6 and the first of track 7 pass through the same taps.
            // The limiter's delay line is likewise never flushed here; its contents are this
            // track's tail and they emerge as the next track's samples are pushed in.
            let next_rate = f.reel.get(track_ix + 1).map(|t| t.sample_rate).unwrap_or(0);
            if resampler.is_some() && next_rate != cur_rate {
                if let Some(r) = resampler.as_mut() {
                    let mut tail = Vec::with_capacity(BLOCK_FRAMES * ch);
                    let p = r.flush(&mut tail) as u64;
                    if p > 0 {
                        // Queue the tail behind anything the ring still owes. It is written by
                        // the same hand-over path as ordinary audio, so the last frames of the
                        // old ratio cannot overtake the block that came before them.
                        // The tail is still audio from the old rate. Send it through the guard
                        // like every other sample instead of letting the join bypass the ceiling;
                        // the silence push below then drains it out of the delay line.
                        let mut guarded_tail = vec![0.0f32; tail.len()];
                        let rep = limiter.process(&tail, &mut guarded_tail, tail.len() / ch.max(1));
                        publish_limiter(&status, rep);
                        queue.extend_from_slice(&guarded_tail);
                        decoded += (tail.len() / ch.max(1)) as u64;
                    }
                    resampler = None;
                }
            }
            current = None;
            track_ix += 1;
            status.track.store(
                track_ix.min(f.reel.len().saturating_sub(1)) as u32,
                Ordering::Relaxed,
            );

            if track_ix >= f.reel.len() {
                // End of reel: push silence through the guard so its delay line empties and the
                // final frames are actually heard.
                let want = limiter.latency_frames();
                let mut sent = 0usize;
                while sent < want {
                    let zeros = vec![0.0f32; BLOCK_FRAMES * ch];
                    limited.clear();
                    limited.resize(BLOCK_FRAMES * ch, 0.0);
                    let rep = limiter.process(&zeros, &mut limited, BLOCK_FRAMES);
                    publish_limiter(&status, rep);
                    queue.extend_from_slice(&limited);
                    sent += BLOCK_FRAMES;
                }
                limiter.reset();
                // Wait for the guard's delay line to reach the ring, but stay listening: this loop
                // used to ignore commands for its full twenty seconds, so a stopped deck kept a
                // thread alive doing nothing and a test could not tell the two apart.
                let mut waited = 0;
                while (status.lookahead_frames() > 0 || head < queue.len()) && waited < 2000 {
                    // The guard tail above is queued rather than written, so the wait has to
                    // carry it to the ring itself or it would end before the last frame landed.
                    if head < queue.len() {
                        let n = write_ring(&mut f.producer, &queue[head..], ch);
                        if n > 0 {
                            head += n * ch;
                            seq += n as u64;
                            status.seq_written.store(seq, Ordering::Relaxed);
                        }
                        head = compact(&mut queue, head);
                    }
                    if let Ok(cmd) = f.rx.try_recv() {
                        match cmd {
                            Cmd::Quit => break 'outer,
                            Cmd::Pause => status.set_transport(Transport::Paused),
                            Cmd::Resume => status.set_transport(Transport::Playing),
                            // Handing the command back to the top of the loop is the only way
                            // to honour it: consuming it here and breaking would swallow the
                            // seek and leave the deck at EOF instead.
                            Cmd::Seek { .. } | Cmd::Config(_) => {
                                deferred = Some(cmd);
                                break;
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    waited += 1;
                }
                if deferred.is_none() {
                    status.set_transport(Transport::Eof);
                }
            }
            continue;
        }

        // ---------- adapt / resample / trim / limit ---------------------------------
        adapted.clear();
        adapt(&raw, got, cur_ch, ch, &mut adapted);

        staged.clear();
        let out_frames;
        if let Some(r) = resampler.as_mut() {
            out_frames = r.process(&adapted, got, &mut staged);
        } else {
            staged.extend_from_slice(&adapted);
            out_frames = staged.len() / ch.max(1);
        }
        if out_frames == 0 {
            continue;
        }

        // Trim is the only gain the feeder applies. The listening knob lives in the callback so a
        // drag is heard at once without re-decoding; because it can only attenuate, the guard here
        // still sees the loudest signal the DAC could receive and its ceiling stays conservative.
        let gain_db = f.config.trim_db;
        if gain_db.abs() > 1e-6 {
            let g = db_to_lin(gain_db);
            for v in staged.iter_mut().take(out_frames * ch) {
                *v *= g;
            }
        }

        limited.clear();
        limited.resize(out_frames * ch, 0.0);
        if limiter.channels() != ch {
            limiter.reconfigure(ch, f.device_rate);
        }
        let rep = limiter.process(&staged, &mut limited, out_frames);
        publish_limiter(&status, rep);

        // Straight into the read-ahead, never into the ring: the hand-over at the top of the loop is
        // the only writer, so a block that does not fit is carried rather than dropped, and the
        // queue is counted exactly once — when the device actually accepts the frames.
        queue.extend_from_slice(&limited[..out_frames * ch]);
        decoded += out_frames as u64;
        status.latency_frames.store(
            (limiter.latency_frames() + resampler.as_ref().map(|r| r.latency_frames()).unwrap_or(0))
                as u32,
            Ordering::Relaxed,
        );
        let _ = cur_rate;

        // ---------- throttle --------------------------------------------------------
        // Keep decoding until the read-ahead is full, then go back to the top of the loop and let the
        // device take the next ring's worth. The wait belongs in front of the decoder: a sleep after
        // each decoded block instead of a wait for space limits nothing, because the decoder turns
        // two milliseconds of sleep into twenty-three seconds of audio, and the reserve then grows
        // without bound while the position counter falls minutes behind the sound.
        //
        // It is a plain `continue` rather than a nested pump loop, and that part is not cosmetic.
        // The nested version spun on ring space alone, so once the device stopped consuming — a
        // dropped stream during a reload, a stopped deck — it never reached the top of the loop
        // again and never saw `Cmd::Quit`. The next `load_reel` then hung forever joining that
        // thread, which took the whole deck with it: frozen picture, PLAY still lit, no sound, and
        // no way back except killing the app.
        status
            .ahead_frames
            .store(((queue.len() - head) / ch.max(1)) as u64, Ordering::Relaxed);
    }

    status.set_transport(Transport::Stopped);
}

/// Record one file IO duration and warn only when it outlasted a whole ring.
///
/// Every duration lands in `io_hist`; the counter and the log line are for the ones that could
/// actually have become silence. The reserve in the read-ahead is printed with those, because
/// that is what decides whether the listener heard the stall or never knew about it — a 600 ms
/// read with eleven seconds in hand is a non-event, the same read with nothing in hand is a hole.
fn note_io(
    status: &Arc<FeedStatus>,
    what: &str,
    path: &str,
    took: std::time::Duration,
    reserve_frames: u64,
) {
    let us = took.as_micros() as u64;
    // Every read goes into the histogram, including the ones the counter below ignores. A deck
    // that stutters with `read_slow == 0` usually has a cluster of moderate reads, not one huge
    // one, and only the distribution can show that.
    status.io_hist.record(us);
    if us <= IO_STALL_US {
        return;
    }
    // Count every stall that could have become a hole, including the 80–250 ms reads the old
    // threshold called healthy. A short read with an empty reserve is as audible as a long one
    // with a full reserve, so the counter must not depend on which side of a log line it landed.
    status.read_slow.fetch_add(1, Ordering::Relaxed);
    status.read_slow_max_us.fetch_max(us, Ordering::Relaxed);
    if us >= IO_LOG_US {
        let reserve_s =
            reserve_frames as f64 / status.device_rate.load(Ordering::Relaxed).max(1) as f64;
        log::warn!(
            "feeder: {what} took {} ms with {:.1} s in the read-ahead ({path})",
            us / 1000,
            reserve_s
        );
    }
}

/// True while the callback has not acknowledged the flush raised by the last seek.
///
/// The feeder keeps its new audio in the read-ahead until then: writing early would queue it
/// behind the old position, where the callback's one-shot flush would discard it too. `wait` is
/// only a liveness valve — a stream whose callback is not running cannot acknowledge anything,
/// and a seek sent into such a stream must not park the feeder for good. A live stream acknowledges
/// within one audio period, so the timeout is not part of the normal path.
fn flush_pending(status: &FeedStatus, wait: &mut Option<std::time::Instant>) -> bool {
    if status.flushed_seq.load(Ordering::Relaxed) >= status.flush_seq.load(Ordering::Relaxed) {
        *wait = None;
        return false;
    }
    let started = wait.get_or_insert_with(std::time::Instant::now);
    if started.elapsed() > std::time::Duration::from_millis(2_000) {
        log::warn!("seek flush unacknowledged after 2 s; resuming without it");
        *wait = None;
        return false;
    }
    true
}

/// Drop every frame currently in the ring at full speed, emitting none of it.
///
/// Used by the audio callback when a seek raises a new flush generation. `scratch` belongs to the
/// callback, so the audio path never allocates. Draining the whole ring here is a bounded memcpy
/// (at most the ring capacity), which is why a seek costs one callback period and not one ring.
pub fn discard_ring(consumer: &mut Consumer<f32>, scratch: &mut Vec<f32>, ch: usize) -> u64 {
    // The ring now holds the read-ahead (seconds, not milliseconds). Never resize the scratch to
    // the whole ring inside the audio callback: that is an allocation on the audio path. Drain
    // in fixed chunks instead; the scratch is allocated once on the first flush and reused.
    if scratch.is_empty() {
        scratch.resize(8192.max(ch.max(1)), 0.0);
    }
    let mut dropped = 0u64;
    while consumer.slots() > 0 {
        let n = consumer.slots().min(scratch.len());
        let (got, _) = consumer.pop_partial_slice(&mut scratch[..n]);
        if got.is_empty() {
            break;
        }
        dropped += (got.len() / ch.max(1)) as u64;
    }
    dropped
}

/// Helper on the starts table: set/extend the entry for `track`.
trait RecordStart {
    fn record(&mut self, track: usize, at: u64);
}
impl RecordStart for Vec<u64> {
    fn record(&mut self, track: usize, at: u64) {
        while self.len() < track {
            let last = *self.last().unwrap_or(&0);
            self.push(last);
        }
        if self.len() == track {
            self.push(at);
        } else {
            self[track] = at;
            self.truncate(track + 1);
        }
    }
}

fn publish_limiter(status: &Arc<FeedStatus>, rep: LimiterReport) {
    status
        .limiter_red_db
        .store(rep.reduction_db.to_bits(), Ordering::Relaxed);
    status
        .limiter_in_tp_db
        .store(rep.input_true_peak_db.to_bits(), Ordering::Relaxed);
    status.limiter_engaged.store(rep.engaged, Ordering::Relaxed);
    if rep.caught > 0 {
        status.caught_peaks.fetch_add(rep.caught, Ordering::Relaxed);
    }
}

/// Album position where track `t` begins: the feeder's measured value if it has been there,
/// otherwise the sum of declared durations.
pub fn track_start_out(
    status: &Arc<FeedStatus>,
    reel: &[TrackInfo],
    t: usize,
    dev_rate: Hertz,
) -> u64 {
    {
        let st = status.starts.lock();
        if let Some(&v) = st.get(t) {
            return v;
        }
    }
    let mut acc = 0u64;
    for ti in reel.iter().take(t.min(reel.len())) {
        acc += frames_at(ti.duration_frames, ti.sample_rate.max(1), dev_rate);
    }
    acc
}

/// Drop the front of the read-ahead that has already gone into the ring.
///
/// Draining a sample at a time would memmove megabytes every block; instead the head index walks
/// forward and the buffer is compacted rarely, or simply cleared when it empties — which is the
/// common case once the device has caught up.
/// Ambang drain read-ahead, dalam sampel.
///
/// Cukup kecil supaya kapasitas antrean tidak menumpuk sampai puluhan MB per
/// deck, cukup besar supaya biaya memmove-nya teramortisasi.
const QUEUE_DRAIN_SAMPLES: usize = 1 << 16;

fn compact(queue: &mut Vec<f32>, head: usize) -> usize {
    if head >= queue.len() {
        queue.clear();
        0
    } else if head >= QUEUE_DRAIN_SAMPLES {
        queue.drain(..head);
        // `drain` mempertahankan kapasitas puncak. Tanpa langkah ini satu
        // read-ahead besar (source 24-96, device 48k) menahan kapasitasnya
        // seumur proses dan RSS terlihat tumbuh terus. `keep` selalu >= len
        // dan cukup untuk satu siklus drain berikutnya.
        let keep = queue.len().next_power_of_two().max(QUEUE_DRAIN_SAMPLES);
        if queue.capacity() > keep {
            queue.shrink_to(keep);
        }
        0
    } else {
        head
    }
}

/// Interleaved write; returns whole frames written.
pub fn write_ring(producer: &mut Producer<f32>, data: &[f32], channels: usize) -> usize {
    if channels == 0 || data.len() < channels {
        return 0;
    }
    let frames = data.len() / channels;
    // whole frames only, so the read side stays channel-aligned forever
    let room = producer.slots() / channels;
    let n = frames.min(room);
    if n == 0 {
        return 0;
    }
    let (pushed, _rest) = producer.push_partial_slice(&data[..n * channels]);
    pushed.len() / channels
}

/// Downmix / upmix to the device channel count.
pub fn adapt(input: &[f32], frames: usize, from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(&input[..frames * from]);
        return;
    }
    out.reserve(frames * to);
    match (from, to) {
        (1, 2) => {
            for &s in &input[..frames] {
                out.push(s);
                out.push(s);
            }
        }
        (2, 1) => {
            for f in 0..frames {
                out.push((input[f * 2] + input[f * 2 + 1]) * 0.5);
            }
        }
        (from, 2) if from > 2 => {
            // Lo/Ro fold: LFE dropped, centre and surrounds folded at roughly -3 dB, normalised so
            // a full-scale surround source cannot exceed full scale afterwards.
            // weights sum to <= 1 so a full-scale source on every channel cannot exceed it
            let (l_w, c_w, s_w): (f32, f32, f32) = match from {
                6 => (0.50, 0.30, 0.10),
                8 => (0.40, 0.25, 0.075),
                _ => (0.50, 0.30, 0.10),
            };
            for f in 0..frames {
                let b = f * from;
                let g = |i: usize| *input.get(b + i).unwrap_or(&0.0);
                let (l, r, c) = (g(0), g(1), if from >= 3 { g(2) } else { 0.0 });
                let sl = if from >= 6 { g(4) } else { 0.0 };
                let sr = if from >= 6 { g(5) } else { 0.0 };
                let sls = if from >= 8 { g(6) } else { 0.0 };
                let srs = if from >= 8 { g(7) } else { 0.0 };
                out.push(l * l_w + c * c_w + (sl + sls) * s_w);
                out.push(r * l_w + c * c_w + (sr + srs) * s_w);
            }
        }
        (1, n) => {
            for &s in &input[..frames] {
                for c in 0..n {
                    out.push(if c < 2 { s } else { 0.0 });
                }
            }
        }
        (from, to) => {
            for f in 0..frames {
                for c in 0..to {
                    out.push(if c < from { input[f * from + c] } else { 0.0 });
                }
            }
        }
    }
}

fn refresh_facts(
    status: &Arc<FeedStatus>,
    cfg: &EngineConfig,
    resampled: bool,
    limiter: &PeakGuard,
) {
    let mut f = status.facts.lock();
    let engaged = cfg.limiter_enabled && limiter.last_report().engaged;
    f.resampled = resampled;
    // A moved volume knob is gain applied, even though it cannot clip: the samples leaving the
    // deck are no longer the ones on the file, and the lamp is about that fact, not about danger.
    f.gain_applied = cfg.trim_db.abs() > 1e-6;
    f.volume_applied = cfg.volume_db.abs() > 1e-6;
    f.limiter_engaged = engaged;
    f.bit_perfect =
        !resampled && !f.gain_applied && !f.volume_applied && !engaged && !f.channel_adapted;
}

/// Geometry to request from the device for a whole reel.
pub fn reel_geometry(reel: &[TrackInfo], want_rate: Option<Hertz>) -> (Hertz, u16) {
    let rate = want_rate.unwrap_or_else(|| {
        reel.first()
            .map(|t| t.sample_rate)
            .filter(|r| *r > 0)
            .unwrap_or(44100)
    });
    let ch = reel
        .iter()
        .map(|t| t.channels.max(1))
        .max()
        .filter(|c| *c <= 8)
        .unwrap_or(2);
    (rate, ch)
}

pub fn ring_capacity(rate: Hertz, buffer_ms: u32) -> usize {
    (((buffer_ms.max(20)) as usize * rate as usize) / 1000).clamp(4096, 64 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TrackInfo;

    fn interleaved(frames: usize, ch: usize, v: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * ch);
        for f in 0..frames {
            for c in 0..ch {
                out.push(v + f as f32 * 0.001 + c as f32);
            }
        }
        out
    }

    #[test]
    fn compact_bounds_read_ahead_capacity() {
        // Antrean yang sempat membesar tidak boleh menahan kapasitas puncaknya.
        let mut queue: Vec<f32> = Vec::with_capacity(4 << 20);
        queue.resize(4 << 20, 0.0);
        let head = (1 << 20) + 123;
        assert_eq!(compact(&mut queue, head), 0);
        assert_eq!(queue.len(), (4 << 20) - head);
        let keep = queue.len().next_power_of_two().max(QUEUE_DRAIN_SAMPLES);
        assert!(
            queue.capacity() <= keep,
            "capacity {} harus <= {keep}",
            queue.capacity()
        );

        // Di bawah ambang: head dipertahankan, isi tidak disentuh.
        let mut small = vec![1.0f32; 1000];
        assert_eq!(compact(&mut small, 500), 500);
        assert_eq!(small.len(), 1000);

        // Semua sudah dikonsumsi: antrean dikosongkan.
        let mut done = vec![1.0f32; 1000];
        assert_eq!(compact(&mut done, 1000), 0);
        assert!(done.is_empty());
    }

    #[test]
    fn ring_round_trip_keeps_channels_aligned() {
        let mut r = RingHandles::new(2, 8192);
        let data = interleaved(1000, 2, 0.25);
        let n = write_ring(&mut r.tx, &data, 2);
        assert_eq!(n, 1000);
        let mut out = vec![0.0f32; 1000 * 2];
        let (got, _) = r.rx.pop_partial_slice(&mut out);
        assert_eq!(got.len(), 2000);
        for f in 0..1000 {
            for c in 0..2 {
                assert_eq!(
                    out[f * 2 + c],
                    0.25 + f as f32 * 0.001 + c as f32,
                    "f{f} c{c}"
                );
            }
        }
    }

    #[test]
    fn ring_never_writes_a_torn_frame() {
        let mut r = RingHandles::new(2, 64);
        let cap_frames = r.tx.slots() / 2;
        let data = interleaved(cap_frames + 6, 2, 0.5);
        let n = write_ring(&mut r.tx, &data, 2);
        assert_eq!(n, cap_frames, "must stop at a whole frame boundary");
        assert_eq!(r.tx.slots() % 2, 0, "free space must stay frame-aligned");
        assert_eq!(r.rx.slots() % 2, 0, "filled space must stay frame-aligned");
    }

    #[test]
    fn ring_wraps_without_swapping_channels() {
        let mut r = RingHandles::new(2, 64);
        // advance the cursor by an odd number of frames, then fill again
        let a = interleaved(10, 2, 0.1);
        assert_eq!(write_ring(&mut r.tx, &a, 2), 10);
        let mut drop = vec![0.0f32; 10 * 2];
        let _ = r.rx.pop_partial_slice(&mut drop).0.len();
        let b = interleaved(60, 2, 0.7);
        let n = write_ring(&mut r.tx, &b, 2);
        let mut out = vec![0.0f32; n * 2];
        let (got, _) = r.rx.pop_partial_slice(&mut out);
        assert_eq!(got.len(), n * 2);
        for f in 0..got.len() / 2 {
            // ch0 must be 0.7+.. and ch1 exactly 1.0 higher than ch0 (see interleaved())
            assert!(
                (out[f * 2 + 1] - out[f * 2] - 1.0).abs() < 1e-6,
                "channel swap at frame {f}: {:?}",
                &out[f * 2..f * 2 + 2]
            );
        }
    }

    #[test]
    fn surround_fold_stays_inside_full_scale() {
        let mut inp = Vec::new();
        for _ in 0..4 {
            inp.extend_from_slice(&[1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
        }
        let mut out = Vec::new();
        adapt(&inp, 4, 6, 2, &mut out);
        assert_eq!(out.len(), 8);
        for &v in &out {
            assert!(v > 0.7 && v <= 1.0 + 1e-6, "folded value {v}");
        }
        let mono = vec![0.4f32; 10];
        let mut out2 = Vec::new();
        adapt(&mono, 10, 1, 2, &mut out2);
        assert_eq!(&out2[0..2], &[0.4, 0.4]);
    }

    #[test]
    fn frame_rate_math_is_exact_for_whole_seconds() {
        assert_eq!(frames_at(44100, 44100, 48000), 48000);
        assert_eq!(frames_at(96000, 96000, 48000), 48000);
        assert_eq!(frames_at(192000, 192000, 44100), 44100);
        assert_eq!(frames_at(1000, 48000, 48000), 1000);
    }

    #[test]
    fn starts_table_tracks_the_feeder_cursor() {
        let mut v = vec![0u64];
        v.record(1, 1000);
        v.record(2, 2500);
        assert_eq!(v, vec![0, 1000, 2500]);
        v.record(0, 120);
        assert_eq!(v, vec![120]);
    }

    #[test]
    fn track_start_falls_back_to_declared_durations() {
        let st = FeedStatus::new();
        let reel = vec![
            TrackInfo {
                duration_frames: 44100,
                sample_rate: 44100,
                ..Default::default()
            },
            TrackInfo {
                duration_frames: 44100,
                sample_rate: 44100,
                ..Default::default()
            },
            TrackInfo {
                duration_frames: 100,
                sample_rate: 44100,
                ..Default::default()
            },
        ];
        assert_eq!(track_start_out(&st, &reel, 2, 48000), 96000);
        assert_eq!(track_start_out(&st, &reel, 0, 48000), 0);
    }

    #[test]
    fn a_seek_flush_discards_the_whole_ring_in_one_step() {
        let mut r = RingHandles::new(2, 64);
        let cap = r.tx.slots() / 2;
        assert_eq!(
            write_ring(&mut r.tx, &interleaved(cap, 2, 0.3), 2),
            cap,
            "the ring must be full for this to mean anything"
        );
        let mut scratch = Vec::new();
        let dropped = discard_ring(&mut r.rx, &mut scratch, 2);
        assert_eq!(
            dropped, cap as u64,
            "the flush dropped {dropped} of {cap} frames — the old barrier spread this over \
             dozens of callbacks and called the silence 'normal'"
        );
        assert_eq!(r.rx.slots(), 0, "the flush left old audio in the ring");
    }

    #[test]
    fn the_flush_gate_opens_only_on_the_callback_ack() {
        let st = FeedStatus::new();
        let mut wait = None;
        st.flush_seq.fetch_add(1, Ordering::Relaxed);
        assert!(
            flush_pending(&st, &mut wait),
            "the feeder must not write new audio before the callback has drained the old ring"
        );
        st.flushed_seq
            .store(st.flush_seq.load(Ordering::Relaxed), Ordering::Relaxed);
        assert!(
            !flush_pending(&st, &mut wait),
            "the ack must open the hand-over gate again"
        );
        assert!(wait.is_none(), "the liveness timer must be cleared on ack");
    }

    #[test]
    fn timing_histogram_separates_jitter_from_stalls() {
        let h = TimingHistogram::new();
        let samples = [
            1_000u64, 3_000, 7_000, 15_000, 30_000, 70_000, 150_000, 400_000,
        ];
        for &us in &samples {
            h.record(us);
        }
        let got = h.snapshot();
        assert_eq!(got.len(), TIME_BUCKETS);
        for (i, &n) in got.iter().enumerate() {
            assert_eq!(n, 1, "bucket {i} got {n}, want one sample");
        }
    }
}
