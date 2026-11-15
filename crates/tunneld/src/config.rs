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
    /// Plain-HTTP listen address serving the CA cert (`GET /ca.crt`).
    pub http_listen: String,
    /// Server TLS certificate (PEM), signed by the provisioned local CA.
    pub tls_cert_path: PathBuf,
    /// Server TLS private key (PEM).
    pub tls_key_path: PathBuf,
    /// HTTPS listen address serving `/ws` and the static PWA directory.
    pub https_listen: String,
    /// Static PWA directory (browsers require a secure context for service
    /// workers / WebCrypto / install, hence HTTPS-only serving).
    pub pwa_dir: PathBuf,
    /// `card.sock`, the updater daemon's internal link. Optional, exactly as
    /// `tunel-cp`'s `browse_root` gates browse/launch: absent means the
    /// phone-approved-deploy feature is off, and `cardlink` is never
    /// spawned — `App::updater_tx` still exists, drained to a logged drop,
    /// so the `Effect::ToUpdater` arm in `ws.rs` stays total either way.
    #[serde(default)]
    pub card_socket: Option<PathBuf>,
    /// The socket a preview's open descriptor arrives on, passed by
    /// `tunel-cp` with `SCM_RIGHTS`.
    ///
    /// An **override**, not a requirement. A file that names no value is
    /// given the sibling of its own `unix_socket` by
    /// [`proto::preview::default_socket_beside`], which is what lets a
    /// deploy that can carry no configuration file still turn the preview
    /// on; read that function for why the control-plane socket is the base.
    /// The field stays an `Option` because `None` is still meaningful to a
    /// `Config` built in code rather than read from a file: no handoff
    /// listener at all.
    ///
    /// Its own socket rather than `cp.sock`, and not negotiable: ancillary
    /// data is delivered by the one `recvmsg` that takes the message's
    /// bytes, and `cp.sock` is read at both ends through buffered line
    /// readers. Copying the bytes over `cp.sock` instead would put a
    /// multi-megabyte payload in front of the `stop_ack` behind it, on a
    /// link that is one ordered stream. See `crates/tunneld/src/preview.rs`.
    #[serde(default)]
    pub preview_socket: Option<PathBuf>,
    /// The socket the root WireGuard helper answers on — the one process that
    /// can take a device's tunnel peer away, since this daemon runs without
    /// `CAP_NET_ADMIN` and cannot read `/etc/wireguard`.
    ///
    /// An **override**, not a requirement, for the reason `preview_socket` is
    /// one: a deploy bundle carries binaries and static assets and never a
    /// configuration file, so a key a feature *needed* would be a feature only
    /// reachable from the server's own keyboard. A file that names no value
    /// gets the sibling of its own `unix_socket`, which is the directory
    /// `tunneld.service` grants `ReadWritePaths=` on and the one
    /// `install-wg-helper.sh` puts the socket in.
    ///
    /// Naming a path here does not make the helper exist. It is installed at
    /// the desk and deliberately outside the bundle allowlist, so on a server
    /// where nobody has installed it this is a path nothing binds — and a
    /// revoke that reaches for it is refused rather than half-done.
    #[serde(default)]
    pub wg_helper_socket: Option<PathBuf>,
    /// The socket this daemon answers desk instructions on: today, one line
    /// naming a device whose open connections are to be hung up.
    ///
    /// An **override**, not a requirement, for the reason `preview_socket` and
    /// `wg_helper_socket` are: nothing a deploy bundle can carry may name it,
    /// so an absent key derives the sibling of `unix_socket` rather than
    /// turning the socket off. A server updated only from a phone gets the
    /// same behaviour as one updated at its own keyboard.
    ///
    /// Not the updater's `admin.sock`, which is a different socket in a
    /// different directory belonging to a different daemon. The two never
    /// meet: this one is dialled by `tunneld revoke` and answers only about
    /// connections.
    #[serde(default)]
    pub admin_socket: Option<PathBuf>,
    /// Systemd unit name the peer of a control-plane-socket connection must
    /// carry as a whole `/`-separated segment of `/proc/<pid>/cgroup`,
    /// checked via `SO_PEERCRED` before this daemon reads anything the
    /// connection sends.
    ///
    /// **Absent means on, at [`DEFAULT_CP_PEER_UNIT`].** It used to mean off,
    /// and the reason for the change is the same one that made
    /// `preview_socket` derive rather than require: a deploy bundle carries
    /// binaries and static assets and never a config file, so a protection
    /// that had to be switched on by a line in `tunneld.toml` was one a server
    /// updated from the phone could never gain. A default in the binary
    /// arrives with the binary. Read [`Config::resolved_peer_check`] rather
    /// than this field — it is the only thing that knows what an absent key
    /// means.
    ///
    /// Off is still expressible, and has to be: the walkthrough runs the
    /// control plane as a plain child of the test runner, whose cgroup names
    /// no unit at all. It is spelled `cp_peer_check = false`.
    ///
    /// Raises the bar on who may speak on this socket; does not close it.
    /// See `cplink::check_cp_peer`'s doc comment for what this can and
    /// cannot establish, and for why the comparison is whole-segment rather
    /// than substring — the field name says "unit," not "substring," for
    /// that reason.
    #[serde(default)]
    pub cp_peer_check: Option<PeerCheck>,
    /// How long a preview token lives, in milliseconds, replacing **both**
    /// windows [`crate::preview`] declares.
    ///
    /// **A test knob, and it belongs to a test harness rather than to a
    /// server.** The windows that ship are reasoned about where they are
    /// declared and are minutes long, which is what they have to be — a
    /// document paged over several minutes and a web view evicted across a
    /// lock both depend on it. A story that has to watch a token stop working
    /// cannot wait those minutes out, and the alternative is a test that
    /// measures a shorter window than the one that ships.
    ///
    /// One value for both windows, not two. Two `Duration`s of the same type
    /// side by side are two values that can be swapped for a store that
    /// expires nothing, and nothing a test wants to say needs the idle window
    /// and the cap to differ — what it wants is "this token stops working
    /// soon".
    ///
    /// Absent in every config either installer writes, so a production server
    /// has no line to get wrong. Unlike [`crate::preview::Clock::new`], which
    /// is behind the `testing` feature, this is readable by a daemon built the
    /// ordinary way: `cargo build` compiles the walkthrough's binaries with no
    /// features at all, and a knob a story cannot reach is not a knob.
    #[serde(default)]
    pub preview_expiry_ms: Option<u64>,
    /// The prefix a device's tunnel address is invented from when it enrols —
    /// `"10.99.0."`, say, which hands out `10.99.0.2`, `10.99.0.3` and so on.
    ///
    /// **A test knob, and it belongs to a test harness rather than to a
    /// server.** A real device's address is learned from the socket it
    /// connects on, and `Registry::note_seen` refuses loopback on purpose:
    /// every local tool and every test stack arrives from `127.0.0.1`, and
    /// recording that would give a dozen unrelated records the same "tunnel"
    /// and make the two-devices-on-one-address guard fire on a coincidence.
    /// The consequence is that a stack of daemons on one machine can never
    /// produce a revocable record at all, and every story about taking a
    /// device's access away would exercise only the desk-instruction branch.
    ///
    /// **Assigned once, at enrolment, and never moved afterwards.** The lowest
    /// free host from 2 among the addresses already on record — the rule
    /// [`crate::wg_enroll::next_free_host`] applies to a real interface — so a
    /// removed device frees its address for the *next* enrolment, which is the
    /// reuse a real subnet has. Numbering by position in the list instead
    /// would shift every later device onto a removed one's address the next
    /// time it connected, which is a collision no real server produces.
    ///
    /// Absent in every config either installer writes, so a production server
    /// has no line to get wrong; a config that names nothing behaves exactly
    /// as it does today. Readable by a daemon built the ordinary way rather
    /// than behind a feature, for [`Config::preview_expiry_ms`]'s reason:
    /// `cargo build` compiles the walkthrough's binaries with no features at
    /// all, and a knob a story cannot reach is not a knob.
    #[serde(default)]
    pub test_tunnel_address_base: Option<String>,
}

impl Config {
    pub fn dictation_socket_path(&self) -> PathBuf {
        proto::dictation::dictation_ingress_socket_beside(&self.unix_socket)
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let mut cfg: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        // Filled here rather than by a `#[serde(default)]` function, which
        // cannot see a sibling field: the value depends on `unix_socket`,
        // which is the point of it.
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

    /// Where the WireGuard helper is to be dialled, for a `Config` built in
    /// code as well as one read from a file.
    ///
    /// [`Config::load`] fills the field, so a config file gets its answer
    /// there; this exists because a `Config` assembled in a test is never
    /// loaded, and a daemon that read the raw field would dial nothing at all
    /// on every one of them. One derivation, called from both.
    pub fn wg_helper_socket_path(&self) -> PathBuf {
        self.wg_helper_socket
            .clone()
            .unwrap_or_else(|| default_wg_helper_socket_beside(&self.unix_socket))
    }

    /// The origin a phone reaches this daemon at, `https://<host>:<port>`,
    /// from `https_listen`. An unspecified host (`0.0.0.0`, `::`) means "every
    /// interface", which no phone can dial, so it reads as the server's own
    /// tunnel address, `<subnet_base>.1`.
    pub fn tunel_origin(&self) -> String {
        origin_of(&self.https_listen, &self.wg.subnet_base)
    }

    /// Where this daemon answers desk instructions, for a `Config` built in
    /// code as well as one read from a file.
    ///
    /// Exists for [`Config::wg_helper_socket_path`]'s reason: [`Config::load`]
    /// fills the field, so a config file gets its answer there, and a `Config`
    /// assembled in a test is never loaded. A daemon that read the raw field
    /// would bind nothing on every one of those, and the desk door would then
    /// be a door no test could open.
    pub fn admin_socket_path(&self) -> PathBuf {
        self.admin_socket
            .clone()
            .unwrap_or_else(|| default_admin_socket_beside(&self.unix_socket))
    }

    /// Where the nonces of the signed commands already carried out are
    /// remembered, so that none of them can be carried out twice.
    ///
    /// Derived and never configured. It is not an override the way
    /// `preview_socket` and the two sockets beside it are — those name a door
    /// another process has to find, and this is a file only this daemon ever
    /// writes. A key for it would be a key an operator could get wrong, and a
    /// deploy bundle carries no configuration file to set it in anyway.
    ///
    /// Beside the device registry, because the two have the same lifetime and
    /// the same audience: a device's enrolment and the commands it has already
    /// spent. A prefix that is wiped by `install.sh --reprovision` retires
    /// every enrolment, and the log going with it is correct rather than
    /// merely convenient — the keys that signed those commands are no longer
    /// enrolled.
    pub fn nonce_log_path(&self) -> PathBuf {
        nonce_log_beside(&self.registry_path)
    }

    /// The unit to enforce, and one word for the boot log saying where that
    /// answer came from.
    ///
    /// Three outcomes, not two, and the third is why this returns a word at
    /// all. "The check is on" and "the check is on because nobody said
    /// otherwise" are the same enforcement and different facts about the
    /// config file, and an operator diagnosing a control plane that cannot
    /// connect needs to know which one they have. The log line is the only
    /// place either is stated.
    pub fn resolved_peer_check(&self) -> (Option<String>, &'static str) {
        match &self.cp_peer_check {
            None => (Some(DEFAULT_CP_PEER_UNIT.to_string()), "default"),
            Some(PeerCheck::Unit(unit)) => (Some(unit.clone()), "configured"),
            Some(PeerCheck::Off) => (None, "off"),
        }
    }
}

/// The file name the WireGuard helper's socket takes when no config names one.
///
/// The same string the WireGuard helper puts in the unit's `--socket`, and the
/// two have to agree or the daemon dials a path nothing
/// binds. They agree by both being under the prefix's `state/`, which is the
/// only directory that works: it is what `tunneld.service` is granted and what
/// `install.sh` makes traversable, and `cp.sock` already lives in it.
pub const WG_HELPER_SOCKET_FILE_NAME: &str = "wg-helper.sock";

/// Where the helper is dialled when neither the config nor a caller said,
/// derived from the control-plane socket this daemon binds.
///
/// Derived from `unix_socket` for the reason
/// [`proto::preview::default_socket_beside`] gives at length for the preview:
/// it is a path this process already has to have right, in the one directory
/// the unit can write to. A default derived from anywhere else is a second
/// guess that agrees with the first until one of them moves.
pub fn default_wg_helper_socket_beside(unix_socket: &Path) -> PathBuf {
    unix_socket
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(WG_HELPER_SOCKET_FILE_NAME)
}

/// The file name this daemon's desk socket takes when no config names one.
///
/// It shares a word with the updater's own `admin.sock` and nothing else: that
/// one lives in the updater's runtime directory, is opened by
/// `tunel-updated trust`, and answers about pinned deploy signers. This one is
/// in the tunnel's `state/`, is opened by `tunneld revoke`, and answers about
/// connections. Two daemons, two directories, two vocabularies — the path is
/// what tells them apart, which is why nothing here is derived from the other.
pub const ADMIN_SOCKET_FILE_NAME: &str = "admin.sock";

/// Where the desk socket is bound when neither the config nor a caller said,
/// derived from the control-plane socket this daemon already binds — for the
/// reason [`default_wg_helper_socket_beside`] gives, and with the same
/// consequence: the desk door exists on a server updated only from a phone,
/// where no configuration file could ever have named it.
pub fn default_admin_socket_beside(unix_socket: &Path) -> PathBuf {
    unix_socket
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(ADMIN_SOCKET_FILE_NAME)
}

/// The suffix the nonce log takes beside the device registry.
///
/// A sibling rather than a name of its own, for the reason
/// `proto::lockfile::sibling` exists: the registry's directory is the one
/// directory this daemon is known to be able to write, and a second guess at a
/// location is two guesses that agree until one of them moves.
pub const NONCE_LOG_SUFFIX: &str = ".nonces";

/// Where the nonce log lives for a given registry.
pub fn nonce_log_beside(registry_path: &Path) -> PathBuf {
    proto::lockfile::sibling(registry_path, NONCE_LOG_SUFFIX)
}

/// The unit an absent `cp_peer_check` resolves to.
pub const DEFAULT_CP_PEER_UNIT: &str = "tunel-cp.service";

/// What `cp_peer_check` may say: turn the check off, or name the unit.
///
/// There is deliberately no way to spell "on, at the default" — leaving the
/// key out is that, and a second spelling for it would be a second thing to
/// keep in step with the constant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCheck {
    Off,
    Unit(String),
}

/// Written by hand rather than derived, because the two refusals are the
/// whole value of the type and a derive cannot produce either.
///
/// `#[serde(untagged)]` would answer "data did not match any variant of
/// untagged enum PeerCheck", which tells an operator nothing about a config
/// file they have to edit under a daemon that will not start. Each arm here
/// names the fix instead:
///
/// - `true` names no unit. Accepting it would mean guessing one, and a guess
///   that resolves to the wrong unit refuses every control-plane connection —
///   the phone goes dark with the config file reading as if it asked for
///   protection.
/// - `""` is worse than useless. The comparison is whole-segment against a
///   `/`-separated cgroup path, and every absolute path begins with an empty
///   segment, so an empty unit matches every peer: the check reads as
///   configured and enforces nothing.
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

/// See [`Config::tunel_origin`].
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
        // A name rather than an address: used as written.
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
