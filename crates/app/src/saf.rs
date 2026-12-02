//! Reading `content://` URIs through the Storage Access Framework.
//!
//! Android does not hand out filesystem paths for files the listener picks; it hands out document
//! URIs that only the provider can resolve. The engine only needs `Read + Seek`, and a document
//! provider can supply exactly that through a `ParcelFileDescriptor`: ask
//! `ContentResolver.openFileDescriptor(uri, "r")`, `detachFd()` so Java stops owning it, and wrap
//! the integer in a `File`. From that point the decoder, the tag reader, the DSD reader and the
//! scanner all see an ordinary seekable file.
//!
//! This lives on the app side, not in the engine: the engine is platform-free and only knows that a
//! platform opener may have been installed (see `audioflow_engine::source`).
//!
//! Caveat worth stating: a provider that can only stream (some cloud backends) returns a pipe, and
//! a pipe cannot seek. The engine needs seeking for rewind, CUE windows and track jumps, so those
//! files fail at the first seek instead of playing half-broken.

use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;

use audioflow_engine::source::ReadSeek;
use jni::objects::{JObject, JValue};
use jni::JavaVM;

/// Open a document URI as a seekable file, boxed so it can be installed as the engine's opener.
pub fn open(uri: &str) -> io::Result<Box<dyn ReadSeek>> {
    let ctx = ndk_context::android_context();
    // SAFETY: `ndk_context` is populated by tao/tauri before the engine starts; the VM and the
    // application context outlive this call.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| io::Error::other(format!("no JavaVM: {e}")))?;
    let context_ptr = ctx.context();
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| io::Error::other(format!("attach JNI thread: {e}")))?;

    let fd = match open_fd(&mut env, context_ptr, uri) {
        Ok(fd) => fd,
        Err(e) => {
            // `ContentResolver` reports a missing grant as a Java `SecurityException`. The jni crate
            // hands it back as an error but leaves the exception pending on the thread, and a
            // pending exception makes the JVM abort the whole process when this thread detaches.
            // Clear it, then report it as an ordinary error the deck can show in a toast.
            let _ = env.exception_clear();
            return Err(io::Error::other(format!(
                "{uri}: {e} (the provider may not grant this app access)"
            )));
        }
    };

    // SAFETY: `detachFd` transferred ownership of this descriptor to us; `File` is now the only
    // owner and will close it on drop.
    let file = unsafe { File::from_raw_fd(fd) };
    Ok(Box::new(file))
}

fn open_fd(
    env: &mut jni::JNIEnv<'_>,
    context_ptr: *mut std::ffi::c_void,
    uri: &str,
) -> jni::errors::Result<i32> {
    // SAFETY: the context is a JNI global reference owned by ndk-context. Using it as a borrowed
    // object here neither deletes it nor takes ownership.
    let context = unsafe { JObject::from_raw(context_ptr.cast()) };

    let resolver = env
        .call_method(
            &context,
            "getContentResolver",
            "()Landroid/content/ContentResolver;",
            &[],
        )?
        .l()?;

    let uri_string = env.new_string(uri)?;
    let uri_object = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&JObject::from(uri_string))],
        )?
        .l()?;

    let mode = env.new_string("r")?;
    let descriptor = env
        .call_method(
            &resolver,
            "openFileDescriptor",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
            &[
                JValue::Object(&uri_object),
                JValue::Object(&JObject::from(mode)),
            ],
        )?
        .l()?;
    if descriptor.is_null() {
        return Err(jni::errors::Error::NullPtr(
            "openFileDescriptor returned null",
        ));
    }

    // `detachFd` sets the descriptor inside the Java object to -1, so the Java side will not close
    // it later (no double close) and the number below is ours to wrap in a `File`.
    env.call_method(&descriptor, "detachFd", "()I", &[])?.i()
}
