//! Checks run before the phone is answered that an app is open: the app
//! accepts on its loopback port, accepts on no other address, and its first
//! page loads and permits framing by tunel.
//!
//! Every request here is bounded by [`APP_PROBE_TIMEOUT`] for its connect,
//! write and read together, so an app that accepts and then sends nothing
//! delays the open by one timeout, not indefinitely. The phone's deadline for
//! an open (`appOpenTimeoutMs`) is sized from this constant.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpStream};
use std::time::{Duration, Instant};

use proto::app::AppRefusal;

/// The most one probe request may take, connect to last byte read.
pub const APP_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The interval between connection attempts to a starting app.
pub const READY_POLL: Duration = Duration::from_millis(50);

/// The most redirects the entry check follows. `app_guide.md` states this
/// number to residents.
pub const MAX_REDIRECTS: usize = 3;

/// The most of a response's head the entry check reads.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Waits until `127.0.0.1:<port>` accepts a connection.
///
/// `Exited` once `alive()` turns false with nothing listening, `Superseded`
/// once `cancelled()`, and `NotReady` at the deadline.
pub fn wait_ready(
    port: u16,
    deadline: Duration,
    alive: impl Fn() -> bool,
    cancelled: impl Fn() -> bool,
) -> Result<(), AppRefusal> {
    wait_ready_by(port, deadline, &Instant::now, alive, cancelled)
}

/// [`wait_ready`] reading time from `clock`, so a supervisor whose clock a
/// test drives passes the deadline when the test says so.
pub(crate) fn wait_ready_by(
    port: u16,
    deadline: Duration,
    clock: &dyn Fn() -> Instant,
    alive: impl Fn() -> bool,
    cancelled: impl Fn() -> bool,
) -> Result<(), AppRefusal> {
    let until = clock() + deadline;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    loop {
        if cancelled() {
            return Err(AppRefusal::Superseded);
        }
        if TcpStream::connect_timeout(&addr, APP_PROBE_TIMEOUT).is_ok() {
            return Ok(());
        }
        if !alive() {
            return Err(AppRefusal::Exited);
        }
        if clock() >= until {
            return Err(AppRefusal::NotReady);
        }
        std::thread::sleep(READY_POLL);
    }
}

/// Whether anything accepts on `port` at an IPv4 or IPv6 address of this host
/// other than loopback. An app listening there is reachable from the home
/// network without passing through tunel.
///
/// All addresses are tried concurrently, so the check takes at most one
/// [`APP_PROBE_TIMEOUT`] however many addresses the host has. The phone's
/// open deadline counts it as one timeout.
pub fn listens_beyond_loopback(port: u16) -> bool {
    let addrs: Vec<SocketAddr> = host_addresses()
        .into_iter()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .map(|ip| match ip {
            Address::V4(v4) => SocketAddr::from((v4, port)),
            Address::V6(v6, scope) => SocketAddr::V6(SocketAddrV6::new(v6, port, 0, scope)),
        })
        .collect();
    any_at_once(&addrs, |addr| {
        TcpStream::connect_timeout(addr, APP_PROBE_TIMEOUT).is_ok()
    })
}

/// Whether `holds` is true of any of `items`, evaluated concurrently on one
/// thread per item, so the call takes as long as the slowest item rather than
/// the sum.
fn any_at_once<T: Sync>(items: &[T], holds: impl Fn(&T) -> bool + Sync) -> bool {
    let holds = &holds;
    std::thread::scope(|scope| {
        let asks: Vec<_> = items
            .iter()
            .map(|item| scope.spawn(move || holds(item)))
            .collect();
        // Every thread is joined before any result is read, so a panic in one
        // is propagated to the caller rather than lost.
        let answers: Vec<bool> = asks
            .into_iter()
            .map(|ask| ask.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .collect();
        answers.into_iter().any(|accepts| accepts)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Address {
    V4(Ipv4Addr),
    /// The scope id is required to connect to a link-local address.
    V6(Ipv6Addr, u32),
}

impl Address {
    fn is_loopback(&self) -> bool {
        match self {
            Address::V4(a) => a.is_loopback(),
            Address::V6(a, _) => a.is_loopback(),
        }
    }

    fn is_unspecified(&self) -> bool {
        match self {
            Address::V4(a) => a.is_unspecified(),
            Address::V6(a, _) => a.is_unspecified(),
        }
    }
}

/// Every IPv4 and IPv6 address on this host's interfaces, once each.
fn host_addresses() -> Vec<Address> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` fills `head` with a list this function frees below
    // and does not use afterwards.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "the host's addresses could not be listed; no address beyond loopback was checked"
        );
        return out;
    }
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a node of the list `getifaddrs` returned.
        let ifa = unsafe { &*cursor };
        cursor = ifa.ifa_next;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose family
        // says which concrete type it is.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        let address = match family {
            libc::AF_INET => {
                // SAFETY: the family is AF_INET, so this is a sockaddr_in.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                Address::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)))
            }
            libc::AF_INET6 => {
                // SAFETY: the family is AF_INET6, so this is a sockaddr_in6.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                Address::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr), sin6.sin6_scope_id)
            }
            _ => continue,
        };
        if !out.contains(&address) {
            out.push(address);
        }
    }
    // SAFETY: `head` came from a successful `getifaddrs` and is freed once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// Whether the host has any address beyond loopback. Tests skip, and say so,
/// when it has none.
#[cfg(test)]
fn has_address_beyond_loopback() -> bool {
    host_addresses()
        .iter()
        .any(|a| !a.is_loopback() && !a.is_unspecified())
}

/// Loads the app's first page as the relay will deliver it, and checks
/// whether its headers permit tunel to frame it.
///
/// `GET /` with the app's public `Host`, no `Origin`, `Connection: close`, and
/// `X-Tunel-Probe: 1` so a static app does not spend its one clearing page
/// (see [`crate::app::static_server`]) on this request.
/// At most [`MAX_REDIRECTS`] redirects are followed, each relative or on
/// `app_origin`; one anywhere else is `EntryFailed`, as is a final answer that
/// is not 2xx. A 2xx page carrying `X-Frame-Options`, or a `frame-ancestors`
/// that lists none of tunel's origin, `*`, `https:` or `https://<host>:*`,
/// is `RefusesFraming`.
pub fn check_entry(port: u16, app_origin: &str, tunel_origin: &str) -> Result<(), AppRefusal> {
    let Some(host) = authority_of(app_origin) else {
        tracing::warn!(
            app_origin,
            "an app's origin names no host; its entry was not checked"
        );
        return Err(AppRefusal::EntryFailed);
    };
    let mut path = "/".to_string();
    for _ in 0..=MAX_REDIRECTS {
        let response = match get(port, host, &path) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(port, path, error = %e, "an app's entry did not answer");
                return Err(AppRefusal::EntryFailed);
            }
        };
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            let Some(next) = response
                .header("location")
                .and_then(|location| redirect_target(&path, location, app_origin))
            else {
                tracing::warn!(
                    port,
                    path,
                    location = response.header("location").unwrap_or(""),
                    "an app's entry redirected off the app"
                );
                return Err(AppRefusal::EntryFailed);
            };
            path = next;
            continue;
        }
        if !(200..300).contains(&response.status) {
            tracing::warn!(
                port,
                path,
                status = response.status,
                "an app's entry did not load"
            );
            return Err(AppRefusal::EntryFailed);
        }
        return framing_allowed(&response, app_origin, tunel_origin);
    }
    tracing::warn!(
        port,
        "an app's entry redirected more than {MAX_REDIRECTS} times"
    );
    Err(AppRefusal::EntryFailed)
}

fn framing_allowed(
    response: &Response,
    app_origin: &str,
    tunel_origin: &str,
) -> Result<(), AppRefusal> {
    if response.header("x-frame-options").is_some() {
        return Err(AppRefusal::RefusesFraming);
    }
    let host = host_of(app_origin).unwrap_or_default();
    let tunel = tunel_origin.trim_end_matches('/').to_ascii_lowercase();
    let any_port = format!("https://{}:*", host.to_ascii_lowercase());
    // Browsers enforce each policy header separately, so one refusing policy
    // refuses framing.
    for policy in response.headers_named("content-security-policy") {
        for directive in policy.split(';') {
            let mut words = directive.split_ascii_whitespace();
            if !words
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
            {
                continue;
            }
            let lists_tunel = words.any(|source| {
                let source = source.trim_end_matches('/').to_ascii_lowercase();
                source == tunel || source == "*" || source == "https:" || source == any_port
            });
            if !lists_tunel {
                return Err(AppRefusal::RefusesFraming);
            }
        }
    }
    Ok(())
}

/// `host:port` of an `https://` origin.
fn authority_of(origin: &str) -> Option<&str> {
    let rest = origin.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    (!authority.is_empty()).then_some(authority)
}

/// The host of an `https://` origin, without its port.
fn host_of(origin: &str) -> Option<&str> {
    let authority = authority_of(origin)?;
    if authority.starts_with('[') {
        return authority.find(']').map(|end| &authority[..=end]);
    }
    authority.split(':').next()
}

/// The path a redirect leads to, when it stays on the app.
fn redirect_target(current: &str, location: &str, app_origin: &str) -> Option<String> {
    let location = location.trim();
    let absolute = location
        .strip_prefix("//")
        .map(|rest| format!("https://{rest}"))
        .or_else(|| location.contains("://").then(|| location.to_string()));
    if let Some(url) = absolute {
        let origin = app_origin.trim_end_matches('/');
        let rest = url.get(..origin.len()).and_then(|head| {
            head.eq_ignore_ascii_case(origin)
                .then(|| &url[origin.len()..])
        })?;
        return match rest.chars().next() {
            None => Some("/".to_string()),
            Some('/') => Some(rest.to_string()),
            Some('?') => Some(format!("/{rest}")),
            _ => None,
        };
    }
    if location.starts_with('/') {
        return Some(location.to_string());
    }
    if location.is_empty() {
        return None;
    }
    // Relative to the directory of the current path.
    let dir = current.rsplit_once('/').map_or("", |(dir, _)| dir);
    Some(format!("{dir}/{location}"))
}

struct Response {
    status: u16,
    /// Names lowercased.
    headers: Vec<(String, String)>,
}

impl Response {
    fn header<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        self.headers_named(name).next()
    }

    fn headers_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One `GET`, read as far as the end of the response's head, the whole
/// exchange inside [`APP_PROBE_TIMEOUT`].
fn get(port: u16, host: &str, path: &str) -> std::io::Result<Response> {
    let until = Instant::now() + APP_PROBE_TIMEOUT;
    let left = || {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the probe ran out of time",
            ))
        } else {
            Ok(left)
        }
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&addr, left()?)?;
    stream.set_write_timeout(Some(left()?))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: tunel\r\nAccept: text/html,*/*\r\nX-Tunel-Probe: 1\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = find_head_end(&head) {
            head.truncate(end);
            break;
        }
        if head.len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the response head is too long",
            ));
        }
        stream.set_read_timeout(Some(left()?))?;
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the connection closed before the response head ended",
            ));
        }
        head.extend_from_slice(&buf[..n]);
    }
    parse_head(&String::from_utf8_lossy(&head))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not an HTTP response"))
}

fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_head(head: &str) -> Option<Response> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.split_ascii_whitespace();
    if !parts.next()?.starts_with("HTTP/1.") {
        return None;
    }
    let status = parts.next()?.parse().ok()?;
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    Some(Response { status, headers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const APP: &str = "https://10.7.0.1:8612";
    const TUNEL: &str = "https://10.7.0.1:8443";

    /// A one-shot HTTP peer answering every connection with `response`.
    fn answering(response: &'static str) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 4096];
                let mut seen = Vec::new();
                while find_head_end(&seen).is_none() {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(response.as_bytes());
            }
        });
        port
    }

    #[test]
    fn x_frame_options_refuses_framing() {
        let port = answering("HTTP/1.1 200 OK\r\nX-Frame-Options: SAMEORIGIN\r\n\r\n");
        assert_eq!(
            check_entry(port, APP, TUNEL),
            Err(AppRefusal::RefusesFraming)
        );
    }

    #[test]
    fn frame_ancestors_none_refuses_framing() {
        let port =
            answering("HTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors 'none'\r\n\r\n");
        assert_eq!(
            check_entry(port, APP, TUNEL),
            Err(AppRefusal::RefusesFraming)
        );
    }

    #[test]
    fn frame_ancestors_naming_tunel_is_allowed() {
        let port = answering(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy: default-src 'self'; frame-ancestors https://10.7.0.1:8443\r\n\r\n",
        );
        assert_eq!(check_entry(port, APP, TUNEL), Ok(()));
    }

    #[test]
    fn a_page_with_no_framing_headers_is_allowed() {
        let port = answering("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        assert_eq!(check_entry(port, APP, TUNEL), Ok(()));
    }

    #[test]
    fn a_peer_that_never_answers_is_bounded_by_the_probe_timeout() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // The connection is accepted and held open without a response.
        let held = std::thread::spawn(move || listener.accept().map(|(s, _)| s));
        let began = Instant::now();
        assert_eq!(check_entry(port, APP, TUNEL), Err(AppRefusal::EntryFailed));
        let took = began.elapsed();
        assert!(
            took < APP_PROBE_TIMEOUT + Duration::from_secs(1),
            "a silent peer held the entry check for {took:?}"
        );
        drop(held);
    }

    #[test]
    fn a_listener_on_every_address_listens_beyond_loopback() {
        if !has_address_beyond_loopback() {
            println!("skipped: this host has no address beyond loopback to connect to");
            return;
        }
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listens_beyond_loopback(port));
    }

    #[test]
    fn a_loopback_listener_does_not_listen_beyond_loopback() {
        if !has_address_beyond_loopback() {
            println!("skipped: this host has no address beyond loopback to connect to");
            return;
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!listens_beyond_loopback(port));
    }

    #[test]
    fn the_addresses_beyond_loopback_are_tried_at_once() {
        // Each call waits until all calls are in flight. That happens only when
        // they run concurrently. Run sequentially, the first call never returns.
        let items = [0, 1, 2];
        let in_flight = std::sync::atomic::AtomicUsize::new(0);
        let any = any_at_once(&items, |item| {
            in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            proto::testing::wait("every address to be asked at once", || {
                let n = in_flight.load(std::sync::atomic::Ordering::SeqCst);
                Ok((n == items.len()).then_some(()))
            });
            *item == 2
        });
        assert!(any, "an address that accepts was not reported");
    }

    #[test]
    fn a_redirect_stays_on_the_app_or_is_refused() {
        assert_eq!(redirect_target("/", "/app", APP).as_deref(), Some("/app"));
        assert_eq!(
            redirect_target("/", "https://10.7.0.1:8612/app", APP).as_deref(),
            Some("/app")
        );
        assert_eq!(redirect_target("/a/b", "c", APP).as_deref(), Some("/a/c"));
        assert_eq!(redirect_target("/", "https://10.7.0.1:8613/", APP), None);
        assert_eq!(redirect_target("/", "http://10.7.0.1:8612/", APP), None);
        assert_eq!(redirect_target("/", "//elsewhere/", APP), None);
        assert_eq!(redirect_target("/", "https://10.7.0.1:86120/", APP), None);
    }
}
