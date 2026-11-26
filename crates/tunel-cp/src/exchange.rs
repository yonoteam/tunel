//! Durable coordinator exchange bindings.
//!
//! These bindings are authorization state, so they are stored under
//! `control/` and not in the trace store, which evicts old files.

use crate::lockfile;
use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE_NAME: &str = "coordinator-exchanges.json";
const FILE_VERSION: u16 = 1;
pub const VERIFIED_TOOL_ORIGIN_VERSION: u16 = 1;
pub const MAX_COORDINATOR_EXCHANGE_REGISTRY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_COORDINATOR_EXCHANGE_BINDINGS: usize = 4_096;
pub const MAX_COORDINATOR_PARTICIPANT_TOMBSTONES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExchangeRegistryLimits {
    pub max_bytes: usize,
    pub max_bindings: usize,
    pub max_tombstones: usize,
}

impl Default for ExchangeRegistryLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_COORDINATOR_EXCHANGE_REGISTRY_BYTES,
            max_bindings: MAX_COORDINATOR_EXCHANGE_BINDINGS,
            max_tombstones: MAX_COORDINATOR_PARTICIPANT_TOMBSTONES,
        }
    }
}

/// A capability checked at the authenticated registry boundary before an
/// exchange can be initiated.
///
/// External code cannot mint one from caller-supplied capabilities:
///
/// ```compile_fail
/// use proto::payload::ResidentCapabilities;
/// let capabilities = ResidentCapabilities { coordinator: true, can_spawn: false };
/// let _ = tunel_cp::exchange::CoordinatorPrincipal::from_capabilities("forged", capabilities);
/// ```
///
/// Nor can it deserialize one from a caller-chosen id:
///
/// ```compile_fail
/// let _: tunel_cp::exchange::CoordinatorPrincipal =
///     serde_json::from_str(r#"{"model_id":"forged"}"#).unwrap();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorPrincipal {
    model_id: String,
}

impl CoordinatorPrincipal {
    /// Builds authority only from the resident record the trusted registry
    /// lookup authenticated for this dispatch.
    pub(crate) fn from_authenticated_registry_record(
        record: &crate::registry::ResidentRecord,
    ) -> anyhow::Result<Self> {
        if record.model_id.is_empty() || !record.capabilities.coordinator {
            bail!("exchange initiation requires a coordinator resident");
        }
        Ok(Self {
            model_id: record.model_id.clone(),
        })
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    #[cfg(feature = "testing")]
    pub(crate) fn for_test(model_id: &str, coordinator_capability: bool) -> anyhow::Result<Self> {
        if model_id.is_empty() || !coordinator_capability {
            bail!("exchange initiation requires a coordinator resident");
        }
        Ok(Self {
            model_id: model_id.into(),
        })
    }
}

/// The principal that may reply to an exchange. Native reply authority is bound
/// to one native run and a versioned, verified per-agent tool origin.
///
/// An external caller cannot grant itself independent reply authority from an
/// arbitrary model id:
///
/// ```compile_fail
/// let _ = tunel_cp::exchange::ReplyPrincipal::independent("caller-chosen");
/// ```
///
/// Nor can it assemble native authority from public identity fields:
///
/// ```compile_fail
/// let _ = tunel_cp::exchange::ReplyPrincipal::native(
///     tunel_cp::exchange::NativeReplyPrincipal {
///         model_id: "native".into(), owner_id: "owner".into(),
///         owner_epoch: "epoch".into(), native_agent_id: "agent".into(),
///         run_generation: "run".into(), tool_origin: None,
///     }
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyPrincipal {
    authority: ReplyAuthority,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReplyAuthority {
    Independent { model_id: String },
    Native(Box<NativeReplyPrincipal>),
}

impl ReplyPrincipal {
    /// The id must come from the shim connection registered by the control
    /// plane, never a caller-supplied tool argument.
    pub(crate) fn from_authenticated_independent_shim(
        model_id: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let model_id = model_id.into();
        if model_id.is_empty() {
            bail!("authenticated shim identity must not be empty");
        }
        Ok(Self {
            authority: ReplyAuthority::Independent { model_id },
        })
    }

    /// The adapter may call this only after validating the native tool origin
    /// and the per-agent reply path correlated with it.
    pub(crate) fn from_verified_native_origin(origin: VerifiedToolOrigin) -> anyhow::Result<Self> {
        if !origin.is_well_formed() {
            bail!("native reply requires a verified, versioned tool origin");
        }
        Ok(Self {
            authority: ReplyAuthority::Native(Box::new(NativeReplyPrincipal {
                model_id: origin.model_id.clone(),
                owner_id: origin.owner_id.clone(),
                owner_epoch: origin.owner_epoch.clone(),
                native_agent_id: origin.native_agent_id.clone(),
                run_generation: origin.run_generation.clone(),
                tool_origin: origin,
            })),
        })
    }

    fn validates_recipient(&self, recipient_id: &str) -> bool {
        match &self.authority {
            ReplyAuthority::Independent { model_id } => model_id == recipient_id,
            ReplyAuthority::Native(principal) => principal.validates_recipient(recipient_id),
        }
    }
}

/// The authenticated native actor, separate from its execution owner.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeReplyPrincipal {
    model_id: String,
    owner_id: String,
    owner_epoch: String,
    native_agent_id: String,
    run_generation: String,
    tool_origin: VerifiedToolOrigin,
}

impl NativeReplyPrincipal {
    fn validates_recipient(&self, recipient_id: &str) -> bool {
        self.model_id == recipient_id
            && !self.owner_id.is_empty()
            && !self.owner_epoch.is_empty()
            && !self.native_agent_id.is_empty()
            && !self.run_generation.is_empty()
            && self.tool_origin.matches_principal(self)
    }
}

/// Evidence that the request arrived through the native agent's own tool
/// origin rather than an owner-wide relay.
///
/// The token deliberately does not implement `Deserialize`. The exchange
/// registry stores it through a separate private type.
///
/// ```compile_fail
/// let _: tunel_cp::exchange::VerifiedToolOrigin =
///     serde_json::from_str(r#"{"version":1}"#).unwrap();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedToolOrigin {
    version: u16,
    model_id: String,
    owner_id: String,
    owner_epoch: String,
    native_agent_id: String,
    run_generation: String,
}

impl VerifiedToolOrigin {
    /// Only the in-process adapter calls this constructor, after it has
    /// verified the native tool's per-agent origin and response path. A native
    /// id supplied by a caller is not such a verification.
    pub(crate) fn from_native_tool_adapter_origin(
        version: u16,
        model_id: impl Into<String>,
        owner_id: impl Into<String>,
        owner_epoch: impl Into<String>,
        native_agent_id: impl Into<String>,
        run_generation: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let origin = Self {
            version,
            model_id: model_id.into(),
            owner_id: owner_id.into(),
            owner_epoch: owner_epoch.into(),
            native_agent_id: native_agent_id.into(),
            run_generation: run_generation.into(),
        };
        if !origin.is_well_formed() {
            bail!("unsupported or incomplete verified native tool origin");
        }
        Ok(origin)
    }

    fn is_well_formed(&self) -> bool {
        self.version == VERIFIED_TOOL_ORIGIN_VERSION
            && !self.model_id.is_empty()
            && !self.owner_id.is_empty()
            && !self.owner_epoch.is_empty()
            && !self.native_agent_id.is_empty()
            && !self.run_generation.is_empty()
    }

    fn matches_principal(&self, principal: &NativeReplyPrincipal) -> bool {
        let Ok(verified) = Self::from_native_tool_adapter_origin(
            self.version,
            self.model_id.clone(),
            self.owner_id.clone(),
            self.owner_epoch.clone(),
            self.native_agent_id.clone(),
            self.run_generation.clone(),
        ) else {
            return false;
        };
        verified.model_id == principal.model_id
            && verified.owner_id == principal.owner_id
            && verified.owner_epoch == principal.owner_epoch
            && verified.native_agent_id == principal.native_agent_id
            && verified.run_generation == principal.run_generation
    }

    #[cfg(feature = "testing")]
    pub(crate) fn for_test(
        version: u16,
        model_id: impl Into<String>,
        owner_id: impl Into<String>,
        owner_epoch: impl Into<String>,
        native_agent_id: impl Into<String>,
        run_generation: impl Into<String>,
    ) -> Self {
        Self {
            version,
            model_id: model_id.into(),
            owner_id: owner_id.into(),
            owner_epoch: owner_epoch.into(),
            native_agent_id: native_agent_id.into(),
            run_generation: run_generation.into(),
        }
    }
}

/// Public, authority-free metadata for one coordinator exchange.
///
/// Exchange metadata deliberately carries no reply authority:
///
/// ```compile_fail
/// let metadata: tunel_cp::exchange::ExchangeMetadata = todo!();
/// let _authority = metadata.reply_principal;
/// ```
///
/// A returned metadata value is not a reply principal either:
///
/// ```compile_fail
/// fn try_to_reply(
///     registry: &tunel_cp::exchange::ExchangeRegistry,
///     metadata: tunel_cp::exchange::ExchangeMetadata,
/// ) {
///     let _ = registry.authorize_reply(&metadata.exchange_id, &metadata);
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeMetadata {
    pub exchange_id: String,
    pub coordinator_id: String,
    pub recipient_id: String,
}

/// An exchange identity that authorizes no reply until its pending message
/// has been durably written and the binding is committed. It is not
/// serializable and is not exposed to code that a caller controls.
pub(crate) struct ExchangeReservation {
    metadata: ExchangeMetadata,
    reply_principal: ReplyPrincipal,
}

impl ExchangeReservation {
    pub(crate) fn exchange_id(&self) -> &str {
        &self.metadata.exchange_id
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedExchangeBinding {
    exchange_id: String,
    coordinator_id: String,
    recipient_id: String,
    #[serde(default)]
    message_id: Option<String>,
    reply_principal: PersistedReplyPrincipal,
}

impl PersistedExchangeBinding {
    fn from_parts(
        metadata: &ExchangeMetadata,
        message_id: Option<&str>,
        reply_principal: &ReplyPrincipal,
    ) -> Self {
        Self {
            exchange_id: metadata.exchange_id.clone(),
            coordinator_id: metadata.coordinator_id.clone(),
            recipient_id: metadata.recipient_id.clone(),
            message_id: message_id.map(str::to_owned),
            reply_principal: PersistedReplyPrincipal::from(reply_principal),
        }
    }

    fn to_metadata(&self) -> ExchangeMetadata {
        ExchangeMetadata {
            exchange_id: self.exchange_id.clone(),
            coordinator_id: self.coordinator_id.clone(),
            recipient_id: self.recipient_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "native",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
enum PersistedReplyPrincipal {
    Independent { model_id: String },
    Native(Box<PersistedNativeReplyPrincipal>),
}

impl From<&ReplyPrincipal> for PersistedReplyPrincipal {
    fn from(principal: &ReplyPrincipal) -> Self {
        match &principal.authority {
            ReplyAuthority::Independent { model_id } => Self::Independent {
                model_id: model_id.clone(),
            },
            ReplyAuthority::Native(principal) => Self::Native(Box::new(
                PersistedNativeReplyPrincipal::from(principal.as_ref()),
            )),
        }
    }
}

impl PersistedReplyPrincipal {
    fn to_principal(&self) -> anyhow::Result<ReplyPrincipal> {
        match self {
            Self::Independent { model_id } => {
                ReplyPrincipal::from_authenticated_independent_shim(model_id.clone())
            }
            Self::Native(principal) => principal.to_principal(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedNativeReplyPrincipal {
    model_id: String,
    owner_id: String,
    owner_epoch: String,
    native_agent_id: String,
    run_generation: String,
    tool_origin: Option<PersistedVerifiedToolOrigin>,
}

impl From<&NativeReplyPrincipal> for PersistedNativeReplyPrincipal {
    fn from(principal: &NativeReplyPrincipal) -> Self {
        Self {
            model_id: principal.model_id.clone(),
            owner_id: principal.owner_id.clone(),
            owner_epoch: principal.owner_epoch.clone(),
            native_agent_id: principal.native_agent_id.clone(),
            run_generation: principal.run_generation.clone(),
            tool_origin: Some(PersistedVerifiedToolOrigin::from(&principal.tool_origin)),
        }
    }
}

impl PersistedNativeReplyPrincipal {
    fn to_principal(&self) -> anyhow::Result<ReplyPrincipal> {
        let origin = self
            .tool_origin
            .as_ref()
            .context("native exchange principal has no verified origin")?
            .to_origin()?;
        if self.model_id != origin.model_id
            || self.owner_id != origin.owner_id
            || self.owner_epoch != origin.owner_epoch
            || self.native_agent_id != origin.native_agent_id
            || self.run_generation != origin.run_generation
        {
            bail!("native exchange principal differs from its verified origin");
        }
        ReplyPrincipal::from_verified_native_origin(origin)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedVerifiedToolOrigin {
    version: u16,
    model_id: String,
    owner_id: String,
    owner_epoch: String,
    native_agent_id: String,
    run_generation: String,
}

impl From<&VerifiedToolOrigin> for PersistedVerifiedToolOrigin {
    fn from(origin: &VerifiedToolOrigin) -> Self {
        Self {
            version: origin.version,
            model_id: origin.model_id.clone(),
            owner_id: origin.owner_id.clone(),
            owner_epoch: origin.owner_epoch.clone(),
            native_agent_id: origin.native_agent_id.clone(),
            run_generation: origin.run_generation.clone(),
        }
    }
}

impl PersistedVerifiedToolOrigin {
    fn to_origin(&self) -> anyhow::Result<VerifiedToolOrigin> {
        VerifiedToolOrigin::from_native_tool_adapter_origin(
            self.version,
            self.model_id.clone(),
            self.owner_id.clone(),
            self.owner_epoch.clone(),
            self.native_agent_id.clone(),
            self.run_generation.clone(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExchangeRegistry, ExchangeRegistryLimits, PersistedReplyPrincipal, ReplyPrincipal,
    };

    #[test]
    fn native_principals_do_not_make_either_enum_large() {
        assert!(std::mem::size_of::<ReplyPrincipal>() < 128);
        assert!(std::mem::size_of::<PersistedReplyPrincipal>() < 128);
    }

    #[test]
    fn batch_forget_capacity_is_checked_as_one_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ExchangeRegistry::open_with_limits(
            dir.path(),
            ExchangeRegistryLimits {
                max_bytes: usize::MAX,
                max_bindings: usize::MAX,
                max_tombstones: 1,
            },
        )
        .unwrap();
        assert!(registry.ensure_forget_capacity("first").is_ok());
        assert!(registry.ensure_forget_capacity("second").is_ok());
        assert!(registry
            .ensure_forget_capacity_many(&["first".into(), "second".into()])
            .is_err());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeFile {
    version: u16,
    bindings: Vec<PersistedExchangeBinding>,
    forgotten_participants: Vec<String>,
}

impl Default for ExchangeFile {
    fn default() -> Self {
        Self {
            version: FILE_VERSION,
            bindings: Vec::new(),
            forgotten_participants: Vec::new(),
        }
    }
}

/// Exclusive, durable registry of exchange authorization bindings.
pub struct ExchangeRegistry {
    path: PathBuf,
    _lock: lockfile::FileLock,
    file: Mutex<ExchangeFile>,
    limits: ExchangeRegistryLimits,
}

impl ExchangeRegistry {
    pub fn path_under_store(store_dir: &Path) -> PathBuf {
        store_dir.join("control").join(FILE_NAME)
    }

    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        Self::open_with_limits_internal(store_dir, ExchangeRegistryLimits::default())
    }

    pub(crate) fn open_with_limits(
        store_dir: &Path,
        limits: ExchangeRegistryLimits,
    ) -> anyhow::Result<Self> {
        Self::open_with_limits_internal(store_dir, limits)
    }

    fn open_with_limits_internal(
        store_dir: &Path,
        limits: ExchangeRegistryLimits,
    ) -> anyhow::Result<Self> {
        let control = crate::native::control_dir(store_dir)?;
        let path = control.join(FILE_NAME);
        let held = lockfile::exclusive(&lockfile::sibling(&path, ".lock"), true)?;
        let file = match read_bounded(&path, limits.max_bytes, "coordinator exchange registry") {
            Ok(bytes) => serde_json::from_slice::<ExchangeFile>(&bytes)
                .context("decode coordinator exchange registry")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ExchangeFile::default(),
            Err(error) => return Err(error.into()),
        };
        validate_file(&file, limits)?;
        Ok(Self {
            path,
            _lock: held,
            file: Mutex::new(file),
            limits,
        })
    }

    pub fn begin_coordinator_exchange(
        &mut self,
        coordinator: &CoordinatorPrincipal,
        recipient_id: &str,
        reply_principal: ReplyPrincipal,
    ) -> anyhow::Result<ExchangeMetadata> {
        let reservation =
            self.reserve_coordinator_exchange(coordinator, recipient_id, reply_principal)?;
        self.commit_reservation(reservation, None)
    }

    pub(crate) fn reserve_coordinator_exchange(
        &self,
        coordinator: &CoordinatorPrincipal,
        recipient_id: &str,
        reply_principal: ReplyPrincipal,
    ) -> anyhow::Result<ExchangeReservation> {
        if recipient_id.is_empty() || recipient_id == coordinator.model_id {
            bail!("exchange participants must be distinct residents");
        }
        if !reply_principal.validates_recipient(recipient_id) {
            bail!("reply principal does not identify the recipient");
        }

        let file = self.file.lock().expect("exchange registry");
        if file
            .forgotten_participants
            .iter()
            .any(|forgotten| forgotten == &coordinator.model_id || forgotten == recipient_id)
        {
            bail!("exchange participant is permanently forgotten");
        }
        let exchange_id = loop {
            let id = format!("exchange-{}", hex::encode(rand::random::<[u8; 16]>()));
            if file
                .bindings
                .iter()
                .all(|binding| binding.exchange_id != id)
            {
                break id;
            }
        };
        let metadata = ExchangeMetadata {
            exchange_id,
            coordinator_id: coordinator.model_id.clone(),
            recipient_id: recipient_id.into(),
        };
        let mut candidate = file.clone();
        candidate
            .bindings
            .push(PersistedExchangeBinding::from_parts(
                &metadata,
                Some("message-00000000000000000000000000000000"),
                &reply_principal,
            ));
        validate_candidate(&candidate, self.limits)?;
        Ok(ExchangeReservation {
            metadata,
            reply_principal,
        })
    }

    pub(crate) fn commit_coordinator_exchange(
        &mut self,
        reservation: ExchangeReservation,
        message_id: &str,
    ) -> anyhow::Result<ExchangeMetadata> {
        if message_id.is_empty() || message_id == reservation.metadata.exchange_id {
            bail!("committed exchange requires a distinct durable message id");
        }
        self.commit_reservation(reservation, Some(message_id))
    }

    fn commit_reservation(
        &mut self,
        reservation: ExchangeReservation,
        message_id: Option<&str>,
    ) -> anyhow::Result<ExchangeMetadata> {
        let mut file = self.file.lock().expect("exchange registry");
        let mut candidate = file.clone();
        let metadata = reservation.metadata;
        if candidate.forgotten_participants.iter().any(|forgotten| {
            forgotten == &metadata.coordinator_id || forgotten == &metadata.recipient_id
        }) {
            bail!("exchange participant is permanently forgotten");
        }
        if candidate
            .bindings
            .iter()
            .any(|binding| binding.exchange_id == metadata.exchange_id)
        {
            bail!("exchange id is already committed");
        }
        candidate
            .bindings
            .push(PersistedExchangeBinding::from_parts(
                &metadata,
                message_id,
                &reservation.reply_principal,
            ));
        save(&self.path, &candidate, self.limits)?;
        *file = candidate;
        Ok(metadata)
    }

    pub fn get(&self, exchange_id: &str) -> anyhow::Result<Option<ExchangeMetadata>> {
        let file = self.file.lock().expect("exchange registry");
        Ok(file
            .bindings
            .iter()
            .find(|binding| binding.exchange_id == exchange_id)
            .map(PersistedExchangeBinding::to_metadata))
    }

    pub fn authorize_reply(
        &self,
        exchange_id: &str,
        caller: &ReplyPrincipal,
    ) -> anyhow::Result<ExchangeMetadata> {
        let file = self.file.lock().expect("exchange registry");
        let binding = file
            .bindings
            .iter()
            .find(|binding| binding.exchange_id == exchange_id)
            .context("unknown exchange")?;
        let bound_principal = binding.reply_principal.to_principal()?;
        if &bound_principal != caller {
            bail!("caller is not the recipient bound to this exchange");
        }
        Ok(binding.to_metadata())
    }

    /// Removes every exchange that involves a forgotten resident, and records
    /// the resident as forgotten. Repeating the call changes nothing and does
    /// not rewrite an unchanged file.
    pub fn forget_participant(&mut self, model_id: &str) -> anyhow::Result<usize> {
        if model_id.is_empty() {
            bail!("participant id must not be empty");
        }
        let mut file = self.file.lock().expect("exchange registry");
        let mut candidate = file.clone();
        let before = candidate.bindings.len();
        candidate.bindings.retain(|binding| {
            binding.coordinator_id != model_id && binding.recipient_id != model_id
        });
        let removed = before - candidate.bindings.len();
        let already_forgotten = candidate
            .forgotten_participants
            .iter()
            .any(|forgotten| forgotten == model_id);
        if !already_forgotten {
            candidate.forgotten_participants.push(model_id.into());
        }
        if removed != 0 || !already_forgotten {
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
        }
        Ok(removed)
    }

    pub(crate) fn forget_participants(&mut self, model_ids: &[String]) -> anyhow::Result<()> {
        if model_ids.iter().any(String::is_empty) {
            bail!("participant id must not be empty");
        }
        let forgotten = model_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let mut file = self.file.lock().expect("exchange registry");
        let mut candidate = file.clone();
        let before = candidate.bindings.len();
        candidate.bindings.retain(|binding| {
            !forgotten.contains(binding.coordinator_id.as_str())
                && !forgotten.contains(binding.recipient_id.as_str())
        });
        let mut changed = candidate.bindings.len() != before;
        for model_id in model_ids {
            if !candidate
                .forgotten_participants
                .iter()
                .any(|known| known == model_id)
            {
                candidate.forgotten_participants.push(model_id.clone());
                changed = true;
            }
        }
        if changed {
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
        }
        Ok(())
    }

    /// Checks that removing the resident's bindings and adding its durable
    /// tombstone will fit within the limits, before the message and retirement
    /// stores make their irreversible writes. The actual change is validated
    /// again when it is written.
    pub fn ensure_forget_capacity(&self, model_id: &str) -> anyhow::Result<()> {
        if model_id.is_empty() {
            bail!("participant id must not be empty");
        }
        let file = self.file.lock().expect("exchange registry");
        if file
            .forgotten_participants
            .iter()
            .any(|forgotten| forgotten == model_id)
        {
            return Ok(());
        }
        let mut candidate = file.clone();
        candidate.bindings.retain(|binding| {
            binding.coordinator_id != model_id && binding.recipient_id != model_id
        });
        candidate.forgotten_participants.push(model_id.to_owned());
        validate_candidate(&candidate, self.limits)
    }

    pub(crate) fn ensure_forget_capacity_many(&self, model_ids: &[String]) -> anyhow::Result<()> {
        if model_ids.iter().any(String::is_empty) {
            bail!("participant id must not be empty");
        }
        let forgotten = model_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        let file = self.file.lock().expect("exchange registry");
        let mut candidate = file.clone();
        candidate.bindings.retain(|binding| {
            !forgotten.contains(binding.coordinator_id.as_str())
                && !forgotten.contains(binding.recipient_id.as_str())
        });
        for model_id in model_ids {
            if !candidate
                .forgotten_participants
                .iter()
                .any(|known| known == model_id)
            {
                candidate.forgotten_participants.push(model_id.clone());
            }
        }
        validate_candidate(&candidate, self.limits)
    }
}

fn validate_file(file: &ExchangeFile, limits: ExchangeRegistryLimits) -> anyhow::Result<()> {
    if file.version != FILE_VERSION {
        bail!(
            "unsupported coordinator exchange registry version {}",
            file.version
        );
    }
    if file.bindings.len() > limits.max_bindings {
        bail!("coordinator exchange registry exceeds its binding limit");
    }
    if file.forgotten_participants.len() > limits.max_tombstones {
        bail!("coordinator exchange registry exceeds its participant tombstone limit");
    }
    let mut ids = HashSet::new();
    let mut forgotten = HashSet::new();
    for participant in &file.forgotten_participants {
        if participant.is_empty() || !forgotten.insert(participant.as_str()) {
            bail!("invalid or duplicate forgotten exchange participant");
        }
    }
    for binding in &file.bindings {
        let principal = binding.reply_principal.to_principal()?;
        if binding.exchange_id.is_empty()
            || binding.coordinator_id.is_empty()
            || binding.recipient_id.is_empty()
            || binding.message_id.as_ref().is_some_and(|message_id| {
                message_id.is_empty() || message_id == &binding.exchange_id
            })
            || binding.coordinator_id == binding.recipient_id
            || !principal.validates_recipient(&binding.recipient_id)
            || forgotten.contains(binding.coordinator_id.as_str())
            || forgotten.contains(binding.recipient_id.as_str())
            || !ids.insert(binding.exchange_id.as_str())
        {
            bail!("invalid or ambiguous coordinator exchange binding");
        }
    }
    Ok(())
}

fn validate_candidate(file: &ExchangeFile, limits: ExchangeRegistryLimits) -> anyhow::Result<()> {
    validate_file(file, limits)?;
    let text = serde_json::to_string(file)?;
    if text.len() > limits.max_bytes {
        bail!("coordinator exchange registry capacity is full");
    }
    Ok(())
}

fn save(path: &Path, file: &ExchangeFile, limits: ExchangeRegistryLimits) -> anyhow::Result<()> {
    validate_candidate(file, limits)?;
    let text = serde_json::to_string(file)?;
    lockfile::write_replacing(path, &text)?;
    Ok(())
}

fn read_bounded(path: &Path, max_bytes: usize, label: &str) -> std::io::Result<Vec<u8>> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > max_bytes as u64 => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{label} exceeds its byte limit"),
            ));
        }
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    let bytes = std::fs::read(path)?;
    if bytes.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{label} exceeds its byte limit"),
        ));
    }
    Ok(bytes)
}
