//! The contract between the control plane and a harness shim.
//!
//! It covers launch (implied by the shim starting), trace, approval and input.
//! Approval is two inbound messages rather than one, because a harness may
//! withdraw a request before anybody answers it. Without the withdrawal, the
//! phone would keep a card about work that has already ended. There is
//! deliberately no stop verb: systemd stops the unit's cgroup outside this
//! contract, so a faulty or hostile adapter cannot weaken a stop.

use crate::spawn::SpawnResult;
use serde::{Deserialize, Serialize};

/// The correlation id of a disk-warning notice sent to a resident. The shim
/// keeps one receipt per filesystem rather than one per message, so the
/// receipts are bounded by the number of filesystems. `instance`
/// distinguishes control-plane restarts, and `episode` and `attempt` increase
/// monotonically within one instance. It is not a coordinator exchange id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskNoticeId {
    pub instance: u64,
    pub filesystem: String,
    pub episode: u64,
    pub attempt: u64,
}
impl DiskNoticeId {
    pub fn encode(&self) -> String {
        format!(
            "disk-warning:{:016x}:{}:{}:{}",
            self.instance,
            hex::encode(self.filesystem.as_bytes()),
            self.episode,
            self.attempt
        )
    }
    pub fn parse(input: &str) -> Option<Self> {
        if input.len() > 512 {
            return None;
        }
        let mut parts = input.strip_prefix("disk-warning:")?.split(':');
        let instance = u64::from_str_radix(parts.next()?, 16).ok()?;
        let filesystem = String::from_utf8(hex::decode(parts.next()?).ok()?).ok()?;
        let episode = parts.next()?.parse().ok()?;
        let attempt = parts.next()?.parse().ok()?;
        let id = Self {
            instance,
            filesystem,
            episode,
            attempt,
        };
        (parts.next().is_none()
            && instance != 0
            && !id.filesystem.is_empty()
            && id.filesystem.len() <= 128
            && episode != 0
            && attempt != 0
            && id.encode() == input)
            .then_some(id)
    }
}

/// The closed set of requests a resident's MCP client may send. The resident's
/// identity comes from the authenticated adapter connection and is never read
/// from the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum McpRequest {
    ListTools,
    /// The first page of the residents a coordinator may address.
    ListResidents,
    /// The page that follows an earlier page whose `next` was `after`. A bare
    /// `ListResidents` stays the first page, so a shim started before pages
    /// existed still gets an answer.
    ListResidentsAfter {
        after: String,
    },
    SendMessage {
        to: String,
        text: String,
    },
    ReplyMessage {
        exchange_id: String,
        text: String,
    },
    LaunchResident {
        name: String,
        harness: proto::harness::Harness,
        dir: String,
        prompt: String,
    },
    RequestAccess {
        path: String,
        reason: String,
    },
    OperationStatus {
        operation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpResponse {
    Unsupported {
        detail: String,
    },
    Pending {
        operation_id: String,
    },
    AlreadyAuthorized {
        detail: String,
    },
    Refused {
        reason: RequestAccessRefusalReason,
        detail: String,
    },
    OperationStatus {
        operation_id: String,
        state: serde_json::Value,
    },
    ToolDefinitions {
        tools: Vec<serde_json::Value>,
    },
    Residents {
        residents: Vec<ResidentSummary>,
        /// Present when more residents follow. The caller passes it back
        /// unchanged as `after` to read the next page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
    },
    CoordinatorMessage {
        outcome: crate::message_journal::MessageOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        exchange_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// The most bytes one `list_residents` answer may take once it is the text of
/// a tool result: the list's JSON, encoded again as a JSON string. That is the
/// largest form the list takes on its way to the harness, and every relay line
/// that carries it is bounded by [`crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES`].
/// The margin covers the envelope around it on the bridge's line to the
/// harness: the JSON-RPC wrapper and the harness's own request id. A list
/// within this bound is sent whole, as it always was; only a longer one is
/// paged.
pub const MAX_RESIDENT_PAGE_BYTES: usize = crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES - 1024;

/// A resident as listed to another resident. Paths and identity internals stay
/// on the control plane, and `workspace_label` is a display label only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentSummary {
    pub name: String,
    pub harness: proto::harness::Harness,
    pub workspace_label: String,
    pub lifecycle: String,
    pub spawned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAccessRefusalReason {
    PermanentExclusion,
    ExistingRequestBindingChanged,
    PendingGrantCapacity,
}

pub const REQUEST_ACCESS_REASON_MAX_BYTES: usize = 2_000;

pub fn valid_request_access_reason(reason: &str) -> bool {
    !reason.trim().is_empty() && reason.len() <= REQUEST_ACCESS_REASON_MAX_BYTES
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ShimToCp {
    /// The first message a shim sends on a connection it has just opened.
    ///
    /// It carries no harness state. A connection is bound to a model by its
    /// first message, and a resident between turns has no record to send.
    /// Without `Hello`, a shim that reconnected after the control plane
    /// restarted would stay unregistered, and messages sent to it would be
    /// dropped until its harness produced output. It does not show that
    /// anything is running: `serve_shim` does not promote a resident on it.
    Hello {
        model_id: String,
    },
    SessionStarted {
        model_id: String,
        session_id: String,
        /// Repeated on the session event the harness resolved, so the
        /// registration is bound to this launch's actual policy and sandbox.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority_generation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority_revision: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_sandbox: Option<crate::grant::ResolvedSandbox>,
    },
    Trace {
        model_id: String,
        record: serde_json::Value,
    },
    /// An event of a native child, authenticated as its owning resident's
    /// connection. The daemon checks the envelope's session and opaque child
    /// identity before the ordinary parent-message path can promote or change
    /// state.
    NativeEvent {
        model_id: String,
        envelope: crate::native::NativeEventEnvelope,
    },
    /// The harness asks the operator something and blocks until it receives a
    /// decision. It is sent instead of a trace record, and the control plane
    /// writes the trace record for it, so the request appears once.
    ApprovalRequested {
        model_id: String,
        request: Box<crate::approval::ApprovalRequest>,
    },
    /// A pending approval request ends when its turn ends, is interrupted, or the server
    /// clears it. This message withdraws the card from the phone. Without it the card
    /// remains until `APPROVAL_EXPIRY`, and an answer targets a request that no longer
    /// exists.
    ApprovalWithdrawn {
        model_id: String,
        request_id: String,
    },
    /// One item from a period of work done at the keyboard, outside the
    /// tunnel (a held period), forwarded exactly as the harness returned it.
    ///
    /// A harness whose history is available only through its own protocol can
    /// be read only by the shim: the control plane does not speak that
    /// protocol, and the shim is the only process that holds a connection to
    /// the harness. So the period arrives over this contract rather than being
    /// read from a transcript file on disk.
    ///
    /// The shim forwards and the control plane decides. The message does not
    /// claim the item is new. De-duplication uses a cursor in the registry,
    /// which the control plane owns, and a shim has no durable state because
    /// every deploy restarts it. The shim also does not create the imported
    /// record. The "not witnessed by this tunnel" field is written in one
    /// place, and a shim that wrote it could apply it to a record the tunnel
    /// did witness.
    ///
    /// `turn_id` is the turn the item belongs to, and `at` is that turn's time
    /// in ms since the epoch. Items inside a resumed turn carry no time of
    /// their own, so every item of one turn has the same `at`.
    Held {
        model_id: String,
        turn_id: String,
        item: serde_json::Value,
        at: u64,
    },
    /// The held period is complete: every `Held` item has been sent.
    ///
    /// An import computes over the *whole* period before it publishes
    /// anything: where the tail begins, and the boundary's timestamp, which is
    /// the *first* item's time. Given one item at a time, the control plane
    /// could compute neither. It would have to publish each item as it arrived,
    /// with no boundary before them, or buffer with no signal to stop. This
    /// message is that signal.
    ///
    /// It also releases the pick-up mark. Otherwise the mark would be written
    /// at the shim's first message, placing the keyboard period's records after
    /// the record that says the period ended.
    HeldDone {
        model_id: String,
    },
    /// A turn the tunnel relayed from beginning to end.
    ///
    /// The first pick-up of a session needs a bound, or it imports the whole
    /// conversation the tunnel already delivered live. A turn id is the only
    /// identity that is the same in the live stream and in resumed history (a
    /// user message has a fresh id live and a positional id on resume), so it
    /// is the only key the two can be compared by. The message is separate
    /// because only the shim observes when a turn ends.
    ///
    /// Not every relayed turn is recorded. A stop kills the shim, so a turn
    /// that ended at that instant is never reported and is imported again on
    /// pick-up. The contract accepts that visible duplicate rather than a
    /// silent loss.
    TurnCompleted {
        model_id: String,
        turn_id: String,
    },
    /// How full the harness's context is, as the shim last read it.
    ///
    /// Codex pushes a notification, and Claude must be asked with a control
    /// request on its stdin. This one message carries both, and the difference
    /// stays inside the two harness modules.
    ///
    /// `window` and `pct` are optional together. A harness can report what it
    /// has used without reporting its window size, and then there is no
    /// percentage to compute. Sending nothing in that case would be wrong: the
    /// control plane could not tell it from a resident that never reported,
    /// and the phone explains the two cases with different sentences.
    ///
    /// `threshold_pct` is `None` when the harness does not report the level at
    /// which it compacts itself, so the screen omits that line rather than
    /// guessing.
    ContextUsage {
        model_id: String,
        used: u64,
        window: Option<u64>,
        pct: Option<u16>,
        threshold_pct: Option<u16>,
    },
    /// The result of a compact the control plane requested.
    ///
    /// `busy` is separate from `ok` because a refusal while a turn is running
    /// is not a failure: nothing was attempted, and asking again shortly
    /// works. Merging the two would make the phone report a failure for a
    /// session that is only busy.
    ///
    /// The nonce is copied from [`CpToShim::Compact`]. The control plane
    /// creates it, unlike an approval id, which the harness creates, because a
    /// compaction has no request identity in either harness's protocol.
    CompactOutcome {
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    },
    /// The model the harness is running, and the models it offers.
    ///
    /// Both values are in one message because they are read together and
    /// neither is useful alone: a picker needs the list to draw a row per
    /// model, and a current model with no list offers no alternative. One
    /// message also fills one slot on the control plane, so a resident's state
    /// is never published half-updated.
    ///
    /// **`model_id` is the resident. `harness_model` is the AI model it is
    /// running.** Both names contain "model" and they mean different things.
    /// Code in this repository has confused the two before.
    ///
    /// `harness_model` is `None` when the harness has not named its model. That
    /// is reported rather than withheld, because the list is still useful and
    /// the screen explains an unknown current model in its own sentence.
    ///
    /// The strings are the harness's own names, unmapped, and code here does
    /// not compare them. An entry may be an alias (`opus`), which never equals
    /// the full id the harness reports, or an exact id, which does. The phone
    /// matches the reported model against an entry's `resolved` name, then its
    /// `id`.
    ///
    /// `entries` are the same models as `available`, in the same order, each
    /// with the harness's own name for it. Empty when the shim has no names,
    /// and absent from a shim started before the field existed, which is why
    /// it defaults: such a resident keeps running across a deploy and its
    /// state must still parse.
    HarnessModelState {
        model_id: String,
        harness_model: Option<String>,
        available: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entries: Vec<proto::payload::HarnessModelEntry>,
    },
    /// The result of a model switch the control plane requested.
    ///
    /// It has the same fields as [`ShimToCp::CompactOutcome`], with `busy`
    /// separate from `ok` for the same reason: a refusal while a turn is
    /// running is not a failure, nothing was attempted, and asking again
    /// shortly works.
    ///
    /// The nonce is copied from [`CpToShim::SetHarnessModel`]. The control
    /// plane creates it, as for a compact and unlike an approval, because
    /// neither harness gives a model switch a request identity.
    HarnessModelOutcome {
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    },
    Exited {
        model_id: String,
        code: i32,
    },
    McpRequest {
        model_id: String,
        request_id: String,
        request: McpRequest,
    },
    ResidentMessageOutcome {
        model_id: String,
        message_id: String,
        request_id: String,
        outcome: ResidentMessageOutcome,
    },
    /// The shim delivered a final spawn notice to its harness. The operation id
    /// makes a repeated notice idempotent in the shim.
    SpawnOutcomeAck {
        model_id: String,
        operation_id: String,
    },
    GrantOutcomeAck {
        model_id: String,
        operation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResidentMessageOutcome {
    HarnessAccepted,
    /// The shim wrote the message to a harness that never confirms reading
    /// one. It does not mean the model read it.
    Delivered,
    Refused {
        detail: String,
    },
}

impl ShimToCp {
    /// Every message names its model, so a connection is bound to one identity
    /// on its first message of any kind rather than only on `SessionStarted`.
    pub fn model_id(&self) -> &str {
        match self {
            ShimToCp::Hello { model_id }
            | ShimToCp::SessionStarted { model_id, .. }
            | ShimToCp::Trace { model_id, .. }
            | ShimToCp::NativeEvent { model_id, .. }
            | ShimToCp::ApprovalRequested { model_id, .. }
            | ShimToCp::ApprovalWithdrawn { model_id, .. }
            | ShimToCp::Held { model_id, .. }
            | ShimToCp::HeldDone { model_id }
            | ShimToCp::TurnCompleted { model_id, .. }
            | ShimToCp::ContextUsage { model_id, .. }
            | ShimToCp::CompactOutcome { model_id, .. }
            | ShimToCp::HarnessModelState { model_id, .. }
            | ShimToCp::HarnessModelOutcome { model_id, .. }
            | ShimToCp::Exited { model_id, .. }
            | ShimToCp::McpRequest { model_id, .. }
            | ShimToCp::ResidentMessageOutcome { model_id, .. }
            | ShimToCp::SpawnOutcomeAck { model_id, .. } => model_id,
            ShimToCp::GrantOutcomeAck { model_id, .. } => model_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CpToShim {
    UserMessage {
        text: String,
    },
    /// A command addressed to one native child conversation, sent through the
    /// shim of the resident that owns it. The full key and generation name the
    /// destination, so the shim never treats it as input to the parent.
    NativeCommand {
        target_model_id: String,
        key: crate::native::NativeKey,
        generation: u64,
        command: NativeCommand,
    },
    /// The operator's decision. `input` is the request's own input, returned so
    /// the shim does not need to store what it forwarded.
    ApprovalDecided {
        request_id: String,
        decision: crate::approval::Decision,
        input: serde_json::Value,
    },
    /// Summarise the conversation and continue from the summary.
    ///
    /// The shim decides how, since the two harnesses compact by different
    /// means, and whether a compact is possible now. Only the shim tracks
    /// whether a turn is running: the registry records when a turn *ended* and
    /// nothing records that one began, so only the shim can answer `busy`.
    ///
    /// Always answered with [`ShimToCp::CompactOutcome`] carrying this nonce.
    /// An unanswered instruction would be reported to the operator as a shim
    /// that is not responding.
    Compact {
        nonce: String,
    },
    /// Run this model from now on.
    ///
    /// `harness_model` is the harness's own name, exactly as the shim reported
    /// it in [`ShimToCp::HarnessModelState`]. The control plane refuses any
    /// name not on that list, so the name is never mapped.
    ///
    /// The shim decides how to switch and whether a switch is possible now.
    /// Claude receives a line on the stdin a turn is using, Codex carries the
    /// model as a parameter of its next request, and only the shim tracks
    /// whether a turn is running.
    ///
    /// Always answered with [`ShimToCp::HarnessModelOutcome`] carrying this
    /// nonce. An unanswered instruction would leave the operator with no
    /// result to read.
    SetHarnessModel {
        harness_model: String,
        nonce: String,
    },
    McpResponse {
        request_id: String,
        response: McpResponse,
    },
    /// The persisted final result of an independent launch this resident
    /// requested. The shim writes the typed result to the harness through its
    /// ordinary input path. It is separate from the trace record the phone
    /// shows.
    SpawnOutcomeNotice {
        operation_id: String,
        result: SpawnResult,
    },
    /// The persisted final result of a write grant. It is sent only after the
    /// owning session has registered, and the shim acknowledges it with
    /// [`ShimToCp::GrantOutcomeAck`].
    GrantOutcomeNotice {
        operation_id: String,
        resolution: crate::grant::GrantResolution,
    },
    /// A message from another resident, or a daemon notice such as a disk
    /// warning, written to the harness through the ordinary input path. A
    /// `disk-warning:` correlation id names no coordinator exchange.
    ResidentMessage {
        message_id: String,
        request_id: String,
        text: String,
    },
}

/// Commands for a native child, independent of the harness. Each harness's
/// support stays disabled until it has been measured, and until then an
/// adapter must answer that the command is unsupported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeCommand {
    Input {
        text: String,
    },
    SelectModel {
        harness_model: String,
        nonce: String,
    },
    Compact {
        nonce: String,
    },
    /// Asks one native task to stop cooperatively. It does not stop the owning
    /// resident and does not report that execution ended.
    Cancel {
        nonce: String,
    },
}

/// Renders the outcome as the fixed-format text the model reads. The transport
/// stays typed and separate from ordinary user text.
pub fn spawn_outcome_notice_text(operation_id: &str, result: &SpawnResult) -> String {
    format!(
        "Tunel independent launch outcome: {}",
        serde_json::json!({
            "type": "tunel",
            "subtype": "spawn_outcome_notice",
            "operation_id": operation_id,
            "result": result,
        })
    )
}

pub fn grant_outcome_notice_text(
    operation_id: &str,
    resolution: &crate::grant::GrantResolution,
) -> String {
    match resolution {
        crate::grant::GrantResolution::DesiredRegistered => format!(
            "Write access operation {operation_id} completed: the approved path is writable. Reevaluate interrupted work; the tool call was not replayed."
        ),
        crate::grant::GrantResolution::RollbackRegistered => format!(
            "Write access operation {operation_id} was not applied because the harness configuration changed. The resident resumed under its previous authority. Reevaluate interrupted work; the tool call was not replayed."
        ),
        crate::grant::GrantResolution::ConfirmedStopped => format!(
            "Write access operation {operation_id} was cancelled by Stop. The resident is confirmed stopped. Reevaluate interrupted work; the tool call was not replayed."
        ),
    }
}

/// The record shape for a user message. The harness's stdin record and the
/// trace store's record of what the operator sent share this definition, so
/// they cannot diverge.
pub fn user_message_value(text: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": [{ "type": "text", "text": text }] }
    })
}

/// One line of the harness's `--input-format stream-json` stdin stream.
pub fn user_message_line(text: &str) -> String {
    user_message_value(text).to_string()
}

/// The same message, marked as the operator's own for the trace store.
///
/// The marker is absent from `user_message_line`, because that line goes to
/// the harness's stdin, whose format tunel does not define. A harness that
/// rejected the extra field would silently drop messages. The marker exists
/// because the operator's message and a record the harness injects into its
/// own conversation, such as a skill's body, have the same shape, and only
/// the control plane can tell them apart.
pub fn user_message_trace_value(text: &str) -> serde_json::Value {
    let mut v = user_message_value(text);
    v["tunel_origin"] = serde_json::json!(crate::daemon::transcript::Origin::Operator);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_request_names_its_model_like_every_other_message() {
        // `model_id()` binds a connection to an identity on its first message
        // of any kind. A variant missing from it would leave a resident
        // unregistered.
        let msg = ShimToCp::ApprovalRequested {
            model_id: "tunel-abcd".into(),
            request: Box::new(crate::approval::ApprovalRequest {
                request_id: "r".into(),
                tool_use_id: None,
                tool_name: "Bash".into(),
                display_name: "Bash".into(),
                description: None,
                reason: None,
                card: crate::approval::ApprovalCard::Permission {
                    input: serde_json::Value::Null,
                },
                suggestions: vec![],
                input: serde_json::Value::Null,
            }),
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
    }

    #[test]
    fn a_decision_round_trips_on_the_wire() {
        let msg = CpToShim::ApprovalDecided {
            request_id: "r".into(),
            decision: crate::approval::Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            input: serde_json::json!({ "questions": [] }),
        };
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<CpToShim>(&line).expect("decode"),
            msg
        );
    }

    #[test]
    fn a_decision_carrying_a_note_round_trips_with_the_note_still_apart() {
        // This is the only message that carries the operator's decision to
        // the shim. Folding the note into `reply` would pass it through the
        // split at `", "` that matches tapped labels to questions.
        let msg = CpToShim::ApprovalDecided {
            request_id: "r".into(),
            decision: crate::approval::Decision::Answer {
                reply: "Postgres, Later".into(),
                note: Some("after the freeze, not before".into()),
            },
            input: serde_json::json!({ "questions": [] }),
        };
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<CpToShim>(&line).expect("decode"),
            msg
        );
    }

    #[test]
    fn a_decision_with_no_note_is_the_bytes_an_older_shim_already_reads() {
        // A deploy does not replace the shim of a running resident, so a shim
        // built before the field existed keeps reading this message. Omitting
        // the field, rather than writing null, keeps its bytes identical.
        let line = serde_json::to_string(&CpToShim::ApprovalDecided {
            request_id: "r".into(),
            decision: crate::approval::Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            input: serde_json::Value::Null,
        })
        .expect("encode");
        assert!(!line.contains("note"), "{line}");
    }

    #[test]
    fn a_user_message_still_decodes_after_the_enum_grew() {
        // The shim and the control plane are deployed together, but a shim that
        // kept running across a restart is connected to a newer daemon, so an existing
        // verb must keep its bytes.
        let line = r#"{"op":"user_message","text":"hi"}"#;
        assert_eq!(
            serde_json::from_str::<CpToShim>(line).expect("decode"),
            CpToShim::UserMessage { text: "hi".into() }
        );
    }

    #[test]
    fn a_withdrawal_names_its_model_like_every_other_message() {
        // `model_id()` binds a connection to an identity on its first message
        // of any kind. A variant missing from it leaves a resident
        // unregistered, and chat to it goes nowhere.
        let msg = ShimToCp::ApprovalWithdrawn {
            model_id: "tunel-abcd".into(),
            request_id: "r1".into(),
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
    }

    #[test]
    fn a_withdrawal_round_trips_on_the_wire() {
        let msg = ShimToCp::ApprovalWithdrawn {
            model_id: "tunel-abcd".into(),
            request_id: "r1".into(),
        };
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).expect("decode"),
            msg
        );
    }

    /// Passes as soon as it compiles. It pins an existing verb's bytes so a
    /// later edit to the enum cannot change them silently.
    #[test]
    fn the_verbs_that_predate_this_one_still_decode() {
        // The shim and the control plane deploy together, but a shim that kept
        // running across a restart is connected to a newer daemon.
        let line = r#"{"op":"hello","model_id":"tunel-abcd"}"#;
        assert_eq!(
            serde_json::from_str::<ShimToCp>(line).expect("decode"),
            ShimToCp::Hello {
                model_id: "tunel-abcd".into()
            }
        );
    }

    #[test]
    fn a_held_item_names_its_model_like_every_other_message() {
        // `model_id()` binds a connection to an identity on its first message
        // of any kind. A variant missing from it leaves a resident
        // unregistered, and chat to it goes nowhere.
        let msg = ShimToCp::Held {
            model_id: "tunel-abcd".into(),
            turn_id: "t-1".into(),
            item: serde_json::json!({"type":"agentMessage","id":"item-1","text":"ok"}),
            at: 1_700_000_000_000,
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
    }

    #[test]
    fn a_held_item_round_trips_on_the_wire() {
        // The item is forwarded as the harness returned it, so the round trip
        // must preserve a body the control plane never parses. The control
        // plane passes it to the publisher and the app draws it.
        let msg = ShimToCp::Held {
            model_id: "tunel-abcd".into(),
            turn_id: "t-1".into(),
            item: serde_json::json!({
                "type": "commandExecution",
                "id": "item-2",
                "command": "cargo test",
                "exitCode": 0
            }),
            at: 1_700_000_000_000,
        };
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).expect("decode"),
            msg
        );
    }

    #[test]
    fn the_end_of_a_held_period_is_its_own_message() {
        // The import computes the boundary and the tail over the WHOLE period
        // before it publishes anything. Without an end message, the control
        // plane cannot tell when the period is complete, and must either
        // publish items with no boundary or wait indefinitely.
        let msg = ShimToCp::HeldDone {
            model_id: "tunel-abcd".into(),
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).expect("decode"),
            msg
        );
    }

    #[test]
    fn a_completed_turn_names_its_model_like_every_other_message() {
        // The turn id is the only identity that is the same live and on resume
        // (the same message is a UUID live and `item-1` on resume), so pick-up
        // recognises a turn the tunnel relayed only by this id.
        let msg = ShimToCp::TurnCompleted {
            model_id: "tunel-abcd".into(),
            turn_id: "t-1".into(),
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
        let line = serde_json::to_string(&msg).expect("encode");
        assert_eq!(
            serde_json::from_str::<ShimToCp>(&line).expect("decode"),
            msg
        );
    }

    /// Passes as soon as it compiles. It pins the bytes of the verbs that
    /// existed before `Held`, so growing the enum cannot silently change a verb
    /// a running shim already sends.
    #[test]
    fn every_verb_that_predates_the_held_period_still_decodes() {
        // The shim and the control plane deploy together, but a shim that kept
        // running across a restart is connected to a newer daemon.
        let cases: Vec<(&str, ShimToCp)> = vec![
            (
                r#"{"op":"hello","model_id":"tunel-abcd"}"#,
                ShimToCp::Hello {
                    model_id: "tunel-abcd".into(),
                },
            ),
            (
                r#"{"op":"session_started","model_id":"tunel-abcd","session_id":"s1"}"#,
                ShimToCp::SessionStarted {
                    model_id: "tunel-abcd".into(),
                    session_id: "s1".into(),
                    authority_generation: None,
                    authority_revision: None,
                    resolved_sandbox: None,
                },
            ),
            (
                r#"{"op":"trace","model_id":"tunel-abcd","record":{"type":"user"}}"#,
                ShimToCp::Trace {
                    model_id: "tunel-abcd".into(),
                    record: serde_json::json!({"type":"user"}),
                },
            ),
            (
                r#"{"op":"approval_withdrawn","model_id":"tunel-abcd","request_id":"r1"}"#,
                ShimToCp::ApprovalWithdrawn {
                    model_id: "tunel-abcd".into(),
                    request_id: "r1".into(),
                },
            ),
            (
                r#"{"op":"exited","model_id":"tunel-abcd","code":0}"#,
                ShimToCp::Exited {
                    model_id: "tunel-abcd".into(),
                    code: 0,
                },
            ),
        ];
        for (line, want) in cases {
            assert_eq!(
                serde_json::from_str::<ShimToCp>(line).expect("decode"),
                want,
                "an old verb moved: {line}"
            );
        }
    }

    #[test]
    fn a_context_reading_names_its_model_like_every_other_message() {
        let msg = ShimToCp::ContextUsage {
            model_id: "m".into(),
            used: 124_000,
            window: Some(200_000),
            pct: Some(62),
            threshold_pct: Some(97),
        };
        assert_eq!(msg.model_id(), "m");
    }

    #[test]
    fn a_compact_outcome_names_its_model_like_every_other_message() {
        let msg = ShimToCp::CompactOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: true,
            busy: false,
            detail: None,
        };
        assert_eq!(msg.model_id(), "m");
    }

    #[test]
    fn a_context_reading_round_trips_on_the_wire() {
        let msg = ShimToCp::ContextUsage {
            model_id: "m".into(),
            used: 1,
            window: Some(2),
            pct: Some(50),
            threshold_pct: None,
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ShimToCp>(&s).unwrap(), msg);
    }

    #[test]
    fn a_harness_that_gave_no_window_still_reports_what_it_used() {
        // This state is what lets the phone show the second of its two "no
        // number" sentences. Sending nothing here would make "reported without
        // a window" indistinguishable from "never reported", and the operator
        // would be given one explanation for both.
        let msg = ShimToCp::ContextUsage {
            model_id: "m".into(),
            used: 40_000,
            window: None,
            pct: None,
            threshold_pct: None,
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ShimToCp>(&s).unwrap(), msg);
    }

    #[test]
    fn a_compact_outcome_tells_busy_apart_from_failure() {
        // `busy` means nothing was attempted and asking again shortly works.
        // `failed` means the harness tried and could not. One boolean would
        // merge them, and the phone would report a failure for a session that
        // is only busy.
        // The two values differ in `busy` and in **nothing else**. With
        // different `detail`s, `assert_ne!` would pass on the detail alone and
        // stay green with the `busy` field deleted.
        let busy = ShimToCp::CompactOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: true,
            detail: None,
        };
        let failed = ShimToCp::CompactOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: false,
            detail: None,
        };
        assert_ne!(busy, failed, "busy and failed are the same value");
        assert_ne!(
            serde_json::to_string(&busy).unwrap(),
            serde_json::to_string(&failed).unwrap(),
            "busy and failed serialize identically"
        );
        let with_detail = ShimToCp::CompactOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: false,
            detail: Some("Not enough messages to compact.".into()),
        };
        for m in [&busy, &failed, &with_detail] {
            let s = serde_json::to_string(m).unwrap();
            assert_eq!(&serde_json::from_str::<ShimToCp>(&s).unwrap(), m);
        }
    }

    #[test]
    fn every_verb_that_predates_the_compact_pair_still_decodes() {
        // Pinned by bytes, so growing the enum cannot silently change a verb
        // that existed before `ContextUsage` and `CompactOutcome`.
        for line in [
            r#"{"op":"hello","model_id":"m"}"#,
            r#"{"op":"session_started","model_id":"m","session_id":"s"}"#,
            r#"{"op":"trace","model_id":"m","record":{}}"#,
            r#"{"op":"approval_withdrawn","model_id":"m","request_id":"r"}"#,
            r#"{"op":"held","model_id":"m","turn_id":"t","item":{},"at":0}"#,
            r#"{"op":"held_done","model_id":"m"}"#,
            r#"{"op":"turn_completed","model_id":"m","turn_id":"t"}"#,
            r#"{"op":"exited","model_id":"m","code":0}"#,
        ] {
            serde_json::from_str::<ShimToCp>(line).expect(line);
        }
    }

    #[test]
    fn a_reported_model_names_its_model_id_like_every_other_message() {
        // `model_id()` binds a connection to an identity on its first message
        // of any kind. `model_id` is the resident, and `harness_model` is the
        // AI model it is running.
        let msg = ShimToCp::HarnessModelState {
            model_id: "tunel-abcd".into(),
            harness_model: Some("claude-opus-5".into()),
            available: vec!["opus".into(), "sonnet".into()],
            entries: Vec::new(),
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
    }

    #[test]
    fn a_model_switch_outcome_names_its_model_id_like_every_other_message() {
        let msg = ShimToCp::HarnessModelOutcome {
            model_id: "tunel-abcd".into(),
            nonce: "n".into(),
            ok: true,
            busy: false,
            detail: None,
        };
        assert_eq!(msg.model_id(), "tunel-abcd");
    }

    #[test]
    fn a_reported_model_keeps_a_harness_that_did_not_say_apart_from_one_that_did() {
        // "The harness has not named its model" and "the harness named a
        // model" are shown with different sentences, so the two must not
        // serialize the same way. The list is still sent in the first case.
        let unnamed = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: None,
            available: vec!["opus".into()],
            entries: Vec::new(),
        };
        let named = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: Some("opus".into()),
            available: vec!["opus".into()],
            entries: Vec::new(),
        };
        assert_ne!(
            serde_json::to_string(&unnamed).unwrap(),
            serde_json::to_string(&named).unwrap(),
            "a harness that said nothing serializes as one that named a model"
        );
        for m in [&unnamed, &named] {
            let s = serde_json::to_string(m).unwrap();
            assert_eq!(&serde_json::from_str::<ShimToCp>(&s).unwrap(), m);
        }
    }

    #[test]
    fn a_reported_model_carries_the_offered_list_whole() {
        // The picker draws a row per entry and has no list of its own, so a
        // list that arrived short or reordered would omit or misorder a model
        // the resident offers.
        let msg = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: Some("claude-opus-5".into()),
            available: vec![
                "opus".into(),
                "sonnet".into(),
                "haiku".into(),
                "fable".into(),
            ],
            entries: Vec::new(),
        };
        let back: ShimToCp = serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        let ShimToCp::HarnessModelState { available, .. } = &back else {
            panic!("a reported model came back as something else: {back:?}");
        };
        assert_eq!(available, &["opus", "sonnet", "haiku", "fable"]);
        assert_eq!(back, msg);
    }

    #[test]
    fn a_reported_model_carries_the_offered_names_and_writes_none_it_lacks() {
        // A state with no names writes the bytes an older shim writes, and a
        // state with names keeps them whole and in order.
        let without = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: None,
            available: vec!["opus".into()],
            entries: Vec::new(),
        };
        let line = serde_json::to_string(&without).unwrap();
        assert!(!line.contains("entries"), "{line}");
        let with = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: None,
            available: vec!["opus".into(), "claude-opus-4-8".into()],
            entries: vec![
                proto::payload::HarnessModelEntry {
                    id: "opus".into(),
                    label: "Opus 5.5".into(),
                    resolved: Some("claude-opus-5-5".into()),
                },
                proto::payload::HarnessModelEntry {
                    id: "claude-opus-4-8".into(),
                    label: "Opus 4.8".into(),
                    resolved: None,
                },
            ],
        };
        let back: ShimToCp = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back, with);
    }

    #[test]
    fn a_model_switch_outcome_tells_busy_apart_from_failure() {
        // The same two cases `CompactOutcome` separates, for the same reason:
        // `busy` means nothing was attempted and asking again shortly works,
        // and `failed` means the harness tried and could not. The two values
        // differ in `busy` and in nothing else, so neither assertion can pass
        // on a difference in `detail`.
        let busy = ShimToCp::HarnessModelOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: true,
            detail: None,
        };
        let failed = ShimToCp::HarnessModelOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: false,
            detail: None,
        };
        assert_ne!(busy, failed, "busy and failed are the same value");
        assert_ne!(
            serde_json::to_string(&busy).unwrap(),
            serde_json::to_string(&failed).unwrap(),
            "busy and failed serialize identically"
        );
        let with_detail = ShimToCp::HarnessModelOutcome {
            model_id: "m".into(),
            nonce: "n".into(),
            ok: false,
            busy: false,
            detail: Some("Set model to `Sonnet 5` for this session only".into()),
        };
        for m in [&busy, &failed, &with_detail] {
            let s = serde_json::to_string(m).unwrap();
            assert_eq!(&serde_json::from_str::<ShimToCp>(&s).unwrap(), m);
        }
    }

    #[test]
    fn a_model_switch_carries_the_nonce_its_answer_will_quote() {
        // The control plane holds the phone's request under this nonce. An
        // instruction without it produces an outcome that cannot be matched to
        // the request.
        let msg = CpToShim::SetHarnessModel {
            harness_model: "sonnet".into(),
            nonce: "abcd".into(),
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<CpToShim>(&s).unwrap(), msg);
        assert!(
            s.contains("\"harness_model\":\"sonnet\""),
            "the model reaching the shim is not the one that was asked for: {s}"
        );
    }

    #[test]
    fn every_verb_that_predates_the_model_pair_still_decodes() {
        // Pinned by bytes, so growing either enum cannot silently change a verb
        // that a shim running across a restart already sends or reads.
        for line in [
            r#"{"op":"hello","model_id":"m"}"#,
            r#"{"op":"session_started","model_id":"m","session_id":"s"}"#,
            r#"{"op":"trace","model_id":"m","record":{}}"#,
            r#"{"op":"approval_withdrawn","model_id":"m","request_id":"r"}"#,
            r#"{"op":"held","model_id":"m","turn_id":"t","item":{},"at":0}"#,
            r#"{"op":"held_done","model_id":"m"}"#,
            r#"{"op":"turn_completed","model_id":"m","turn_id":"t"}"#,
            r#"{"op":"context_usage","model_id":"m","used":1,"window":null,"pct":null,"threshold_pct":null}"#,
            r#"{"op":"compact_outcome","model_id":"m","nonce":"n","ok":true,"busy":false,"detail":null}"#,
            r#"{"op":"exited","model_id":"m","code":0}"#,
        ] {
            serde_json::from_str::<ShimToCp>(line).expect(line);
        }
        for line in [
            r#"{"op":"user_message","text":"hi"}"#,
            r#"{"op":"compact","nonce":"n"}"#,
        ] {
            serde_json::from_str::<CpToShim>(line).expect(line);
        }
    }

    #[test]
    fn a_compact_instruction_carries_the_nonce_its_answer_will_quote() {
        let msg = CpToShim::Compact {
            nonce: "abcd".into(),
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<CpToShim>(&s).unwrap(), msg);
    }

    #[test]
    fn spawn_outcome_notice_is_typed_and_renders_its_truthful_terminal_result() {
        let result = SpawnResult::Failed {
            child_id: "child-17".into(),
            reason: "unit confirmed gone".into(),
        };
        let notice = CpToShim::SpawnOutcomeNotice {
            operation_id: "spawn-operation-1".into(),
            result: result.clone(),
        };
        let encoded = serde_json::to_string(&notice).unwrap();
        assert_eq!(serde_json::from_str::<CpToShim>(&encoded).unwrap(), notice);
        let text = spawn_outcome_notice_text("spawn-operation-1", &result);
        assert!(text.contains("spawn_outcome_notice"));
        assert!(text.contains("spawn-operation-1"));
        assert!(text.contains("child-17"));
        assert!(text.contains("unit confirmed gone"));
    }
    #[test]
    fn disk_notice_correlations_are_canonical_and_malformed_values_fail_closed() {
        let id = super::DiskNoticeId {
            instance: 1,
            filesystem: "8:1".into(),
            episode: 2,
            attempt: 3,
        };
        assert_eq!(super::DiskNoticeId::parse(&id.encode()), Some(id));
        for malformed in [
            "message-1",
            "disk-warning:",
            "disk-warning:1:383a31:2:3",
            "disk-warning:0000000000000001:zz:2:3",
            "disk-warning:0000000000000001:ff:2:3",
            "disk-warning:0000000000000001::2:3",
            "disk-warning:0000000000000001:383a31:0:3",
            "disk-warning:0000000000000001:383a31:2:0",
            "disk-warning:0000000000000000:383a31:2:3",
            "disk-warning:0000000000000001:383a31:02:3",
            "disk-warning:0000000000000001:383a31:-2:3",
            "disk-warning:0000000000000001:383a31:2:18446744073709551616",
            "disk-warning:0000000000000001:383a31:2:3:extra",
        ] {
            assert!(
                super::DiskNoticeId::parse(malformed).is_none(),
                "accepted {malformed}"
            );
        }
        for filesystem_len in [129, 513] {
            let oversized = super::DiskNoticeId {
                instance: 1,
                filesystem: "x".repeat(filesystem_len),
                episode: 1,
                attempt: 1,
            };
            assert!(super::DiskNoticeId::parse(&oversized.encode()).is_none());
        }
    }
}
