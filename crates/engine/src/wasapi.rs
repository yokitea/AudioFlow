//! WASAPI exclusive mode: the Windows counterpart of CoreAudio hog mode.
//!
//! cpal's WASAPI backend opens every stream in shared mode - `AUDCLNT_SHAREMODE_SHARED` is
//! hardcoded in its `device.rs` - so the EXCL button cannot go through it. This module talks to
//! the endpoint directly: `IAudioClient::Initialize` in exclusive mode hands the whole device to
//! this process. No shared audio engine, no session mixer, no OS format conversion sits between
//! the ring and the DAC, which is what makes "bit perfect" mean "what the file holds is what the
//! DAC gets".
//!
//! Three rules keep it honest, the same ones the macOS hog path follows:
//!
//! * **Request, read back, report.** The format is negotiated with `IsFormatSupported` in
//!   exclusive mode, never assumed. If the device refuses - busy with another player, or it
//!   cannot run the plan's rate exclusively - playback falls back to shared mode and
//!   `DeckState.exclusive_error` says why, instead of the lamp pretending.
//! * **The facts follow the stream.** When the device only accepts a narrower container
//!   exclusively (16-bit when the plan said 32), that container is what `bit_perfect` is
//!   computed from, so the deck cannot claim a 24-bit source survived a 16-bit endpoint.
//! * **The clock readback is skipped while exclusive.** A shared-mode plan is validated against
//!   the audio engine's mix format; an exclusive stream has no engine - it runs at exactly the
//!   rate it was opened at, and "correcting" the plan to the mix format would rebuild the deck
//!   with a resampler in the path.

use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::{FromSample, SampleFormat, SizedSample};
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_OK, WAIT_FAILED};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_E_BUFDURATION_PERIOD_NOT_EQUAL, AUDCLNT_E_BUFFER_SIZE_ERROR,
    AUDCLNT_E_BUFFER_TOO_LARGE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_DEVICE_IN_USE,
    AUDCLNT_E_ENDPOINT_CREATE_FAILED, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
    AUDCLNT_E_EXCLUSIVE_MODE_ONLY, AUDCLNT_E_INVALID_DEVICE_PERIOD, AUDCLNT_E_SERVICE_NOT_RUNNING,
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_NOPERSIST, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
    WAVE_FORMAT_PCM,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjectsEx};

use crate::device::{Plan, DEVICE_PERIOD_FRAMES};
use crate::meter::MeterBank;
use crate::model::Hertz;
use crate::pipeline::FeedStatus;
use crate::player::{callback, Callback};

/// COM must be initialised on every thread that calls into WASAPI, and balanced again when the
/// thread is done with it - cpal does the same in its `com.rs`.
struct ComGuard {
    /// False when COM was already initialised on this thread by someone else
    /// (`RPC_E_CHANGED_MODE`): then there is nothing to hand back.
    balanced: bool,
}

impl ComGuard {
    fn new(mode: COINIT) -> Result<ComGuard, String> {
        let hr = unsafe { CoInitializeEx(None, mode) };
        if hr.is_ok() || hr == RPC_E_CHANGED_MODE {
            Ok(ComGuard {
                balanced: hr.is_ok(),
            })
        } else {
            Err(format!("CoInitializeEx: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.balanced {
            unsafe { CoUninitialize() };
        }
    }
}

/// The `IMMDevice` behind cpal's device id, whose display form is `wasapi:{endpoint id}`.
fn endpoint(device_id: &str) -> Result<IMMDevice, String> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
    let raw = device_id.strip_prefix("wasapi:").unwrap_or(device_id);
    if raw.is_empty() {
        return unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|e| format!("default output endpoint: {e}"));
    }
    let wide: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
        .map_err(|e| format!("endpoint {raw:?}: {e}"))
}

/// One candidate device format: a plain `WAVEFORMATEX` tag or the extensible form. Some drivers
/// accept only one of the two for the same samples, so both are offered before a format is
/// declared unsupported.
enum Wave {
    Plain(WAVEFORMATEX),
    Ext(WAVEFORMATEXTENSIBLE),
}

impl Wave {
    /// Points at the `WAVEFORMATEX` either shape starts with (`Format` is the first field of
    /// `WAVEFORMATEXTENSIBLE`, by `repr(C)` layout).
    fn as_ptr(&self) -> *const WAVEFORMATEX {
        match self {
            Wave::Plain(f) => f as *const _,
            Wave::Ext(e) => e as *const _ as *const WAVEFORMATEX,
        }
    }
}

/// Speaker mask for `dwChannelMask`. Two channels are the deck's normal case and get the
/// standard front-left/front-right mask; anything wider falls back to DIRECTOUT, which is what
/// cpal passes too - the engine does not fold channels, so positions are the driver's business.
fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4, // SPEAKER_FRONT_CENTER
        2 => 0x3, // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
        _ => 0x0, // KSAUDIO_SPEAKER_DIRECTOUT
    }
}

fn wave_format(rate: Hertz, channels: u16, bits: u16) -> WAVEFORMATEX {
    let block_align = channels * bits / 8;
    WAVEFORMATEX {
        wFormatTag: 0, // set by the caller's tag
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

fn plain(tag: u32, rate: Hertz, channels: u16, bits: u16) -> Wave {
    let mut f = wave_format(rate, channels, bits);
    f.wFormatTag = tag as u16;
    Wave::Plain(f)
}

fn ext(sub: windows::core::GUID, rate: Hertz, channels: u16, bits: u16) -> Wave {
    let mut f = wave_format(rate, channels, bits);
    f.wFormatTag = WAVE_FORMAT_EXTENSIBLE as u16;
    f.cbSize =
        (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16;
    Wave::Ext(WAVEFORMATEXTENSIBLE {
        Format: f,
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: bits,
        },
        dwChannelMask: channel_mask(channels),
        SubFormat: sub,
    })
}

/// Every format the deck can arm exclusively, best first - the same float-then-widest-integer
/// order the shared planner ranks with (`device::prefer_format`), so both paths agree on what
/// "best" means. `probe` walks these in order and `prepare` rebuilds the winner the same way,
/// so `Initialize` is always asked for exactly what `IsFormatSupported` approved.
fn candidates(rate: Hertz, channels: u16) -> [(SampleFormat, Wave); 6] {
    [
        (
            SampleFormat::F32,
            ext(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, rate, channels, 32),
        ),
        (
            SampleFormat::F32,
            plain(WAVE_FORMAT_IEEE_FLOAT, rate, channels, 32),
        ),
        (
            SampleFormat::I32,
            ext(KSDATAFORMAT_SUBTYPE_PCM, rate, channels, 32),
        ),
        (
            SampleFormat::I32,
            plain(WAVE_FORMAT_PCM, rate, channels, 32),
        ),
        (
            SampleFormat::I16,
            plain(WAVE_FORMAT_PCM, rate, channels, 16),
        ),
        (
            SampleFormat::I16,
            ext(KSDATAFORMAT_SUBTYPE_PCM, rate, channels, 16),
        ),
    ]
}

/// A refusal code as a listener can read it. This text ends up in `DeckState.exclusive_error`
/// and from there in a toast, so it must say what happened, not hand over a code to look up;
/// anything unrecognised keeps its hex form.
fn why(hr: HRESULT) -> String {
    let name = match hr {
        AUDCLNT_E_DEVICE_IN_USE => "device in use by another app",
        AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => "exclusive mode not allowed (policy)",
        AUDCLNT_E_EXCLUSIVE_MODE_ONLY => "endpoint runs in exclusive mode only",
        AUDCLNT_E_UNSUPPORTED_FORMAT => "format not supported exclusively",
        AUDCLNT_E_INVALID_DEVICE_PERIOD => "period not accepted",
        AUDCLNT_E_BUFDURATION_PERIOD_NOT_EQUAL => "duration must equal periodicity",
        AUDCLNT_E_BUFFER_SIZE_ERROR => "buffer size not accepted",
        AUDCLNT_E_DEVICE_INVALIDATED => "device went away",
        AUDCLNT_E_ENDPOINT_CREATE_FAILED => "endpoint would not open",
        AUDCLNT_E_SERVICE_NOT_RUNNING => "audio service not running",
        _ => return format!("{:#x}", hr.0),
    };
    format!("{name} ({:#x})", hr.0)
}

/// Ask the endpoint whether it will run `rate`/`channels` in exclusive mode, and in which
/// container. Pure negotiation: the device is not opened and nothing is taken, so this can run
/// at any time without disturbing anything that is playing.
pub(crate) fn probe(device_id: &str, rate: Hertz, channels: u16) -> Result<SampleFormat, String> {
    let _com = ComGuard::new(COINIT_APARTMENTTHREADED)?;
    let device = endpoint(device_id)?;
    let client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|e| format!("IAudioClient: {e}"))?;
    let mut refused = Vec::new();
    for (sf, wave) in candidates(rate, channels) {
        let hr =
            unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, wave.as_ptr(), None) };
        if hr == S_OK {
            return Ok(sf);
        }
        refused.push(format!("{sf:?}: {}", why(hr)));
    }
    Err(format!(
        "device refuses exclusive mode at {rate} Hz/{channels} ch ({})",
        refused.join(", ")
    ))
}

/// A kernel auto-reset event, closed exactly once.
struct Event(HANDLE);

impl Event {
    fn new() -> Result<Event, String> {
        let h = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| format!("CreateEvent: {e}"))?;
        Ok(Event(h))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// Closing a kernel handle is thread-safe, and the stream is dropped by whichever thread owns
// the player - the same reason cpal marks its own WASAPI stream `Send`.
unsafe impl Send for Event {}

/// A value that is moved onto the render thread once and used only there. The windows-rs COM
/// interfaces and raw kernel handles are plain pointers and not `Send` by construction; the
/// hand-over here is exactly the one cpal performs for its own stream data, and nothing is
/// shared back afterwards.
struct SendOnce<T>(T);
unsafe impl<T> Send for SendOnce<T> {}

impl<T> SendOnce<T> {
    /// Unwrapped on the render thread. Called as a method (not destructured) so the closure
    /// captures the wrapper as a whole: a field pattern would capture the raw field, which is
    /// exactly the non-`Send` type this wrapper exists to hide.
    fn into_inner(self) -> T {
        self.0
    }
}

/// What the player and the render thread share: what the stream should be doing, and a doorbell
/// so a change is acted on at once instead of on the next device period.
struct Control {
    /// The player wants the device running. The render thread is the only caller of
    /// `IAudioClient::Start`/`Stop`, and reconciles the client against this flag.
    started: AtomicBool,
    stop: AtomicBool,
    wake: HANDLE,
}

// `HANDLE` is a raw kernel handle and not `Send` by construction. `SetEvent` and the wait
// functions are documented thread-safe, and the flags are atomics - nothing else crosses.
unsafe impl Send for Control {}
unsafe impl Sync for Control {}

impl Control {
    fn doorbell(&self) {
        unsafe {
            let _ = SetEvent(self.wake);
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.wake);
        }
    }
}

/// An exclusive WASAPI stream. Holding one of these *is* holding exclusive access: the endpoint
/// belongs to this process until the stream is dropped, which is what `DeckState.exclusive`
/// reports. Dropping it stops the render thread first, then closes the device's event - the
/// device is only given back once our client is gone.
pub(crate) struct ExclusiveStream {
    ctl: Arc<Control>,
    /// The event `IAudioClient` signals when it wants data. Never read - it is held for its
    /// lifetime alone: fields drop after `Drop::drop`'s body, so the join in `drop` has
    /// already finished before this handle is closed.
    #[allow(dead_code)]
    audio_event: Event,
    thread: Option<JoinHandle<()>>,
}

impl ExclusiveStream {
    pub(crate) fn play(&self) -> Result<(), String> {
        self.ctl.started.store(true, Ordering::SeqCst);
        self.ctl.doorbell();
        Ok(())
    }

    pub(crate) fn pause(&self) {
        self.ctl.started.store(false, Ordering::SeqCst);
        self.ctl.doorbell();
    }
}

impl Drop for ExclusiveStream {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::SeqCst);
        self.ctl.doorbell();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A negotiated exclusive session, opened but not yet rendering: the format is locked in, the
/// client is initialised, and the events exist. Everything that can refuse has already refused
/// by the time this exists, which is why the pipeline (ring consumer, meter bank) is only
/// handed over in `start`.
pub(crate) struct Prepared {
    format: SampleFormat,
    client: IAudioClient,
    render: IAudioRenderClient,
    audio_event: Event,
    ctl: Arc<Control>,
    channels: usize,
    max_frames: u32,
}

/// Open `plan`'s endpoint in exclusive mode: negotiate the format, initialise the client, and
/// create the events. The device is taken here - after this returns, other applications no
/// longer hear it - but nothing is rendered until `start`.
pub(crate) fn prepare(plan: &Plan) -> Result<Prepared, String> {
    let _com = ComGuard::new(COINIT_APARTMENTTHREADED)?;
    let format = probe(&plan.device_id, plan.rate, plan.channels)?;
    let device = endpoint(&plan.device_id)?;
    let client: IAudioClient =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|e| format!("IAudioClient: {e}"))?;

    // The same candidate `probe` accepted, rebuilt in the same order.
    let wave = candidates(plan.rate, plan.channels)
        .into_iter()
        .find(|(sf, _)| *sf == format)
        .map(|(_, w)| w)
        .ok_or_else(|| format!("no exclusive candidate for {format:?}"))?;

    // `Initialize` can still refuse after `IsFormatSupported` said yes: a period the driver
    // will not align to, or a device another process took in between. Each pairing of
    // periodicity and duration is tried in turn (event-driven exclusive streams are picky
    // about the two), and every refusal is kept for the error message.
    let requested = frames_to_hns(plan.rate, DEVICE_PERIOD_FRAMES);
    let mut default_hns = 0i64;
    let mut min_hns = 0i64;
    let _ = unsafe { client.GetDevicePeriod(Some(&mut default_hns), Some(&mut min_hns)) };
    let mut attempts: Vec<(i64, i64)> = vec![(0, requested), (requested, requested)];
    for d in [min_hns, default_hns] {
        if d > 0 && !attempts.contains(&(0, d)) {
            attempts.push((0, d));
        }
        if d > 0 && !attempts.contains(&(d, d)) {
            attempts.push((d, d));
        }
    }
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST;
    let mut refused = Vec::new();
    let mut initialised = false;
    for (periodicity, duration) in attempts {
        let r = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                flags,
                duration,
                periodicity,
                wave.as_ptr(),
                None,
            )
        };
        match r {
            Ok(()) => {
                log::info!(
                    "wasapi: Initialize ok (periodicity={periodicity}, duration={duration})"
                );
                initialised = true;
                break;
            }
            Err(e) => refused.push(format!("{duration}/{periodicity} hns: {}", why(e.code()))),
        }
    }
    if !initialised {
        return Err(format!("exclusive open refused ({})", refused.join("; ")));
    }

    // Same order cpal uses in shared mode: Initialize, then the event, then hand it over. The
    // events are auto-reset, so one signal wakes the listener exactly once.
    let audio_event = Event::new()?;
    unsafe { client.SetEventHandle(audio_event.0) }.map_err(|e| format!("SetEventHandle: {e}"))?;
    let max_frames =
        unsafe { client.GetBufferSize() }.map_err(|e| format!("GetBufferSize: {e}"))?;
    let render: IAudioRenderClient =
        unsafe { client.GetService() }.map_err(|e| format!("IAudioRenderClient: {e}"))?;

    // Pre-roll: an event-driven exclusive client should not be started on an empty buffer -
    // the engine only counts frames the client actually handed over, so a stream that starts
    // with nothing queued can sit in starvation while the events fire. One buffer of real
    // zero bytes (silence in every container we negotiate) before Start gives it something
    // to play; the render thread replaces it with music on the first event. Non-fatal: a
    // driver that refuses a pre-roll still gets its stream.
    let bytes_per_frame = plan.channels as usize
        * match format {
            SampleFormat::I16 => 2,
            _ => 4,
        };
    match unsafe { render.GetBuffer(max_frames) } {
        Ok(buf) if !buf.is_null() => {
            // SAFETY: the driver grants max_frames frames of the format the client was
            // initialised with, so that many bytes exist and zero is silence in F32, I32
            // and I16 alike.
            unsafe { slice::from_raw_parts_mut(buf, max_frames as usize * bytes_per_frame) }
                .fill(0);
            if let Err(e) = unsafe { render.ReleaseBuffer(max_frames, 0) } {
                log::warn!("wasapi: pre-roll ReleaseBuffer: {e}");
            }
        }
        other => log::warn!("wasapi: pre-roll skipped ({other:?})"),
    }

    let wake = Event::new()?;
    let ctl = Arc::new(Control {
        started: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        wake: wake.0,
    });
    // The Control now owns the wake handle and closes it in its own Drop; the temporary Event
    // wrapper must not close it a second time.
    std::mem::forget(wake);

    log::info!(
        "exclusive mode: {} accepts {} Hz/{} ch as {format:?}",
        plan.device_name,
        plan.rate,
        plan.channels
    );
    Ok(Prepared {
        format,
        client,
        render,
        audio_event,
        ctl,
        channels: plan.channels.max(1) as usize,
        max_frames,
    })
}

impl Prepared {
    /// The container the endpoint agreed to: what the facts must be computed from, since the
    /// shared plan may have asked for a wider one than exclusive mode offers.
    pub(crate) fn format(&self) -> SampleFormat {
        self.format
    }

    /// Hand the pipeline to the render thread, let the feeder get ahead, and start the client.
    /// The warmup is the same 40 ms the shared path gives cpal, for the same reason: a cold
    /// start bolts silence onto the front of every album.
    pub(crate) fn start(
        self,
        consumers: rtrb::Consumer<f32>,
        status: Arc<FeedStatus>,
        bank: MeterBank,
        fault: Arc<AtomicBool>,
    ) -> Result<ExclusiveStream, String> {
        let Prepared {
            format,
            client,
            render,
            audio_event,
            ctl,
            channels,
            max_frames,
        } = self;
        let ctl_thread = ctl.clone();
        // The COM interfaces and the raw event handle are moved once, into the render thread,
        // and touched only there from then on - the same single-thread hand-over cpal performs
        // for its stream data. They are not `Send` by construction, hence the wrapper.
        let client = SendOnce(client);
        let render = SendOnce(render);
        let audio_handle = SendOnce(audio_event.0);
        let fault_thread = fault.clone();
        let status_thread = status.clone();
        let handle = std::thread::Builder::new()
            .name("audioflow-wasapi".into())
            .spawn(move || {
                // Unwrapped here, inside the thread: capturing the wrappers whole is what
                // makes the closure `Send` in the first place.
                let client = client.into_inner();
                let render = render.into_inner();
                let audio_handle = audio_handle.into_inner();
                let _com = match ComGuard::new(COINIT_MULTITHREADED) {
                    Ok(g) => g,
                    Err(e) => {
                        log::error!("wasapi render thread: {e}");
                        fault_thread.store(true, Ordering::Relaxed);
                        return;
                    }
                };
                let args = Render {
                    client,
                    render,
                    audio_event: audio_handle,
                    ctl: ctl_thread,
                    consumers,
                    status: status_thread,
                    bank,
                    fault: fault_thread.clone(),
                    channels,
                    max_frames,
                };
                // One format per stream, chosen at build time - the same dispatch `player::arm`
                // makes for cpal, so the callback stays free of checks.
                let result = match format {
                    SampleFormat::F32 => run::<f32>(args),
                    SampleFormat::I32 => run::<i32>(args),
                    SampleFormat::I16 => run::<i16>(args),
                    other => Err(format!(
                        "sample format {other:?} cannot be armed exclusively"
                    )),
                };
                if let Err(e) = result {
                    log::error!("wasapi exclusive stream ended: {e}");
                    fault_thread.store(true, Ordering::Relaxed);
                }
            })
            .map_err(|e| format!("render thread: {e}"))?;

        let target = status.device_rate.load(Ordering::Relaxed).max(1) as u64 / 25; // 40 ms
        let mut waited = 0;
        while status.lookahead_frames() < target && waited < 200 {
            std::thread::sleep(Duration::from_millis(1));
            waited += 1;
        }
        let stream = ExclusiveStream {
            ctl,
            audio_event,
            thread: Some(handle),
        };
        stream.play()?;
        Ok(stream)
    }
}

/// A period of `frames` at `rate`, in the 100 ns units `IAudioClient::Initialize` counts in.
fn frames_to_hns(rate: Hertz, frames: u32) -> i64 {
    frames as i64 * 10_000_000 / rate.max(1) as i64
}

fn wait_any(handles: &[HANDLE], timeout_ms: u32) {
    let r = unsafe { WaitForMultipleObjectsEx(handles, false, timeout_ms, false) };
    if r == WAIT_FAILED {
        log::error!("wasapi: wait on the stream events failed");
    }
}

/// Everything the render thread owns after the hand-over, bundled so `run` takes a single
/// argument and the format dispatch in `start` is one move per arm.
struct Render {
    client: IAudioClient,
    render: IAudioRenderClient,
    /// The event `IAudioClient` signals when it wants data.
    audio_event: HANDLE,
    ctl: Arc<Control>,
    consumers: rtrb::Consumer<f32>,
    status: Arc<FeedStatus>,
    bank: MeterBank,
    fault: Arc<AtomicBool>,
    channels: usize,
    max_frames: u32,
}

/// The render thread. Event-driven, one period per wake, and it only ever starts or stops the
/// client in reaction to the player's flag - so a pause here behaves exactly like cpal's pause:
/// no callbacks, no device pull, the tape counter frozen.
fn run<T>(mut r: Render) -> Result<(), String>
where
    T: SizedSample + FromSample<f32>,
{
    let mut cb = Callback::new();
    let mut running = false;
    loop {
        if r.ctl.stop.load(Ordering::SeqCst) {
            break;
        }
        // Reconcile the client with what the player asked for. The flag is the truth; the
        // doorbell only says "look now".
        let want = r.ctl.started.load(Ordering::SeqCst);
        if want != running {
            let op = unsafe {
                if want {
                    r.client.Start()
                } else {
                    r.client.Stop()
                }
            };
            match op {
                Ok(()) => running = want,
                Err(e) => {
                    return Err(format!("{}: {e}", if want { "Start" } else { "Stop" }));
                }
            }
        }
        if !running {
            wait_any(&[r.ctl.wake], 500);
            continue;
        }
        wait_any(&[r.audio_event, r.ctl.wake], 500);
        if r.ctl.stop.load(Ordering::SeqCst) {
            break;
        }
        if !r.ctl.started.load(Ordering::SeqCst) {
            // A pause raced the wake. Flags first, always.
            continue;
        }
        if let Err(e) = service::<T>(&mut r, &mut cb) {
            // Device gone (route change, unplug): the player rebuilds on the fault flag, the
            // same way it does when cpal's error callback fires.
            r.fault.store(true, Ordering::Relaxed);
            return Err(e);
        }
    }
    if running {
        if let Err(e) = unsafe { r.client.Stop() } {
            log::warn!("wasapi exclusive: Stop on shutdown: {e}");
        }
    }
    Ok(())
}

/// One period: ask the engine how much buffer is free, hand exactly that to the deck's own
/// callback (the same function cpal's shared stream runs, so meters, facts and underrun
/// accounting read the same numbers either way), and give it back.
fn service<T>(r: &mut Render, cb: &mut Callback) -> Result<(), String>
where
    T: SizedSample + FromSample<f32>,
{
    let padding =
        unsafe { r.client.GetCurrentPadding() }.map_err(|e| format!("GetCurrentPadding: {e}"))?;
    // Drivers disagree about what GetCurrentPadding means in exclusive mode: most report the
    // frames queued for playback, but Realtek reports the buffer as full from the moment it
    // exists, and the shared-mode arithmetic (max - padding) then yields zero for ever while
    // the events keep firing. So the padding only seeds the request - the buffer itself
    // answers it: GetBuffer fails with BUFFER_TOO_LARGE exactly when there is no room, and
    // halving names a size the driver can grant. An honest driver never reaches the probes:
    // its padding asks for a size the first GetBuffer already accepts.
    let mut want = r.max_frames.saturating_sub(padding);
    if want == 0 {
        want = r.max_frames;
    }
    loop {
        match unsafe { r.render.GetBuffer(want) } {
            Ok(buffer) => {
                if buffer.is_null() {
                    return Err("GetBuffer returned a null buffer".into());
                }
                // SAFETY: the driver grants want frames of the format the client was
                // initialised with, and T is that format - the dispatch in start chose it
                // from the same negotiation.
                let ch = r.channels;
                let data =
                    unsafe { slice::from_raw_parts_mut(buffer as *mut T, want as usize * ch) };
                callback::<T>(data, ch, &mut r.consumers, cb, &mut r.bank, &r.status);
                unsafe { r.render.ReleaseBuffer(want, 0) }
                    .map_err(|e| format!("ReleaseBuffer: {e}"))?;
                return Ok(());
            }
            // No room for the size asked: try a smaller one instead of going silent.
            Err(e) if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE && want > 1 => want /= 2,
            // The buffer really is full; the next event will find room.
            Err(e) if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE => return Ok(()),
            Err(e) => return Err(format!("GetBuffer: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exclusive streams are built from whole periods in 100 ns units; a wrong scale here is a
    /// period the driver refuses (or accepts at half the intended size).
    #[test]
    fn period_conversion_scales_frames_to_100ns_units() {
        assert_eq!(frames_to_hns(48_000, 1_024), 213_333); // 21.33 ms
        let at_441 = frames_to_hns(44_100, 1_024);
        assert!((232_190..=232_210).contains(&at_441), "{at_441}");
        assert_eq!(frames_to_hns(0, 1_024), frames_to_hns(1, 1_024));
    }

    /// The channel mask is part of the format the device approves: a stereo stream must ask for
    /// the stereo mask, not DIRECTOUT, or IsFormatSupported may refuse it.
    #[test]
    fn channel_mask_names_the_stereo_pair() {
        assert_eq!(channel_mask(2), 0x3);
        assert_eq!(channel_mask(1), 0x4);
        assert_eq!(channel_mask(6), 0x0);
    }

    /// Candidates stay internally consistent: block alignment and byte rate must match the
    /// container the format declares, or the driver rejects the whole structure.
    #[test]
    fn candidates_declare_consistent_block_geometry() {
        for (sf, wave) in candidates(96_000, 2) {
            // WAVEFORMATEX is `repr(packed(1))`: every field is copied by value into a local
            // first, because a reference to an unaligned field would be undefined behaviour.
            let f = match &wave {
                Wave::Plain(f) => *f,
                Wave::Ext(e) => e.Format,
            };
            let block = f.nBlockAlign as u32;
            let avg = f.nAvgBytesPerSec;
            let bits = f.wBitsPerSample as u32;
            let ch = f.nChannels;
            let rate = f.nSamplesPerSec;
            let bytes: u32 = match sf {
                SampleFormat::F32 | SampleFormat::I32 => 4,
                SampleFormat::I16 => 2,
                other => panic!("{other:?} must not be an exclusive candidate"),
            };
            assert_eq!(block, 2 * bytes, "{sf:?} block align");
            assert_eq!(avg, 96_000 * 2 * bytes, "{sf:?} byte rate");
            assert_eq!(bits, bytes * 8, "{sf:?} container");
            assert_eq!(ch, 2);
            assert_eq!(rate, 96_000);
        }
    }

    /// Extensible candidates carry the subtype and mask that name the samples; plain ones carry
    /// the classic tag. Both must agree with the container width they were built for.
    #[test]
    fn extensible_candidates_carry_the_right_subtype() {
        let all = candidates(44_100, 2);
        // Packed structures again: every field is read by value into a local, and the union
        // field (valid-bits) only exists behind `unsafe`.
        match &all[0].1 {
            Wave::Ext(e) => {
                let sub = e.SubFormat;
                let valid = unsafe { e.Samples.wValidBitsPerSample };
                let mask = e.dwChannelMask;
                let tag = e.Format.wFormatTag;
                assert_eq!(sub, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
                assert_eq!(valid, 32);
                assert_eq!(mask, 0x3);
                assert_eq!(tag, WAVE_FORMAT_EXTENSIBLE as u16);
            }
            Wave::Plain(_) => panic!("f32 must be offered extensible first"),
        }
        match &all[4].1 {
            Wave::Plain(f) => {
                let tag = f.wFormatTag;
                let cb = f.cbSize;
                assert_eq!(tag, WAVE_FORMAT_PCM as u16);
                assert_eq!(cb, 0);
            }
            Wave::Ext(_) => panic!("16-bit PCM must be offered as the classic tag first"),
        }
    }
}
