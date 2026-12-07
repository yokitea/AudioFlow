//! Android SAF bridge. Rust stays the owner of bytes and tags; Java/Kotlin only
//! opens a document and enumerates a tree.
//!
//! Every JNI call clears a pending exception before returning: leaving one behind
//! kills the thread when it detaches from the JVM.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::FromRawFd;
use std::sync::Mutex;

use audioflow_engine::source::ReadSeek;
use jni::errors::{Error as JError, Result as JResult};
use jni::objects::{JClass, JObject, JString};
use jni::sys::jobject;
use jni::{jni_sig, jni_str, Env, EnvUnowned, JavaVM};
use tokio::sync::oneshot;

static TREE_PICK: Mutex<Option<oneshot::Sender<String>>> = Mutex::new(None);
/// Global ref to the Kotlin `SafBridge` object, handed over at registration.
/// Calling methods on it avoids resolving app classes from a native thread,
/// which `FindClass` and the context class loader both fail to do.
/// Stored as `usize` because a raw `jobject` pointer is not `Send`.
static BRIDGE: Mutex<Option<usize>> = Mutex::new(None);

fn io_err(e: JError) -> io::Error {
    io::Error::new(io::ErrorKind::Other, e)
}

fn jcheck(env: &mut Env<'_>) -> JResult<()> {
    if env.exception_check() {
        let _ = env.exception_describe();
        env.exception_clear();
        // The variant is not important; clearing the exception is what keeps the
        // JVM from aborting the thread on detach.
        Err(JError::WrongObjectType)
    } else {
        Ok(())
    }
}

pub(crate) fn attach<T>(f: impl FnOnce(&mut Env<'_>) -> JResult<T>) -> io::Result<T> {
    let ctx = ndk_context::android_context();
    if ctx.vm().is_null() || ctx.context().is_null() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "Android JNI context is not initialized",
        ));
    }
    // SAFETY: the pointers come from ndk-glue/Tauri and stay valid for process life.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) };
    vm.attach_current_thread(f).map_err(io_err)
}

/// Install the opener before any engine thread starts. Desktop keeps the default.
pub fn install() {
    audioflow_engine::source::set_opener(open);
}

/// `content://` documents go through ContentResolver; ordinary paths keep the
/// desktop behaviour. This is the single engine byte door.
pub fn open(path: &str) -> io::Result<Box<dyn ReadSeek>> {
    if !path.starts_with("content://") {
        return Ok(Box::new(File::open(path)?));
    }
    let (fd, start, len) = open_fd(path)?;
    // SAFETY: detachFd() transfers ownership of a valid file descriptor to us.
    let file = unsafe { File::from_raw_fd(fd) };
    Ok(Box::new(SafReader {
        file,
        start,
        len,
        pos: 0,
    }))
}

fn open_fd(uri: &str) -> io::Result<(i32, u64, Option<u64>)> {
    attach(|env| {
        let cls = bridge_class(env)?;
        let uri_str = env.new_string(uri)?;
        let obj = env
            .call_static_method(
                cls,
                jni_str!("openFd"),
                jni_sig!("(Ljava/lang/String;)[J"),
                &[(&uri_str).into()],
            )?
            .l()?;
        jcheck(env)?;
        if obj.is_null() {
            return Err(JError::NullPtr("SafBridge.openFd returned null"));
        }
        let arr = unsafe { jni::objects::JLongArray::from_raw(env, obj.into_raw()) };
        let mut values = [0i64; 3];
        arr.get_region(env, 0, &mut values)?;
        jcheck(env)?;
        Ok((
            values[0] as i32,
            values[1].max(0) as u64,
            if values[2] < 0 {
                None
            } else {
                Some(values[2] as u64)
            },
        ))
    })
}

/// A detached fd starts at the *file* beginning; SAF assets can begin at an
/// offset inside it. Reads and seeks are relative to the asset, not the file.
struct SafReader {
    file: File,
    start: u64,
    len: Option<u64>,
    pos: u64,
}

impl SafReader {
    fn remaining(&self) -> Option<usize> {
        self.len.map(|n| (n.saturating_sub(self.pos)) as usize)
    }
}

impl Read for SafReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cap = self.remaining().unwrap_or(buf.len());
        if cap == 0 {
            return Ok(0);
        }
        let take = buf.len().min(cap);
        let n = self.file.read(&mut buf[..take])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SafReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let base = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
            SeekFrom::End(n) => match self.len {
                Some(len) => len as i128 + n as i128,
                None => return Err(io::Error::new(io::ErrorKind::Unsupported, "unknown length")),
            },
        };
        if base < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        let logical = base as u64;
        self.file.seek(SeekFrom::Start(self.start + logical))?;
        self.pos = logical;
        Ok(logical)
    }
}

fn bridge_object<'local>(env: &mut Env<'local>) -> JResult<JObject<'local>> {
    let raw = *BRIDGE.lock().unwrap();
    match raw {
        // SAFETY: this is a global reference owned by the Kotlin singleton.
        Some(r) => Ok(unsafe { JObject::from_raw(env, r as jobject) }),
        None => Err(JError::NullPtr("SafBridge is not registered")),
    }
}

/// The Kotlin methods carry `@JvmStatic`, so they are static on this class.
fn bridge_class<'local>(env: &mut Env<'local>) -> JResult<JClass<'local>> {
    let bridge = bridge_object(env)?;
    env.get_object_class(&bridge)
}

/// Kotlin hands over its `SafBridge` singleton once the Activity exists.
#[no_mangle]
pub extern "system" fn Java_app_audioflow_deck_SafBridge_registerBridge<'local>(
    mut unowned: EnvUnowned<'local>,
    _class: JObject<'local>,
    bridge: JObject<'local>,
) {
    use jni::errors::ThrowRuntimeExAndDefault;

    let outcome = unowned.with_env(|env| -> JResult<()> {
        let global = env.new_global_ref(&bridge)?;
        *BRIDGE.lock().unwrap() = Some(global.into_raw() as usize);
        Ok(())
    });
    let _: () = outcome.resolve::<ThrowRuntimeExAndDefault>();
}

pub fn pick_tree() -> io::Result<()> {
    let result = attach(|env| {
        let bridge = bridge_class(env)?;
        env.call_static_method(bridge, jni_str!("pickTree"), jni_sig!("()V"), &[])?;
        jcheck(env)
    });
    match &result {
        Ok(()) => log::info!("SAF: pickTree requested"),
        Err(e) => log::error!("SAF: pickTree failed: {e}"),
    }
    result
}

pub fn has_permission(uri: &str) -> io::Result<bool> {
    attach(|env| {
        let bridge = bridge_class(env)?;
        let s = env.new_string(uri)?;
        let ok = env.call_static_method(
            bridge,
            jni_str!("hasPermission"),
            jni_sig!("(Ljava/lang/String;)Z"),
            &[(&s).into()],
        )?;
        jcheck(env)?;
        Ok(ok.z()?)
    })
}

/// Recursive document list as JSON: `uri`, `name`, `parent`, `size`, `mime`, `dir`.
pub fn list_tree(uri: &str) -> io::Result<String> {
    attach(|env| {
        let bridge = bridge_class(env)?;
        let s = env.new_string(uri)?;
        let obj = env
            .call_static_method(
                bridge,
                jni_str!("listTree"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                &[(&s).into()],
            )?
            .l()?;
        jcheck(env)?;
        if obj.is_null() {
            return Ok(String::new());
        }
        let raw = obj.into_raw();
        let string = unsafe { JString::from_raw(env, raw) };
        let value = string.to_string();
        jcheck(env)?;
        Ok(value)
    })
}

/// Called by Kotlin when the tree picker finishes. Empty string means cancelled.
#[no_mangle]
pub extern "system" fn Java_app_audioflow_deck_SafBridge_onTreePicked<'local>(
    mut unowned: EnvUnowned<'local>,
    _class: JObject<'local>,
    uri: JObject<'local>,
) {
    use jni::errors::ThrowRuntimeExAndDefault;

    let outcome = unowned.with_env(|env| -> JResult<String> {
        if uri.is_null() {
            Ok(String::new())
        } else {
            let raw = uri.into_raw();
            let string = unsafe { JString::from_raw(env, raw) };
            Ok(string.to_string())
        }
    });
    let value: String = outcome.resolve::<ThrowRuntimeExAndDefault>();
    let _ = unowned.with_env(|env| -> JResult<()> {
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        Ok(())
    });
    if let Some(tx) = TREE_PICK.lock().unwrap().take() {
        let _ = tx.send(value);
    }
}

/// Arm the picker callback slot. A stale second result cannot complete an old request.
pub fn arm_pick(tx: oneshot::Sender<String>) {
    *TREE_PICK.lock().unwrap() = Some(tx);
}
