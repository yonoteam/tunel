//! Find the daemon's end of a loopback connection in this process and read
//! its `TCP_NODELAY`, so a test checks the socket option without timing.

use std::net::SocketAddr;
use std::os::fd::RawFd;

fn name(fd: RawFd, peer: bool) -> Option<SocketAddr> {
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let at = &mut storage as *mut _ as *mut libc::sockaddr;
    let rc = unsafe {
        if peer {
            libc::getpeername(fd, at, &mut len)
        } else {
            libc::getsockname(fd, at, &mut len)
        }
    };
    if rc != 0 || storage.ss_family as i32 != libc::AF_INET {
        return None;
    }
    let v4 = unsafe { &*(&storage as *const _ as *const libc::sockaddr_in) };
    Some(SocketAddr::from((
        u32::from_be(v4.sin_addr.s_addr).to_be_bytes(),
        u16::from_be(v4.sin_port),
    )))
}

/// `TCP_NODELAY` on the socket whose local end is `server` and whose peer is
/// `client`, or `None` when this process holds no such socket.
pub fn server_side_nodelay(server: SocketAddr, client: SocketAddr) -> Option<bool> {
    for entry in std::fs::read_dir("/proc/self/fd").ok()? {
        let Ok(fd) = entry.ok()?.file_name().to_string_lossy().parse::<RawFd>() else {
            continue;
        };
        if name(fd, false) != Some(server) || name(fd, true) != Some(client) {
            continue;
        }
        let mut on: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_NODELAY,
                &mut on as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 {
            return Some(on != 0);
        }
    }
    None
}
