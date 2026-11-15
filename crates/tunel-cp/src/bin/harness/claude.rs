//! Claude Code, behind the harness seam.
//!
//! Everything in this file is knowledge about one harness: the argv it takes,
//! the `stream-json` records it writes, the shape of a line it will read on
//! its stdin, and the control channel it blocks on. Nothing above it knows any
//! of that.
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

use super::{HarnessSink, HarnessSource, StartArgs, StartFailure, Started, HARNESS_NOT_RUNNABLE};

const PERMISSION_PROMPT_FLAG: &str = "--permission-prompt-tool";
const MAX_PENDING_RESIDENT_MESSAGES: usize = 64;

/// The models this shim offers are the launch wheel's: one list, one place
/// (`launch_models::HARNESS_MODELS`, whose doc says why it is a constant).
use tunel_cp::launch_models::HARNESS_MODELS;

/// The one answer that positively reads as a model having been set.
///
/// Measured on this machine, 31 August 2026: `/model sonnet` written to stdin
/// as an ordinary message came back as an assistant message and a `result`
/// whose text is ``Set model to `Sonnet 5` for this session only``
/// (`out-2-switch.txt`, same evidence directory).
///
/// What the harness answers for a name it does not know was never captured, so
/// there is no refusal shape to recognise and none is invented here: anything
/// that is not this is reported as a failure carrying the harness's own
/// sentence. A harness that rewords this line therefore starts calling
/// switches that worked failures — which costs the operator a retry, where
/// guessing the other way would cost them a wrong belief about which model
/// they are paying for.
const MODEL_SET_PREFIX: &str = "Set model to ";

/// Whether a harness refused the approval flag because it does not know it.
///
/// The flag is undocumented in the harness's own `--help`, so a future version
/// dropping it is a real possibility. Distinguished by the message rather than
/// the exit status because every startup failure shares the status.
fn flag_is_unknown(stderr: &str) -> bool {
    stderr.contains("unknown option") && stderr.contains(PERMISSION_PROMPT_FLAG)
}

/// How long the probe waits for the harness to reject its arguments.
///
/// Generous, because the answer costs an interpreter start-up and this runs
/// once per resident; bounded, because a harness that ignores the incomplete
/// argument list and simply runs would otherwise hold the launch open for as
/// long as it lives, and a resident that never starts is invisible — no
/// records, no exit, nothing to read.
const PROBE_DEADLINE: Duration = Duration::from_secs(15);
const PROBE_POLL: Duration = Duration::from_millis(20);

/// Asks the harness, offline and without an API call, whether it still knows
/// the approval flag.
///
/// `--print` with `--output-format stream-json` and no `--verbose`, over an
/// empty stdin, is rejected before any work is done, so the process exits
/// whatever the answer; only the message differs.
fn harness_knows_permission_prompt(claude_bin: &str) -> bool {
    probe_permission_prompt(claude_bin, PROBE_DEADLINE)
}

/// The probe with its wait spelled out, so a test can bound it.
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
        // Discarded rather than piped: nothing here reads it, and a harness
        // that filled the pipe would block on a reader that never comes.
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn();
    // A harness that cannot be probed is a harness that cannot be run; the
    // spawn below reports that properly. Assume the flag is there.
    let Ok(mut child) = spawned else { return true };
    let until = Instant::now() + deadline;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= until => {
                // Silence answers nothing about the flag, so this falls back to
                // the same assumption an unrunnable harness does. Killed and
                // reaped rather than left: this process goes on to be the
                // unit's main process for the resident's whole life.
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

/// What one line of harness stdout means to this shim.
#[derive(Debug)]
enum Classified {
    /// Hand it to the control plane and read the next line.
    Send(ShimToCp),
    /// A control request this shim cannot project. The harness is blocked on
    /// stdin until something answers it, and nothing downstream can: no pending
    /// entry exists, so the fifteen-minute expiry has nothing to expire. The
    /// error response is written here, and the note goes to the control plane so
    /// the failure is legible in the transcript instead of being a raw blob.
    Unanswerable {
        response: serde_json::Value,
        note: ShimToCp,
    },
    /// A `control_response` answering this shim's own context poll. Never
    /// traced: the answer is tens of kilobytes of `/context` breakdown, and
    /// putting that in the trace store would broadcast it to every device on
    /// every reading.
    ///
    /// `harness_model` is the `model` the same answer named, when it named
    /// one. It is carried separately because it is a different report: the
    /// usage goes to the gauge and the name goes to the row. At spawn this is
    /// the only place the name can come from — `init`, which also names it,
    /// is a turn away.
    ContextRead {
        usage: ShimToCp,
        harness_model: Option<String>,
    },
}

/// The control channel's failure shape, which is the one the harness reads as
/// "this client cannot do that": it rejects the pending request and the turn
/// carries on. A success response is not an option — this shim does not know
/// what the successful shape for an unknown subtype would be, and inventing one
/// is how a harness comes to act on a decision nobody made.
///
/// It does not cover every subtype. A `request_user_dialog` is deliberately
/// left parked by the harness on an error-shaped response, on the grounds that
/// an error is not a human's choice; the harness only sends that subtype to a
/// client that declared it could handle it during `initialize`, which this shim
/// never does.
fn error_control_response(request_id: &str, error: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": error },
    })
}

/// Whether a turn is running, shared between `Sink` and `Source`.
///
/// Set when a `UserMessage` or a `Compact` is delivered — both are the
/// operator setting the harness to work — and cleared only on a `result`
/// record, never on an `assistant` message. An assistant message is routinely
/// followed by a tool call in the same turn, so clearing there would let a
/// compact land mid-turn; `result` is measured (Claude Code 2.1.251, 30 August 2026) to follow every turn,
/// including a compaction's own.
///
/// A plain `Arc<AtomicBool>` would do the same job, but this type exists so
/// the two operations this shim ever performs on it — starting a turn, and
/// recognising the one record that ends it — have names instead of being an
/// ordering argument repeated at every call site.
#[derive(Clone, Default)]
struct TurnState(Arc<AtomicBool>);

impl TurnState {
    fn began(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_running(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Clears the flag on the one record that ends a turn. See the type's own
    /// doc comment for why that is `result` and not `assistant`.
    fn saw(&self, record: &serde_json::Value) {
        if record["type"] == "result" {
            self.0.store(false, Ordering::SeqCst);
        }
    }
}

/// Mints the request ids for this shim's own `get_context_usage` polls, and
/// remembers the one outstanding so its answer can be told apart from
/// everything else arriving on the same `control_response` channel.
///
/// Prefixed `tunel-ctx-` under a prefix nothing else in this shim uses, so a
/// collision with a request id the harness itself mints is not a concern this
/// needs to reason about.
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

    /// The line to write to the harness's stdin: the same shape the
    /// `Unanswerable` branch already writes through `Sink::write_line`, so
    /// this reuses a path already proven to reach the harness.
    fn poll_line(&mut self) -> String {
        let id = self.next_request_id();
        serde_json::json!({
            "type": "control_request",
            "request_id": id,
            "request": { "subtype": "get_context_usage" }
        })
        .to_string()
    }

    /// Whether `request_id` answers the poll this instance is waiting on. The
    /// outstanding id is cleared either way a match is found, so a second
    /// response quoting the same id (which should not happen) is not
    /// mistaken for a second answer to a second poll.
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
/// `used` is the one required field; a response missing `totalTokens` cannot
/// become a `ContextUsage` at all, since that field has no optional slot to
/// fall back to. Everything else is `None` on its own where absent, never a
/// guess: `threshold_pct` in particular is `None` whenever
/// `isAutoCompactEnabled` is not `true`, because the threshold means nothing
/// when auto-compaction is off and a sheet reporting one would be reporting a
/// number that does not describe this session.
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

/// One line of harness stdout, as the control plane should hear about it.
///
/// A control request the shim understands is diverted rather than traced: the
/// control plane writes the trace record for it, so it appears in the
/// transcript exactly once. One it does not understand is *answered*, here and
/// now. The permission flag is undocumented in the harness's own help, so a
/// version that renames `can_use_tool` or adds a subtype of its own is a real
/// possibility — and every one of those would otherwise park the resident
/// forever, with a raw JSON blob in the trace as the only symptom.
#[cfg(test)]
fn classify_line(record: &serde_json::Value, model_id: &str) -> Classified {
    classify_line_with(record, model_id, &mut ContextPoller::new())
}

/// [`classify_line`], narrowed by a poller that knows which `control_response`
/// (if any) is this shim's own. A response quoting an id the poller never
/// minted is a harness talking about something else entirely — most likely a
/// human's own control request answered by something upstream — and is traced
/// exactly as before.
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
                    // The harness answered our own poll but not with the
                    // shape expected. Noted without carrying the body: the
                    // whole reason this branch exists is to keep that body
                    // out of the trace.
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
    // Only a request blocks. A `control_response` or a `control_cancel_request`
    // on this stream is the harness talking about something already settled,
    // and answering it would be inventing a conversation.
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

fn spawn_harness(args: &StartArgs, approval_channel: bool) -> std::io::Result<Child> {
    let mut cmd = std::process::Command::new(&args.harness_bin);
    cmd.current_dir(&args.dir)
        .arg("--print")
        .args(["--input-format", "stream-json"])
        .args(["--output-format", "stream-json"])
        .arg("--verbose")
        // Each line a sub-agent writes, marked with its `agent_id`, so the
        // child's own conversation can be shown. Without it only a child's
        // final reply arrives (measured on 2.1.296 and 2.1.304).
        .arg("--forward-subagent-text")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    if args.claude_correlated_echo_acceptance_enabled {
        // Exact-version gated from a live correlated UUID+payload capture.
        // Without this flag Claude accepts stream-json input but emits no
        // acknowledgment the shim can correlate to a coordinator message.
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
        // Only where the operator has chosen one. Absent, the harness's own
        // configuration decides, which is a decision of theirs made somewhere
        // this process cannot see — a name supplied here would override it.
        //
        // Measured to be honoured on a resume, on the same session id, with
        // the turn really running on the named model (`out-3-resume.txt`, the
        // evidence directory `HARNESS_MODELS` points at). That is what makes a
        // stored choice re-appliable through argv, rather than through a
        // `/model` line injected into the transcript on every pick-up.
        cmd.args(["--model", harness_model]);
    }
    if args.mcp_enabled && tunel_cp::mcp::CLAUDE_MCP_ADOPTION_ENABLED {
        let resident_bin = std::env::current_exe()?;
        cmd.args(tunel_cp::mcp::claude_process_config_args(&resident_bin));
    }
    cmd.process_group(0).spawn()
}

/// Claude's stdin, and the only place a message from the operator is turned
/// into bytes this harness reads.
pub struct Sink {
    /// Behind a mutex because two threads write here: every connection's
    /// reader thread, for as long as its connection lasts, and the stdout loop
    /// answering a control request the shim cannot project.
    stdin: Mutex<super::input::Input>,
    model_id: String,
    /// This transcript echo is a separate versioned contract from MCP
    /// transport; keep it off unless its own evidence gate explicitly allows it.
    claude_correlated_echo_acceptance_enabled: bool,
    /// Shared with `Source`: set here (the control-plane reader thread, inside
    /// `deliver`), cleared on the stdout loop. See [`TurnState`].
    turn: TurnState,
    /// A message this shim decided on its own, with nothing from the harness
    /// to wait for. `deliver` runs on a connection's reader thread, and the
    /// only route from here to the link is the main loop pulling
    /// `Source::next_message` — which is ordinarily blocked reading the
    /// harness's stdout. A `busy` compact answer has to reach the wire without
    /// the harness printing anything, so it is queued here and
    /// `Source::next_message` drains this before it blocks again.
    outbound: Arc<Mutex<VecDeque<ShimToCp>>>,
    /// The nonce of a compact actually sent to the harness, if one is
    /// outstanding. Set once the `/compact` line is written, read and cleared
    /// by the stdout loop when it recognises the harness's own account of the
    /// outcome. A compact answered `busy` never touches this: nothing was
    /// sent, so there is nothing to attribute an outcome to.
    pending_compact: Mutex<Option<String>>,
    /// The nonce of a model switch actually written to the harness, if one is
    /// outstanding. The same slot as `pending_compact`, for the same reason:
    /// nothing in the harness's answer names the request that provoked it, so
    /// the nonce the control plane is waiting on has to be remembered on this
    /// side. A switch answered `busy` never touches it — nothing was sent.
    pending_harness_model: Mutex<Option<String>>,
    /// The exact coordinator messages whose marked stream-json user records
    /// have not yet come back from Claude.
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

    /// One already-encoded line onto the harness's stdin.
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

    /// One message `deliver` decided on its own, oldest first, or `None` if
    /// there is nothing waiting. What `Source::next_message` drains before it
    /// blocks on the harness's stdout.
    fn pop_outbound(&self) -> Option<ShimToCp> {
        self.outbound.lock().expect("outbound").pop_front()
    }

    /// An exact `type:user` echo may settle a coordinator message only when its
    /// separate versioned compatibility decision is enabled. No assistant
    /// output or unrelated trace line can settle it.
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

    /// Everything queued for the link that nothing has taken yet, for a test
    /// to inspect what a `deliver` decided on its own.
    #[cfg(test)]
    fn take_outbound(&self) -> Vec<ShimToCp> {
        self.outbound.lock().expect("outbound").drain(..).collect()
    }

    /// `CpToShim::Compact`'s real behaviour.
    ///
    /// Busy, without touching the harness, if a turn is already running — the
    /// harness is the only thing that knows a compact would land mid-turn, but
    /// the flag it set is enough to answer without asking it. Otherwise a
    /// `/compact` message, exactly the shape an ordinary user message takes,
    /// and the same turn-start bookkeeping.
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

    /// `CpToShim::SetHarnessModel`'s real behaviour.
    ///
    /// The name is not checked here and must not be. The control plane refuses
    /// anything that was not on the list this shim reported, so a name arriving
    /// on this message is one this shim itself offered; checking it again here
    /// would be a second list to keep in step with the first, and a name this
    /// side did not recognise would be a control-plane fault reported as a
    /// harness one.
    ///
    /// Busy while a turn is running, the way `deliver_compact` is. That is not
    /// symmetry for its own sake — the reason transfers. This is a line on the
    /// same stdin a running turn is already reading, so it lands mid-turn with
    /// semantics nothing here has measured, and a message sent in the window
    /// where a compaction turn has started but has not yet declared itself is
    /// steered into the summarization. A `/model sonnet` string absorbed into
    /// a summary is worse than a tap the operator can simply repeat.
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
                // arrive to unblock it; the control plane's expiry is what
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
                // Delivered is queued by the writer only after the complete
                // record reached stdin, never merely after enqueue.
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
    /// The same stdin the link's readers write to. The stdout loop needs it to
    /// refuse a control request nobody downstream can answer, and that refusal
    /// must not wait on the control plane: the harness is blocked on it.
    sink: Arc<Sink>,
    /// What one line produced and the caller has not taken yet. An `init` line
    /// is two messages — the session id the registry needs, and the record the
    /// transcript wants verbatim — so a line and a message are not one to one.
    queue: VecDeque<ShimToCp>,
    /// This shim's own `get_context_usage` polls. Lives on `Source` because
    /// only the stdout loop ever mints one or recognises its answer.
    poller: ContextPoller,
    /// The harness's sub-agents, keyed from its own records.
    children: children::Children,
    /// Whether the private tunel MCP server was configured for this harness,
    /// whose own launch tool is allowed without a card.
    mcp: bool,
}

impl HarnessSource for Source {
    fn next_message(&mut self) -> Option<ShimToCp> {
        loop {
            if let Some(msg) = self.queue.pop_front() {
                return Some(msg);
            }
            // Drained before blocking: a message `Sink::deliver` decided on
            // its own (a busy compact answer, so far) has no other route to
            // the wire. See `Sink::outbound`.
            if let Some(msg) = self.sink.pop_outbound() {
                return Some(msg);
            }
            let line = match self.lines.recv_timeout(Duration::from_millis(250)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    // Finish/cancel the input worker before the final drain:
                    // accepted coordinator writes can still owe an outcome.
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
    /// Turns one line of harness stdout into whatever the control plane should
    /// hear about it, queued in the order it should hear it.
    ///
    /// Every record the harness emits reaches the control plane, but not all of
    /// them as trace: a control request is diverted to `ApprovalRequested`
    /// instead, because the control plane writes the trace record for it, and
    /// forwarding it as trace too would put it in the transcript twice.
    /// Everything else is traced verbatim — a line that isn't valid JSON is
    /// still forwarded, wrapped so its raw text is preserved, rather than
    /// dropped outright. The init record additionally yields a `SessionStarted`
    /// event because the registry needs the session id up front, to resume the
    /// session later.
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
        // A sub-agent's records, and the harness's bookkeeping about them,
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
                    // This only permits reaching the private authenticated CP
                    // tool. Its same-or-narrower authority checks still decide
                    // whether any resident may actually launch.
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
        // Cleared here, on the stdout loop, never on `Sink::deliver`'s thread:
        // see `TurnState`.
        self.sink.turn.saw(&record);
        if let Some(outcome) = self.sink.resident_message_outcome(&record) {
            // The typed coordinator projection is already in the trace. Drop
            // only this exact echoed input; operator chat remains unchanged.
            self.queue.push_back(outcome);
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
            // The same record, read a second way. `model` is the only place
            // this harness ever states which model it is running, and it
            // restates it on every turn — so a switch confirms itself here,
            // one turn later, out of the harness's own account rather than
            // out of what the phone hoped its tap did. Reported outside the
            // session-id branch above because an init naming no session still
            // names a model.
            //
            // `None` where the field is absent: that is "the harness has not
            // said", which is a different fact from any name, and the list is
            // worth reporting either way.
            self.queue.push_back(ShimToCp::HarnessModelState {
                model_id: self.model_id.clone(),
                harness_model: record["model"].as_str().map(str::to_string),
                available: HARNESS_MODELS.iter().map(|m| m.to_string()).collect(),
            });
            // A turn boundary, so a poll point. Whether the harness answers
            // a poll mid-turn was measured (2.1.251: yes, 250 ms after a user
            // message, before that turn's `result`) but the poll still only
            // happens at boundaries — that is where the number actually
            // changes, and it is far less traffic. The very first poll is
            // earlier than this one: `session_over` writes it at spawn,
            // because this record does not exist until the first turn.
            self.poll_context();
        }
        if record["type"] == "result" {
            // A compaction emits its own `result` too (measured, 2.1.251), so
            // this is also what refreshes the gauge the moment one ends,
            // without waiting for the operator's next turn.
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
                // Only when the answer named one. `None` here would be "the
                // answer did not say", which the control plane cannot tell
                // from "the harness has no model" and would write over a name
                // it already holds. The `init` branch above does report
                // `None`, and that is a different fact: the harness restating
                // its own state with the field missing.
                if let Some(harness_model) = harness_model {
                    self.queue.push_back(ShimToCp::HarnessModelState {
                        model_id: self.model_id.clone(),
                        harness_model: Some(harness_model),
                        available: HARNESS_MODELS.iter().map(|m| m.to_string()).collect(),
                    });
                }
                self.queue.push_back(usage);
            }
            Classified::Unanswerable { response, note } => {
                // Answered before the note is handed over, and without waiting
                // on the control plane: the harness is blocked on this line and
                // the note only has to reach a transcript.
                if let Err(err) = self.sink.write_line(&response.to_string()) {
                    tracing::warn!(
                        "failed to refuse an unrecognised control request on harness stdin: {err}"
                    );
                }
                self.queue.push_back(note);
            }
        }
    }

    /// Writes this shim's own `get_context_usage` request to the harness's
    /// stdin. Fire-and-forget in the same way the `Unanswerable` refusal is:
    /// the answer, if one comes, arrives later as an ordinary stdout line.
    fn poll_context(&mut self) {
        let line = self.poller.poll_line();
        if let Err(err) = self.sink.write_line(&line) {
            tracing::warn!("could not poll the harness for its context usage: {err}");
        }
    }

    /// Recognises the two `system`/`status` shapes measured on Claude Code
    /// 2.1.251 for the end of a compaction — `compact_result: "success"`, or
    /// `"failed"` with a `compact_error` sentence — and turns one into the
    /// outcome for whichever compact this shim actually sent to the harness.
    ///
    /// `None` both when the record is not one of those two shapes, and when it
    /// is but no compact is outstanding: the harness compacts on its own
    /// (`trigger` other than `"manual"`) and that is not an outcome anybody on
    /// the phone is waiting to hear about.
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

    /// Recognises the harness's own account of a model switch *this shim
    /// asked for*: the `result` record ending the turn the `/model` line
    /// started, whose text is the sentence the operator is shown.
    ///
    /// `None` when nothing is outstanding, which is every ordinary turn —
    /// every turn ends in a `result` and none of them is an answer to
    /// anything the phone is waiting on.
    ///
    /// Only the measured sentence is read as success; see `MODEL_SET_PREFIX`
    /// for what was and was not captured. Everything else becomes a failure
    /// carrying whatever the harness said — an errored result, a result whose
    /// text is missing or is not a string, a sentence this side has never seen.
    /// That asymmetry is the whole point: the refusal shape was never
    /// captured, so a parser generous enough to call an unrecognised answer a
    /// success would be reporting a switch on nothing but the absence of a
    /// word it was never taught.
    ///
    /// `detail` carries the sentence verbatim on both outcomes, because on the
    /// failing one it is the only account of what happened that exists
    /// anywhere, and on the succeeding one it is the harness naming the model
    /// it moved to.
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

/// The two halves of a harness process that is already running — and the
/// first thing asked of it.
///
/// The context poll goes out here, before the harness has said anything,
/// because this harness says nothing at all until its first turn: no `init`,
/// which is where the model name and the first poll used to come from. So a
/// resident showed a dash and no name until the operator sent a message, and
/// they took to sending one just to see the numbers. A freshly spawned harness
/// answers the poll with no turn started — measured on 2.1.263, 1.3 s after
/// spawn, naming the model — and that answer is what puts both on the row.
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
    };
    source.poll_context();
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
        // With closed/uninitialized stdin the old probe observed only process
        // creation, not MCP initialization. Keep this protocol-only, no turn.
        let _ = sink.write_line(r#"{"type":"control_request","request_id":"tunel-mcp-initialize","request":{"subtype":"initialize"}}"#);
    }
    (sink, source)
}

fn stdout_lines(stdout: ChildStdout, pid: u32) -> Lines {
    child_group::stdout_lines(stdout, pid, |_| None)
}

/// Start Claude Code, or explain in the resident's own trace why it could not.
pub fn start(args: &StartArgs) -> Result<Started, StartFailure> {
    // Probed once, offline, before anything is spawned: the probe itself
    // execs the harness, and doing that per resident rather than once per
    // shim process would multiply a cost that only ever has one answer for a
    // given harness binary.
    let approval_channel = harness_knows_permission_prompt(&args.harness_bin);

    let child = match spawn_harness(args, approval_channel) {
        Ok(child) => child,
        Err(err) => {
            return Err(StartFailure {
                records: vec![
                    ShimToCp::Trace {
                        model_id: args.model_id.clone(),
                        record: serde_json::json!({
                            "type": "tunel",
                            "subtype": "harness_failed",
                            "harness_bin": args.harness_bin,
                            "error": err.to_string(),
                        }),
                    },
                    ShimToCp::Exited {
                        model_id: args.model_id.clone(),
                        code: HARNESS_NOT_RUNNABLE,
                    },
                ],
                error: anyhow::Error::from(err)
                    .context(format!("could not run the harness {:?}", args.harness_bin)),
            });
        }
    };

    let (sink, mut source) = session_over_for_launch(child, args);

    if let Some(prompt) = &args.prompt {
        // The same encoding a later message takes, because it is the same
        // thing: the operator's first words.
        if let Err(error) = sink.deliver(&CpToShim::UserMessage {
            text: prompt.clone(),
        }) {
            // The harness is up and will report its own end; there is nothing
            // to tell the trace that the trace will not learn anyway.
            return Err(StartFailure {
                records: Vec::new(),
                error,
            });
        }
    }

    if !approval_channel {
        // Without the flag, a gated tool call is auto-denied by the harness
        // itself before anything reaches this shim, so the phone would
        // otherwise see only a mysterious string of refusals. This is what
        // makes the absence visible instead. Queued ahead of the harness's own
        // first record, so it is the first thing the transcript says.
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
