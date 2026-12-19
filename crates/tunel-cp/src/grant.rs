//! Composed filesystem authority for an independent resident.
//!
//! The unit's systemd mount policy is the hard boundary. A harness may narrow
//! that boundary (Codex's resolved sandbox does), and never widens it. The
//! policy stored here is the exact path set compiled for a launch. The
//! resolved sandbox is reported separately by the authenticated shim.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use crate::lockfile::{self, FileLock};

/// How long a replacement launch has to produce its authenticated owner
/// registration before its outcome is reported as unknown. The value allows
/// for slow harness startup and reconnects. The cost is that a replacement
/// that was lost may be reported as awaiting registration for up to two
/// minutes.
pub const GRANT_OUTCOME_DEADLINE_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResolvedSandbox {
    /// The harness adds no path-root restriction. For Codex this is the
    /// measured `dangerFullAccess` result. The systemd policy still applies.
    Unrestricted,
    /// A resolved harness sandbox whose writable set is narrower than the
    /// systemd policy's.
    Restricted { writable_roots: Vec<PathBuf> },
    /// The shim has not reported what the harness resolved.
    #[serde(other)]
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyInput {
    /// systemd `ReadWritePaths` entries compiled for this generation.
    pub writable_roots: Vec<PathBuf>,
    /// Nested systemd read-only overlays, including sensitive pins.
    pub readonly_pins: Vec<PathBuf>,
    /// Roots that stay inaccessible even after a later grant of an ancestor.
    pub permanent_exclusions: Vec<PathBuf>,
    /// `Unknown` is allowed in the launch candidate. It grants no effective
    /// authority until a current shim registration reports the resolved
    /// sandbox.
    pub sandbox: ResolvedSandbox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityPolicy {
    /// Digest of the exact systemd roots, pins, and permanent exclusions. The
    /// resolved harness sandbox is reported at runtime and is not part of the
    /// digest.
    pub revision: String,
    pub writable_roots: Vec<PathBuf>,
    pub readonly_pins: Vec<PathBuf>,
    pub permanent_exclusions: Vec<PathBuf>,
    #[serde(default)]
    pub sandbox: ResolvedSandbox,
}

/// The exact workspace and mandatory harness-state roots for one child launch.
/// The fields are private so that a caller cannot present an arbitrary parent
/// grant as a baseline. The only constructor reads the child's launch
/// specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildAuthorityBaseline {
    workspace_root: PathBuf,
    mandatory_roots: Vec<PathBuf>,
}

impl ChildAuthorityBaseline {
    pub fn from_launch_spec(spec: &crate::launcher::LaunchSpec) -> anyhow::Result<Self> {
        Ok(Self {
            workspace_root: canonical_path(&spec.dir)?,
            mandatory_roots: canonical_set(crate::launcher::writable_state_dirs(
                &spec.home,
                spec.harness,
            ))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathClassification {
    AlreadyAuthorized,
    Expansion {
        readonly_pins: Vec<PathBuf>,
        permanent_exclusions: Vec<PathBuf>,
    },
    Refused {
        exclusion: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredWorkspace {
    pub resident_id: String,
    pub root: PathBuf,
}

pub fn classification_workspaces(
    owner_id: &str,
    workspaces: impl IntoIterator<Item = RegisteredWorkspace>,
) -> Vec<RegisteredWorkspace> {
    workspaces
        .into_iter()
        .filter(|workspace| workspace.resident_id != owner_id)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "warning", content = "details", rename_all = "kebab-case")]
pub enum GrantWarning {
    OtherWorkspace { resident_id: String, root: PathBuf },
    HomeOrRoot,
    SensitivePins(Vec<PathBuf>),
    PermanentExclusions,
    GeneralExpansion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantClassification {
    pub requested_root: PathBuf,
    pub readonly_pins: Vec<PathBuf>,
    pub permanent_exclusions: Vec<PathBuf>,
    pub warnings: Vec<GrantWarning>,
    pub refusal: Option<PathBuf>,
    pub already_authorized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GrantPhase {
    ApprovedDesired,
    StoppingOld,
    StartingNew,
    AwaitingRegistration,
    Effective,
    RollingBack,
    Failed,
}

impl GrantPhase {
    pub(crate) fn is_terminal(&self) -> bool {
        match self {
            Self::Effective | Self::Failed => true,
            Self::ApprovedDesired
            | Self::StoppingOld
            | Self::StartingNew
            | Self::AwaitingRegistration
            | Self::RollingBack => false,
        }
    }

    pub fn next(self) -> Option<Self> {
        use GrantPhase as P;
        match self {
            P::ApprovedDesired => Some(P::StoppingOld),
            P::StoppingOld => Some(P::StartingNew),
            P::StartingNew => Some(P::AwaitingRegistration),
            P::AwaitingRegistration => Some(P::Effective),
            P::Effective | P::RollingBack | P::Failed => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GrantResolution {
    DesiredRegistered,
    RollbackRegistered,
    ConfirmedStopped,
}

/// Durable delivery state of the notice that tells the owner resident a grant
/// reached a terminal outcome. After a reconnect the dispatch is repeated
/// under the same operation id, and the shim discards the duplicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantOutcomeNoticeDelivery {
    Owed,
    Dispatching,
    Delivered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantOperation {
    /// Set only by the store when a pickup changed generation without
    /// changing authority. Pre-reader daemons reject this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_id: Option<String>,
    pub id: String,
    pub owner_id: String,
    pub owner_generation: String,
    pub requested_root: PathBuf,
    pub effective_revision: String,
    pub desired_revision: String,
    pub effective_policy: AuthorityPolicy,
    pub desired_policy: AuthorityPolicy,
    pub approved_readonly_pins: Vec<PathBuf>,
    pub owner_harness: proto::harness::Harness,
    /// The exact resumable session. Older stored operations lack this field.
    /// `request_access` operations always set it and check it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumable_session: Option<String>,
    pub replacement_generation: String,
    pub phase: GrantPhase,
    /// Wall-clock start of the owner-registration outcome deadline. It is
    /// absent only on older records, whose elapsed time cannot be recovered.
    #[serde(default)]
    pub awaiting_registration_since_ms: Option<u64>,
    pub resolution: Option<GrantResolution>,
    #[serde(default)]
    pub registered_desired_policy: Option<AuthorityPolicy>,
    #[serde(default)]
    pub registered_rollback_policy: Option<AuthorityPolicy>,
    #[serde(default)]
    pub rollback_generation: Option<String>,
    #[serde(default)]
    pub replacement_stopped: bool,
    /// Set by the `RollbackMayHaveStarted` evidence: the rollback launch has
    /// reached the point where its unit may be running, so it is treated as
    /// possibly started.
    #[serde(default)]
    pub rollback_may_have_started: bool,
    /// `None` for non-terminal operations and for older records written
    /// without notice delivery. A terminal outcome is set to `Owed` and is sent
    /// only after an authenticated resumed session registers.
    #[serde(default)]
    pub outcome_notice_delivery: Option<GrantOutcomeNoticeDelivery>,
}

impl GrantOperation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner_id: String,
        owner_generation: String,
        requested_root: PathBuf,
        effective_revision: String,
        effective_policy: AuthorityPolicy,
        approved_readonly_pins: Vec<PathBuf>,
        owner_harness: proto::harness::Harness,
        replacement_generation: String,
    ) -> Result<Self, GrantOperationError> {
        let requested_root = canonical_path(&requested_root)?;
        for (name, value) in [
            ("owner id", owner_id.as_str()),
            ("owner generation", owner_generation.as_str()),
            ("effective revision", effective_revision.as_str()),
            ("replacement generation", replacement_generation.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(GrantOperationError::Invalid(anyhow::anyhow!(
                    "grant {name} must not be empty"
                )));
            }
        }
        effective_policy.validate()?;
        let approved_readonly_pins = canonical_set(approved_readonly_pins)?;
        if effective_policy.revision != effective_revision {
            return Err(GrantOperationError::Invalid(anyhow::anyhow!(
                "effective policy revision does not match the bound revision"
            )));
        }
        if effective_policy
            .effective_roots()
            .is_none_or(|roots| roots.is_empty())
        {
            return Err(GrantOperationError::Invalid(anyhow::anyhow!(
                "effective authority must have a known, nonempty composed root set"
            )));
        }
        let desired_policy = effective_policy
            .compose_expansion_for_harness(&requested_root, &approved_readonly_pins, owner_harness)
            .map_err(GrantOperationError::Policy)?;
        if replacement_generation == owner_generation {
            return Err(GrantOperationError::Invalid(anyhow::anyhow!(
                "replacement generation must differ from the current generation"
            )));
        }
        let desired_revision = desired_policy.revision.clone();
        let id = operation_id(
            &owner_id,
            &owner_generation,
            &requested_root,
            &effective_revision,
            &desired_policy.revision,
        );
        Ok(Self {
            predecessor_id: None,
            id,
            owner_id,
            owner_generation,
            requested_root,
            effective_revision,
            desired_revision,
            effective_policy,
            desired_policy,
            approved_readonly_pins,
            owner_harness,
            resumable_session: None,
            replacement_generation,
            phase: GrantPhase::ApprovedDesired,
            awaiting_registration_since_ms: None,
            resolution: None,
            registered_desired_policy: None,
            registered_rollback_policy: None,
            rollback_generation: None,
            replacement_stopped: false,
            rollback_may_have_started: false,
            outcome_notice_delivery: None,
        })
    }

    fn validate(&self) -> anyhow::Result<()> {
        let rebuilt = Self::new(
            self.owner_id.clone(),
            self.owner_generation.clone(),
            self.requested_root.clone(),
            self.effective_revision.clone(),
            self.effective_policy.clone(),
            self.approved_readonly_pins.clone(),
            self.owner_harness,
            self.replacement_generation.clone(),
        )?;
        if rebuilt.id != self.id
            || rebuilt.desired_revision != self.desired_revision
            || rebuilt.desired_policy != self.desired_policy
            || rebuilt.requested_root != self.requested_root
            || rebuilt.approved_readonly_pins != self.approved_readonly_pins
        {
            anyhow::bail!("grant operation identity or desired revision is invalid");
        }
        self.registered_desired_policy
            .as_ref()
            .map(AuthorityPolicy::validate)
            .transpose()?;
        self.registered_rollback_policy
            .as_ref()
            .map(AuthorityPolicy::validate)
            .transpose()?;
        validate_operation_phase(self)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRequestResult {
    Created(String),
    Existing(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantTransitionEvidence {
    NoAdditionalEvidence,
    OldGenerationStopped,
    ReplacementMayHaveStarted,
    MayHaveStartedUnknown,
    HarnessConfigurationChanged,
    ReplacementStopped,
    RollbackMayHaveStarted {
        generation: String,
    },
    Registered {
        generation: String,
        revision: String,
        sandbox: ResolvedSandbox,
    },
    RollbackRegistered {
        generation: String,
        revision: String,
        sandbox: ResolvedSandbox,
    },
    NoProcessesRemain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantTransitionEffect {
    None,
    EnterReconfiguring,
    RegisteredRunning,
    ConfirmedStopped,
}

impl GrantTransitionEffect {
    /// The lifecycle event the registry may apply after the durable
    /// compare-and-set that produced this effect has succeeded. Intermediate
    /// phase changes deliberately produce no lifecycle event.
    pub fn lifecycle_event(self) -> Option<crate::lifecycle::Event> {
        match self {
            Self::None => None,
            Self::EnterReconfiguring => Some(crate::lifecycle::Event::ReconfigurationDeclared),
            Self::RegisteredRunning => Some(crate::lifecycle::Event::ReconfigurationRegistered),
            Self::ConfirmedStopped => Some(crate::lifecycle::Event::ReconfigurationGone),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantStoreError {
    StaleTransition,
    InvalidTransition,
    UnresolvedReplacement,
    RegistrationMismatch,
    Persistence(String),
}

impl std::fmt::Display for GrantStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::StaleTransition => "grant phase compare-and-set is stale",
            Self::InvalidTransition => "grant phase edge or evidence is invalid",
            Self::UnresolvedReplacement => "replacement outcome is unresolved",
            Self::RegistrationMismatch => {
                "registration evidence does not match the bound generation and revision"
            }
            Self::Persistence(_) => "write-grant store persistence failed",
        })
    }
}

impl std::error::Error for GrantStoreError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantPolicyRefusal {
    HarnessConfigurationUnsupported,
    EffectiveAuthorityUnknown,
    PermanentExclusion,
}

#[derive(Debug)]
pub enum GrantOperationError {
    Invalid(anyhow::Error),
    Policy(GrantPolicyRefusal),
}

impl std::fmt::Display for GrantOperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(f),
            Self::Policy(refusal) => refusal.fmt(f),
        }
    }
}

impl std::error::Error for GrantOperationError {}

impl From<anyhow::Error> for GrantOperationError {
    fn from(error: anyhow::Error) -> Self {
        Self::Invalid(error)
    }
}

impl std::fmt::Display for GrantPolicyRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HarnessConfigurationUnsupported => "harness-configuration-unsupported",
            Self::EffectiveAuthorityUnknown => "effective-authority-unknown",
            Self::PermanentExclusion => "permanent-exclusion",
        })
    }
}

impl std::error::Error for GrantPolicyRefusal {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantStoreFile {
    version: u32,
    operations: BTreeMap<String, GrantOperation>,
}

/// The durable write-grant records. The file sits beside the trace files and
/// is written independently of them.
pub struct GrantStore {
    path: PathBuf,
    operations: BTreeMap<String, GrantOperation>,
    _lock: FileLock,
}

#[derive(Clone, Copy)]
struct AuthorityHead<'a> {
    id: &'a str,
    generation: &'a str,
    revision: &'a str,
    policy: &'a AuthorityPolicy,
}

// Enable only after the watchdog's rollback build can read linked records.
const CREATE_GRANT_LINKS: bool = true;

impl GrantStore {
    pub fn path_under_store(store_dir: &Path) -> PathBuf {
        store_dir.join("control").join("write-grants.json")
    }

    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        let control = store_dir.join("control");
        fs::create_dir_all(&control)?;
        fs::set_permissions(&control, fs::Permissions::from_mode(0o700))?;
        let path = Self::path_under_store(store_dir);
        let lock_path = lockfile::sibling(&path, ".lock");
        let lock = lockfile::exclusive(&lock_path, true)?;
        let operations = match fs::read(&path) {
            Ok(bytes) => {
                let saved: GrantStoreFile = serde_json::from_slice(&bytes)?;
                if saved.version != 2 {
                    anyhow::bail!("unsupported write-grant store version {}", saved.version);
                }
                for (id, operation) in &saved.operations {
                    operation.validate()?;
                    if id != &operation.id {
                        anyhow::bail!("write-grant store key does not match operation identity");
                    }
                    validate_operation_phase(operation)?;
                }
                // Check linked chains before recovery can launch any worker.
                let linked: BTreeSet<_> = saved
                    .operations
                    .values()
                    .filter(|op| op.predecessor_id.is_some())
                    .map(|op| &op.owner_id)
                    .collect();
                for owner in linked {
                    validate_linked_history(&saved.operations, owner)?;
                }
                saved.operations
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            operations,
            _lock: lock,
        })
    }

    pub fn get(&self, id: &str) -> Option<&GrantOperation> {
        self.operations.get(id)
    }

    pub fn operations(&self) -> impl Iterator<Item = &GrantOperation> {
        self.operations.values()
    }

    pub fn pending_outcome_notices(&self, owner_id: &str) -> Vec<GrantOperation> {
        self.operations
            .values()
            .filter(|operation| {
                operation.owner_id == owner_id
                    && operation.phase.is_terminal()
                    && matches!(
                        operation.outcome_notice_delivery,
                        Some(
                            GrantOutcomeNoticeDelivery::Owed
                                | GrantOutcomeNoticeDelivery::Dispatching
                        )
                    )
            })
            .cloned()
            .collect()
    }

    pub fn begin_outcome_notice_dispatch(&mut self, id: &str) -> anyhow::Result<bool> {
        self.transition_outcome_notice(
            id,
            GrantOutcomeNoticeDelivery::Owed,
            GrantOutcomeNoticeDelivery::Dispatching,
            true,
        )
    }

    pub fn release_outcome_notice(&mut self, id: &str) -> anyhow::Result<bool> {
        self.transition_outcome_notice(
            id,
            GrantOutcomeNoticeDelivery::Dispatching,
            GrantOutcomeNoticeDelivery::Owed,
            false,
        )
    }

    pub fn acknowledge_outcome_notice(&mut self, id: &str) -> anyhow::Result<bool> {
        self.transition_outcome_notice(
            id,
            GrantOutcomeNoticeDelivery::Dispatching,
            GrantOutcomeNoticeDelivery::Delivered,
            false,
        )
    }

    fn transition_outcome_notice(
        &mut self,
        id: &str,
        expected: GrantOutcomeNoticeDelivery,
        next: GrantOutcomeNoticeDelivery,
        replay_dispatching: bool,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.operations.get(id) else {
            return Ok(false);
        };
        if !current.phase.is_terminal()
            || (current.outcome_notice_delivery != Some(expected)
                && !(replay_dispatching
                    && current.outcome_notice_delivery
                        == Some(GrantOutcomeNoticeDelivery::Dispatching)))
        {
            return Ok(false);
        }
        let mut proposed = self.operations.clone();
        proposed
            .get_mut(id)
            .expect("the operation was just found")
            .outcome_notice_delivery = Some(next);
        self.save_operations(&proposed)?;
        self.operations = proposed;
        Ok(true)
    }

    pub fn request(&mut self, operation: GrantOperation) -> anyhow::Result<GrantRequestResult> {
        self.admit(operation, false)
    }

    pub(crate) fn request_revalidated(
        &mut self,
        proof: crate::daemon::RevalidatedGrant<'_>,
    ) -> anyhow::Result<GrantRequestResult> {
        let (operation, owner) = proof.into_parts()?;
        self.request_registered(operation, owner)
    }

    fn request_registered(
        &mut self,
        operation: GrantOperation,
        owner: &crate::registry::ResidentRecord,
    ) -> anyhow::Result<GrantRequestResult> {
        let authority = &owner.execution.authority;
        if owner.model_id != operation.owner_id
            || owner.harness != operation.owner_harness
            || owner.session_id.is_none()
            || owner.session_id != operation.resumable_session
            || authority.effective_generation.as_deref() != Some(&operation.owner_generation)
            || authority.effective.as_ref() != Some(&operation.effective_policy)
        {
            anyhow::bail!("write grant differs from the registered owner");
        }
        self.admit(operation, CREATE_GRANT_LINKS)
    }

    /// Write a successor with the later release's encoding for recovery
    /// tests. Production admission always needs the live registry proof.
    #[cfg(feature = "testing")]
    pub fn write_linked_fixture(&mut self, operation: GrantOperation) -> anyhow::Result<()> {
        self.admit(operation, true)?;
        Ok(())
    }

    fn admit(
        &mut self,
        mut operation: GrantOperation,
        allow_relaunch: bool,
    ) -> anyhow::Result<GrantRequestResult> {
        operation.validate()?;
        if operation.predecessor_id.is_some()
            || operation.phase != GrantPhase::ApprovedDesired
            || operation.resolution.is_some()
            || operation.registered_desired_policy.is_some()
            || operation.registered_rollback_policy.is_some()
            || operation.rollback_generation.is_some()
            || operation.replacement_stopped
            || operation.rollback_may_have_started
        {
            anyhow::bail!("new write-grant requests must start in the approved phase");
        }
        if let Some(existing) = self.operations.get(&operation.id) {
            if existing.owner_id != operation.owner_id
                || existing.owner_generation != operation.owner_generation
                || existing.requested_root != operation.requested_root
                || existing.effective_revision != operation.effective_revision
                || existing.desired_revision != operation.desired_revision
                || existing.effective_policy != operation.effective_policy
                || existing.desired_policy != operation.desired_policy
                || existing.approved_readonly_pins != operation.approved_readonly_pins
                || existing.owner_harness != operation.owner_harness
                || existing.resumable_session != operation.resumable_session
            {
                anyhow::bail!("write-grant operation identity collision");
            }
            return Ok(GrantRequestResult::Existing(existing.id.clone()));
        }
        let owner_operations: Vec<_> = self
            .operations
            .values()
            .filter(|entry| entry.owner_id == operation.owner_id)
            .collect();
        for existing in &owner_operations {
            if matches!(
                existing.phase,
                GrantPhase::ApprovedDesired
                    | GrantPhase::StoppingOld
                    | GrantPhase::StartingNew
                    | GrantPhase::AwaitingRegistration
                    | GrantPhase::RollingBack
            ) {
                anyhow::bail!("owner already has an unresolved write-grant operation");
            }
        }
        if !owner_operations.is_empty() {
            let Some(head) = current_authority_head(&owner_operations)? else {
                anyhow::bail!("owner has no active durable write-grant authority");
            };
            if operation.effective_revision != head.revision
                || operation.effective_policy != *head.policy
            {
                anyhow::bail!("new write grant does not extend the owner's current authority head");
            }
            if operation.owner_generation != head.generation {
                if !allow_relaunch
                    || owner_operations
                        .iter()
                        .any(|old| uses_generation(old, &operation.owner_generation))
                {
                    anyhow::bail!("write grant does not have a fresh registered generation");
                }
                operation.predecessor_id = Some(head.id.to_owned());
            }
        }
        let id = operation.id.clone();
        let mut proposed = self.operations.clone();
        proposed.insert(id.clone(), operation);
        validate_linked_history(&proposed, &proposed[&id].owner_id)?;
        self.save_operations(&proposed)
            .map_err(|error| GrantStoreError::Persistence(error.to_string()))?;
        self.operations = proposed;
        Ok(GrantRequestResult::Created(id))
    }

    /// Moves an operation along one legal phase transition if its phase is
    /// still `expected`, and saves it. Registration evidence is checked again
    /// here before the desired policy can become effective.
    pub fn compare_and_set(
        &mut self,
        id: &str,
        expected: GrantPhase,
        next: GrantPhase,
        evidence: GrantTransitionEvidence,
    ) -> Result<GrantTransitionEffect, GrantStoreError> {
        self.compare_and_set_at(id, expected, next, evidence, proto::frame::now_ms())
    }

    #[cfg(feature = "testing")]
    pub fn compare_and_set_at_for_test(
        &mut self,
        id: &str,
        expected: GrantPhase,
        next: GrantPhase,
        evidence: GrantTransitionEvidence,
        now_ms: u64,
    ) -> Result<GrantTransitionEffect, GrantStoreError> {
        self.compare_and_set_at(id, expected, next, evidence, now_ms)
    }

    fn compare_and_set_at(
        &mut self,
        id: &str,
        expected: GrantPhase,
        next: GrantPhase,
        evidence: GrantTransitionEvidence,
        now_ms: u64,
    ) -> Result<GrantTransitionEffect, GrantStoreError> {
        let current = self
            .operations
            .get(id)
            .ok_or(GrantStoreError::StaleTransition)?;
        if current.phase != expected {
            return Err(GrantStoreError::StaleTransition);
        }
        let mut updated = current.clone();
        use GrantPhase as P;
        use GrantTransitionEvidence as E;
        let effect = match (expected, next, evidence) {
            (P::ApprovedDesired, P::StoppingOld, E::NoAdditionalEvidence) => {
                GrantTransitionEffect::EnterReconfiguring
            }
            (P::StoppingOld, P::StartingNew, E::OldGenerationStopped) => {
                GrantTransitionEffect::None
            }
            (P::StartingNew, P::AwaitingRegistration, E::ReplacementMayHaveStarted) => {
                GrantTransitionEffect::None
            }
            (
                P::AwaitingRegistration,
                P::Effective,
                E::Registered {
                    generation,
                    revision,
                    sandbox,
                },
            ) => {
                if generation != updated.replacement_generation
                    || revision != updated.desired_revision
                {
                    return Err(GrantStoreError::RegistrationMismatch);
                }
                let sandbox_matches = updated.desired_policy.accepts_resolved_sandbox(&sandbox);
                let registered = updated
                    .desired_policy
                    .with_resolved_sandbox(sandbox)
                    .map_err(|_| GrantStoreError::InvalidTransition)?;
                if !sandbox_matches
                    || !registered.classify_root(&updated.requested_root).is_ok_and(
                        |classification| classification == PathClassification::AlreadyAuthorized,
                    )
                {
                    return Err(GrantStoreError::RegistrationMismatch);
                }
                updated.registered_desired_policy = Some(registered);
                updated.resolution = Some(GrantResolution::DesiredRegistered);
                updated.phase = next;
                GrantTransitionEffect::RegisteredRunning
            }
            (
                P::AwaitingRegistration,
                P::RollingBack,
                E::Registered {
                    generation,
                    revision,
                    sandbox,
                },
            ) => {
                if generation != updated.replacement_generation
                    || revision != updated.desired_revision
                {
                    return Err(GrantStoreError::RegistrationMismatch);
                }
                let sandbox_matches = updated.desired_policy.accepts_resolved_sandbox(&sandbox);
                let registered = updated
                    .desired_policy
                    .with_resolved_sandbox(sandbox)
                    .map_err(|_| GrantStoreError::InvalidTransition)?;
                if sandbox_matches
                    && registered.classify_root(&updated.requested_root).is_ok_and(
                        |classification| classification == PathClassification::AlreadyAuthorized,
                    )
                {
                    return Err(GrantStoreError::InvalidTransition);
                }
                updated.phase = next;
                GrantTransitionEffect::None
            }
            (P::AwaitingRegistration, P::RollingBack, E::HarnessConfigurationChanged) => {
                updated.phase = next;
                GrantTransitionEffect::None
            }
            (P::RollingBack, P::RollingBack, E::ReplacementStopped) => {
                updated.replacement_stopped = true;
                GrantTransitionEffect::None
            }
            (P::RollingBack, P::RollingBack, E::RollbackMayHaveStarted { generation }) => {
                if !updated.replacement_stopped
                    || generation.trim().is_empty()
                    || generation == updated.replacement_generation
                {
                    return Err(GrantStoreError::InvalidTransition);
                }
                updated.rollback_generation = Some(generation);
                updated.rollback_may_have_started = true;
                GrantTransitionEffect::None
            }
            (P::AwaitingRegistration, P::Failed, E::MayHaveStartedUnknown) => {
                return Err(GrantStoreError::UnresolvedReplacement);
            }
            (
                P::ApprovedDesired
                | P::StoppingOld
                | P::StartingNew
                | P::AwaitingRegistration
                | P::RollingBack,
                P::Failed,
                E::NoProcessesRemain,
            ) => {
                updated.resolution = Some(GrantResolution::ConfirmedStopped);
                updated.replacement_stopped = true;
                updated.phase = next;
                GrantTransitionEffect::ConfirmedStopped
            }
            (
                P::RollingBack,
                P::Failed,
                E::RollbackRegistered {
                    generation,
                    revision,
                    sandbox,
                },
            ) => {
                if !updated.replacement_stopped {
                    return Err(GrantStoreError::InvalidTransition);
                }
                if !updated.rollback_may_have_started
                    || updated.rollback_generation.as_deref() != Some(generation.as_str())
                {
                    return Err(GrantStoreError::InvalidTransition);
                }
                if generation.trim().is_empty()
                    || generation == updated.replacement_generation
                    || revision != updated.effective_revision
                {
                    return Err(GrantStoreError::RegistrationMismatch);
                }
                let sandbox_matches = updated.effective_policy.accepts_resolved_sandbox(&sandbox);
                let registered = updated
                    .effective_policy
                    .with_resolved_sandbox(sandbox)
                    .map_err(|_| GrantStoreError::InvalidTransition)?;
                if registered.effective_roots().is_none() || !sandbox_matches {
                    return Err(GrantStoreError::InvalidTransition);
                }
                updated.rollback_generation = Some(generation);
                updated.registered_rollback_policy = Some(registered);
                updated.resolution = Some(GrantResolution::RollbackRegistered);
                updated.phase = next;
                GrantTransitionEffect::RegisteredRunning
            }
            (P::AwaitingRegistration, P::AwaitingRegistration, E::MayHaveStartedUnknown) => {
                return Err(GrantStoreError::UnresolvedReplacement);
            }
            _ => return Err(GrantStoreError::InvalidTransition),
        };
        if next == P::AwaitingRegistration && updated.awaiting_registration_since_ms.is_none() {
            updated.awaiting_registration_since_ms = Some(now_ms);
        }
        if next == P::RollingBack {
            updated.awaiting_registration_since_ms = None;
        }
        if updated.phase != next {
            updated.phase = next;
        }
        if matches!(next, P::Effective | P::Failed) && updated.outcome_notice_delivery.is_none() {
            updated.outcome_notice_delivery = Some(GrantOutcomeNoticeDelivery::Owed);
        }
        validate_operation_phase(&updated).map_err(|_| GrantStoreError::InvalidTransition)?;
        let mut proposed = self.operations.clone();
        proposed.insert(id.to_string(), updated);
        validate_linked_history(&proposed, &proposed[id].owner_id)
            .map_err(|_| GrantStoreError::InvalidTransition)?;
        self.save_operations(&proposed)
            .map_err(|error| GrantStoreError::Persistence(error.to_string()))?;
        self.operations = proposed;
        Ok(effect)
    }

    /// The desired policy is returned for spawning only after registration
    /// moved the operation to `Effective`. Every staged or rollback phase
    /// returns the old policy, which is then the only delegation authority.
    pub fn authorization_policy(&self, id: &str) -> Option<&AuthorityPolicy> {
        let operation = self.operations.get(id)?;
        match (&operation.phase, &operation.resolution) {
            (GrantPhase::Effective, _) => operation.registered_desired_policy.as_ref(),
            (GrantPhase::Failed, Some(GrantResolution::RollbackRegistered)) => {
                operation.registered_rollback_policy.as_ref()
            }
            _ => Some(&operation.effective_policy),
        }
    }

    pub fn authorized_generation(&self, id: &str) -> Option<&str> {
        let operation = self.operations.get(id)?;
        match operation.phase {
            GrantPhase::Effective => Some(&operation.replacement_generation),
            GrantPhase::Failed => match operation.resolution {
                Some(GrantResolution::RollbackRegistered) => {
                    operation.rollback_generation.as_deref()
                }
                Some(GrantResolution::ConfirmedStopped) => None,
                _ => Some(&operation.owner_generation),
            },
            _ => Some(&operation.owner_generation),
        }
    }

    fn save_operations(&self, operations: &BTreeMap<String, GrantOperation>) -> anyhow::Result<()> {
        let saved = GrantStoreFile {
            version: 2,
            operations: operations.clone(),
        };
        let text = serde_json::to_string_pretty(&saved)?;
        lockfile::write_replacing(&self.path, &text)?;
        Ok(())
    }
}

// A later replacement or rollback nonce can invalidate an earlier link.
// Enforce the recovery invariant before saving a changed owner's history.
// Legacy owners without links retain their admission-time history check.
fn validate_linked_history(
    operations: &BTreeMap<String, GrantOperation>,
    owner: &str,
) -> anyhow::Result<()> {
    let history: Vec<_> = operations
        .values()
        .filter(|op| op.owner_id == owner)
        .collect();
    if history.iter().any(|op| op.predecessor_id.is_some()) {
        current_authority_head(&history)?;
    }
    Ok(())
}

fn uses_generation(op: &GrantOperation, generation: &str) -> bool {
    op.owner_generation == generation
        || op.replacement_generation == generation
        || op.rollback_generation.as_deref() == Some(generation)
}

fn output(op: &GrantOperation) -> Option<AuthorityHead<'_>> {
    match op.resolution.as_ref()? {
        GrantResolution::DesiredRegistered => Some(AuthorityHead {
            id: &op.id,
            generation: &op.replacement_generation,
            revision: &op.desired_revision,
            policy: op.registered_desired_policy.as_ref()?,
        }),
        GrantResolution::RollbackRegistered => Some(AuthorityHead {
            id: &op.id,
            generation: op.rollback_generation.as_deref()?,
            revision: &op.effective_revision,
            policy: op.registered_rollback_policy.as_ref()?,
        }),
        GrantResolution::ConfirmedStopped => None,
    }
}

/// Each owner's operations form one chain. A pending or stopped operation
/// consumes its predecessor, but has no output from which to grant again.
fn current_authority_head<'a>(
    history: &[&'a GrantOperation],
) -> anyhow::Result<Option<AuthorityHead<'a>>> {
    let mut next = BTreeMap::new();
    let mut root = None;
    for &op in history {
        let mut parents = history
            .iter()
            .filter_map(|other| output(other))
            .filter(|head| {
                head.id != op.id
                    && head.revision == op.effective_revision
                    && head.policy == &op.effective_policy
                    && match &op.predecessor_id {
                        Some(id) => head.id == id,
                        None => head.generation == op.owner_generation,
                    }
            });
        if let Some(parent) = parents.next() {
            if parents.next().is_some() || next.insert(parent.id, op).is_some() {
                anyhow::bail!("ambiguous write-grant predecessor or fork");
            }
        } else if op.predecessor_id.is_some() || root.replace(op).is_some() {
            anyhow::bail!("missing write-grant predecessor or multiple roots");
        }
    }
    let Some(mut tip) = root else {
        anyhow::bail!("cyclic write-grant history")
    };
    while let Some(child) = next.remove(tip.id.as_str()) {
        if child.predecessor_id.is_some()
            && history.iter().any(|other| {
                other.id != child.id && uses_generation(other, &child.owner_generation)
            })
        {
            anyhow::bail!("linked grant reuses an owner generation");
        }
        tip = child;
    }
    if !next.is_empty() {
        anyhow::bail!("disconnected write-grant cycle");
    }
    Ok(output(tip))
}

fn operation_id(
    owner: &str,
    generation: &str,
    path: &Path,
    effective_revision: &str,
    desired_revision: &str,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"tunel.write-grant-operation.v2\0");
    for part in [
        owner.as_bytes(),
        generation.as_bytes(),
        path.as_os_str().as_encoded_bytes(),
        effective_revision.as_bytes(),
        desired_revision.as_bytes(),
    ] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    format!("grant:{}", hex::encode(digest.finalize()))
}

fn validate_operation_phase(operation: &GrantOperation) -> anyhow::Result<()> {
    if !operation.phase.is_terminal() && operation.outcome_notice_delivery.is_some() {
        anyhow::bail!("only a terminal grant may carry an outcome notice state");
    }
    if operation.phase != GrantPhase::Effective && operation.registered_desired_policy.is_some() {
        anyhow::bail!("only an effective operation may store desired registration");
    }
    if operation.phase != GrantPhase::Failed && operation.registered_rollback_policy.is_some() {
        anyhow::bail!("only a terminal rollback may store rollback registration");
    }
    if operation.replacement_stopped
        && !matches!(
            operation.phase,
            GrantPhase::RollingBack | GrantPhase::Failed
        )
    {
        anyhow::bail!("replacement cessation is only valid during rollback or at termination");
    }
    match (operation.phase, &operation.resolution) {
        (GrantPhase::Effective, Some(GrantResolution::DesiredRegistered))
            if operation
                .registered_desired_policy
                .as_ref()
                .is_some_and(|policy| {
                    policy.revision == operation.desired_revision
                        && policy.sandbox == operation.desired_policy.sandbox
                        && policy.classify_root(&operation.requested_root).is_ok_and(
                            |classification| {
                                classification == PathClassification::AlreadyAuthorized
                            },
                        )
                        && policy
                            .effective_roots()
                            .is_some_and(|roots| !roots.is_empty())
                }) => {}
        (GrantPhase::Failed, Some(GrantResolution::RollbackRegistered))
            if operation.replacement_stopped
                && operation.rollback_may_have_started
                && operation
                    .rollback_generation
                    .as_ref()
                    .is_some_and(|generation| {
                        !generation.is_empty() && generation != &operation.replacement_generation
                    })
                && operation
                    .registered_rollback_policy
                    .as_ref()
                    .is_some_and(|policy| {
                        policy.revision == operation.effective_revision
                            && policy.sandbox == operation.effective_policy.sandbox
                            && policy
                                .effective_roots()
                                .is_some_and(|roots| !roots.is_empty())
                    }) => {}
        (GrantPhase::Failed, Some(GrantResolution::ConfirmedStopped))
            if operation.registered_desired_policy.is_none()
                && operation.registered_rollback_policy.is_none() => {}
        (
            GrantPhase::ApprovedDesired
            | GrantPhase::StoppingOld
            | GrantPhase::StartingNew
            | GrantPhase::AwaitingRegistration
            | GrantPhase::RollingBack,
            None,
        ) if operation.registered_desired_policy.is_none()
            && operation.registered_rollback_policy.is_none()
            && match operation.phase {
                GrantPhase::RollingBack => {
                    operation.rollback_may_have_started == operation.rollback_generation.is_some()
                        && (!operation.rollback_may_have_started || operation.replacement_stopped)
                }
                _ => {
                    operation.rollback_generation.is_none() && !operation.rollback_may_have_started
                }
            } => {}
        _ => anyhow::bail!("grant phase and terminal resolution are inconsistent"),
    }
    Ok(())
}

impl AuthorityPolicy {
    pub fn compile(input: PolicyInput) -> anyhow::Result<Self> {
        let writable_roots = canonical_set(input.writable_roots)?;
        let readonly_pins = canonical_set(input.readonly_pins)?;
        let permanent_exclusions = canonical_set(input.permanent_exclusions)?;
        let revision = policy_revision(&writable_roots, &readonly_pins, &permanent_exclusions);
        let sandbox = canonical_sandbox(input.sandbox)?;
        Ok(Self {
            revision,
            writable_roots,
            readonly_pins,
            permanent_exclusions,
            sandbox,
        })
    }

    /// Adds the harness's resolved, authenticated root set to this launch
    /// candidate without changing its systemd revision.
    pub fn with_resolved_sandbox(&self, sandbox: ResolvedSandbox) -> anyhow::Result<Self> {
        let mut policy = self.clone();
        policy.sandbox = canonical_sandbox(sandbox)?;
        Ok(policy)
    }

    /// A launch compiled with `Unknown` accepts any report other than
    /// `Unknown`, which is how the harness's sandbox is measured.
    pub fn accepts_resolved_sandbox(&self, reported: &ResolvedSandbox) -> bool {
        !matches!(reported, ResolvedSandbox::Unknown)
            && (matches!(self.sandbox, ResolvedSandbox::Unknown) || self.sandbox == *reported)
    }

    /// Validates persisted policy values, including their canonical paths and
    /// digest. A value that deserialized is not yet valid authority.
    pub fn validate(&self) -> anyhow::Result<()> {
        let rebuilt = Self::compile(PolicyInput {
            writable_roots: self.writable_roots.clone(),
            readonly_pins: self.readonly_pins.clone(),
            permanent_exclusions: self.permanent_exclusions.clone(),
            sandbox: self.sandbox.clone(),
        })?;
        if rebuilt != *self {
            anyhow::bail!("authority policy is not canonical or its revision is invalid");
        }
        if self.writable_roots.is_empty() || self.revision.is_empty() {
            anyhow::bail!("authority policy needs writable roots and a revision");
        }
        Ok(())
    }

    /// The only function that produces warnings for a prospective grant. Every
    /// matching condition adds its warning, including nested pins and
    /// permanent exclusions under a requested ancestor.
    pub fn classify_grant_root(
        &self,
        requested: &Path,
        home: &Path,
        registered_workspaces: &[RegisteredWorkspace],
    ) -> anyhow::Result<GrantClassification> {
        let requested_root = canonical_path(requested)?;
        let base = self.classify_root(&requested_root)?;
        let (readonly_pins, permanent_exclusions, refusal, already_authorized) = match base {
            PathClassification::AlreadyAuthorized => (Vec::new(), Vec::new(), None, true),
            PathClassification::Expansion {
                readonly_pins,
                permanent_exclusions,
            } => (readonly_pins, permanent_exclusions, None, false),
            PathClassification::Refused { exclusion } => {
                (Vec::new(), vec![exclusion.clone()], Some(exclusion), false)
            }
        };
        let home = canonical_path(home)?;
        let mut warnings = Vec::new();
        for workspace in registered_workspaces {
            if workspace.resident_id.trim().is_empty() {
                anyhow::bail!("registered workspace resident id must not be empty");
            }
            let root = canonical_path(&workspace.root)?;
            if !already_authorized
                && (root.starts_with(&requested_root) || requested_root.starts_with(&root))
            {
                warnings.push(GrantWarning::OtherWorkspace {
                    resident_id: workspace.resident_id.clone(),
                    root,
                });
            }
        }
        if !already_authorized && (requested_root == home || requested_root == Path::new("/")) {
            warnings.push(GrantWarning::HomeOrRoot);
        }
        if !already_authorized && !readonly_pins.is_empty() {
            warnings.push(GrantWarning::SensitivePins(readonly_pins.clone()));
        }
        if !already_authorized && !permanent_exclusions.is_empty() {
            warnings.push(GrantWarning::PermanentExclusions);
        }
        if !already_authorized
            && !warnings.iter().any(|warning| {
                matches!(
                    warning,
                    GrantWarning::HomeOrRoot
                        | GrantWarning::SensitivePins(_)
                        | GrantWarning::PermanentExclusions
                        | GrantWarning::OtherWorkspace { .. }
                )
            })
        {
            warnings.push(GrantWarning::GeneralExpansion);
        }
        Ok(GrantClassification {
            requested_root,
            readonly_pins,
            permanent_exclusions,
            warnings,
            refusal,
            already_authorized,
        })
    }

    /// Produces the exact systemd policy the approved classification named.
    /// Only the listed current pins related to this root are removed. All
    /// other pins and all permanent exclusions are kept byte for byte.
    pub fn expand_root(
        &self,
        requested: &Path,
        enumerated_readonly_pins: &[PathBuf],
    ) -> anyhow::Result<Self> {
        let requested = canonical_path(requested)?;
        for exclusion in &self.permanent_exclusions {
            if requested.starts_with(exclusion) {
                anyhow::bail!("requested root is inside a permanent exclusion");
            }
        }
        let relevant = related_paths(&requested, &self.readonly_pins);
        let mut lifted = BTreeSet::new();
        for pin in enumerated_readonly_pins {
            let pin = canonical_path(pin)?;
            if !self.readonly_pins.contains(&pin) || !relevant.contains(&pin) {
                anyhow::bail!("approved pin is not an exact relevant read-only pin");
            }
            lifted.insert(pin);
        }
        let mut writable_roots = self.writable_roots.clone();
        writable_roots.push(requested);
        let readonly_pins = self
            .readonly_pins
            .iter()
            .filter(|pin| !lifted.contains(*pin))
            .cloned()
            .collect();
        Self::compile(PolicyInput {
            writable_roots,
            readonly_pins,
            permanent_exclusions: self.permanent_exclusions.clone(),
            sandbox: self.sandbox.clone(),
        })
    }

    /// Composes an expansion against this policy's currently resolved harness
    /// sandbox. A restricted Codex sandbox always refuses a new grant, because
    /// no way to add a root to one resident's Codex configuration has been
    /// measured yet. Existing roots that happen to cover the requested path do
    /// not change that.
    pub fn compose_expansion_for_harness(
        &self,
        requested: &Path,
        enumerated_readonly_pins: &[PathBuf],
        harness: proto::harness::Harness,
    ) -> Result<Self, GrantPolicyRefusal> {
        let sandbox = self.sandbox.clone();
        match (&sandbox, harness) {
            (ResolvedSandbox::Unknown, _) => {
                return Err(GrantPolicyRefusal::EffectiveAuthorityUnknown)
            }
            (ResolvedSandbox::Restricted { .. }, proto::harness::Harness::Codex) => {
                return Err(GrantPolicyRefusal::HarnessConfigurationUnsupported)
            }
            _ => {}
        }
        let expanded = self
            .expand_root(requested, enumerated_readonly_pins)
            .map_err(|error| {
                if error.to_string().contains("permanent exclusion") {
                    GrantPolicyRefusal::PermanentExclusion
                } else {
                    GrantPolicyRefusal::EffectiveAuthorityUnknown
                }
            })?;
        if let ResolvedSandbox::Restricted { writable_roots } = &sandbox {
            let requested = canonical_path(requested)
                .map_err(|_| GrantPolicyRefusal::EffectiveAuthorityUnknown)?;
            if !writable_roots
                .iter()
                .any(|root| requested.starts_with(root))
            {
                return Err(GrantPolicyRefusal::HarnessConfigurationUnsupported);
            }
            let resolved = expanded
                .with_resolved_sandbox(sandbox)
                .map_err(|_| GrantPolicyRefusal::HarnessConfigurationUnsupported)?;
            if !resolved
                .effective_roots()
                .is_some_and(|roots| roots.iter().any(|root| requested.starts_with(root)))
            {
                return Err(GrantPolicyRefusal::HarnessConfigurationUnsupported);
            }
            return Ok(resolved);
        }
        expanded
            .with_resolved_sandbox(sandbox)
            .map_err(|_| GrantPolicyRefusal::EffectiveAuthorityUnknown)
    }

    /// Whether every writable path available to this policy is available to
    /// `parent`, while preserving each parent pin and permanent exclusion.
    /// An unresolved sandbox never authorizes a delegation decision.
    pub fn is_subset_of(&self, parent: &Self) -> bool {
        let (Some(child_roots), Some(parent_roots)) =
            (self.effective_roots(), parent.effective_roots())
        else {
            return false;
        };
        child_roots
            .iter()
            .all(|child| parent_roots.iter().any(|parent| child.starts_with(parent)))
            && parent
                .readonly_pins
                .iter()
                .all(|path| self.readonly_pins.contains(path))
            && parent
                .permanent_exclusions
                .iter()
                .all(|path| self.permanent_exclusions.contains(path))
    }

    /// Whether this policy is valid for one independently launched child: its
    /// intended workspace root plus the explicitly permitted baseline roots,
    /// and no other parent grants. `is_subset_of` alone is not enough, because
    /// an unrelated parent root also passes a subset test.
    pub fn is_child_policy_subset_of(
        &self,
        parent: &Self,
        baseline: &ChildAuthorityBaseline,
    ) -> bool {
        let Some(parent_effective_roots) = parent.effective_roots() else {
            return false;
        };
        if !parent_effective_roots
            .iter()
            .any(|root| baseline.workspace_root.starts_with(root))
        {
            return false;
        }

        let expected_roots = std::iter::once(baseline.workspace_root.clone())
            .chain(baseline.mandatory_roots.iter().cloned())
            .collect::<BTreeSet<_>>();
        self.writable_roots.iter().cloned().collect::<BTreeSet<_>>() == expected_roots
            && self.effective_roots().is_some_and(|roots| {
                roots
                    .iter()
                    .any(|root| baseline.workspace_root.starts_with(root))
            })
            && self.is_subset_of(parent)
    }

    /// Classifies a canonical root against the currently effective composed
    /// policy. Protected overlays are reported even when an ancestor is
    /// already writable. A path inside an exclusion is always refused.
    pub fn classify_root(&self, requested: &Path) -> anyhow::Result<PathClassification> {
        let requested = canonical_path(requested)?;
        if let Some(exclusion) = self
            .permanent_exclusions
            .iter()
            .find(|path| requested.starts_with(path.as_path()))
        {
            return Ok(PathClassification::Refused {
                exclusion: exclusion.clone(),
            });
        }
        let relevant_pins = related_paths(&requested, &self.readonly_pins);
        let relevant_exclusions = related_paths(&requested, &self.permanent_exclusions);
        if relevant_pins.is_empty()
            && relevant_exclusions.is_empty()
            && self
                .effective_roots()
                .is_some_and(|roots| roots.iter().any(|root| requested.starts_with(root)))
        {
            return Ok(PathClassification::AlreadyAuthorized);
        }
        Ok(PathClassification::Expansion {
            readonly_pins: relevant_pins,
            permanent_exclusions: relevant_exclusions,
        })
    }

    /// The systemd roots intersected with the resolved harness sandbox roots.
    /// `None` means the harness has not reported its resolved sandbox yet.
    pub fn effective_roots(&self) -> Option<Vec<PathBuf>> {
        match &self.sandbox {
            ResolvedSandbox::Unknown => None,
            ResolvedSandbox::Unrestricted => Some(self.writable_roots.clone()),
            ResolvedSandbox::Restricted { writable_roots } => {
                let mut roots = BTreeSet::new();
                for systemd_root in &self.writable_roots {
                    for harness_root in writable_roots {
                        if systemd_root.starts_with(harness_root) {
                            roots.insert(systemd_root.clone());
                        } else if harness_root.starts_with(systemd_root) {
                            roots.insert(harness_root.clone());
                        }
                    }
                }
                Some(roots.into_iter().collect())
            }
        }
    }
}

fn policy_revision(roots: &[PathBuf], pins: &[PathBuf], exclusions: &[PathBuf]) -> String {
    let mut digest = Sha256::new();
    digest.update(b"tunel.authority-policy.v1\0");
    for (tag, paths) in [(b'W', roots), (b'R', pins), (b'X', exclusions)] {
        digest.update([tag]);
        for path in paths {
            let bytes = path.as_os_str().as_encoded_bytes();
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
        }
    }
    format!("sha256:{}", hex::encode(digest.finalize()))
}

fn canonical_set(paths: Vec<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    let mut result = BTreeSet::new();
    for path in paths {
        result.insert(canonical_path(&path)?);
    }
    Ok(result.into_iter().collect())
}

fn canonical_sandbox(sandbox: ResolvedSandbox) -> anyhow::Result<ResolvedSandbox> {
    match sandbox {
        ResolvedSandbox::Restricted { writable_roots } => Ok(ResolvedSandbox::Restricted {
            writable_roots: canonical_set(writable_roots)?,
        }),
        other => Ok(other),
    }
}

/// Canonicalizes an existing or not-yet-created path while refusing any
/// symlink substitution in the existing prefix. Missing suffixes are retained
/// lexically below the verified ancestor.
pub fn canonical_path(path: &Path) -> anyhow::Result<PathBuf> {
    if !path.is_absolute() {
        anyhow::bail!("authority path must be absolute: {}", path.display());
    }
    // The walk inspects the input before lexical normalization, so that
    // `/link/../target` cannot remove the symlink component before the check
    // for a crossed symlink. Unlike `exists`, `symlink_metadata` also reports
    // dangling symlinks.
    let mut walked = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => {
                walked.push(part);
                match fs::symlink_metadata(&walked) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        anyhow::bail!("authority path {} crosses a symlink", path.display());
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Component::ParentDir => {
                walked.pop();
            }
            Component::Prefix(_) => anyhow::bail!("unsupported authority path prefix"),
        }
    }
    let normalized = normalize_absolute(path)?;
    let mut ancestor = path.to_path_buf();
    let mut suffix = Vec::new();
    while fs::symlink_metadata(&ancestor)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        let name = ancestor
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("authority path has no existing ancestor"))?
            .to_os_string();
        suffix.push(name);
        if !ancestor.pop() {
            anyhow::bail!("authority path has no existing ancestor");
        }
    }
    let resolved = fs::canonicalize(&ancestor)?;
    let normalized_ancestor = normalize_absolute(&ancestor)?;
    if resolved != normalized_ancestor {
        anyhow::bail!(
            "authority path {} resolves through a symlink to {}",
            ancestor.display(),
            resolved.display()
        );
    }
    let mut result = resolved;
    for part in suffix.iter().rev() {
        result.push(part);
    }
    if result != normalized {
        anyhow::bail!(
            "authority path {} changed during canonicalization",
            path.display()
        );
    }
    Ok(result)
}

fn normalize_absolute(path: &Path) -> anyhow::Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => result.push("/"),
            Component::Normal(part) => result.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            Component::Prefix(_) => anyhow::bail!("unsupported authority path prefix"),
        }
    }
    if result.is_absolute() {
        Ok(result)
    } else {
        anyhow::bail!("authority path must be absolute")
    }
}

fn related_paths(root: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| root.starts_with(path.as_path()) || path.starts_with(root))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(policy: &AuthorityPolicy, generation: &str, replacement: &str) -> GrantOperation {
        let root = policy.writable_roots[0].parent().unwrap().join(replacement);
        let mut op = GrantOperation::new(
            "owner".into(),
            generation.into(),
            root,
            policy.revision.clone(),
            policy.clone(),
            vec![],
            proto::harness::Harness::ClaudeCode,
            replacement.into(),
        )
        .unwrap();
        op.resumable_session = Some("session".into());
        op
    }

    fn first_grant(dir: &Path) -> GrantOperation {
        let policy = AuthorityPolicy::compile(PolicyInput {
            writable_roots: vec![dir.join("workspace")],
            readonly_pins: vec![],
            permanent_exclusions: vec![],
            sandbox: ResolvedSandbox::Unrestricted,
        })
        .unwrap();
        let mut first = candidate(&policy, "initial", "registered");
        first.phase = GrantPhase::Effective;
        first.resolution = Some(GrantResolution::DesiredRegistered);
        first.registered_desired_policy = Some(first.desired_policy.clone());
        first
    }

    fn write_fixture(dir: &Path, entries: &[(&GrantOperation, Option<&str>)]) {
        let mut operations = serde_json::Map::new();
        for (op, parent) in entries {
            let mut value = serde_json::to_value(op).unwrap();
            if let Some(id) = parent {
                value["predecessor_id"] = (*id).into();
            }
            operations.insert(op.id.clone(), value);
        }
        let path = GrantStore::path_under_store(dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            serde_json::json!({"version":2,"operations":operations}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn grant_reader_preserves_link_through_rollback_and_reopen() {
        use GrantPhase as P;
        use GrantTransitionEvidence as E;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let first = first_grant(dir);
        let second = candidate(&first.desired_policy, "pickup", "second");
        write_fixture(dir, &[(&first, None), (&second, Some(&first.id))]);
        let mut store = GrantStore::open(dir).unwrap();
        let mut other = candidate(&first.effective_policy, "another", "other");
        other.owner_id = "another".into();
        other.id = operation_id(
            &other.owner_id,
            &other.owner_generation,
            &other.requested_root,
            &other.effective_revision,
            &other.desired_revision,
        );
        store.request(other).unwrap();
        for (from, to, evidence) in [
            (P::ApprovedDesired, P::StoppingOld, E::NoAdditionalEvidence),
            (P::StoppingOld, P::StartingNew, E::OldGenerationStopped),
            (
                P::StartingNew,
                P::AwaitingRegistration,
                E::ReplacementMayHaveStarted,
            ),
            (
                P::AwaitingRegistration,
                P::RollingBack,
                E::HarnessConfigurationChanged,
            ),
            (P::RollingBack, P::RollingBack, E::ReplacementStopped),
            (
                P::RollingBack,
                P::RollingBack,
                E::RollbackMayHaveStarted {
                    generation: "rollback".into(),
                },
            ),
            (
                P::RollingBack,
                P::Failed,
                E::RollbackRegistered {
                    generation: "rollback".into(),
                    revision: second.effective_revision.clone(),
                    sandbox: ResolvedSandbox::Unrestricted,
                },
            ),
        ] {
            store
                .compare_and_set(&second.id, from, to, evidence)
                .unwrap();
        }
        store.begin_outcome_notice_dispatch(&second.id).unwrap();
        drop(store);
        let mut store = GrantStore::open(dir).unwrap();
        let mut duplicate = second.clone();
        duplicate.replacement_generation = "retry".into();
        assert_eq!(
            store.request(duplicate).unwrap(),
            GrantRequestResult::Existing(second.id.clone())
        );
        assert!(store
            .request(candidate(&first.desired_policy, "registered", "stale"))
            .is_err());
        let next = candidate(&first.desired_policy, "rollback", "third");
        store.request(next.clone()).unwrap();
        drop(store);
        let store = GrantStore::open(dir).unwrap();
        assert_eq!(store.get(&first.id), Some(&first));
        assert_eq!(store.get(&next.id), Some(&next));
        assert_eq!(
            serde_json::to_value(store.get(&second.id)).unwrap()["predecessor_id"],
            first.id
        );
    }

    #[test]
    fn grant_registered_binding_precedes_even_an_existing_link() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let first = first_grant(dir);
        let mut op = candidate(&first.desired_policy, "pickup", "second");
        write_fixture(dir, &[(&first, None), (&op, Some(&first.id))]);
        let mut store = GrantStore::open(dir).unwrap();
        let mut owner: crate::registry::ResidentRecord = serde_json::from_value(serde_json::json!({
            "model_id":"owner", "unit":"unit", "dir":dir, "mandate_path":dir, "session_id":"session",
            "state":"running", "last_trace_ts":0, "disk_bytes":0
        })).unwrap();
        owner.execution.authority.effective_generation = Some("pickup".into());
        owner.execution.authority.effective = Some(first.desired_policy.clone());
        op.replacement_generation = "retry".into();
        for mismatch in ["owner", "generation", "session", "harness", "policy"] {
            let mut wrong = owner.clone();
            match mismatch {
                "owner" => wrong.model_id = "other".into(),
                "generation" => {
                    wrong.execution.authority.effective_generation = Some("stale".into())
                }
                "session" => wrong.session_id = Some("different".into()),
                "harness" => wrong.harness = proto::harness::Harness::Codex,
                _ => {
                    wrong
                        .execution
                        .authority
                        .effective
                        .as_mut()
                        .unwrap()
                        .sandbox = ResolvedSandbox::Restricted {
                        writable_roots: first.desired_policy.effective_roots().unwrap(),
                    }
                }
            }
            assert!(
                store.request_registered(op.clone(), &wrong).is_err(),
                "{mismatch}"
            );
        }
        assert_eq!(
            store.request_registered(op.clone(), &owner).unwrap(),
            GrantRequestResult::Existing(op.id.clone())
        );
        let saved = store.get(&op.id).unwrap();
        assert_eq!(saved.replacement_generation, "second");
        assert_eq!(saved.predecessor_id.as_ref(), Some(&first.id));
        op.predecessor_id = Some(first.id);
        assert!(store.request_registered(op, &owner).is_err());
    }

    #[test]
    fn grant_gap_requires_fresh_generation_equal_policy_and_atomic_save() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let first = first_grant(dir);
        let policy = &first.desired_policy;
        let op = candidate(policy, "pickup", "second");
        write_fixture(dir, &[(&first, None)]);
        let mut store = GrantStore::open(dir).unwrap();
        let path = store.path.clone();
        let before = fs::read(&path).unwrap();
        assert!(store.request(op.clone()).is_err());
        assert!(store
            .admit(candidate(policy, "initial", "stale"), true)
            .is_err());
        let mut alternate = policy.clone();
        alternate.sandbox = ResolvedSandbox::Restricted {
            writable_roots: vec![dir.to_owned()],
        };
        assert!(store
            .admit(candidate(&alternate, "pickup", "wrong"), true)
            .is_err());
        store.path = dir.to_owned();
        let error = store.admit(op.clone(), true).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<GrantStoreError>(),
            Some(GrantStoreError::Persistence(_))
        ));
        assert_eq!(store.operations().count(), 1);
        assert_eq!(fs::read(&path).unwrap(), before);
        store.path = path;
        assert_eq!(
            store.admit(op.clone(), true).unwrap(),
            GrantRequestResult::Created(op.id.clone())
        );
        let next = candidate(policy, "again", "third");
        assert!(store.admit(next.clone(), true).is_err());
        store
            .compare_and_set(
                &op.id,
                GrantPhase::ApprovedDesired,
                GrantPhase::Failed,
                GrantTransitionEvidence::NoProcessesRemain,
            )
            .unwrap();
        drop(store);
        let mut store = GrantStore::open(dir).unwrap();
        assert_eq!(
            store.get(&op.id).unwrap().predecessor_id.as_ref(),
            Some(&first.id)
        );
        assert!(store.admit(next, true).is_err());
    }

    fn linked_effective(first: &GrantOperation) -> GrantOperation {
        let mut second = candidate(&first.desired_policy, "pickup", "second");
        second.phase = GrantPhase::Effective;
        second.resolution = Some(GrantResolution::DesiredRegistered);
        second.registered_desired_policy = Some(second.desired_policy.clone());
        second
    }

    #[test]
    fn grant_link_reuse_in_replacement_cannot_break_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let first = first_grant(temp.path());
        let second = linked_effective(&first);
        write_fixture(temp.path(), &[(&first, None), (&second, Some(&first.id))]);
        let mut store = GrantStore::open(temp.path()).unwrap();
        let before = fs::read(&store.path).unwrap();
        let mut third = candidate(&second.desired_policy, "second", "third");
        third.replacement_generation = second.owner_generation;
        assert!(store.request(third.clone()).is_err());
        assert!(store.get(&third.id).is_none());
        assert_eq!(fs::read(&store.path).unwrap(), before);
        drop(store);
        GrantStore::open(temp.path()).unwrap();
    }

    #[test]
    fn grant_link_reuse_in_rollback_cannot_break_reopen() {
        use GrantPhase as P;
        let temp = tempfile::tempdir().unwrap();
        let first = first_grant(temp.path());
        let second = linked_effective(&first);
        let mut third = candidate(&second.desired_policy, "second", "third");
        third.phase = P::RollingBack;
        third.replacement_stopped = true;
        write_fixture(
            temp.path(),
            &[(&first, None), (&second, Some(&first.id)), (&third, None)],
        );
        let mut store = GrantStore::open(temp.path()).unwrap();
        let before = fs::read(&store.path).unwrap();
        let evidence = GrantTransitionEvidence::RollbackMayHaveStarted {
            generation: second.owner_generation,
        };
        assert!(matches!(
            store.compare_and_set(&third.id, P::RollingBack, P::RollingBack, evidence),
            Err(GrantStoreError::InvalidTransition)
        ));
        assert_eq!(store.get(&third.id), Some(&third));
        assert_eq!(fs::read(&store.path).unwrap(), before);
        drop(store);
        GrantStore::open(temp.path()).unwrap();
    }

    #[test]
    fn grant_reader_rejects_malformed_links_before_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let first = first_grant(dir);
        let child = candidate(&first.desired_policy, "pickup", "second");
        let sibling = candidate(&first.desired_policy, "again", "third");
        let reused = candidate(&first.desired_policy, "initial", "second");
        let wrong = candidate(&first.effective_policy, "pickup", "wrong");
        let mut foreign = first.clone();
        foreign.owner_id = "other".into();
        foreign.id = operation_id(
            &foreign.owner_id,
            &foreign.owner_generation,
            &foreign.requested_root,
            &foreign.effective_revision,
            &foreign.desired_revision,
        );
        for (case, entries) in [
            (
                "missing",
                vec![(&first, None), (&child, Some(sibling.id.as_str()))],
            ),
            (
                "self",
                vec![(&first, None), (&child, Some(child.id.as_str()))],
            ),
            (
                "foreign",
                vec![(&foreign, None), (&child, Some(foreign.id.as_str()))],
            ),
            (
                "policy",
                vec![(&first, None), (&wrong, Some(first.id.as_str()))],
            ),
            (
                "generation",
                vec![(&first, None), (&reused, Some(first.id.as_str()))],
            ),
            (
                "fork",
                vec![
                    (&first, None),
                    (&child, Some(first.id.as_str())),
                    (&sibling, Some(first.id.as_str())),
                ],
            ),
        ] {
            write_fixture(dir, &entries);
            assert!(GrantStore::open(dir).is_err(), "{case}");
        }
    }

    #[test]
    fn only_effective_and_failed_grants_are_terminal() {
        for (phase, expected) in [
            (GrantPhase::ApprovedDesired, false),
            (GrantPhase::StoppingOld, false),
            (GrantPhase::StartingNew, false),
            (GrantPhase::AwaitingRegistration, false),
            (GrantPhase::Effective, true),
            (GrantPhase::RollingBack, false),
            (GrantPhase::Failed, true),
        ] {
            assert_eq!(phase.is_terminal(), expected, "{phase:?}");
        }
    }

    #[test]
    fn grant_classification_excludes_owner_but_keeps_intersecting_other_workspaces() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();
        let requested = root.join("requested");
        let owner_root = requested.join("owner");
        fs::create_dir_all(&requested).unwrap();
        fs::create_dir_all(requested.join("allowed")).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let policy = AuthorityPolicy::compile(PolicyInput {
            writable_roots: vec![requested.join("allowed")],
            readonly_pins: vec![],
            permanent_exclusions: vec![],
            sandbox: ResolvedSandbox::Unrestricted,
        })
        .unwrap();

        let only_owner = classification_workspaces(
            "owner",
            vec![RegisteredWorkspace {
                resident_id: "owner".into(),
                root: owner_root.clone(),
            }],
        );
        let own_result = policy
            .classify_grant_root(&requested, &home, &only_owner)
            .unwrap();
        assert!(!own_result
            .warnings
            .iter()
            .any(|warning| matches!(warning, GrantWarning::OtherWorkspace { .. })));

        let nested_other = requested.join("nested");
        fs::create_dir_all(&nested_other).unwrap();
        let ancestor_other = root.to_path_buf();
        for other_root in [&requested, &nested_other, &ancestor_other] {
            let inputs = classification_workspaces(
                "owner",
                vec![
                    RegisteredWorkspace {
                        resident_id: "owner".into(),
                        root: owner_root.clone(),
                    },
                    RegisteredWorkspace {
                        resident_id: "other".into(),
                        root: other_root.to_path_buf(),
                    },
                ],
            );
            let result = policy
                .classify_grant_root(&requested, &home, &inputs)
                .unwrap();
            assert!(result.warnings.iter().any(|warning| matches!(warning, GrantWarning::OtherWorkspace { resident_id, .. } if resident_id == "other")), "other root {other_root:?} must remain classified");
        }
    }

    #[test]
    fn unknown_sandbox_has_no_effective_root_set() {
        let root = std::env::current_dir().unwrap();
        let policy = AuthorityPolicy::compile(PolicyInput {
            writable_roots: vec![root],
            readonly_pins: vec![],
            permanent_exclusions: vec![],
            sandbox: ResolvedSandbox::Unknown,
        })
        .unwrap();
        assert!(policy.effective_roots().is_none());
    }
}
