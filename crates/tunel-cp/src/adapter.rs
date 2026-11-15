//! The contract between the control plane and a harness shim.
//!
//! Launch (implied by the shim starting), trace, approval and input. Approval
//! is two messages inbound rather than one: a harness may take a request back
//! before anybody answers it, and a request nobody withdrew and nobody
//! answered is a card left on a phone asking about work that is already over.
//! There is deliberately no stop verb: stopping is
//! systemd acting on the unit's cgroup, entirely outside this contract,
//! which is why a buggy or hostile adapter cannot weaken it.

use crate::spawn::SpawnResult;
use serde::{Deserialize, Serialize};

/// Disk receipts are bounded by filesystem, rather than lifetime message count.
/// The instance distinguishes control-plane restarts; episode/attempt order is
/// monotonic within that instance. This correlation is not a coordinator id.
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

/// A deliberately closed request vocabulary exposed to a resident MCP client.
/// Resident identity is bound by the authenticated adapter connection, never
/// supplied inside this request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum McpRequest {
    ListTools,
    ListResidents,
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

/// Deliberately narrow coordinator directory view. Paths and identity internals
/// stay on the control plane; `workspace_label` is a display label only.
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
    /// The shim announcing itself on a connection it has just opened.
    ///
    /// It carries no news about the harness, and deliberately so: a connection
    /// is bound to a model by its first message, and a resident between turns
    /// has no record to send. Without this, a shim that reconnected after the
    /// control plane restarted would stay unregistered — and the messages the
    /// user sent it would go nowhere — until its harness happened to speak
    /// again. It is not evidence that anything is running: see `serve_shim`,
    /// which does not promote a resident on it.
    Hello {
        model_id: String,
    },
    SessionStarted {
        model_id: String,
        session_id: String,
        /// Repeated on the harness-resolved session event so the registration
        /// is bound to this launch's actual policy and sandbox.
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
    /// A native event remains authenticated as the independent owner. The
    /// envelope's session and opaque child identity are checked by the daemon
    /// before the ordinary parent-message path can promote or mutate state.
    NativeEvent {
        model_id: String,
        envelope: crate::native::NativeEventEnvelope,
    },
    /// The harness is asking a human something and is blocked until it hears
    /// back. Diverted from the trace rather than forwarded as one: the control
    /// plane writes the trace record for it, so it appears once.
    ApprovalRequested {
        model_id: String,
        request: Box<crate::approval::ApprovalRequest>,
    },
    /// The harness has abandoned a request that was put to the operator: a
    /// turn ended, was interrupted, or the server cleared it. Without this the
    /// card stays on the phone until the fifteen-minute expiry, and an answer
    /// to it goes to a request that no longer exists.
    ApprovalWithdrawn {
        model_id: String,
        request_id: String,
    },
    /// One item from a period a keyboard held, carried exactly as the harness
    /// gave it back.
    ///
    /// A harness whose history is only available through its own protocol can
    /// be read by the shim and by nothing else: the control plane does not
    /// speak it, and the shim is the only process that ever holds a connection.
    /// So the period arrives over this contract rather than being read from a
    /// file the way a transcript on disk is.
    ///
    /// The shim forwards and the control plane decides. Nothing here says the
    /// item is new — de-duplication is against a cursor that lives in the
    /// registry, which is the control plane's, and a shim has no durable state
    /// to be sure with: it is restarted by every deploy. It deliberately does
    /// not mint an imported record either; "this tunnel did not witness it" is
    /// one field written in one place, and a shim that wrote it could claim it
    /// for something the tunnel did witness.
    ///
    /// `turn_id` is what the item belongs to and `at` is that turn's own time
    /// in ms since the epoch: items inside a resumed turn carry no time of
    /// their own, so every item of one turn shares it.
    Held {
        model_id: String,
        turn_id: String,
        item: serde_json::Value,
        at: u64,
    },
    /// The held period is complete: every item that was going to arrive has.
    ///
    /// Not tidiness. An import computes over the *whole* period before it
    /// publishes anything — where the tail begins, and the time to stamp the
    /// boundary with, which is the *first* item's. Fed one item at a time the
    /// control plane could know neither, and would have to either publish each
    /// as it came, which is a flood behind no boundary, or buffer until
    /// something else told it to stop. This is that something else.
    ///
    /// It is also what releases the pick-up mark: the mark would otherwise be
    /// written when the shim first speaks, filing the keyboard's words after
    /// the record announcing they were over.
    HeldDone {
        model_id: String,
    },
    /// A turn the tunnel watched from beginning to end.
    ///
    /// The first pick-up of a session needs a bound, or it carries across the
    /// whole conversation the tunnel already delivered live. A turn id is the
    /// one identity that survives the live/resumed boundary — the same user
    /// message is a fresh id in the live stream and a positional one in
    /// resumed history — so it is the only thing the two sides can be compared
    /// by. Hence a verb of its own: the shim knows when a turn ended, and
    /// nothing else does.
    ///
    /// Recording it is not the same as witnessing all of it. A stop kills the
    /// shim, so a turn that ended in that instant is never reported and is
    /// imported again on pick-up. That is a visible duplicate, which this
    /// contract prefers to a silent loss.
    TurnCompleted {
        model_id: String,
        turn_id: String,
    },
    /// How full the harness's context is, as the shim last learned it.
    ///
    /// Two harnesses answer this in opposite directions and this one verb
    /// carries both: one pushes a notification, the other has to be asked with
    /// a control request on its own stdin. The difference lives entirely inside
    /// the two harness modules; nothing above this line knows which happened.
    ///
    /// `window` and `pct` are optional together. A harness can report what it
    /// has used without saying how large its window is, and there is then no
    /// percentage to compute. Sending nothing at all in that case would be
    /// simpler and wrong: the control plane could not tell it from a resident
    /// that never reported, and the two are explained to the operator with
    /// different sentences.
    ///
    /// `threshold_pct` is `None` where the harness does not report where it
    /// compacts itself, so the screen omits that line rather than guessing.
    ContextUsage {
        model_id: String,
        used: u64,
        window: Option<u64>,
        pct: Option<u16>,
        threshold_pct: Option<u16>,
    },
    /// What became of a compact the control plane asked for.
    ///
    /// `busy` is separate from `ok` because a refusal for want of a free turn
    /// is not a failure: nothing was attempted, and asking again in a moment
    /// works. Collapsing the two makes the phone say the wrong sentence about a
    /// session that is merely working.
    ///
    /// The nonce is quoted back from [`CpToShim::Compact`]. It is the control
    /// plane's own, not a harness's — unlike an approval, where the harness
    /// mints the id — because a compaction has no request identity in either
    /// harness's protocol.
    CompactOutcome {
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    },
    /// Which model the harness is running, and which it offers.
    ///
    /// Two facts in one message because they are learned together and neither
    /// is useful alone: a picker cannot draw a row per model from a value that
    /// carries only the current one, and a current model with no list is a name
    /// with nothing to change it to. One message is also one slot on the other
    /// side, so a resident's state never publishes half-updated.
    ///
    /// **`model_id` is the resident; `harness_model` is the AI model it is
    /// running.** Both words mean "model" and they mean different things; the
    /// two namespaces have been reversed in this codebase before.
    ///
    /// `harness_model` is `None` where the harness has not said. That is a
    /// different fact from any name, and it is reported rather than withheld:
    /// the list is still worth having, and the screen explains an unknown
    /// current model in its own sentence.
    ///
    /// The strings are the harness's own vocabulary, unmapped. One harness is
    /// switched by alias and reports a full id, so the two do not compare equal
    /// and nothing here pretends they do.
    HarnessModelState {
        model_id: String,
        harness_model: Option<String>,
        available: Vec<String>,
    },
    /// What became of a model switch the control plane asked for.
    ///
    /// Mirrors [`ShimToCp::CompactOutcome`] field for field, including `busy`
    /// separate from `ok` for the reason that message already documents: a
    /// refusal for want of a free turn is not a failure, nothing was attempted,
    /// and asking again in a moment works.
    ///
    /// The nonce is quoted back from [`CpToShim::SetHarnessModel`]. It is the
    /// control plane's own, like a compact's and unlike an approval's, because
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
    /// The resident shim accepted a terminal spawn notice through its harness
    /// sink. Operation identity makes a repeated notice idempotent there.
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
    /// The shim wrote the message to a harness that never confirms it read
    /// one. Not a claim that the model saw it.
    Delivered,
    Refused {
        detail: String,
    },
}

impl ShimToCp {
    /// Every message names its model, which is what lets a connection be
    /// bound to one identity on its first message of any kind rather than
    /// only on `SessionStarted`.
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
    /// A command addressed to one native conversation but carried by its
    /// authenticated execution owner's shim. The complete key and generation
    /// make the destination explicit; this is not a generic parent input.
    NativeCommand {
        target_model_id: String,
        key: crate::native::NativeKey,
        generation: u64,
        command: NativeCommand,
    },
    /// The operator's answer. `input` is the request's own input handed back,
    /// so the shim needs no memory of what it forwarded.
    ApprovalDecided {
        request_id: String,
        decision: crate::approval::Decision,
        input: serde_json::Value,
    },
    /// Summarise the conversation and carry on from the summary.
    ///
    /// How is the shim's business — the two harnesses do it by completely
    /// different means — and so is whether it can happen at all right now. The
    /// shim is the only process that knows whether a turn is running: the
    /// registry records when a turn *ended* and nothing anywhere records that
    /// one began, so `busy` can only be answered from here.
    ///
    /// Answered with [`ShimToCp::CompactOutcome`] quoting this nonce. Always
    /// answered: an instruction nobody answers becomes a silence the operator
    /// is told to interpret as a dead shim.
    Compact {
        nonce: String,
    },
    /// Run this model from now on.
    ///
    /// `harness_model` is in the harness's own vocabulary, exactly as the shim
    /// reported it on [`ShimToCp::HarnessModelState`]: the control plane
    /// refuses anything that was not on that list, so nothing here has to be
    /// mapped and nothing may be.
    ///
    /// How a switch happens, and whether it can happen at all right now, is the
    /// shim's business — one harness writes a line to the same stdin a turn is
    /// using, the other carries the model as a parameter of a request it has
    /// not made yet, and only the shim knows whether a turn is running.
    ///
    /// Answered with [`ShimToCp::HarnessModelOutcome`] quoting this nonce.
    /// Always answered: an instruction nobody answers becomes a silence the
    /// operator has to be told to interpret.
    SetHarnessModel {
        harness_model: String,
        nonce: String,
    },
    McpResponse {
        request_id: String,
        response: McpResponse,
    },
    /// Durable terminal result of an independent launch requested by this
    /// resident. The shim renders the typed result through its existing safe
    /// harness input path; it is separate from the phone trace marker.
    SpawnOutcomeNotice {
        operation_id: String,
        result: SpawnResult,
    },
    /// Durable terminal write-grant result, dispatched only after a known
    /// owner session registration and acknowledged by the shim sink.
    GrantOutcomeNotice {
        operation_id: String,
        resolution: crate::grant::GrantResolution,
    },
    /// Neutral daemon notices also use this existing safe harness input path.
    /// Their `disk-warning:` correlation ids do not name coordinator exchanges.
    ResidentMessage {
        message_id: String,
        request_id: String,
        text: String,
    },
}

/// Harness-neutral native command vocabulary. Harness-specific support stays
/// disabled until separately measured; adapters must answer unsupported.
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
    /// Ask one measured native task to stop cooperatively. This is not a hard
    /// stop of the independent owner and never claims that execution ended.
    Cancel {
        nonce: String,
    },
}

/// Renders the typed outcome as a stable model-visible message while keeping
/// the transport strongly typed and separate from ordinary user text.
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

/// The record shape for a user-authored message: the harness's own stdin
/// record and the trace store's account of what the operator sent share this
/// one definition, so they cannot drift apart.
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
/// The marker is deliberately absent from `user_message_line`: that line goes
/// to the harness's stdin, whose format is not ours to extend, and a harness
/// that refused it would mean messages silently not reaching the model. It
/// exists because the operator's message and a record the harness injects into
/// its own conversation — a skill's body, say — are the same shape on the
/// wire, and only this side knows which is which.
pub fn user_message_trace_value(text: &str) -> serde_json::Value {
    let mut v = user_message_value(text);
    v["tunel_origin"] = serde_json::json!("operator");
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_request_names_its_model_like_every_other_message() {
        // `model_id()` is what binds a connection to an identity on its first
        // message of any kind; a new variant missing from it would leave a
        // resident unregistered.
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
        // The note crosses to the shim here or nowhere: this is the only
        // message the operator's decision travels in. Folding it into `reply`
        // instead would put it through the split at `", "` that decides which
        // tapped label answered which question.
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
        // A deploy does not change a resident that is already running, so a
        // live shim built before the field existed keeps reading this message.
        // Absent rather than null is what keeps its bytes identical.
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
        // outlived a restart is talking to a newer daemon; the old verb must not
        // have moved.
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

    /// A pin, not a new behaviour: this passes the moment it compiles. It is
    /// here so a later edit to the enum cannot silently move an old verb.
    #[test]
    fn the_verbs_that_predate_this_one_still_decode() {
        // The shim and the control plane deploy together, but a shim that
        // outlived a restart is talking to a newer daemon.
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
        // The item crosses as the harness gave it, so the round trip has to
        // preserve a body this side never reads: the control plane hands it to
        // the publisher and the app draws it.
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
        // before it publishes anything. Without an end, the control plane
        // cannot know when it has the period, and must either flood or wait
        // forever.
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
        // The turn id is the one identity that survives the live/resumed
        // boundary — the same message is a UUID live and `item-1` on resume —
        // so a turn the tunnel watched can only be recognised on pick-up by
        // this.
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

    /// A pin, not a new behaviour: it passes the moment it compiles. It is here
    /// so growing the enum for the held period cannot silently move a verb a
    /// running shim is already sending.
    #[test]
    fn every_verb_that_predates_the_held_period_still_decodes() {
        // The shim and the control plane deploy together, but a shim that
        // outlived a restart is talking to a newer daemon.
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
        // The state that makes the second of the two "no number" sentences
        // sayable at all. Sending nothing here would make "reported without a
        // window" indistinguishable from "never reported", and the operator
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
        // Two different facts. `busy` means nothing was attempted and asking
        // again in a moment works; `failed` means the harness tried and could
        // not. One boolean collapses them and the phone then says the wrong
        // sentence about a session that is merely working.
        // The two differ in `busy` and in **nothing else**. An earlier version
        // of this test gave them different `detail`s, which made `assert_ne!`
        // pass on the detail alone — it stayed green with the `busy` field
        // deleted outright, which is the one thing it exists to prevent.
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
        // And the distinction survives the wire, not just the type.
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
        // Pinned by bytes, so growing the enum cannot silently move an old
        // verb. All nine that existed before this round, not a sample.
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
        // of any kind. And the two words: `model_id` is the resident,
        // `harness_model` is what it is running.
        let msg = ShimToCp::HarnessModelState {
            model_id: "tunel-abcd".into(),
            harness_model: Some("claude-opus-5".into()),
            available: vec!["opus".into(), "sonnet".into()],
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
        // model" are different facts the phone answers with different
        // sentences, so the two must not serialize the same way — and the list
        // is still worth sending in the first case.
        let unnamed = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: None,
            available: vec!["opus".into()],
        };
        let named = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: Some("opus".into()),
            available: vec!["opus".into()],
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
        // list that arrived short or reordered is a screen missing a model the
        // resident really offers.
        let msg = ShimToCp::HarnessModelState {
            model_id: "m".into(),
            harness_model: Some("claude-opus-5".into()),
            available: vec![
                "opus".into(),
                "sonnet".into(),
                "haiku".into(),
                "fable".into(),
            ],
        };
        let back: ShimToCp = serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        let ShimToCp::HarnessModelState { available, .. } = &back else {
            panic!("a reported model came back as something else: {back:?}");
        };
        assert_eq!(available, &["opus", "sonnet", "haiku", "fable"]);
        assert_eq!(back, msg);
    }

    #[test]
    fn a_model_switch_outcome_tells_busy_apart_from_failure() {
        // The same two facts `CompactOutcome` keeps apart, for the same
        // reason: `busy` means nothing was attempted and asking again in a
        // moment works, `failed` means the harness tried and could not. The
        // two values below differ in `busy` and in nothing else, so neither
        // assertion can pass on a difference in `detail`.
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
        // The control plane is holding a phone's request against this nonce; an
        // instruction that lost it is an outcome that can never be matched to
        // the tap that asked for it.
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
        // Pinned by bytes, so growing either enum cannot silently move a verb a
        // shim that outlived a restart is already sending or reading.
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
