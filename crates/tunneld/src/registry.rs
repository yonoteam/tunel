use proto::frame::now_ms;
use proto::lockfile::FileLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The longest resident id this daemon will store. A real one is a sanitised
/// directory stem and a random suffix in hex, both bounded where they are
/// minted, so this is far above anything the control plane produces and still a
/// bound. That the two agree is not left to prose: `crates/tunel-cp`'s
/// `tests/model_id.rs` mints an id from an absurd directory name and puts it
/// through `valid_model_id` here.
pub const MAX_MODEL_ID_LEN: usize = 128;

/// Whether `id` has the shape a resident id really has: ASCII alphanumerics,
/// `_`, `.` and `-`, and nothing else — the same set the control plane's
/// `model_id_with_suffix` can emit, because a resident id becomes a systemd
/// unit name and that set is what a unit name may hold.
///
/// Bounded and checked because every distinct id a device stores is a key kept
/// for the life of the enrolment and one atomic rewrite of the whole registry
/// under the lock other connections wait on. Unchecked, an enrolled device
/// grows `registry.json` without limit, one write at a time.
/// `set_push_subscription`'s input is validated for the same class of reason.
pub fn valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MODEL_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn __normalize(s: &str) -> anyhow::Result<String> {
    proto::identity::normalize_sign_pub(s)
        .ok_or_else(|| anyhow::anyhow!("sign_pub must be 64 hex chars"))
}

/// How many sessions one device may ask to be told about.
///
/// The shape check above bounds each id; this bounds how many of them a device
/// may hold, and that is the half that decides how large `registry.json` can
/// get. Without it an enrolled phone grows the file one well-formed id at a
/// time, each addition an atomic rewrite of the whole store under a lock every
/// other connection waits on.
///
/// Chosen far above any plausible number of residents one person watches at
/// once — the activity map is a phone screen — and low enough that the file
/// stays small. `prune_notify` is the other half: ids are removed as residents
/// disappear, so reaching this at all means sixty-four sessions running now.
pub const MAX_NOTIFY_MODELS: usize = 64;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RegistryError {
    #[error("unknown enrollment token")]
    UnknownToken,
    #[error("expired enrollment token")]
    ExpiredToken,
    #[error("failed to persist registry: {0}")]
    Persist(String),
    /// The id is not the shape a resident id has. See [`valid_model_id`].
    #[error("not a well-formed resident id")]
    MalformedModelId,
    /// No device with that id is enrolled.
    #[error("no such device")]
    UnknownDevice,
    /// This device already holds [`MAX_NOTIFY_MODELS`] opt-ins.
    #[error("a device may follow at most {MAX_NOTIFY_MODELS} sessions")]
    TooManyNotify,
    /// A device name that is empty once trimmed.
    #[error("a device name cannot be blank")]
    BlankName,
    /// A device name longer than [`proto::payload::DEVICE_NAME_MAX`] characters.
    #[error(
        "a device name is at most {} characters",
        proto::payload::DEVICE_NAME_MAX
    )]
    NameTooLong,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub device_id: String,
    pub name: String,
    pub noise_pub: String,
    pub sign_pub: String,
    pub enrolled_at: u64,
    #[serde(default)]
    pub push_subscription: Option<String>,
    /// Consecutive rejected sends to this device's endpoint. Reset by any
    /// delivery, so it counts a persistently dead endpoint rather than a run
    /// of unrelated bad luck. `default` so registries written before this
    /// field load unchanged.
    #[serde(default)]
    pub push_failures: u32,
    /// The sessions this device asked to be told about. Empty is the default
    /// and means silence: a session nobody asked about does not notify.
    /// `default` so registries written before this field load unchanged —
    /// which is also what carries a device's choices across an upgrade
    /// instead of quietly reverting every one of them.
    #[serde(default)]
    pub notify_models: BTreeSet<String>,
    /// The tunnel address this device was last seen connecting from.
    ///
    /// A device's enrolment and its WireGuard peer are two separate things
    /// with two separate lifetimes, and nothing else on this record connects
    /// them. Removing a device *fully* means removing both, so this is the
    /// only link there is between an identity and the tunnel it arrives on.
    ///
    /// `None` means the record has never been seen since this field existed —
    /// which is every device enrolled before it, and which is why a removal
    /// path cannot treat `None` as "no peer to remove". `default` so
    /// registries written before this field load unchanged; a record that
    /// failed to parse would un-pair a phone in somebody's pocket at the
    /// moment a new binary started.
    #[serde(default)]
    pub last_ip: Option<String>,
    /// When this device last connected, in milliseconds.
    ///
    /// Not for display. It is the guard against removing a stranger's peer:
    /// a tunnel address freed by one revoke and reissued by `wg-enroll`
    /// belongs to a different device now, and the only thing that can tell
    /// the two apart is whether the peer holding the address was enrolled
    /// after this record last connected. `default` for the same reason as
    /// `last_ip`.
    #[serde(default)]
    pub last_seen_at: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Token {
    token: String,
    expires_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    devices: Vec<Device>,
    tokens: Vec<Token>,
}

pub struct Registry {
    path: PathBuf,
    store: Store,
    /// Held for this value's whole life, so a load-modify-save is indivisible
    /// against the other processes that write the same file. Dropped with the
    /// `Registry`, which is why no caller may hold one across an `.await`.
    _lock: FileLock,
}

/// This process's effective uid. Only root can chown, so this is what decides
/// whether an ownership restore is possible at all.
#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, reads process state and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_euid() -> u32 {
    0
}

/// Which owner a replacement registry file has to be handed back to, given the
/// owner of the file being replaced and the effective uid doing the replacing.
///
/// The registry is mode 600 and owned by the daemon's account, so the operator
/// commands that read it have to run as root. Saving replaces the file by
/// renaming a fresh one over it, and root's fresh file belongs to root — after
/// which the daemon can no longer write its own registry, and every later
/// pairing fails.
///
/// `None` means there is nothing to do: a writer that is not root cannot chown
/// at all, a file that does not exist yet has no owner to preserve, and a file
/// already owned by root is already where it would be put.
pub fn owner_to_restore(existing: Option<(u32, u32)>, euid: u32) -> Option<(u32, u32)> {
    if euid != 0 {
        return None;
    }
    match existing {
        None | Some((0, 0)) => None,
        Some(owner) => Some(owner),
    }
}

/// The owner of `path`, or `None` if it cannot be read.
#[cfg(unix)]
fn current_owner(path: &Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt as _;
    let md = std::fs::metadata(path).ok()?;
    Some((md.uid(), md.gid()))
}

#[cfg(not(unix))]
fn current_owner(_path: &Path) -> Option<(u32, u32)> {
    None
}

impl Registry {
    /// Opens the registry under an exclusive lock on `<registry>.lock`, held
    /// until this value is dropped.
    ///
    /// The lock is taken *before* the read, so the whole
    /// load-modify-fsync-rename-directory-fsync transaction is inside it.
    /// Taking it afterwards would leave the read outside, which is the exact
    /// interleaving that resurrects a redeemed single-use enrollment token: a
    /// writer that read before a redeem and wrote after it puts the token back.
    ///
    /// `tunneld`'s own `app.registry_lock` is a different lock for a different
    /// span — it serialises the daemon's own connection handlers, in process.
    /// This one serialises the daemon against `tunneld issue-token` and
    /// `tunneld pair`, which are separate processes no mutex can reach. The
    /// order is `app.registry_lock` first, then this: every caller in `tunneld`
    /// takes them that way round.
    ///
    /// **A `Registry` must never be held across an `.await`.** The file lock
    /// blocks other processes, so a task that parks inside its scope parks
    /// every other writer with it. Every call site here is block-scoped with no
    /// `.await` inside; keep it that way.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        // The lock file follows the data file's owner. `install.sh` runs
        // `tunneld pair` as root against a registry the daemon's account owns,
        // and a lock created by root beside it is one the daemon can never
        // open again.
        let owner = owner_to_restore(current_owner(path), current_euid());
        let _lock = proto::lockfile::exclusive_owned(
            &proto::lockfile::sibling(path, ".lock"),
            true,
            owner,
        )?;
        let store = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)?
        } else {
            Store::default()
        };
        Ok(Self {
            path: path.to_path_buf(),
            store,
            _lock,
        })
    }

    /// Publishes the store, atomically and owner-only.
    ///
    /// This file's contents are as sensitive as a private key and its name is
    /// fixed and published (`deploy/tunneld.toml.example`), so a directory
    /// that cannot be listed protects nothing — any account on the host can
    /// open it by name. It holds every enrolled device record, every push
    /// subscription, and every unexpired enrollment token; a token read out of
    /// it can be redeemed to enroll a device with full watch and stop rights
    /// over every resident. Hence 0600, applied at creation of the temporary
    /// rather than after the rename, so the contents are never momentarily
    /// readable. `deploy/tunneld.service` also sets `UMask=0077`: the mode is
    /// what makes the guarantee, the umask is what keeps a file created by any
    /// other path in the daemon from landing wide open.
    ///
    /// The unique temporary name, the data fsync, the ownership restore before
    /// the rename and the parent-directory fsync after it all live in
    /// `proto::lockfile::write_replacing_owned`, beside the lock that orders
    /// the writers this protects against.
    fn save(&self) -> anyhow::Result<()> {
        proto::lockfile::write_replacing_owned(
            &self.path,
            &serde_json::to_vec_pretty(&self.store)?,
            owner_to_restore(current_owner(&self.path), current_euid()),
        )?;
        Ok(())
    }

    /// How many unredeemed tokens the store holds.
    ///
    /// Exists for the concurrency test: a lost update shows up as a token
    /// count lower than the number of writers that reported success, which is
    /// invisible to any assertion about one token's fate.
    pub fn token_count(&self) -> usize {
        self.store.tokens.len()
    }

    pub fn issue_token(&mut self, ttl_ms: u64) -> anyhow::Result<String> {
        let mut raw = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let token = hex::encode(raw);
        self.store.tokens.push(Token {
            token: token.clone(),
            expires_at: now_ms() + ttl_ms,
        });
        self.save()?;
        Ok(token)
    }

    pub fn redeem_token(&mut self, token: &str) -> Result<(), RegistryError> {
        let idx = self
            .store
            .tokens
            .iter()
            .position(|t| t.token == token)
            .ok_or(RegistryError::UnknownToken)?;
        let t = self.store.tokens.remove(idx);
        self.save()
            .map_err(|e| RegistryError::Persist(e.to_string()))?;
        if now_ms() > t.expires_at {
            return Err(RegistryError::ExpiredToken);
        }
        Ok(())
    }

    pub fn enroll(
        &mut self,
        name: &str,
        noise_pub: &[u8],
        sign_pub_hex: &str,
    ) -> anyhow::Result<Device> {
        let sign_pub_hex = __normalize(sign_pub_hex)?;
        let sign_pub_hex = sign_pub_hex.as_str();
        let noise_hex = hex::encode(noise_pub);
        // Re-pairing replaces: one device per key, old entries are superseded.
        // A *partial* match (exactly one of the two keys matches an existing
        // device) is a conflict, not a re-pair — accepting it would let an
        // attacker take over a victim's device_id by presenting a fresh
        // noise_pub, or vice versa.
        let partial_collision = self.store.devices.iter().any(|d| {
            let noise_matches = d.noise_pub == noise_hex;
            let id_matches = d.device_id == sign_pub_hex;
            noise_matches != id_matches
        });
        if partial_collision {
            anyhow::bail!("enrollment conflict: key set collides with an existing device");
        }
        // An exact-key re-pair is the same physical device, provably: the app
        // keeps its keypair in IndexedDB, so re-pairing an installed app
        // presents the keys it already had. Its notification choices come
        // forward with it. A phone that re-pairs, comes back fully connected
        // and push-enabled, and is then silent about the one session its owner
        // was waiting on is the failure this feature exists to prevent.
        //
        // `push_subscription` is dropped rather than carried, and the parallel
        // does not hold: a stale endpoint answers 410 and is retired anyway,
        // and the app re-sends its subscription on the next launch. Enrolment
        // is not meant to be an amnesia boundary.
        let notify_models = self
            .store
            .devices
            .iter()
            .find(|d| d.noise_pub == noise_hex && d.device_id == sign_pub_hex)
            .map(|d| d.notify_models.clone())
            .unwrap_or_default();
        self.store
            .devices
            .retain(|d| !(d.noise_pub == noise_hex && d.device_id == sign_pub_hex));
        let dev = Device {
            device_id: sign_pub_hex.to_string(),
            name: name.to_string(),
            noise_pub: noise_hex,
            sign_pub: sign_pub_hex.to_string(),
            enrolled_at: now_ms(),
            push_subscription: None,
            push_failures: 0,
            notify_models,
            last_ip: None,
            last_seen_at: 0,
        };
        self.store.devices.push(dev.clone());
        self.save()?;
        Ok(dev)
    }

    pub fn by_noise_pub(&self, pub_bytes: &[u8]) -> Option<&Device> {
        let hexpub = hex::encode(pub_bytes);
        self.store.devices.iter().find(|d| d.noise_pub == hexpub)
    }

    pub fn device(&self, id: &str) -> Option<&Device> {
        self.store.devices.iter().find(|d| d.device_id == id)
    }

    /// Every enrolled device, for a caller that has to show the operator the
    /// whole list rather than look one up.
    pub fn devices(&self) -> &[Device] {
        &self.store.devices
    }

    /// Records that `device_id` connected from `ip` at `now_ms`.
    ///
    /// **Two addresses are refused outright**, and both would be damaging in
    /// their own way. `<subnet_base>.1` is the server itself — the address
    /// the operator reaches the machine on — and a record carrying it turns a
    /// later revoke into cutting the only route in. Loopback is what every
    /// test stack and every local tool connects from, so recording it would
    /// give a dozen unrelated records the same "tunnel" and make the
    /// two-devices-on-one-address guard fire on a coincidence.
    ///
    /// A refusal is not an error: the connection is real and proceeding, and
    /// there is simply nothing about a tunnel to learn from it.
    pub fn note_seen(
        &mut self,
        device_id: &str,
        ip: std::net::IpAddr,
        now_ms: u64,
        subnet_base: &str,
    ) -> anyhow::Result<()> {
        let text = ip.to_string();
        if ip.is_loopback() || text == format!("{subnet_base}.1") {
            tracing::debug!(%ip, "not a tunnel address; nothing recorded");
            return Ok(());
        }
        let Some(dev) = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
        else {
            return Ok(());
        };
        if dev.last_ip.as_deref() == Some(text.as_str()) && dev.last_seen_at == now_ms {
            return Ok(());
        }
        dev.last_ip = Some(text);
        dev.last_seen_at = now_ms;
        self.save()
    }

    /// Takes `device_id` out of the registry and answers what was taken.
    ///
    /// `Ok(None)` for a record that was not there is deliberate, and it is
    /// not the same as an error. It is what a retry after a half-finished
    /// revoke looks like — the peer went, the record write failed, the
    /// operator tapped again — and treating it as a failure would leave that
    /// row unclearable.
    pub fn remove(&mut self, device_id: &str) -> anyhow::Result<Option<Device>> {
        let Some(idx) = self
            .store
            .devices
            .iter()
            .position(|d| d.device_id == device_id)
        else {
            return Ok(None);
        };
        let taken = self.store.devices.remove(idx);
        self.save()?;
        Ok(Some(taken))
    }

    /// Device ids other than `except` whose last known tunnel address is `ip`.
    ///
    /// One address held by two enrolments is ambiguous, and a revoke that
    /// picked one would disconnect whichever it guessed. The caller refuses
    /// instead — which it can only do if it can see the ambiguity, and only
    /// if a record does not count as colliding with itself.
    pub fn sharing_ip(&self, ip: &str, except: &str) -> Vec<String> {
        self.store
            .devices
            .iter()
            .filter(|d| d.device_id != except && d.last_ip.as_deref() == Some(ip))
            .map(|d| d.device_id.clone())
            .collect()
    }

    /// All stored push subscriptions, for a broadcast notify (device_id = None).
    pub fn devices_with_push(&self) -> Vec<String> {
        self.store
            .devices
            .iter()
            .filter_map(|d| d.push_subscription.clone())
            .collect()
    }

    /// Every push subscription paired with the device that owns it.
    ///
    /// A send that fails has to be attributable, or a persistently dead
    /// endpoint cannot be counted and the log cannot name which one is at
    /// fault — which is what let a working push path look broken while a
    /// retired endpoint failed silently beside it.
    pub fn push_targets(&self) -> Vec<(String, String)> {
        self.store
            .devices
            .iter()
            .filter_map(|d| {
                d.push_subscription
                    .clone()
                    .map(|s| (d.device_id.clone(), s))
            })
            .collect()
    }

    /// How many consecutive sends to this device have been rejected.
    pub fn push_failures(&self, device_id: &str) -> u32 {
        self.device(device_id).map(|d| d.push_failures).unwrap_or(0)
    }

    /// Records the outcome of one send. A delivery clears the count; a
    /// rejection raises it. Saves only when the stored value actually changes,
    /// so a steady stream of deliveries does not rewrite the registry.
    pub fn note_push_outcome(&mut self, device_id: &str, delivered: bool) -> anyhow::Result<()> {
        let Some(dev) = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
        else {
            return Ok(());
        };
        let next = if delivered {
            0
        } else {
            dev.push_failures.saturating_add(1)
        };
        if next == dev.push_failures {
            return Ok(());
        }
        dev.push_failures = next;
        self.save()
    }

    /// Forgets a device's push subscription, leaving the enrollment itself
    /// intact — the device can still connect and re-subscribe.
    pub fn clear_push_subscription(&mut self, device_id: &str) -> anyhow::Result<()> {
        let Some(dev) = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
        else {
            return Ok(());
        };
        if dev.push_subscription.is_none() {
            return Ok(());
        }
        dev.push_subscription = None;
        dev.push_failures = 0;
        self.save()
    }

    /// The sessions this device asked to be told about, empty for a device
    /// that has asked for nothing or is not enrolled at all.
    pub fn notify_models(&self, device_id: &str) -> BTreeSet<String> {
        self.device(device_id)
            .map(|d| d.notify_models.clone())
            .unwrap_or_default()
    }

    /// Every device that asked about this session *and* has somewhere to be
    /// reached, paired with its subscription — the same shape as
    /// `push_targets`, so a send that fails is still attributable to the
    /// device that owns the endpoint.
    ///
    /// An opt-in without a subscription is a preference with no endpoint, and
    /// is not a target.
    pub fn notify_targets(&self, model_id: &str) -> Vec<(String, String)> {
        self.store
            .devices
            .iter()
            .filter(|d| d.notify_models.contains(model_id))
            .filter_map(|d| {
                d.push_subscription
                    .clone()
                    .map(|s| (d.device_id.clone(), s))
            })
            .collect()
    }

    /// Turns one session's alerts on or off for one device. Saves only when
    /// the set actually changes, the way `note_push_outcome` does: a phone
    /// re-asserting a choice it already holds would otherwise spend an atomic
    /// rewrite of the whole registry, under a lock other connections wait on.
    pub fn set_notify(
        &mut self,
        device_id: &str,
        model_id: &str,
        on: bool,
    ) -> Result<(), RegistryError> {
        // Checked here as well as at the frame boundary: this is the only
        // thing that writes the key, and what it writes is kept for the life
        // of the enrolment.
        if !valid_model_id(model_id) {
            return Err(RegistryError::MalformedModelId);
        }
        let dev = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or(RegistryError::UnknownDevice)?;
        // The ceiling is on what is *held*, not on what has been asked for:
        // re-asserting an id already stored adds no key, and switching one off
        // has to keep working at the ceiling or a full device could never
        // change its mind about the sixty-four it picked first.
        //
        // Refused before anything is written, so a refusal leaves the file
        // exactly as it was — a bound that refuses and saves anyway is the
        // growth it exists to stop, arriving one rejected frame at a time.
        if on
            && dev.notify_models.len() >= MAX_NOTIFY_MODELS
            && !dev.notify_models.contains(model_id)
        {
            return Err(RegistryError::TooManyNotify);
        }
        let changed = if on {
            dev.notify_models.insert(model_id.to_string())
        } else {
            dev.notify_models.remove(model_id)
        };
        if !changed {
            return Ok(());
        }
        self.save()
            .map_err(|e| RegistryError::Persist(e.to_string()))
    }

    /// Gives a device a new name. Trimmed first, then refused when blank or
    /// longer than [`proto::payload::DEVICE_NAME_MAX`] characters, and written
    /// only when it changes the stored name.
    pub fn rename(&mut self, device_id: &str, name: &str) -> Result<(), RegistryError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(RegistryError::BlankName);
        }
        if name.chars().count() > proto::payload::DEVICE_NAME_MAX {
            return Err(RegistryError::NameTooLong);
        }
        let dev = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or(RegistryError::UnknownDevice)?;
        if dev.name == name {
            return Ok(());
        }
        dev.name = name.to_string();
        self.save()
            .map_err(|e| RegistryError::Persist(e.to_string()))
    }

    /// Drops every device's opt-ins down to the resident ids in `live`,
    /// answering how many were removed.
    ///
    /// A resident that no longer exists cannot notify anybody, so an opt-in
    /// naming one is a key held for the life of the enrolment against nothing
    /// at all. `live` is the activity map's own id list, which is what the
    /// word "exists" means anywhere else in this system.
    ///
    /// Saves only when something actually changed, the way `set_notify` and
    /// `note_push_outcome` do: this runs on every published activity map, and
    /// the map is published whenever it changes for any reason at all — a
    /// rewrite per change would put an atomic write of the whole store on the
    /// path of every state transition every resident makes.
    pub fn prune_notify(&mut self, live: &BTreeSet<String>) -> anyhow::Result<usize> {
        let mut removed = 0usize;
        for dev in &mut self.store.devices {
            let before = dev.notify_models.len();
            dev.notify_models.retain(|m| live.contains(m));
            removed += before - dev.notify_models.len();
        }
        if removed == 0 {
            return Ok(0);
        }
        self.save()?;
        Ok(removed)
    }

    pub fn set_push_subscription(
        &mut self,
        device_id: &str,
        subscription: &str,
    ) -> anyhow::Result<()> {
        let dev = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or_else(|| anyhow::anyhow!("set_push_subscription for unknown device"))?;
        dev.push_subscription = Some(subscription.to_string());
        self.save()
    }
}
