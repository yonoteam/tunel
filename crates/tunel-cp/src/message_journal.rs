//! Durable journal of coordinator messages, appended to at each outcome
//! transition.
//!
//! A pending entry is written to disk before `append_pending` returns its
//! dispatch identity. Recovery can therefore settle the entry's outcome without
//! treating the stored text as permission to send it again.

use crate::lockfile;
use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const FILE_NAME: &str = "coordinator-messages.json";
const FILE_VERSION: u16 = 2;
const PREVIOUS_FILE_VERSION: u16 = 1;
pub const MESSAGE_OUTCOME_DEADLINE: Duration = Duration::from_secs(20);
pub const PROJECTION_RECEIPT_VERSION: u16 = 1;
pub const MAX_COORDINATOR_MESSAGE_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COORDINATOR_MESSAGE_RECORDS: usize = 4_096;
pub const MAX_COORDINATOR_PARTICIPANT_TOMBSTONES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageJournalLimits {
    pub max_bytes: usize,
    pub max_records: usize,
    pub max_tombstones: usize,
}

impl Default for MessageJournalLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_COORDINATOR_MESSAGE_JOURNAL_BYTES,
            max_records: MAX_COORDINATOR_MESSAGE_RECORDS,
            max_tombstones: MAX_COORDINATOR_PARTICIPANT_TOMBSTONES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageDirection {
    CoordinatorToResident,
    ResidentToCoordinator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageOutcome {
    Pending,
    TransportAccepted,
    HarnessAccepted,
    /// The text was written to the recipient's harness, which has no way to
    /// acknowledge it. Terminal: no later outcome is reported.
    Delivered,
    Refused,
    Unknown,
}

impl MessageOutcome {
    /// The match is exhaustive on purpose, so a new outcome cannot be added
    /// without deciding here whether a sender stops waiting on it.
    pub fn terminal(self) -> bool {
        match self {
            Self::Pending | Self::TransportAccepted => false,
            Self::HarnessAccepted | Self::Delivered | Self::Refused | Self::Unknown => true,
        }
    }
}

fn outcome_transition_allowed(current: MessageOutcome, next: MessageOutcome) -> bool {
    matches!(
        (current, next),
        (MessageOutcome::Pending, MessageOutcome::TransportAccepted)
            | (MessageOutcome::Pending, MessageOutcome::Refused)
            | (MessageOutcome::Pending, MessageOutcome::Unknown)
            | (
                MessageOutcome::TransportAccepted,
                MessageOutcome::HarnessAccepted
            )
            | (MessageOutcome::TransportAccepted, MessageOutcome::Delivered)
            | (MessageOutcome::TransportAccepted, MessageOutcome::Refused)
            | (MessageOutcome::TransportAccepted, MessageOutcome::Unknown)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeTransitionResult {
    Applied,
    Unchanged,
    LateIgnored,
}

/// Recovery information. It deliberately contains no message text or dispatch
/// token, so it can settle an outcome but cannot be used to send the input
/// again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeReconciliation {
    pub message_id: String,
    pub exchange_id: String,
    pub outcome: MessageOutcome,
    pub created_at_ms: u64,
}

/// One trace record that a participant is missing for one outcome stage. It
/// is derived from the journal's history and receipts, never from scanning a
/// trace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageProjection {
    pub participant_id: String,
    pub message_id: String,
    pub projection_id: String,
    pub exchange_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub recipient_id: String,
    pub recipient_name: String,
    pub direction: MessageDirection,
    pub timestamp_ms: u64,
    pub text: String,
    pub stage: MessageOutcome,
}

/// A token stating that a retired resident's trace may be deleted, because
/// every surviving participant has a durable receipt for every affected stage.
/// Only [`MessageJournal::trace_deletion_ready`] can construct it.
///
/// ```compile_fail
/// let _ = tunel_cp::message_journal::TraceDeletionReady {
///     participant_id: "retired".into(),
///     journal_revision: "complete".into(),
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceDeletionReady {
    participant_id: String,
    control_dir: std::path::PathBuf,
    journal_revision: String,
}

impl TraceDeletionReady {
    pub(crate) fn applies_to(&self, participant_id: &str, control_dir: &std::path::Path) -> bool {
        self.participant_id == participant_id
            && self.control_dir == control_dir
            && self.journal_revision.len() == 64
            && self
                .journal_revision
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
    }

    pub(crate) fn journal_revision(&self) -> &str {
        &self.journal_revision
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMessageContext {
    pub virtual_resident_id: String,
    pub execution_owner_id: String,
    pub owner_epoch: String,
    pub run_generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDraft {
    pub exchange_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub recipient_id: String,
    pub recipient_name: String,
    pub direction: MessageDirection,
    pub created_at_ms: u64,
    pub text: String,
    pub native_context: Option<NativeMessageContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeTransition {
    pub outcome: MessageOutcome,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionReceipt {
    pub version: u16,
    pub participant_id: String,
    pub outcome: MessageOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageRecord {
    pub message_id: String,
    pub exchange_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub recipient_id: String,
    pub recipient_name: String,
    pub direction: MessageDirection,
    pub created_at_ms: u64,
    pub text: String,
    #[serde(default)]
    projection_secret: String,
    /// True from the append until just before the text is first written to
    /// the recipient's socket, and only while the outcome is `pending`. While
    /// it is true the text was certainly never sent, so an attempt that is
    /// still pending at its deadline (after a crash, say) settles `refused`
    /// rather than `unknown`. Absent reads as false: an entry written before
    /// this field existed may have been sent, and keeps the uncertain outcome.
    /// It is cleared on every outcome change, so it is stored only on entries
    /// still pending before their dispatch.
    #[serde(default, skip_serializing_if = "is_false")]
    undispatched: bool,
    pub outcome: MessageOutcome,
    pub outcome_history: Vec<OutcomeTransition>,
    pub native_context: Option<NativeMessageContext>,
    pub projection_receipts: Vec<ProjectionReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageFile {
    version: u16,
    messages: Vec<MessageRecord>,
    retired_participants: Vec<String>,
}

impl Default for MessageFile {
    fn default() -> Self {
        Self {
            version: FILE_VERSION,
            messages: Vec::new(),
            retired_participants: Vec::new(),
        }
    }
}

pub struct MessageJournal {
    path: PathBuf,
    _lock: lockfile::FileLock,
    file: Mutex<MessageFile>,
    limits: MessageJournalLimits,
}

impl MessageJournal {
    pub fn path_under_store(store_dir: &Path) -> PathBuf {
        store_dir.join("control").join(FILE_NAME)
    }

    pub fn open(store_dir: &Path) -> anyhow::Result<Self> {
        Self::open_with_limits_internal(store_dir, MessageJournalLimits::default())
    }

    pub(crate) fn open_with_limits(
        store_dir: &Path,
        limits: MessageJournalLimits,
    ) -> anyhow::Result<Self> {
        Self::open_with_limits_internal(store_dir, limits)
    }

    fn open_with_limits_internal(
        store_dir: &Path,
        limits: MessageJournalLimits,
    ) -> anyhow::Result<Self> {
        let control = crate::native::control_dir(store_dir)?;
        let path = control.join(FILE_NAME);
        let held = lockfile::exclusive(&lockfile::sibling(&path, ".lock"), true)?;
        let mut file = match read_bounded(&path, limits.max_bytes, "coordinator message journal") {
            Ok(bytes) => serde_json::from_slice::<MessageFile>(&bytes)
                .context("decode coordinator message journal")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => MessageFile::default(),
            Err(error) => return Err(error.into()),
        };
        if file.version == PREVIOUS_FILE_VERSION {
            // Version 1 receipts relied on a structural marker in the trace.
            // They are dropped and every secret is regenerated before the
            // version 2 journal is saved. Recovery then appends authenticated
            // projection ids instead of trusting any existing trace text.
            file.version = FILE_VERSION;
            for message in &mut file.messages {
                message.projection_secret = fresh_projection_secret();
                message.projection_receipts.clear();
            }
            save(&path, &file, limits).context("upgrade coordinator message projection proofs")?;
        }
        validate_file(&file, limits)?;
        Ok(Self {
            path,
            _lock: held,
            file: Mutex::new(file),
            limits,
        })
    }

    pub fn append_pending(&mut self, draft: MessageDraft) -> anyhow::Result<MessageRecord> {
        validate_draft(&draft)?;
        let mut file = self.file.lock().expect("message journal");
        if file
            .retired_participants
            .iter()
            .any(|retired| retired == &draft.sender_id || retired == &draft.recipient_id)
        {
            bail!("message participant is retired");
        }
        let mut candidate = file.clone();
        let message_id = loop {
            let id = format!("message-{}", hex::encode(rand::random::<[u8; 16]>()));
            if id != draft.exchange_id
                && candidate
                    .messages
                    .iter()
                    .all(|message| message.message_id != id)
            {
                break id;
            }
        };
        let record = MessageRecord {
            message_id,
            exchange_id: draft.exchange_id,
            sender_id: draft.sender_id,
            sender_name: draft.sender_name,
            recipient_id: draft.recipient_id,
            recipient_name: draft.recipient_name,
            direction: draft.direction,
            created_at_ms: draft.created_at_ms,
            text: draft.text,
            projection_secret: fresh_projection_secret(),
            undispatched: true,
            outcome: MessageOutcome::Pending,
            outcome_history: vec![OutcomeTransition {
                outcome: MessageOutcome::Pending,
                at_ms: draft.created_at_ms,
            }],
            native_context: draft.native_context,
            projection_receipts: Vec::new(),
        };
        candidate.messages.push(record.clone());
        save(&self.path, &candidate, self.limits)?;
        *file = candidate;
        Ok(record)
    }

    pub fn get(&self, message_id: &str) -> anyhow::Result<Option<MessageRecord>> {
        Ok(self
            .file
            .lock()
            .expect("message journal")
            .messages
            .iter()
            .find(|message| message.message_id == message_id)
            .cloned())
    }

    #[cfg(feature = "testing")]
    pub fn reserved_capacity_bytes_for_test(&self) -> usize {
        serde_json::to_vec(&reserved_capacity_file(
            &self.file.lock().expect("message journal"),
        ))
        .expect("reserved message journal serializes")
        .len()
    }

    /// A read-only tombstone check for admission paths. `append_pending`
    /// remains the only writer of new entries.
    pub fn participant_is_retired(&self, participant_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .file
            .lock()
            .expect("message journal")
            .retired_participants
            .iter()
            .any(|retired| retired == participant_id))
    }

    /// Records, durably, that the text may be about to reach the recipient.
    /// Call it once, immediately before the first socket write. It fails
    /// unless the entry is still pending with no dispatch started, so a second
    /// dispatch of the same entry, or one after recovery has settled it,
    /// fails before any byte is written.
    pub fn mark_dispatch_started(&mut self, message_id: &str) -> anyhow::Result<()> {
        let mut file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        let message = candidate
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .with_context(|| format!("unknown message id {message_id}"))?;
        if message.outcome != MessageOutcome::Pending || !message.undispatched {
            bail!("message dispatch already started or the message is settled");
        }
        message.undispatched = false;
        save(&self.path, &candidate, self.limits)?;
        *file = candidate;
        Ok(())
    }

    pub fn transition_outcome(
        &mut self,
        message_id: &str,
        next: MessageOutcome,
        at_ms: u64,
    ) -> anyhow::Result<OutcomeTransitionResult> {
        let mut file = self.file.lock().expect("message journal");
        let message = file
            .messages
            .iter()
            .find(|message| message.message_id == message_id)
            .with_context(|| format!("unknown message id {message_id}"))?;
        let current = message.outcome;
        let created_at_ms = message.created_at_ms;
        let last_transition_at_ms = message
            .outcome_history
            .last()
            .expect("validated messages have an initial outcome")
            .at_ms;
        if at_ms < last_transition_at_ms {
            bail!("message outcome evidence is earlier than the durable history");
        }

        if !current.terminal() && outcome_deadline_reached(created_at_ms, at_ms) {
            let mut candidate = file.clone();
            let message = candidate
                .messages
                .iter_mut()
                .find(|message| message.message_id == message_id)
                .expect("message checked in current file");
            let expired = expired_outcome(message);
            settle(message, expired, at_ms);
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
            return Ok(if next == expired {
                OutcomeTransitionResult::Applied
            } else {
                OutcomeTransitionResult::LateIgnored
            });
        }
        if current == next {
            return Ok(OutcomeTransitionResult::Unchanged);
        }
        if current.terminal() {
            return Ok(OutcomeTransitionResult::LateIgnored);
        }
        if !outcome_transition_allowed(current, next) {
            bail!("invalid message outcome transition {current:?} -> {next:?}");
        }
        if next == MessageOutcome::TransportAccepted
            && file
                .messages
                .iter()
                .any(|message| message.message_id == message_id && message.undispatched)
        {
            // A transport outcome is evidence of a write, and every write is
            // preceded by `mark_dispatch_started`. Refusing it here keeps a
            // dispatch path from writing without the marker, which a crash
            // would otherwise recover as a refusal of text that was sent.
            bail!("message transport cannot be accepted before its dispatch is marked");
        }

        let mut candidate = file.clone();
        let message = candidate
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .expect("message checked in current file");
        settle(message, next, at_ms);
        save(&self.path, &candidate, self.limits)?;
        *file = candidate;
        Ok(OutcomeTransitionResult::Applied)
    }

    /// Settles expired attempts to `unknown` and returns correlation data for
    /// the attempts still waiting for a harness outcome. The returned type has
    /// no text field and cannot be used to dispatch a message.
    pub fn reconciliation_work(
        &mut self,
        now_ms: u64,
    ) -> anyhow::Result<Vec<OutcomeReconciliation>> {
        let mut file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        let mut changed = false;
        for message in &mut candidate.messages {
            if !message.outcome.terminal()
                && outcome_deadline_reached(message.created_at_ms, now_ms)
            {
                let expired = expired_outcome(message);
                settle(message, expired, now_ms);
                changed = true;
            }
        }
        if changed {
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
        }
        Ok(file
            .messages
            .iter()
            .filter(|message| !message.outcome.terminal())
            .map(|message| OutcomeReconciliation {
                message_id: message.message_id.clone(),
                exchange_id: message.exchange_id.clone(),
                outcome: message.outcome,
                created_at_ms: message.created_at_ms,
            })
            .collect())
    }

    /// Returns the trace records each participant is missing for each durable
    /// outcome stage.
    pub fn projection_work(&self) -> anyhow::Result<Vec<MessageProjection>> {
        let file = self.file.lock().expect("message journal");
        let retired: HashSet<&str> = file
            .retired_participants
            .iter()
            .map(String::as_str)
            .collect();
        let mut work = Vec::new();
        for message in &file.messages {
            for transition in &message.outcome_history {
                for participant_id in [&message.sender_id, &message.recipient_id] {
                    if retired.contains(participant_id.as_str())
                        || message.projection_receipts.iter().any(|receipt| {
                            receipt.participant_id == *participant_id
                                && receipt.outcome == transition.outcome
                        })
                    {
                        continue;
                    }
                    work.push(MessageProjection {
                        participant_id: participant_id.clone(),
                        message_id: message.message_id.clone(),
                        projection_id: derive_projection_id(
                            &message.projection_secret,
                            participant_id,
                            transition.outcome,
                        ),
                        exchange_id: message.exchange_id.clone(),
                        sender_id: message.sender_id.clone(),
                        sender_name: message.sender_name.clone(),
                        recipient_id: message.recipient_id.clone(),
                        recipient_name: message.recipient_name.clone(),
                        direction: message.direction,
                        timestamp_ms: transition.at_ms,
                        text: message.text.clone(),
                        stage: transition.outcome,
                    });
                }
            }
        }
        Ok(work)
    }

    /// Marks one trace write complete. The receipt is stored per participant
    /// and outcome stage, so the sender's receipt never counts for the
    /// recipient, or the reverse.
    pub fn record_projection_receipt(
        &mut self,
        message_id: &str,
        participant_id: &str,
        outcome: MessageOutcome,
        version: u16,
    ) -> anyhow::Result<bool> {
        if version != PROJECTION_RECEIPT_VERSION {
            bail!("unsupported message projection receipt version {version}");
        }
        let mut file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        let message = candidate
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .with_context(|| format!("unknown message id {message_id}"))?;
        if participant_id != message.sender_id && participant_id != message.recipient_id {
            bail!("projection receipt participant is not part of the message");
        }
        if file
            .retired_participants
            .iter()
            .any(|retired| retired == participant_id)
        {
            bail!("cannot project a message to a retired participant");
        }
        if !message
            .outcome_history
            .iter()
            .any(|transition| transition.outcome == outcome)
        {
            bail!("projection receipt names an outcome stage not in the journal");
        }
        if message
            .projection_receipts
            .iter()
            .any(|receipt| receipt.participant_id == participant_id && receipt.outcome == outcome)
        {
            return Ok(false);
        }
        message.projection_receipts.push(ProjectionReceipt {
            version,
            participant_id: participant_id.into(),
            outcome,
        });
        save(&self.path, &candidate, self.limits)?;
        *file = candidate;
        Ok(true)
    }

    /// Tombstones one participant and settles its unresolved attempts to
    /// `unknown` in the same durable replacement. The caller can then project
    /// those stages to surviving participants before deleting the trace.
    pub fn retire_participant(
        &mut self,
        participant_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<Vec<String>> {
        if participant_id.is_empty() {
            bail!("retired message participant id must not be empty");
        }
        let mut file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        let mut changed = false;
        if !candidate
            .retired_participants
            .iter()
            .any(|retired| retired == participant_id)
        {
            candidate.retired_participants.push(participant_id.into());
            changed = true;
        }
        for message in &mut candidate.messages {
            if (message.sender_id == participant_id || message.recipient_id == participant_id)
                && !message.outcome.terminal()
            {
                settle(message, MessageOutcome::Unknown, at_ms);
                changed = true;
            }
        }
        if changed {
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
        }
        Ok(file
            .messages
            .iter()
            .filter(|message| {
                (message.sender_id == participant_id || message.recipient_id == participant_id)
                    && message.outcome == MessageOutcome::Unknown
            })
            .map(|message| message.message_id.clone())
            .collect())
    }

    pub(crate) fn retire_participants(
        &mut self,
        participant_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        if participant_ids.iter().any(String::is_empty) {
            bail!("retired message participant id must not be empty");
        }
        let retired = participant_ids.iter().collect::<HashSet<_>>();
        let mut file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        let mut changed = false;
        for participant_id in participant_ids {
            if !candidate
                .retired_participants
                .iter()
                .any(|known| known == participant_id)
            {
                candidate.retired_participants.push(participant_id.clone());
                changed = true;
            }
        }
        for message in &mut candidate.messages {
            if (retired.contains(&message.sender_id) || retired.contains(&message.recipient_id))
                && !message.outcome.terminal()
            {
                settle(message, MessageOutcome::Unknown, at_ms);
                changed = true;
            }
        }
        if changed {
            save(&self.path, &candidate, self.limits)?;
            *file = candidate;
        }
        Ok(())
    }

    /// Checks that the retirement tombstone and any required `Unknown` stages
    /// fit within the journal's limits, before the control plane writes the
    /// irreversible `Retiring` tombstone. `retire_participant` repeats the check
    /// when it writes.
    pub fn ensure_retirement_capacity(
        &self,
        participant_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<()> {
        let file = self.file.lock().expect("message journal");
        if file
            .retired_participants
            .iter()
            .any(|retired| retired == participant_id)
        {
            return Ok(());
        }
        let mut candidate = file.clone();
        candidate
            .retired_participants
            .push(participant_id.to_owned());
        for message in &mut candidate.messages {
            if (message.sender_id == participant_id || message.recipient_id == participant_id)
                && !message.outcome.terminal()
            {
                settle(message, MessageOutcome::Unknown, at_ms);
            }
        }
        validate_candidate(&candidate, self.limits)
    }

    pub(crate) fn ensure_retirement_capacity_many(
        &self,
        participant_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        if participant_ids.iter().any(String::is_empty) {
            bail!("retired message participant id must not be empty");
        }
        let retired = participant_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let file = self.file.lock().expect("message journal");
        let mut candidate = file.clone();
        for participant_id in participant_ids {
            if !candidate
                .retired_participants
                .iter()
                .any(|known| known == participant_id)
            {
                candidate.retired_participants.push(participant_id.clone());
            }
        }
        for message in &mut candidate.messages {
            if (retired.contains(message.sender_id.as_str())
                || retired.contains(message.recipient_id.as_str()))
                && !message.outcome.terminal()
            {
                settle(message, MessageOutcome::Unknown, at_ms);
            }
        }
        validate_candidate(&candidate, self.limits)
    }

    /// Returns a `TraceDeletionReady` token only after the retirement tombstone
    /// and every trace record needed by surviving participants are durable.
    pub fn trace_deletion_ready(
        &self,
        participant_id: &str,
    ) -> anyhow::Result<Option<TraceDeletionReady>> {
        let file = self.file.lock().expect("message journal");
        if !file
            .retired_participants
            .iter()
            .any(|retired| retired == participant_id)
        {
            return Ok(None);
        }

        let retired: HashSet<&str> = file
            .retired_participants
            .iter()
            .map(String::as_str)
            .collect();
        let affected: Vec<&MessageRecord> = file
            .messages
            .iter()
            .filter(|message| {
                message.sender_id == participant_id || message.recipient_id == participant_id
            })
            .collect();
        for message in &affected {
            if !message.outcome.terminal() {
                return Ok(None);
            }
            for transition in &message.outcome_history {
                for survivor in [&message.sender_id, &message.recipient_id] {
                    if survivor == participant_id || retired.contains(survivor.as_str()) {
                        continue;
                    }
                    let receipt_exists = message.projection_receipts.iter().any(|receipt| {
                        receipt.version == PROJECTION_RECEIPT_VERSION
                            && receipt.participant_id == *survivor
                            && receipt.outcome == transition.outcome
                    });
                    if !receipt_exists {
                        return Ok(None);
                    }
                }
            }
        }

        let mut affected_participants = BTreeSet::from([participant_id]);
        for message in &affected {
            affected_participants.insert(message.sender_id.as_str());
            affected_participants.insert(message.recipient_id.as_str());
        }
        let relevant_retired: Vec<&str> = file
            .retired_participants
            .iter()
            .map(String::as_str)
            .filter(|retired_id| affected_participants.contains(retired_id))
            .collect();
        let revision =
            serde_json::to_vec(&(FILE_VERSION, participant_id, &affected, relevant_retired))?;
        let journal_revision = hex::encode(Sha256::digest(revision));
        Ok(Some(TraceDeletionReady {
            participant_id: participant_id.into(),
            control_dir: self
                .path
                .parent()
                .expect("message journal resides in a control directory")
                .to_path_buf(),
            journal_revision,
        }))
    }
}

fn validate_draft(draft: &MessageDraft) -> anyhow::Result<()> {
    if draft.exchange_id.is_empty()
        || draft.sender_id.is_empty()
        || draft.recipient_id.is_empty()
        || draft.sender_id == draft.recipient_id
    {
        bail!("message requires distinct exchange participants");
    }
    if let Some(native) = &draft.native_context {
        if native.virtual_resident_id != draft.sender_id
            && native.virtual_resident_id != draft.recipient_id
        {
            bail!("native message context must identify a participant");
        }
        if native.execution_owner_id.is_empty()
            || native.owner_epoch.is_empty()
            || native.run_generation.is_empty()
        {
            bail!("native message context is incomplete");
        }
    }
    Ok(())
}

/// The outcome an entry still unsettled at its deadline is given: `refused`
/// when its dispatch never started, and `unknown` when the text may have been
/// sent.
fn expired_outcome(message: &MessageRecord) -> MessageOutcome {
    if message.outcome == MessageOutcome::Pending && message.undispatched {
        MessageOutcome::Refused
    } else {
        MessageOutcome::Unknown
    }
}

/// Every outcome change ends the window in which
/// `undispatched` means anything, so it is cleared here.
fn settle(message: &mut MessageRecord, outcome: MessageOutcome, at_ms: u64) {
    message.undispatched = false;
    message.outcome = outcome;
    message
        .outcome_history
        .push(OutcomeTransition { outcome, at_ms });
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn outcome_deadline_reached(created_at_ms: u64, evidence_at_ms: u64) -> bool {
    created_at_ms
        .checked_add(MESSAGE_OUTCOME_DEADLINE.as_millis() as u64)
        .is_some_and(|deadline_ms| evidence_at_ms >= deadline_ms)
}

fn fresh_projection_secret() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

fn valid_projection_secret(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn derive_projection_id(secret: &str, participant_id: &str, stage: MessageOutcome) -> String {
    let material = serde_json::to_vec(&(secret, participant_id, stage))
        .expect("projection identity components serialize");
    format!("projection-{}", hex::encode(Sha256::digest(material)))
}

fn validate_file(file: &MessageFile, limits: MessageJournalLimits) -> anyhow::Result<()> {
    if file.version != FILE_VERSION {
        bail!(
            "unsupported coordinator message journal version {}",
            file.version
        );
    }
    if file.messages.len() > limits.max_records {
        bail!("coordinator message journal exceeds its record limit");
    }
    if file.retired_participants.len() > limits.max_tombstones {
        bail!("coordinator message journal exceeds its participant tombstone limit");
    }
    let mut message_ids = HashSet::new();
    let mut retired = HashSet::new();
    for participant in &file.retired_participants {
        if participant.is_empty() || !retired.insert(participant.as_str()) {
            bail!("invalid or duplicate retired message participant");
        }
    }
    for message in &file.messages {
        let mut receipt_keys = HashSet::new();
        let history_is_valid = message.outcome_history.first().is_some_and(|first| {
            first.outcome == MessageOutcome::Pending && first.at_ms == message.created_at_ms
        }) && message.outcome_history.windows(2).all(|pair| {
            outcome_transition_allowed(pair[0].outcome, pair[1].outcome)
                && pair[0].at_ms <= pair[1].at_ms
        }) && message
            .outcome_history
            .last()
            .is_some_and(|last| last.outcome == message.outcome);
        if message.message_id.is_empty()
            || message.message_id == message.exchange_id
            || message.exchange_id.is_empty()
            || message.sender_id.is_empty()
            || message.recipient_id.is_empty()
            || message.sender_id == message.recipient_id
            || !message_ids.insert(message.message_id.as_str())
            || !valid_projection_secret(&message.projection_secret)
            || !history_is_valid
            || (message.undispatched && message.outcome != MessageOutcome::Pending)
            || ((retired.contains(message.sender_id.as_str())
                || retired.contains(message.recipient_id.as_str()))
                && !message.outcome.terminal())
        {
            bail!("invalid or ambiguous coordinator message history");
        }
        let draft = MessageDraft {
            exchange_id: message.exchange_id.clone(),
            sender_id: message.sender_id.clone(),
            sender_name: message.sender_name.clone(),
            recipient_id: message.recipient_id.clone(),
            recipient_name: message.recipient_name.clone(),
            direction: message.direction,
            created_at_ms: message.created_at_ms,
            text: message.text.clone(),
            native_context: message.native_context.clone(),
        };
        validate_draft(&draft)?;
        for receipt in &message.projection_receipts {
            if receipt.version != PROJECTION_RECEIPT_VERSION
                || (receipt.participant_id != message.sender_id
                    && receipt.participant_id != message.recipient_id)
                || !message
                    .outcome_history
                    .iter()
                    .any(|transition| transition.outcome == receipt.outcome)
                || !receipt_keys.insert((receipt.participant_id.as_str(), receipt.outcome))
            {
                bail!("invalid or ambiguous message projection receipt");
            }
        }
    }
    Ok(())
}

fn save(path: &Path, file: &MessageFile, limits: MessageJournalLimits) -> anyhow::Result<()> {
    validate_candidate(file, limits)?;
    let text = serde_json::to_string(file)?;
    lockfile::write_replacing(path, &text)?;
    Ok(())
}

fn validate_candidate(file: &MessageFile, limits: MessageJournalLimits) -> anyhow::Result<()> {
    validate_file(file, limits)?;
    let text = serde_json::to_string(file)?;
    if text.len() > limits.max_bytes {
        bail!("coordinator message journal byte limit exceeded");
    }
    let reserved = serde_json::to_vec(&reserved_capacity_file(file))?;
    if reserved.len() > limits.max_bytes {
        bail!("coordinator message journal has no capacity for future outcomes and projections");
    }
    Ok(())
}

/// Every unsettled message is reserved as if it will end `harness-accepted`,
/// the longest terminal word. A message that ends `delivered` instead writes
/// one stage of the same count and fewer bytes, so the reservation still
/// covers it.
fn reserved_capacity_file(file: &MessageFile) -> MessageFile {
    let mut reserved = file.clone();
    for message in &mut reserved.messages {
        let mut stages = message
            .outcome_history
            .iter()
            .map(|transition| transition.outcome)
            .collect::<Vec<_>>();
        match message.outcome {
            MessageOutcome::Pending => {
                if !stages.contains(&MessageOutcome::TransportAccepted) {
                    stages.push(MessageOutcome::TransportAccepted);
                }
                if !stages.contains(&MessageOutcome::HarnessAccepted) {
                    stages.push(MessageOutcome::HarnessAccepted);
                }
                message.outcome = MessageOutcome::HarnessAccepted;
            }
            MessageOutcome::TransportAccepted => {
                if !stages.contains(&MessageOutcome::HarnessAccepted) {
                    stages.push(MessageOutcome::HarnessAccepted);
                }
                message.outcome = MessageOutcome::HarnessAccepted;
            }
            MessageOutcome::HarnessAccepted
            | MessageOutcome::Delivered
            | MessageOutcome::Refused
            | MessageOutcome::Unknown => {}
        }
        let mut history = message.outcome_history.clone();
        while history.len() < stages.len() {
            let outcome = stages[history.len()];
            history.push(OutcomeTransition {
                outcome,
                at_ms: u64::MAX,
            });
        }
        message.outcome_history = history;
        for participant_id in [&message.sender_id, &message.recipient_id] {
            for stage in &stages {
                if !message.projection_receipts.iter().any(|receipt| {
                    receipt.participant_id == *participant_id && receipt.outcome == *stage
                }) {
                    message.projection_receipts.push(ProjectionReceipt {
                        version: PROJECTION_RECEIPT_VERSION,
                        participant_id: participant_id.clone(),
                        outcome: *stage,
                    });
                }
            }
        }
    }
    reserved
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

#[cfg(test)]
mod tests {
    use super::{MessageJournal, MessageJournalLimits};

    #[test]
    fn batch_retirement_capacity_is_checked_as_one_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MessageJournal::open_with_limits(
            dir.path(),
            MessageJournalLimits {
                max_bytes: usize::MAX,
                max_records: usize::MAX,
                max_tombstones: 1,
            },
        )
        .unwrap();
        assert!(journal.ensure_retirement_capacity("first", 1).is_ok());
        assert!(journal.ensure_retirement_capacity("second", 1).is_ok());
        assert!(journal
            .ensure_retirement_capacity_many(&["first".into(), "second".into()], 1)
            .is_err());
    }
}
