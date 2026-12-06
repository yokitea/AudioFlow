//! CoreAudio device helpers that cpal does not expose.
//!
//! Two jobs, both about honesty of the hardware layer:
//!
//! * **Hog mode** is CoreAudio's exclusive-access request: while this process owns the device,
//!   other apps are expected to leave it alone, so nothing mixes into the stream and the DAC keeps
//!   the rate the file asked for. It is advisory (a rude app can ignore it), but it is the same
//!   mechanism Audiophile players use, and it is the macOS counterpart of opening ALSA's `hw:`.
//! * **Buffer frame size readback** answers a question cpal only promises: `BufferSize::Fixed`
//!   is a request, and this reads back what the device actually runs, so the deck can log the
//!   real period instead of assuming the requested one took.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{self, NonNull};

use objc2_core_audio::{
    kAudioDevicePropertyAvailableNominalSampleRates, kAudioDevicePropertyBufferFrameSize,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyHogMode,
    kAudioDevicePropertyNominalSampleRate, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject, AudioDeviceID, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, AudioObjectSetPropertyData,
};
use objc2_core_foundation::{CFRetained, CFString};

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn out_ptr<T>(value: &mut T) -> NonNull<c_void> {
    NonNull::from(value).cast()
}

/// Read a fixed-size property of `object`. Works for `u32` and `i32` (both are one word).
fn get<T: Copy + Default>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Result<T, String> {
    let addr = address(selector);
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            out_ptr(&mut value),
        )
    };
    if status == 0 {
        Ok(value)
    } else {
        Err(format!("OSStatus {status}"))
    }
}

fn set_i32(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    value: i32,
) -> Result<(), String> {
    let addr = address(selector);
    let mut value = value;
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            size_of::<i32>() as u32,
            out_ptr(&mut value),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("OSStatus {status}"))
    }
}

fn device_ids() -> Vec<AudioDeviceID> {
    let addr = address(kAudioHardwarePropertyDevices);
    let mut size: u32 = 0;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 || size == 0 {
        return Vec::new();
    }
    let count = size as usize / size_of::<AudioDeviceID>();
    let mut ids = vec![0 as AudioDeviceID; count];
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new(ids.as_mut_ptr().cast::<c_void>()).unwrap(),
        )
    };
    if status == 0 {
        ids
    } else {
        Vec::new()
    }
}

/// The CoreAudio device UID is a CFString returned under the create rule, i.e. the caller owns a
/// reference. `CFRetained` takes that reference and releases it when the string is done.
fn device_uid(id: AudioDeviceID) -> Option<String> {
    cf_string(id, kAudioDevicePropertyDeviceUID)
}

fn device_name(id: AudioDeviceID) -> Option<String> {
    cf_string(id, kAudioObjectPropertyName)
}

fn cf_string(id: AudioDeviceID, selector: AudioObjectPropertySelector) -> Option<String> {
    let addr = address(selector);
    let mut uid: *mut CFString = ptr::null_mut();
    let mut size = size_of::<*mut CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            id,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new((&mut uid as *mut *mut CFString).cast::<c_void>()).unwrap(),
        )
    };
    if status != 0 || uid.is_null() {
        return None;
    }
    let uid = unsafe { CFRetained::from_raw(NonNull::new_unchecked(uid)) };
    Some(uid.to_string())
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct AudioValueRange {
    minimum: f64,
    maximum: f64,
}

fn available_rates(id: AudioDeviceID) -> Vec<AudioValueRange> {
    let addr = address(kAudioDevicePropertyAvailableNominalSampleRates);
    let mut size: u32 = 0;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            id,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 || size == 0 {
        return Vec::new();
    }
    let n = size as usize / size_of::<AudioValueRange>();
    let mut v = vec![AudioValueRange::default(); n];
    let status = unsafe {
        AudioObjectGetPropertyData(
            id,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new(v.as_mut_ptr().cast::<c_void>()).unwrap(),
        )
    };
    if status == 0 {
        v
    } else {
        Vec::new()
    }
}

fn device_for_uid(uid: &str) -> Option<AudioDeviceID> {
    // cpal's DeviceId is "<host>:<device-specific id>" and on CoreAudio that device id is the
    // HAL's UID. The UID itself contains colons ("AppleHDAEngineOutput:1B,0,1,2:0"), so only the
    // host prefix is stripped, and only after an exact match failed.
    let devices: Vec<(AudioDeviceID, String)> = device_ids()
        .into_iter()
        .filter_map(|id| device_uid(id).map(|u| (id, u)))
        .collect();
    if let Some((id, _)) = devices.iter().find(|(_, u)| u == uid) {
        return Some(*id);
    }
    let bare = uid.split_once(':').map(|(_, rest)| rest)?;
    devices.iter().find(|(_, u)| u == bare).map(|(id, _)| *id)
}

fn hog_owner(id: AudioDeviceID) -> Result<i32, String> {
    get::<i32>(id, kAudioDevicePropertyHogMode)
}

/// Exclusive access to one output device. Holding this value is what the deck shows as EXCL on;
/// dropping it gives the device back (the OS also does that if the process dies).
pub struct Hog {
    device: AudioDeviceID,
}

impl Hog {
    /// Take exclusive access to the device whose CoreAudio UID is `uid` (the id cpal reports).
    pub fn acquire(uid: &str) -> Result<Hog, String> {
        let device =
            device_for_uid(uid).ok_or_else(|| format!("no CoreAudio device with id {uid:?}"))?;
        let me = std::process::id() as i32;
        let owner = hog_owner(device)?;
        if log::log_enabled!(log::Level::Debug) {
            let rate: Option<f64> = get(device, kAudioDevicePropertyNominalSampleRate).ok();
            log::debug!(
                "hog target: device {device} {:?}, nominal {rate:?} Hz, available {:?}",
                device_name(device),
                available_rates(device)
                    .iter()
                    .map(|r| (r.minimum, r.maximum))
                    .collect::<Vec<_>>()
            );
        }
        if owner == me {
            return Ok(Hog { device });
        }
        if owner != -1 {
            return Err(format!(
                "output device is already in exclusive use by process {owner}"
            ));
        }
        set_i32(device, kAudioDevicePropertyHogMode, me)?;
        let now = hog_owner(device)?;
        if now != me {
            return Err(format!(
                "could not take exclusive access (device owner is {now})"
            ));
        }
        log::info!("exclusive access: hog mode held on {uid} (pid {me})");
        Ok(Hog { device })
    }
}

impl Drop for Hog {
    fn drop(&mut self) {
        match set_i32(self.device, kAudioDevicePropertyHogMode, -1) {
            Ok(()) => log::info!("exclusive access released"),
            Err(e) => log::warn!("could not release hog mode: {e}"),
        }
    }
}

/// The device period CoreAudio is actually running, in frames.
///
/// `BufferSize::Fixed` is only a request; reading the property back is what turns "we asked for
/// 1024" into a fact the log can be trusted on.
pub fn buffer_frames(uid: &str) -> Option<u32> {
    let device = device_for_uid(uid)?;
    get::<u32>(device, kAudioDevicePropertyBufferFrameSize).ok()
}
