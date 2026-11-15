use super::parent_dir;
use crate::lockfile::{self, FileLock};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The writing end of the self-pipe a stop signal is delivered on, or `-1`
/// before one exists.
///
/// A `static` because a signal handler takes no argument and can capture
/// nothing. Written by [`install_stop_signals`], read by the handler and by
/// [`WakeOnDrop`].
static STOP_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The whole of what runs in signal context.
///
/// **`write` and nothing else.** A handler runs between two instructions of
/// whatever thread it interrupted, so it may call only async-signal-safe
/// functions: allocating, locking, or logging from here can deadlock against
/// the very thread it stopped. The self-pipe exists so that the *response* to
/// a signal happens on an ordinary thread, where all of that is allowed.
extern "C" fn on_stop_signal(_sig: libc::c_int) {
    wake_stop_wait();
}

/// One byte down the self-pipe, if there is one. Safe to call from a signal
/// handler and from ordinary code alike.
fn wake_stop_wait() {
    let fd = STOP_WRITE_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    let byte = *b"x";
    // A full pipe means a stop is already pending, which is the state this
    // was trying to reach; nothing here can act on an error anyway.
    unsafe { libc::write(fd, byte.as_ptr() as *const libc::c_void, 1) };
}

/// Wakes [`wait_for_stop_signal`] when the thread holding it ends, however it
/// ends — a `Drop` runs on the unwind of a panic as well as on a return, and a
/// link loop that panicked must not leave the daemon up with no link.
pub(super) struct WakeOnDrop(pub(super) Arc<AtomicBool>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        wake_stop_wait();
    }
}

/// Points SIGTERM and SIGINT at a self-pipe and answers with its reading end.
///
/// A self-pipe rather than a runtime's signal support: `tunel-cp` starts no
/// async runtime at all, and starting one to notice a signal would put a
/// scheduler underneath a daemon built out of threads.
///
/// **`SA_RESETHAND`**: the disposition returns to the default after the first
/// delivery, so a second SIGTERM — systemd's, if the drain outlives
/// `TimeoutStopSec`, or a second Ctrl-C at a keyboard — ends the process
/// outright instead of being swallowed by a handler whose reader is already
/// busy. `SA_RESTART` so the blocking read below resumes rather than failing
/// under every signal the process takes.
pub(super) fn install_stop_signals() -> anyhow::Result<libc::c_int> {
    let mut fds = [0 as libc::c_int; 2];
    // Close-on-exec: this daemon spawns residents, and a pipe inherited by one
    // is a descriptor it can hold open and write to.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(anyhow::Error::new(std::io::Error::last_os_error())
            .context("opening the pipe a stop signal is delivered on"));
    }
    STOP_WRITE_FD.store(fds[1], Ordering::SeqCst);
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_stop_signal as *const () as usize;
    action.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
    unsafe { libc::sigemptyset(&mut action.sa_mask) };
    for signal in [libc::SIGTERM, libc::SIGINT] {
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(anyhow::Error::new(std::io::Error::last_os_error())
                .context(format!("installing the handler for signal {signal}")));
        }
    }
    Ok(fds[0])
}

/// Blocks until a stop signal arrives, or until the link loop ends.
pub(super) fn wait_for_stop_signal(read_fd: libc::c_int) {
    let mut byte = [0u8; 1];
    loop {
        let n = unsafe { libc::read(read_fd, byte.as_mut_ptr() as *mut libc::c_void, 1) };
        if n != -1 {
            // Any answer other than an error is the end of the wait: one byte
            // is a stop, and end-of-file means the writing end is gone and no
            // byte will ever come.
            return;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Claims a sibling pidfile lock because an `AF_UNIX` path can be unlinked while
/// live; kernel-released `flock` distinguishes live ownership from stale files.
pub(super) fn singleton_guard(socket: &Path) -> anyhow::Result<FileLock> {
    let path = lockfile::sibling(socket, ".pid");
    let lock = lockfile::exclusive(&path, false).map_err(|err| {
        anyhow::anyhow!(
            "another tunel-cp daemon already owns {} ({err}); \
             refusing to start a second one",
            socket.display()
        )
    })?;
    // Leave the previous proof intact until startup owns the opposing
    // process-admission guard. Admitted one-shots may still be resolving.
    Ok(lock)
}

/// This program, which a static app runs as `tunel-cp serve-static`.
///
/// A binary replaced under a running daemon reads back with ` (deleted)`
/// appended; the path without it is the replacement, which is the same
/// program a deploy meant to run.
pub(super) fn tunel_cp_bin() -> PathBuf {
    match std::env::current_exe() {
        Ok(path) => {
            let text = path.to_string_lossy();
            match text.strip_suffix(" (deleted)") {
                Some(live) => PathBuf::from(live),
                None => path,
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "this program's own path could not be read; a static app runs `tunel-cp` from PATH");
            PathBuf::from("tunel-cp")
        }
    }
}

pub(super) fn bind_adapter_socket(path: &Path) -> anyhow::Result<UnixListener> {
    if let Some(parent) = parent_dir(path) {
        std::fs::create_dir_all(parent)?;
    }
    // Unlink only after the singleton lock proves no live daemon owns the path.
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    // Mode 0600 excludes other accounts; launcher peer verification separately
    // binds a same-UID resident connection to its recorded launch identity.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

/// Daemon account and home, which hold resident credentials and transcripts.
pub(super) fn invoking_user() -> anyhow::Result<(String, PathBuf)> {
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty());
    let home = std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .filter(|h| h.is_absolute());
    match (user, home) {
        (Some(user), Some(home)) => Ok((user, home)),
        // Passwd lookup is the environment-independent account fallback.
        _ => passwd_entry(),
    }
}

fn passwd_entry() -> anyhow::Result<(String, PathBuf)> {
    use std::os::unix::ffi::OsStringExt as _;
    // Copy `getpwuid` data before another call can reuse its static storage.
    let uid = unsafe { libc::getuid() };
    let pw = unsafe { libc::getpwuid(uid) };
    if pw.is_null() {
        anyhow::bail!("neither USER nor HOME is set and uid {uid} has no passwd entry");
    }
    let (name, dir) = unsafe {
        (
            std::ffi::CStr::from_ptr((*pw).pw_name).to_bytes().to_vec(),
            std::ffi::CStr::from_ptr((*pw).pw_dir).to_bytes().to_vec(),
        )
    };
    Ok((
        String::from_utf8(name)?,
        PathBuf::from(std::ffi::OsString::from_vec(dir)),
    ))
}
