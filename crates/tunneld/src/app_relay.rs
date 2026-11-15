//! An app's own origin: a TLS listener on this daemon's host at the app's
//! public port, carrying bytes unchanged to the app's loopback port.
//!
//! Nothing is parsed or rewritten. The relay terminates TLS with the daemon's
//! own certificate and copies both directions; the app speaks HTTP/1.1 to
//! whoever dialled, exactly as it would on loopback. What the relay decides is
//! only *who* may dial (a tunnel peer or loopback) and *which* ports may be
//! listened on at all (the app range).

use proto::app::{app_ports, loopback_port, AppRefusal};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

type PeerCheck = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

/// The relay's own ceiling on a TLS handshake: an admitted peer that connects
/// and sends no ClientHello is dropped after this, rather than holding a
/// descriptor and a task in the daemon that holds every device key. The
/// value is axum-server's default for the HTTPS listener, the same threat on
/// the neighbouring port.
pub const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The relay's own ceiling on connections open at once to one app. Past it a
/// new connection is dropped at accept. A browser opens at most six HTTP/1.1
/// connections to one origin, so an app page loading its assets in parallel
/// uses six, and a few tabs, frames or WebSockets on top stay far below this;
/// what reaches it is a peer opening sockets on purpose, which would otherwise
/// spend the descriptor limit `tunneld` shares with every phone's link.
pub const MAX_RELAYED_CONNECTIONS_PER_PORT: usize = 64;

/// How long a listener waits after a failed accept before the next one. A
/// failure such as running out of descriptors repeats on every call, and
/// retrying at once spins a runtime thread and floods the log; hyper and
/// axum-server pause the same way.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(500);

/// [`RELAY_HANDSHAKE_TIMEOUT`] and [`MAX_RELAYED_CONNECTIONS_PER_PORT`], held
/// per relay set so a test can shorten them.
#[derive(Clone, Copy)]
struct Limits {
    handshake_timeout: Duration,
    max_per_port: usize,
}

/// The listeners for every app currently open, by public port.
pub struct AppRelays {
    bind: IpAddr,
    acceptor: Arc<openssl::ssl::SslAcceptor>,
    ports: RangeInclusive<u16>,
    peer_allowed: PeerCheck,
    limits: Limits,
    /// Each held port's accept task. Aborting it drops the listener and every
    /// relayed connection on that port with it.
    held: Mutex<HashMap<u16, JoinHandle<()>>>,
    /// Ports released whose task may not have been dropped yet. Abort is
    /// asynchronous, so an `ensure` for the same port right after a `release`
    /// (an app restarted on its port) awaits the old task first, or its bind
    /// would meet the listener still being torn down.
    closing: Mutex<HashMap<u16, JoinHandle<()>>>,
    /// One `ensure` at a time, so two for the same port cannot both bind.
    ensuring: tokio::sync::Mutex<()>,
}

impl AppRelays {
    /// Listeners on `bind` (the host of `https_listen`), serving the
    /// certificate and key the HTTPS listener serves, for the ports
    /// [`app_ports`] allows, admitting peers in `<subnet_base>.0/24` or on
    /// loopback.
    pub fn new(
        bind: IpAddr,
        cert_pem: &[u8],
        key_pem: &[u8],
        subnet_base: &str,
    ) -> anyhow::Result<Self> {
        let subnet = parse_subnet_base(subnet_base);
        Ok(Self {
            bind,
            acceptor: Arc::new(acceptor(cert_pem, key_pem)?),
            ports: app_ports(),
            peer_allowed: Arc::new(move |ip| peer_in_subnet_or_loopback(ip, subnet)),
            limits: Limits {
                handshake_timeout: RELAY_HANDSHAKE_TIMEOUT,
                max_per_port: MAX_RELAYED_CONNECTIONS_PER_PORT,
            },
            held: Mutex::new(HashMap::new()),
            closing: Mutex::new(HashMap::new()),
            ensuring: tokio::sync::Mutex::new(()),
        })
    }

    /// Relays on loopback for `ports`, under a certificate made for the
    /// occasion: for a test that builds an [`crate::App`] by hand and must not
    /// touch the compiled app range. Behind `testing`.
    #[cfg(feature = "testing")]
    pub fn for_test(ports: RangeInclusive<u16>) -> Self {
        let ca = crate::provision::generate_ca("127.0.0.1").expect("a test CA");
        let (cert, key) =
            crate::provision::generate_server_cert(&ca, "127.0.0.1").expect("a test cert");
        let mut relays = Self::new(
            IpAddr::from([127, 0, 0, 1]),
            cert.as_bytes(),
            key.as_bytes(),
            "10.7.0",
        )
        .expect("a test acceptor");
        relays.ports = ports;
        relays
    }

    /// Replaces the peer check, so a test on loopback can watch a refused
    /// peer. Behind `testing`: a daemon cannot be built with a wider one.
    #[cfg(feature = "testing")]
    pub fn with_peer_check(
        mut self,
        check: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.peer_allowed = Arc::new(check);
        self
    }

    /// Replaces the handshake window and the per-port ceiling, so a test can
    /// watch both without waiting out the real window or opening the real
    /// number of sockets. Behind `testing`.
    #[cfg(feature = "testing")]
    pub fn with_limits(mut self, handshake_timeout: Duration, max_per_port: usize) -> Self {
        self.limits = Limits {
            handshake_timeout,
            max_per_port,
        };
        self
    }

    /// Listens on `port`, relaying to its loopback port. Idempotent for a
    /// port already held. A port outside the app range is refused without a
    /// bind; a bind that fails (the port is taken) is `PortUnavailable`.
    pub async fn ensure(&self, port: u16) -> Result<(), AppRefusal> {
        if !self.ports.contains(&port) {
            tracing::error!(
                port,
                range = ?self.ports,
                "refused to relay a port outside the app range"
            );
            return Err(AppRefusal::PortUnavailable);
        }
        let _one_at_a_time = self.ensuring.lock().await;
        if self.held.lock().unwrap().contains_key(&port) {
            return Ok(());
        }
        let previous = self.closing.lock().unwrap().remove(&port);
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        let listener = TcpListener::bind(SocketAddr::new(self.bind, port))
            .await
            .map_err(|err| {
                tracing::warn!(port, error = %err, "could not listen on an app's port");
                AppRefusal::PortUnavailable
            })?;
        tracing::info!(port, loopback = loopback_port(port), "relaying an app");
        let task = tokio::spawn(accept_loop(
            listener,
            port,
            self.acceptor.clone(),
            self.peer_allowed.clone(),
            self.limits,
        ));
        self.held.lock().unwrap().insert(port, task);
        Ok(())
    }

    /// Stops listening on `port` and drops its relayed connections. A port
    /// not held is nothing to do.
    pub fn release(&self, port: u16) {
        let Some(task) = self.held.lock().unwrap().remove(&port) else {
            return;
        };
        task.abort();
        tracing::info!(port, "stopped relaying an app");
        if let Some(stale) = self.closing.lock().unwrap().insert(port, task) {
            stale.abort();
        }
    }
}

impl Drop for AppRelays {
    fn drop(&mut self) {
        for (_, task) in self.held.get_mut().unwrap().drain() {
            task.abort();
        }
    }
}

/// The acceptor the HTTPS listener would build from the same PEM bytes, but
/// selecting `http/1.1` or nothing: never `h2`, which a byte relay to an
/// HTTP/1 app cannot carry.
fn acceptor(cert_pem: &[u8], key_pem: &[u8]) -> anyhow::Result<openssl::ssl::SslAcceptor> {
    use openssl::ssl::{select_next_proto, AlpnError, SslAcceptor, SslMethod};
    let cert = openssl::x509::X509::from_pem(cert_pem)?;
    let key = openssl::pkey::PKey::private_key_from_pem(key_pem)?;
    let mut builder = SslAcceptor::mozilla_modern_v5(SslMethod::tls())?;
    builder.set_certificate(&cert)?;
    builder.set_private_key(&key)?;
    builder.check_private_key()?;
    builder.set_alpn_select_callback(|_, client| {
        select_next_proto(b"\x08http/1.1", client).ok_or(AlpnError::NOACK)
    });
    Ok(builder.build())
}

async fn accept_loop(
    listener: TcpListener,
    port: u16,
    acceptor: Arc<openssl::ssl::SslAcceptor>,
    peer_allowed: PeerCheck,
    limits: Limits,
) {
    // Owned here so that aborting this task drops every relayed connection.
    let mut relays = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, peer) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::warn!(port, error = %err, "an app's listener failed to accept");
                        tokio::time::sleep(ACCEPT_ERROR_PAUSE).await;
                        continue;
                    }
                };
                if !peer_allowed(peer.ip()) {
                    tracing::warn!(port, %peer, "dropped a connection to an app from outside the tunnel");
                    continue;
                }
                // Reaped first, so a connection that has finished but not yet
                // been joined does not count against the ceiling.
                while relays.try_join_next().is_some() {}
                if relays.len() >= limits.max_per_port {
                    tracing::warn!(
                        port,
                        %peer,
                        limit = limits.max_per_port,
                        "dropped a connection to an app: too many open at once"
                    );
                    continue;
                }
                relays.spawn(relay(tcp, peer, port, acceptor.clone(), limits.handshake_timeout));
            }
            Some(_) = relays.join_next(), if !relays.is_empty() => {}
        }
    }
}

async fn relay(
    tcp: TcpStream,
    peer: SocketAddr,
    port: u16,
    acceptor: Arc<openssl::ssl::SslAcceptor>,
    handshake_timeout: Duration,
) {
    let ssl = match openssl::ssl::Ssl::new(acceptor.context()) {
        Ok(ssl) => ssl,
        Err(err) => {
            tracing::warn!(port, error = %err, "could not start TLS for an app");
            return;
        }
    };
    let Ok(mut tls) = tokio_openssl::SslStream::new(ssl, tcp) else {
        return;
    };
    match tokio::time::timeout(handshake_timeout, Pin::new(&mut tls).accept()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::debug!(port, %peer, error = %err, "TLS handshake to an app failed");
            return;
        }
        Err(_) => {
            tracing::warn!(port, %peer, "dropped a connection to an app that never finished its TLS handshake");
            return;
        }
    }
    let mut app = match TcpStream::connect(("127.0.0.1", loopback_port(port))).await {
        Ok(app) => app,
        Err(err) => {
            tracing::warn!(port, error = %err, "the app did not take a relayed connection");
            return;
        }
    };
    let _ = tokio::io::copy_bidirectional(&mut tls, &mut app).await;
}

/// `"10.7.0"` as three octets; `None` when it is not one, which admits
/// loopback alone.
fn parse_subnet_base(subnet_base: &str) -> Option<[u8; 3]> {
    let mut octets = subnet_base.split('.').map(|o| o.parse::<u8>().ok());
    let base = [octets.next()??, octets.next()??, octets.next()??];
    octets.next().is_none().then_some(base)
}

/// Whether `ip` is a tunnel peer (`<subnet>.0/24`) or loopback. An
/// IPv4-mapped IPv6 address is read as the IPv4 address it carries.
fn peer_in_subnet_or_loopback(ip: IpAddr, subnet: Option<[u8; 3]>) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    if ip.is_loopback() {
        return true;
    }
    match (ip, subnet) {
        (IpAddr::V4(v4), Some(base)) => v4.octets()[..3] == base,
        _ => false,
    }
}

/// The host part of this daemon's origin, as an app origin carries it (an IPv6
/// host in brackets). Read through [`proto::app::app_origin`] so that the
/// policy admitting an app's frame and the origin the phone is handed can
/// never name different hosts.
pub fn app_host(tunel_origin: &str) -> Option<String> {
    let origin = proto::app::app_origin(tunel_origin, 0)?;
    let host = origin.strip_prefix("https://")?.strip_suffix(":0")?;
    Some(host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_peer_check_admits_the_tunnel_subnet_and_loopback_only() {
        let subnet = parse_subnet_base("10.7.0");
        let ok = |s: &str| peer_in_subnet_or_loopback(s.parse().unwrap(), subnet);
        assert!(ok("10.7.0.2"));
        assert!(ok("10.7.0.255"));
        assert!(ok("127.0.0.1"));
        assert!(ok("::1"));
        assert!(ok("::ffff:10.7.0.9"));
        assert!(!ok("10.7.1.2"));
        assert!(!ok("192.168.1.20"));
        assert!(!ok("::ffff:192.168.1.20"));
        assert!(!ok("fe80::1"));
        // A subnet that does not parse admits loopback and nothing else.
        let none =
            |s: &str| peer_in_subnet_or_loopback(s.parse().unwrap(), parse_subnet_base("10.7"));
        assert!(none("127.0.0.1"));
        assert!(!none("10.7.0.2"));
    }

    #[test]
    fn the_app_host_is_the_origin_s_host() {
        assert_eq!(
            app_host("https://10.7.0.1:8443").as_deref(),
            Some("10.7.0.1")
        );
        assert_eq!(
            app_host("https://[fd00::1]:8443").as_deref(),
            Some("[fd00::1]")
        );
        assert_eq!(app_host("http://x"), None);
    }
}
