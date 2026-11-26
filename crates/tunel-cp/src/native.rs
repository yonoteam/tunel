//! Durable identity and lifecycle state for a harness's native child
//! conversations, keyed by the authenticated owner. A native record is a
//! routing identity below an independent resident. It never has a unit or a
//! process identity of its own.

use proto::payload::{NativeCapabilities, NativeExecutionScope, NativeState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(feature = "testing")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const NATIVE_STORE_FILE: &str = "native.json";

pub mod finished;

/// The complete harness identity of a native child. The execution owner comes
/// from the authenticated shim connection, never from a frame body.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NativeKey {
    pub execution_owner_id: String,
    pub harness_session_id: String,
    pub native_agent_id: String,
}

impl NativeKey {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.execution_owner_id.is_empty()
            || self.harness_session_id.is_empty()
            || self.native_agent_id.is_empty()
        {
            anyhow::bail!("native owner, session, and agent identities must be non-empty");
        }
        Ok(())
    }

    pub fn stable_id(&self) -> String {
        let mut hash = Sha256::new();
        for component in [
            self.execution_owner_id.as_str(),
            self.harness_session_id.as_str(),
            self.native_agent_id.as_str(),
        ] {
            hash.update((component.len() as u64).to_be_bytes());
            hash.update(component.as_bytes());
        }
        format!(
            "native-{}",
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeBindingRecord {
    pub key: NativeKey,
    /// The parent thread, from versioned metadata. Bindings written before
    /// the field existed lack it, and their immediate parent is the
    /// independent owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_task_label: Option<String>,
    pub model_id: String,
    pub generation: u64,
    pub source_cursor: u64,
    pub scope: NativeExecutionScope,
    pub state: NativeState,
    pub capabilities: NativeCapabilities,
    /// Records whether a cancellation is only prepared or its socket write may
    /// have started. `NativeState::Cancelling` alone does not show that a
    /// write was attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_operation: Option<NativeCancelOperation>,
    /// The acknowledgement not yet appended for the most recent cancellation.
    /// It is kept across later generations until its typed ack is durably
    /// appended, and another cancellation is refused while it is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_settlement: Option<NativeCancelSettlementReceipt>,
    pub tombstoned: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeCancelOperation {
    pub generation: u64,
    pub nonce: String,
    pub owner_epoch: u64,
    pub phase: NativeCancelPhase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeCancelSettlementReceipt {
    pub generation: u64,
    pub nonce: String,
    pub owner_epoch: u64,
    pub result: NativeCancelSettlementResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeCancelSettlementResult {
    Completed,
    Cancelled,
    Failed,
    Unknown,
    OwnerStopped,
    OwnerFailed,
    OwnerHandedOff,
}

impl NativeCancelSettlementResult {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::OwnerStopped => "owner-stopped",
            Self::OwnerFailed => "owner-failed",
            Self::OwnerHandedOff => "owner-handed-off",
        }
    }
}

fn cancellation_settlement_result(
    event: NativeLifecycleEvent,
    scope: NativeExecutionScope,
) -> Option<NativeCancelSettlementResult> {
    use NativeCancelSettlementResult as Result;
    match event {
        NativeLifecycleEvent::Completed => Some(Result::Completed),
        NativeLifecycleEvent::Cancelled => Some(Result::Cancelled),
        NativeLifecycleEvent::Failed => Some(Result::Failed),
        NativeLifecycleEvent::Unknown | NativeLifecycleEvent::OwnerDisconnected => {
            Some(Result::Unknown)
        }
        NativeLifecycleEvent::OwnerStopped | NativeLifecycleEvent::OperatorStoppedOwner => {
            Some(if scope == NativeExecutionScope::OwnerUnit {
                Result::OwnerStopped
            } else {
                Result::Unknown
            })
        }
        NativeLifecycleEvent::OwnerFailed => Some(if scope == NativeExecutionScope::OwnerUnit {
            Result::OwnerFailed
        } else {
            Result::Unknown
        }),
        NativeLifecycleEvent::OwnerHandedOff => Some(if scope == NativeExecutionScope::OwnerUnit {
            Result::OwnerHandedOff
        } else {
            Result::Unknown
        }),
        NativeLifecycleEvent::SnapshotActive | NativeLifecycleEvent::SnapshotCompleted => {
            Some(Result::Unknown)
        }
        NativeLifecycleEvent::Discovered
        | NativeLifecycleEvent::Activity
        | NativeLifecycleEvent::Cancelling
        | NativeLifecycleEvent::Retire => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeCancelPhase {
    Prepared,
    WriteMayHaveStarted,
    Sent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeStoreOutcome {
    Allowed,
    Tombstoned,
    Unknown,
}

/// Native lifecycle changes, each raised from something the harness or the
/// owner reported. Snapshot events are raised only from an authenticated
/// adapter envelope for the bound session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeLifecycleEvent {
    Discovered,
    Activity,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
    Unknown,
    OwnerStopped,
    OperatorStoppedOwner,
    OwnerFailed,
    OwnerHandedOff,
    OwnerDisconnected,
    SnapshotActive,
    SnapshotCompleted,
    Retire,
}

/// A confirmed outcome for an independent execution owner. It is kept apart
/// from the owner's final state word, because `Stopped` alone does not
/// distinguish an operator stop from a handoff or an unrequested exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeOwnerLifecycleOutcome {
    OperatorHardStop,
    Failed,
    HandedOff,
}

/// An owner outcome not yet applied to its native children, stored in the
/// shared `Registry` together with the confirmed owner transition and naming
/// the exact child generation. A one-shot CLI can write it without opening the
/// `NativeStore`, which only the daemon opens. The daemon applies it and clears
/// it only after the registry projection is durable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeOwnerLifecycleDebt {
    pub owner_id: String,
    pub outcome_id: String,
    pub owner_state_since: u64,
    pub native_generation: u64,
    pub outcome: NativeOwnerLifecycleOutcome,
}

impl NativeOwnerLifecycleOutcome {
    pub fn event(self) -> NativeLifecycleEvent {
        match self {
            Self::OperatorHardStop => NativeLifecycleEvent::OperatorStoppedOwner,
            Self::Failed => NativeLifecycleEvent::OwnerFailed,
            Self::HandedOff => NativeLifecycleEvent::OwnerHandedOff,
        }
    }
}

/// What a shim reports about one native child. The harness emits these facts
/// on its own stream, and the shim only attaches the child key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NativeEventKind {
    /// The child exists, or its state changed. `parent: None` means the owner
    /// itself, and otherwise it names another child of the same session.
    /// `Running` on a settled child is a follow-up: a new generation of the
    /// same conversation, never a second row.
    Child {
        parent: Option<String>,
        label: Option<String>,
        name: Option<String>,
        state: NativeState,
    },
    /// One harness record belonging to the child named by the envelope, or,
    /// under [`UNIDENTIFIED_AGENT`], to no child the shim could key.
    Record { record: serde_json::Value },
}

/// The envelope's agent id for a record the shim could not key. The record is
/// published on the owner's unidentified channel, never on the owner's own.
pub const UNIDENTIFIED_AGENT: &str = "unidentified";

/// A native event always carries the authenticated owner's harness session,
/// the opaque child key and the source cursor. The daemon must compare the
/// session with the registered owner before changing any parent or child
/// state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeEventEnvelope {
    pub harness_session_id: String,
    pub native_agent_id: String,
    pub native_generation: Option<u64>,
    pub source_cursor: u64,
    pub event: NativeEventKind,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct NativeFile {
    records: BTreeMap<String, NativeBindingRecord>,
}

/// Durable store, opened exclusively by one process. Its private control
/// directory is separate from the trace JSONL files, so trace enumeration and
/// eviction cannot change native bindings or tombstones.
pub struct NativeStore {
    path: PathBuf,
    _lock: crate::lockfile::FileLock,
    file: Mutex<NativeFile>,
    #[cfg(feature = "testing")]
    save_count: AtomicUsize,
}

impl NativeStore {
    pub fn bind_metadata(
        &self,
        key: NativeKey,
        parent_thread_id: &str,
        display_name_hint: Option<String>,
        native_task_label: Option<String>,
        now_ms: u64,
    ) -> anyhow::Result<NativeBindingRecord> {
        self.bind_with(
            key,
            parent_thread_id,
            display_name_hint,
            native_task_label,
            (NativeState::Unknown, NativeExecutionScope::Unknown),
            now_ms,
        )
    }

    /// Binds a child the harness announced. It starts `Running` and runs
    /// inside the owner's unit. Both harnesses were measured ending their
    /// children with the owner process, so an owner stop settles the child as
    /// cancelled or failed instead of leaving it detached.
    pub fn bind_child(
        &self,
        key: NativeKey,
        parent_thread_id: &str,
        display_name_hint: Option<String>,
        native_task_label: Option<String>,
        now_ms: u64,
    ) -> anyhow::Result<NativeBindingRecord> {
        self.bind_with(
            key,
            parent_thread_id,
            display_name_hint,
            native_task_label,
            (NativeState::Running, NativeExecutionScope::OwnerUnit),
            now_ms,
        )
    }

    fn bind_with(
        &self,
        key: NativeKey,
        parent_thread_id: &str,
        display_name_hint: Option<String>,
        native_task_label: Option<String>,
        (initial_state, initial_scope): (NativeState, NativeExecutionScope),
        now_ms: u64,
    ) -> anyhow::Result<NativeBindingRecord> {
        key.validate()?;
        if parent_thread_id.is_empty()
            || parent_thread_id == key.native_agent_id
            || key.native_agent_id == key.harness_session_id
        {
            anyhow::bail!("invalid native immediate parent");
        }
        let mut file = self.file.lock().expect("native store");
        let id = key.stable_id();
        let display_name_hint =
            display_name_hint.filter(|hint| crate::registry::normalize_resident_name(hint).is_ok());
        let native_task_label =
            native_task_label.filter(|label| proto::payload::valid_native_task_label(label));
        if let Some(existing) = file.records.get(&id) {
            if existing.tombstoned
                || existing.key != key
                || existing.parent_thread_id.as_deref() != Some(parent_thread_id)
            {
                anyhow::bail!("native metadata binding is retired or changed ancestry");
            }
            let prior = existing.clone();
            let mut refreshed = prior.clone();
            if display_name_hint.is_some() {
                refreshed.display_name_hint = display_name_hint;
            }
            // Partial metadata replaces nothing. An absent or malformed label
            // keeps the last verified label instead of clearing it.
            if native_task_label.is_some() {
                refreshed.native_task_label = native_task_label;
            }
            if refreshed == prior {
                return Ok(prior);
            }
            refreshed.updated_at = now_ms;
            file.records.insert(id.clone(), refreshed.clone());
            if let Err(error) = self.save(&file) {
                file.records.insert(id, prior);
                return Err(error);
            }
            return Ok(refreshed);
        }
        if parent_thread_id != key.harness_session_id {
            let parent_key = NativeKey {
                native_agent_id: parent_thread_id.into(),
                ..key.clone()
            };
            let parent = file
                .records
                .get(&parent_key.stable_id())
                .ok_or_else(|| anyhow::anyhow!("native parent metadata is not bound"))?;
            if parent.key != parent_key || parent.tombstoned {
                anyhow::bail!("native parent is retired or outside this tree");
            }
        }
        let record = NativeBindingRecord {
            key,
            parent_thread_id: Some(parent_thread_id.into()),
            display_name_hint,
            native_task_label,
            model_id: id.clone(),
            generation: 1,
            source_cursor: 0,
            scope: initial_scope,
            state: initial_state,
            capabilities: NativeCapabilities::default(),
            cancel_operation: None,
            cancel_settlement: None,
            tombstoned: false,
            created_at: now_ms,
            updated_at: now_ms,
        };
        file.records.insert(id.clone(), record.clone());
        if let Err(error) = self.save(&file) {
            file.records.remove(&id);
            return Err(error);
        }
        Ok(record)
    }
    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        let control = control_dir(store_dir)?;
        let path = control.join(NATIVE_STORE_FILE);
        let lock = crate::lockfile::exclusive(&crate::lockfile::sibling(&path, ".lock"), true)?;
        let file = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => NativeFile::default(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            _lock: lock,
            file: Mutex::new(file),
            #[cfg(feature = "testing")]
            save_count: AtomicUsize::new(0),
        })
    }

    pub fn bind(
        &self,
        key: NativeKey,
        generation: u64,
        scope: NativeExecutionScope,
        state: NativeState,
        capabilities: NativeCapabilities,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        key.validate()?;
        if generation == 0 {
            anyhow::bail!("native identity requires a positive generation");
        }
        let id = key.stable_id();
        let model_id = id.clone();
        let mut file = self.file.lock().expect("native store");
        if let Some(current) = file.records.get(&id) {
            if current.key != key || current.model_id != model_id {
                anyhow::bail!("native identity collides with another binding");
            }
            if current.tombstoned {
                anyhow::bail!("native key is tombstoned");
            }
            if generation < current.generation {
                anyhow::bail!("stale native generation");
            }
            if generation == current.generation
                && matches!(
                    current.state,
                    NativeState::Completed
                        | NativeState::Cancelled
                        | NativeState::Failed
                        | NativeState::Unknown
                        | NativeState::Detached
                )
                && !matches!(
                    state,
                    NativeState::Completed
                        | NativeState::Cancelled
                        | NativeState::Failed
                        | NativeState::Unknown
                        | NativeState::Detached
                )
            {
                anyhow::bail!("a terminal native generation cannot be revived");
            }
            if generation > current.generation
                && !matches!(
                    current.state,
                    NativeState::Completed
                        | NativeState::Cancelled
                        | NativeState::Failed
                        | NativeState::Unknown
                        | NativeState::Detached
                )
            {
                anyhow::bail!("an active native generation cannot be replaced");
            }
        }
        let prior = file.records.get(&id).cloned();
        let created_at = prior.as_ref().map_or(now_ms, |record| record.created_at);
        let cursor = prior.as_ref().map_or(0, |record| record.source_cursor);
        file.records.insert(
            id.clone(),
            NativeBindingRecord {
                key,
                parent_thread_id: prior.as_ref().and_then(|r| r.parent_thread_id.clone()),
                display_name_hint: prior.as_ref().and_then(|r| r.display_name_hint.clone()),
                native_task_label: prior.as_ref().and_then(|r| r.native_task_label.clone()),
                model_id,
                generation,
                source_cursor: cursor,
                scope,
                state,
                capabilities,
                cancel_operation: prior.as_ref().and_then(|record| {
                    (record.generation == generation
                        && !matches!(
                            state,
                            NativeState::Completed
                                | NativeState::Cancelled
                                | NativeState::Failed
                                | NativeState::Unknown
                                | NativeState::Detached
                        ))
                    .then(|| record.cancel_operation.clone())
                    .flatten()
                }),
                cancel_settlement: prior
                    .as_ref()
                    .and_then(|record| record.cancel_settlement.clone()),
                tombstoned: false,
                created_at,
                updated_at: now_ms,
            },
        );
        if let Err(error) = self.save(&file) {
            match prior {
                Some(record) => {
                    file.records.insert(id.clone(), record);
                }
                None => {
                    file.records.remove(&id);
                }
            }
            return Err(error);
        }
        Ok(id)
    }

    pub fn admission(&self, key: &NativeKey) -> NativeStoreOutcome {
        self.lookup(key).0
    }

    /// Reads the admission verdict and the matching binding under one lock, so
    /// a caller cannot check for a tombstone and then use a record read after a
    /// concurrent retirement.
    pub fn lookup(&self, key: &NativeKey) -> (NativeStoreOutcome, Option<NativeBindingRecord>) {
        let file = self.file.lock().expect("native store");
        match file.records.get(&key.stable_id()) {
            Some(record) if record.key == *key && record.tombstoned => {
                (NativeStoreOutcome::Tombstoned, Some(record.clone()))
            }
            Some(record) if record.key == *key => {
                (NativeStoreOutcome::Allowed, Some(record.clone()))
            }
            Some(_) => (NativeStoreOutcome::Unknown, None),
            None => (NativeStoreOutcome::Allowed, None),
        }
    }

    pub fn get(&self, key: &NativeKey) -> Option<NativeBindingRecord> {
        self.lookup(key).1
    }

    /// Durably records one cancellation as prepared, after its owner lease has
    /// passed final authorization. It does not change the native lifecycle
    /// state, and the `Prepared` phase records that no socket write has started.
    pub fn prepare_cancellation(
        &self,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("native store");
        let id = key.stable_id();
        let record = file
            .records
            .get_mut(&id)
            .filter(|record| record.key == *key && !record.tombstoned)
            .ok_or_else(|| anyhow::anyhow!("native binding is unavailable"))?;
        if record.generation != generation {
            anyhow::bail!("stale native generation");
        }
        if record.cancel_settlement.is_some() {
            anyhow::bail!("settlement-pending: previous cancellation acknowledgement is owed");
        }
        if !record.capabilities.cooperative_cancel {
            anyhow::bail!("unsupported: native cancellation capability is not measured");
        }
        if !matches!(
            record.state,
            NativeState::Running | NativeState::Discovered | NativeState::Cancelling
        ) {
            anyhow::bail!("native task is not cancellable in its current state");
        }
        if let Some(operation) = record.cancel_operation.as_ref() {
            if operation.generation != generation || operation.phase != NativeCancelPhase::Prepared
            {
                anyhow::bail!("native cancellation delivery is already ambiguous");
            }
        } else if record.state == NativeState::Cancelling {
            // Delivery is never inferred from the lifecycle word alone. A
            // record written before the phase field existed has no phase, so a
            // retry cannot be shown safe.
            anyhow::bail!("native cancellation delivery phase is unavailable");
        }

        let previous = record.clone();
        record.cancel_operation = Some(NativeCancelOperation {
            generation,
            nonce: nonce.to_string(),
            owner_epoch,
            phase: NativeCancelPhase::Prepared,
        });
        record.updated_at = now_ms;
        if let Err(error) = self.save(&file) {
            file.records.insert(id, previous);
            return Err(error);
        }
        Ok(())
    }

    /// Changes the lifecycle state and the delivery phase in one save,
    /// immediately before the socket write. After it, a retry must not send
    /// another command unconditionally, even if the write or the process
    /// fails.
    pub fn mark_cancellation_write_entered(
        &self,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("native store");
        let id = key.stable_id();
        let record = file
            .records
            .get_mut(&id)
            .filter(|record| record.key == *key && !record.tombstoned)
            .ok_or_else(|| anyhow::anyhow!("native binding is unavailable"))?;
        if record.generation != generation || !record.capabilities.cooperative_cancel {
            anyhow::bail!("native cancellation identity or capability changed");
        }
        if !matches!(
            record.state,
            NativeState::Running | NativeState::Discovered | NativeState::Cancelling
        ) {
            anyhow::bail!("native task is no longer cancellable");
        }
        let operation_is_prepared = record
            .cancel_operation
            .as_ref()
            .filter(|operation| {
                operation.generation == generation
                    && operation.nonce == nonce
                    && operation.owner_epoch == owner_epoch
                    && operation.phase == NativeCancelPhase::Prepared
            })
            .is_some();
        if !operation_is_prepared {
            anyhow::bail!("native cancellation was not prepared for this lease");
        }
        let previous = record.clone();
        record.state = NativeState::Cancelling;
        record
            .cancel_operation
            .as_mut()
            .expect("prepared cancellation was checked")
            .phase = NativeCancelPhase::WriteMayHaveStarted;
        record.updated_at = now_ms;
        if let Err(error) = self.save(&file) {
            file.records.insert(id, previous);
            return Err(error);
        }
        Ok(())
    }

    /// Records a successful full write without changing the lifecycle state.
    /// If a terminal outcome arrived during the write, its handler has cleared
    /// the operation, and this returns `false` without changing anything
    /// instead of reverting that outcome.
    pub fn mark_cancellation_sent(
        &self,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<bool> {
        let mut file = self.file.lock().expect("native store");
        let id = key.stable_id();
        let Some(record) = file
            .records
            .get_mut(&id)
            .filter(|record| record.key == *key && !record.tombstoned)
        else {
            return Ok(false);
        };
        if record.generation != generation {
            return Ok(false);
        }
        let Some(operation) = record.cancel_operation.as_ref() else {
            return Ok(false);
        };
        if operation.generation != generation
            || operation.nonce != nonce
            || operation.owner_epoch != owner_epoch
            || operation.phase != NativeCancelPhase::WriteMayHaveStarted
        {
            return Ok(false);
        }
        let previous = record.clone();
        record
            .cancel_operation
            .as_mut()
            .expect("sent cancellation was checked")
            .phase = NativeCancelPhase::Sent;
        record.updated_at = now_ms;
        if let Err(error) = self.save(&file) {
            file.records.insert(id, previous);
            return Err(error);
        }
        Ok(true)
    }

    pub fn advance_cursor(
        &self,
        key: &NativeKey,
        generation: u64,
        cursor: u64,
    ) -> anyhow::Result<bool> {
        let mut file = self.file.lock().expect("native store");
        let record = file
            .records
            .get_mut(&key.stable_id())
            .filter(|record| record.key == *key && !record.tombstoned)
            .ok_or_else(|| anyhow::anyhow!("native binding is unavailable"))?;
        if record.generation != generation {
            anyhow::bail!("stale native generation");
        }
        if cursor <= record.source_cursor {
            return Ok(false);
        }
        let previous = record.source_cursor;
        record.source_cursor = cursor;
        if let Err(error) = self.save(&file) {
            file.records
                .get_mut(&key.stable_id())
                .expect("record exists")
                .source_cursor = previous;
            return Err(error);
        }
        Ok(true)
    }

    pub fn apply(
        &self,
        key: &NativeKey,
        generation: u64,
        event: NativeLifecycleEvent,
        now_ms: u64,
    ) -> anyhow::Result<Option<NativeState>> {
        let mut file = self.file.lock().expect("native store");
        let id = key.stable_id();
        let record = file
            .records
            .get_mut(&id)
            .filter(|record| record.key == *key)
            .ok_or_else(|| anyhow::anyhow!("native binding is unavailable"))?;
        if record.tombstoned {
            if event == NativeLifecycleEvent::Retire && record.generation == generation {
                return Ok(None);
            }
            anyhow::bail!("native binding is tombstoned");
        }
        if record.generation != generation {
            anyhow::bail!("stale native generation");
        }
        let previous = record.clone();
        let terminal = matches!(
            record.state,
            NativeState::Completed
                | NativeState::Cancelled
                | NativeState::Failed
                | NativeState::Unknown
                | NativeState::Detached
        );
        // `Unknown` refuses ordinary late activity but is not a confirmed
        // terminal outcome: an owner exit or handoff settles it according to
        // scope. The four states below already record an exact terminal or
        // detached outcome and must never return to an active state.
        let settled = matches!(
            record.state,
            NativeState::Completed
                | NativeState::Cancelled
                | NativeState::Failed
                | NativeState::Detached
        );
        let next = match event {
            NativeLifecycleEvent::Discovered
                if !terminal && record.state != NativeState::Detached =>
            {
                Some(NativeState::Discovered)
            }
            NativeLifecycleEvent::Discovered => None,
            NativeLifecycleEvent::Activity
                if !terminal && record.state != NativeState::Detached =>
            {
                Some(NativeState::Running)
            }
            NativeLifecycleEvent::Activity => None,
            NativeLifecycleEvent::Cancelling
                if matches!(record.state, NativeState::Running | NativeState::Discovered) =>
            {
                Some(NativeState::Cancelling)
            }
            NativeLifecycleEvent::Cancelling => None,
            NativeLifecycleEvent::Completed if !terminal => Some(NativeState::Completed),
            NativeLifecycleEvent::Cancelled if !terminal => Some(NativeState::Cancelled),
            NativeLifecycleEvent::Failed if !terminal => Some(NativeState::Failed),
            NativeLifecycleEvent::Unknown if !terminal => Some(NativeState::Unknown),
            NativeLifecycleEvent::OwnerDisconnected if !terminal => Some(NativeState::Unknown),
            NativeLifecycleEvent::OwnerStopped
            | NativeLifecycleEvent::OperatorStoppedOwner
            | NativeLifecycleEvent::OwnerFailed
                if !settled =>
            {
                match (event, record.scope) {
                    (
                        NativeLifecycleEvent::OperatorStoppedOwner,
                        NativeExecutionScope::OwnerUnit,
                    ) => Some(NativeState::Cancelled),
                    (_, NativeExecutionScope::OwnerUnit) => Some(NativeState::Failed),
                    (_, NativeExecutionScope::Remote | NativeExecutionScope::Unknown) => {
                        Some(NativeState::Detached)
                    }
                }
            }
            NativeLifecycleEvent::OwnerHandedOff if !settled => Some(NativeState::Detached),
            NativeLifecycleEvent::SnapshotActive | NativeLifecycleEvent::SnapshotCompleted => {
                if record.state == NativeState::Detached
                    || record.state == NativeState::Unknown
                    || terminal
                {
                    record.generation = record
                        .generation
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("native generation exhausted"))?;
                    Some(if event == NativeLifecycleEvent::SnapshotActive {
                        NativeState::Running
                    } else {
                        NativeState::Completed
                    })
                } else if event == NativeLifecycleEvent::SnapshotActive {
                    Some(NativeState::Running)
                } else {
                    Some(NativeState::Completed)
                }
            }
            NativeLifecycleEvent::Retire => {
                if matches!(
                    record.state,
                    NativeState::Completed
                        | NativeState::Cancelled
                        | NativeState::Failed
                        | NativeState::Detached
                ) {
                    record.tombstoned = true;
                } else {
                    anyhow::bail!("native resident is not retireable in its current state");
                }
                None
            }
            _ => None,
        };
        if let Some(state) = next {
            record.state = state;
        }
        if record.cancel_settlement.is_none() {
            if let Some(operation) = previous
                .cancel_operation
                .as_ref()
                .filter(|operation| operation.generation == generation)
            {
                if let Some(result) = cancellation_settlement_result(event, previous.scope) {
                    record.cancel_settlement = Some(NativeCancelSettlementReceipt {
                        generation: operation.generation,
                        nonce: operation.nonce.clone(),
                        owner_epoch: operation.owner_epoch,
                        result,
                    });
                }
            }
        }
        if record.generation != previous.generation
            || record.tombstoned
            || matches!(
                record.state,
                NativeState::Completed
                    | NativeState::Cancelled
                    | NativeState::Failed
                    | NativeState::Unknown
                    | NativeState::Detached
            )
        {
            record.cancel_operation = None;
        }
        record.updated_at = now_ms;
        if let Err(error) = self.save(&file) {
            file.records.insert(id, previous);
            return Err(error);
        }
        Ok(next)
    }

    /// Tombstones a group the retirement coordinator has already admitted, in
    /// one durable replacement. Each record is checked again here, so the
    /// caller's earlier snapshot cannot retire a stale generation or a live
    /// child.
    pub(crate) fn retire_many(
        &self,
        bindings: &[(NativeKey, u64)],
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("native store");
        let mut previous = Vec::new();
        for (key, generation) in bindings {
            let id = key.stable_id();
            let record = file
                .records
                .get_mut(&id)
                .filter(|record| record.key == *key)
                .ok_or_else(|| anyhow::anyhow!("native binding is unavailable"))?;
            if record.tombstoned {
                if record.generation == *generation {
                    continue;
                }
                anyhow::bail!("native binding is tombstoned");
            }
            if record.generation != *generation {
                anyhow::bail!("stale native generation");
            }
            if !matches!(
                record.state,
                NativeState::Completed
                    | NativeState::Cancelled
                    | NativeState::Failed
                    | NativeState::Detached
            ) {
                anyhow::bail!("native resident is not retireable in its current state");
            }
            previous.push((id, record.clone()));
            record.tombstoned = true;
            record.cancel_operation = None;
            record.updated_at = now_ms;
        }
        if previous.is_empty() {
            return Ok(());
        }
        if let Err(error) = self.save(&file) {
            for (id, record) in previous {
                file.records.insert(id, record);
            }
            return Err(error);
        }
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn save_count(&self) -> usize {
        self.save_count.load(Ordering::Relaxed)
    }

    pub fn records(&self) -> Vec<NativeBindingRecord> {
        self.file
            .lock()
            .expect("native store")
            .records
            .values()
            .cloned()
            .collect()
    }

    pub fn acknowledge_cancel_settlement(
        &self,
        key: &NativeKey,
        expected: &NativeCancelSettlementReceipt,
    ) -> anyhow::Result<bool> {
        let mut file = self.file.lock().expect("native store");
        let Some(record) = file
            .records
            .get_mut(&key.stable_id())
            .filter(|record| record.key == *key)
        else {
            return Ok(false);
        };
        if record.cancel_settlement.as_ref() != Some(expected) {
            return Ok(false);
        }
        let previous = record.clone();
        record.cancel_settlement = None;
        if let Err(error) = self.save(&file) {
            file.records.insert(key.stable_id(), previous);
            return Err(error);
        }
        Ok(true)
    }

    fn save(&self, file: &NativeFile) -> anyhow::Result<()> {
        #[cfg(feature = "testing")]
        self.save_count.fetch_add(1, Ordering::Relaxed);
        let text = serde_json::to_string(file)?;
        crate::lockfile::write_replacing(&self.path, &text)?;
        Ok(())
    }
}

pub(crate) fn control_dir(store_dir: &Path) -> anyhow::Result<PathBuf> {
    let control = store_dir.join("control");
    std::fs::create_dir_all(&control)?;
    std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o700))?;
    Ok(control)
}

#[cfg(test)]
mod tests {
    #[test]
    fn legacy_metadata_refresh_is_durable_without_changing_native_identity() {
        let dir = tempfile::tempdir().unwrap();
        let key = super::NativeKey {
            execution_owner_id: "owner".into(),
            harness_session_id: "root".into(),
            native_agent_id: "hume-thread".into(),
        };
        let store = super::NativeStore::open(dir.path()).unwrap();
        let legacy = store
            .bind_metadata(key.clone(), "root", Some("Newton".into()), None, 1)
            .unwrap();
        let mut legacy_json = serde_json::to_value(&legacy).unwrap();
        legacy_json
            .as_object_mut()
            .unwrap()
            .remove("native_task_label");
        assert_eq!(
            serde_json::from_value::<super::NativeBindingRecord>(legacy_json).unwrap(),
            legacy
        );
        let refreshed = store
            .bind_metadata(
                key.clone(),
                "root",
                Some("Hume".into()),
                Some("astra_pwa_correction".into()),
                2,
            )
            .unwrap();
        assert_eq!(refreshed.model_id, legacy.model_id);
        assert_eq!(refreshed.generation, legacy.generation);
        assert_eq!(refreshed.source_cursor, legacy.source_cursor);
        assert_eq!(refreshed.capabilities, legacy.capabilities);
        drop(store);
        let store = super::NativeStore::open(dir.path()).unwrap();
        let replay = store
            .bind_metadata(
                key.clone(),
                "root",
                Some("Hume".into()),
                Some("astra_pwa_correction".into()),
                3,
            )
            .unwrap();
        assert_eq!(replay, refreshed);
        drop(store);
        let store = super::NativeStore::open(dir.path()).unwrap();
        let preserved = store
            .bind_metadata(key.clone(), "root", None, None, 5)
            .unwrap();
        assert_eq!(preserved, refreshed);
        let replacement = store
            .bind_metadata(key, "root", None, Some("verified_replacement".into()), 6)
            .unwrap();
        assert_eq!(
            replacement.native_task_label.as_deref(),
            Some("verified_replacement")
        );
    }
    use super::*;

    #[test]
    fn native_metadata_binding_is_durable_idempotent_and_keeps_immediate_parent() {
        let dir = tempfile::tempdir().unwrap();
        let key = |child: &str| NativeKey {
            execution_owner_id: "owner".into(),
            harness_session_id: "root".into(),
            native_agent_id: child.into(),
        };
        let store = NativeStore::open(dir.path()).unwrap();
        let first = store
            .bind_metadata(key("child"), "root", Some("Child".into()), None, 1)
            .unwrap();
        let grandchild = store
            .bind_metadata(key("grandchild"), "child", None, None, 2)
            .unwrap();
        assert_eq!(grandchild.parent_thread_id.as_deref(), Some("child"));
        assert_eq!(grandchild.scope, NativeExecutionScope::Unknown);
        assert_eq!(grandchild.capabilities, NativeCapabilities::default());
        assert!(store
            .bind_metadata(key("grandchild"), "root", None, None, 3)
            .is_err());
        assert!(store
            .bind_metadata(key("wrong"), "missing", None, None, 3)
            .is_err());
        assert!(store
            .bind_metadata(key("loop"), "loop", None, None, 3)
            .is_err());
        drop(store);
        let store = NativeStore::open(dir.path()).unwrap();
        let replay = store
            .bind_metadata(key("child"), "root", None, None, 4)
            .unwrap();
        assert_eq!(replay, first);
    }

    #[test]
    fn native_key_hash_is_unambiguous_across_component_boundaries() {
        let first = NativeKey {
            execution_owner_id: "a".into(),
            harness_session_id: "bc".into(),
            native_agent_id: "d".into(),
        };
        let second = NativeKey {
            execution_owner_id: "ab".into(),
            harness_session_id: "c".into(),
            native_agent_id: "d".into(),
        };
        assert_ne!(first.stable_id(), second.stable_id());
    }
}
