use super::parent_dir;
use crate::lockfile::{self, FileLock};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The writing end of the self-pipe a stop signal is delivered on, or `-1`
/// before the pipe exists.
///
/// It is a `static` because a signal handler takes no argument and can
/// capture nothing. [`install_stop_signals`] writes it, and the handler and
/// [`WakeOnDrop`] read it.
static STOP_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The signal handler, the only code that runs in signal context.
///
/// **It calls `write` and nothing else.** A handler runs between two
/// instructions of the thread it interrupted, so it may call only
/// async-signal-safe functions. Allocating, locking or logging here can
/// deadlock against the interrupted thread. The self-pipe moves the
/// *response* to a signal onto an ordinary thread, where those calls are
/// allowed.
extern "C" fn on_stop_signal(_sig: libc::c_int) {
    wake_stop_wait();
}

/// Writes one byte to the self-pipe, if the pipe exists. It is
/// async-signal-safe, so the signal handler and ordinary code both call it.
fn wake_stop_wait() {
    let fd = STOP_WRITE_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    let byte = *b"x";
    // The result is ignored. A full pipe means a stop byte is already
    // pending, which is the state the write was meant to produce, and code
    // running in a signal handler cannot act on any other error.
    unsafe { libc::write(fd, byte.as_ptr() as *const libc::c_void, 1) };
}

/// Sets its flag and wakes [`wait_for_stop_signal`] when the thread holding
/// the value ends, by return or by panic. `Drop` also runs while a panic
/// unwinds, so a link loop that panics does not leave the daemon running with
/// no link.
pub(super) struct WakeOnDrop(pub(super) Arc<AtomicBool>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        wake_stop_wait();
    }
}

/// Installs SIGTERM and SIGINT handlers that write to a self-pipe, and returns
/// the pipe's reading end.
///
/// The daemon uses a self-pipe rather than an async runtime's signal support
/// because `tunel-cp` starts no async runtime at all. Starting one only to
/// receive a signal would put a scheduler under a daemon built from threads.
///
/// **`SA_RESETHAND`** returns the disposition to the default after the first
/// delivery. A second SIGTERM (systemd's, if the drain outlasts
/// `TimeoutStopSec`, or a second Ctrl-C at a keyboard) then ends the process
/// at once, instead of reaching a handler whose reader is already busy.
/// `SA_RESTART` makes an interrupted blocking read, including the one in
/// [`wait_for_stop_signal`], resume rather than fail under every signal the
/// process receives.
pub(super) fn install_stop_signals() -> anyhow::Result<libc::c_int> {
    let mut fds = [0 as libc::c_int; 2];
    // The pipe is close-on-exec because this daemon spawns residents, and a
    // resident that inherited it could hold the descriptor open and write
    // to it.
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
            // Any result other than an error ends the wait. One byte is a stop
            // request, and end-of-file means the writing end is closed and no
            // byte can arrive.
            return;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Takes an exclusive `flock` on the `.pid` file beside the socket. The socket
/// path cannot prove ownership, because an `AF_UNIX` path can be unlinked
/// while a daemon still listens on it. The kernel releases the `flock` when
/// its holder exits, so a held lock means a live daemon and an unlocked file
/// is stale.
pub(super) fn singleton_guard(socket: &Path) -> anyhow::Result<FileLock> {
    let path = lockfile::sibling(socket, ".pid");
    let lock = lockfile::exclusive(&path, false).map_err(|err| {
        anyhow::anyhow!(
            "another tunel-cp daemon already owns {} ({err}); \
             refusing to start a second one",
            socket.display()
        )
    })?;
    // The `.pid` file's contents, which one-shot commands read as the rollout
    // proof for admission, stay unchanged until startup holds the exclusive
    // process-admission lock. One-shot commands admitted earlier may still be
    // reading them.
    Ok(lock)
}

/// Returns the path of this program, which a static app runs as
/// `tunel-cp serve-static`.
///
/// When a deploy has replaced the binary under a running daemon, the path
/// reads back with ` (deleted)` appended. The path without the suffix is the
/// replacement, which is the program the deploy installed.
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
    // Unlinking is safe only because the caller already holds the singleton
    // lock, which proves no live daemon owns the path.
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    // Mode 0600 refuses other accounts. The launcher's peer verification
    // separately matches a same-UID resident connection to its recorded
    // launch identity.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

/// Returns the daemon's account name and home directory, which hold resident
/// credentials and transcripts. `USER` and `HOME` are used when both are set
/// and `HOME` is absolute.
pub(super) fn invoking_user() -> anyhow::Result<(String, PathBuf)> {
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty());
    let home = std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .filter(|h| h.is_absolute());
    match (user, home) {
        (Some(user), Some(home)) => Ok((user, home)),
        // Otherwise the passwd entry for the real uid, which does not depend
        // on the environment.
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
