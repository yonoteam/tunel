//! Each app uses a TLS listener on its public port as its origin. The relay
//! copies bytes unchanged to the app's loopback port, without HTTP parsing.
//! It admits only tunnel or loopback peers and listens only in the app range.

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

/// A peer that sends no ClientHello must not retain a descriptor and task
/// indefinitely. This matches axum-server's default HTTPS handshake timeout.
pub const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The per-app connection limit protects the descriptor budget shared with
/// phone links. Browser asset requests, tabs, frames and WebSockets should
/// remain below this limit.
pub const MAX_RELAYED_CONNECTIONS_PER_PORT: usize = 64;

/// Accept failures such as descriptor exhaustion can repeat immediately.
/// Pause between attempts to avoid a busy loop and repeated log messages,
/// as hyper and axum-server do.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(500);

/// Each relay set holds its own limits so tests can reduce them.
#[derive(Clone, Copy)]
struct Limits {
    handshake_timeout: Duration,
    max_per_port: usize,
}

pub struct AppRelays {
    bind: IpAddr,
    acceptor: Arc<openssl::ssl::SslAcceptor>,
    ports: RangeInclusive<u16>,
    peer_allowed: PeerCheck,
    limits: Limits,
    /// Aborting a port's accept task drops its listener and relayed connections.
    held: Mutex<HashMap<u16, JoinHandle<()>>>,
    /// Aborting is asynchronous. A subsequent `ensure` must await the released
    /// port's task before binding, or the old listener may still hold the port.
    closing: Mutex<HashMap<u16, JoinHandle<()>>>,
    /// Serialize `ensure` calls so two callers cannot bind the same port.
    ensuring: tokio::sync::Mutex<()>,
}

impl AppRelays {
    /// The relay uses the HTTPS listener's certificate on the allowed app
    /// ports. It admits peers in `<subnet_base>.0/24` and loopback.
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

    /// The test constructor uses test-specific ports and a generated
    /// certificate to construct an app without binding the compiled app range.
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

    /// The peer-check override lets a loopback test exercise peer refusal.
    /// Production builds cannot replace this check.
    #[cfg(feature = "testing")]
    pub fn with_peer_check(
        mut self,
        check: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.peer_allowed = Arc::new(check);
        self
    }

    /// Reduce limits in tests to exercise timeouts and capacity refusals
    /// without waiting the production timeout or opening as many sockets.
    #[cfg(feature = "testing")]
    pub fn with_limits(mut self, handshake_timeout: Duration, max_per_port: usize) -> Self {
        self.limits = Limits {
            handshake_timeout,
            max_per_port,
        };
        self
    }

    /// Repeated calls for a held port succeed. Refuse ports outside the app
    /// range and failed binds as `PortUnavailable`.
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

    /// Releasing a port drops relayed connections, so they cannot reach a
    /// different app that later binds its loopback port. Releasing an unheld
    /// port has no effect.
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

/// Offer only HTTP/1.1 through ALPN. An HTTP/1 app cannot receive HTTP/2
/// through a byte relay.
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
    // Keep connections in this task so aborting it drops every relay.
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
                // Reap completed tasks before counting them against the connection limit.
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

/// An invalid subnet base admits loopback only.
fn parse_subnet_base(subnet_base: &str) -> Option<[u8; 3]> {
    let mut octets = subnet_base.split('.').map(|o| o.parse::<u8>().ok());
    let base = [octets.next()??, octets.next()??, octets.next()??];
    octets.next().is_none().then_some(base)
}

/// Interpret IPv4-mapped IPv6 addresses as IPv4 for the peer check.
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

/// The function uses [`proto::app::app_origin`] so the frame policy and the
/// origin sent to the phone use the same host, including brackets around IPv6
/// hosts.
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
