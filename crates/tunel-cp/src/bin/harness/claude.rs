//! The Claude Code harness adapter.
//!
//! This file holds everything specific to Claude Code: the argv it takes, the
//! `stream-json` records it writes, the shape of a line it reads on stdin, and
//! the control channel it blocks on. Code outside this module depends on none
//! of it.
//!
//! `--verbose` is not optional: under `--print`, the harness refuses
//! `--output-format stream-json` without it.

use super::child_group::{self, Line, Lines};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tunel_cp::adapter::{user_message_line, CpToShim, ShimToCp};
mod children;

use super::{HarnessSink, HarnessSource, StartArgs, StartFailure, Started};

const PERMISSION_PROMPT_FLAG: &str = "--permission-prompt-tool";
const MAX_PENDING_RESIDENT_MESSAGES: usize = 64;

/// The models this shim offers until Claude answers its catalogue, and for
/// good when it never does: the launch wheel's fallback,
/// `launch_models::HARNESS_MODELS`, whose doc says why it is a constant.
use tunel_cp::launch_models::HARNESS_MODELS;

use tunel_cp::launch_models::claude::{parse_catalog, CatalogEntry};

fn fallback_offer() -> Vec<CatalogEntry> {
    HARNESS_MODELS
        .iter()
        .map(|alias| CatalogEntry {
            value: alias.to_string(),
            label: alias.to_string(),
            resolved: None,
        })
        .collect()
}

/// The only harness answer read as a successful model switch.
///
/// Measured on this machine, 31 August 2026: `/model sonnet` written to stdin
/// as an ordinary message came back as an assistant message and a `result`
/// whose text is ``Set model to `Sonnet 5` for this session only``
/// (`out-2-switch.txt`, same evidence directory).
///
/// The harness's answer for an unknown name was never captured, so no refusal
/// shape is recognised. Any other answer is reported as a failure carrying the
/// harness's own sentence. If the harness rewords this line, switches that
/// worked are reported as failures, which costs the operator a retry. Treating
/// unrecognised answers as success would instead leave the operator wrong
/// about which model they are paying for.
const MODEL_SET_PREFIX: &str = "Set model to ";

/// Whether a harness rejected the approval flag as an unknown option.
///
/// The flag is not listed in the harness's `--help`, so a future version may
/// drop it. The check reads the message rather than the exit status, because
/// every startup failure has the same status.
fn flag_is_unknown(stderr: &str) -> bool {
    stderr.contains("unknown option") && stderr.contains(PERMISSION_PROMPT_FLAG)
}

/// How long the probe waits for the harness to reject its arguments.
///
/// It is long because the answer costs an interpreter start-up, and the probe
/// runs once per resident. It is bounded because a harness that ignored the
/// incomplete argument list and ran would otherwise hold the launch open for
/// its whole life, and a resident that never starts writes no records and no
/// exit.
const PROBE_DEADLINE: Duration = Duration::from_secs(15);
const PROBE_POLL: Duration = Duration::from_millis(20);

/// Asks the harness, offline and without an API call, whether it still accepts
/// the approval flag.
///
/// `--print` with `--output-format stream-json` and no `--verbose`, over an
/// empty stdin, is rejected before any work is done, so the process exits in
/// both cases and only the message differs.
fn harness_knows_permission_prompt(claude_bin: &str) -> bool {
    probe_permission_prompt(claude_bin, PROBE_DEADLINE)
}

/// The probe with an explicit deadline, so a test can bound it.
fn probe_permission_prompt(claude_bin: &str, deadline: Duration) -> bool {
    let spawned = std::process::Command::new(claude_bin)
        .args([
            PERMISSION_PROMPT_FLAG,
            "stdio",
            "--print",
            "--output-format",
            "stream-json",
        ])
        .stdin(std::process::Stdio::null())
        // Discarded rather than piped: nothing reads it, and a harness that
        // filled the pipe would block indefinitely.
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn();
    // A harness that cannot be probed cannot be run either, and the spawn in
    // `start` reports that failure. Assume the flag is accepted.
    let Ok(mut child) = spawned else { return true };
    let until = Instant::now() + deadline;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= until => {
                // No answer says nothing about the flag, so this falls back to
                // the same assumption as an unrunnable harness. The probe is
                // killed and reaped, because this process remains the unit's
                // main process for the resident's whole life.
                let _ = child.kill();
                let _ = child.wait();
                return true;
            }
            Ok(None) => std::thread::sleep(PROBE_POLL),
            Err(_) => return true,
        }
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        use std::io::Read as _;
        let _ = pipe.read_to_string(&mut stderr);
    }
    !flag_is_unknown(&stderr)
}

/// The classification of one line of harness stdout.
#[derive(Debug)]
enum Classified {
    Send(ShimToCp),
    /// A control request this shim cannot project. The harness blocks on stdin
    /// until it is answered, and nothing downstream can answer: no pending
    /// entry exists, so the approval expiry never applies. The shim writes the
    /// error response, and the note goes to the control plane so the
    /// transcript explains the failure instead of showing raw JSON.
    Unanswerable {
        response: serde_json::Value,
        note: ShimToCp,
    },
    /// A `control_response` answering this shim's own context poll. It is
    /// never traced: the answer is tens of kilobytes of `/context` breakdown,
    /// and the trace store would send it to every device on every reading.
    ///
    /// `harness_model` is the `model` the same answer named, if any. It is
    /// separate because the usage goes to the gauge and the name goes to the
    /// row. At spawn this answer is the only source of the name, because
    /// `init`, which also names it, arrives only with the first turn.
    ContextRead {
        usage: ShimToCp,
        harness_model: Option<String>,
    },
}

/// The control channel's error response, which the harness reads as "this
/// client cannot do that": it rejects the pending request and the turn
/// continues. A success response is not used, because the success shape for
/// an unknown subtype is unknown, and an invented one could make the harness
/// act on a decision nobody made.
///
/// It does not unblock every subtype. The harness keeps a
/// `request_user_dialog` pending after an error response, because an error is
/// not a person's choice. The harness sends that subtype only to a client that
/// declared support for it during `initialize`, which this shim never does.
fn error_control_response(request_id: &str, error: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": error },
    })
}

/// Whether a turn is running, shared between `Sink` and `Source`.
///
/// Set when a message that starts a turn is delivered (a `UserMessage`, a
/// `Compact`, and the other inputs written as user messages), and cleared only
/// on a `result` record, never on an `assistant` message. An assistant message
/// is often followed by a tool call in the same turn, so clearing there would
/// let a compact start mid-turn. `result` was measured (Claude Code 2.1.251,
/// 30 August 2026) to follow every turn, including a compaction's.
///
/// The type wraps an `Arc<AtomicBool>` so the two operations performed on it,
/// starting a turn and reading the record that ends one, have names instead
/// of repeating the ordering argument at every call site.
#[derive(Clone, Default)]
struct TurnState(Arc<AtomicBool>);

impl TurnState {
    fn began(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_running(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Clears the flag on the record that ends a turn. The type's doc comment
    /// explains why that is `result` and not `assistant`.
    fn saw(&self, record: &serde_json::Value) {
        if record["type"] == "result" {
            self.0.store(false, Ordering::SeqCst);
        }
    }
}

/// Creates the request ids for this shim's own `get_context_usage` polls, and
/// stores the outstanding one so its answer can be distinguished from other
/// `control_response` records.
///
/// The ids use the prefix `tunel-ctx-`, which nothing else in this shim uses,
/// so they do not collide with request ids the harness creates.
struct ContextPoller {
    next_id: u64,
    outstanding: Option<String>,
}

impl ContextPoller {
    fn new() -> Self {
        Self {
            next_id: 0,
            outstanding: None,
        }
    }

    fn next_request_id(&mut self) -> String {
        self.next_id += 1;
        let id = format!("tunel-ctx-{}", self.next_id);
        self.outstanding = Some(id.clone());
        id
    }

    /// The line to write to the harness's stdin. It goes through
    /// `Sink::write_line`, the path that writes the `Unanswerable` refusal,
    /// which is already shown to reach the harness.
    fn poll_line(&mut self) -> String {
        let id = self.next_request_id();
        serde_json::json!({
            "type": "control_request",
            "request_id": id,
            "request": { "subtype": "get_context_usage" }
        })
        .to_string()
    }

    /// Whether `request_id` answers the outstanding poll. The outstanding id
    /// is cleared on a match, so a second response quoting the same id (which
    /// should not happen) is not taken as the answer to a later poll.
    fn consumes(&mut self, request_id: &str) -> bool {
        if self.outstanding.as_deref() == Some(request_id) {
            self.outstanding = None;
            true
        } else {
            false
        }
    }
}

/// Projects a `get_context_usage` response's `response.response` body onto
/// the four numbers the adapter contract carries.
///
/// A response without `totalTokens`
/// yields no `ContextUsage`, because that field is not optional. Every other
/// field is `None` when absent, never estimated. `threshold_pct` is `None`
/// whenever `isAutoCompactEnabled` is not `true`, because with auto-compaction
/// off the threshold does not apply to this session.
fn project_context_usage(model_id: &str, response: &serde_json::Value) -> Option<ShimToCp> {
    let used = response.get("totalTokens")?.as_u64()?;
    let window = response.get("rawMaxTokens").and_then(|v| v.as_u64());
    let pct = response
        .get("percentage")
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok());
    let auto_compact_enabled = response
        .get("isAutoCompactEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let threshold_pct = if auto_compact_enabled {
        match (
            response
                .get("autoCompactThreshold")
                .and_then(|v| v.as_u64()),
            window,
        ) {
            (Some(threshold), Some(window)) if window > 0 => {
                Some(((threshold as f64 / window as f64) * 100.0).round() as u16)
            }
            _ => None,
        }
    } else {
        None
    };
    Some(ShimToCp::ContextUsage {
        model_id: model_id.to_string(),
        used,
        window,
        pct,
        threshold_pct,
    })
}

/// Classifies one line of harness stdout for the control plane.
///
/// A control request the shim understands is sent as an approval instead of a
/// trace record. The control plane writes its trace record, so it appears in
/// the transcript exactly once. A control request the shim does not
/// understand is *answered* immediately. The permission flag is not in the
/// harness's `--help`, so a version may rename `can_use_tool` or add a
/// subtype, and each such request would otherwise block the resident
/// indefinitely, with raw JSON in the trace as the only symptom.
#[cfg(test)]
fn classify_line(record: &serde_json::Value, model_id: &str) -> Classified {
    classify_line_with(record, model_id, &mut ContextPoller::new())
}

/// [`classify_line`] with a poller that holds the id of this shim's own
/// outstanding poll, if any. A `control_response` quoting an id the poller did
/// not create answers some other request and is traced unchanged.
fn classify_line_with(
    record: &serde_json::Value,
    model_id: &str,
    poller: &mut ContextPoller,
) -> Classified {
    if let Some(request) = tunel_cp::approval::parse_control_request(record) {
        return Classified::Send(ShimToCp::ApprovalRequested {
            model_id: model_id.to_string(),
            request: Box::new(request),
        });
    }
    if record.get("type").and_then(|t| t.as_str()) == Some("control_response") {
        if let Some(request_id) = record
            .get("response")
            .and_then(|r| r.get("request_id"))
            .and_then(|r| r.as_str())
        {
            if poller.consumes(request_id) {
                let body = record
                    .get("response")
                    .and_then(|r| r.get("response"))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                return match project_context_usage(model_id, &body) {
                    Some(usage) => Classified::ContextRead {
                        usage,
                        harness_model: body
                            .get("model")
                            .and_then(|m| m.as_str())
                            .map(str::to_string),
                    },
                    // The harness answered this shim's poll in an unexpected
                    // shape. The note omits the body, because this branch
                    // exists to keep that body out of the trace.
                    None => Classified::Send(ShimToCp::Trace {
                        model_id: model_id.to_string(),
                        record: serde_json::json!({
                            "type": "tunel",
                            "subtype": "context_usage_unreadable",
                            "detail": "the harness answered this shim's own context poll, but \
                                       not in the shape a context reading is projected from",
                        }),
                    }),
                };
            }
        }
    }
    // Only a request blocks the harness. A `control_response` or a
    // `control_cancel_request` on this stream refers to something already
    // resolved, and needs no answer.
    if record.get("type").and_then(|t| t.as_str()) == Some("control_request") {
        if let Some(request_id) = record.get("request_id").and_then(|r| r.as_str()) {
            let subtype = record
                .get("request")
                .and_then(|r| r.get("subtype"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            return Classified::Unanswerable {
                response: error_control_response(
                    request_id,
                    "tunel: this control request is not one the remote approval channel knows \
                     how to put to a person, so it cannot be answered",
                ),
                note: ShimToCp::Trace {
                    model_id: model_id.to_string(),
                    record: serde_json::json!({
                        "type": "tunel",
                        "subtype": "unknown_control_request",
                        "request_id": request_id,
                        "request_subtype": subtype,
                        "detail": "the harness asked something this resident's adapter does not \
                                   understand; it was refused so the harness is not left waiting, \
                                   and nothing was put to the operator",
                    }),
                },
            };
        }
    }
    Classified::Send(ShimToCp::Trace {
        model_id: model_id.to_string(),
        record: record.clone(),
    })
}

/// Whether `record` is Claude's replayed copy of a line this shim wrote to its
/// stdin.
///
/// With `--replay-user-messages`, Claude echoes each line it reads on stdin as
/// a `type:"user"` record with `isReplay: true` and the same content, and this
/// shim is the only writer of that stdin. Each such line is already in the
/// trace, stored by the control plane when it was sent, so the copy would be
/// a second row. No record of what was written is kept: a repeated or late
/// copy is recognised the same way as the first.
///
/// Two records carry `isReplay: true` without being such a copy, and both stay
/// in the trace. A sub-agent's record names its parent call or its agent and
/// belongs to the child. A local command's output (text starting
/// `<local-command-stdout>`, such as the `Compacted` line after `/compact`)
/// carries the flag even when nothing wrote it.
fn is_replayed_input(record: &serde_json::Value) -> bool {
    if record["type"] != "user" || record["isReplay"] != true {
        return false;
    }
    if !record["parent_tool_use_id"].is_null() || !record["agent_id"].is_null() {
        return false;
    }
    let content = &record["message"]["content"];
    let text = match content.as_str() {
        Some(text) => text.to_string(),
        None => content
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
    };
    !text.trim_start().starts_with("<local-command-stdout>")
}

fn spawn_harness(args: &StartArgs, approval_channel: bool) -> std::io::Result<Child> {
    let mut cmd = std::process::Command::new(&args.harness_bin);
    cmd.current_dir(&args.dir)
        .arg("--print")
        .args(["--input-format", "stream-json"])
        .args(["--output-format", "stream-json"])
        .arg("--verbose")
        // Forwards each line a sub-agent writes, marked with its `agent_id`,
        // so the child's conversation can be shown. Without it only a child's
        // final reply arrives (measured on 2.1.296 and 2.1.304).
        .arg("--forward-subagent-text")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    if args.claude_correlated_echo_acceptance_enabled {
        // Enabled only for Claude versions where a live capture showed the
        // echo carrying the correlated UUID and payload. Without this flag
        // Claude accepts stream-json input but emits no acknowledgment the
        // shim can match to a coordinator message.
        cmd.arg("--replay-user-messages");
    }
    if approval_channel {
        cmd.args([PERMISSION_PROMPT_FLAG, "stdio"]);
    }
    if let Some(sid) = &args.resume {
        cmd.args(["--resume", sid]);
    }
    if let Some(tools) = &args.allowed_tools {
        cmd.args(["--allowed-tools", tools]);
    }
    if let Some(harness_model) = &args.harness_model {
        // Passed only when the operator chose a model. Otherwise the harness's
        // own configuration decides, and a name passed here would override it.
        //
        // Measured to apply on a resume of the same session id, with the turn
        // running on the named model (`out-3-resume.txt`, in the evidence
        // directory `HARNESS_MODELS` cites). So a stored choice is reapplied
        // through argv rather than through a `/model` line written into the
        // transcript on every pick-up.
        cmd.args(["--model", harness_model]);
    }
    if args.mcp_enabled && tunel_cp::mcp::CLAUDE_MCP_ADOPTION_ENABLED {
        let resident_bin = std::env::current_exe()?;
        cmd.args(tunel_cp::mcp::claude_process_config_args(&resident_bin));
    }
    cmd.process_group(0).spawn()
}

/// Claude's stdin, and the only code that encodes a message from the operator
/// into bytes this harness reads.
pub struct Sink {
    /// Behind a mutex because two threads write here: each connection's reader
    /// thread, while its connection lasts, and the stdout loop answering a
    /// control request the shim cannot project.
    stdin: Mutex<super::input::Input>,
    model_id: String,
    /// Whether a `type:user` echo settles a coordinator message. This echo is a
    /// versioned contract separate from the MCP transport, and stays off
    /// unless its own compatibility check enables it.
    claude_correlated_echo_acceptance_enabled: bool,
    /// Shared with `Source`: set here (the control-plane reader thread, inside
    /// `deliver`), cleared on the stdout loop. See [`TurnState`].
    turn: TurnState,
    /// Messages this shim produces without harness output. `deliver` runs on a
    /// connection's reader thread, and the only route from there to the link
    /// is the main loop calling `Source::next_message`, which is usually
    /// blocked reading the harness's stdout. A `busy` compact answer must be
    /// sent without the harness writing anything, so it is queued here, and
    /// `Source::next_message` drains this queue before it blocks again.
    outbound: Arc<Mutex<VecDeque<ShimToCp>>>,
    /// The nonce of a compact sent to the harness and not yet answered. Set
    /// once the `/compact` line is written, and taken by the stdout loop when
    /// it reads the harness's outcome record. A compact answered `busy` never
    /// sets it, because nothing was sent.
    pending_compact: Mutex<Option<String>>,
    /// The nonce of a model switch written to the harness and not yet
    /// answered. Like `pending_compact`, it exists because the harness's
    /// answer does not name the request it answers, so the shim must store
    /// the nonce the control plane is waiting on. A switch answered `busy`
    /// never sets it, because nothing was sent.
    pending_harness_model: Mutex<Option<String>>,
    /// Coordinator messages whose stream-json user records Claude has not yet
    /// echoed back, keyed by message id.
    pending_resident_messages: Mutex<HashMap<String, PendingResidentMessage>>,
}

struct PendingResidentMessage {
    request_id: String,
    envelope: String,
}

impl Sink {
    #[cfg(test)]
    pub(crate) fn recording_resident_sink(stdin: ChildStdin, model_id: String) -> Arc<Self> {
        Arc::new(Self::new(stdin, model_id, false))
    }

    #[cfg(test)]
    pub(crate) fn take_resident_outcome(&self) -> Option<ShimToCp> {
        self.pop_outbound()
    }

    fn new(
        stdin: ChildStdin,
        model_id: String,
        claude_correlated_echo_acceptance_enabled: bool,
    ) -> Self {
        Self {
            stdin: Mutex::new(super::input::Input::new(stdin)),
            model_id,
            claude_correlated_echo_acceptance_enabled,
            turn: TurnState::default(),
            outbound: Arc::default(),
            pending_compact: Mutex::new(None),
            pending_harness_model: Mutex::new(None),
            pending_resident_messages: Mutex::new(HashMap::new()),
        }
    }

    fn write_line(&self, line: &str) -> anyhow::Result<()> {
        self.write_completed(line, None)
    }

    fn write_completed(
        &self,
        line: &str,
        completed: Option<Box<dyn FnOnce(bool) + Send>>,
    ) -> anyhow::Result<()> {
        let mut stdin = self.stdin.lock().expect("harness stdin");
        writeln!(stdin, "{line}").and_then(|()| stdin.flush_completed(completed))?;
        Ok(())
    }

    #[cfg(test)]
    fn turn(&self) -> &TurnState {
        &self.turn
    }

    /// The oldest message `deliver` queued without harness output, or `None`.
    /// `Source::next_message` drains these before it blocks on the harness's
    /// stdout.
    fn pop_outbound(&self) -> Option<ShimToCp> {
        self.outbound.lock().expect("outbound").pop_front()
    }

    /// Settles a coordinator message on a `type:user` echo whose text equals
    /// the message exactly, and only when the echo contract is enabled. No
    /// assistant output or unrelated trace line can settle it.
    fn resident_message_outcome(&self, record: &serde_json::Value) -> Option<ShimToCp> {
        if !self.claude_correlated_echo_acceptance_enabled {
            return None;
        }
        if record["type"].as_str() != Some("user") {
            return None;
        }
        let content = record["message"]["content"].as_array()?;
        let text = content
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut pending = self
            .pending_resident_messages
            .lock()
            .expect("pending resident messages");
        let matched = pending
            .iter()
            .find(|(_, message)| text == message.envelope)
            .map(|(message_id, message)| (message_id.clone(), message.request_id.clone()))?;
        pending.remove(&matched.0);
        Some(ShimToCp::ResidentMessageOutcome {
            model_id: self.model_id.clone(),
            message_id: matched.0,
            request_id: matched.1,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
        })
    }

    /// Drains the outbound queue, so a test can inspect what `deliver` queued
    /// without harness output.
    #[cfg(test)]
    fn take_outbound(&self) -> Vec<ShimToCp> {
        self.outbound.lock().expect("outbound").drain(..).collect()
    }

    fn deliver_compact(&self, nonce: &str) -> anyhow::Result<()> {
        if self.turn.is_running() {
            self.outbound
                .lock()
                .expect("outbound")
                .push_back(ShimToCp::CompactOutcome {
                    model_id: self.model_id.clone(),
                    nonce: nonce.to_string(),
                    ok: false,
                    busy: true,
                    detail: None,
                });
            return Ok(());
        }
        self.turn.began();
        match self.write_line(&user_message_line("/compact")) {
            Ok(()) => {
                *self.pending_compact.lock().expect("pending compact") = Some(nonce.to_string());
                Ok(())
            }
            Err(err) => Err(err.context(format!("a compact was not delivered: {nonce}"))),
        }
    }

    /// The name is not checked here, deliberately. The control plane refuses
    /// any name not on the list this shim reported, so every name arriving
    /// here is one this shim offered. A second check would be a second list to
    /// keep in step, and would report a control-plane fault as a harness one.
    ///
    /// Answers `busy` while a turn is running, as `deliver_compact` does, for
    /// a reason that applies here too. The line goes to the stdin a running
    /// turn is reading, so it would arrive mid-turn with unmeasured effects,
    /// and a message sent after a compaction turn starts but before it
    /// identifies itself is folded into the summary. A `/model sonnet` line
    /// folded into a summary is worse than a tap the operator can repeat.
    fn deliver_harness_model(&self, harness_model: &str, nonce: &str) -> anyhow::Result<()> {
        if self.turn.is_running() {
            self.outbound
                .lock()
                .expect("outbound")
                .push_back(ShimToCp::HarnessModelOutcome {
                    model_id: self.model_id.clone(),
                    nonce: nonce.to_string(),
                    ok: false,
                    busy: true,
                    detail: None,
                });
            return Ok(());
        }
        self.turn.began();
        match self.write_line(&user_message_line(&format!("/model {harness_model}"))) {
            Ok(()) => {
                *self
                    .pending_harness_model
                    .lock()
                    .expect("pending harness model") = Some(nonce.to_string());
                Ok(())
            }
            Err(err) => Err(err.context(format!("a model switch was not delivered: {nonce}"))),
        }
    }
}

impl HarnessSink for Sink {
    fn deliver(&self, msg: &CpToShim) -> anyhow::Result<()> {
        match msg {
            CpToShim::UserMessage { text } => {
                self.turn.began();
                self.write_line(&user_message_line(text)).map_err(|err| {
                    err.context(format!("a user message was not delivered: {text:?}"))
                })
            }
            CpToShim::NativeCommand { .. } => {
                anyhow::bail!("unsupported: native commands are disabled for this harness")
            }
            CpToShim::Compact { nonce } => self.deliver_compact(nonce),
            CpToShim::SetHarnessModel {
                harness_model,
                nonce,
            } => self.deliver_harness_model(harness_model, nonce),
            CpToShim::ApprovalDecided {
                request_id,
                decision,
                input,
            } => self
                .write_line(
                    &tunel_cp::approval::control_response(request_id, decision, input).to_string(),
                )
                // The harness is blocked on this answer and nothing else will
                // unblock it. If the write fails, the control plane's expiry
                // eventually resolves the record on its side.
                .map_err(|err| {
                    err.context(format!(
                        "an approval decision was not delivered: {request_id}"
                    ))
                }),
            CpToShim::McpResponse { .. } => Ok(()),
            CpToShim::SpawnOutcomeNotice {
                operation_id,
                result,
            } => {
                let text = tunel_cp::adapter::spawn_outcome_notice_text(operation_id, result);
                self.turn.began();
                self.write_line(&user_message_line(&text)).map_err(|err| {
                    err.context(format!("a spawn outcome was not delivered: {operation_id}"))
                })
            }
            CpToShim::GrantOutcomeNotice {
                operation_id,
                resolution,
            } => {
                let text = tunel_cp::adapter::grant_outcome_notice_text(operation_id, resolution);
                self.turn.began();
                self.write_line(&user_message_line(&text)).map_err(|err| {
                    err.context(format!(
                        "a write-grant outcome was not delivered: {operation_id}"
                    ))
                })
            }
            CpToShim::ResidentMessage { .. } => {
                let CpToShim::ResidentMessage {
                    message_id,
                    request_id,
                    text,
                } = msg
                else {
                    unreachable!()
                };
                if self.claude_correlated_echo_acceptance_enabled {
                    let mut pending = self
                        .pending_resident_messages
                        .lock()
                        .expect("pending resident messages");
                    if pending.len() >= MAX_PENDING_RESIDENT_MESSAGES {
                        if let Some(oldest) = pending.keys().next().cloned() {
                            pending.remove(&oldest);
                        }
                    }
                    pending.insert(
                        message_id.clone(),
                        PendingResidentMessage {
                            request_id: request_id.clone(),
                            envelope: text.clone(),
                        },
                    );
                }
                self.turn.began();
                let completed = if !self.claude_correlated_echo_acceptance_enabled {
                    let outbound = Arc::clone(&self.outbound);
                    let model_id = self.model_id.clone();
                    let message_id = message_id.clone();
                    let request_id = request_id.clone();
                    Some(Box::new(move |written| {
                        let outcome = if written {
                            tunel_cp::adapter::ResidentMessageOutcome::Delivered
                        } else {
                            tunel_cp::adapter::ResidentMessageOutcome::Refused {
                                detail: "The harness input closed before the message was written."
                                    .into(),
                            }
                        };
                        outbound.lock().expect("outbound").push_back(
                            ShimToCp::ResidentMessageOutcome {
                                model_id,
                                message_id,
                                request_id,
                                outcome,
                            },
                        );
                    }) as Box<dyn FnOnce(bool) + Send>)
                } else {
                    None
                };
                if let Err(error) = self.write_completed(&user_message_line(text), completed) {
                    self.pending_resident_messages
                        .lock()
                        .expect("pending resident messages")
                        .remove(message_id);
                    return Err(
                        error.context(format!("coordinator message {message_id} was not written"))
                    );
                }
                // The writer queues `Delivered` only after the complete record
                // has reached stdin, never when it is only enqueued.
                Ok(())
            }
        }
    }
}

/// Claude's stdout, as a stream of messages for the control plane.
pub struct Source {
    model_id: String,
    authority_generation: Option<String>,
    authority_revision: Option<String>,
    lines: Lines,
    child: Child,
    /// The same stdin the link's readers write to. The stdout loop uses it to
    /// refuse a control request nothing downstream can answer, and that
    /// refusal must not wait on the control plane, because the harness is
    /// blocked on it.
    sink: Arc<Sink>,
    /// Messages produced from lines and not yet returned. An `init` line yields
    /// several messages (the session id the registry needs, and the record the
    /// transcript keeps verbatim), so lines and messages are not one to one.
    queue: VecDeque<ShimToCp>,
    /// This shim's own `get_context_usage` polls. It lives on `Source` because
    /// only the stdout loop creates a poll or reads its answer.
    poller: ContextPoller,
    /// The harness's sub-agents, identified from its own records.
    children: children::Children,
    /// Whether the private tunel MCP server was configured for this harness.
    /// When it is, the server's `launch_resident` tool is allowed without a
    /// card.
    mcp: bool,
    /// The models this resident offers: the fallback aliases until Claude
    /// answers the catalogue request written at spawn, then its catalogue.
    offered: Vec<CatalogEntry>,
    /// The model last reported, kept so a state published for the catalogue
    /// does not drop a name the poll or `init` already gave.
    last_model: Option<String>,
}

impl HarnessSource for Source {
    fn next_message(&mut self) -> Option<ShimToCp> {
        loop {
            if let Some(msg) = self.queue.pop_front() {
                return Some(msg);
            }
            // Drained before blocking, because a message `Sink::deliver` queued
            // without harness output has no other route to the link. See
            // `Sink::outbound`.
            if let Some(msg) = self.sink.pop_outbound() {
                return Some(msg);
            }
            let line = match self.lines.recv_timeout(Duration::from_millis(250)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    // Join the input worker before the final drain, because an
                    // accepted coordinator write may still queue its outcome.
                    self.lines.join();
                    return self.sink.pop_outbound();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Ok(Line::Complete(line)) => line,
                Ok(Line::Failed {
                    invalid_text,
                    detail,
                }) => {
                    self.queue.push_back(ShimToCp::Trace {
                        model_id: self.model_id.clone(),
                        record: serde_json::json!({"type":"tunel",
                            "subtype": child_group::failure_subtype(invalid_text, detail),
                            "detail": detail}),
                    });
                    self.lines.terminate(&mut self.child);
                    continue;
                }
                Ok(Line::HistoryOverflow(_)) => unreachable!("Claude has no history RPC exception"),
            };
            self.classify(&line);
        }
    }

    fn wait(&mut self) -> i32 {
        self.lines.join();
        match self.child.wait() {
            Ok(status) => status.code().unwrap_or(-1),
            Err(err) => {
                tracing::warn!("could not wait for the harness: {err}");
                -1
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.lines.terminate(&mut self.child);
    }
}

impl Source {
    /// Converts one line of harness stdout into messages for the control
    /// plane, queued in the order they must be sent.
    ///
    /// Every record the harness writes reaches the control plane, but not all
    /// as trace. A control request becomes `ApprovalRequested` instead, because
    /// the control plane writes its trace record, and forwarding it as trace
    /// too would put it in the transcript twice. A sub-agent's record goes to
    /// its native channel. The one record not forwarded at all is a replayed
    /// copy of this shim's own input (`is_replayed_input`), after it has been
    /// offered to the coordinator matcher: the line is already in the trace.
    /// Everything else is traced verbatim, and a line that is not valid JSON is
    /// forwarded wrapped with its raw text rather than dropped. The init record also yields `SessionStarted`, because the
    /// registry needs the session id to resume the session later.
    fn classify(&mut self, line: &str) {
        let mut record = serde_json::from_str::<serde_json::Value>(line).unwrap_or_else(|err| {
            tracing::warn!("harness emitted a line that is not valid JSON: {err}: {line:?}");
            serde_json::json!({ "type": "unparsed", "raw": line })
        });
        if record["type"] == "system" && record["subtype"] == "init" {
            if let Some(sid) = record["session_id"].as_str() {
                self.children.session = sid.into();
            }
        }
        // The answer to the catalogue request written at spawn. Never traced
        // and never a turn, whatever it says: an older Claude answers an
        // error, and an unusable catalogue leaves the fallback offered.
        if record["type"] == "control_response"
            && record["response"]["request_id"] == tunel_cp::launch_models::claude::REQUEST_ID
        {
            if let Some(catalog) = parse_catalog(&record) {
                self.offered = catalog.entries;
                self.queue.push_back(self.model_state());
            }
            return;
        }
        // A sub-agent's records, and the harness's task records about them,
        // never reach the owner's conversation.
        if let Some(routed) = self.children.route(&self.model_id, &record) {
            self.queue.extend(routed);
            return;
        }
        if self.mcp {
            if record["type"] == "control_response"
                && record["response"]["request_id"] == "tunel-mcp-initialize"
            {
                return;
            }
            if let Some(request) = tunel_cp::approval::parse_control_request(&record) {
                if request.tool_name == "mcp__tunel__launch_resident"
                    && tunel_cp::mcp::decode_tool_call("launch_resident", request.input.clone())
                        .is_ok()
                {
                    // This only allows the call to reach the control plane's
                    // private authenticated tool. The control plane's
                    // same-or-narrower authority checks still decide whether a
                    // resident may launch.
                    let response = tunel_cp::approval::control_response(
                        &request.request_id,
                        &tunel_cp::approval::Decision::Allow { suggestion: None },
                        &request.input,
                    );
                    if let Err(err) = self.sink.write_line(&response.to_string()) {
                        tracing::warn!("private MCP permission response failed: {err}");
                    }
                    return;
                }
            }
        }
        let delegation = self.children.delegation(&self.model_id, &mut record);
        let had_delegation = !delegation.is_empty();
        self.queue.extend(delegation);
        if had_delegation
            && record["message"]["content"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return;
        }
        // Cleared here, on the stdout loop, never on `Sink::deliver`'s thread.
        // See `TurnState`.
        self.sink.turn.saw(&record);
        if let Some(outcome) = self.sink.resident_message_outcome(&record) {
            // The coordinator message is already in the trace as a typed
            // record. Only this exact echo is dropped, and operator messages
            // are traced as usual.
            self.queue.push_back(outcome);
            return;
        }
        if is_replayed_input(&record) {
            // A copy of a line this shim wrote, already traced when it was
            // sent. Offered to the coordinator matcher above first, so a
            // coordinator message is still settled by its echo.
            return;
        }
        if record["type"] == "system" && record["subtype"] == "init" {
            if let Some(sid) = record["session_id"].as_str() {
                self.queue.push_back(ShimToCp::SessionStarted {
                    model_id: self.model_id.clone(),
                    session_id: sid.to_string(),
                    authority_generation: self.authority_generation.clone(),
                    authority_revision: self.authority_revision.clone(),
                    resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unrestricted),
                });
            }
            // `model` in `init` is the only place this harness states which
            // model it is running, and `init` is repeated on every turn. So a
            // switch is confirmed here one turn later, from the harness's own
            // record rather than from the phone's request. It is reported
            // outside the session-id branch because an init without a session
            // id still names a model.
            //
            // `None` when the field is absent means the harness has not named
            // its model, which differs from any name. The list is reported in
            // both cases.
            self.last_model = record["model"].as_str().map(str::to_string);
            self.queue.push_back(self.model_state());
            // A turn boundary, so the shim polls here. The harness was measured
            // answering a poll mid-turn (2.1.251: 250 ms after a user message,
            // before that turn's `result`), but polling only at boundaries is
            // where the number changes and costs far less traffic. The first
            // poll comes earlier: `session_over` writes it at spawn, because
            // `init` does not arrive until the first turn.
            self.poll_context();
        }
        if record["type"] == "result" {
            // A compaction also ends with a `result` (measured on 2.1.251), so
            // this refreshes the gauge as soon as a compaction ends, without
            // waiting for the operator's next turn.
            self.poll_context();
        }
        if let Some(outcome) = self.compact_outcome_from(&record) {
            self.queue.push_back(outcome);
        }
        if let Some(outcome) = self.harness_model_outcome_from(&record) {
            self.queue.push_back(outcome);
        }
        match classify_line_with(&record, &self.model_id, &mut self.poller) {
            Classified::Send(msg) => self.queue.push_back(msg),
            Classified::ContextRead {
                usage,
                harness_model,
            } => {
                // Reported only when the answer named a model. `None` here
                // would mean "the answer did not say", which the control plane
                // cannot distinguish from "the harness has no model", and it
                // would overwrite a name already held. The `init` branch does
                // report `None`, because there the harness restates its state
                // and the field is missing.
                if let Some(harness_model) = harness_model {
                    self.last_model = Some(harness_model);
                    self.queue.push_back(self.model_state());
                }
                self.queue.push_back(usage);
            }
            Classified::Unanswerable { response, note } => {
                // Answered before the note is queued, without waiting on the
                // control plane, because the harness is blocked on this line
                // and the note only goes to the transcript.
                if let Err(err) = self.sink.write_line(&response.to_string()) {
                    tracing::warn!(
                        "failed to refuse an unrecognised control request on harness stdin: {err}"
                    );
                }
                self.queue.push_back(note);
            }
        }
    }

    /// The model last reported and the models offered, as one state. The
    /// ids are the catalogue's values, which a switch sends as `/model`.
    fn model_state(&self) -> ShimToCp {
        ShimToCp::HarnessModelState {
            model_id: self.model_id.clone(),
            harness_model: self.last_model.clone(),
            available: self.offered.iter().map(|e| e.value.clone()).collect(),
            entries: self
                .offered
                .iter()
                .map(|e| proto::payload::HarnessModelEntry {
                    id: e.value.clone(),
                    label: e.label.clone(),
                    resolved: e.resolved.clone(),
                })
                .collect(),
        }
    }

    /// Writes this shim's own `get_context_usage` request to the harness's
    /// stdin without waiting. The answer, if any, arrives later as an ordinary
    /// stdout line.
    fn poll_context(&mut self) {
        let line = self.poller.poll_line();
        if let Err(err) = self.sink.write_line(&line) {
            tracing::warn!("could not poll the harness for its context usage: {err}");
        }
    }

    /// Recognises the two `system`/`status` shapes measured on Claude Code
    /// 2.1.251 for the end of a compaction (`compact_result: "success"`, or
    /// `"failed"` with a `compact_error` sentence), and converts one into the
    /// outcome of the compact this shim sent to the harness.
    ///
    /// `None` when the record is not one of those shapes, and when no compact
    /// is outstanding: the harness also compacts on its own (`trigger` other
    /// than `"manual"`), and no phone is waiting for that outcome.
    fn compact_outcome_from(&self, record: &serde_json::Value) -> Option<ShimToCp> {
        if record["type"] != "system" || record["subtype"] != "status" {
            return None;
        }
        if !record["status"].is_null() {
            return None;
        }
        let compact_result = record.get("compact_result")?.as_str()?;
        let nonce = self
            .sink
            .pending_compact
            .lock()
            .expect("pending compact")
            .take()?;
        let detail = record
            .get("compact_error")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Some(ShimToCp::CompactOutcome {
            model_id: self.model_id.clone(),
            nonce,
            ok: compact_result == "success",
            busy: false,
            detail,
        })
    }

    /// Recognises the outcome of a model switch *this shim requested*: the
    /// `result` record ending the turn the `/model` line started, whose text
    /// is the sentence the operator is shown.
    ///
    /// `None` when no switch is outstanding, which covers every ordinary turn,
    /// since every turn ends in a `result`.
    ///
    /// Only the measured sentence counts as success (see `MODEL_SET_PREFIX`
    /// for what was and was not captured). Everything else is a failure
    /// carrying whatever the harness said: an errored result, a result whose
    /// text is missing or not a string, or an unknown sentence. The refusal
    /// shape was never captured, so reading an unrecognised answer as success
    /// would report a switch on no evidence.
    ///
    /// `detail` carries the sentence verbatim in both cases. On failure it is
    /// the only record of what happened, and on success it names the model
    /// the harness switched to.
    fn harness_model_outcome_from(&self, record: &serde_json::Value) -> Option<ShimToCp> {
        if record["type"] != "result" {
            return None;
        }
        let nonce = self
            .sink
            .pending_harness_model
            .lock()
            .expect("pending harness model")
            .take()?;
        let sentence = record.get("result").and_then(|v| v.as_str());
        let errored = record
            .get("is_error")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Some(ShimToCp::HarnessModelOutcome {
            model_id: self.model_id.clone(),
            nonce,
            ok: !errored && sentence.is_some_and(|s| s.trim_start().starts_with(MODEL_SET_PREFIX)),
            busy: false,
            detail: sentence.map(str::to_string),
        })
    }
}

/// Splits a running harness process into its `Sink` and `Source`, and sends
/// the first context poll.
///
/// The poll is sent here, before the harness writes anything, because Claude
/// writes nothing, not even `init`, until its first turn. Without this poll a
/// resident's row would show a dash and no model name until the operator sent
/// a message. A freshly spawned harness answers the poll with no turn started
/// (measured on 2.1.263, 1.3 s after spawn, naming the model), and that answer
/// fills in both.
#[cfg(test)]
fn session_over(child: Child, model_id: &str) -> (Arc<Sink>, Source) {
    session_over_with_echo_gate(child, model_id, false)
}

fn session_over_with_echo_gate(
    mut child: Child,
    model_id: &str,
    claude_correlated_echo_acceptance_enabled: bool,
) -> (Arc<Sink>, Source) {
    let sink = Arc::new(Sink::new(
        child.stdin.take().expect("piped stdin"),
        model_id.to_string(),
        claude_correlated_echo_acceptance_enabled,
    ));
    let stdout = child.stdout.take().expect("piped stdout");
    let mut source = Source {
        model_id: model_id.to_string(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(stdout, child.id()).with_input(sink.stdin.lock().unwrap().status()),
        child,
        sink: Arc::clone(&sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
        offered: fallback_offer(),
        last_model: None,
    };
    source.poll_context();
    // Asked after the first poll, so the poll that names the model is not
    // held behind it. Claude answers before any turn and without an
    // `initialize` first, as on the launch wheel's start. The answer is read
    // in `Source::classify`.
    if let Err(err) = sink.write_line(&tunel_cp::launch_models::claude::request().to_string()) {
        tracing::warn!("could not ask the harness for its model catalogue: {err}");
    }
    (sink, source)
}

fn session_over_for_launch(child: Child, args: &StartArgs) -> (Arc<Sink>, Source) {
    let (sink, mut source) = session_over_with_echo_gate(
        child,
        &args.model_id,
        args.claude_correlated_echo_acceptance_enabled,
    );
    source.authority_generation = args.authority_generation.clone();
    source.authority_revision = args.authority_revision.clone();
    source.mcp = args.mcp_enabled && tunel_cp::mcp::claude_mcp_supported(&args.harness_bin);
    source.children.session = args.resume.clone().unwrap_or_default();
    if args.mcp_enabled {
        // Writes `initialize` at spawn. Before this request, only the process
        // start was observable, not MCP initialization. The request starts no
        // turn.
        let _ = sink.write_line(r#"{"type":"control_request","request_id":"tunel-mcp-initialize","request":{"subtype":"initialize"}}"#);
    }
    (sink, source)
}

fn stdout_lines(stdout: ChildStdout, pid: u32) -> Lines {
    child_group::stdout_lines(stdout, pid, |_| None)
}

/// Starts Claude Code, or records in the resident's trace why it could not.
pub fn start(args: &StartArgs) -> Result<Started, StartFailure> {
    // Probed once, offline, before the harness is spawned. The answer depends
    // only on the harness binary, so probing more often would only multiply
    // the cost of running it.
    let approval_channel = harness_knows_permission_prompt(&args.harness_bin);

    let child = match spawn_harness(args, approval_channel) {
        Ok(child) => child,
        Err(err) => {
            return Err(super::codex::could_not_start(
                &args.model_id,
                &args.harness_bin,
                err,
            ))
        }
    };

    let (sink, mut source) = session_over_for_launch(child, args);

    if let Some(prompt) = &args.prompt {
        // Encoded as a later message is, because it is the operator's first
        // message.
        if let Err(error) = sink.deliver(&CpToShim::UserMessage {
            text: prompt.clone(),
        }) {
            // The harness is running and its exit will be recorded, so no trace
            // record is added here.
            return Err(StartFailure {
                records: Vec::new(),
                error,
            });
        }
    }

    if !approval_channel {
        // Without the flag, the harness denies a gated tool call itself before
        // anything reaches this shim, so the phone would show only refusals
        // with no explanation. This record explains them. It is queued ahead
        // of the harness's first record, so it opens the transcript.
        source.queue.push_back(ShimToCp::Trace {
            model_id: args.model_id.clone(),
            record: serde_json::json!({
                "type": "tunel",
                "subtype": "no_approval_channel",
                "detail": "this harness does not accept --permission-prompt-tool, so anything it would ask about is refused without reaching the phone",
            }),
        });
    }

    Ok(Started {
        sink,
        source: Box::new(source),
    })
}

#[cfg(test)]
mod tests;
