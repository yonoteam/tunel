//! The activity registry: one record per resident, and the `models` frame
//! the phone renders as its activity map.
//!
//! The registry entry is written *before* the resident's process starts, so
//! every running resident has a record and the stop path can find its unit.
//!
//! The daemon and the operator CLI both write this file, so a `Registry` holds
//! an exclusive lock on a sibling lockfile for its whole lifetime. Load, mutate
//! and save are therefore one unit against every other writer. Without the
//! lock, a concurrent save overwrites a record it never read, and the dropped
//! record carries the resident's unit name, which the stop path needs.

use crate::lifecycle::Step;
use crate::lockfile::{self, FileLock};
use proto::payload::{
    Activity, ExecutionKind, ModelRow, NativeCapabilities, NativeExecutionScope, NativeState,
    ResidentCapabilities, ResidentOrigin,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[cfg(feature = "testing")]
fn registry_save_counts() -> &'static std::sync::Mutex<BTreeMap<PathBuf, usize>> {
    static COUNTS: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, usize>>> =
        std::sync::OnceLock::new();
    COUNTS.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

#[cfg(feature = "testing")]
pub(crate) fn reset_save_count(path: &Path) {
    registry_save_counts()
        .lock()
        .expect("registry save counts")
        .insert(path.to_path_buf(), 0);
}

#[cfg(feature = "testing")]
pub(crate) fn save_count(path: &Path) -> usize {
    registry_save_counts()
        .lock()
        .expect("registry save counts")
        .get(path)
        .copied()
        .unwrap_or(0)
}

pub use crate::lifecycle::ResidentState;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResidentRecord {
    pub model_id: String,
    pub unit: String,
    pub dir: PathBuf,
    pub mandate_path: PathBuf,
    pub session_id: Option<String>,
    pub state: ResidentState,
    pub last_trace_ts: u64,
    pub disk_bytes: u64,
    /// Why the record is in its state, where the state alone does not say. It
    /// is sent on the activity map beside the state, so a resident stopped for
    /// a reason the operator did not choose shows that reason instead of only
    /// "stopped".
    ///
    /// Defaulted so that a registry written before this field existed still
    /// loads. A registry that fails to parse loses every resident's unit name,
    /// which the stop path needs. Every later field is defaulted for the same
    /// reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// When the resident was first registered, in ms since the epoch. The
    /// activity map shows from it how long a session has been alive.
    /// Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub created_at: u64,
    /// When this record's *state* was written, in ms since the epoch. It
    /// differs from `last_trace_ts`, which is when the resident last produced
    /// a trace record.
    ///
    /// The reconciliation pass ages records by this field. A busy resident
    /// keeps refreshing `last_trace_ts`, so aging by that field would leave a
    /// stale state looking fresh for as long as the resident stayed busy, and
    /// the pass would never revisit it.
    ///
    /// The pass also uses it as a generation check. It probes the launcher
    /// outside the registry lock and then requires the same
    /// `(state, state_since)` pair before writing, so it does not overwrite an
    /// outcome recorded while it was probing.
    ///
    /// Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub state_since: u64,
    /// Read only from registries written before `state_since` existed. In
    /// such a file a handoff whose kill was declared but not completed carries
    /// a value here and a completed handoff does not, and this is the only way
    /// to tell them apart. The distinction is now the pair of states
    /// `HandingOff` and `HandedOff`, so nothing writes this field and nothing
    /// reads it after `migrate`.
    ///
    /// Never serialized, so the first save drops it from the file, and every
    /// mutator also clears it in memory.
    #[serde(default, rename = "declared_at", skip_serializing)]
    pub legacy_declared_at: Option<u64>,
    /// Lifecycle marks that this record's transitions require in the trace
    /// and that no process has appended yet.
    ///
    /// A transition runs in whichever process performed it: the daemon for a
    /// stop from the phone, a one-shot CLI for `handoff` and
    /// `stop --interrupt`. A one-shot process must not write the trace. It
    /// opens its own per-process sequence cache and has no dial loop, so a
    /// marker it wrote would collide on sequence with the daemon's and would
    /// never be delivered live. The transition therefore records the pending
    /// mark here, and only the daemon appends it to the trace and removes it.
    ///
    /// [`Registry::apply`] writes it in the same save as the state it
    /// describes, so the pending mark is on disk before the process that made
    /// the transition can exit.
    ///
    /// Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub marks_owed: Vec<Obligation>,
    /// How far the harness's own transcript has been imported into the trace.
    ///
    /// A session held at a keyboard is written only to the harness's
    /// transcript, and the tunnel imports it when the session is picked back
    /// up. Without a durable record of where the last import stopped, every
    /// stop, terminal and pick-up cycle would import the same text again and
    /// fill the trace with duplicates.
    ///
    /// Stored on disk because a cursor held in memory would be lost when the
    /// daemon restarts. Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub imported_through: Option<ImportCursor>,
    /// A held period that this record's pick-up requires importing into the
    /// trace and that no process has imported yet.
    ///
    /// It is separated from the import for the reason given on `marks_owed`. A
    /// pick-up runs in whichever process performed it: the daemon for a
    /// pick-up from the phone, the operator's `tunel-cp resume` for the
    /// command `handoff` prints. A one-shot process must not write the trace,
    /// because records it wrote would collide on sequence with the daemon's
    /// and would never be delivered live. Two records at one sequence in a
    /// durable channel file make the session's trace contradict itself.
    ///
    /// A one-shot process cannot skip the import either. The `Launched` event
    /// that follows restamps `state_since`, which is the lower bound of the
    /// held period. Moving that bound without recording the period would put
    /// the keyboard conversation out of reach of every later import. The bound
    /// is therefore captured here, under the registry lock, in the
    /// transaction that changes the state, and the daemon imports from it on
    /// its next drain.
    ///
    /// Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub import_owed: Option<ImportOwed>,
    /// The harness this resident runs, read by the launcher, the pick-up path
    /// and the activity map.
    ///
    /// Defaulted for the reason given on `reason`. A record without the field
    /// is a Claude record, because Claude was the only harness when such
    /// records were written.
    #[serde(default)]
    pub harness: proto::harness::Harness,
    /// The last turn the tunnel delivered live from start to completion.
    ///
    /// A harness whose held period is read back as turns needs this bound in
    /// addition to the cursor. Without it, the first pick-up of a session
    /// imports the whole conversation the tunnel already delivered live. The
    /// bound is a turn id and not an item id because only the turn id is the
    /// same live and in resumed history. A message has one item id live and
    /// another in resumed history, so a bound taken from a live item id would
    /// match nothing, and the import would lose turns without any error.
    ///
    /// Absent does not mean "import everything". A record stopped before this
    /// field existed still has [`ImportOwed::held_since`] to compare turn times
    /// against. A turn id that matches no turn skips nothing, which produces a
    /// duplicate rather than a loss.
    ///
    /// Stored on disk for the reason given on `imported_through`. Defaulted
    /// for the reason given on `reason`.
    #[serde(default)]
    pub last_seen_turn_id: Option<String>,
    /// The model the operator chose for this resident's harness, in the
    /// harness's own vocabulary and never translated.
    ///
    /// **Not the model the harness reported running.** The harness reports
    /// that itself, it can change without this field changing, and the daemon
    /// holds it in memory. This field is the operator's choice, stored on disk
    /// because a resident is relaunched by three paths and two of them receive
    /// no signed payload: the interrupt's relaunch and the terminal's
    /// `tunel-cp resume` both build their launch from this record in a one-shot
    /// process. A choice carried only on the `resume` action would reach the
    /// third path alone, and a switched session would silently revert on the
    /// other two.
    ///
    /// Absent means no model was chosen, which differs from every name: the
    /// harness's own configuration then selects the model.
    ///
    /// Defaulted for the reason given on `reason`.
    #[serde(default)]
    pub harness_model: Option<String>,
    /// The provider serving this resident's model, when it is not the
    /// harness's own vendor. Written at launch beside the model the launch
    /// named, and read by every relaunch so a pick-up keeps the same provider.
    /// Absent means the vendor's own backend. Defaulted for the reason given
    /// on `reason`.
    #[serde(default)]
    pub provider: Option<proto::harness::Provider>,
    /// The name the operator sees. It is stable, and independent of
    /// `model_id` and `harness_model`.
    #[serde(default)]
    pub name: String,
    /// Immediate parent resident, absent for an operator-launched resident.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// How this resident entered the registry.
    #[serde(default = "operator_origin")]
    pub origin: ResidentOrigin,
    /// Explicit authority granted when this resident was launched.
    #[serde(default = "empty_capabilities")]
    pub capabilities: ResidentCapabilities,
    /// Execution identity and measured native metadata. Kept in one field so
    /// that adding it was the only registry migration for both independent
    /// and harness-native records.
    #[serde(default)]
    pub execution: ResidentExecution,
}

/// Shared key type for the registry and the durable native store.
pub use crate::native::NativeKey;

/// The measured attributes of a native observation or activation. One value,
/// so the adoption API takes no positional booleans or optional metadata
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeObservation {
    pub scope: NativeExecutionScope,
    pub state: NativeState,
    pub capabilities: NativeCapabilities,
    pub display_name_hint: Option<String>,
    pub reported_cwd: Option<PathBuf>,
    pub new_activation: bool,
}

/// The native store's admission answer for a native key. `Unknown` is
/// refused, as `Tombstoned` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAdmission {
    Allowed,
    Tombstoned,
    Unknown,
}

/// The binding stays in the registry and is not projected to `ModelRow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NativeBinding {
    pub(crate) harness_session_id: String,
    pub(crate) native_agent_id: String,
}

/// Durable execution metadata. The defaults leave the owner ids empty, and
/// `migrate_records` fills them from the row key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResidentExecution {
    pub kind: ExecutionKind,
    pub execution_owner_id: String,
    pub authority_owner_id: String,
    pub scope: Option<NativeExecutionScope>,
    pub(crate) native_binding: Option<NativeBinding>,
    pub native_generation: u64,
    pub native_state: Option<NativeState>,
    /// Display-only task component from verified native metadata.
    pub native_task_label: Option<String>,
    pub native_capabilities: Option<NativeCapabilities>,
    /// An owner outcome, bound to a native generation, that the daemon has
    /// not yet applied to its `NativeStore`. Only the daemon updates that
    /// store, so one-shot lifecycle commands write this in the same registry
    /// save as the confirmed owner outcome.
    #[serde(default)]
    pub owner_native_lifecycle_debt: Option<crate::native::NativeOwnerLifecycleDebt>,
    /// The owner's `(state, state_since)` at a hard stop, saved before the
    /// launcher call so reconciliation can tell a confirmed operator stop from
    /// an owner death, which otherwise look the same.
    #[serde(default)]
    pub owner_hard_stop_intent: Option<OwnerHardStopIntent>,
    /// The current directory a native child reported. Display only, never the
    /// file-browsing root.
    pub reported_cwd: Option<PathBuf>,
    /// The systemd `MemoryMax` of this independent launch, in bytes. A record
    /// without it, written before the field existed, is refused when a
    /// delegation tree's memory is budgeted.
    #[serde(default)]
    pub memory_max_bytes: Option<u64>,
    /// The authority policy reserved for the current launch, and the policy
    /// the shim's authenticated registration confirmed. Records written before
    /// the field existed load with neither and cannot delegate.
    #[serde(default)]
    pub authority: AuthorityEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AuthorityEvidence {
    pub launch_generation: Option<String>,
    pub launch_policy: Option<crate::grant::AuthorityPolicy>,
    pub effective_generation: Option<String>,
    pub effective: Option<crate::grant::AuthorityPolicy>,
}

impl AuthorityEvidence {
    /// True only when the shim's registration confirmed the policy revision
    /// reserved for the current launch generation.
    pub fn can_delegate(&self) -> bool {
        self.launch_generation.is_some()
            && self.launch_generation == self.effective_generation
            && self
                .launch_policy
                .as_ref()
                .zip(self.effective.as_ref())
                .is_some_and(|(desired, effective)| desired.revision == effective.revision)
    }
}

impl Default for ResidentExecution {
    fn default() -> Self {
        Self {
            kind: ExecutionKind::Independent,
            execution_owner_id: String::new(),
            authority_owner_id: String::new(),
            scope: None,
            native_binding: None,
            native_generation: 0,
            native_state: None,
            native_task_label: None,
            native_capabilities: None,
            owner_native_lifecycle_debt: None,
            owner_hard_stop_intent: None,
            reported_cwd: None,
            memory_max_bytes: None,
            authority: AuthorityEvidence::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerHardStopIntent {
    pub state: ResidentState,
    pub state_since: u64,
}

fn operator_origin() -> ResidentOrigin {
    ResidentOrigin::Operator
}
fn empty_capabilities() -> ResidentCapabilities {
    ResidentCapabilities {
        coordinator: false,
        can_spawn: false,
    }
}

/// A name after the one normalization rule used for storage and uniqueness.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NormalizedResidentName(String);

impl NormalizedResidentName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong { chars: usize, max: usize },
}

struct ReservedIdentity<'a> {
    name: &'a NormalizedResidentName,
    parent_id: Option<&'a str>,
    origin: ResidentOrigin,
    capabilities: ResidentCapabilities,
}

/// The durable identity a spawn operation has already selected for its child.
pub struct ReservedNamedChild<'a> {
    pub model_id: &'a str,
    pub dir: &'a Path,
    pub name: &'a str,
    pub parent_id: &'a str,
    pub origin: ResidentOrigin,
    pub capabilities: ResidentCapabilities,
}

impl std::fmt::Display for NameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "resident name is empty after trimming"),
            Self::TooLong { chars, max } => {
                write!(f, "resident name has {chars} characters; maximum is {max}")
            }
        }
    }
}
impl std::error::Error for NameError {}

/// A requested name another resident already holds.
///
/// A type rather than a message string, so a caller answering a phone can
/// distinguish it from every other reservation failure and show the operator
/// a specific message, while the log records the holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameTaken {
    pub name: String,
    pub holder: String,
}

impl std::fmt::Display for NameTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "resident name '{}' is already used by {}",
            self.name, self.holder
        )
    }
}
impl std::error::Error for NameTaken {}

pub fn normalize_resident_name(name: &str) -> Result<NormalizedResidentName, NameError> {
    let value = name.trim();
    if value.is_empty() {
        return Err(NameError::Empty);
    }
    let chars = value.chars().count();
    let max = proto::action::MAX_RESIDENT_NAME_CHARS;
    if chars > max {
        return Err(NameError::TooLong { chars, max });
    }
    Ok(NormalizedResidentName(value.to_string()))
}

/// Where a transcript import stopped, so the next import resumes there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCursor {
    /// The transcript's own ids for **every** record imported at `at`, not
    /// only the last one.
    ///
    /// Transcript times have millisecond resolution, and two records can share
    /// one. A cursor naming a single record would have to exclude the whole
    /// millisecond. An import that stopped between two records sharing it (a
    /// store failure, or a process that exited mid-loop, since the cursor is
    /// written per record) would then exclude the second record from every
    /// later import without any error. Everywhere else the import accepts a
    /// visible duplicate to avoid such a loss.
    pub uuids: Vec<String>,
    /// That millisecond, in ms since the epoch. Every record strictly before
    /// it has been imported, and `uuids` lists the imported records *at* it.
    pub at: u64,
}

/// A held period not yet imported into the trace, and the bound to import it
/// from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOwed {
    /// Stable id, so the import clears exactly the entry it imported. The rule
    /// and reason are those of [`Obligation::id`]: another process can record
    /// a new entry between the import and the clear, and clearing the field
    /// without comparing ids would drop an entry that was never imported.
    pub id: String,
    /// When the session stopped: the transition's `state_since`, read
    /// *before* the `Launched` event restamps it. It is the lower bound of the
    /// held period. Everything the tunnel delivered live is before it and is
    /// also in this transcript, so importing from zero would import the whole
    /// conversation a second time.
    pub held_since: u64,
}

/// One lifecycle mark not yet appended to the trace, with the values needed
/// to write it later as it was at the transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Obligation {
    /// Stable id, so the writer removes exactly the entries it appended.
    /// Clearing the whole queue would also drop an entry another process added
    /// in between, which loses a record rather than duplicating one.
    pub id: String,
    pub mark: crate::lifecycle::MarkKind,
    /// The explanation written with the mark, where the subtype does not say
    /// why. Absent on almost every entry, so it is omitted from the file rather
    /// than written as null.
    ///
    /// A refusal never carries one. Its two words state what was refused and
    /// why, and a phone would render a sentence beside them verbatim. See
    /// [`crate::lifecycle::MarkKind::Refused`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the recorded event happened, not when the mark is written: the
    /// transition's `state_since` for a lifecycle mark, and the time of the
    /// refusal for a refusal, which changes no state and so has no
    /// `state_since`.
    ///
    /// It copies `state_since` and not `last_trace_ts`, because a working
    /// resident keeps refreshing `last_trace_ts`. A drain stamps its frame at
    /// drain time, so without this field a late drain would write the wrong
    /// `when`.
    pub state_since: u64,
    /// Whether writing this mark also sends a `resident_exited` push to the
    /// phone.
    ///
    /// Set by the transition, and only for an operator-visible resident whose
    /// end it confirms: a live one (`running`, `unreachable` or
    /// `reconfiguring`) reaching `stopped` on the launcher's or the harness's
    /// report. Storing the flag on the entry makes the push happen exactly once
    /// per end, whichever process or pass confirmed it: the daemon pushes only
    /// after it has appended the mark to the trace and removed the entry here.
    /// Omitted from the file when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub push_exit: bool,
}

pub struct Registry {
    path: PathBuf,
    records: BTreeMap<String, ResidentRecord>,
    /// Set only inside [`Registry::batch_native_startup_projection`], which
    /// applies the native store's snapshot parent-first and saves the result in
    /// one replacement. Every other mutation saves immediately.
    defer_saves: bool,
    /// Excludes every other writer, in this process or another, until this
    /// `Registry` is dropped. Field order does not matter: the drop releases
    /// the lock wherever the field is declared.
    _lock: FileLock,
}

impl Registry {
    /// Blocks until no other writer holds the registry, then reads it. Hold
    /// the returned value for the read-modify-write it belongs to and no
    /// longer, because every other writer waits on it.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        let lock = lockfile::exclusive(&lockfile::sibling(path, ".lock"), true)?;
        Self::read_under(path, lock)
    }

    /// Like `load_or_create`, but returns `None` instead of waiting when
    /// another writer holds the registry. The heartbeat uses it: a tick that
    /// cannot take the lock skips the activity map until the next tick. A
    /// heartbeat that waited behind another writer would be late, and a late
    /// heartbeat makes the phone report the stop path as down.
    pub fn try_load_or_create(path: &Path) -> anyhow::Result<Option<Self>> {
        match lockfile::exclusive(&lockfile::sibling(path, ".lock"), false) {
            Ok(lock) => Self::read_under(path, lock).map(Some),
            Err(_) => Ok(None),
        }
    }

    fn read_records(path: &Path) -> anyhow::Result<BTreeMap<String, ResidentRecord>> {
        Ok(match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(anyhow::Error::from(e)),
        })
    }

    /// Reads one saved version of a record for dictation's existence and
    /// vocabulary lookup, without taking the lock and without writing a
    /// migration or creating the file. It relies on every save replacing the
    /// file atomically, so the open reads one complete inode, possibly an
    /// intermediate save of a multi-save transaction. Controls that must be
    /// ordered with transactions must not use it.
    pub(crate) fn read_committed_record(
        path: &Path,
        model_id: &str,
    ) -> anyhow::Result<Option<ResidentRecord>> {
        let mut records = Self::read_records(path)?;
        migrate_records(&mut records);
        Ok(records.remove(model_id))
    }

    fn read_under(path: &Path, lock: FileLock) -> anyhow::Result<Self> {
        let mut records = Self::read_records(path)?;
        let before = serde_json::to_vec(&records)?;
        migrate_records(&mut records);
        if serde_json::to_vec(&records)? != before {
            let text = serde_json::to_string_pretty(&records)?;
            // `read_committed_record` reads without the lock and relies on
            // atomic replacement.
            lockfile::write_replacing(path, &text)?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            records,
            defer_saves: false,
            _lock: lock,
        })
    }

    /// Applies the startup native-store projection in memory, then saves the
    /// registry once. If that save fails, the in-memory records are restored
    /// to their state before the batch, so the caller can log the error and
    /// continue startup, as it does for a single projection error.
    pub(crate) fn batch_native_startup_projection<T>(
        &mut self,
        project: impl FnOnce(&mut Self) -> T,
    ) -> anyhow::Result<T> {
        if self.defer_saves {
            anyhow::bail!("native startup projection batch is already active");
        }
        let before = self.records.clone();
        self.defer_saves = true;
        let output = project(self);
        self.defer_saves = false;
        if self.records == before {
            return Ok(output);
        }
        if let Err(error) = self.save() {
            self.records = before;
            return Err(error);
        }
        Ok(output)
    }

    /// Inserts a record under the id it carries, without checking whether
    /// another record holds that id.
    ///
    /// **This is not how a resident is registered.** A new record's id is
    /// minted by [`reserve`](Self::reserve), which guarantees uniqueness.
    /// Minting an id and inserting it in a separate step once let two
    /// residents share a unit name, a trace channel and a `forget`.
    ///
    /// It has no production caller, so it is compiled only under the
    /// `testing` feature, which the tests enable for the whole crate and no
    /// binary enables. A caller with an id already reserved must remove the
    /// gate deliberately.
    #[cfg(feature = "testing")]
    pub fn insert(&mut self, rec: ResidentRecord) -> anyhow::Result<()> {
        let mut rec = rec;
        rec.dir = canonical_dir(&rec.dir);
        if rec.name.is_empty() {
            rec.name = legacy_name(&rec.dir, &rec.model_id);
        }
        if rec.execution.kind == ExecutionKind::Independent {
            rec.execution.execution_owner_id.clone_from(&rec.model_id);
            rec.execution.authority_owner_id.clone_from(&rec.model_id);
        }
        rec.capabilities.can_spawn = false;
        self.records.insert(rec.model_id.clone(), rec);
        self.save()
    }

    /// Mints an id for a resident in `dir` that no record holds, inserts the
    /// record `make` builds under it, and returns the id.
    ///
    /// Minting and inserting are one step on purpose. This `Registry` holds
    /// the file lock for its whole lifetime, so generating, checking and
    /// inserting all happen under it. That is the whole guarantee: the daemon
    /// and the one-shot CLI mint in different processes, and the file lock is
    /// the only thing they share. An id generated under the lock and inserted
    /// after the lock was released can already be taken.
    ///
    /// The id is returned only after the record is saved, so a caller never
    /// holds an id with no record.
    pub fn reserve(
        &mut self,
        dir: &Path,
        make: impl FnMut(&str) -> ResidentRecord,
    ) -> anyhow::Result<String> {
        self.reserve_legacy_named(dir, empty_capabilities(), make)
    }

    /// Like [`reserve`](Self::reserve), with the same directory-derived name,
    /// but keeps the given signed capabilities, such as coordinator.
    pub fn reserve_legacy_named(
        &mut self,
        dir: &Path,
        capabilities: ResidentCapabilities,
        mut make: impl FnMut(&str) -> ResidentRecord,
    ) -> anyhow::Result<String> {
        let suffixes = std::iter::repeat_with(random_suffix).take(RESERVE_ATTEMPTS);
        for suffix in suffixes {
            let id = model_id_with_suffix(dir, &suffix);
            if self.records.contains_key(&id) {
                continue;
            }
            let base = legacy_name(dir, &id);
            let name = if self.records.values().any(|r| r.name == base) {
                unique_legacy_name(&base, &id, self.records.values().map(|r| r.name.as_str()))
            } else {
                base
            };
            let mut rec = make(&id);
            rec.model_id.clone_from(&id);
            rec.dir = canonical_dir(dir);
            set_identity(
                &mut rec,
                &name,
                None,
                ResidentOrigin::Operator,
                capabilities,
            );
            self.records.insert(id.clone(), rec);
            if let Err(err) = self.save() {
                self.records.remove(&id);
                return Err(err);
            }
            return Ok(id);
        }
        Err(anyhow::anyhow!(
            "no unused resident id for {} in {RESERVE_ATTEMPTS} attempts",
            dir.display()
        ))
    }

    /// Checks the name and the parent, mints the resident id and saves the
    /// identity, all under the registry lock.
    pub fn reserve_named(
        &mut self,
        dir: &Path,
        name: &str,
        parent_id: Option<&str>,
        origin: ResidentOrigin,
        capabilities: ResidentCapabilities,
        make: impl FnMut(&str) -> ResidentRecord,
    ) -> anyhow::Result<String> {
        let normalized = normalize_resident_name(name)?;
        if let Some(holder) = self
            .records
            .values()
            .find(|r| r.name == normalized.as_str())
        {
            return Err(NameTaken {
                name: normalized.as_str().to_string(),
                holder: holder.model_id.clone(),
            }
            .into());
        }
        match (origin, parent_id) {
            (ResidentOrigin::Operator, None) => {}
            (ResidentOrigin::TunelSpawned, Some(parent)) if self.records.contains_key(parent) => {}
            (ResidentOrigin::TunelSpawned, Some(parent)) => {
                anyhow::bail!("parent resident {parent} is not in the registry")
            }
            (ResidentOrigin::TunelSpawned, None) => {
                anyhow::bail!("a spawned resident requires a parent")
            }
            (ResidentOrigin::Operator, Some(_)) => {
                anyhow::bail!("an operator resident cannot have a parent")
            }
            (ResidentOrigin::Native, _) => {
                anyhow::bail!("native residents must be registered through adopt_native")
            }
            (ResidentOrigin::Found, _) => anyhow::bail!("a found process is never registered"),
        }
        let suffixes = std::iter::repeat_with(random_suffix).take(RESERVE_ATTEMPTS);
        self.reserve_named_from(
            dir,
            suffixes,
            ReservedIdentity {
                name: &normalized,
                parent_id,
                origin,
                capabilities,
            },
            make,
        )
        .map_err(|err| match err {
            ReserveError::Failed(err) => err,
            ReserveError::Taken => anyhow::anyhow!(
                "no unused resident id for {} in {RESERVE_ATTEMPTS} attempts",
                dir.display()
            ),
        })
    }

    /// The name given to an operator launch that named none: the folder's own
    /// name when no resident holds it, otherwise `<folder> N` with the lowest
    /// N from 2 that no resident holds, so a freed number is reused.
    ///
    /// Computed from this registry's records, so two concurrent launches get
    /// different names only if each asks and reserves inside one transaction.
    /// `None` when the folder has no usable name (the root, or a name that is
    /// not UTF-8), and the caller falls back to the legacy derivation.
    pub fn default_resident_name(&self, dir: &Path) -> Option<String> {
        default_resident_name(dir, self.records.values().map(|r| r.name.as_str()))
    }

    /// Reserves a named resident under an id already saved in its spawn
    /// operation's record. Repeating the same reservation succeeds without a
    /// change. A different record at that id or name is refused.
    pub fn reserve_named_with_id(
        &mut self,
        child: ReservedNamedChild<'_>,
        make: impl FnOnce(&str) -> ResidentRecord,
    ) -> anyhow::Result<String> {
        let ReservedNamedChild {
            model_id,
            dir,
            name,
            parent_id,
            origin,
            capabilities,
        } = child;
        if model_id.is_empty()
            || model_id.len() > MAX_MINTED_ID_LEN
            || crate::launcher::validate_unit_name(&crate::launcher::unit_for(model_id)).is_err()
        {
            anyhow::bail!("the operation's resident id is not a valid unit identity");
        }
        let normalized = normalize_resident_name(name)?;
        if let Some(existing) = self.records.get(model_id) {
            if existing.name == normalized.as_str()
                && existing.parent_id.as_deref() == Some(parent_id)
                && existing.origin == origin
                && existing.dir == canonical_dir(dir)
            {
                return Ok(model_id.to_owned());
            }
            anyhow::bail!("resident id {model_id} is already used by another record");
        }
        if self
            .records
            .values()
            .any(|record| record.name == normalized.as_str())
        {
            let holder = self
                .records
                .values()
                .find(|record| record.name == normalized.as_str())
                .expect("the name was just found");
            anyhow::bail!(
                "resident name '{}' is already used by {}",
                normalized.as_str(),
                holder.model_id
            );
        }
        if origin != ResidentOrigin::TunelSpawned || !self.records.contains_key(parent_id) {
            anyhow::bail!("a spawned resident requires a registered parent");
        }
        let mut record = make(model_id);
        record.model_id = model_id.to_owned();
        record.dir = canonical_dir(dir);
        set_identity(
            &mut record,
            normalized.as_str(),
            Some(parent_id),
            origin,
            capabilities,
        );
        self.records.insert(model_id.to_owned(), record);
        if let Err(error) = self.save() {
            self.records.remove(model_id);
            return Err(error);
        }
        Ok(model_id.to_owned())
    }

    /// Adopts a native resident whose owner is authenticated, with the owner's
    /// session as its immediate parent. The child id is always minted from the
    /// complete owner, session and native key, and no caller-supplied model id
    /// is accepted. `admission` must look up the key's tombstone in the native
    /// store and answer `Unknown` when it cannot. Only tests call this. The
    /// daemon calls [`adopt_native_below`](Self::adopt_native_below).
    pub fn adopt_native(
        &mut self,
        key: NativeKey,
        observation: NativeObservation,
        admission: impl FnOnce(&NativeKey) -> NativeAdmission,
    ) -> anyhow::Result<(String, u64)> {
        let parent = key.harness_session_id.clone();
        self.adopt_native_below(key, observation, &parent, admission)
    }

    /// Sets a native row's display label. It changes no native binding and no
    /// authority.
    pub fn set_native_task_label(&mut self, id: &str, label: Option<String>) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("native row missing"))?;
        if rec.execution.kind != ExecutionKind::Native {
            anyhow::bail!("not a native row");
        }
        let label = label.filter(|label| proto::payload::valid_native_task_label(label));
        if rec.execution.native_task_label == label {
            return Ok(());
        }
        let prior = std::mem::replace(&mut rec.execution.native_task_label, label);
        if let Err(error) = self.save() {
            self.records
                .get_mut(id)
                .expect("checked row")
                .execution
                .native_task_label = prior;
            return Err(error);
        }
        Ok(())
    }

    /// Adopts a native resident under the immediate parent named by
    /// `parent_thread_id`, which may differ from the root execution owner.
    pub fn adopt_native_below(
        &mut self,
        key: NativeKey,
        observation: NativeObservation,
        parent_thread_id: &str,
        admission: impl FnOnce(&NativeKey) -> NativeAdmission,
    ) -> anyhow::Result<(String, u64)> {
        let NativeObservation {
            scope,
            state,
            capabilities,
            display_name_hint,
            reported_cwd,
            new_activation,
        } = observation;
        match admission(&key) {
            NativeAdmission::Allowed => {}
            NativeAdmission::Tombstoned => anyhow::bail!("native key is tombstoned"),
            NativeAdmission::Unknown => anyhow::bail!("native key admission is unknown"),
        }
        if key.execution_owner_id.is_empty()
            || key.harness_session_id.is_empty()
            || key.native_agent_id.is_empty()
        {
            anyhow::bail!("native owner, session, and agent identities must be non-empty");
        }
        let owner = self
            .records
            .get(&key.execution_owner_id)
            .ok_or_else(|| anyhow::anyhow!("native execution owner is not in the registry"))?;
        if owner.execution.kind != ExecutionKind::Independent
            || owner.execution.execution_owner_id != owner.model_id
            || owner.execution.authority_owner_id != owner.model_id
        {
            anyhow::bail!("native ancestry must name an authenticated independent owner");
        }
        if owner.session_id.as_deref() != Some(key.harness_session_id.as_str()) {
            anyhow::bail!("native key session does not match the authenticated owner session");
        }
        let owner_harness = owner.harness;
        // A native child runs inside its owner's harness process and so uses
        // the owner's provider. Its row records the same provider.
        let owner_provider = owner.provider;
        let owner_dir = owner.dir.clone();
        let owner_mandate_path = owner.mandate_path.clone();

        if parent_thread_id.is_empty() || parent_thread_id == key.native_agent_id {
            anyhow::bail!("native immediate parent is empty or cyclic");
        }
        let parent_id = if parent_thread_id == key.harness_session_id {
            owner.model_id.clone()
        } else {
            let parent_key = NativeKey {
                native_agent_id: parent_thread_id.into(),
                ..key.clone()
            };
            let parent_id = parent_key.stable_id();
            let parent = self.records.get(&parent_id).ok_or_else(|| {
                anyhow::anyhow!("native immediate parent has no verified binding")
            })?;
            if parent.execution.kind != ExecutionKind::Native
                || parent.execution.execution_owner_id != key.execution_owner_id
                || parent
                    .execution
                    .native_binding
                    .as_ref()
                    .is_none_or(|binding| {
                        binding.harness_session_id != key.harness_session_id
                            || binding.native_agent_id != parent_thread_id
                    })
            {
                anyhow::bail!("native immediate parent is outside the authenticated tree");
            }
            parent_id
        };

        let model_id = native_model_id(&key);
        let binding = NativeBinding {
            harness_session_id: key.harness_session_id.clone(),
            native_agent_id: key.native_agent_id.clone(),
        };
        if let Some(existing) = self.records.get(&model_id) {
            if existing.origin != ResidentOrigin::Native
                || existing.execution.kind != ExecutionKind::Native
                || existing.execution.execution_owner_id != key.execution_owner_id
                || existing.execution.native_binding.as_ref() != Some(&binding)
                || existing.parent_id.as_deref() != Some(parent_id.as_str())
            {
                anyhow::bail!("minted native identity collides with a different resident");
            }
            let updated_name = display_name_hint
                .as_deref()
                .map(|hint| normalize_resident_name(hint).map(|name| name.0))
                .transpose()?;
            let updated_name = updated_name.map(|name| {
                let collides = self
                    .records
                    .iter()
                    .any(|(id, record)| id != &model_id && record.name == name);
                if collides {
                    unique_legacy_name(
                        &name,
                        &model_id,
                        self.records
                            .iter()
                            .filter(|(id, _)| id.as_str() != model_id)
                            .map(|(_, record)| record.name.as_str()),
                    )
                } else {
                    name
                }
            });
            let prior = existing.clone();
            let rec = self.records.get_mut(&model_id).expect("row checked above");
            if new_activation {
                rec.execution.native_generation = rec
                    .execution
                    .native_generation
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("native generation exhausted"))?;
                rec.execution.owner_native_lifecycle_debt = None;
            }
            rec.execution.scope = Some(scope);
            rec.execution.native_state = Some(state);
            rec.execution.native_capabilities = Some(capabilities);
            if let Some(name) = updated_name {
                rec.name = name;
            }
            if reported_cwd.is_some() {
                rec.execution.reported_cwd = reported_cwd;
            }
            rec.unit.clear();
            rec.dir.clone_from(&owner_dir);
            rec.mandate_path.clone_from(&owner_mandate_path);
            rec.harness = owner_harness;
            rec.provider = owner_provider;
            let generation = rec.execution.native_generation;
            if let Err(error) = self.save() {
                self.records.insert(model_id.clone(), prior);
                return Err(error);
            }
            return Ok((model_id, generation));
        }

        let digest_suffix = model_id
            .strip_prefix("native-")
            .expect("native ids use their fixed prefix");
        let mut name = match display_name_hint.as_deref() {
            Some(hint) => normalize_resident_name(hint)?.0,
            None => format!("{} · {}", owner_harness.as_str(), &digest_suffix[..4]),
        };
        if self.records.values().any(|record| record.name == name) {
            name = unique_legacy_name(
                &name,
                &model_id,
                self.records.values().map(|record| record.name.as_str()),
            );
        }
        let generation = 1;
        let now = proto::frame::now_ms();
        let rec = ResidentRecord {
            model_id: model_id.clone(),
            // A native record has no unit of its own. An empty unit keeps a
            // caller from treating it as the owner in a process-level
            // operation.
            unit: String::new(),
            // These paths only group the row with its owner. Native file
            // access still resolves through the execution owner.
            dir: owner_dir,
            mandate_path: owner_mandate_path,
            session_id: None,
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: now,
            state_since: now,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: owner_harness,
            last_seen_turn_id: None,
            harness_model: None,
            provider: owner_provider,
            name,
            parent_id: Some(parent_id),
            origin: ResidentOrigin::Native,
            capabilities: empty_capabilities(),
            execution: ResidentExecution {
                kind: ExecutionKind::Native,
                execution_owner_id: key.execution_owner_id.clone(),
                authority_owner_id: key.execution_owner_id,
                scope: Some(scope),
                native_binding: Some(binding),
                native_generation: generation,
                native_state: Some(state),
                native_task_label: None,
                native_capabilities: Some(capabilities),
                owner_native_lifecycle_debt: None,
                owner_hard_stop_intent: None,
                reported_cwd,
                memory_max_bytes: None,
                authority: AuthorityEvidence::default(),
            },
        };
        self.records.insert(model_id.clone(), rec);
        if let Err(error) = self.save() {
            self.records.remove(&model_id);
            return Err(error);
        }
        Ok((model_id, generation))
    }

    fn reserve_named_from(
        &mut self,
        dir: &Path,
        suffixes: impl IntoIterator<Item = [u8; ID_SUFFIX_BYTES]>,
        identity: ReservedIdentity<'_>,
        mut make: impl FnMut(&str) -> ResidentRecord,
    ) -> Result<String, ReserveError> {
        for suffix in suffixes {
            let id = model_id_with_suffix(dir, &suffix);
            if self.records.contains_key(&id) {
                continue;
            }
            let mut rec = make(&id);
            rec.model_id.clone_from(&id);
            rec.dir = canonical_dir(dir);
            set_identity(
                &mut rec,
                identity.name.as_str(),
                identity.parent_id,
                identity.origin,
                identity.capabilities,
            );
            self.records.insert(id.clone(), rec);
            if let Err(err) = self.save() {
                self.records.remove(&id);
                return Err(ReserveError::Failed(err));
            }
            return Ok(id);
        }
        Err(ReserveError::Taken)
    }

    pub fn children_of<'a>(
        &'a self,
        parent_id: &'a str,
    ) -> impl Iterator<Item = &'a ResidentRecord> + 'a {
        self.records
            .values()
            .filter(move |r| r.parent_id.as_deref() == Some(parent_id))
    }

    pub fn has_children(&self, parent_id: &str) -> bool {
        self.records
            .values()
            .any(|r| r.parent_id.as_deref() == Some(parent_id))
    }

    /// [`reserve`](Self::reserve) over a caller-supplied sequence of suffixes,
    /// taking the first that is free.
    ///
    /// Tests use it to force an id collision. With random ten-hex suffixes a
    /// collision practically never happens, so a test relying on one would
    /// pass without exercising the collision path.
    pub fn reserve_from(
        &mut self,
        dir: &Path,
        suffixes: impl IntoIterator<Item = [u8; ID_SUFFIX_BYTES]>,
        mut make: impl FnMut(&str) -> ResidentRecord,
    ) -> Result<String, ReserveError> {
        for suffix in suffixes {
            let model_id = model_id_with_suffix(dir, &suffix);
            if self.records.contains_key(&model_id) {
                continue;
            }
            let mut rec = make(&model_id);
            // The map key and the record's `model_id` are the same string
            // everywhere in this file. The id is overwritten rather than taken
            // from the builder: a builder that ignored the id it was given
            // would store a record naming one resident under another's key,
            // and every later lookup goes by the key.
            rec.model_id.clone_from(&model_id);
            rec.dir = canonical_dir(dir);
            let base = legacy_name(dir, &model_id);
            let name = if self.records.values().any(|r| r.name == base) {
                unique_legacy_name(
                    &base,
                    &model_id,
                    self.records.values().map(|r| r.name.as_str()),
                )
            } else {
                base
            };
            set_identity(
                &mut rec,
                &name,
                None,
                ResidentOrigin::Operator,
                empty_capabilities(),
            );
            self.records.insert(model_id.clone(), rec);
            if let Err(err) = self.save() {
                // Removed again, so after a failed save the in-memory map
                // matches the file. Otherwise an id the file never recorded
                // would be excluded from every later attempt in this process.
                self.records.remove(&model_id);
                return Err(ReserveError::Failed(err));
            }
            return Ok(model_id);
        }
        Err(ReserveError::Taken)
    }

    /// Removes a resident's record. Returns whether there was one.
    ///
    /// The record is the only place the daemon maps a model id to its unit
    /// and trace, so this is the last step of a `forget` and never the first.
    /// A trace whose record is gone is a file nothing references.
    pub fn remove(&mut self, model_id: &str) -> anyhow::Result<bool> {
        if self.records.remove(model_id).is_none() {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    pub(crate) fn remove_many(&mut self, model_ids: &[String]) -> anyhow::Result<usize> {
        let before = self.records.clone();
        let mut removed = 0;
        for model_id in model_ids {
            removed += usize::from(self.records.remove(model_id).is_some());
        }
        if removed == 0 {
            return Ok(0);
        }
        if let Err(error) = self.save() {
            self.records = before;
            return Err(error);
        }
        Ok(removed)
    }

    pub fn get(&self, model_id: &str) -> Option<&ResidentRecord> {
        self.records.get(model_id)
    }

    /// Whether `generation` is still this native conversation's current
    /// activation. Callers check it before applying delayed native input, a
    /// cancellation outcome or another generation-bound effect.
    pub fn is_current_native_generation(&self, model_id: &str, generation: u64) -> bool {
        self.records.get(model_id).is_some_and(|record| {
            record.execution.kind == ExecutionKind::Native
                && record.execution.native_generation == generation
        })
    }

    pub fn list(&self) -> Vec<&ResidentRecord> {
        self.records.values().collect()
    }

    pub fn set_session_id(&mut self, model_id: &str, sid: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| r.session_id = Some(sid.to_string()))
    }

    /// Saves the systemd policy and launch generation before the launcher
    /// starts a process, and clears the effective policy. A reserved policy
    /// cannot authorize a child until the shim's registration confirms it.
    pub fn set_launch_authority(
        &mut self,
        model_id: &str,
        generation: &str,
        policy: crate::grant::AuthorityPolicy,
    ) -> anyhow::Result<()> {
        if generation.is_empty() || policy.revision.is_empty() {
            anyhow::bail!("launch authority requires a generation and policy revision");
        }
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if rec.execution.kind != ExecutionKind::Independent {
            anyhow::bail!("native residents do not own an independent launch policy");
        }
        rec.execution.authority.launch_generation = Some(generation.to_string());
        rec.execution.authority.launch_policy = Some(policy);
        rec.execution.authority.effective_generation = None;
        rec.execution.authority.effective = None;
        self.save()
    }

    pub fn set_memory_max_bytes(
        &mut self,
        model_id: &str,
        memory_max_bytes: Option<u64>,
    ) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if rec.execution.kind != ExecutionKind::Independent {
            anyhow::bail!("native residents do not own an independent memory ceiling");
        }
        rec.execution.memory_max_bytes = memory_max_bytes;
        self.save()
    }

    /// Clears the authority evidence when a record is relaunched through a
    /// launcher that cannot confirm the mount policy.
    pub fn clear_launch_authority(&mut self, model_id: &str) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        rec.execution.authority = AuthorityEvidence::default();
        self.save()
    }

    /// Records the launch policy as effective only when the registration's
    /// generation, revision and resolved sandbox all match the current launch.
    /// An old shim, a different revision or an unresolved harness sandbox
    /// leaves the effective policy unset.
    pub fn register_authority(
        &mut self,
        model_id: &str,
        generation: &str,
        revision: &str,
        sandbox: crate::grant::ResolvedSandbox,
    ) -> anyhow::Result<bool> {
        let Some(rec) = self.records.get_mut(model_id) else {
            return Ok(false);
        };
        let authority = &mut rec.execution.authority;
        let matches_launch = authority.launch_generation.as_deref() == Some(generation)
            && authority
                .launch_policy
                .as_ref()
                .is_some_and(|policy| policy.revision == revision);
        if !matches_launch {
            return Ok(false);
        }
        let launch_policy = authority
            .launch_policy
            .as_ref()
            .expect("matching launch policy exists");
        if !launch_policy.accepts_resolved_sandbox(&sandbox) {
            return Ok(false);
        }
        let effective = launch_policy.with_resolved_sandbox(sandbox)?;
        authority.effective_generation = Some(generation.to_string());
        authority.effective = Some(effective);
        self.save()?;
        Ok(true)
    }

    /// Records how far the harness's transcript has been imported into the
    /// trace.
    ///
    /// A separate mutator and not part of [`apply`](Self::apply), because no
    /// lifecycle event sets it: it changes when an import completes, not when
    /// the record changes state. Call it after the records are in the store,
    /// never before. A cursor ahead of the store loses the records it covers
    /// without any error, while a cursor behind it produces a visible
    /// duplicate at the next pick-up.
    pub fn set_import_cursor(
        &mut self,
        model_id: &str,
        cursor: ImportCursor,
    ) -> anyhow::Result<()> {
        self.with(model_id, move |r| r.imported_through = Some(cursor))
    }

    /// Records the last turn the tunnel delivered live from start to
    /// completion.
    ///
    /// A separate mutator for the reason given on
    /// [`set_import_cursor`](Self::set_import_cursor): it changes when a
    /// harness finishes a turn, not when the record changes state.
    ///
    /// Call it when the turn *ends*, never when it starts. A turn still running
    /// has not been delivered in full, and recording it as the bound would
    /// exclude it from the import, which is the only way to recover the rest of
    /// it.
    pub fn set_last_seen_turn_id(&mut self, model_id: &str, turn_id: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| {
            r.last_seen_turn_id = Some(turn_id.to_string())
        })
    }

    /// Records the model the operator chose for this resident's harness.
    ///
    /// A separate mutator for the reason given on
    /// [`set_import_cursor`](Self::set_import_cursor): it changes when a switch
    /// is confirmed, not when the record changes state.
    ///
    /// Call it after the harness has *accepted* the switch, never when the
    /// switch is requested. A choice stored at request time would be applied
    /// on every later relaunch even if the harness refused it, so a refused
    /// switch would silently take effect after the next stop.
    pub fn set_harness_model(&mut self, model_id: &str, harness_model: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| {
            r.harness_model = Some(harness_model.to_string())
        })
    }

    /// Records that this record's pick-up must import the period a keyboard
    /// held, with the lower bound taken from the state the record is about to
    /// leave.
    ///
    /// **Call it immediately before `apply(Launched)`, in the same
    /// transaction, and never after it.** The bound is the *current*
    /// `state_since` (when the session stopped), and `apply` overwrites it.
    /// Reading the bound here rather than taking it from the caller means no
    /// caller can pass a wrong one. Recording it before the state changes means
    /// a process that exits in between causes a duplicate, not the loss of the
    /// whole held period.
    ///
    /// An existing `import_owed` is **kept, not replaced**, and its bound only
    /// moves earlier. The id is kept, so a drain already importing it still
    /// clears the right entry, and the covered period can only widen: a second
    /// pick-up cannot move the bound past text not yet imported.
    pub fn owe_import(&mut self, model_id: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| {
            let held_since = r.state_since;
            match &mut r.import_owed {
                Some(owed) => owed.held_since = owed.held_since.min(held_since),
                None => {
                    r.import_owed = Some(ImportOwed {
                        id: obligation_id(),
                        held_since,
                    })
                }
            }
        })
    }

    /// Clears `import_owed` if its id is `id`, and returns whether it did.
    ///
    /// **By id, never unconditionally.** The import runs outside the registry
    /// transaction, because it appends to the store and publishes, and neither
    /// may happen inside one. Another process can record a new entry while it
    /// runs, and clearing the field unconditionally would drop a held period
    /// that was never imported.
    ///
    /// A missing record is not an error: a `forget` in another process takes
    /// precedence over an import into the trace it removed.
    pub fn discharge_import(&mut self, model_id: &str, id: &str) -> anyhow::Result<bool> {
        let Some(rec) = self.records.get_mut(model_id) else {
            return Ok(false);
        };
        if rec.import_owed.as_ref().map(|owed| owed.id.as_str()) != Some(id) {
            return Ok(false);
        }
        rec.import_owed = None;
        self.save()?;
        Ok(true)
    }

    pub fn touch_trace(&mut self, model_id: &str, ts: u64) -> anyhow::Result<()> {
        self.with(model_id, |r| r.last_trace_ts = ts)
    }

    /// Restamps `state_since`, which the reconciliation pass ages by, without
    /// changing the state. It is for a caller whose event the lifecycle
    /// machine leaves unchanged: a relaunch of a record already `Starting`
    /// changes no state, so `apply` does not stamp `state_since`, and the launch
    /// would start with a stamp already past the deadline. The pass would then
    /// treat a launch still coming up as one that never arrived.
    ///
    /// It takes no state, so it cannot write a state the machine forbids, which
    /// is what `apply` guarantees. A caller with a state to write has an event
    /// for it and gets the stamp from `apply`.
    pub fn touch_state(&mut self, model_id: &str, ts: u64) -> anyhow::Result<()> {
        self.with(model_id, |r| r.state_since = ts)
    }

    pub fn set_disk_bytes(&mut self, model_id: &str, bytes: u64) -> anyhow::Result<()> {
        self.with(model_id, |r| r.disk_bytes = bytes)
    }

    /// The `control` channel's `models` frame, which is the activity map.
    ///
    /// Returns [`Activity`] rather than untyped JSON, so the row shape is the
    /// type both the Rust and the TypeScript code are written against. A row
    /// missing `last_activity`, or spelling `state` differently, fails to
    /// compile here instead of being caught, if at all, by a test in another
    /// crate that reads the published frame.
    ///
    /// `pending_approvals` is deliberately not set here. This function reads
    /// only the registry. The number of requests a resident waits on is in the
    /// daemon's pending-approvals map, and
    /// `Trace::with_pending_approval_counts` adds it to the same value
    /// afterwards.
    pub fn models_body(&self) -> Activity {
        let (mut activity, hidden) = self.full_models_projection();
        activity.models = activity
            .models
            .into_iter()
            .zip(hidden)
            .filter_map(|(row, hidden)| (!hidden).then_some(row))
            .collect();
        activity
    }

    /// The rows of one registry snapshot, before the activity map hides any.
    /// The finished-children list and id answers need the hidden rows, which
    /// `models_body` omits from the broadcast map.
    pub(crate) fn finished_children_rows(&self) -> Vec<ModelRow> {
        self.full_models_projection().0.models
    }

    fn full_models_projection(&self) -> (Activity, Vec<bool>) {
        let workspace_dirs: BTreeMap<String, PathBuf> = self
            .records
            .values()
            .map(|r| {
                let root = self.top_level(r);
                let dir = canonical_dir(&root.dir);
                (workspace_id(&dir), dir)
            })
            .collect();
        let mut bases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, dir) in &workspace_dirs {
            bases
                .entry(path_basename(dir))
                .or_default()
                .push(id.clone());
        }
        let mut labels = BTreeMap::new();
        for (id, dir) in &workspace_dirs {
            let base = path_basename(dir);
            let label = if bases.get(&base).is_some_and(|ids| ids.len() > 1) {
                let parent = dir.parent().map(path_basename).unwrap_or_default();
                format!("{parent}/{base}")
            } else {
                base
            };
            labels.insert(id.clone(), label);
        }
        let mut label_counts = BTreeMap::new();
        for label in labels.values() {
            *label_counts.entry(label.clone()).or_insert(0usize) += 1;
        }
        for (id, label) in labels.iter_mut() {
            if label_counts.get(label).copied().unwrap_or(0) > 1 {
                label.push_str(&format!(" · {}", &id[3..7]));
            }
        }
        let mut activity = Activity {
            warnings: Vec::new(),
            models: self
                .records
                .values()
                .map(|r| ModelRow {
                    id: r.model_id.clone(),
                    state: match r.execution.kind {
                        ExecutionKind::Independent => r.state.as_wire().to_string(),
                        ExecutionKind::Native => r
                            .execution
                            .native_state
                            .unwrap_or(NativeState::Unknown)
                            .as_wire()
                            .to_string(),
                    },
                    last_activity: r.last_trace_ts,
                    // The owner's workspace for a native row, or the
                    // resident's working directory for an independent one. A
                    // cwd a native child reported is not a security root and
                    // is not sent.
                    dir: r.dir.to_string_lossy().into_owned(),
                    created_at: r.created_at,
                    name: Some(r.name.clone()),
                    workspace_id: Some(workspace_id(&canonical_dir(&self.top_level(r).dir))),
                    workspace_label: Some(
                        labels[&workspace_id(&canonical_dir(&self.top_level(r).dir))].clone(),
                    ),
                    parent_id: r.parent_id.clone(),
                    origin: Some(r.origin),
                    capabilities: Some(ResidentCapabilities {
                        can_spawn: false,
                        ..r.capabilities
                    }),
                    execution_kind: Some(r.execution.kind),
                    execution_owner_id: Some(r.execution.execution_owner_id.clone()),
                    authority_owner_id: Some(r.execution.authority_owner_id.clone()),
                    execution_scope: r.execution.scope,
                    native_state: r.execution.native_state,
                    native_task_label: r.execution.native_task_label.clone(),
                    native_generation: (r.execution.kind == ExecutionKind::Native)
                        .then_some(r.execution.native_generation),
                    native_capabilities: r.execution.native_capabilities,
                    // Set only when there is a reason. The field is omitted
                    // when serialized rather than written as null, because it
                    // is absent from almost every row and the view draws
                    // nothing for it.
                    reason: r.reason.clone(),
                    pending_approvals: None,
                    // Always absent here. Context readings are held in the
                    // daemon's memory, not the registry: they change every
                    // turn, and rewriting the registry that often would put
                    // the file the stop path must load at risk. The daemon
                    // adds them before sending.
                    context_pct: None,
                    context_used: None,
                    context_window: None,
                    context_threshold_pct: None,
                    // Absent for the same reason as the context fields: the
                    // model a harness reported running, and the models it
                    // offers, are held in the daemon's memory. The daemon
                    // adds them before sending.
                    harness_model: None,
                    harness_models: None,
                    // Unlike the reported model, the provider is stored in the
                    // record: it is chosen at launch and does not change.
                    provider: r.provider,
                    // Absent for the same reason, and one more: a stop in
                    // progress belongs to the process that ordered the kill.
                    // If the registry recorded it and that process exited
                    // mid-kill, nothing would clear the flag. The daemon adds
                    // it before sending.
                    stopping: false,
                    stopping_note: None,
                    finished_children: 0,
                    failed_children: 0,
                    finished_generation: None,
                    // Read from the record, so the map shows each row's
                    // harness without opening the session.
                    harness: r.harness,
                })
                .collect(),
        };
        let hidden = crate::native::finished::annotate_with_hidden(&mut activity.models);
        (activity, hidden)
    }

    fn top_level<'a>(&'a self, record: &'a ResidentRecord) -> &'a ResidentRecord {
        let mut current = record;
        let mut seen = std::collections::BTreeSet::new();
        while let Some(parent) = current.parent_id.as_deref() {
            if !seen.insert(current.model_id.as_str()) {
                break;
            }
            match self.records.get(parent) {
                Some(rec) => current = rec,
                None => break,
            }
        }
        current
    }

    fn with<F: FnOnce(&mut ResidentRecord)>(&mut self, model_id: &str, f: F) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        f(rec);
        self.save()
    }

    /// Writes a batch of activity observations with a single save. The daemon
    /// keeps `last_trace_ts` and `disk_bytes` in memory while traces stream
    /// and writes them here once per heartbeat tick. They only feed the
    /// activity map, and saving per trace record would put a whole-file rewrite
    /// on the path the heartbeat shares.
    ///
    /// An observation for a model no longer in the registry is skipped rather
    /// than failing the batch, since the others in it are unrelated.
    pub fn apply_activity(&mut self, seen: &[(String, u64, u64)]) -> anyhow::Result<()> {
        let mut changed = false;
        for (model_id, ts, bytes) in seen {
            if let Some(rec) = self.records.get_mut(model_id) {
                rec.last_trace_ts = *ts;
                rec.disk_bytes = *bytes;
                changed = true;
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> anyhow::Result<()> {
        if self.defer_saves {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&self.records)?;
        // A unique temporary file, synced, renamed over the registry, readable
        // by the owner only. The registry holds every project path, mandate
        // path and session id, so a partly written or world-readable copy is a
        // defect in itself. `lockfile::write_replacing` explains each step.
        // `read_committed_record` relies on this atomic replacement.
        lockfile::write_replacing(&self.path, &text)?;
        #[cfg(feature = "testing")]
        {
            *registry_save_counts()
                .lock()
                .expect("registry save counts")
                .entry(self.path.clone())
                .or_default() += 1;
        }
        Ok(())
    }

    /// The only mutator of an existing record's state. Runs the lifecycle
    /// machine on the event, writes the result, and stamps `state_since`.
    ///
    /// No other method takes a target state. A setter that did would need its
    /// callers to guard which states may receive the write, and those guards
    /// would be copies of the transition table that nothing checks against
    /// it. Record construction and `migrate` still write `state`, on records
    /// that no event describes.
    ///
    /// **Every write of `state` stamps `state_since`.** Reconciliation skips a
    /// record until that stamp is old, so a state written with a stale stamp
    /// is examined at once. An exit recorded for a unit that has not finished
    /// stopping would then look like a stopped record over a live unit, be
    /// moved back to `Running`, and be stopped again on the next pass. A
    /// mutator that wrote `state` without the stamp would show that flapping
    /// on the activity map.
    ///
    /// Returns the state written, or `None` when the machine makes no change
    /// for this event in this state. A no-op writes nothing, not even the
    /// stamp, which reconciliation compares to detect an outcome recorded
    /// while it was probing.
    pub fn apply(
        &mut self,
        model_id: &str,
        ev: &crate::lifecycle::Event,
    ) -> anyhow::Result<Option<ResidentState>> {
        let written = self.apply_without_save(model_id, ev)?;
        if written.is_some() {
            self.save()?;
        }
        Ok(written)
    }

    /// Applies an owner lifecycle event and records its effect on each native
    /// child in the same registry save. Only the daemon updates the
    /// `NativeStore`, so this is how a one-shot CLI hands that update over. A
    /// crash after the save leaves the owner's outcome and every affected
    /// child generation on disk for the daemon to apply, without inferring the
    /// cause from `Stopped` later.
    pub fn apply_with_native_owner_outcome(
        &mut self,
        model_id: &str,
        ev: &crate::lifecycle::Event,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
    ) -> anyhow::Result<Option<ResidentState>> {
        self.apply_with_native_owner_outcome_for_intent(model_id, ev, outcome, None)
    }

    /// Like [`apply_with_native_owner_outcome`](Self::apply_with_native_owner_outcome),
    /// optionally requiring the hard-stop intent the caller read earlier. The
    /// intent and generation are checked again in the same registry
    /// transaction as the lifecycle write and the child entries, so a recovery
    /// pass working from a stale read cannot settle a newer generation.
    pub fn apply_with_native_owner_outcome_for_intent(
        &mut self,
        model_id: &str,
        ev: &crate::lifecycle::Event,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
        expected_intent: Option<&OwnerHardStopIntent>,
    ) -> anyhow::Result<Option<ResidentState>> {
        let hard_stop_intent = if outcome
            == crate::native::NativeOwnerLifecycleOutcome::OperatorHardStop
        {
            let owner = self
                .records
                .get(model_id)
                .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
            let intent = owner
                .execution
                .owner_hard_stop_intent
                .clone()
                .ok_or_else(|| anyhow::anyhow!("confirmed hard Stop has no durable intent"))?;
            if expected_intent.is_some_and(|expected| expected != &intent) {
                anyhow::bail!(
                    "confirmed hard Stop intent changed before its outcome was committed"
                );
            }
            if owner.state != intent.state || owner.state_since != intent.state_since {
                anyhow::bail!("confirmed hard Stop intent belongs to a different owner generation");
            }
            Some(intent)
        } else {
            None
        };
        let written = self.apply_without_save(model_id, ev)?;
        let owner = self
            .records
            .get(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if owner.execution.kind != ExecutionKind::Independent
            || owner.execution.execution_owner_id != model_id
        {
            anyhow::bail!("native lifecycle outcome requires an independent execution owner");
        }
        if hard_stop_intent.is_some() {
            self.records
                .get_mut(model_id)
                .expect("owner was checked above")
                .execution
                .owner_hard_stop_intent = None;
        }
        let debt_added = self.owe_native_owner_outcome(model_id, outcome);
        if written.is_some() || debt_added || hard_stop_intent.is_some() {
            self.save()?;
        }
        Ok(written)
    }

    /// Records `outcome` in `owner_native_lifecycle_debt` of every active
    /// native child of `model_id`, without saving. Returns whether any entry
    /// was added.
    fn owe_native_owner_outcome(
        &mut self,
        model_id: &str,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
    ) -> bool {
        let Some(owner) = self.records.get(model_id) else {
            return false;
        };
        let owner_state_since = owner.state_since;
        let outcome_id = obligation_id();
        let mut debt_added = false;
        for child in self.records.values_mut() {
            if child.execution.execution_owner_id != model_id
                || child.execution.kind != ExecutionKind::Native
                || child.execution.native_binding.is_none()
            {
                continue;
            }
            if matches!(
                child.execution.native_state,
                Some(
                    NativeState::Completed
                        | NativeState::Cancelled
                        | NativeState::Failed
                        | NativeState::Detached
                )
            ) {
                continue;
            }
            if child
                .execution
                .owner_native_lifecycle_debt
                .as_ref()
                .is_some_and(|debt| debt.native_generation == child.execution.native_generation)
            {
                // The first confirmed outcome for this child generation is
                // kept. Applying any owner outcome makes an active binding
                // terminal or detached, so a later outcome cannot replace it.
                continue;
            }
            child.execution.owner_native_lifecycle_debt =
                Some(crate::native::NativeOwnerLifecycleDebt {
                    owner_id: model_id.to_owned(),
                    outcome_id: outcome_id.clone(),
                    owner_state_since,
                    native_generation: child.execution.native_generation,
                    outcome,
                });
            debt_added = true;
        }
        debt_added
    }

    /// Restores a record whose pick-up was refused and whose unit is
    /// confirmed gone: the state, reason, `state_since` and launch authority it
    /// had before the pick-up, taken from `snapshot`. It queues one stopped
    /// mark carrying `reason`, after the pick-up's own mark, and records the
    /// owner's `outcome` for its native children, all in one save, so a crash
    /// cannot leave the session labelled as never started.
    ///
    /// Deliberately the only writer of `state` besides [`Registry::apply`].
    /// No event describes returning to an earlier state, and the lifecycle
    /// machine's result for a launch that never arrived is "Never started",
    /// which is wrong for a session with history. It changes only a record
    /// still `Starting`, the state the refused pick-up left. Any other state
    /// means another writer has changed the record since.
    ///
    /// `import_owed` is kept: the held period it names happened whether or not
    /// the pick-up did.
    pub fn restore_refused_pick_up(
        &mut self,
        model_id: &str,
        snapshot: &ResidentRecord,
        reason: &str,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
    ) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if rec.state != crate::lifecycle::ResidentState::Starting {
            anyhow::bail!(
                "{model_id} is {:?}, not starting, so the refused pick-up has nothing to put back",
                rec.state
            );
        }
        if rec.execution.kind != ExecutionKind::Independent
            || rec.execution.execution_owner_id != model_id
        {
            anyhow::bail!("native lifecycle outcome requires an independent execution owner");
        }
        rec.state = snapshot.state;
        rec.reason = snapshot.reason.clone();
        rec.state_since = snapshot.state_since;
        rec.execution.authority = snapshot.execution.authority.clone();
        push_owed(
            model_id,
            rec,
            crate::lifecycle::MarkKind::Stopped,
            Some(reason.to_string()),
            proto::frame::now_ms(),
            false,
        );
        self.owe_native_owner_outcome(model_id, outcome);
        self.save()
    }

    /// Saves a hard stop's intent, naming the owner's `(state, state_since)`,
    /// before the launcher call. The caller holds the resident's local gate and
    /// the cross-process lifecycle flock. The expected pair is compared with
    /// the record, so a caller working from a stale read cannot attach the
    /// intent to a newer lifecycle.
    pub fn prepare_owner_hard_stop_intent(
        &mut self,
        model_id: &str,
        expected_state: ResidentState,
        expected_state_since: u64,
    ) -> anyhow::Result<OwnerHardStopIntent> {
        let owner = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if owner.execution.kind != ExecutionKind::Independent
            || owner.execution.execution_owner_id != model_id
        {
            anyhow::bail!("hard Stop intent requires an independent execution owner");
        }
        if owner.state != expected_state || owner.state_since != expected_state_since {
            anyhow::bail!("hard Stop owner generation changed before launcher I/O");
        }
        let intent = OwnerHardStopIntent {
            state: expected_state,
            state_since: expected_state_since,
        };
        if let Some(existing) = owner.execution.owner_hard_stop_intent.as_ref() {
            if existing == &intent {
                return Ok(existing.clone());
            }
            anyhow::bail!("another owner hard Stop intent is already pending");
        }
        let previous = owner.execution.owner_hard_stop_intent.clone();
        owner.execution.owner_hard_stop_intent = Some(intent.clone());
        if let Err(error) = self.save() {
            self.records
                .get_mut(model_id)
                .expect("owner remains present")
                .execution
                .owner_hard_stop_intent = previous;
            return Err(error);
        }
        Ok(intent)
    }

    /// Removes the unconfirmed hard-stop intent only if it equals the one the
    /// caller read, so an old failed stop never clears a newer intent.
    pub fn clear_owner_hard_stop_intent(
        &mut self,
        model_id: &str,
        expected: &OwnerHardStopIntent,
    ) -> anyhow::Result<bool> {
        let Some(owner) = self.records.get_mut(model_id) else {
            return Ok(false);
        };
        if owner.execution.owner_hard_stop_intent.as_ref() != Some(expected) {
            return Ok(false);
        }
        owner.execution.owner_hard_stop_intent = None;
        self.save()?;
        Ok(true)
    }

    /// Clears `owner_native_lifecycle_debt` if it equals the entry the daemon
    /// read. The daemon updates the `NativeStore` first, and this one registry
    /// save then copies the resulting native state and clears the entry, so a
    /// replay after a crash before or after either write is safe.
    pub fn finish_native_owner_lifecycle_debt(
        &mut self,
        model_id: &str,
        expected: &crate::native::NativeOwnerLifecycleDebt,
        native_state: Option<NativeState>,
    ) -> anyhow::Result<bool> {
        let Some(record) = self.records.get_mut(model_id) else {
            return Ok(false);
        };
        if record.execution.owner_native_lifecycle_debt.as_ref() != Some(expected) {
            return Ok(false);
        }
        if record.execution.native_generation == expected.native_generation
            && record.execution.execution_owner_id == expected.owner_id
        {
            if let Some(native_state) = native_state {
                record.execution.native_state = Some(native_state);
            }
        }
        // An entry for a generation that has since been replaced is obsolete.
        // It must not change the new generation's state, and it is still
        // cleared so the row is not left with it.
        record.execution.owner_native_lifecycle_debt = None;
        self.save()?;
        Ok(true)
    }

    fn apply_without_save(
        &mut self,
        model_id: &str,
        ev: &crate::lifecycle::Event,
    ) -> anyhow::Result<Option<ResidentState>> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        if matches!(ev, crate::lifecycle::Event::HarnessSpoke)
            && rec
                .execution
                .owner_hard_stop_intent
                .as_ref()
                .is_some_and(|intent| {
                    rec.state == intent.state && rec.state_since == intent.state_since
                })
        {
            // A hard stop's intent names this exact `(state, state_since)`.
            // Callers may still record shim metadata and trace, but this event
            // must not change the state, which would invalidate the intent
            // before the stop's own probe runs.
            return Ok(None);
        }
        let from = rec.state;
        let (state, reason) = match crate::lifecycle::next(from, ev) {
            Step::To(state, reason) => (state, reason),
            // The record keeps its state and its stamp, queues no mark, and
            // gains only the reason. Returning the unchanged state tells the
            // caller a write happened, so the row is republished and the
            // operator sees the reason. `state_since` deliberately does not
            // change, so a probe running concurrently against this record is
            // not invalidated by a reason that changed nothing it reads.
            //
            // Raised only for a record that has no reason yet. The sweep
            // documents this where it decides to read the journal.
            Step::Explain(reason) => {
                if rec.reason.as_deref() == Some(reason) {
                    return Ok(None);
                }
                rec.reason = Some(reason.to_string());
                let state = rec.state;
                return Ok(Some(state));
            }
            Step::Stay => return Ok(None),
        };
        rec.state = state;
        rec.reason = reason.map(str::to_string);
        rec.state_since = proto::frame::now_ms();
        // A record loaded from an old registry can still carry the field that
        // `state_since` replaced. Every mutator clears it, so no reader needs
        // to know which mutator last wrote a record.
        rec.legacy_declared_at = None;
        // The transition requires the mark, so whichever process ran the
        // transition queues it, in the same read-modify-write and save as the
        // state. Only the registry file can hold both: `handoff` and
        // `stop --interrupt` run in a different process from the daemon they
        // race with, the file is the only state the two share, and no mutex
        // spans them. For the same reason a stop's intent is written before its
        // kill, and the mark must be saved with the intent it describes. A mark
        // written after the kill is lost if the kill races the write.
        //
        // A `Stay` returns before this point, so the queue grows with
        // transitions and not with sweeps, which keeps it small.
        if let Some(mark) = crate::lifecycle::mark(from, ev, state) {
            let when = rec.state_since;
            let push_exit = confirms_a_live_end(rec, from, state);
            push_owed(
                model_id,
                rec,
                mark.kind,
                // The mark's own reason where the table gives one, otherwise
                // the reason `next` wrote onto the record. Without the
                // fallback the trace would record a stop without its reason
                // while the activity map showed the reason, and the trace is
                // meant to be the complete record.
                mark.reason.or(reason).map(str::to_string),
                when,
                push_exit,
            );
        }
        Ok(Some(state))
    }

    /// Queues a refused mark recording that a command aimed at this record was
    /// refused at the wire and never acted on.
    ///
    /// **It uses the lifecycle marks' queue on purpose.** A refusal can be
    /// made by a process that must not write the trace (a one-shot CLI has its
    /// own per-process sequence cache and no dial loop), or by one that cannot
    /// take this lock at all: `tunneld` is a system unit in another trust
    /// domain and reports its refusals over the link. Queuing the mark here and
    /// writing it from the daemon covers both cases with one mechanism.
    ///
    /// It writes no state and raises no event, because the resident is
    /// unchanged: the command was refused before anything acted on it. The
    /// entry carries the time of the refusal, since there is no transition
    /// whose `state_since` it could copy.
    ///
    /// **Returns whether a record existed to queue it on.** The session id
    /// came from a device, and writing to `trace/<the id received>` would let a
    /// malformed frame create a durable channel file named by its sender.
    /// `false` is not an error (a `forget` in another process takes precedence
    /// over a note about the session it removed), but nothing was recorded, and
    /// the caller decides what that means.
    pub fn owe_refusal(
        &mut self,
        model_id: &str,
        command: proto::link::RefusedCommand,
        because: proto::link::RefusalReason,
    ) -> anyhow::Result<bool> {
        let Some(rec) = self.records.get_mut(model_id) else {
            return Ok(false);
        };
        push_owed(
            model_id,
            rec,
            crate::lifecycle::MarkKind::Refused { command, because },
            None,
            proto::frame::now_ms(),
            false,
        );
        self.save()?;
        Ok(true)
    }

    /// Removes the `marks_owed` entries whose ids are in `ids`, and returns how
    /// many it removed.
    ///
    /// **By id, never by clearing the queue.** The writer appends a mark to the
    /// trace outside the registry transaction, because a store append and an
    /// outbox publish must not run inside one. Another process can queue a
    /// mark between the read and this call, and clearing the queue would lose
    /// that mark. Removing by id risks a duplicate instead of a loss.
    ///
    /// A missing record is not an error: a `forget` in another process takes
    /// precedence over a mark about the session it removed.
    pub fn discharge_marks(&mut self, model_id: &str, ids: &[String]) -> anyhow::Result<usize> {
        let Some(rec) = self.records.get_mut(model_id) else {
            return Ok(0);
        };
        let before = rec.marks_owed.len();
        rec.marks_owed.retain(|owed| !ids.contains(&owed.id));
        let removed = before - rec.marks_owed.len();
        if removed > 0 {
            self.save()?;
        }
        Ok(removed)
    }
}

/// Appends one entry to `marks_owed`, dropping the oldest when the queue is
/// full.
///
/// Every entry goes through this function, so every kind is bounded the same
/// way. A lifecycle mark is queued once per transition, but a refusal is
/// queued once per malformed frame, at whatever rate such frames arrive, so
/// the cap is reachable.
///
/// The oldest entry is dropped, with a warning in the log. The registry is
/// parsed on every heartbeat tick, so it must not grow without bound, and the
/// oldest note about a session is the least useful one to keep.
fn push_owed(
    model_id: &str,
    rec: &mut ResidentRecord,
    mark: crate::lifecycle::MarkKind,
    reason: Option<String>,
    when: u64,
    push_exit: bool,
) {
    if rec.marks_owed.len() >= MARKS_OWED_CAP {
        let dropped = rec.marks_owed.remove(0);
        tracing::warn!(
            model_id,
            mark = dropped.mark.as_subtype(),
            "this resident owes the trace more marks than are kept; the oldest was \
             dropped without ever being written"
        );
    }
    rec.marks_owed.push(Obligation {
        id: obligation_id(),
        mark,
        reason,
        state_since: when,
        push_exit,
    });
}

/// Whether a transition confirms that an operator-visible resident has
/// ended: a live state reaching `stopped`. `stopped` is written only on
/// positive evidence (the launcher reporting the unit gone, or the harness's
/// own exit), so reaching it is the confirmation. A launch that never came up
/// and a handoff are not counted as a session ending. A native sub-agent never
/// pushes: the operator is notified when the parent ends, not for each child.
fn confirms_a_live_end(
    rec: &ResidentRecord,
    from: crate::lifecycle::ResidentState,
    to: crate::lifecycle::ResidentState,
) -> bool {
    use crate::lifecycle::ResidentState as S;
    to == S::Stopped
        && matches!(from, S::Running | S::Unreachable | S::Reconfiguring)
        && rec.origin != proto::payload::ResidentOrigin::Native
}

/// How many unwritten marks one record keeps.
///
/// Sized for the two situations in which marks accumulate, a store refusing
/// marker writes and CLI-only use while the daemon is down. In ordinary
/// running the daemon drains the queue within a reconciliation interval and
/// it is almost always empty. Every entry is small, and by the time a record
/// holds this many, its oldest entry is of little use.
pub const MARKS_OWED_CAP: usize = 64;

/// Converts a record written by an older control plane to the current shape.
///
/// Older control planes recorded a handoff's intent by writing `HandedOff`
/// and a separate `declared_at` timestamp, so one state meant both a kill in
/// progress and a completed handoff. They are now separate states, and that
/// timestamp is the only field in an old file that tells them apart.
///
/// The conversion requires `state_since` to be unset, not only `declared_at`
/// to be present. Nothing writes `declared_at` now, so a record carrying it
/// comes from a file older than `state_since` and has `state_since == 0`
/// anyway, and the check costs nothing. It is kept because it names the
/// records this conversion is for: a record stamped by the current code is
/// already in the current shape, and changing its state because of a field
/// the current code never wrote would be a guess.
///
/// `last_trace_ts` replaces a missing `state_since`. For a resident that
/// produced trace before it stopped, it is older than the true value, never
/// newer, so the sweeps examine such a record early rather than leave it
/// stuck.
fn migrate(rec: &mut ResidentRecord) {
    if rec.state_since != 0 {
        return;
    }
    if let Some(declared_at) = rec.legacy_declared_at.take() {
        if rec.state == ResidentState::HandedOff {
            rec.state = ResidentState::HandingOff;
            rec.state_since = declared_at;
            return;
        }
    }
    rec.state_since = rec.last_trace_ts;
}

fn migrate_records(records: &mut BTreeMap<String, ResidentRecord>) {
    for rec in records.values_mut() {
        migrate(rec);
        if rec.execution.kind == ExecutionKind::Independent {
            rec.execution.execution_owner_id.clone_from(&rec.model_id);
            rec.execution.authority_owner_id.clone_from(&rec.model_id);
            rec.execution.scope = None;
            rec.execution.native_binding = None;
            rec.execution.native_generation = 0;
            rec.execution.native_state = None;
            rec.execution.native_task_label = None;
            rec.execution.native_capabilities = None;
            rec.execution.reported_cwd = None;
        }
        // Older records may carry `can_spawn` set. It is accepted when parsed
        // but always cleared, and never grants authority.
        rec.capabilities.can_spawn = false;
        if rec
            .execution
            .native_task_label
            .as_deref()
            .is_some_and(|label| !proto::payload::valid_native_task_label(label))
        {
            rec.execution.native_task_label = None;
        }
    }
    let mut used = std::collections::BTreeSet::new();
    for rec in records.values_mut() {
        if rec.name.is_empty() || normalize_resident_name(&rec.name).is_err() {
            let base = legacy_name(&rec.dir, &rec.model_id);
            rec.name = if used.contains(&base) {
                unique_legacy_name(&base, &rec.model_id, used.iter().map(String::as_str))
            } else {
                base
            };
            if rec.origin == ResidentOrigin::Operator {
                rec.parent_id = None;
                rec.capabilities = empty_capabilities();
            } else {
                rec.capabilities = ResidentCapabilities {
                    coordinator: false,
                    can_spawn: false,
                };
            }
        } else {
            rec.name = normalize_resident_name(&rec.name).unwrap().0;
        }
        // A duplicate name among existing records is made unique rather than
        // failing the load.
        if used.contains(&rec.name) {
            let base = rec.name.clone();
            rec.name = unique_legacy_name(&base, &rec.model_id, used.iter().map(String::as_str));
        }
        used.insert(rec.name.clone());
    }
    for rec in records.values_mut() {
        rec.dir = canonical_dir(&rec.dir);
    }
}

fn legacy_name(dir: &Path, model_id: &str) -> String {
    let candidate = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(model_id)
        .trim();
    if candidate.is_empty() {
        return model_id
            .chars()
            .take(proto::action::MAX_RESIDENT_NAME_CHARS)
            .collect();
    }
    let clipped: String = candidate
        .chars()
        .take(proto::action::MAX_RESIDENT_NAME_CHARS)
        .collect();
    normalize_resident_name(&clipped)
        .map(|n| n.0)
        .unwrap_or_else(|_| {
            model_id
                .chars()
                .take(proto::action::MAX_RESIDENT_NAME_CHARS)
                .collect()
        })
}

fn default_resident_name<'a>(dir: &Path, used: impl Iterator<Item = &'a str>) -> Option<String> {
    let base = dir.file_name()?.to_str()?.trim();
    if base.is_empty() {
        return None;
    }
    let max = proto::action::MAX_RESIDENT_NAME_CHARS;
    let used: std::collections::BTreeSet<&str> = used.collect();
    // Clipped from the end and trimmed again, so a cut after a space does not
    // leave a space before the number.
    let clip = |room: usize| -> String {
        base.chars()
            .take(room)
            .collect::<String>()
            .trim_end()
            .to_string()
    };
    let whole = clip(max);
    if !used.contains(whole.as_str()) {
        return Some(whole);
    }
    // The number is kept whole, and the folder name is shortened to fit it.
    (2u32..)
        .map(|n| {
            let suffix = format!(" {n}");
            format!(
                "{}{suffix}",
                clip(max.saturating_sub(suffix.chars().count()))
            )
        })
        .find(|candidate| !used.contains(candidate.as_str()))
}

fn unique_legacy_name<'a>(
    base: &str,
    model_id: &str,
    used: impl Iterator<Item = &'a str>,
) -> String {
    let used: std::collections::BTreeSet<&str> = used.collect();
    let short: String = model_id
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    for ordinal in 1u32.. {
        let suffix = if ordinal == 1 {
            format!(" · {short}")
        } else {
            format!(" · {short}-{ordinal}")
        };
        let room = proto::action::MAX_RESIDENT_NAME_CHARS.saturating_sub(suffix.chars().count());
        let prefix: String = base.chars().take(room).collect();
        let candidate = format!("{prefix}{suffix}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!("u32 suffix space exhausted")
}

fn set_identity(
    rec: &mut ResidentRecord,
    name: &str,
    parent_id: Option<&str>,
    origin: ResidentOrigin,
    capabilities: ResidentCapabilities,
) {
    rec.name = name.to_string();
    rec.parent_id = parent_id.map(str::to_string);
    rec.origin = origin;
    rec.capabilities = ResidentCapabilities {
        can_spawn: false,
        ..capabilities
    };
    rec.execution = ResidentExecution {
        kind: ExecutionKind::Independent,
        execution_owner_id: rec.model_id.clone(),
        authority_owner_id: rec.model_id.clone(),
        ..ResidentExecution::default()
    };
}

fn native_model_id(key: &NativeKey) -> String {
    key.stable_id()
}

/// Resolves each existing path component before interpreting the next one,
/// so a later `..` applies to the symlink target rather than to the textual
/// parent. Once a component is missing, the rest is kept as an absolute
/// suffix below the deepest resolved ancestor. Reservations and migrations
/// save the result in `dir`, so removing the directory later cannot change
/// the stored path back to an alias.
fn canonical_dir(dir: &Path) -> PathBuf {
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(dir)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if normalized != Path::new("/") {
                    normalized.pop();
                }
            }
            std::path::Component::Normal(name) => {
                let candidate = normalized.join(name);
                normalized = candidate.canonicalize().unwrap_or(candidate);
            }
        }
    }
    normalized
}

fn workspace_id(dir: &Path) -> String {
    let mut hash = Sha256::new();
    hash.update(dir.as_os_str().as_bytes());
    format!("ws-{}", &hex::encode(hash.finalize())[..24])
}

fn path_basename(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// How many random bytes distinguish two residents whose directories give the
/// same stem.
///
/// Five, so the suffix is ten hex characters. With two bytes, a hundred
/// launches under one stem collide with a probability of about seven in a
/// hundred. A collision is not only a duplicate label, because the id is also
/// the systemd unit name and the trace channel: the second resident writes
/// into the first one's transcript, a stop targets whichever unit the name
/// resolves to, and an irreversible `forget` deletes the other resident's
/// transcript. With five bytes the same hundred launches collide with a
/// probability of roughly one in two hundred million, and the id stays short
/// enough to read on a phone.
pub const ID_SUFFIX_BYTES: usize = 5;

/// The longest stem a minted id carries. A directory name has no bound, so a
/// longer name is cut to this length.
///
/// The id is used as a systemd unit name, as a trace channel name, and as a
/// key a phone may send in a frame. The tunnel bounds that key: it refuses an
/// id longer than its own ceiling rather than store ids of any length per
/// enrolled device. A cut stem is still recognisable beside the full
/// directory the activity map shows, and the suffix that distinguishes two
/// residents is never cut.
const MAX_STEM_LEN: usize = 48;

/// The longest id minting can produce: a capped stem, the separator, and the
/// suffix in hex.
pub const MAX_MINTED_ID_LEN: usize = MAX_STEM_LEN + 1 + 2 * ID_SUFFIX_BYTES;

/// How many suffixes [`Registry::reserve`] tries before giving up. Reaching
/// the limit requires every one of that many random ids under one stem to be
/// taken, which does not happen in practice. The bound keeps a defect
/// elsewhere from becoming an unbounded loop under the lock every other writer
/// waits on.
const RESERVE_ATTEMPTS: usize = 8;

/// Why a reservation did not produce an id.
#[derive(Debug)]
pub enum ReserveError {
    /// Every id offered was already held by a record. From
    /// [`Registry::reserve_from`] this means the sequence ran out.
    Taken,
    /// The id was free and the registry could not be written.
    Failed(anyhow::Error),
}

impl std::fmt::Display for ReserveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Taken => write!(f, "every candidate resident id was already taken"),
            Self::Failed(e) => write!(f, "the reservation could not be recorded: {e}"),
        }
    }
}

impl std::error::Error for ReserveError {}

/// Builds an id of the form `<dirname>-<hex suffix>`, recognisable and short
/// enough for a phone.
///
/// The id becomes the resident's unit name, which is limited to a narrow
/// character set. A directory called `My Project` or `web*` would otherwise
/// produce a name refused before launch, making an ordinary project directory
/// unusable. The directory name is therefore sanitised. The random suffix
/// still distinguishes two residents in one directory, including when
/// sanitising maps two different names to the same stem.
///
/// It only formats an id and provides **neither** guarantee needed to launch
/// under it. It does not check that the id is free, which a pure function
/// cannot do. It does not fix the suffix width either: `suffix` is any slice,
/// so a caller could build an id from one byte, which collides easily.
/// [`Registry::reserve`] provides both, checking the id against the registry
/// under the lock and taking its suffix from `[u8; ID_SUFFIX_BYTES]`. This
/// function is public so a test can build an exact id and test the stem's
/// sanitising without a registry. A caller minting an id for a real resident
/// uses `reserve`.
pub fn model_id_with_suffix(dir: &Path, suffix: &[u8]) -> String {
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitise_id_stem)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "resident".to_string());
    format!("{}-{}", cap_stem(&name), hex::encode(suffix))
}

/// A sanitised stem cut to [`MAX_STEM_LEN`].
///
/// A trailing separator left by the cut is trimmed, because a cut on one
/// produces `name--0011223344`, which reads as an empty component rather than
/// a shortened name. Every character in a sanitised stem is ASCII, so the cut
/// is always on a character boundary, and a sanitised stem never begins with
/// `-`, so trimming cannot empty it.
fn cap_stem(stem: &str) -> &str {
    if stem.len() <= MAX_STEM_LEN {
        return stem;
    }
    stem[..MAX_STEM_LEN].trim_end_matches('-')
}

fn random_suffix() -> [u8; ID_SUFFIX_BYTES] {
    use rand::Rng as _;
    rand::thread_rng().gen()
}

/// An id for one `marks_owed` or `import_owed` entry, so a drain removes
/// exactly the entries it wrote.
///
/// Random rather than derived from the transition. Two transitions of one
/// record can happen in the same millisecond and be appended by different
/// processes that share only the file, so neither a timestamp nor a
/// per-process counter can guarantee distinct ids.
fn obligation_id() -> String {
    use rand::Rng as _;
    let bytes: [u8; 8] = rand::thread_rng().gen();
    hex::encode(bytes)
}

/// Maps anything outside a unit name's character set to `-`, collapses runs of
/// `-`, and trims them from the ends.
fn sanitise_id_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        // The set `validate_unit_name` accepts. `@` is mapped to `-` like any
        // other character outside it: systemd reads a unit name containing
        // `@` as a template instance, which is refused before launch, so a
        // project directory with `@` in its name would be unusable.
        let c = if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
            c
        } else {
            '-'
        };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}
