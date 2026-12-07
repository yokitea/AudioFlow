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
use jni::objects::{JObject, JString};
use jni::sys::{jint, jlong, jobject};
use jni::{jni_sig, jni_str, Env, EnvUnowned, JavaVM};
use tokio::sync::oneshot;

static TREE_PICK: Mutex<Option<oneshot::Sender<String>>> = Mutex::new(None);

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

fn attach<T>(f: impl FnOnce(&mut Env<'_>) -> JResult<T>) -> io::Result<T> {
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

fn context_object<'local>(env: &mut Env<'local>) -> JObject<'local> {
    let raw = ndk_context::android_context().context() as jobject;
    // SAFETY: the Context global ref was created by the Android runtime.
    unsafe { JObject::from_raw(env, raw) }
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
        let uri_str = env.new_string(uri)?;
        let uri_class = env.find_class(jni_str!("android/net/Uri"))?;
        let uri_obj = env
            .call_static_method(
                uri_class,
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[(&uri_str).into()],
            )?
            .l()?;
        jcheck(env)?;

        let ctx = context_object(env);
        let resolver = env
            .call_method(
                &ctx,
                jni_str!("getContentResolver"),
                jni_sig!("()Landroid/content/ContentResolver;"),
                &[],
            )?
            .l()?;
        jcheck(env)?;

        let mode = env.new_string("r")?;
        let afd = env
            .call_method(
                &resolver,
                jni_str!("openFileDescriptor"),
                jni_sig!("(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/res/AssetFileDescriptor;"),
                &[(&uri_obj).into(), (&mode).into()],
            )?
            .l()?;
        jcheck(env)?;

        let fd: jint = env
            .call_method(&afd, jni_str!("detachFd"), jni_sig!("()I"), &[])?
            .i()?;
        let start: jlong = env
            .call_method(&afd, jni_str!("getStartOffset"), jni_sig!("()J"), &[])?
            .j()?;
        let raw_len: jlong = env
            .call_method(&afd, jni_str!("getLength"), jni_sig!("()J"), &[])?
            .j()?;
        jcheck(env)?;

        Ok((
            fd,
            start.max(0) as u64,
            if raw_len < 0 {
                None
            } else {
                Some(raw_len as u64)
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

pub fn pick_tree() -> io::Result<()> {
    attach(|env| {
        let cls = env.find_class(jni_str!("app/audioflow/deck/SafBridge"))?;
        env.call_static_method(cls, jni_str!("pickTree"), jni_sig!("()V"), &[])?;
        jcheck(env)
    })
}

pub fn has_permission(uri: &str) -> io::Result<bool> {
    attach(|env| {
        let cls = env.find_class(jni_str!("app/audioflow/deck/SafBridge"))?;
        let s = env.new_string(uri)?;
        let ok = env.call_static_method(
            cls,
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
        let cls = env.find_class(jni_str!("app/audioflow/deck/SafBridge"))?;
        let s = env.new_string(uri)?;
        let obj = env
            .call_static_method(
                cls,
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

/// Avoid an unused import warning on platforms where jlong is only used in a struct field.
#[allow(dead_code)]
fn _jlong(_x: jlong) {}
