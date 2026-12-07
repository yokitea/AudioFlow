//! macOS media keys and Now Playing, the counterpart of `mpris.rs` on Linux.
//!
//! `MPRemoteCommandCenter` delivers the play/pause/next/prev/seek commands (keyboard media keys,
//! Control Center, lock screen, headphone buttons), and `MPNowPlayingInfoCenter` is what makes the
//! deck the app those commands belong to and lets the system draw a title, artist and progress bar.
//!
//! Both are Objective-C singletons: the handlers are registered once on the main thread, and a
//! poll thread publishes what the engine reports, the same 400 ms cadence MPRIS uses. The poll is
//! deliberate: media keys are not sample-accurate, and polling keeps this module from having to
//! subscribe to every transport change inside the engine.

use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemPropertyAlbumTitle, MPMediaItemPropertyArtist,
    MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle, MPNowPlayingInfoCenter,
    MPNowPlayingInfoPropertyElapsedPlaybackTime, MPNowPlayingInfoPropertyPlaybackRate,
    MPNowPlayingPlaybackState, MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent,
    MPRemoteCommandHandlerStatus,
};

use crate::engine_thread::{EngineProxy, NowPlaying, Req, Resp};

/// Register the media-key handlers and start publishing now-playing info. Called from setup(),
/// which runs on the main thread because the Objective-C centers expect that.
pub fn spawn(app: tauri::AppHandle, proxy: EngineProxy) {
    let now = Arc::new(Mutex::new(ask(&proxy)));
    register(&proxy, &now);
    publish(&now.lock().unwrap_or_else(|e| e.into_inner()));
    let _ = std::thread::Builder::new()
        .name("af-nowplaying".into())
        .spawn(move || poll(app, proxy, now));
}

fn ask(proxy: &EngineProxy) -> NowPlaying {
    match proxy.call(Req::NowPlaying) {
        Resp::NowPlaying(n) => n,
        _ => NowPlaying {
            album: String::new(),
            artist: String::new(),
            title: String::new(),
            track: 0,
            length_secs: 0.0,
            position_secs: 0.0,
            src_rate: 0,
            playing: false,
            paused: false,
            dir: String::new(),
            has_next: false,
            has_prev: false,
        },
    }
}

/// Attach one block handler to a remote command. The returned target token owns the handler and
/// is leaked inside: the command center does not retain it, and the registration lives as long as
/// the process.
fn on_command<F>(name: &'static str, cmd: &MPRemoteCommand, act: F)
where
    F: Fn() + 'static,
{
    let block = RcBlock::new(move |_: NonNull<MPRemoteCommandEvent>| {
        log::debug!("remote command: {name}");
        act();
        MPRemoteCommandHandlerStatus::Success
    });
    unsafe {
        cmd.setEnabled(true);
        // The command center keeps the handler only as long as the returned target object lives;
        // it is not retained for us. The registration is meant to last for the whole process, so
        // the token is leaked deliberately instead of dropped at the end of this function.
        std::mem::forget(cmd.addTargetWithHandler(&block));
    }
}

fn register(proxy: &EngineProxy, now: &Arc<Mutex<NowPlaying>>) {
    let center = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };

    let play = proxy.clone();
    on_command(
        "playCommand",
        &*unsafe { center.playCommand() },
        move || play.notify(Req::Play),
    );
    let pause = proxy.clone();
    on_command(
        "pauseCommand",
        &*unsafe { center.pauseCommand() },
        move || pause.notify(Req::Pause),
    );
    let toggle = proxy.clone();
    let toggle_now = now.clone();
    on_command(
        "togglePlayPauseCommand",
        &*unsafe { center.togglePlayPauseCommand() },
        move || {
            let playing = toggle_now.lock().unwrap_or_else(|e| e.into_inner()).playing;
            toggle.notify(if playing { Req::Pause } else { Req::Play });
        },
    );
    let stop = proxy.clone();
    on_command(
        "stopCommand",
        &*unsafe { center.stopCommand() },
        move || stop.notify(Req::Stop),
    );
    let next = proxy.clone();
    on_command(
        "nextTrackCommand",
        &*unsafe { center.nextTrackCommand() },
        move || next.notify(Req::Next),
    );
    let prev = proxy.clone();
    on_command(
        "previousTrackCommand",
        &*unsafe { center.previousTrackCommand() },
        move || prev.notify(Req::Prev),
    );

    // Position is track-local seconds; the engine seeks in source frames, so the rate of the
    // track that is actually loaded has to come along.
    let seek = proxy.clone();
    let seek_now = now.clone();
    let seek_block = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
        log::debug!("remote command: changePlaybackPosition");
        let ev = unsafe { event.as_ref() };
        // The command event is the erasure root, so the root's own downcast is the safe way back
        // to the concrete position event.
        let obj = unsafe { &*(ev as *const MPRemoteCommandEvent).cast::<AnyObject>() };
        if let Some(ev) = obj.downcast_ref::<MPChangePlaybackPositionCommandEvent>() {
            let secs = unsafe { ev.positionTime() };
            let n = seek_now.lock().unwrap_or_else(|e| e.into_inner());
            if n.src_rate > 0 && secs >= 0.0 {
                let track = n.track;
                let frame = (secs * n.src_rate as f64) as u64;
                drop(n);
                seek.notify(Req::SeekTrack { track, frame });
            }
        }
        MPRemoteCommandHandlerStatus::Success
    });
    unsafe {
        let cmd = center.changePlaybackPositionCommand();
        cmd.setEnabled(true);
        // Same as on_command: the token owns the handler.
        std::mem::forget(cmd.addTargetWithHandler(&seek_block));
    }
}

/// View any Objective-C object as the erased root type the dictionary stores.
fn any<T: objc2::Message>(o: &T) -> &AnyObject {
    // SAFETY: every `Message` implementor is an Objective-C object, and `AnyObject` is exactly
    // that object pointer with its class erased; the reference keeps the owner alive.
    unsafe { &*(o as *const T).cast::<AnyObject>() }
}

/// Publish the deck as the system's current media item.
fn publish(np: &NowPlaying) {
    let state = if np.playing {
        MPNowPlayingPlaybackState::Playing
    } else if np.paused {
        MPNowPlayingPlaybackState::Paused
    } else {
        MPNowPlayingPlaybackState::Stopped
    };
    let info = NSMutableDictionary::<NSString, AnyObject>::new();
    let title = NSString::from_str(if np.title.is_empty() {
        "AudioFlow"
    } else {
        &np.title
    });
    let artist = NSString::from_str(&np.artist);
    let album = NSString::from_str(&np.album);
    let duration = NSNumber::new_f64(np.length_secs.max(0.0));
    let elapsed = NSNumber::new_f64(np.position_secs.max(0.0));
    let rate = NSNumber::new_f64(if np.playing { 1.0 } else { 0.0 });
    unsafe {
        info.insert(MPMediaItemPropertyTitle, any(&*title));
        info.insert(MPMediaItemPropertyArtist, any(&*artist));
        info.insert(MPMediaItemPropertyAlbumTitle, any(&*album));
        info.insert(MPMediaItemPropertyPlaybackDuration, any(&*duration));
        info.insert(MPNowPlayingInfoPropertyElapsedPlaybackTime, any(&*elapsed));
        info.insert(MPNowPlayingInfoPropertyPlaybackRate, any(&*rate));

        let center = MPNowPlayingInfoCenter::defaultCenter();
        center.setPlaybackState(state);
        center.setNowPlayingInfo(Some(&info));
    }
}

fn poll(app: tauri::AppHandle, proxy: EngineProxy, now: Arc<Mutex<NowPlaying>>) {
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let fresh = ask(&proxy);
        let mut cur = now.lock().unwrap_or_else(|e| e.into_inner());
        let changed = cur.changed(&fresh);
        *cur = fresh.clone();
        drop(cur);
        // While playing, refresh every poll so the progress bar stays honest after seeks; when
        // paused or stopped, only a real change is worth a round trip to the main thread.
        if changed || fresh.playing {
            let _ = app.run_on_main_thread(move || publish(&fresh));
        }
    }
}

impl NowPlaying {
    /// Whether anything the system shows has changed.
    fn changed(&self, o: &NowPlaying) -> bool {
        self.track != o.track
            || self.title != o.title
            || self.artist != o.artist
            || self.album != o.album
            || (self.length_secs - o.length_secs).abs() > 0.01
            || (self.position_secs - o.position_secs).abs() > 0.9
            || (self.playing, self.paused) != (o.playing, o.paused)
    }
}
