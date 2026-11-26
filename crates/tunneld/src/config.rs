use serde::Deserialize;
use std::path::{Path, PathBuf};

fn default_replay_cap() -> usize {
    4096
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: String,
    pub unix_socket: PathBuf,
    pub keys_path: PathBuf,
    pub registry_path: PathBuf,
    pub vapid_key_path: PathBuf,
    #[serde(default = "default_replay_cap")]
    pub replay_cap: usize,
    pub wg: WgParams,
    pub ca_cert_path: PathBuf,
    /// The `wss://…/ws` URL the phone dials, embedded in the pairing QR.
    pub ws_url_hint: String,
    /// Serve the CA certificate at `GET /ca.crt` over plain HTTP.
    pub http_listen: String,
    /// Server TLS certificate (PEM), signed by the provisioned local CA.
    pub tls_cert_path: PathBuf,
    /// PEM-encoded private key.
    pub tls_key_path: PathBuf,
    /// HTTPS listen address serving `/ws` and the static PWA directory.
    pub https_listen: String,
    /// Directory of static PWA files, served only over HTTPS because service
    /// workers, WebCrypto and installation require a secure context.
    pub pwa_dir: PathBuf,
    /// An absent path disables phone-approved deploys and skips `cardlink`.
    /// The updater queue still exists and drains to logged drops, so
    /// `Effect::ToUpdater` remains valid with deploys disabled.
    #[serde(default)]
    pub card_socket: Option<PathBuf>,
    /// Receive preview descriptors from `tunel-cp` via `SCM_RIGHTS`.
    ///
    /// An absent config key derives a sibling of `unix_socket` through
    /// [`proto::preview::default_socket_beside`], so phone bundles need no
    /// config change to enable preview. A `Config` constructed directly may
    /// still use `None` to disable the listener.
    ///
    /// Use a separate socket: buffered reads on `cp.sock` discard ancillary
    /// data, and sending document bytes on that ordered stream would delay
    /// `stop_ack` behind a multi-megabyte transfer.
    #[serde(default)]
    pub preview_socket: Option<PathBuf>,
    /// The root WireGuard helper removes peers because this daemon lacks
    /// `CAP_NET_ADMIN` and access to `/etc/wireguard`.
    ///
    /// An absent config key derives a sibling of `unix_socket`, in the state
    /// directory allowed by `tunneld.service` and used by the helper installer.
    /// Phone bundles cannot carry configuration files.
    ///
    /// The helper requires a separate desk install and is outside the bundle
    /// allowlist. If it is missing, revocation is refused before identity
    /// removal rather than leaving a device partly revoked.
    #[serde(default)]
    pub wg_helper_socket: Option<PathBuf>,
    /// Receive desk requests to close a device's open connections.
    ///
    /// An absent key derives a sibling of `unix_socket`, so phone bundles
    /// need no config change to enable the socket. This daemon's `admin.sock`
    /// is separate from the updater's socket of the same name: `tunneld
    /// revoke` uses this one for connections, while the updater's socket
    /// controls deploy signers in a different directory.
    #[serde(default)]
    pub admin_socket: Option<PathBuf>,
    /// The control-plane peer's cgroup must contain this systemd unit as a
    /// whole path segment. The daemon checks `SO_PEERCRED` before reading
    /// messages.
    ///
    /// An absent key enables [`DEFAULT_CP_PEER_UNIT`], allowing phone bundles
    /// to enable the check without carrying a config file. Read
    /// [`Config::resolved_peer_check`] to apply that default.
    ///
    /// The value `false` disables the check for test stacks that launch the
    /// control plane as a child without its own unit. Unit membership alone
    /// does not prove process identity. See `cplink::check_cp_peer` for the
    /// limits of the check and the reason to match whole segments.
    #[serde(default)]
    pub cp_peer_check: Option<PeerCheck>,
    /// Override both preview expiry windows in milliseconds for test stacks.
    /// Production windows allow document paging and web-view eviction while
    /// the phone is locked. Tests need shorter windows to observe expiry.
    ///
    /// Use one value for both windows: swapping two durations could disable
    /// expiry, and expiry stories do not require distinct idle and lifetime
    /// limits. Neither installer writes this key. It is available without
    /// the `testing` feature because walkthrough binaries use ordinary
    /// `cargo build`.
    #[serde(default)]
    pub preview_expiry_ms: Option<u64>,
    /// Assign synthetic tunnel addresses on first connection for local tests,
    /// for example `10.99.0.2` from the prefix `10.99.0.`.
    ///
    /// Real addresses come from the connecting socket. `Registry::note_seen`
    /// rejects loopback because unrelated local clients share it and would
    /// trigger the shared-address revocation guard. Without synthetic
    /// addresses, local stories could only test the desk-instruction branch.
    ///
    /// Assign only records without an address, using the lowest free host
    /// from 2 and the rule in
    /// [`crate::wg_enroll::next_free_host`]. Reuse removed addresses at the
    /// next enrolment. Renumbering on reconnect would move existing devices
    /// and create collisions.
    ///
    /// Neither installer writes this key. Like `preview_expiry_ms`, it is
    /// available without features for walkthrough binaries.
    #[serde(default)]
    pub test_tunnel_address_base: Option<String>,
}

impl Config {
    pub fn dictation_socket_path(&self) -> PathBuf {
        proto::dictation::dictation_ingress_socket_beside(&self.unix_socket)
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let mut cfg: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        // Serde defaults cannot access the sibling `unix_socket` field.
        if cfg.preview_socket.is_none() {
            cfg.preview_socket = Some(proto::preview::default_socket_beside(&cfg.unix_socket));
        }
        if cfg.wg_helper_socket.is_none() {
            cfg.wg_helper_socket = Some(default_wg_helper_socket_beside(&cfg.unix_socket));
        }
        if cfg.admin_socket.is_none() {
            cfg.admin_socket = Some(default_admin_socket_beside(&cfg.unix_socket));
        }
        Ok(cfg)
    }

    /// The function applies the same default to configs constructed in code as
    /// to loaded files. Tests construct `Config` directly and bypass
    /// [`Config::load`].
    pub fn wg_helper_socket_path(&self) -> PathBuf {
        self.wg_helper_socket
            .clone()
            .unwrap_or_else(|| default_wg_helper_socket_beside(&self.unix_socket))
    }

    /// The origin uses `<subnet_base>.1` for an unspecified HTTPS bind host
    /// (`0.0.0.0` or `::`), since a phone needs a concrete tunnel address to
    /// connect.
    pub fn tunel_origin(&self) -> String {
        origin_of(&self.https_listen, &self.wg.subnet_base)
    }

    /// The function applies the same default to configs constructed in code as
    /// to loaded files. Reading the raw field would skip the desk listener in
    /// tests that bypass [`Config::load`].
    pub fn admin_socket_path(&self) -> PathBuf {
        self.admin_socket
            .clone()
            .unwrap_or_else(|| default_admin_socket_beside(&self.unix_socket))
    }

    /// Persist spent signed-command nonces beside the registry to prevent
    /// replay across restarts. Only this daemon writes the log, so it needs
    /// no configurable path for another process to locate.
    ///
    /// The registry and log have the same lifetime. Reprovisioning removes
    /// enrolments and their nonce history together because the signing keys
    /// are no longer enrolled.
    pub fn nonce_log_path(&self) -> PathBuf {
        nonce_log_beside(&self.registry_path)
    }

    /// Return the enforcement unit and its source for the boot log. Default
    /// and explicit units enforce the same check but require different
    /// config diagnostics when the control plane cannot connect.
    pub fn resolved_peer_check(&self) -> (Option<String>, &'static str) {
        match &self.cp_peer_check {
            None => (Some(DEFAULT_CP_PEER_UNIT.to_string()), "default"),
            Some(PeerCheck::Unit(unit)) => (Some(unit.clone()), "configured"),
            Some(PeerCheck::Off) => (None, "off"),
        }
    }
}

/// Must match the helper unit's `--socket` name under the prefix's
/// `state/` directory. That directory contains `cp.sock`, is writable by
/// `tunneld.service`, and is made traversable by `install.sh`.
pub const WG_HELPER_SOCKET_FILE_NAME: &str = "wg-helper.sock";

/// Derive from the already configured control-plane socket to keep the
/// helper in the state directory this unit can write. An independent
/// default could diverge when the control-plane socket moves.
pub fn default_wg_helper_socket_beside(unix_socket: &Path) -> PathBuf {
    unix_socket
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(WG_HELPER_SOCKET_FILE_NAME)
}

/// This socket is in the tunnel's `state/` directory and answers
/// `tunneld revoke` connection requests. The updater's `admin.sock` is
/// in its own runtime directory and controls pinned deploy signers.
/// Derive each path independently despite the shared filename.
pub const ADMIN_SOCKET_FILE_NAME: &str = "admin.sock";

/// Derive from the control-plane socket so phone-only updates can enable
/// the desk listener without shipping a configuration file.
pub fn default_admin_socket_beside(unix_socket: &Path) -> PathBuf {
    unix_socket
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(ADMIN_SOCKET_FILE_NAME)
}

/// The suffix locates the nonce log beside the registry, whose directory this
/// daemon can already write, rather than in an independent location.
pub const NONCE_LOG_SUFFIX: &str = ".nonces";

pub fn nonce_log_beside(registry_path: &Path) -> PathBuf {
    proto::lockfile::sibling(registry_path, NONCE_LOG_SUFFIX)
}

pub const DEFAULT_CP_PEER_UNIT: &str = "tunel-cp.service";

/// Omitting the key enables the default unit. Do not add a second spelling
/// for that default, which would need to track the constant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCheck {
    Off,
    Unit(String),
}

/// Deserialize explicitly to report actionable config errors instead of
/// serde's generic untagged-enum error.
///
/// The value `true` names no unit. Guessing the wrong unit would refuse
/// all control-plane connections despite an apparently enabled check.
/// An empty unit would match the empty segment of every absolute cgroup
/// path, accepting every peer while reporting a configured check.
impl<'de> serde::Deserialize<'de> for PeerCheck {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = PeerCheck;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("`false`, or the unit name to require (\"tunel-cp.service\")")
            }
            fn visit_bool<E: serde::de::Error>(self, b: bool) -> Result<PeerCheck, E> {
                if b {
                    Err(E::custom(
                        "cp_peer_check = true names no unit; leave the key out for the \
                         default, set cp_peer_check = false to turn the check off, or \
                         name the unit",
                    ))
                } else {
                    Ok(PeerCheck::Off)
                }
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<PeerCheck, E> {
                if s.is_empty() {
                    Err(E::custom(
                        "cp_peer_check = \"\" would match every peer; set \
                         cp_peer_check = false to turn the check off, or name the unit",
                    ))
                } else {
                    Ok(PeerCheck::Unit(s.to_string()))
                }
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WgParams {
    pub server_pub: String,
    pub endpoint: String,
    #[serde(default = "default_subnet_base")]
    pub subnet_base: String,
    #[serde(default)]
    pub dns: Option<String>,
}

fn default_subnet_base() -> String {
    "10.7.0".to_string()
}

fn origin_of(listen: &str, subnet_base: &str) -> String {
    let own = format!("{subnet_base}.1");
    match listen.parse::<std::net::SocketAddr>() {
        Ok(addr) => {
            let host = if addr.ip().is_unspecified() {
                own
            } else if addr.is_ipv6() {
                format!("[{}]", addr.ip())
            } else {
                addr.ip().to_string()
            };
            format!("https://{host}:{}", addr.port())
        }
        Err(_) => match listen.rsplit_once(':') {
            Some((host, port)) if host.is_empty() || host == "[::]" => {
                format!("https://{own}:{port}")
            }
            _ => format!("https://{listen}"),
        },
    }
}

#[cfg(test)]
mod origin_tests {
    use super::origin_of;

    #[test]
    fn an_unspecified_host_is_the_servers_tunnel_address() {
        assert_eq!(origin_of("0.0.0.0:8443", "10.7.0"), "https://10.7.0.1:8443");
        assert_eq!(origin_of("[::]:8443", "10.7.0"), "https://10.7.0.1:8443");
    }

    #[test]
    fn a_named_host_is_kept() {
        assert_eq!(
            origin_of("10.7.0.1:8443", "10.7.0"),
            "https://10.7.0.1:8443"
        );
        assert_eq!(
            origin_of("127.0.0.1:9000", "10.7.0"),
            "https://127.0.0.1:9000"
        );
        assert_eq!(
            origin_of("[fd00::1]:8443", "10.7.0"),
            "https://[fd00::1]:8443"
        );
    }
}
