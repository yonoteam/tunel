use proto::frame::now_ms;
use proto::lockfile::FileLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The stored resident id length limit exceeds the control plane's sanitized
/// stem and hex suffix. The cross-crate test in `tests/model_id.rs` checks an
/// id minted from a long directory name against this validator.
pub const MAX_MODEL_ID_LEN: usize = 128;

/// The validator accepts only the characters the control plane's
/// `model_id_with_suffix` can emit for systemd unit names. Bound each stored
/// key's size because notification opt-ins persist for an enrolment's lifetime
/// and each update rewrites the whole registry under a shared writer lock.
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

/// The notification opt-in count limit supplements individual id length limits.
/// Otherwise an enrolled phone could grow the registry with valid ids, forcing
/// ever larger atomic rewrites while other writers wait.
///
/// The limit allows many concurrent residents while keeping the file small.
/// The `prune_notify` operation removes ids absent from the activity map.
pub const MAX_NOTIFY_MODELS: usize = 64;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RegistryError {
    #[error("unknown enrollment token")]
    UnknownToken,
    #[error("expired enrollment token")]
    ExpiredToken,
    #[error("failed to persist registry: {0}")]
    Persist(String),
    #[error("not a well-formed resident id")]
    MalformedModelId,
    #[error("no such device")]
    UnknownDevice,
    /// This device already holds [`MAX_NOTIFY_MODELS`] opt-ins.
    #[error("a device may follow at most {MAX_NOTIFY_MODELS} sessions")]
    TooManyNotify,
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
    /// Consecutive failed sends, reset on delivery. A missing field defaults
    /// to zero when reading an older registry.
    #[serde(default)]
    pub push_failures: u32,
    /// An empty opt-in set disables session notifications. Default missing
    /// fields to empty so older registries load without losing enrolments.
    /// Persist the set to preserve choices across upgrades.
    #[serde(default)]
    pub notify_models: BTreeSet<String>,
    /// The WireGuard address this device last connected from. This is the
    /// only link between its enrolment and peer, which have separate lifetimes.
    /// Full removal needs both.
    ///
    /// An absent address does not prove the peer is absent. Default missing
    /// fields so older records load without unpairing devices on upgrade.
    #[serde(default)]
    pub last_ip: Option<String>,
    /// Connection time in milliseconds, used for last-connected display and
    /// to guard against revoking a reassigned address. A peer enrolled after
    /// this time belongs to a later enrolment. Default missing fields so
    /// older registries continue to load.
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
    /// The lock is held across load, modification and save to serialize against
    /// other processes. Never retain a `Registry` across an await.
    _lock: FileLock,
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, reads process state and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_euid() -> u32 {
    0
}

/// Restore the daemon's ownership after a root desk command replaces the
/// mode-0600 registry. Otherwise the new root-owned file prevents the
/// daemon from saving later pairings.
///
/// Only root can restore ownership. A missing file has no owner to
/// preserve, and an existing root:root file needs no change.
pub fn owner_to_restore(existing: Option<(u32, u32)>, euid: u32) -> Option<(u32, u32)> {
    if euid != 0 {
        return None;
    }
    match existing {
        None | Some((0, 0)) => None,
        Some(owner) => Some(owner),
    }
}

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
    /// Lock `<registry>.lock` before reading and hold it through modification,
    /// file fsync, rename and directory fsync. Reading before locking could
    /// restore an already redeemed token from a stale snapshot.
    ///
    /// Acquire `app.registry_lock` first, then this file lock. The mutex
    /// serializes this daemon's handlers. The file lock also serializes desk
    /// commands such as `issue-token` and `pair`.
    ///
    /// Never retain a `Registry` across an await: its blocking file lock
    /// would prevent other writers from proceeding during suspension.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        // Preserve registry ownership on the lock file too. The installer runs
        // `pair` as root against a daemon-owned registry. A root-owned lock
        // would prevent the daemon from reopening it.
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

    /// Create the temporary file with mode 0600 before writing sensitive
    /// registry data. A non-listable directory is insufficient because the
    /// registry path is published. The file contains device records, push
    /// subscriptions and unexpired tokens that grant resident watch and stop
    /// authority. The unit's `UMask=0077` also restricts other creation paths.
    ///
    /// The shared replacement helper uses a unique temporary name, fsyncs
    /// data, restores ownership before rename and fsyncs the parent directory.
    fn save(&self) -> anyhow::Result<()> {
        proto::lockfile::write_replacing_owned(
            &self.path,
            &serde_json::to_vec_pretty(&self.store)?,
            owner_to_restore(current_owner(&self.path), current_euid()),
        )?;
        Ok(())
    }

    /// The function exposes token count to concurrency tests. Lost updates
    /// reduce the count below the number of successful writers even when checks
    /// of individual token redemption pass.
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
        // Replace exact key-pair matches only. Accepting a partial match would
        // let a new Noise or signing key take over an existing device identity.
        let partial_collision = self.store.devices.iter().any(|d| {
            let noise_matches = d.noise_pub == noise_hex;
            let id_matches = d.device_id == sign_pub_hex;
            noise_matches != id_matches
        });
        if partial_collision {
            anyhow::bail!("enrollment conflict: key set collides with an existing device");
        }
        // Preserve notification choices for an exact key-pair match. Installed
        // apps retain their keys in IndexedDB, and re-pairing should not disable
        // their existing session alerts. Matching keys establish credential
        // identity, not physical-device identity.
        //
        // Discard the push endpoint instead: stale endpoints can return 410,
        // and the app sends its current subscription on the next launch.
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

    pub fn devices(&self) -> &[Device] {
        &self.store.devices
    }

    /// The function records neither loopback nor the server's `<subnet_base>.1`
    /// address. The server address could make revocation remove the route into
    /// the host. Unrelated local clients share loopback, which would falsely
    /// trigger the shared-address guard. Keep the connection active when
    /// skipping these addresses: they supply no usable peer association.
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

    /// Removal of an absent identity succeeds without changes, allowing retries
    /// after another caller or an earlier attempt removed the record.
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

    /// Exclude the target itself when finding shared addresses. Revocation
    /// must detect several identities on one tunnel and refuse rather than
    /// disconnect an identity the operator did not target.
    pub fn sharing_ip(&self, ip: &str, except: &str) -> Vec<String> {
        self.store
            .devices
            .iter()
            .filter(|d| d.device_id != except && d.last_ip.as_deref() == Some(ip))
            .map(|d| d.device_id.clone())
            .collect()
    }

    pub fn devices_with_push(&self) -> Vec<String> {
        self.store
            .devices
            .iter()
            .filter_map(|d| d.push_subscription.clone())
            .collect()
    }

    /// Associate endpoints with device ids so failed sends can be logged
    /// and counted per device, including persistent endpoint failures.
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

    pub fn push_failures(&self, device_id: &str) -> u32 {
        self.device(device_id).map(|d| d.push_failures).unwrap_or(0)
    }

    /// Save only on a counter change so successful deliveries with a zero
    /// count do not repeatedly rewrite the registry.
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

    /// Clearing a subscription preserves enrolment so the device can connect
    /// and subscribe again.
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

    /// Return an empty set for an unknown device as well as one without opt-ins.
    pub fn notify_models(&self, device_id: &str) -> BTreeSet<String> {
        self.device(device_id)
            .map(|d| d.notify_models.clone())
            .unwrap_or_default()
    }

    /// Notification targets require both a session opt-in and a push endpoint.
    /// They include device ids so sends remain attributable, as with
    /// `push_targets`.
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

    /// Save only when the set changes. Reasserting an existing choice should
    /// not rewrite the registry while other connections wait on its lock.
    pub fn set_notify(
        &mut self,
        device_id: &str,
        model_id: &str,
        on: bool,
    ) -> Result<(), RegistryError> {
        // Validate at the store boundary too because this key persists for
        // the enrolment's lifetime.
        if !valid_model_id(model_id) {
            return Err(RegistryError::MalformedModelId);
        }
        let dev = self
            .store
            .devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or(RegistryError::UnknownDevice)?;
        // At capacity, still allow removal and reassertion of existing ids.
        // Refuse new keys before writing so rejected frames cannot grow the
        // file or cause a whole-registry rewrite.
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

    /// Remove opt-ins for resident ids absent from the activity map, the
    /// authoritative list of existing residents. Otherwise dead ids would
    /// remain stored for the enrolment's lifetime.
    ///
    /// Save only when an opt-in changes. Running on every map publication
    /// must not add a whole-registry rewrite to every resident transition.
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
