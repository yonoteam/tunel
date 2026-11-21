//! The activity registry: one record per resident, and the `models` frame
//! the phone renders as its activity map.
//!
//! The registry entry is written *before* the resident's process starts, so a
//! running resident is always registered and the stop path is armed by
//! construction.
//!
//! More than one process writes this file — the daemon and the operator CLI —
//! so a `Registry` holds an exclusive lock on a sibling lockfile for its whole
//! lifetime. Loading, mutating and saving therefore happen as one unit against
//! every other writer: without it a concurrent save overwrites a record it
//! never read, and the record it drops carries the resident's unit name, which
//! is what the stop path needs.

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
    /// Why the record is in the state it holds, where the state alone does not
    /// say. It rides the activity map beside the state, so a resident that is
    /// down for a reason the user did not choose can explain itself instead of
    /// being one more row that says only "stopped".
    ///
    /// Defaulted rather than required: this file is durable state, and a
    /// registry written before this field existed must still load — a registry
    /// that fails to parse takes every resident's unit name with it, which is
    /// what the stop path needs.
    #[serde(default)]
    pub reason: Option<String>,
    /// When the resident was first registered, in ms since the epoch. The
    /// activity map shows how long a session has been alive, which `state`
    /// alone cannot say.
    ///
    /// Defaulted rather than required, like `reason`: this file is durable
    /// state, and a registry written before this field existed must still
    /// load. A registry that fails to parse takes every resident's unit name
    /// with it, and that is what the stop path needs.
    #[serde(default)]
    pub created_at: u64,
    /// When this record's *state* was written, in ms since the epoch —
    /// distinct from `last_trace_ts`, which is when the resident last spoke.
    ///
    /// The reconciliation pass ages records by this. A resident that keeps
    /// working keeps refreshing `last_trace_ts`, so a state written and then
    /// abandoned would look freshly written for as long as the resident stayed
    /// busy, and nothing would ever come back to it.
    ///
    /// It is also the generation check that pass needs: it probes the launcher
    /// outside the registry lock, and re-reading the same
    /// `(state, state_since)` pair afterwards is how it avoids overwriting an
    /// outcome that landed while it was probing.
    ///
    /// Defaulted rather than required: this file is durable state, and a
    /// registry written before this field existed must still load. A registry
    /// that fails to parse takes every resident's unit name with it, and that
    /// is what the stop path needs.
    #[serde(default)]
    pub state_since: u64,
    /// Read from registries written before `state_since` existed: a handoff
    /// that had declared its kill carried a value here and a completed one did
    /// not, which is the only way to tell the two apart in an old file. That
    /// distinction is now a state of its own — `HandingOff` against
    /// `HandedOff` — so nothing writes this and nothing reads it after
    /// `migrate`.
    ///
    /// Never serialized, so a registry drops the field the first time anything
    /// saves it, and every mutator clears it in memory as well.
    #[serde(default, rename = "declared_at", skip_serializing)]
    pub legacy_declared_at: Option<u64>,
    /// The marks this record's transitions owe the trace and nothing has
    /// written yet.
    ///
    /// The transitions are performed by whichever process ran them — the daemon
    /// for a stop from the phone, a one-shot CLI for `handoff` and
    /// `stop --interrupt` — and a one-shot process must not write the trace: it
    /// opens its own per-process sequence cache and holds no dial loop, so a
    /// marker written from one collides on sequence and is never delivered
    /// live. Recording what is owed is therefore separated from discharging it.
    /// This is the record of the debt; the daemon alone pays it.
    ///
    /// It is written inside [`Registry::apply`], in the same save as the state
    /// it describes, so the account is on disk before the process that caused
    /// the transition can die.
    ///
    /// Defaulted rather than required, like `reason` and `state_since`: this
    /// file is durable state, and a registry written before this field existed
    /// must still load. A registry that fails to parse takes every resident's
    /// unit name with it, and that is what the stop path needs.
    #[serde(default)]
    pub marks_owed: Vec<Obligation>,
    /// How far the harness's own transcript has been carried into the trace.
    ///
    /// A session held at a keyboard is written to the harness's transcript and
    /// nowhere else; the tunnel imports it when the session is picked back up.
    /// Without a durable record of where the last import stopped, every
    /// stop → terminal → pick-up cycle would carry the same words across again,
    /// and the trace — which this round exists to make an account worth
    /// trusting — would fill with duplicates of a conversation that happened
    /// once.
    ///
    /// Durable rather than in-memory for the same reason `marks_owed` is: the
    /// daemon restarts, and a cursor it kept in memory would restart with it.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs.
    #[serde(default)]
    pub imported_through: Option<ImportCursor>,
    /// A held period this record's pick-up owes the trace and nothing has
    /// carried across yet.
    ///
    /// The same separation `marks_owed` carries, for the same reason and with
    /// one addition. A pick-up is performed by whichever process ran it — the
    /// daemon for a pick-up from the phone, the operator's own `tunel-cp
    /// resume` for the command `handoff` prints — and a one-shot process must
    /// not write the trace: it opens its own per-process sequence cache and
    /// holds no dial loop, so records written from one collide on sequence with
    /// the daemon's own and are never delivered live. Two records at one
    /// sequence in a durable channel file is not a lost footnote — it is the
    /// account of the session contradicting itself.
    ///
    /// The addition is why this cannot simply be skipped in a one-shot process:
    /// the `Launched` that follows it restamps `state_since`, which is the
    /// lower bound of the very period being imported. A pick-up that declined
    /// to import would move that bound past the keyboard's conversation and
    /// make it unimportable forever. So the bound is captured here, under the
    /// registry lock, in the transaction that moves the state — and the daemon
    /// imports from it whenever it next looks.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs.
    #[serde(default)]
    pub import_owed: Option<ImportOwed>,
    /// Which harness this resident is running, so the launcher, the pick-up
    /// path and the activity map can each ask the record instead of assuming
    /// the only harness that existed when they were written.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs. A record that says
    /// nothing is a Claude record — when it was written that was the only
    /// choice there was.
    #[serde(default)]
    pub harness: proto::harness::Harness,
    /// The last turn this tunnel watched from beginning to end.
    ///
    /// A harness whose held period comes back as turns needs a second bound
    /// besides the cursor, exactly as a transcript import does: without one,
    /// the first pick-up of a session carries across the whole conversation the
    /// tunnel already delivered live. The bound is a *turn* and not an item
    /// because a turn id is the one identity that survives the live/resumed
    /// boundary — the same message arrives under one id live and another in
    /// resumed history, so an entry written from a live item id would never
    /// match anything and the loss would be silent.
    ///
    /// Absent does not mean "carry everything": a record stopped before this
    /// field existed still has [`ImportOwed::held_since`] to compare turn times
    /// against, and a turn id that appears in no turn skips nothing, which is a
    /// duplicate rather than a loss.
    ///
    /// Durable rather than in-memory for the same reason `imported_through`
    /// is: the daemon that watched the turn restarts, and a bound it kept in
    /// memory would restart with it.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs.
    #[serde(default)]
    pub last_seen_turn_id: Option<String>,
    /// The model the operator chose for this resident's harness, in the
    /// harness's own vocabulary and never translated.
    ///
    /// **Not the model the harness reported running.** That is the harness's
    /// account of itself, it moves without this record moving, and the daemon
    /// holds it in memory. This is the operator's decision, and it is durable
    /// because a resident comes back through three doors and two of them run
    /// with nobody watching: the interrupt's relaunch and the terminal's own
    /// `tunel-cp resume` both build their launch out of this record in a
    /// one-shot process no signed payload reaches. A choice carried on the
    /// `resume` action would cover the third door alone, and a switched session
    /// would revert in silence on the other two.
    ///
    /// Absent means nobody has chosen, which is not the same as any name: the
    /// harness's own configuration decides then, and that is the operator's
    /// decision too, made somewhere this file cannot see.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs.
    #[serde(default)]
    pub harness_model: Option<String>,
    /// Who serves this resident's model, where it is not the harness's own
    /// vendor. Written at launch, beside the model the launch named, and read
    /// by every relaunch so a pick-up stays on it. Absent is the vendor's own
    /// backend.
    ///
    /// Defaulted rather than required, like every field added to this record
    /// since it shipped: a registry written before this existed must still
    /// load, because a registry that fails to parse takes every resident's unit
    /// name with it, and that is what the stop path needs.
    #[serde(default)]
    pub provider: Option<proto::harness::Provider>,
    /// Stable operator-facing identity; independent of `model_id` and `harness_model`.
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
    /// Execution identity and measured native metadata. Kept together in the
    /// registry file so one additive field remains the migration boundary for
    /// independent and harness-native records.
    #[serde(default)]
    pub execution: ResidentExecution,
}

/// Shared key type for the registry and the durable native store.
pub use crate::native::NativeKey;

/// The measured attributes of a native observation or activation. Kept in a
/// single value so the adoption API cannot silently grow positional booleans
/// and optional metadata arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeObservation {
    pub scope: NativeExecutionScope,
    pub state: NativeState,
    pub capabilities: NativeCapabilities,
    pub display_name_hint: Option<String>,
    pub reported_cwd: Option<PathBuf>,
    pub new_activation: bool,
}

/// Trusted answer from the native store/admission boundary. `Unknown` fails
/// closed just like a tombstone; production wiring is added with the durable native store.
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

/// Additive durable execution metadata. Defaults are deliberately
/// self-neutral; `migrate_records` fills the owning ids from the row key.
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
    /// Exact, generation-bound owner outcome waiting for the daemon's
    /// exclusive NativeStore projection. One-shot lifecycle commands write
    /// this in the same Registry replacement as the confirmed owner outcome.
    #[serde(default)]
    pub owner_native_lifecycle_debt: Option<crate::native::NativeOwnerLifecycleDebt>,
    /// A hard Stop's exact owner generation, persisted before launcher I/O so
    /// reconciliation can distinguish a confirmed operator stop from an
    /// otherwise indistinguishable owner death.
    #[serde(default)]
    pub owner_hard_stop_intent: Option<OwnerHardStopIntent>,
    /// A native system's reported current directory. It is informational only
    /// and must never be used as the file-browsing security root.
    pub reported_cwd: Option<PathBuf>,
    /// Parsed systemd MemoryMax captured for this independent launch. Missing
    /// legacy evidence fails closed when a delegation tree is budgeted.
    #[serde(default)]
    pub memory_max_bytes: Option<u64>,
    /// The systemd authority candidate for the current launch and the
    /// policy proven by a current, authenticated shim registration. Older
    /// rows deserialize this as unknown and cannot authorize delegation.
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
    /// Effective authority exists only when registration proved the exact
    /// policy currently reserved for the launch generation.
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
/// Its own type rather than a sentence, so a caller that answers a phone can
/// tell it apart from every other way a reservation fails and say so in the
/// operator's words, while the log keeps the holder.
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

/// Where a transcript import stopped, kept so the next one resumes there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCursor {
    /// The transcript's own identities for **every** record carried across at
    /// `at` — not only the last of them.
    ///
    /// Transcript times have millisecond resolution and two records can share
    /// one. A cursor naming a single record forced the comparison beside it to
    /// exclude the whole millisecond, so an import that stopped between two
    /// records sharing one — a store failure, or a process that died mid-loop,
    /// both of which write the cursor per record — excluded the sibling from
    /// every later import. That is a silent loss, and everywhere else this
    /// import buys a visible duplicate to avoid one.
    pub uuids: Vec<String>,
    /// That millisecond, in ms since the epoch. Everything strictly before it
    /// has been carried; what sits *at* it is decided by `uuids`.
    pub at: u64,
}

/// A held period owed the trace, and the bound to read it from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOwed {
    /// Stable identity, so whatever discharges this clears exactly what it
    /// carried across. The same rule as [`Obligation::id`], and for the same
    /// reason: another process can record a fresh obligation between the import
    /// and the clear, and clearing the field blind would drop one nothing had
    /// written.
    pub id: String,
    /// When the session went down — the transition's own `state_since`, read
    /// *before* the `Launched` that restamps it. The floor of the period the
    /// keyboard held: everything the tunnel witnessed is below it and is in
    /// this same transcript, so importing from zero would carry the whole
    /// conversation across a second time.
    pub held_since: u64,
}

/// One mark owed, and enough to write it later exactly as it was true when the
/// transition happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Obligation {
    /// Stable identity, so whatever discharges this can remove exactly what it
    /// wrote. Clearing the queue instead would drop an obligation a different
    /// process appended in between, which is a lost record rather than a
    /// duplicated one.
    pub id: String,
    pub mark: crate::lifecycle::MarkKind,
    /// The account riding the mark, where the subtype alone does not say why.
    /// Absent on almost every obligation, so it is left out of the file
    /// entirely rather than written as an explicit null.
    ///
    /// A refusal never carries one. Its two words say what was refused and why,
    /// and a sentence beside them would be prose a phone renders as it stands —
    /// see [`crate::lifecycle::MarkKind::Refused`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the thing being recorded happened, not when it is written: the
    /// transition's own `state_since` for a lifecycle mark, and the moment of
    /// the refusal for a refusal, which moves no state and so has no
    /// `state_since` of its own to borrow.
    ///
    /// `state_since` and not `last_trace_ts`: the first is when the state was
    /// written, the second is when the resident last spoke, and a resident that
    /// keeps working refreshes the second forever. A drain stamps its frame at
    /// drain time, so without this a late one would still say the wrong `when`
    /// even though the obligation knew the right one.
    pub state_since: u64,
    /// Whether writing this mark also pushes `resident_exited` to the phone.
    ///
    /// Set by the transition itself, and only for an operator-visible resident
    /// whose end it confirms — a live one (`running`, `unreachable` or
    /// `reconfiguring`) reaching `stopped` on the launcher's or the harness's
    /// word. Riding the obligation is what makes the push exactly once per end
    /// whichever process or pass confirmed it: the daemon pushes only after it
    /// has written the mark to the trace and struck it off here. Absent on
    /// everything else, and left out of the file then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub push_exit: bool,
}

pub struct Registry {
    path: PathBuf,
    records: BTreeMap<String, ResidentRecord>,
    /// Startup native projection applies a durable store snapshot parent-first
    /// and publishes the resulting registry in one replacement. Every ordinary
    /// mutation keeps its existing immediate save; only the scoped batch
    /// closure below may defer them.
    defer_saves: bool,
    /// Excludes every other writer, in this process or another, until this
    /// `Registry` is dropped. Ordered after `records` only for clarity; the
    /// lock is released by the drop glue either way.
    _lock: FileLock,
}

impl Registry {
    /// Blocks until no other writer holds the registry, then reads it. Hold
    /// the returned value for as long as the read-modify-write it belongs to,
    /// and no longer: every other writer is waiting on it.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        let lock = lockfile::exclusive(&lockfile::sibling(path, ".lock"), true)?;
        Self::read_under(path, lock)
    }

    /// Like `load_or_create`, but answers `None` instead of waiting when
    /// another writer holds the registry. The heartbeat uses it: a tick that
    /// cannot have the file skips the activity map and comes back next tick,
    /// because a heartbeat that queues behind another writer is how the phone
    /// comes to believe the stop path is down.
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

    /// Read one published image for dictation's existence/vocabulary lookup,
    /// without taking a transaction lock or writing migrations/missing files.
    /// This depends on every publication atomically replacing the file: the
    /// open selects one inode, including intermediate publications within a
    /// multi-save transaction. Unsuitable for transaction-ordered controls.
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
            // The committed dictation reader depends on atomic replacement.
            lockfile::write_replacing(path, &text)?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            records,
            defer_saves: false,
            _lock: lock,
        })
    }

    /// Apply the startup native-store projection in memory, then replace the
    /// registry once. A failed final replacement restores the transaction's
    /// in-memory snapshot so the caller can log and keep startup fail-open for
    /// display bindings exactly as it did for an individual projection error.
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

    /// Files a record under the id it carries, whatever that id is.
    ///
    /// **This is not how a resident is registered.** A new record's id is
    /// minted by [`reserve`](Self::reserve), which is what makes it unique;
    /// this takes an id from its caller and files a record under it without
    /// asking whether anything already holds it. Reaching for it to register a
    /// resident is the mint-then-insert shape that let two residents share a
    /// unit name, a trace channel and a `forget`.
    ///
    /// It has no production caller. Rather than leave a public path back to
    /// that shape and a comment asking future callers not to take it, it is
    /// compiled only under the `testing` feature — which the tests turn on for
    /// the whole crate and no binary ever does. A caller that genuinely has an
    /// id already reserved has to ungate this deliberately, which is a decision
    /// someone makes rather than a default someone falls into.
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
    /// record `make` builds under it, and answers with the id.
    ///
    /// Minting and claiming are one step on purpose. This `Registry` holds the
    /// registry's file lock for its whole lifetime, so the generate, the check
    /// and the insert are all inside it — and that is the whole of the
    /// guarantee, because the daemon and the one-shot CLI mint in different
    /// processes and the file lock is the only thing they share. An id
    /// generated under the lock and inserted after it was released is not
    /// reserved: it is a guess that was true when it was made.
    ///
    /// The id is returned only once the record is on disk, so a caller can
    /// never hold an id that nothing has claimed.
    pub fn reserve(
        &mut self,
        dir: &Path,
        make: impl FnMut(&str) -> ResidentRecord,
    ) -> anyhow::Result<String> {
        self.reserve_legacy_named(dir, empty_capabilities(), make)
    }

    /// Same safe directory-derived fallback name as [`reserve`](Self::reserve),
    /// while retaining an explicitly signed capability such as coordinator.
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

    /// Atomically validates ancestry and name, mints the resident id, and persists identity.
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

    /// The name an operator launch that named none is given: the folder's own
    /// name when no resident holds it, otherwise `<folder> N` with the lowest
    /// N from 2 that none holds, so a freed number is handed out again.
    ///
    /// Read from the records this registry holds, so a caller that wants two
    /// concurrent launches to get different names must ask and reserve inside
    /// one transaction. `None` when the folder has no usable name of its own
    /// (the root, or one that is not UTF-8), and the caller falls back to the
    /// legacy derivation.
    pub fn default_resident_name(&self, dir: &Path) -> Option<String> {
        default_resident_name(dir, self.records.values().map(|r| r.name.as_str()))
    }

    /// Reserves a named resident under an id already durably chosen by its
    /// operation record. Repeating the exact reservation is idempotent; a
    /// different record at that id or name remains a hard refusal.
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

    /// Adopts an owner-authenticated native resident. The child id is always
    /// minted from the complete owner/session/native key; no caller-supplied
    /// model id is accepted. `admission` must consult the trusted tombstone
    /// authority for that key and fail closed. The durable native store will connect this seam; until then there is intentionally no
    /// production caller.
    pub fn adopt_native(
        &mut self,
        key: NativeKey,
        observation: NativeObservation,
        admission: impl FnOnce(&NativeKey) -> NativeAdmission,
    ) -> anyhow::Result<(String, u64)> {
        let parent = key.harness_session_id.clone();
        self.adopt_native_below(key, observation, &parent, admission)
    }

    /// Display metadata only: must not change a native binding or authority.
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

    /// Exact immediate parent is independent of the root execution owner.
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
        // A native child runs inside its owner's harness process, so it talks
        // to the same provider; its row says so as the owner's does.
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
            // Native records do not own an independent unit. An empty unit
            // prevents a caller from accidentally treating them as the owner
            // for a process-level operation.
            unit: String::new(),
            // These paths preserve owner ancestry and grouping only; native
            // file access still resolves through the execution owner.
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
    /// This is where the collision path can be driven deliberately: a test that
    /// waits for two random ten-hex suffixes to agree is a test that passes
    /// because they did not, which is not a check on anything.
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
            // The key and the record's own id are one string everywhere in this
            // file. Written rather than trusted: a builder that ignored the id
            // it was handed would file a record naming one resident under
            // another's reserved key, and every lookup afterwards reads the key.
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
                // Taken out again, so a failed reservation leaves this registry
                // holding exactly what the file does. Otherwise an id nothing
                // recorded would still be excluded from every later attempt in
                // this process, and the in-memory map would be a claim about a
                // file that never received it.
                self.records.remove(&model_id);
                return Err(ReserveError::Failed(err));
            }
            return Ok(model_id);
        }
        Err(ReserveError::Taken)
    }

    /// Forgets a resident entirely. Returns whether there was one.
    ///
    /// The record is the only thing that makes a model id mean anything to
    /// this daemon, so this is the last step of a `forget` and never the
    /// first: a trace whose record is gone is a file nothing references.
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

    /// Whether `generation` is still the activation current for this native
    /// conversation. Callers use this before accepting delayed native input,
    /// cancellation outcomes, or other generation-bound effects.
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

    /// Reserves the exact systemd policy and launch generation before the
    /// launcher can start a process. A desired policy is not effective and
    /// cannot authorize a child.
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

    /// Removes stale systemd authority when a record is relaunched through a
    /// launcher that cannot attest the mount policy.
    pub fn clear_launch_authority(&mut self, model_id: &str) -> anyhow::Result<()> {
        let rec = self
            .records
            .get_mut(model_id)
            .ok_or_else(|| anyhow::anyhow!("no resident {model_id} in the registry"))?;
        rec.execution.authority = AuthorityEvidence::default();
        self.save()
    }

    /// Promotes a launch candidate only when all evidence matches the current
    /// generation. An old shim, wrong revision, or unresolved harness sandbox
    /// leaves the effective policy unknown.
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

    /// Records how far the harness's transcript has been carried into the
    /// trace.
    ///
    /// Its own mutator rather than something [`apply`](Self::apply) writes: no
    /// lifecycle event decides this, and it moves when an import completes
    /// rather than when a record changes state. Written after the records are
    /// in the store, never before — a cursor that ran ahead of the store would
    /// silently lose the words it claimed to have carried, where one that lags
    /// costs a duplicate the next pick-up can be seen and reasoned about.
    pub fn set_import_cursor(
        &mut self,
        model_id: &str,
        cursor: ImportCursor,
    ) -> anyhow::Result<()> {
        self.with(model_id, move |r| r.imported_through = Some(cursor))
    }

    /// Records the last turn this tunnel watched from beginning to end.
    ///
    /// Its own mutator rather than something [`apply`](Self::apply) writes, for
    /// the reason [`set_import_cursor`](Self::set_import_cursor) has one: no
    /// lifecycle event decides this, and it moves when a harness finishes a
    /// turn rather than when a record changes state.
    ///
    /// Written when the turn *ends*, never when it starts: a turn still in
    /// flight has not been watched to its end, and recording it as the bound
    /// would exclude it from the import that is the only way its words can be
    /// recovered.
    pub fn set_last_seen_turn_id(&mut self, model_id: &str, turn_id: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| {
            r.last_seen_turn_id = Some(turn_id.to_string())
        })
    }

    /// Records the model the operator chose for this resident's harness.
    ///
    /// Its own mutator rather than something [`apply`](Self::apply) writes, for
    /// the reason [`set_import_cursor`](Self::set_import_cursor) has one: no
    /// lifecycle event decides this, and it moves when a switch is confirmed
    /// rather than when a record changes state.
    ///
    /// Written when the harness has *taken* the switch and never when one is
    /// asked for. A choice stored on the way out would be re-applied on every
    /// later relaunch of a session that refused it, so a tap the harness threw
    /// away would quietly become the terms of every turn after the next stop.
    pub fn set_harness_model(&mut self, model_id: &str, harness_model: &str) -> anyhow::Result<()> {
        self.with(model_id, |r| {
            r.harness_model = Some(harness_model.to_string())
        })
    }

    /// Records that this record's pick-up owes the trace the period a keyboard
    /// held, bounded below by the state this record is about to leave.
    ///
    /// **Called immediately before `apply(Launched)`, in the same transaction,
    /// and never after it.** The bound is the *current* `state_since` — when
    /// the session went down — and `apply` overwrites it. Reading it here
    /// rather than taking it from a caller is what makes that impossible to get
    /// wrong from the outside; and recording the debt before the state moves is
    /// what makes a process dying in between cost a duplicate rather than the
    /// whole held period.
    ///
    /// An obligation already owed is **kept, not replaced**, and its bound only
    /// ever moves earlier. The id stays with it, so a drain already carrying it
    /// across still clears the right thing, and the period it covers can only
    /// widen — a second pick-up cannot narrow a bound past words nothing has
    /// imported yet.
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

    /// Clears the owed import named, and reports whether it was there to clear.
    ///
    /// **By identity, never blind.** The import runs outside the registry
    /// transaction — it appends to the store and publishes, neither of which
    /// may happen inside one — so another process can record a fresh obligation
    /// while it runs, and clearing the field would drop a held period nothing
    /// had carried across.
    ///
    /// A record that has gone missing is not an error: a `forget` in another
    /// process outranks an import into the trace it removed.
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

    /// Restarts the window the reconciliation pass measures, without moving the
    /// record. For a caller whose event the machine had nothing to write: a
    /// relaunch of a record already `Starting` moves no state, so nothing
    /// stamps `state_since`, and the record would go into its launch carrying a
    /// stamp already past the deadline — which the pass then reads as a launch
    /// that never arrived while it is coming up.
    ///
    /// It names no state, so it cannot write one the machine forbids, which is
    /// what `apply` exists to guarantee. A caller that has a state to write has
    /// an event for it and gets this stamp from `apply` instead.
    pub fn touch_state(&mut self, model_id: &str, ts: u64) -> anyhow::Result<()> {
        self.with(model_id, |r| r.state_since = ts)
    }

    pub fn set_disk_bytes(&mut self, model_id: &str, bytes: u64) -> anyhow::Result<()> {
        self.with(model_id, |r| r.disk_bytes = bytes)
    }

    /// The `control` channel's `models` frame: the activity map itself.
    ///
    /// Returns [`Activity`] rather than loose JSON, so the shape is stated by
    /// the type both languages are written against instead of by this one
    /// literal and whatever the phone happened to cast it to. A row that
    /// dropped `last_activity`, or spelled `state` some other way, used to
    /// compile here and be caught — if at all — by a test in another crate
    /// reading the published frame back.
    ///
    /// `pending_approvals` is deliberately not set here. This function reads
    /// the registry and nothing else; how many requests a resident is blocked
    /// on belongs to the daemon's pending-approvals map, and
    /// `Trace::with_pending_approval_counts` folds it in on the same type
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

    /// The same one-snapshot row projection before the activity-map filter.
    /// Finished-child list and ids answers need hidden rows themselves, while
    /// `models_body` deliberately omits them from the broadcast map.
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
                    // The owner workspace for a native row, or the resident's
                    // work directory for an independent one. A native-reported
                    // cwd is not a security root and is not projected here.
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
                    // Only where there is something to explain. A row that
                    // carried an explicit null would make every reader handle
                    // a field that is absent from almost every row anyway, and
                    // the view has nothing to draw for it — which is why the
                    // field is skipped when serialized rather than nulled.
                    reason: r.reason.clone(),
                    pending_approvals: None,
                    // Absent here always. A context reading is the daemon's,
                    // not the registry's: it moves every turn, and a registry
                    // rewritten that often is a file the stop path depends on
                    // being loadable. It is merged on the way to the wire.
                    context_pct: None,
                    context_used: None,
                    context_window: None,
                    context_threshold_pct: None,
                    // Absent here for the reason the context fields above are:
                    // which model a harness reported running, and which it
                    // offers, is the daemon's in-memory news and not the
                    // registry's. Merged on the way to the wire.
                    harness_model: None,
                    harness_models: None,
                    // Unlike the reported model, who serves it is the record's:
                    // it was chosen at launch and does not move.
                    provider: r.provider,
                    // Absent here for the same reason again, and with one of
                    // its own: a stop in flight is a fact about the process
                    // that ordered the kill, and a record claiming a resident
                    // is on its way down is exactly what nothing could take
                    // back if that process died mid-kill. Merged on the way to
                    // the wire.
                    stopping: false,
                    stopping_note: None,
                    finished_children: 0,
                    failed_children: 0,
                    finished_generation: None,
                    // Read from the record rather than assumed: the map is
                    // where a row says which harness it is without anything
                    // having to open the session.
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

    /// Folds a batch of activity observations in with a single save. The
    /// daemon keeps `last_trace_ts` and `disk_bytes` in memory while traces
    /// are streaming and lands them here once per heartbeat tick: they only
    /// feed the activity map, and doing the file work per trace record put a
    /// whole-file rewrite on the path the heartbeat has to share.
    ///
    /// An observation for a model that is no longer in the registry is
    /// skipped rather than failing the batch — the others in it are unrelated.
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
        // Unique temporary, forced to disk, renamed over, owner-only — the
        // registry holds every project path, mandate path and session id, and
        // a torn or world-readable one is a defect on its own. See
        // `lockfile::write_replacing` for why each of those matters.
        // The committed dictation reader depends on this atomic replacement.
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

    /// The single mutator for an existing record's state. Runs the lifecycle
    /// machine over the event, writes whatever it decides, and stamps
    /// `state_since`.
    ///
    /// Nothing else moves a record: the two setters that named a target state
    /// directly are gone, and with them the guards their callers held over
    /// which states could receive their write. Those guards were copies of the
    /// transition table living where nothing checked them against it. Record
    /// construction and `migrate` still write `state`, on records this has
    /// never seen and no event describes.
    ///
    /// **Every write of `state` stamps `state_since`.** Reconciliation leaves
    /// a record alone until that stamp
    /// is old, so a state written with a stale one is examined the moment it
    /// lands: an exit recorded against a unit that has not finished stopping
    /// would be read as a record claiming down over a live unit and lifted
    /// straight back to `Running`, then settled again on the pass after. A
    /// mutator that writes `state` and not the stamp puts that flap on the
    /// activity map.
    ///
    /// Returns the state written, or `None` when the machine had nothing to say
    /// about this event in this state. A no-op writes nothing at all — not even
    /// the stamp, which reconciliation compares to detect an outcome that
    /// landed while it was probing.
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

    /// Applies an owner lifecycle event and records its exact native-child
    /// effects in the same Registry replacement. This is the one-shot CLI's
    /// durable bridge to the daemon-exclusive NativeStore: a crash after this
    /// save leaves both the owner's outcome and every affected child generation
    /// to be settled, without inferring the cause from `Stopped` later.
    pub fn apply_with_native_owner_outcome(
        &mut self,
        model_id: &str,
        ev: &crate::lifecycle::Event,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
    ) -> anyhow::Result<Option<ResidentState>> {
        self.apply_with_native_owner_outcome_for_intent(model_id, ev, outcome, None)
    }

    /// Applies an outcome while optionally requiring the exact hard Stop
    /// intent observed by the caller. The intent and generation check is
    /// repeated inside this same Registry transaction as the lifecycle write
    /// and child-debt creation, so a stale recovery observation cannot settle
    /// a replacement generation.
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

    /// Records `outcome` against every active native child of `model_id`'s
    /// current generation, without saving. Answers whether any debt was added.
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
                // The first confirmed outcome for this child generation wins.
                // Applying any owner outcome makes an active binding terminal
                // or detached, so a later outcome cannot supersede it.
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

    /// Puts back a record whose pick-up was refused with its unit confirmed
    /// gone: the state, label and `state_since` it had before the pick-up,
    /// and its launch authority, from `snapshot`. One stopped mark carrying
    /// `reason` is owed to the trace, after the pick-up's own mark, and the
    /// owner's `outcome` to its native children — all in one save, so a
    /// crash cannot leave the session relabelled as never started.
    ///
    /// The one writer of `state` besides [`Registry::apply`], deliberately:
    /// no event describes going back to where a record was, and the
    /// lifecycle machine's answer for a launch that never arrived is
    /// "Never started", which is wrong for a session with history. It moves
    /// only a record still `Starting`, which is what the refused pick-up
    /// left; anything else means another writer has moved it since.
    ///
    /// The owed import is kept: the held period it names happened whether or
    /// not the pick-up did.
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

    /// Persists a hard Stop's owner-generation intent before launcher I/O.
    /// The caller holds the local resident gate and cross-process lifecycle
    /// flock; the expected stamp prevents a stale pre-read from poisoning a
    /// replacement lifecycle.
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

    /// Removes only the exact unconfirmed hard Stop intent the caller read.
    /// A newer lifecycle stamp is never cleared by an old failed stop.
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

    /// Finishes exactly the debt the daemon read. NativeStore is changed
    /// first; this single Registry write then projects its actual state and
    /// clears the debt, making a replay after either crash boundary safe.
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
        // A debt for a generation that has since been replaced is obsolete;
        // it must neither affect the new generation nor strand its row.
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
            // Stop owns this exact lifecycle generation. Shim metadata and
            // trace may still be recorded by their callers, but this event
            // cannot invalidate the intent before its claimed fresh probe.
            return Ok(None);
        }
        let from = rec.state;
        let (state, reason) = match crate::lifecycle::next(from, ev) {
            Step::To(state, reason) => (state, reason),
            // The record keeps its state, its stamp and its place in the mark
            // queue, and gains only the sentence it was owed. Returning the
            // state it already holds is what tells the caller a write landed,
            // so the row is republished and the operator sees the reason
            // appear; `state_since` deliberately does not move, so a probe
            // running concurrently against this record is not invalidated by
            // an explanation that changed nothing it was reading.
            //
            // Raised only for a record that has no reason yet — the sweep
            // that raises it says so where it decides to ask.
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
        // A record loaded from an old registry can still carry the field
        // `state_since` replaced. Clearing it here keeps every mutator on the
        // same rule, so no reader has to know which one last touched a record.
        rec.legacy_declared_at = None;
        // The mark is owed by the transition, so it is recorded by whichever
        // process ran it, in the same read-modify-write and the same save as
        // the state itself. Nothing else can hold both: `handoff` and
        // `stop --interrupt` run in a different process from the daemon they
        // race with, and the registry file is the only state the two share, so
        // no mutex spans them. That is also why a stop's intent is written
        // before its kill rather than after, and the mark has to be on the same
        // side of that line as the intent it describes — written afterwards, a
        // kill that races the write loses it.
        //
        // A `Stay` reaches none of this. The queue therefore grows with
        // transitions, not with sweeps, which is what keeps it small.
        if let Some(mark) = crate::lifecycle::mark(from, ev, state) {
            let when = rec.state_since;
            let push_exit = confirms_a_live_end(rec, from, state);
            push_owed(
                model_id,
                rec,
                mark.kind,
                // The mark's own reason where the table gave it one, and
                // otherwise the reason `next` wrote onto the record. Without
                // this the trace would say a session stopped while the activity
                // map beside it said why — and the trace is the account, so an
                // explanation that exists and is left out of it is exactly the
                // hole this queue was built to close.
                mark.reason.or(reason).map(str::to_string),
                when,
                push_exit,
            );
        }
        Ok(Some(state))
    }

    /// Records that a command aimed at this record was refused at the wire and
    /// never acted on, so that the trace says so.
    ///
    /// **The same obligation the lifecycle marks use, on purpose.** A refusal
    /// can be performed by a process that must not write the trace — a one-shot
    /// CLI has its own per-process sequence cache and no dial loop — and, under
    /// the boundary's own division of labour, by a process that cannot even
    /// take this lock: `tunneld` is a system unit in another trust domain and
    /// reports what it refused over the link instead. Recording the debt here
    /// and paying it from the daemon is what makes both of those the same
    /// mechanism rather than two.
    ///
    /// It writes no state and raises no event, because nothing happened to the
    /// resident: a command was turned away before anything acted on it. The
    /// obligation carries the moment of the refusal, since there is no
    /// transition whose `state_since` it could borrow.
    ///
    /// **Answers whether there was a record to owe it against.** A session id
    /// that reached here came from a device, and a caller that wrote to
    /// `trace/<whatever arrived>` would let a malformed frame mint a durable
    /// channel file named by its own sender. `false` is not an error — a
    /// `forget` in another process outranks a note about the session it
    /// removed — but it does mean nothing was recorded, and the caller decides
    /// what that means.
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

    /// Strikes off exactly the obligations named, and reports how many went.
    ///
    /// **By identity, never by clearing the queue.** Whatever discharges a mark
    /// writes it outside the registry transaction — a store append and an outbox
    /// publish must not run inside one — so a different process can append
    /// between the read and this call, and a clear would drop a mark nothing had
    /// written. That is a lost record; the failure this trades for is a
    /// duplicated one.
    ///
    /// A record that has gone missing is not an error: a `forget` in another
    /// process outranks a footnote about the session it removed.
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

/// Appends one note this record owes the trace, dropping the oldest when the
/// queue is already full.
///
/// One place, so that everything the queue carries is bounded the same way. A
/// refusal is raised by whatever received the malformed frame, at whatever rate
/// that frame arrives, where a lifecycle mark is raised by a transition — so
/// the cap stopped being a formality the moment refusals joined the queue.
///
/// Drop-oldest, and say so. This file is reparsed on every heartbeat tick, so
/// it must not grow without bound, and when something has to go the oldest note
/// about a session is the one whose absence costs least.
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

/// Whether a transition confirms that a resident the operator launched has
/// ended: a live state reaching `stopped`. `stopped` is written only on
/// positive evidence — the launcher's word that the unit is gone, or the
/// harness's own exit — so reaching it is the confirmation. A launch that
/// never came up, or a handoff, is not a session ending under the operator,
/// and a native sub-agent never pushes: the operator is told when the parent
/// ends, not each of its children.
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
/// Sized for the two situations that actually accrue — a store refusing marker
/// writes, and CLI-only use while the daemon is down — rather than for ordinary
/// running, where the daemon drains within a reconciliation interval and the
/// queue is empty almost always. Every entry is small, and a record holding this
/// many is already a record whose oldest note has stopped being interesting.
pub const MARKS_OWED_CAP: usize = 64;

/// Brings a record written by an older control plane up to the current shape.
///
/// A handoff used to record its intent by writing `HandedOff` and a separate
/// timestamp, so one state stood for both a kill in flight and a completed
/// handover. The two are now separate states, and the old timestamp is the only
/// thing in an old file that distinguishes them.
///
/// Gated on `state_since` being unset, not merely on the old field being
/// present. Nothing writes `declared_at` any more, so a record carrying one
/// can only have come from a file predating `state_since`, which necessarily
/// has `state_since == 0` — the gate is redundant and free. It is kept because
/// it states the population this conversion is for: a record stamped by the
/// current code is already in the current shape, and reinterpreting its state
/// on the strength of a field it never wrote would be a guess.
///
/// `last_trace_ts` stands in for a missing `state_since`. It is wrong in the
/// direction of older, never newer, for any record whose resident spoke before
/// it went down — which biases the sweeps towards examining a stale record
/// rather than towards leaving it stuck.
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
        // This legacy bit used to be an authorization promise. It is accepted
        // from stored rows for compatibility, but is neither retained nor
        // projected as authority.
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
        // Existing named records are also made unique without refusing to load.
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
    // Clipped from the end and re-trimmed, so a cut that lands after a space
    // does not leave one dangling before the number.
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
    // The suffix is kept whole and the folder's name gives way to it.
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

/// Resolve each existing path component before interpreting the next one, so
/// a later `..` is applied to the symlink target rather than its textual
/// parent. Once a path component is missing, retain an absolute suffix below
/// the deepest resolved ancestor. Reservations and migrations persist this in
/// `dir`, so later removal cannot make the key fall back to an alias.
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

/// How many random bytes tell apart two residents whose directories give the
/// same stem.
///
/// Five, so the suffix is ten hex characters. It was two, and two is not a
/// margin: a hundred launches under one stem collide about seven times in a
/// hundred. A collision is not a cosmetic clash of labels, because the id is
/// also the systemd unit name and the trace channel — the second resident
/// writes into the first one's transcript, a stop aims at whichever unit the
/// name now resolves to, and an irreversible `forget` destroys a transcript
/// nobody asked to lose. Five bytes puts the same hundred launches at roughly
/// one chance in two hundred million, and keeps the id short enough to read off
/// a phone.
pub const ID_SUFFIX_BYTES: usize = 5;

/// The longest stem a minted id carries. A directory name has no such bound, so
/// this is what yields.
///
/// The id travels as a systemd unit name, as a trace channel name, and as a key
/// a phone may name in a frame — and that last one is bounded by the tunnel,
/// which refuses an id past a ceiling of its own rather than storing one per
/// enrolled device without limit. A stem cut here is still recognisable beside
/// the directory the activity map shows in full, and the suffix that
/// distinguishes two residents is never the part that is cut.
const MAX_STEM_LEN: usize = 48;

/// The longest id minting can produce: a capped stem, the separator, and the
/// suffix in hex.
pub const MAX_MINTED_ID_LEN: usize = MAX_STEM_LEN + 1 + 2 * ID_SUFFIX_BYTES;

/// How many suffixes [`Registry::reserve`] will try before giving up. Reaching
/// the end means the registry holds every one of that many random ids under a
/// single stem, which is not a state this can actually be in — the bound is
/// here so a defect upstream cannot become an unbounded loop under the lock
/// every other writer is waiting on.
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

/// `<dirname>-<10 hex>` — stable enough to recognise, short enough for a phone.
///
/// The id becomes the resident's unit name, and a unit name is held to a narrow
/// character set: a directory called `My Project` or `web*` would otherwise
/// produce a name that is rejected before launch, so an ordinary project
/// directory would be unusable. The directory name is therefore sanitised here
/// rather than passed through; the random suffix still keeps two residents in
/// one directory apart, including after sanitising collapses two different
/// names to the same stem.
///
/// This shapes an id and nothing more, and it holds **neither** of the two
/// guarantees that make an id safe to launch under. It does not ask whether the
/// id is free — that is not a question a pure function can answer. And it does
/// not fix the suffix's width: `suffix` is any slice, so a caller can shape an
/// id from one byte, which is a collision waiting to happen. Both guarantees
/// belong to [`Registry::reserve`], which checks the id against the registry
/// under the lock and takes its suffix from `[u8; ID_SUFFIX_BYTES]`. This
/// function exists so a test can name an exact id and so the stem's sanitising
/// can be exercised without a registry; a caller minting an id for a real
/// resident wants `reserve`.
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
/// The cut is trimmed of a trailing separator afterwards, because a cut landing
/// on one produces `name--0011223344`, which reads as an empty component rather
/// than as a shortened name. Every character in a sanitised stem is ASCII, so
/// the cut is always on a character boundary, and a sanitised stem never begins
/// with `-`, so trimming cannot empty it.
fn cap_stem(stem: &str) -> &str {
    if stem.len() <= MAX_STEM_LEN {
        return stem;
    }
    stem[..MAX_STEM_LEN].trim_end_matches('-')
}

/// One suffix's worth of randomness.
fn random_suffix() -> [u8; ID_SUFFIX_BYTES] {
    use rand::Rng as _;
    rand::thread_rng().gen()
}

/// An identity for one obligation, unique enough that a drain can remove
/// exactly what it discharged.
///
/// Random rather than derived from the transition. Two transitions of one
/// record can land in the same millisecond, and they are appended by different
/// processes that share nothing but the file — so neither a timestamp nor a
/// per-process counter can promise to tell two obligations apart.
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
        // The same set `validate_unit_name` accepts, `@` included in what it
        // maps away: a stem that keeps one produces a unit name systemd reads
        // as a template instance, which is refused before launch — so a
        // project directory with an `@` in its name would be unusable.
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
