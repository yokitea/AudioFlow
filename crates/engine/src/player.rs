//! The player: device + stream + feeder lifecycle, and the API the UI talks to.
//!
//! One session = one output stream + one feeder thread over one reel. Transport commands go over a
//! channel so nothing on the audio path can ever be blocked by the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

use crate::device::{carries_losslessly, is_supported_output_format, DeviceInfo, Devices, Plan};
use crate::error::{EngineError, Result};
use crate::meter::{MeterBank, MeterCells};
use crate::model::{
    volume_db_clamped, DeckState, EngineConfig, Hertz, Meters, OutputReality, PipelineFacts,
    TrackInfo, Transport,
};
#[cfg(target_os = "android")]
use crate::model::{BitDepth, WireFormat};
use crate::pipeline::{self, Cmd, FeedStatus, Feeder, AHEAD_MS, BLOCK_FRAMES};

/// How long the exclusive stream is watched before the player commits to it: the clock gate
/// measures frames pulled against wall time over this window, and a stream that runs slow -
/// M0's "slow motion" case - shows up as a fraction of the requested rate here, never as a
/// number near it.
#[cfg(target_os = "android")]
const EXCLUSIVE_CLOCK_GATE_MS: u64 = 300;

/// One output stream the player drives: the shared cpal stream every platform builds, or - on
/// Windows - the exclusive WASAPI stream the EXCL button asks for, or - on Android - the direct
/// AAudio stream the M1 probe proved the device grants. The player only ever starts and stops
/// a stream, so all shapes answer the same two questions.
pub(crate) enum Stream {
    Shared(cpal::Stream),
    /// Windows only: WASAPI exclusive mode. Holding one of these *is* holding exclusive access.
    #[cfg(windows)]
    Exclusive(crate::wasapi::ExclusiveStream),
    /// Android only: AAudio holding EXCLUSIVE + LOW_LATENCY (MMAP). Same bargain as the
    /// Windows variant - holding it *is* holding the device - but the grant was proven by
    /// readback and a real-clock measurement before the player ever took it.
    #[cfg(target_os = "android")]
    AaudioExclusive(crate::aaudio::AaudioStream),
}

impl Stream {
    fn play(&self) -> std::result::Result<(), String> {
        match self {
            Stream::Shared(s) => s.play().map_err(|e| e.to_string()),
            #[cfg(windows)]
            Stream::Exclusive(s) => s.play(),
            #[cfg(target_os = "android")]
            Stream::AaudioExclusive(s) => s.play(),
        }
    }

    fn pause(&self) {
        match self {
            Stream::Shared(s) => {
                let _ = s.pause();
            }
            #[cfg(windows)]
            Stream::Exclusive(s) => s.pause(),
            #[cfg(target_os = "android")]
            Stream::AaudioExclusive(s) => s.pause(),
        }
    }

    /// Exclusive access to the device is actually held right now. Windows only: every caller
    /// already sits behind `#[cfg(windows)]`, and on other platforms there is no exclusive
    /// variant to hold.
    #[cfg(windows)]
    fn is_exclusive(&self) -> bool {
        matches!(self, Stream::Exclusive(_))
    }
}

pub struct Player {
    devices: Devices,
    device_id: String,
    reel: Vec<TrackInfo>,
    config: EngineConfig,
    status: Option<Arc<FeedStatus>>,
    cells: Option<Arc<MeterCells>>,
    tx: Option<Sender<Cmd>>,
    feeder: Option<JoinHandle<()>>,
    stream: Option<Stream>,
    /// Whether the device stream is started right now, so a duplicate PLAY does not call `play()`
    /// on an already-running stream.
    stream_running: bool,
    /// A stopped deck stopped again — the rewind. The counter is at the top of the reel and the
    /// next PLAY starts the album over; a plain STOP instead freezes the tape where it is.
    rewound: bool,
    /// Set by the stream's own error callback when the device reports something worse than an
    /// xrun (e.g. device disconnected).
    stream_fault: Arc<AtomicBool>,
    plan: Option<Plan>,
    /// Exclusive (hog) access held for the current stream on macOS. Dropped after the stream so
    /// the device is only given back once our AudioUnit is gone.
    #[cfg(target_os = "macos")]
    hog: Option<crate::coreaudio::Hog>,
    /// Why exclusive access was requested but refused, if it was. Playback continues in shared
    /// mode; the deck shows this instead of pretending the device is exclusive.
    exclusive_error: Option<String>,
    /// The rate the output device's own clock reported after the stream was opened, 0 when unknown.
    /// Compared against the feed rate on the deck, because when these disagree the pitch is wrong
    /// no matter how clean everything upstream is.
    device_clock: Hertz,
    /// What the Android device actually granted for the current stream, once the exclusive path
    /// has been verified: the readback the player committed to. `None` on every other platform,
    /// and on Android when the device refused the exclusive path and the deck plays shared.
    output_reality: Option<OutputReality>,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    pub fn new() -> Player {
        let devices = Devices::scan().unwrap_or_else(|e| {
            log::warn!("device scan failed: {e}");
            Devices::empty()
        });
        let device_id = devices
            .list
            .iter()
            .find(|d| d.is_default)
            .or_else(|| devices.list.first())
            .map(|d| d.id.clone())
            .unwrap_or_default();
        Player {
            devices,
            device_id,
            reel: Vec::new(),
            config: EngineConfig::default(),
            status: None,
            cells: None,
            tx: None,
            feeder: None,
            stream: None,
            stream_running: false,
            rewound: false,
            stream_fault: Arc::new(AtomicBool::new(false)),
            plan: None,
            #[cfg(target_os = "macos")]
            hog: None,
            exclusive_error: None,
            device_clock: 0,
            output_reality: None,
        }
    }

    pub fn devices(&self) -> &[DeviceInfo] {
        &self.devices.list
    }

    pub fn rescan_devices(&mut self) {
        self.devices = Devices::scan().unwrap_or_else(|_| Devices::empty());
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    pub fn config(&self) -> EngineConfig {
        self.config
    }

    pub fn reel(&self) -> &[TrackInfo] {
        &self.reel
    }

    pub fn error(&self) -> Option<String> {
        self.status.as_ref().and_then(|s| s.error.lock().clone())
    }

    fn send(&self, c: Cmd) -> Result<()> {
        match self.tx.as_ref() {
            Some(tx) => tx
                .send(c)
                .map_err(|e| EngineError::Stream(format!("cmd: {e}"))),
            None => Err(EngineError::NotPlaying),
        }
    }

    /// Prepare a reel (an album, or any ordered list of files) for continuous playback. The
    /// session is not started until [`Player::play`].
    pub fn load_reel(&mut self, reel: &[TrackInfo]) -> Result<()> {
        if reel.is_empty() {
            return Err(EngineError::Empty);
        }
        self.shutdown();
        self.exclusive_error = None;
        self.reel = reel.to_vec();
        self.rewound = false;

        let (rate, ch) = pipeline::reel_geometry(reel, None);
        let mut plan = self
            .devices
            .plan(&self.device_id, rate, ch, reel[0].bit_depth)?;

        // The planned rate is a request, not a fact. CoreAudio can leave the hardware on its own
        // clock — another process holding the device, a Bluetooth route locked at 44.1 kHz, a
        // display-audio path that advertises 96 kHz and never runs there — and then the callback is
        // driven at a rate the ring was not built for. Data meant for 96 kHz played by a 44.1 kHz
        // clock is not a small accuracy loss: the pitch rises by the ratio and music stops sounding
        // like music. So the stream is opened, the device's real clock is read back, and if it
        // disagrees the whole pipeline is rebuilt around the clock the hardware actually uses.
        for attempt in 0..2u32 {
            let built = match self.build_for(reel, rate, ch, &mut plan) {
                Ok(b) => b,
                Err(e) => {
                    return Err(e);
                }
            };
            self.plan = Some(plan.clone());
            self.status = Some(built.status.clone());
            self.cells = Some(built.cells.clone());
            self.tx = Some(built.tx.clone());
            self.feeder = Some(built.feeder);
            self.stream = Some(built.stream);
            #[cfg(target_os = "macos")]
            {
                self.hog = built.hog;
            }
            self.exclusive_error = built.exclusive_error;
            self.output_reality = built.output_reality;
            if self.exclusive_error.is_some() {
                // Stop asking on every load: the button is off, the error says why, and a
                // retry is one click away.
                self.config.exclusive = false;
            }
            // `build_for` leaves the stream started, so PLAY must not ask the device to start it
            // again.
            self.stream_running = true;
            self.stream_fault.store(false, Ordering::Relaxed);

            // An exclusive stream has no audio engine whose mix format could disagree with it:
            // it runs at exactly the rate it was opened at. Reading the shared clock back here
            // would "correct" the plan to a rate the DAC never sees and rebuild the deck with a
            // resampler back in the path - the opposite of what EXCL was asked for.
            #[cfg(windows)]
            let exclusive_now = self.stream.as_ref().is_some_and(Stream::is_exclusive);
            #[cfg(all(not(windows), target_os = "android"))]
            let exclusive_now = self.output_reality.as_ref().is_some_and(|r| r.accepted);
            #[cfg(all(not(windows), not(target_os = "android")))]
            let exclusive_now = false;
            let actual = if exclusive_now {
                None
            } else {
                self.devices.current_rate(&plan.device_id)
            };
            self.device_clock = actual.unwrap_or(plan.rate);
            if attempt == 0 && actual == Some(plan.rate) || actual.is_none() {
                return Ok(());
            }
            if attempt == 0 {
                if let Some(clock) = actual {
                    if clock == plan.rate {
                        return Ok(());
                    }
                    log::warn!(
                        "{} reports {} Hz but its clock runs at {} Hz; rebuilding the pipeline at {} Hz",
                        plan.device_name,
                        plan.rate,
                        clock,
                        clock
                    );
                    self.shutdown();
                    plan = self.devices.plan_pinned(
                        &plan.device_id,
                        clock,
                        rate,
                        ch,
                        reel[0].bit_depth,
                    )?;
                    continue;
                }
                return Ok(());
            }
            log::error!(
                "{} still reports a {} Hz clock after replanning; audio will play at the wrong pitch",
                plan.device_name,
                plan.rate
            );
            return Ok(());
        }
        Ok(())
    }

    /// Assemble ring + feeder + output stream for one plan. Kept whole because the plan can change
    /// underneath a retry and every piece has to agree with it.
    fn build_for(
        &self,
        reel: &[TrackInfo],
        src_rate: u32,
        src_channels: u16,
        plan: &mut Plan,
    ) -> Result<PipelineParts> {
        let dch = plan.channels as usize;
        let status = FeedStatus::new();
        status.set_volume_db(self.config.volume_db);
        status.device_rate.store(plan.rate, Ordering::Relaxed);
        status
            .channels
            .store(plan.channels as u32, Ordering::Relaxed);
        {
            let mut st = status.starts.lock();
            st.clear();
            let mut acc = 0u64;
            for t in reel {
                st.push(acc);
                acc += pipeline::frames_at(t.duration_frames, t.sample_rate.max(1), plan.rate);
            }
        }

        // Exclusive access is taken before the stream is opened: once cpal builds the AudioUnit
        // it has already negotiated the device, and a hog request afterwards races with whatever
        // else is playing. Doing it here also keeps the error path free of threads to clean up.
        #[cfg(target_os = "macos")]
        let (hog, exclusive_error) = if self.config.exclusive {
            match crate::coreaudio::Hog::acquire(&plan.device_id) {
                Ok(h) => (Some(h), None),
                Err(e) => {
                    // The listener asked for exclusive and the device said no (usually
                    // another app holds it). Losing playback over a device mode would be
                    // worse than playing shared and saying so.
                    log::warn!("exclusive access refused ({e}); continuing in shared mode");
                    (None, Some(e))
                }
            }
        } else {
            (None, None)
        };
        // On Windows the refusal comes from `wasapi::prepare` below, so this binding has to be
        // writable; on Android the exclusive probe's refusal lands here too. Every other
        // non-macOS platform has no exclusive mode to refuse at all.
        #[cfg(windows)]
        let mut exclusive_error: Option<String> = None;
        #[cfg(all(not(target_os = "macos"), not(windows), target_os = "android"))]
        let mut exclusive_error: Option<String> = None;
        #[cfg(all(not(target_os = "macos"), not(windows), not(target_os = "android")))]
        let exclusive_error: Option<String> = None;
        // Windows: ask the endpoint for exclusive mode while nothing of ours touches it yet.
        // Everything that can refuse - format, period, a device another process already holds -
        // refuses here, before the ring and the feeder exist; the pipeline is only handed to the
        // stream further down, after the feeder can warm it up.
        #[cfg(windows)]
        let prepared = if self.config.exclusive {
            match crate::wasapi::prepare(plan) {
                Ok(p) => Some(p),
                Err(e) => {
                    // The listener asked for exclusive and the device said no (usually another
                    // player holds it). Losing playback over a device mode would be worse than
                    // playing shared and saying so - the same bargain the macOS hog makes.
                    log::warn!("exclusive access refused ({e}); continuing in shared mode");
                    exclusive_error = Some(e);
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(windows))]
        let prepared: Option<()> = None;

        // The readback the Android exclusive path committed to, or `None` everywhere else -
        // including Android when the device refused the probe and the deck plays shared.
        #[cfg(target_os = "android")]
        let mut output_reality: Option<OutputReality> = None;
        #[cfg(not(target_os = "android"))]
        let output_reality: Option<OutputReality> = None;

        // Android M1: the exclusive MMAP path, when the plan's probe granted it at the source
        // rate. It gets its own ring and feeder, so a refusal costs nothing: the pipeline is
        // torn down, the plan is re-planned pinned to the device's own clock, and the shared
        // path below builds a fresh one - exactly the pipeline Android has always had. The
        // grant is verified twice before commit: the readback at open, and the real clock over
        // a short window (M0's "slow motion" case shows up as a fraction of the rate here).
        #[cfg(target_os = "android")]
        if plan.exclusive {
            let wire = match plan.bits {
                BitDepth::S16 => WireFormat::Int16,
                _ => WireFormat::Float,
            };
            let cap_frames =
                (plan.rate as u64 * AHEAD_MS / 1000 + BLOCK_FRAMES as u64 * 2) as usize;
            let ring = pipeline::RingHandles::new(dch, cap_frames);
            let pipeline::RingHandles {
                tx: ring_tx,
                rx: ring_rx,
                capacity_samples,
            } = ring;
            let (tx, rx) = channel::<Cmd>();
            let feeder = Feeder {
                reel: reel.to_vec(),
                status: status.clone(),
                producer: ring_tx,
                ring_capacity_samples: capacity_samples,
                rx,
                config: self.config,
                device_rate: plan.rate,
                device_channels: plan.channels,
            };
            let fs = status.clone();
            let handle = std::thread::Builder::new()
                .name("audioflow-feeder".into())
                .spawn(move || pipeline::run(feeder))
                .map_err(|e| EngineError::Stream(format!("feeder thread: {e}")))?;
            let cells = Arc::new(MeterCells::new());
            let mut bank = MeterBank::new(dch, plan.rate);
            bank.cells = cells.clone();

            let attempt = (|| -> std::result::Result<(Stream, OutputReality), String> {
                let mut st = crate::aaudio::AaudioStream::open(
                    plan.rate,
                    plan.channels,
                    wire,
                    ring_rx,
                    bank,
                    fs.clone(),
                )?;
                st.start()?;
                let hz = st.measured_hz(std::time::Duration::from_millis(EXCLUSIVE_CLOCK_GATE_MS));
                let mut reality = st.reality();
                if hz < 0.9 * plan.rate as f64 {
                    return Err(format!(
                        "slow motion: device pulled {hz:.0} Hz at a {} Hz stream",
                        plan.rate
                    ));
                }
                if !reality.grants_exclusive(plan.rate, plan.channels, wire) {
                    return Err(format!("readback changed under us: {:?}", reality.sharing));
                }
                reality.accepted = true;
                Ok((Stream::AaudioExclusive(st), reality))
            })();
            match attempt {
                Ok((stream, reality)) => {
                    output_reality = Some(reality);
                    // The same facts as the shared path below: the exclusive plan is verified,
                    // so the lamp judges it the same way - what reaches the DAC, not what was
                    // asked for.
                    {
                        let mut f = status.facts.lock();
                        f.source_rate = src_rate;
                        f.device_rate = plan.rate;
                        f.source_bits = reel[0].bit_depth;
                        f.dsd = reel[0].is_dsd();
                        f.channel_adapted = plan.channels != src_channels;
                        f.gain_applied = self.config.trim_db.abs() > 1e-6;
                        f.volume_applied = self.config.volume_db.abs() > 1e-6;
                        f.resampled = plan.needs_resample;
                        f.bit_perfect = !plan.needs_resample
                            && !f.channel_adapted
                            && !f.gain_applied
                            && !f.volume_applied
                            && carries_losslessly(plan, reel[0].bit_depth);
                    }
                    return Ok(PipelineParts {
                        stream,
                        feeder: handle,
                        tx,
                        status,
                        cells,
                        exclusive_error: None,
                        output_reality,
                    });
                }
                Err(why) => {
                    log::warn!(
                        "exclusive AAudio refused ({why}); replanning pinned and continuing shared"
                    );
                    exclusive_error = Some(why);
                    status.set_transport(Transport::Stopped);
                    let _ = tx.send(Cmd::Quit);
                    // Bounded wait, same bargain as `shutdown`: the feeder is normally out
                    // within milliseconds, and the ring it held is freed when it exits.
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(1500);
                    while !handle.is_finished() && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    if handle.is_finished() {
                        let _ = handle.join();
                    }
                    // Pin to the clock the device actually runs, never to what it advertises -
                    // the same correction `load_reel` makes on every platform.
                    let clock = self.devices.current_rate(&plan.device_id).unwrap_or(48_000);
                    *plan = self.devices.plan_pinned(
                        &plan.device_id,
                        clock,
                        src_rate,
                        src_channels,
                        plan.bits,
                    )?;
                }
            }
        }

        // The ring has to hold the whole read-ahead, not just one device buffer. Hand-over and
        // file IO live on the same feeder thread: a 600 ms read stops hand-over for 600 ms, and a
        // 250 ms ring runs dry in the middle of it — the twelve seconds decoded into RAM sat in
        // a separate Vec that the callback could not reach. Sizing the ring to AHEAD_MS puts the
        // reserve where the DAC can actually take it, so a stalled disc costs nothing audible.
        let cap_frames = (plan.rate as u64 * AHEAD_MS / 1000 + BLOCK_FRAMES as u64 * 2) as usize;
        let ring = pipeline::RingHandles::new(dch, cap_frames);
        let pipeline::RingHandles {
            tx: ring_tx,
            rx: ring_rx,
            capacity_samples,
        } = ring;
        let (tx, rx) = channel::<Cmd>();

        let feeder = Feeder {
            reel: reel.to_vec(),
            status: status.clone(),
            producer: ring_tx,
            ring_capacity_samples: capacity_samples,
            rx,
            config: self.config,
            device_rate: plan.rate,
            device_channels: plan.channels,
        };
        let fs = status.clone();
        let handle = std::thread::Builder::new()
            .name("audioflow-feeder".into())
            .spawn(move || pipeline::run(feeder))
            .map_err(|e| EngineError::Stream(format!("feeder thread: {e}")))?;

        let cells = Arc::new(MeterCells::new());
        let mut bank = MeterBank::new(dch, plan.rate);
        bank.cells = cells.clone();

        // The stream itself: exclusive when it was asked for and nothing refused, shared
        // otherwise. Whatever wins, the facts below are computed from *this* stream - an
        // exclusive session may have negotiated a narrower container than the shared plan asked
        // for (16-bit where the plan said 32), and the lamp must judge what really reaches the
        // DAC, not what was requested.
        let built = match prepared {
            #[cfg(windows)]
            Some(p) => {
                let negotiated = p.format();
                match p.start(ring_rx, fs, bank, self.stream_fault.clone()) {
                    Ok(s) => {
                        plan.sample_format = negotiated;
                        Ok(Stream::Exclusive(s))
                    }
                    // `prepare` already refused everything the endpoint can refuse, so a failure
                    // here is our own (a thread that would not spawn), not the device's.
                    Err(e) => Err(EngineError::Stream(format!("wasapi exclusive stream: {e}"))),
                }
            }
            _ => build_stream(
                &self.devices,
                &self.device_id,
                plan,
                ring_rx,
                fs,
                bank,
                self.stream_fault.clone(),
            ),
        };
        let stream = match built {
            Ok(st) => st,
            Err(e) => {
                status.set_transport(Transport::Stopped);
                let _ = tx.send(Cmd::Quit);
                let _ = handle.join();
                // A hogged device usually refuses the shared stream too (OSStatus 35): name
                // both facts instead of surfacing a bare CoreAudio code.
                return Err(match exclusive_error {
                    Some(x) => EngineError::Device(format!(
                        "exclusive access refused ({x}); shared playback also failed: {e}"
                    )),
                    None => e,
                });
            }
        };

        // The facts follow the stream, not the plan: `carries_losslessly` reads
        // `plan.sample_format`, which an exclusive session may have narrowed above. Computed
        // after the stream exists so the lamp and the log describe the same audio path.
        {
            let mut f = status.facts.lock();
            f.source_rate = src_rate;
            f.device_rate = plan.rate;
            f.source_bits = reel[0].bit_depth;
            f.dsd = reel[0].is_dsd();
            f.channel_adapted = plan.channels != src_channels;
            f.gain_applied = self.config.trim_db.abs() > 1e-6;
            f.volume_applied = self.config.volume_db.abs() > 1e-6;
            f.resampled = plan.needs_resample;
            // An armed but idle guard does not touch a single sample. Using `is_passive()` here
            // (which requires the guard to be *disabled*) disagreed with refresh_facts after the
            // first seek and made the lamp flicker on and off for the very same audio.
            f.bit_perfect = !plan.needs_resample
                && !f.channel_adapted
                && !f.gain_applied
                && !f.volume_applied
                && carries_losslessly(plan, reel[0].bit_depth);
        }
        // `BufferSize::Fixed` is a request; read back what CoreAudio actually runs so the log can
        // be trusted instead of repeating the number we asked for.
        #[cfg(target_os = "macos")]
        if let Some(n) = crate::coreaudio::buffer_frames(&plan.device_id) {
            log::info!("{} device period: {} frames", plan.device_name, n);
        }
        Ok(PipelineParts {
            stream,
            feeder: handle,
            tx,
            status,
            cells,
            #[cfg(target_os = "macos")]
            hog,
            exclusive_error,
            output_reality,
        })
    }

    /// Rebuild the pipeline at `(track, frame)` when the underlying device stream has died.
    fn rebuild_at(&mut self, track: usize, frame: u64) -> Result<()> {
        let reel = self.reel.clone();
        self.rescan_devices();
        self.load_reel(&reel)?;
        self.seek_track(track, frame)
    }

    /// Rebuild a stream that died behind our back (e.g. when an output device disconnects or the
    /// system route changes during playback).
    pub fn recover_if_faulted(&mut self) {
        if !self.stream_fault.load(Ordering::Relaxed) {
            return;
        }
        let playing = self
            .status
            .as_ref()
            .is_some_and(|s| s.transport() == Transport::Playing);
        if !playing || self.reel.is_empty() {
            return;
        }
        self.stream_fault.store(false, Ordering::Relaxed);
        let (track, frame) = self.current_position();
        if let Err(e) = self.rebuild_at(track, frame) {
            log::warn!("could not rebuild stream after device route change: {e}; pausing");
            let _ = self.pause();
        }
    }

    /// Start the device stream, unless it is already started. When the stream has reported a
    /// fault it is not running however it was left in our hands, so force a rebuild by returning
    /// an error or restarting via the device.
    fn start_stream(&mut self) -> Result<()> {
        if self.stream_fault.load(Ordering::Relaxed) {
            return Err(EngineError::Device("stream disconnected".into()));
        }
        if self.stream_running {
            return Ok(());
        }
        let Some(s) = self.stream.as_ref() else {
            return Ok(());
        };
        match s.play() {
            Ok(()) => {
                self.stream_fault.store(false, Ordering::Relaxed);
                self.stream_running = true;
                // The callback clock must not span the pause that just ended: the device was not
                // pulling then, so the gap is not lateness. Consumed on the next callback.
                if let Some(st) = self.status.as_ref() {
                    st.late_reset.store(true, Ordering::Relaxed);
                }
                Ok(())
            }
            Err(e) => {
                self.stream_running = false;
                Err(EngineError::Device(format!("play: {e}")))
            }
        }
    }

    /// Pause the device stream when it is running. Pausing a paused stream is the same illegal
    /// state transition as starting a started one, just one whose error nobody wants to see.
    fn pause_stream(&mut self) {
        if !self.stream_running {
            return;
        }
        if let Some(s) = self.stream.as_ref() {
            s.pause();
        }
        self.stream_running = false;
    }

    pub fn play(&mut self) -> Result<()> {
        if self.status.is_none() {
            let reel = self.reel.clone();
            if reel.is_empty() {
                return Err(EngineError::Empty);
            }
            self.load_reel(&reel)?;
        }
        // PLAY at the end of the reel starts the album again; PLAY on a stopped deck picks the
        // tape up where STOP left it (the ring still holds the next frames), and PLAY on a paused
        // deck resumes. Only a deck stopped twice — the rewind — or a tape sitting at the very top
        // starts over. Remembered before the transport moves, so a pipeline that has to be
        // rebuilt comes back at the right spot.
        let restart = play_restarts(
            self.status
                .as_ref()
                .map(|s| (s.transport(), s.pos.load(Ordering::Relaxed))),
            self.rewound,
        );
        if let Some(st) = self.status.as_ref() {
            // The consumer may run before the feeder has seen the seek below, and at the end of the
            // tape the ring is already empty: without this, that first callback is counted as a
            // dropout even though we are only restarting the stream.
            if st.transport() != Transport::Playing {
                st.rewarm.store(true, Ordering::Relaxed);
            }
            match st.transport() {
                Transport::Stopped | Transport::Eof if restart => {
                    self.send(Cmd::Seek { track: 0, frame: 0 })?;
                }
                // Frozen mid-tape: no seek, no flush. The ring holds the very next frames after the
                // counter, so the deck continues without a gap.
                Transport::Stopped => {}
                Transport::Paused => {
                    self.send(Cmd::Resume).ok();
                }
                _ => {}
            }
            st.set_transport(Transport::Playing);
        }
        self.rewound = false;
        match self.start_stream() {
            Ok(()) => Ok(()),
            Err(first) => {
                // The stream can die behind our back when a device disconnects or the route changes,
                // so rebuild the pipeline at the same spot on the tape and try once more before
                // blaming the listener for a device error.
                let (track, frame) = if restart {
                    (0, 0)
                } else {
                    self.current_position()
                };
                match self.rebuild_at(track, frame) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        log::warn!("deck still will not play after rebuilding the pipeline: {e}");
                        Err(first)
                    }
                }
            }
        }
    }

    pub fn pause(&mut self) -> Result<()> {
        if let Some(st) = self.status.as_ref() {
            if st.transport() == Transport::Playing {
                st.set_transport(Transport::Paused);
                self.send(Cmd::Pause).ok();
            }
        }
        self.pause_stream();
        Ok(())
    }

    /// STOP freezes the tape where it is — the ring still holds the next frames, so PLAY picks it
    /// up again instead of starting the album over. STOP on a stopped deck is the rewind: the
    /// counter goes back to the top and the next PLAY opens track 1. The rewind is counter + flag
    /// only; the seek itself travels with that PLAY, because a paused stream cannot acknowledge
    /// the flush and the feeder would sit on it.
    pub fn stop(&mut self) -> Result<()> {
        if let Some(st) = self.status.as_ref() {
            // A finished tape has nothing left to continue, so stopping it rewinds like a take
            // whose reel has run out.
            if st.transport() == Transport::Stopped || st.transport() == Transport::Eof {
                self.rewound = true;
                st.pos.store(0, Ordering::Relaxed);
            }
            st.set_transport(Transport::Stopped);
            st.reset_meters();
        }
        self.pause_stream();
        // No seek back to the top here. The device is paused, so nothing is consumed, and asking
        // the feeder to re-open track 0 made STOP cost a file open on the very same disc that
        // stalls for half a second — while a reload waiting to join that thread sat behind it.
        // PLAY sends the seek itself once the deck is asked for sound again.
        Ok(())
    }

    pub fn seek_track(&mut self, track: usize, frame: u64) -> Result<()> {
        if self.status.is_none() {
            let reel = self.reel.clone();
            if reel.is_empty() {
                return Err(EngineError::Empty);
            }
            self.load_reel(&reel)?;
        }
        let track = track.min(self.reel.len().saturating_sub(1));
        self.rewound = false;
        self.send(Cmd::Seek { track, frame })?;
        // The transport moves here, in the player, not in the feeder: one owner, and STOP can no
        // longer be undone by the seek it used to send.
        if let Some(st) = self.status.as_ref() {
            st.set_transport(Transport::Playing);
        }
        match self.start_stream() {
            Ok(()) => Ok(()),
            Err(first) => self.rebuild_at(track, frame).map_err(|e| {
                log::warn!("deck still will not seek after rebuilding the pipeline: {e}");
                first
            }),
        }
    }

    /// Jump to an album-global output-frame position.
    pub fn seek_album(&mut self, out_frames: u64) -> Result<()> {
        let st = self.status.as_ref().ok_or(EngineError::NotPlaying)?;
        let rate = st.device_rate.load(Ordering::Relaxed).max(1);
        let starts = st.starts.lock().clone();
        let mut ix = 0usize;
        for (i, &s) in starts.iter().enumerate() {
            if out_frames >= s {
                ix = i;
            }
        }
        let base = starts.get(ix).copied().unwrap_or(0);
        let local = out_frames.saturating_sub(base);
        let src_rate = self
            .reel
            .get(ix)
            .map(|t| t.sample_rate.max(1))
            .unwrap_or(rate);
        let frame = pipeline::frames_at(local, rate, src_rate);
        drop(starts);
        self.seek_track(ix, frame)
    }

    /// Advance to the first frame of the next track, clamped at the end of the reel.
    ///
    /// Named `next_track` rather than `next` so it cannot be mistaken for `Iterator::next` at the
    /// call site — the shell's `Req::Next` maps here, and the reader should not have to wonder.
    pub fn next_track(&mut self) -> Result<()> {
        let cur = self
            .status
            .as_ref()
            .map(|s| self.audible_track(s).0)
            .unwrap_or(0);
        self.seek_track((cur + 1).min(self.reel.len().saturating_sub(1)), 0)
    }

    /// The track the listener is hearing, and where it starts in the album.
    ///
    /// Deliberately not the feeder's track cursor: the feeder sets that when it *reaches* a
    /// boundary, and with a read-ahead it reaches the next track seconds before the DAC does.
    /// Reading it as "now playing" would relabel the deck twelve seconds early and make NEXT skip
    /// a track that had not started yet. Position is what is actually audible, so the starts table
    /// answers the question.
    fn audible_track(&self, st: &FeedStatus) -> (usize, u64) {
        let pos = st.pos.load(Ordering::Relaxed);
        let starts = st.starts.lock().clone();
        let mut ix = 0usize;
        for (i, &s) in starts.iter().enumerate() {
            if pos >= s {
                ix = i;
            }
        }
        let ix = ix.min(self.reel.len().saturating_sub(1));
        (ix, starts.get(ix).copied().unwrap_or(0))
    }

    /// Tape-deck behaviour: restart the current track, and only step back if it was already
    /// near its own start.
    /// Restart the current track, or step back one, the way a transport button does.
    pub fn prev_track(&mut self) -> Result<()> {
        let (cur, near_start) = match self.status.as_ref() {
            Some(st) => {
                let (cur, base) = self.audible_track(st);
                let pos = st.pos.load(Ordering::Relaxed);
                let rate = st.device_rate.load(Ordering::Relaxed).max(1) as f64;
                (cur, (pos.saturating_sub(base)) as f64 / rate < 3.0)
            }
            None => (0, true),
        };
        let target = if near_start && cur > 0 { cur - 1 } else { cur };
        self.seek_track(target, 0)
    }

    pub fn play_from(&mut self, track: usize, frame: u64) -> Result<()> {
        // The very same move `seek_track` makes: seek, transport to Playing, device started.
        self.seek_track(track, frame)
    }

    /// Set the listening volume in dB. Attenuation only: 0 dB is the loudest the deck will play,
    /// and the guard's ceiling stays a promise about what reaches the DAC.
    pub fn set_volume(&mut self, db: f32) -> Result<()> {
        let db = volume_db_clamped(db);
        if (db - self.config.volume_db).abs() < 1e-4 {
            return Ok(());
        }
        self.config.volume_db = db;
        // The gain lives in the callback as a single atomic. A knob move is heard on the very next
        // period: no flush, no seek, no decoder restart, and the transport is never touched.
        if let Some(st) = self.status.as_ref() {
            st.set_volume_db(db);
        }
        self.send(Cmd::Config(self.config)).ok();
        Ok(())
    }

    pub fn set_config(&mut self, cfg: EngineConfig) -> Result<()> {
        // A hand-edited preference file must not turn the knob into a boost: the engine enforces the
        // attenuation-only rule at every door, not just the one the UI happens to use.
        let cfg = cfg.sanitize();
        let buffer_changed = cfg.buffer_ms != self.config.buffer_ms;
        // `exclusive` is a device mode only macOS (hog) and Windows (WASAPI) implement;
        // elsewhere it is inert, so it must not cost a stream rebuild.
        #[cfg(any(target_os = "macos", windows))]
        let exclusive_changed = cfg.exclusive != self.config.exclusive;
        #[cfg(not(any(target_os = "macos", windows)))]
        let exclusive_changed = false;
        self.config = cfg;
        if let Some(st) = self.status.as_ref() {
            st.set_volume_db(cfg.volume_db);
        }
        self.send(Cmd::Config(cfg)).ok();
        if buffer_changed || exclusive_changed {
            let (track, frame) = self.current_position();
            let reel = self.reel.clone();
            if !reel.is_empty() {
                let result = self
                    .load_reel(&reel)
                    .and_then(|_| self.seek_track(track, frame));
                result?;
                // A refused exclusive mode does not fail the load (playback continues in
                // shared mode) but the button's promise should still tell the UI why it did
                // not happen.
                #[cfg(any(target_os = "macos", windows))]
                if exclusive_changed {
                    if let Some(e) = self.exclusive_error.clone() {
                        return Err(EngineError::Device(e));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn current_position(&self) -> (usize, u64) {
        let Some(st) = self.status.as_ref() else {
            return (0, 0);
        };
        let (track, base) = self.audible_track(st);
        let pos = st.pos.load(Ordering::Relaxed);
        let dev = st.device_rate.load(Ordering::Relaxed).max(1);
        let src = self
            .reel
            .get(track)
            .map(|t| t.sample_rate.max(1))
            .unwrap_or(dev);
        (
            track,
            pipeline::frames_at(pos.saturating_sub(base), dev, src),
        )
    }

    /// Facts as the listener sees them right now. `refresh_facts` runs on config/seek/track
    /// changes, but the limiter can engage inside an audio callback in between, so fold the live
    /// flag in here instead of letting the snapshot claim "bit perfect" during gain reduction.
    fn live_facts(&self, st: &Arc<FeedStatus>) -> PipelineFacts {
        let engaged = st.limiter_engaged.load(Ordering::Relaxed);
        let mut f = *st.facts.lock();
        f.limiter_engaged |= engaged;
        if engaged {
            f.bit_perfect = false;
        }
        f
    }

    /// Everything the deck needs to draw one frame.
    pub fn deck_state(&self) -> DeckState {
        let duration_secs = self.reel.iter().map(|t| t.duration_secs).sum();
        // What the device layer actually holds, not what the listener asked for: a busy device
        // refuses hog mode (macOS) or exclusive mode (Windows) and the button must not claim
        // otherwise. On Windows the stream variant itself is the proof.
        #[cfg(target_os = "macos")]
        let exclusive = self.hog.is_some();
        #[cfg(windows)]
        let exclusive = self.stream.as_ref().is_some_and(Stream::is_exclusive);
        #[cfg(target_os = "android")]
        let exclusive = self.output_reality.as_ref().is_some_and(|r| r.accepted);
        #[cfg(all(not(target_os = "macos"), not(windows), not(target_os = "android")))]
        let exclusive = false;
        let Some(st) = self.status.as_ref() else {
            return DeckState {
                transport: Transport::Stopped,
                duration_secs,
                device_rate: self.plan.as_ref().map(|p| p.rate).unwrap_or(44100),
                device_clock_hz: self.device_clock,
                exclusive,
                exclusive_error: self.exclusive_error.clone(),
                output: self.output_reality.clone(),
                ..Default::default()
            };
        };
        let dev = st.device_rate.load(Ordering::Relaxed).max(1);
        let pos = st.pos.load(Ordering::Relaxed);
        let (track, base) = self.audible_track(st);
        let src = self
            .reel
            .get(track)
            .map(|t| t.sample_rate.max(1))
            .unwrap_or(dev);
        let track_frame = pipeline::frames_at(pos.saturating_sub(base), dev, src);
        let album_total: u64 = self
            .reel
            .iter()
            .map(|t| pipeline::frames_at(t.duration_frames, t.sample_rate.max(1), dev))
            .sum();
        let track_total_src = self.reel.get(track).map(|t| t.duration_frames).unwrap_or(0);

        let facts = self.live_facts(st);

        DeckState {
            transport: st.transport(),
            track_index: track,
            album_position_frames: pos,
            track_position_frames: track_frame,
            device_rate: dev,
            channels: st.channels.load(Ordering::Relaxed) as u16,
            album_frames_total: album_total,
            track_frames_total: pipeline::frames_at(track_total_src, src, dev),
            elapsed_secs: pos as f64 / dev as f64,
            track_elapsed_secs: track_frame as f64 / src as f64,
            duration_secs,
            lookahead_frames: st.lookahead_frames(),
            latency_frames: st.latency_frames.load(Ordering::Relaxed) as u64,
            pipeline: facts,
            underrun_frames: st.underrun_frames.load(Ordering::Relaxed),
            device_clock_hz: self.device_clock,
            exclusive,
            exclusive_error: self.exclusive_error.clone(),
            output: self.output_reality.clone(),
            ring_fill_frames: st.ring_fill_frames.load(Ordering::Relaxed),
            cb_late: st.cb_late.load(Ordering::Relaxed),
            cb_late_max_us: st.cb_late_max_us.load(Ordering::Relaxed),
            read_slow: st.read_slow.load(Ordering::Relaxed),
            read_slow_max_us: st.read_slow_max_us.load(Ordering::Relaxed),
            cb_hist: st.cb_hist.snapshot(),
            cb_total: st.cb_total.load(Ordering::Relaxed),
            io_hist: st.io_hist.snapshot(),
        }
    }

    pub fn meters(&self) -> Meters {
        match self.cells.as_ref() {
            Some(c) => {
                let mut m = c.snapshot();
                if let Some(st) = self.status.as_ref() {
                    m.gain_reduction_db = f32::from_bits(st.limiter_red_db.load(Ordering::Relaxed));
                    m.caught_peaks = st.caught_peaks.load(Ordering::Relaxed);
                    // The cells keep the last level the callback drove them with. On a stopped
                    // deck that is a lie: the needles sit frozen while nothing is coming out.
                    // `reset_meters` only owns the limiter fields, so the silence is applied here.
                    if st.transport() == Transport::Stopped {
                        for v in [
                            &mut m.vu_l,
                            &mut m.vu_r,
                            &mut m.ppm_l,
                            &mut m.ppm_r,
                            &mut m.peak_l,
                            &mut m.peak_r,
                            &mut m.true_peak_l,
                            &mut m.true_peak_r,
                            &mut m.block_peak_l,
                            &mut m.block_peak_r,
                        ] {
                            *v = -144.0;
                        }
                        m.over = false;
                    }
                }
                m
            }
            None => Meters {
                vu_l: -144.0,
                vu_r: -144.0,
                ppm_l: -144.0,
                ppm_r: -144.0,
                peak_l: -144.0,
                peak_r: -144.0,
                true_peak_l: -144.0,
                true_peak_r: -144.0,
                block_peak_l: -144.0,
                block_peak_r: -144.0,
                gain_reduction_db: 0.0,
                over: false,
                caught_peaks: 0,
            },
        }
    }

    pub fn set_device(&mut self, id: &str) -> Result<()> {
        let was_live = self.stream.is_some();
        let (track, frame) = self.current_position();
        let reel = self.reel.clone();
        let prev = std::mem::replace(&mut self.device_id, id.to_string());
        if was_live && !reel.is_empty() {
            if let Err(e) = self.load_reel(&reel) {
                // The switch did not take: the target refused (busy, gone, unsupported). Put
                // the deck back on the device it was on and re-establish the stream there, so a
                // failed mid-play switch does not kill playback. The switch still reports the
                // failure so the UI reverts its button; the music simply keeps going on the
                // device it was already on.
                self.device_id = prev;
                if self.load_reel(&reel).is_ok() {
                    let _ = self.seek_track(track, frame);
                }
                return Err(e);
            }
            self.seek_track(track, frame)?;
        }
        Ok(())
    }

    pub fn is_bit_perfect(&self) -> bool {
        self.status
            .as_ref()
            .map(|s| self.live_facts(s).bit_perfect)
            .unwrap_or(false)
    }

    pub fn facts(&self) -> PipelineFacts {
        self.status
            .as_ref()
            .map(|s| self.live_facts(s))
            .unwrap_or_default()
    }

    /// Drop the loaded reel and go idle, without touching the device settings. Emptying the shelf
    /// uses this: a deck with nothing on it must not answer PLAY.
    pub fn unload(&mut self) {
        self.shutdown();
        self.reel.clear();
    }

    /// Stop the stream and quit the feeder thread.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Quit);
        }
        // The stream must be dropped before joining: its callback holds the ring consumers, and the
        // feeder holds the producers.
        self.stream = None;
        self.stream_running = false;
        // The granted-path readback belongs to the stream that just went away; a new load
        // asks the device again.
        self.output_reality = None;
        // Exclusive access goes back after the AudioUnit is gone, never before: another process
        // must not start using the device while our stream is still open.
        #[cfg(target_os = "macos")]
        {
            self.hog = None;
        }
        if let Some(h) = self.feeder.take() {
            // Bounded wait. The feeder is normally out within a couple of milliseconds, but it can
            // be parked in a read on a disc that just took ten seconds to answer, and this call
            // runs on the engine thread — the one the UI asks for a snapshot thirty times a
            // second. Joining without a deadline turned any slow read into a frozen deck, so a
            // thread that will not leave on time is left to finish on its own; it owns nothing the
            // next pipeline uses.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            while !h.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                log::warn!("feeder still busy 1.5 s after quit; leaving it to exit on its own");
            }
        }
        self.status = None;
        self.cells = None;
        self.plan = None;
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Everything one output plan owns: the hardware stream, the thread feeding it, the command pipe,
/// the shared status and the meter cells the needles read.
struct PipelineParts {
    stream: Stream,
    feeder: std::thread::JoinHandle<()>,
    tx: Sender<Cmd>,
    status: Arc<FeedStatus>,
    cells: Arc<MeterCells>,
    /// Exclusive access held for this stream, on macOS only. On Windows holding the
    /// `Stream::Exclusive` variant *is* the exclusive access.
    #[cfg(target_os = "macos")]
    hog: Option<crate::coreaudio::Hog>,
    /// Why exclusive access was refused when it was requested. The stream was built shared.
    exclusive_error: Option<String>,
    /// The readback the Android exclusive stream committed to. `None` everywhere else, and on
    /// Android when the deck plays through the shared cpal stream.
    output_reality: Option<OutputReality>,
}

/// Build the cpal output stream. The callback owns the ring consumers and the meter bank, so the
/// needles are driven by exactly what the DAC is handed.
fn build_stream(
    devices: &Devices,
    device_id: &str,
    plan: &Plan,
    consumers: rtrb::Consumer<f32>,
    status: Arc<FeedStatus>,
    bank: MeterBank,
    fault: Arc<AtomicBool>,
) -> Result<Stream> {
    let device = devices
        .device_by_id(device_id)
        .or_else(|| devices.default_device())
        .ok_or(EngineError::NoDevice)?;
    let ch = plan.config.channels.max(1) as usize;

    // Each match arm moves `consumers` and `bank` into exactly one closure, which is what keeps
    // the audio path free of locks and of `Option` checks inside the callback.
    macro_rules! arm_call {
        ($ty:ty) => {
            arm::<$ty>(
                &device,
                plan.config.clone(),
                consumers,
                bank,
                status.clone(),
                ch,
                fault.clone(),
            )
        };
    }
    // Planner and arming must agree on the format set; see device::is_supported_output_format.
    debug_assert!(
        is_supported_output_format(plan.sample_format),
        "{} was planned but cannot be armed",
        plan.sample_format
    );
    use cpal::SampleFormat::*;
    match plan.sample_format {
        F32 => arm_call!(f32),
        F64 => arm_call!(f64),
        I16 => arm_call!(i16),
        I32 => arm_call!(i32),
        I64 => arm_call!(i64),
        other => Err(EngineError::Stream(format!(
            "sample format {other:?} is not supported by the deck"
        ))),
    }
    .map(Stream::Shared)
}

fn arm<T>(
    device: &cpal::Device,
    cfg: cpal::StreamConfig,
    mut cons: rtrb::Consumer<f32>,
    mut bank: MeterBank,
    st: Arc<FeedStatus>,
    ch: usize,
    fault: Arc<AtomicBool>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let cb_st = st.clone();
    // Scratch space and the callback clock live in the closure, not behind a lock: the audio
    // thread only ever writes to its own buffers and to atomics.
    let mut cb_state = Callback::new();
    let cb = move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
        callback(data, ch, &mut cons, &mut cb_state, &mut bank, &cb_st);
    };
    let err = move |e: cpal::Error| {
        // An xrun is a late buffer, not a dead stream. Anything else means the device stream is
        // gone and the player must stop believing it is running.
        if e.kind() != cpal::ErrorKind::Xrun {
            fault.store(true, Ordering::Relaxed);
        }
        log::error!("output stream error: {e}");
    };
    let stream = device
        .build_output_stream::<T, _, _>(cfg, cb, err, None)
        .map_err(|e| EngineError::Stream(format!("build_output_stream: {e}")))?;
    // Let the feeder get ahead before the DAC starts pulling. Started cold, the first hardware
    // period finds an empty ring and pads it with silence: about 70 ms of nothing bolted onto the
    // front of every album, which reads as a click and as a lost downbeat on a track that begins on
    // the first sample. Bounded, so a file that will not open cannot hold the deck here.
    {
        let target = (cfg.sample_rate / 25) as u64; // 40 ms
        let mut waited = 0;
        while st.lookahead_frames() < target && waited < 200 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            waited += 1;
        }
    }
    stream
        .play()
        .map_err(|e| EngineError::Device(format!("start: {e}")))?;
    Ok(stream)
}

/// Whether PLAY starts the album over instead of picking the tape up again.
///
/// The transport and the counter say where the tape is; `rewound` marks the one gesture that
/// means "back to the top" (STOP pressed on a deck that is already stopped). Everything else
/// continues: a frozen deck still holds its next frames in the ring, a paused deck its place.
fn play_restarts(transport: Option<(Transport, u64)>, rewound: bool) -> bool {
    match transport {
        None => true,
        Some((Transport::Eof, _)) => true,
        Some((Transport::Stopped, pos)) => rewound || pos == 0,
        Some(_) => false,
    }
}

/// The audio thread's own working set: conversion buffers and the callback clock. Owned by the
/// cpal closure, so it is allocated once when the stream is built and never inside the callback.
/// `pub(crate)` for the WASAPI exclusive render thread, which runs the very same callback.
pub(crate) struct Callback {
    inter: Vec<f32>,
    scr: Vec<f32>,
    last: std::time::Instant,
    first: bool,
    /// Last flush generation this callback has acted on. Owned by the audio thread, so the
    /// handshake needs no lock and no extra atomic round trip on the normal path.
    flush_gen: u64,
    /// Transport state at the previous callback. Used to restart the lateness clock on PLAY, so a
    /// pause of five seconds is not reported as a five-second late callback.
    was_playing: bool,
    /// Real clock estimate: frames consumed over wall time. AAudio's advertised rate is a
    /// request, not a fact, so this is what tells the truth on a device that lies.
    meas_start: std::time::Instant,
    meas_frames: u64,
}

impl Callback {
    pub(crate) fn new() -> Self {
        Callback {
            inter: Vec::new(),
            scr: Vec::new(),
            last: std::time::Instant::now(),
            first: true,
            flush_gen: 0,
            was_playing: false,
            meas_start: std::time::Instant::now(),
            meas_frames: 0,
        }
    }
}

pub(crate) fn callback<T>(
    data: &mut [T],
    ch: usize,
    cons: &mut rtrb::Consumer<f32>,
    cb: &mut Callback,
    bank: &mut MeterBank,
    st: &FeedStatus,
) where
    T: SizedSample + FromSample<f32>,
{
    let need = data.len() / ch.max(1);
    // How late this callback is against its own period. Anything beyond 50 ms means the OS stopped
    // scheduling the audio thread (or the device went away and came back), which no counter inside
    // the stream can report: the frames it should have written were never written at all.
    let now = std::time::Instant::now();
    let rate = st.device_rate.load(Ordering::Relaxed).max(1) as u64;
    let expected_us = need as u64 * 1_000_000 / rate;
    let delta_us = now.duration_since(cb.last).as_micros() as u64;
    cb.last = now;
    // The stream was restarted since the last callback. The transport check below misses the
    // case where no callback ever observed the Paused state (the stream was paused first), and
    // then a two-minute pause was reported as a two-minute late callback in the deck's timing
    // strip. A restart is never lateness; drop the sample and the rate estimate around it.
    if st.late_reset.swap(false, Ordering::Relaxed) {
        cb.first = true;
        cb.meas_frames = 0;
        cb.meas_start = now;
    }
    // No callbacks arrive while the deck is paused or seeking. The first one after playback
    // resumes would otherwise be timed against a clock from before the pause and logged as a
    // multi-second "device late" stall that never happened.
    let transport = st.transport();
    if cb.was_playing != (transport == Transport::Playing) {
        cb.first = true;
        cb.was_playing = transport == Transport::Playing;
        cb.meas_frames = 0;
        cb.meas_start = now;
    }
    // What the hardware really consumes per second, as opposed to what the backend advertises.
    // A Redmi claimed 192 kHz and ran 48 kHz; if it ever claims 48 and runs 44.1, this is the line
    // that shows it instead of a vague "sounds slow".
    if transport == Transport::Playing {
        cb.meas_frames += need as u64;
        let elapsed = now.duration_since(cb.meas_start);
        if elapsed >= std::time::Duration::from_secs(2) {
            log::info!(
                "callback clock: {:.0} Hz measured, {} Hz requested",
                cb.meas_frames as f64 / elapsed.as_secs_f64(),
                rate
            );
            cb.meas_frames = 0;
            cb.meas_start = now;
        }
    }
    if cb.first {
        cb.first = false;
    } else {
        // How far past its own period this callback arrived. The 50 ms threshold never saw a
        // deck that is consistently a few milliseconds late, and that jitter is exactly what
        // becomes an audible catch-up gap. Two relaxed atomic adds on the audio path: no lock,
        // no allocation, and a distribution the UI can read at its own pace.
        let lateness_us = delta_us.saturating_sub(expected_us);
        st.cb_hist.record(lateness_us);
        st.cb_total.fetch_add(1, Ordering::Relaxed);
        if lateness_us > 50_000 {
            st.cb_late.fetch_add(1, Ordering::Relaxed);
            st.cb_late_max_us.fetch_max(lateness_us, Ordering::Relaxed);
        }
    }
    // default output is silence, so any path that stops early leaves no stale sample behind
    for v in data.iter_mut() {
        *v = T::from_sample(0.0f32);
    }
    if need == 0 {
        return;
    }
    let t = transport;
    if t == Transport::Stopped || t == Transport::Paused {
        return;
    }

    let mut consumed = st.seq_consumed.load(Ordering::Relaxed);
    let at = 0usize;

    // --- seek flush: throw the whole old ring away in one callback -------------------------
    // Draining the old position at the device's pace used to mute the deck for up to a full ring
    // (~370 ms at the default 250 ms buffer) on every seek, and the underrun counter could not
    // see any of it because the early return happened before the accounting. Discarding is not
    // playback: it is one bounded memcpy, so it belongs in a single callback.
    let gen = st.flush_seq.load(Ordering::Relaxed);
    if gen != cb.flush_gen {
        consumed += pipeline::discard_ring(cons, &mut cb.scr, ch);
        st.seq_consumed.store(consumed, Ordering::Relaxed);
        st.flushed_seq.store(gen, Ordering::Relaxed);
        cb.flush_gen = gen;
        st.rewarm.store(true, Ordering::Relaxed);
    }

    // --- normal fill -------------------------------------------------------------------------
    let frames = need - at;
    if frames == 0 {
        return;
    }
    cb.inter.clear();
    cb.inter.resize(frames * ch, 0.0);
    let (got, _) = cons.pop_partial_slice(&mut cb.inter[..frames * ch]);
    let real = got.len() / ch; // underrun tail is already silent
                               // Silence after the reel has run out is not a dropout: the feeder has nothing left to give, so
                               // counting it would report the album's own tail as "lost" seconds for as long as the deck
                               // sits at the end of the tape.
    if real < frames && st.transport() != Transport::Eof && !st.rewarm.load(Ordering::Relaxed) {
        st.underrun_frames
            .fetch_add((frames - real) as u64, Ordering::Relaxed);
    }
    if real > 0 {
        st.rewarm.store(false, Ordering::Relaxed);
    }
    st.ring_fill_frames
        .store((cons.slots() / ch.max(1)) as u32, Ordering::Relaxed);

    // Listening gain is applied here, on the exact frames leaving the deck, so a knob move is
    // audible in the next callback. The meters below therefore read what the listener hears.
    let gain = st.volume_gain();
    if gain != 1.0 {
        for v in cb.inter[..frames * ch].iter_mut() {
            *v *= gain;
        }
    }
    for f in 0..frames {
        for c in 0..ch {
            data[(at + f) * ch + c] = T::from_sample(cb.inter[f * ch + c]);
        }
    }

    // --- bookkeeping + meters on exactly what left the deck ----------------------------------
    // `seq_consumed` is a ring cursor, not a wall-clock: advancing it by the frames we *wanted*
    // made `lookahead_frames()` under-report the ring after every short read, and disagreed with
    // the consumers in the engine tests. Only frames actually popped move it.
    st.seq_consumed
        .store(consumed + real as u64, Ordering::Relaxed);
    // Only real audio moves the tape counter; an underrun stalls it, which is the honest reading.
    st.pos.fetch_add(real as u64, Ordering::Relaxed);
    let dt = frames as f32 / st.device_rate.load(Ordering::Relaxed).max(1) as f32;
    bank.process(
        &cb.inter,
        frames,
        dt,
        f32::from_bits(st.limiter_red_db.load(Ordering::Relaxed)),
        0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::RingHandles;

    /// STOP keeps the tape's place: PLAY continues from there. Only the rewind (STOP on an
    /// already stopped deck), a tape at the top, or a finished reel starts the album over.
    #[test]
    fn play_continues_a_stopped_tape_except_after_a_rewind() {
        assert!(play_restarts(None, false), "an empty deck starts the album");
        assert!(
            play_restarts(Some((Transport::Eof, 500)), false),
            "a finished reel starts over"
        );
        assert!(
            play_restarts(Some((Transport::Stopped, 0)), false),
            "a tape at the top has nothing to continue"
        );
        assert!(
            !play_restarts(Some((Transport::Stopped, 500)), false),
            "a frozen tape continues where STOP left it"
        );
        assert!(
            play_restarts(Some((Transport::Stopped, 500)), true),
            "STOP twice is the rewind"
        );
        assert!(
            !play_restarts(Some((Transport::Paused, 500)), false),
            "pause resumes, never restarts"
        );
        assert!(
            !play_restarts(Some((Transport::Playing, 0)), false),
            "PLAY on a running deck touches nothing"
        );
    }

    /// The regression the flush handshake fixes. A seek used to drain `barrier - consumed`
    /// frames at the device's pace: with a 4096-frame ring that is eight silent periods before
    /// the new position can be heard, and the underrun counter stayed at zero because the
    /// callback returned before its accounting. Discarding the whole ring in one callback must
    /// cost exactly one period instead.
    #[test]
    fn a_seek_costs_one_callback_period_not_a_whole_ring() {
        const CH: usize = 2;
        const RATE: u32 = 44_100;
        const NEED: usize = 512; // ~11.6 ms at 44.1 kHz

        let RingHandles { mut tx, mut rx, .. } = RingHandles::new(CH, 4096);
        let st = FeedStatus::new();
        st.set_transport(Transport::Playing);
        st.device_rate.store(RATE, Ordering::Relaxed);

        // Audio from before the seek fills the ring.
        let old = vec![0.5f32; NEED * 8 * CH];
        let written = pipeline::write_ring(&mut tx, &old, CH);
        assert_eq!(
            written,
            NEED * 8,
            "the ring must be full for this to mean anything"
        );
        st.seq_written.store(written as u64, Ordering::Relaxed);

        // Feeder raises the flush and waits. The callback drains the old ring in one go.
        st.flush_seq.fetch_add(1, Ordering::Relaxed);
        let mut cb = Callback::new();
        let mut bank = MeterBank::new(CH, RATE);
        let mut data = vec![0.0f32; NEED * CH];
        callback::<f32>(&mut data, CH, &mut rx, &mut cb, &mut bank, &st);

        assert_eq!(
            st.flushed_seq.load(Ordering::Relaxed),
            1,
            "the callback must acknowledge"
        );
        assert_eq!(
            st.seq_consumed.load(Ordering::Relaxed),
            written as u64,
            "every discarded frame must still advance the ring cursor"
        );
        assert!(
            data.iter().all(|&v| v == 0.0),
            "the flush callback must not emit discarded audio"
        );
        assert_eq!(
            st.underrun_frames.load(Ordering::Relaxed),
            0,
            "a deliberate seek is not a dropout"
        );

        // The feeder writes the target position into the empty ring. The very next period carries
        // it — no eight-period wait, no "lost" seconds on the deck.
        let new = vec![-0.5f32; NEED * CH];
        assert_eq!(pipeline::write_ring(&mut tx, &new, CH), NEED);
        st.seq_written.store(
            st.seq_written.load(Ordering::Relaxed) + NEED as u64,
            Ordering::Relaxed,
        );
        let mut data2 = vec![0.0f32; NEED * CH];
        callback::<f32>(&mut data2, CH, &mut rx, &mut cb, &mut bank, &st);
        assert!(
            data2.iter().all(|&v| v == -0.5),
            "music must resume on the period after the flush, got {:?}",
            &data2[..4]
        );
    }

    /// The blind spot this histogram closes: a callback 12 ms late is audible jitter, but the
    /// old `cb_late` counter only moves past 50 ms. The deck used to report a clean run while
    /// the listener heard a catch-up gap.
    #[test]
    fn callback_histogram_catches_jitter_below_the_old_threshold() {
        const CH: usize = 2;
        const RATE: u32 = 44_100;
        const NEED: usize = 512;

        let RingHandles {
            tx: _tx, mut rx, ..
        } = RingHandles::new(CH, 4096);
        let st = FeedStatus::new();
        st.set_transport(Transport::Playing);
        st.device_rate.store(RATE, Ordering::Relaxed);

        let mut cb = Callback::new();
        cb.first = false;
        cb.was_playing = true;
        let expected_us = NEED as u64 * 1_000_000 / RATE as u64;
        cb.last =
            std::time::Instant::now() - std::time::Duration::from_micros(expected_us + 12_000);
        let mut bank = MeterBank::new(CH, RATE);
        let mut data = vec![0.0f32; NEED * CH];
        callback::<f32>(&mut data, CH, &mut rx, &mut cb, &mut bank, &st);

        assert_eq!(
            st.cb_hist.snapshot()[3],
            1,
            "12 ms lateness must land in the 10-20 ms bucket"
        );
        assert_eq!(st.cb_total.load(Ordering::Relaxed), 1);
        assert_eq!(
            st.cb_late.load(Ordering::Relaxed),
            0,
            "the old threshold still cannot see this"
        );
    }

    /// The regression behind a bogus "device late ... max 81655 ms" on a deck that never
    /// dropped a sample: a paused stream produces no callbacks, and on resume the first one was
    /// timed against the clock from before the pause. A restart is not lateness.
    #[test]
    fn a_stream_restart_is_not_a_late_callback() {
        const CH: usize = 2;
        const RATE: u32 = 44_100;
        const NEED: usize = 512;

        let RingHandles {
            tx: _tx, mut rx, ..
        } = RingHandles::new(CH, 4096);
        let st = FeedStatus::new();
        st.set_transport(Transport::Playing);
        st.device_rate.store(RATE, Ordering::Relaxed);

        let mut cb = Callback::new();
        cb.first = false;
        cb.was_playing = true;
        cb.last = std::time::Instant::now() - std::time::Duration::from_secs(24);
        // start_stream() raises this when the device is resumed.
        st.late_reset.store(true, Ordering::Relaxed);

        let mut bank = MeterBank::new(CH, RATE);
        let mut data = vec![0.0f32; NEED * CH];
        callback::<f32>(&mut data, CH, &mut rx, &mut cb, &mut bank, &st);

        assert_eq!(
            st.cb_total.load(Ordering::Relaxed),
            0,
            "the gap across a pause must not be sampled at all"
        );
        assert_eq!(st.cb_late.load(Ordering::Relaxed), 0);
        assert!(st.cb_hist.snapshot().iter().all(|&b| b == 0));
        assert!(
            !st.late_reset.load(Ordering::Relaxed),
            "the callback consumes the reset request"
        );

        // Control: the same gap without a restart really is reported as a stall, so the test
        // above is not passing just because nothing is ever measured.
        cb.last = std::time::Instant::now() - std::time::Duration::from_secs(24);
        callback::<f32>(&mut data, CH, &mut rx, &mut cb, &mut bank, &st);
        assert_eq!(st.cb_late.load(Ordering::Relaxed), 1);
    }
}
