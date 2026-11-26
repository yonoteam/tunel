//! A helper acknowledges an app launch only after the target's `execve`.
//!
//! Before the namespace is created, the sandbox double-forks a helper holding
//! the read end of a close-on-exec pipe and a pidfd for the sandbox. A refusal
//! writes its record into the pipe before exit 70. A successful `execve`
//! closes the write end with nothing written. The helper reads to EOF and
//! sends `READY=1`, `MAINPID=<sandbox pid>` and `NOTIFYACCESS=none` only after
//! confirming that pid is alive and its image is no longer this binary. The
//! message disables further notifications to the unit, which starts with
//! `NotifyAccess=all`.

use std::io::Read;
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::Path;

use crate::{errname, errno, sdnotify, Ctx};

fn helper_main(rfd: RawFd, pidfd: RawFd, pid: i32, own_exe: &Path) -> ! {
    let say = |msg: &str| -> ! {
        eprintln!("tunel-sandbox-helper: {msg}");
        unsafe { libc::_exit(1) };
    };
    let mut f = unsafe { std::fs::File::from_raw_fd(rfd) };
    let mut buf = Vec::new();
    if let Err(e) = f.read_to_end(&mut buf) {
        say(&format!("reading the status pipe: {e}; no READY"));
    }
    if !buf.is_empty() {
        say(&format!(
            "pid {pid} reported a refusal: {}; no READY",
            String::from_utf8_lossy(&buf).trim()
        ));
    }
    // An empty pipe at EOF can also mean a signal killed the sandbox before
    // it wrote a refusal. Check liveness and the image before notifying.
    let exited = || {
        let mut pfd = libc::pollfd {
            fd: pidfd,
            events: libc::POLLIN,
            revents: 0,
        };
        let n = unsafe { libc::poll(&mut pfd, 1, 0) };
        n < 0 || pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
    };
    if exited() {
        say(&format!(
            "pid {pid} has exited before confirmation; no READY"
        ));
    }
    let exe = match std::fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(x) => x,
        Err(e) => say(&format!(
            "readlink /proc/{pid}/exe: {} ({e}); no READY",
            errname(e.raw_os_error().unwrap_or(0))
        )),
    };
    // Replacing the binary on disk appends ` (deleted)` to its exe link.
    // Treat that link, like the plain path, as a sandbox that has not yet
    // called `execve`, and send no READY.
    let mut deleted = own_exe.as_os_str().to_os_string();
    deleted.push(" (deleted)");
    if exe.as_os_str() == own_exe.as_os_str() || exe.as_os_str() == deleted.as_os_str() {
        say(&format!(
            "pid {pid} is still the sandbox image; it died before execve; no READY"
        ));
    }
    // Check liveness again after readlink to rule out pid reuse during the read.
    if exited() {
        say(&format!("pid {pid} exited during confirmation; no READY"));
    }
    if let Err(e) = sdnotify::send(&format!("READY=1\nMAINPID={pid}\nNOTIFYACCESS=none")) {
        say(&format!("notify failed: {e}"));
    }
    if let Err(e) = sdnotify::barrier() {
        say(&format!("barrier failed: {e}"));
    }
    unsafe { libc::_exit(0) };
}

/// Call before unshare so the double-forked helper remains outside the new
/// namespaces. The helper holds the pipe's read end. The returned write end
/// closes on exec.
pub fn spawn(cx: &Ctx, own_exe: &Path) -> RawFd {
    let step = "helper";
    if std::env::var_os("NOTIFY_SOCKET").is_none() {
        cx.fail(step, "NOTIFY_SOCKET", libc::EINVAL);
    }
    let pid = unsafe { libc::getpid() };
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as RawFd;
    if pidfd < 0 {
        cx.fail(step, "pidfd_open", errno());
    }
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        cx.fail(step, "pipe2", errno());
    }
    let a = unsafe { libc::fork() };
    if a < 0 {
        cx.fail(step, "fork", errno());
    }
    if a == 0 {
        let b = unsafe { libc::fork() };
        if b == 0 {
            unsafe { libc::close(fds[1]) };
            helper_main(fds[0], pidfd, pid, own_exe);
        }
        unsafe { libc::_exit(if b < 0 { 1 } else { 0 }) };
    }
    let mut st = 0;
    unsafe { libc::waitpid(a, &mut st, 0) };
    if !(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0) {
        cx.fail(step, "second fork", libc::ECHILD);
    }
    unsafe {
        libc::close(fds[0]);
        libc::close(pidfd);
    }
    fds[1]
}
