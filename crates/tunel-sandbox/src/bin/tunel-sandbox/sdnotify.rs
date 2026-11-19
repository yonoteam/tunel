//! sd_notify without libsystemd: one datagram to `$NOTIFY_SOCKET`, and the
//! barrier that tells the sender systemd has processed everything it sent
//! before it. Only the app-shape helper uses it.
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::RawFd;

fn address() -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let path = std::env::var_os("NOTIFY_SOCKET")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "NOTIFY_SOCKET is not set"))?;
    let b = path.as_bytes();
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if b.is_empty() || b.len() >= a.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NOTIFY_SOCKET has a bad length",
        ));
    }
    for (i, c) in b.iter().enumerate() {
        a.sun_path[i] = *c as libc::c_char;
    }
    if b[0] == b'@' {
        a.sun_path[0] = 0; // abstract namespace
    }
    let base = std::mem::size_of::<libc::sa_family_t>();
    Ok((a, (base + b.len()) as libc::socklen_t))
}

fn send_with_fd(msg: &[u8], fd: Option<RawFd>) -> io::Result<()> {
    let (mut addr, len) = address()?;
    unsafe {
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut iov = libc::iovec {
            iov_base: msg.as_ptr() as *mut _,
            iov_len: msg.len(),
        };
        let mut mh: libc::msghdr = std::mem::zeroed();
        mh.msg_name = &mut addr as *mut _ as *mut _;
        mh.msg_namelen = len;
        mh.msg_iov = &mut iov;
        mh.msg_iovlen = 1;
        let mut cbuf = [0u64; 8];
        if let Some(fd) = fd {
            let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
            mh.msg_control = cbuf.as_mut_ptr() as *mut _;
            mh.msg_controllen = space;
            let c = libc::CMSG_FIRSTHDR(&mh);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, fd);
        }
        let r = libc::sendmsg(s, &mh, libc::MSG_NOSIGNAL);
        let e = io::Error::last_os_error();
        libc::close(s);
        if r < 0 {
            return Err(e);
        }
    }
    Ok(())
}

/// Sends one notification message from the calling process.
pub fn send(msg: &str) -> io::Result<()> {
    send_with_fd(msg.as_bytes(), None)
}

/// `BARRIER=1` with a pipe's write end: systemd closes its copy once it has
/// processed every message this process sent before, so the read end sees
/// POLLHUP. Blocks on that signal, with no time limit.
pub fn barrier() -> io::Result<()> {
    let mut p = [0 as RawFd; 2];
    if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let r = send_with_fd(b"BARRIER=1", Some(p[1]));
    unsafe { libc::close(p[1]) };
    if let Err(e) = r {
        unsafe { libc::close(p[0]) };
        return Err(e);
    }
    loop {
        let mut pfd = libc::pollfd {
            fd: p[0],
            events: 0,
            revents: 0,
        };
        let n = unsafe { libc::poll(&mut pfd, 1, -1) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe { libc::close(p[0]) };
            return Err(e);
        }
        if pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            break;
        }
    }
    unsafe { libc::close(p[0]) };
    Ok(())
}
