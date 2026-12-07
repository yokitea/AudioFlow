//! Android media bridge: foreground service <-> engine thread.
//!
//! Kotlin owns the MediaSession, notification and audio focus; Rust owns the
//! Player. Transport requests arrive as native calls, and metadata goes back
//! through a registered Kotlin object (the same pattern as `saf.rs`, because
//! app classes cannot be resolved from a native thread).

use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine as _;
use jni::errors::{Error as JError, Result as JResult, ThrowRuntimeExAndDefault};
use jni::objects::{JObject, JString};
use jni::sys::jobject;
use jni::{Env, EnvUnowned};

use crate::engine_thread::{self, Req};

static BRIDGE: Mutex<Option<usize>> = Mutex::new(None);
static COVERS: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

fn bridge_object<'local>(env: &mut Env<'local>) -> JResult<JObject<'local>> {
    let raw = *BRIDGE.lock().unwrap();
    match raw {
        // SAFETY: global reference owned by the Kotlin singleton.
        Some(r) => Ok(unsafe { JObject::from_raw(env, r as jobject) }),
        None => Err(JError::NullPtr("MediaBridge is not registered")),
    }
}

/// Tell Kotlin that playback started or stopped, so the foreground service can
/// start before the first frame and stop after the last one.
pub fn notify_transport(action: &str) {
    let result = crate::saf::attach(|env| -> JResult<()> {
        let bridge = bridge_object(env)?;
        let class = env.get_object_class(&bridge)?;
        let s = env.new_string(action)?;
        env.call_static_method(
            class,
            jni::jni_str!("onTransport"),
            jni::jni_sig!("(Ljava/lang/String;)V"),
            &[(&s).into()],
        )?;
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("media transport notify failed: {e}");
    }
}

/// Kotlin hands over its `MediaBridge` singleton at startup.
#[no_mangle]
pub extern "system" fn Java_app_audioflow_deck_MediaBridge_registerBridge<'local>(
    mut unowned: EnvUnowned<'local>,
    _class: JObject<'local>,
    bridge: JObject<'local>,
) {
    let outcome = unowned.with_env(|env| -> JResult<()> {
        let global = env.new_global_ref(&bridge)?;
        *BRIDGE.lock().unwrap() = Some(global.into_raw() as usize);
        Ok(())
    });
    let _: () = outcome.resolve::<ThrowRuntimeExAndDefault>();
}

/// Notification / headset action. Runs on a Kotlin thread, never the audio thread.
#[no_mangle]
pub extern "system" fn Java_app_audioflow_deck_MediaBridge_onMediaAction<'local>(
    mut unowned: EnvUnowned<'local>,
    _class: JObject<'local>,
    action: JObject<'local>,
) {
    let outcome = unowned.with_env(|env| -> JResult<()> {
        let raw = action.into_raw();
        let action = unsafe { JString::from_raw(env, raw) };
        let action = action.to_string();
        let req = match action.as_str() {
            "play" => Req::Play,
            "pause" => Req::Pause,
            "next" => Req::Next,
            "prev" => Req::Prev,
            "stop" => Req::Stop,
            other => {
                log::warn!("media action not understood: {other}");
                return Ok(());
            }
        };
        engine_thread::media_transport(req);
        Ok(())
    });
    let _: () = outcome.resolve::<ThrowRuntimeExAndDefault>();
}

/// The service asks for the current metadata; Rust answers by calling
/// `MediaBridge.onNowPlaying(json)` before this returns.
#[no_mangle]
pub extern "system" fn Java_app_audioflow_deck_MediaBridge_requestNowPlaying<'local>(
    mut unowned: EnvUnowned<'local>,
    _class: JObject<'local>,
) {
    let np = match engine_thread::media_now_playing() {
        Some(np) => np,
        None => return,
    };
    let cover = cover_data_url(&np.dir);
    let payload = serde_json::json!({
        "title": np.title,
        "artist": np.artist,
        "album": np.album,
        "track": np.track,
        "lengthSecs": np.length_secs,
        "positionSecs": np.position_secs,
        "srcRate": np.src_rate,
        "playing": np.playing,
        "paused": np.paused,
        "hasNext": np.has_next,
        "hasPrev": np.has_prev,
        "cover": cover,
    })
    .to_string();

    let outcome = unowned.with_env(|env| -> JResult<()> {
        let bridge = bridge_object(env)?;
        let class = env.get_object_class(&bridge)?;
        let s = env.new_string(&payload)?;
        env.call_static_method(
            class,
            jni::jni_str!("onNowPlaying"),
            jni::jni_sig!("(Ljava/lang/String;)V"),
            &[(&s).into()],
        )?;
        Ok(())
    });
    let _: () = outcome.resolve::<ThrowRuntimeExAndDefault>();
}

/// Cover for a shelf identity, cached per reel. Missing art is cached too: a
/// folder without a cover must not be re-walked on every notification update.
fn cover_data_url(dir: &str) -> Option<String> {
    if dir.is_empty() {
        return None;
    }
    {
        let mut cache = COVERS.lock().unwrap();
        let map = cache.get_or_insert_with(HashMap::new);
        if let Some(hit) = map.get(dir) {
            return hit.clone();
        }
    }
    let found = crate::album_folder::cover_for_key(dir)
        .ok()
        .flatten()
        .map(|(mime, data)| {
            format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(data)
            )
        });
    COVERS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(dir.to_string(), found.clone());
    found
}
