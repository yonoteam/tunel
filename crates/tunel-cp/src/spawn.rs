//! Durable automatic spawn operations, and the state that merges repeated
//! bound refusals into one report.
//!
//! The store holds each request's stable identity, its launch progress, and
//! the counters handlers need to report repeated bound refusals. It does not
//! call a launcher or decide whether a request is authorised.

use crate::lifecycle::ResidentState;
use crate::lockfile::{self, FileLock};
use crate::registry::normalize_resident_name;
use anyhow::Context as _;
use proto::harness::Harness;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

const CONTROL_DIR: &str = "control";
const SPAWN_FILE: &str = "spawn-state-v2.json";
const SPAWN_KEY_TAG: &str = "tunel.spawn-key.v2";
const STORE_VERSION: u32 = 2;
const BOUND_REFUSAL_EVENT_ID_PREFIX: &str = "tunel.bound-refusal-event.v1:";

fn first_bound_refusal_event_id() -> u64 {
    1
}

/// Repeated bound refusals share a window when fewer than this many
/// milliseconds have elapsed since the last refusal.
pub const BOUND_REFUSAL_COALESCE_WINDOW_MS: u64 = 60_000;

/// The parent lifecycle instance that authenticated the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleGeneration {
    pub state: ResidentState,
    pub state_since: u64,
}

/// Versioned, stable identity of an automatic spawn request.
///
/// The version prefix is validated while loading, so an unprefixed v1 digest
/// is never read as a v2 key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpawnKeyV2(String);

impl SpawnKeyV2 {
    fn new(digest: [u8; 32]) -> Self {
        Self(format!("{SPAWN_KEY_TAG}:{}", hex::encode(digest)))
    }

    fn parse(value: String) -> anyhow::Result<Self> {
        let digest = value
            .strip_prefix(&format!("{SPAWN_KEY_TAG}:"))
            .context("spawn key is missing the v2 tag")?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            anyhow::bail!("spawn v2 key digest is not 64 lowercase hexadecimal bytes");
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SpawnKeyV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for SpawnKeyV2 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SpawnKeyV2 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(value).map_err(D::Error::custom)
    }
}

/// Whether the launch has certainly not started, or may already have started.
/// The child id is present in both phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchPhase {
    Reserved,
    MayHaveStarted,
}

/// Durable progress for one spawn operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpawnState {
    Queued,
    Executing {
        child_id: String,
        launch_phase: LaunchPhase,
    },
    Terminal {
        result: SpawnResult,
    },
}

/// A terminal result, recorded once the operation no longer needs recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpawnResult {
    Launched { child_id: String },
    Failed { child_id: String, reason: String },
    Refused { reason: String },
    Cancelled,
}

/// Durable delivery state of the terminal MCP notice sent to the parent.
/// A notice in `Dispatching` can be sent again after a reconnect, because the
/// shim drops a repeated operation id for its process lifetime and
/// acknowledges only after the harness sink accepts the first delivery. A
/// write that ended `NotConnected` sent no bytes, so it returns the notice to
/// `Owed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeNoticeDelivery {
    Owed,
    Dispatching,
    Delivered,
}

/// The exact request fields, plus the state the store recovers after a
/// restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    pub key: SpawnKeyV2,
    pub operation_id: String,
    pub parent_id: String,
    pub lifecycle_generation: LifecycleGeneration,
    pub authority_revision: String,
    pub name: String,
    pub harness: Harness,
    pub canonical_directory: PathBuf,
    pub prompt: String,
    pub state: SpawnState,
    /// The reserved child whose registry entry is still to be removed after a
    /// terminal result. It is written with the terminal transition, so a
    /// restart can finish the removal in the other file without relaunching
    /// the operation.
    #[serde(default)]
    pub cleanup_child_id: Option<String>,
    /// Set once the terminal trace event has been appended. Unlike a rescan of
    /// the bounded trace history, this flag stays correct after eviction.
    #[serde(default)]
    pub terminal_trace_projected: bool,
    #[serde(default)]
    pub terminal_trace_projection_claimed: bool,
    /// `None` for an operation that is not terminal, or that was written
    /// before this field existed.
    #[serde(default)]
    pub outcome_notice_delivery: Option<OutcomeNoticeDelivery>,
}

impl SpawnRequest {
    pub fn new(
        parent_id: impl Into<String>,
        lifecycle_generation: LifecycleGeneration,
        authority_revision: impl Into<String>,
        name: &str,
        harness: Harness,
        canonical_directory: PathBuf,
        prompt: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let parent_id = parent_id.into();
        if parent_id.is_empty() {
            anyhow::bail!("spawn parent id is empty");
        }
        let authority_revision = authority_revision.into();
        if authority_revision.is_empty() {
            anyhow::bail!("spawn authority revision is empty");
        }
        let name = normalize_resident_name(name)?.as_str().to_owned();
        let prompt = prompt.into();
        let key = key_for_fields(
            &parent_id,
            lifecycle_generation,
            &name,
            harness,
            &canonical_directory,
            &prompt,
            &authority_revision,
        );
        let operation_id = format!("spawn-{key}");
        Ok(Self {
            key,
            operation_id,
            parent_id,
            lifecycle_generation,
            authority_revision,
            name,
            harness,
            canonical_directory,
            prompt,
            state: SpawnState::Queued,
            cleanup_child_id: None,
            terminal_trace_projected: false,
            terminal_trace_projection_claimed: false,
            outcome_notice_delivery: None,
        })
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.parent_id.is_empty() || self.authority_revision.is_empty() {
            anyhow::bail!("spawn request is missing its parent or authority revision");
        }
        if normalize_resident_name(&self.name)?.as_str() != self.name {
            anyhow::bail!("spawn request name is not normalized");
        }
        let expected = key_for_fields(
            &self.parent_id,
            self.lifecycle_generation,
            &self.name,
            self.harness,
            &self.canonical_directory,
            &self.prompt,
            &self.authority_revision,
        );
        if self.key != expected || self.operation_id != format!("spawn-{}", self.key) {
            anyhow::bail!("spawn operation id does not match its v2 request key");
        }
        Ok(())
    }

    fn same_request(&self, other: &Self) -> bool {
        self.parent_id == other.parent_id
            && self.lifecycle_generation == other.lifecycle_generation
            && self.authority_revision == other.authority_revision
            && self.name == other.name
            && self.harness == other.harness
            && self.canonical_directory == other.canonical_directory
            && self.prompt == other.prompt
    }
}

fn key_for_fields(
    parent_id: &str,
    lifecycle_generation: LifecycleGeneration,
    name: &str,
    harness: Harness,
    canonical_directory: &Path,
    prompt: &str,
    authority_revision: &str,
) -> SpawnKeyV2 {
    let prompt_digest = Sha256::digest(prompt.as_bytes());
    let generation = lifecycle_generation.state_since.to_be_bytes();
    let mut digest = Sha256::new();
    digest.update(SPAWN_KEY_TAG.as_bytes());
    digest.update([0]);
    for field in [
        parent_id.as_bytes(),
        lifecycle_generation.state.as_wire().as_bytes(),
        generation.as_slice(),
        name.as_bytes(),
        harness.as_str().as_bytes(),
        canonical_directory.as_os_str().as_bytes(),
        prompt_digest.as_slice(),
        authority_revision.as_bytes(),
    ] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field);
    }
    SpawnKeyV2::new(digest.finalize().into())
}

/// A refusal category used by the admission handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundKind {
    GlobalRunningResidents,
    IndependentTreeResidents,
    IndependentMemoryBudget,
    QueuedSpawns,
    NativeDepth,
    NativeConcurrency,
}

/// The durable key that groups one authority owner's refusals into a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundRefusalKey {
    pub authority_owner: String,
    pub lifecycle_generation: LifecycleGeneration,
    pub bound_kind: BoundKind,
}

/// Durable counter and timestamps for one currently tracked refusal window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundRefusalState {
    pub opened_at_ms: u64,
    pub latest_at_ms: u64,
    pub count: u64,
    pub closed_at_ms: Option<u64>,
}

/// An event, appended once to the parent's trace by a later handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoundRefusalEvent {
    Opened {
        event_id: String,
        key: BoundRefusalKey,
        opened_at_ms: u64,
        count: u64,
    },
    Closed {
        event_id: String,
        key: BoundRefusalKey,
        opened_at_ms: u64,
        closed_at_ms: u64,
        final_count: u64,
    },
}

impl BoundRefusalEvent {
    pub fn event_id(&self) -> &str {
        match self {
            Self::Opened { event_id, .. } | Self::Closed { event_id, .. } => event_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredBoundRefusal {
    key: BoundRefusalKey,
    state: BoundRefusalState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedStore {
    format_version: u32,
    operations: Vec<SpawnRequest>,
    bound_refusals: Vec<StoredBoundRefusal>,
    #[serde(default)]
    pending_bound_refusal_events: Vec<BoundRefusalEvent>,
    #[serde(default = "first_bound_refusal_event_id")]
    next_bound_refusal_event_id: u64,
    #[serde(default)]
    claimed_bound_refusal_event_ids: std::collections::BTreeSet<String>,
}

/// The durable v2 spawn state file, held under an exclusive lock.
pub struct SpawnStore {
    path: PathBuf,
    operations: BTreeMap<SpawnKeyV2, SpawnRequest>,
    bound_refusals: Vec<StoredBoundRefusal>,
    pending_bound_refusal_events: Vec<BoundRefusalEvent>,
    next_bound_refusal_event_id: u64,
    // Claims are held only in memory and start empty on open. Holding the
    // file lock means no trace writer from the previous daemon is still
    // running, so an interrupted claim can be retried.
    claimed_bound_refusal_event_ids: std::collections::BTreeSet<String>,
    #[cfg(feature = "testing")]
    fail_next_terminal_projection_ack: bool,
    #[cfg(feature = "testing")]
    fail_next_bound_refusal_ack: bool,
    _lock: FileLock,
}

impl SpawnStore {
    /// Opens the v2 state file below the trace store. A v1 file has a
    /// different name and its keys fail the strict parser, so v1 records are
    /// left in place and not migrated.
    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        let control = store_dir.join(CONTROL_DIR);
        std::fs::create_dir_all(&control)
            .with_context(|| format!("create spawn control directory {}", control.display()))?;
        std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("secure spawn control directory {}", control.display()))?;
        let path = control.join(SPAWN_FILE);
        let lock_path = lockfile::sibling(&path, ".lock");
        let lock = lockfile::exclusive(&lock_path, true)?;
        let persisted: PersistedStore = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("read v2 spawn state from {}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => PersistedStore {
                format_version: STORE_VERSION,
                operations: Vec::new(),
                bound_refusals: Vec::new(),
                pending_bound_refusal_events: Vec::new(),
                next_bound_refusal_event_id: first_bound_refusal_event_id(),
                claimed_bound_refusal_event_ids: Default::default(),
            },
            Err(err) => return Err(err.into()),
        };
        if persisted.format_version != STORE_VERSION {
            anyhow::bail!("unsupported spawn store format version");
        }
        if persisted.next_bound_refusal_event_id == 0 {
            anyhow::bail!("spawn state has an invalid bound refusal event id counter");
        }
        let mut operations = BTreeMap::new();
        for operation in persisted.operations {
            operation.validate()?;
            if operations
                .insert(operation.key.clone(), operation)
                .is_some()
            {
                anyhow::bail!("spawn state contains a duplicate v2 key");
            }
        }
        // Holding the exclusive lock means no earlier process is still
        // appending trace records. Any stored claim was interrupted with its
        // process, so it is released here and recovery deduplicates against
        // the trace.
        for operation in operations.values_mut() {
            operation.terminal_trace_projection_claimed = false;
        }
        let mut bound_refusals = Vec::new();
        for refusal in persisted.bound_refusals {
            if refusal.key.authority_owner.is_empty() || refusal.state.count == 0 {
                anyhow::bail!("spawn state contains an invalid bound refusal window");
            }
            if bound_refusals
                .iter()
                .any(|existing: &StoredBoundRefusal| existing.key == refusal.key)
            {
                anyhow::bail!("spawn state contains a duplicate bound refusal key");
            }
            bound_refusals.push(refusal);
        }
        let mut event_ids = std::collections::BTreeSet::new();
        for event in &persisted.pending_bound_refusal_events {
            if !event_ids.insert(event.event_id().to_owned()) {
                anyhow::bail!("spawn state contains a duplicate bound refusal event id");
            }
        }
        Ok(Self {
            path,
            operations,
            bound_refusals,
            pending_bound_refusal_events: persisted.pending_bound_refusal_events,
            next_bound_refusal_event_id: persisted.next_bound_refusal_event_id,
            claimed_bound_refusal_event_ids: Default::default(),
            #[cfg(feature = "testing")]
            fail_next_terminal_projection_ack: false,
            #[cfg(feature = "testing")]
            fail_next_bound_refusal_ack: false,
            _lock: lock,
        })
    }

    #[cfg(feature = "testing")]
    pub fn fail_next_terminal_projection_ack_for_test(&mut self) {
        self.fail_next_terminal_projection_ack = true;
    }

    #[cfg(feature = "testing")]
    pub fn fail_next_bound_refusal_ack_for_test(&mut self) {
        self.fail_next_bound_refusal_ack = true;
    }

    /// Returns the v2 state file path and its sibling lock path.
    pub fn paths_below(store_dir: &Path) -> (PathBuf, PathBuf) {
        let data = store_dir.join(CONTROL_DIR).join(SPAWN_FILE);
        let lock = lockfile::sibling(&data, ".lock");
        (data, lock)
    }

    pub fn get(&self, operation_id: &str) -> Option<SpawnRequest> {
        self.operations
            .values()
            .find(|operation| operation.operation_id == operation_id)
            .cloned()
    }

    pub fn all(&self) -> Vec<SpawnRequest> {
        self.operations.values().cloned().collect()
    }

    /// Inserts by the complete v2 key. A retry returns the stored request,
    /// including any execution progress or terminal result.
    pub fn insert_or_get(&mut self, request: SpawnRequest) -> anyhow::Result<SpawnRequest> {
        request.validate()?;
        if request.state != SpawnState::Queued {
            anyhow::bail!("a new spawn request must start queued");
        }
        if let Some(existing) = self.operations.get(&request.key) {
            if !existing.same_request(&request) {
                anyhow::bail!("spawn v2 key collision between conflicting requests");
            }
            return Ok(existing.clone());
        }
        let key = request.key.clone();
        let mut next = self.operations.clone();
        next.insert(key, request.clone());
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(request)
    }

    /// Changes state only when the durable state still equals `expected` and
    /// the requested edge is valid. A stale or repeated transition returns
    /// false without changing or rewriting the operation.
    pub fn compare_and_set_state(
        &mut self,
        operation_id: &str,
        expected: &SpawnState,
        next_state: SpawnState,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if &current.state != expected || !valid_transition(expected, &next_state) {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        let operation = next
            .get_mut(&current.key)
            .expect("the operation was just found");
        if matches!(&next_state, SpawnState::Terminal { .. })
            && !matches!(&current.state, SpawnState::Terminal { .. })
        {
            operation.outcome_notice_delivery = Some(OutcomeNoticeDelivery::Owed);
        }
        operation.state = next_state;
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Writes a terminal transition and the child id whose registry entry is
    /// still to be removed, in one save.
    pub fn finish_with_cleanup(
        &mut self,
        operation_id: &str,
        expected: &SpawnState,
        next_state: SpawnState,
        child_id: &str,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if &current.state != expected || !valid_transition(expected, &next_state) {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        let operation = next.get_mut(&current.key).expect("operation was found");
        operation.state = next_state;
        operation.cleanup_child_id = Some(child_id.to_owned());
        operation.outcome_notice_delivery = Some(OutcomeNoticeDelivery::Owed);
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Clears `cleanup_child_id`. Call it only after the registry removal has
    /// succeeded.
    pub fn acknowledge_child_cleanup(
        &mut self,
        operation_id: &str,
        child_id: &str,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if current.cleanup_child_id.as_deref() != Some(child_id)
            || !matches!(current.state, SpawnState::Terminal { .. })
        {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        next.get_mut(&current.key)
            .expect("operation was found")
            .cleanup_child_id = None;
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Records that the terminal event has been appended to the trace
    /// channel.
    pub fn acknowledge_terminal_trace_projection(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        #[cfg(feature = "testing")]
        if std::mem::take(&mut self.fail_next_terminal_projection_ack) {
            anyhow::bail!("injected terminal projection ack failure");
        }
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if !matches!(current.state, SpawnState::Terminal { .. }) || current.terminal_trace_projected
        {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        let operation = next.get_mut(&current.key).expect("operation was found");
        operation.terminal_trace_projected = true;
        operation.terminal_trace_projection_claimed = false;
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Claims a terminal trace append, so two concurrent paths cannot append
    /// the same terminal record twice.
    pub fn claim_terminal_trace_projection(&mut self, operation_id: &str) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if !matches!(current.state, SpawnState::Terminal { .. })
            || current.terminal_trace_projected
            || current.terminal_trace_projection_claimed
        {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        next.get_mut(&current.key)
            .expect("operation was found")
            .terminal_trace_projection_claimed = true;
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    pub fn release_terminal_trace_projection(
        &mut self,
        operation_id: &str,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if !current.terminal_trace_projection_claimed || current.terminal_trace_projected {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        next.get_mut(&current.key)
            .expect("operation was found")
            .terminal_trace_projection_claimed = false;
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Terminal results whose notice this parent has not acknowledged.
    /// `Dispatching` is deliberately included, because the shim deduplicates
    /// by stable operation id and acknowledges only after its harness sink
    /// accepts the notice.
    pub fn pending_outcome_notices(&self, parent_id: &str) -> Vec<SpawnRequest> {
        self.operations
            .values()
            .filter(|operation| {
                operation.parent_id == parent_id
                    && matches!(operation.state, SpawnState::Terminal { .. })
                    && matches!(
                        operation.outcome_notice_delivery,
                        Some(OutcomeNoticeDelivery::Owed | OutcomeNoticeDelivery::Dispatching)
                    )
            })
            .cloned()
            .collect()
    }

    /// Moves an `Owed` notice to `Dispatching` before it is written to the
    /// shim. The durable claim keeps the trace-projection path and a
    /// reconnect from both sending it.
    pub fn begin_outcome_notice_dispatch(&mut self, operation_id: &str) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if !matches!(current.state, SpawnState::Terminal { .. })
            || !matches!(
                current.outcome_notice_delivery,
                Some(OutcomeNoticeDelivery::Owed | OutcomeNoticeDelivery::Dispatching)
            )
        {
            return Ok(false);
        }
        if current.outcome_notice_delivery == Some(OutcomeNoticeDelivery::Dispatching) {
            return Ok(true);
        }
        self.transition_outcome_notice(
            operation_id,
            OutcomeNoticeDelivery::Owed,
            OutcomeNoticeDelivery::Dispatching,
        )
    }

    /// Returns a notice to `Owed`. Use it only after a `NotConnected` write,
    /// for which no bytes can have reached the shim.
    pub fn release_outcome_notice(&mut self, operation_id: &str) -> anyhow::Result<bool> {
        self.transition_outcome_notice(
            operation_id,
            OutcomeNoticeDelivery::Dispatching,
            OutcomeNoticeDelivery::Owed,
        )
    }

    /// Marks the notice `Delivered`. Use it only after a successful bounded
    /// shim write.
    pub fn acknowledge_outcome_notice(&mut self, operation_id: &str) -> anyhow::Result<bool> {
        self.transition_outcome_notice(
            operation_id,
            OutcomeNoticeDelivery::Dispatching,
            OutcomeNoticeDelivery::Delivered,
        )
    }

    fn transition_outcome_notice(
        &mut self,
        operation_id: &str,
        expected: OutcomeNoticeDelivery,
        next_state: OutcomeNoticeDelivery,
    ) -> anyhow::Result<bool> {
        let Some(current) = self.get(operation_id) else {
            return Ok(false);
        };
        if !matches!(current.state, SpawnState::Terminal { .. })
            || current.outcome_notice_delivery != Some(expected)
        {
            return Ok(false);
        }
        let mut next = self.operations.clone();
        next.get_mut(&current.key)
            .expect("the operation was just found")
            .outcome_notice_delivery = Some(next_state);
        self.replace(
            next,
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
        )?;
        Ok(true)
    }

    /// Records one refusal at the caller's timestamp. A refusal before the
    /// window boundary increments the durable counter. One at or past the
    /// boundary closes the old window and opens a new one.
    pub fn record_bound_refusal(
        &mut self,
        key: BoundRefusalKey,
        occurred_at_ms: u64,
    ) -> anyhow::Result<Vec<BoundRefusalEvent>> {
        if key.authority_owner.is_empty() {
            anyhow::bail!("bound refusal authority owner is empty");
        }
        let mut next = self.bound_refusals.clone();
        let mut pending_events = self.pending_bound_refusal_events.clone();
        let mut next_event_id = self.next_bound_refusal_event_id;
        let position = next.iter().position(|entry| entry.key == key);
        let mut events = Vec::new();
        if let Some(position) = position {
            let previous = &next[position];
            let is_open = previous.state.closed_at_ms.is_none();
            let elapsed = occurred_at_ms.saturating_sub(previous.state.latest_at_ms);
            if is_open && elapsed < BOUND_REFUSAL_COALESCE_WINDOW_MS {
                let current = &mut next[position];
                current.state.count = current
                    .state
                    .count
                    .checked_add(1)
                    .context("bound refusal counter overflow")?;
                current.state.latest_at_ms = current.state.latest_at_ms.max(occurred_at_ms);
                self.replace(self.operations.clone(), next, pending_events, next_event_id)?;
                return Ok(events);
            }
            if is_open {
                let event_id = allocate_bound_refusal_event_id(&mut next_event_id)?;
                events.push(BoundRefusalEvent::Closed {
                    event_id,
                    key: previous.key.clone(),
                    opened_at_ms: previous.state.opened_at_ms,
                    closed_at_ms: occurred_at_ms,
                    final_count: previous.state.count,
                });
            }
            next[position] = StoredBoundRefusal {
                key: key.clone(),
                state: BoundRefusalState {
                    opened_at_ms: occurred_at_ms,
                    latest_at_ms: occurred_at_ms,
                    count: 1,
                    closed_at_ms: None,
                },
            };
        } else {
            next.push(StoredBoundRefusal {
                key: key.clone(),
                state: BoundRefusalState {
                    opened_at_ms: occurred_at_ms,
                    latest_at_ms: occurred_at_ms,
                    count: 1,
                    closed_at_ms: None,
                },
            });
        }
        let event_id = allocate_bound_refusal_event_id(&mut next_event_id)?;
        events.push(BoundRefusalEvent::Opened {
            event_id,
            key,
            opened_at_ms: occurred_at_ms,
            count: 1,
        });
        pending_events.extend(events.iter().cloned());
        self.replace(self.operations.clone(), next, pending_events, next_event_id)?;
        Ok(events)
    }

    /// Closes every idle refusal window once and returns its final count.
    pub fn expire_bound_refusals(&mut self, now_ms: u64) -> anyhow::Result<Vec<BoundRefusalEvent>> {
        let mut next = self.bound_refusals.clone();
        let mut pending_events = self.pending_bound_refusal_events.clone();
        let mut next_event_id = self.next_bound_refusal_event_id;
        let mut events = Vec::new();
        for refusal in &mut next {
            if refusal.state.closed_at_ms.is_some()
                || now_ms.saturating_sub(refusal.state.latest_at_ms)
                    < BOUND_REFUSAL_COALESCE_WINDOW_MS
            {
                continue;
            }
            refusal.state.closed_at_ms = Some(now_ms);
            let event_id = allocate_bound_refusal_event_id(&mut next_event_id)?;
            events.push(BoundRefusalEvent::Closed {
                event_id,
                key: refusal.key.clone(),
                opened_at_ms: refusal.state.opened_at_ms,
                closed_at_ms: now_ms,
                final_count: refusal.state.count,
            });
        }
        if !events.is_empty() {
            pending_events.extend(events.iter().cloned());
            self.replace(self.operations.clone(), next, pending_events, next_event_id)?;
        }
        Ok(events)
    }

    pub fn bound_refusal_state(
        &self,
        key: &BoundRefusalKey,
    ) -> anyhow::Result<Option<BoundRefusalState>> {
        Ok(self
            .bound_refusals
            .iter()
            .find(|refusal| &refusal.key == key)
            .map(|refusal| refusal.state.clone()))
    }

    /// Lists the events not yet acknowledged as appended to a trace. Reading
    /// the list neither removes nor rewrites any event.
    pub fn pending_bound_refusal_events(&self) -> Vec<BoundRefusalEvent> {
        self.pending_bound_refusal_events.clone()
    }

    /// Claims one pending event, so concurrent paths do not both append it.
    pub fn claim_bound_refusal_event(&mut self, event_id: &str) -> anyhow::Result<bool> {
        if !self
            .pending_bound_refusal_events
            .iter()
            .any(|event| event.event_id() == event_id)
            || self.claimed_bound_refusal_event_ids.contains(event_id)
        {
            return Ok(false);
        }
        let mut claims = self.claimed_bound_refusal_event_ids.clone();
        claims.insert(event_id.to_owned());
        self.replace_with_claims(
            self.operations.clone(),
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
            claims,
        )?;
        Ok(true)
    }

    /// Releases a claim after a failed trace append. A restart also releases
    /// every claim, because claims are held only in memory.
    pub fn release_bound_refusal_event(&mut self, event_id: &str) -> anyhow::Result<bool> {
        if !self.claimed_bound_refusal_event_ids.contains(event_id) {
            return Ok(false);
        }
        let mut claims = self.claimed_bound_refusal_event_ids.clone();
        claims.remove(event_id);
        self.replace_with_claims(
            self.operations.clone(),
            self.bound_refusals.clone(),
            self.pending_bound_refusal_events.clone(),
            self.next_bound_refusal_event_id,
            claims,
        )?;
        Ok(true)
    }

    /// Durably removes one event after it has been appended to the trace. A
    /// repeated or unknown id changes nothing and returns false.
    pub fn acknowledge_bound_refusal_event(&mut self, event_id: &str) -> anyhow::Result<bool> {
        #[cfg(feature = "testing")]
        if std::mem::take(&mut self.fail_next_bound_refusal_ack) {
            anyhow::bail!("injected bound-refusal ack failure");
        }
        let Some(position) = self
            .pending_bound_refusal_events
            .iter()
            .position(|event| event.event_id() == event_id)
        else {
            return Ok(false);
        };
        let mut pending_events = self.pending_bound_refusal_events.clone();
        pending_events.remove(position);
        let mut claims = self.claimed_bound_refusal_event_ids.clone();
        claims.remove(event_id);
        self.replace_with_claims(
            self.operations.clone(),
            self.bound_refusals.clone(),
            pending_events,
            self.next_bound_refusal_event_id,
            claims,
        )?;
        Ok(true)
    }

    fn replace(
        &mut self,
        operations: BTreeMap<SpawnKeyV2, SpawnRequest>,
        bound_refusals: Vec<StoredBoundRefusal>,
        pending_bound_refusal_events: Vec<BoundRefusalEvent>,
        next_bound_refusal_event_id: u64,
    ) -> anyhow::Result<()> {
        self.replace_with_claims(
            operations,
            bound_refusals,
            pending_bound_refusal_events,
            next_bound_refusal_event_id,
            self.claimed_bound_refusal_event_ids.clone(),
        )
    }

    fn replace_with_claims(
        &mut self,
        operations: BTreeMap<SpawnKeyV2, SpawnRequest>,
        bound_refusals: Vec<StoredBoundRefusal>,
        pending_bound_refusal_events: Vec<BoundRefusalEvent>,
        next_bound_refusal_event_id: u64,
        claimed_bound_refusal_event_ids: std::collections::BTreeSet<String>,
    ) -> anyhow::Result<()> {
        let persisted = PersistedStore {
            format_version: STORE_VERSION,
            operations: operations.values().cloned().collect(),
            bound_refusals: bound_refusals.clone(),
            pending_bound_refusal_events: pending_bound_refusal_events.clone(),
            next_bound_refusal_event_id,
            claimed_bound_refusal_event_ids: claimed_bound_refusal_event_ids.clone(),
        };
        let text = serde_json::to_string_pretty(&persisted)?;
        lockfile::write_replacing(&self.path, &text)?;
        self.operations = operations;
        self.bound_refusals = bound_refusals;
        self.pending_bound_refusal_events = pending_bound_refusal_events;
        self.next_bound_refusal_event_id = next_bound_refusal_event_id;
        self.claimed_bound_refusal_event_ids = claimed_bound_refusal_event_ids;
        Ok(())
    }
}

fn allocate_bound_refusal_event_id(next_event_id: &mut u64) -> anyhow::Result<String> {
    let current = *next_event_id;
    *next_event_id = current
        .checked_add(1)
        .context("bound refusal event id counter overflow")?;
    Ok(format!("{BOUND_REFUSAL_EVENT_ID_PREFIX}{current}"))
}

fn valid_transition(expected: &SpawnState, next: &SpawnState) -> bool {
    match (expected, next) {
        (
            SpawnState::Queued,
            SpawnState::Executing {
                child_id,
                launch_phase: LaunchPhase::Reserved,
            },
        ) => !child_id.is_empty(),
        (
            SpawnState::Queued,
            SpawnState::Terminal {
                result: SpawnResult::Cancelled,
            },
        ) => true,
        (
            SpawnState::Queued,
            SpawnState::Terminal {
                result: SpawnResult::Refused { .. },
            },
        ) => true,
        (
            SpawnState::Executing {
                child_id: current,
                launch_phase: LaunchPhase::Reserved,
            },
            SpawnState::Executing {
                child_id: next,
                launch_phase: LaunchPhase::MayHaveStarted,
            },
        ) => current == next,
        (
            SpawnState::Executing {
                child_id: current,
                launch_phase: LaunchPhase::Reserved | LaunchPhase::MayHaveStarted,
            },
            SpawnState::Terminal {
                result:
                    SpawnResult::Failed {
                        child_id: failed, ..
                    },
            },
        ) => current == failed,
        (
            SpawnState::Executing {
                child_id: current,
                launch_phase: LaunchPhase::MayHaveStarted,
            },
            SpawnState::Terminal {
                result: SpawnResult::Launched { child_id: launched },
            },
        ) => current == launched,
        (
            SpawnState::Executing {
                launch_phase: LaunchPhase::Reserved,
                ..
            },
            SpawnState::Terminal {
                result: SpawnResult::Refused { .. },
            },
        ) => true,
        (
            SpawnState::Executing {
                launch_phase: LaunchPhase::Reserved,
                ..
            },
            SpawnState::Terminal {
                result: SpawnResult::Cancelled,
            },
        ) => true,
        _ => false,
    }
}
