//! The Codex conversation: handshake, thread, turns, and the mapping from
//! app-server notifications to records in a resident's trace.
//!
//! The `rpc` module reads and writes JSON-RPC lines. This module interprets
//! them and is the only place that implements these four parts:
//!
//! - **The handshake.** `initialize`, then the `initialized` notification, then
//!   a thread. When the app-server never answers, the resident writes a record
//!   saying so to its own trace, instead of staying `starting` on the activity
//!   map with no explanation.
//! - **What promotes a resident.** Only the thread reply's `thread.id`, which
//!   becomes `SessionStarted`. Measured: `configWarning` and
//!   `remoteControl/status/changed` arrive before the thread exists, so a
//!   session announced on the server's first line would name a thread that
//!   cannot be resumed.
//! - **What reaches the trace.** Finished items, the notifications that carry
//!   new information, and every method this build has no branch for. An
//!   unrecognised method produces a visible record, never nothing.
//! - **Where the operator's words go.** Into the running turn if there is one
//!   (`turn/steer`), into a new turn if there is not, and into a new turn
//!   if the steer is refused. Every path ends with the words sent and a trace
//!   record naming the path that sent them, because a message dropped without
//!   a record is the worst failure here.
//!
//! Approvals are not handled here. They arrive as server requests, which are
//! dispatched to the [`Approvals`] handler installed beside this module.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::Child;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::approval::Decision;

use super::ollama_start::{ask_ollama, OllamaLaunch};
use super::rpc::{classify, Incoming, Rpc};
use crate::harness::child_group::{self, Line, Lines};
use crate::harness::{HarnessSink, HarnessSource, StartArgs, StartFailure, Started};

/// The subcommand that makes `codex` speak the app-server protocol.
const APP_SERVER: &str = "app-server";
const MAX_PENDING_RESIDENT_MESSAGES: usize = 128;

/// The config overrides that let a resident ask the operator a question.
///
/// Both switches are required. The first attaches
/// `item/tool/requestUserInput` to a turn running in Default collaboration
/// mode. Without it the tool is not in the model's tool list, so no instruction
/// can elicit it. The second is the table that enables the tool. It is a table,
/// not a boolean, and a bare `= true` is refused at `thread/start` before any
/// turn.
///
/// **They are `-c` overrides, not a written config file**, so the operator's
/// own `~/.codex/config.toml` is never modified and the settings end with the
/// resident.
///
/// **They use `-c features.<name>`, not `--enable <name>`**, although the CLI
/// documents the two as equivalent. The flag `--enable` rejects an unknown feature name
/// at spawn, and `default_mode_request_user_input` is an under-development flag
/// that a later `codex` may rename or remove. With `--enable`, every Codex
/// resident would then fail to start, losing chat, stop and browse as well as
/// the question tool. A `-c` override of an unknown key is accepted without an
/// error, so the same change only disables the question tool.
///
/// **Whether the first flag has the effect its name describes is unverified.**
/// No test in this crate can measure it, because it concerns a live server's
/// behaviour on a paid turn.
const TOOL_OVERRIDES: [&str; 4] = [
    "-c",
    "features.default_mode_request_user_input=true",
    "-c",
    "tools.experimental_request_user_input.enabled=true",
];

/// The config override that stops Codex warning, at the start of every
/// session, that under-development features are enabled.
///
/// The warning would report the question feature that [`TOOL_OVERRIDES`]
/// enables, a choice the operator did not make and cannot change. This array is
/// separate from [`TOOL_OVERRIDES`] because the compatibility probes read that
/// array and pin its contents, and this flag has a different purpose.
const WARNING_OVERRIDES: [&str; 2] = ["-c", "suppress_unstable_features_warning=true"];

/// The arguments after the binary, in order.
///
/// Built separately from the spawn so a test can assert on the exact strings.
/// An unrecognised `-c` dotted path is accepted without an error, so a typo in
/// one of these strings disables the tool and reports nothing, at spawn or
/// later. A test that only checks for the subcommand would pass. Only pinning
/// the exact strings detects it.
fn app_server_args(
    resident_bin: &std::path::Path,
    mcp_enabled: bool,
    ollama: Option<&OllamaLaunch>,
    codex_config: &std::path::Path,
) -> Vec<String> {
    let mut args: Vec<String> = vec![APP_SERVER.into()];
    args.extend(TOOL_OVERRIDES.iter().map(|arg| (*arg).into()));
    args.extend(WARNING_OVERRIDES.iter().map(|arg| (*arg).into()));
    args.extend(tunel_cp::mcp::codex_process_config_args(
        resident_bin,
        mcp_enabled,
    ));
    // The Ollama overrides come last, so no earlier argument overrides them.
    // The model is not set here: it is sent in the thread params.
    if let Some(ollama) = ollama {
        args.extend(["-c".into(), "model_provider=ollama".into()]);
        // Quoted as a TOML string: `-c` parses the text after `=` as TOML, and
        // a path is not a valid bare TOML value.
        if let Some(catalog) = &ollama.catalog {
            let path = toml::Value::String(catalog.to_string_lossy().into_owned());
            args.extend(["-c".into(), format!("model_catalog_json={path}")]);
        }
        // Codex has no record of the context window Ollama serves a model
        // with, and without it the context ring divides by the wrong figure.
        // When no window was read, no override is passed and Codex's own
        // figure applies.
        if let Some(window) = ollama.window {
            args.extend(["-c".into(), format!("model_context_window={window}")]);
        }
        // Measured on 10 November 2026: a turn on a local model sent 48,632
        // tokens and was refused at a 32,768 window. With hooks, plugins, apps
        // and the configured MCP servers off it sent 12,629. Tunel's own MCP
        // server stays on. A config that cannot be read still gets the lean
        // feature overrides, because refusing the start would end the session.
        args.extend(tunel_cp::usage::LEAN_FEATURE_OVERRIDES.map(String::from));
        match tunel_cp::usage::mcp_off_args(codex_config, Some("tunel")) {
            Ok(off) => args.extend(off),
            Err(reason) => tracing::warn!(
                reason,
                "the Codex config could not be read, so its MCP servers stay on for this Ollama session"
            ),
        }
    }
    args
}

/// Every delta notification this client asks the server not to send.
///
/// Request finished items rather than per-token deltas because the trace store keeps
/// records verbatim and the shim's spool is sized for whole harness records, not one per
/// token.
/// The server may ignore an opt-out (measured: an unknown method name is
/// accepted without an error), so this list does not prove that nothing
/// streams. It is the only place this client chooses what to opt out of.
///
/// The notifications `turn/started` and `turn/completed` are not opted out. They are the only
/// source of the active turn id, which `turn/steer` requires.
const OPTED_OUT_NOTIFICATIONS: [&str; 9] = [
    "item/agentMessage/delta",
    "item/reasoning/textDelta",
    "item/reasoning/summaryTextDelta",
    "item/plan/delta",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "command/exec/outputDelta",
    "process/outputDelta",
    "item/mcpToolCall/progress",
];

/// The item kinds traced on `item/started` as well as on completion.
///
/// Other items are traced only when they finish, because a half-written
/// message in the transcript reads as something the model said and then
/// retracted. Commands and file changes are the slow items: without a start
/// record, a long build leaves the trace unchanged for minutes and the session
/// looks stopped.
///
/// A command therefore produces **two** records and draws as two rows, the
/// same shape as a Claude tool call: a row for the call and a row for its
/// result.
///
/// The item type `reasoning` is included for a different reason: its start record is the
/// only indication that the model is reasoning while it reasons. The item is
/// empty on every model measured, so the phone draws it as an indicator
/// (turning gears) rather than as text, and the finished item draws nothing
/// new.
pub(super) const TRACED_WHILE_RUNNING: [&str; 3] = ["commandExecution", "fileChange", "reasoning"];

/// Notifications this client reads and does not trace.
///
/// The notification `thread/status/changed` is emitted so often that tracing it would bury the
/// transcript. The turn pair `turn/started`/`turn/completed` carries the active
/// turn id and has its own arms, matched before this list is checked.
/// Every other notification that is not an item is traced, including methods
/// this build does not recognise.
///
/// **`thread/tokenUsage/updated` is not listed.** It has its own arm, which
/// projects it into the context reading the control plane stores for the
/// phone's gauge.
const BOOKKEEPING: [&str; 1] = ["thread/status/changed"];

/// The prefix of the auto-approval review notifications, which report a
/// decision the server made without asking anyone. Matched by prefix because
/// the family has several methods.
pub(super) const BOOKKEEPING_PREFIX: &str = "item/autoApprovalReview/";

/// App-server versions whose sub-agent records were measured: 0.162.1
/// (17 October 2026) and 0.163.0, whose contract was unchanged and whose
/// captures replay without failures. Any other version is accepted, and the
/// owner's conversation gets one record saying it is unmeasured.
const MEASURED_VERSIONS: [&str; 2] = ["0.162.1", "0.163.0"];

// How long the whole handshake may take before the resident writes a record
// saying so and exits.
//
// The handshake is a local process answering two requests, one of which reads
// sqlite and git, and a minute is far more than it has needed. The deadline
// exists for a server that answers nothing: measured, this server sends no
// reply to a malformed line, so no protocol message would end the wait.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(60);

/// The deadline on one page request of a resumed thread's snapshot.
///
/// The `thread/resume` reply carries two cursors that anchor the history at
/// the moment of the resume. Each page is then a local file and sqlite read, so
/// the handshake's deadline is generous, and it still ends a malformed request
/// before it can leave the control plane's held-period import open forever.
const HISTORY_PAGE_DEADLINE: Duration = Duration::from_secs(60);
const HISTORY_PAGE_LIMIT: u64 = 4;

/// The number of this shim's own message ids kept at once. A message's echo
/// arrives inside its own turn, so only recent ids are ever matched. The cap
/// stops a long-lived resident from storing one entry per message it was sent.
const MAX_REMEMBERED_CLIENT_IDS: usize = 64;

/// Returns a value unique within this process, which is all a
/// `clientUserMessageId` needs: it is compared only with ids this shim
/// created, never with ids chosen by the server or another resident.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

// The deadline on a request that carries the operator's words into a turn.
//
// **It is far longer than `rpc`'s default on purpose.** Whether `turn/start`
// replies when the turn is accepted or when it finishes was never measured. If
// the reply comes at completion, a one-minute deadline would write a false
// timeout record for every turn longer than a minute, which is most of the
// turns worth watching. The cost of the long deadline is smaller: a
// `turn/start` whose reply is really lost goes unreported for hours. A running
// turn still emits `turn/started` and an event per item, and the control plane
// ages a resident by its last event, so that case is visible elsewhere.
const TURN_DEADLINE: Duration = Duration::from_secs(6 * 60 * 60);

/// How often the source wakes with nothing to read, to time out requests whose
/// deadline has passed. Short enough that a timeout is reported while the
/// operator is still watching, long enough that an idle resident does not
/// busy-loop.
const SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// The exit status of a resident whose app-server never finished the
/// handshake.
///
/// The code is `EX_UNAVAILABLE` from `sysexits`: the service could not be reached. It is
/// not 127, the shell's "cannot be executed", because the binary did execute,
/// and 127 would send the reader looking for a missing binary.
const HANDSHAKE_FAILED_EXIT: i32 = 69;

/// The `initialize` params this client sends.
///
/// The fields `experimentalApi` and `requestAttestation` are required fields on
/// `InitializeCapabilities` in the installed build. Experimental metadata is
/// required for ancestor-filtered `thread/list`. Attestation stays false
/// because this client cannot answer that request kind. Declaring a capability
/// this client cannot honour lets the server send a request that then blocks a
/// turn forever.
fn initialize_params(native_metadata: bool) -> Value {
    json!({
        "clientInfo": {
            "name": "tunel",
            // Required and nullable in the installed build's own types. A
            // missing required field is refused with an error, and null is
            // the value the type accepts.
            "title": null,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "capabilities": {
            "experimentalApi": native_metadata,
            "requestAttestation": false,
            "optOutNotificationMethods": OPTED_OUT_NOTIFICATIONS,
        },
    })
}

/// The method and params that open a thread, or resume one.
///
/// **`sandbox` and `approvalPolicy` are not sent, so the harness resolves both
/// from the operator's own configuration** (`~/.codex/config.toml` and its
/// per-project `trust_level`), as it does when the operator runs `codex` in the
/// same directory. A param on `thread/start` overrides the config file, so
/// sending either one confined a resident launched from the phone more tightly
/// than the same repository at the keyboard, with no indication on either
/// surface.
///
/// The resolved values are a property of the machine, not of this code. The
/// measurement of 31 August 2026 records the configuration that existed then,
/// not a permanent meaning of `trust_level = "trusted"`. Read the live config
/// before making a current claim.
///
/// Sandbox access and approval prompting are independent. The policy `never`, or a
/// disabled category in a granular approval policy, means Codex rejects that
/// category without emitting a request the approval broker can turn into a
/// phone card. The failure may still appear in the ordinary trace, but there
/// is no Approve action. The policy `on-request`, or an enabled granular category, lets
/// the corresponding request reach `approvals.rs`. The config file remains the
/// one place where every Codex client reads both choices.
///
/// The resident's remaining confinement comes from its systemd unit, not the
/// harness: `ProtectHome=read-only` with explicit `ReadWritePaths`, and the
/// control sockets made inaccessible (see `launcher::systemd_run_argv`).
///
/// **`model` is sent and `sandbox` is not, and the two are consistent.** The
/// operator chose the model in this app, for this session, and it is stored so
/// a relaunch keeps it. The sandbox is chosen in `~/.codex/config.toml`, never
/// in this app. Sending the model applies the operator's choice, and sending
/// the sandbox would override one. A `None` model means no model was chosen, and the
/// harness then uses its own configuration.
fn thread_params(
    dir: &std::path::Path,
    resume: Option<&str>,
    harness_model: Option<&str>,
) -> (&'static str, Value) {
    let mut params = json!({
        "cwd": dir.display().to_string(),
    });
    // Both methods take the same optional `model`, so a stored choice is
    // applied on every pick-up as well as on a first launch. A model switch
    // therefore persists across a stop without a `/model` line in the
    // transcript.
    if let Some(model) = harness_model {
        params["model"] = json!(model);
    }
    match resume {
        Some(thread_id) => {
            params["threadId"] = json!(thread_id);
            // Paginated threads no longer fill `thread.turns` on a resume.
            // The reply instead supplies snapshot cursors. Paging from those
            // cursors cannot include a turn that starts after the resume and
            // also arrives on the live stream.
            params["excludeTurns"] = json!(true);
            ("thread/resume", params)
        }
        None => ("thread/start", params),
    }
}

/// One piece of user input, in the shape of `UserInput`.
///
/// The field `text_elements` is a required field of the text variant. It is empty
/// because this client adds no spans or annotations to the operator's text.
fn text_input(text: &str) -> Value {
    json!({ "type": "text", "text": text, "text_elements": [] })
}

/// Projects a `thread/tokenUsage/updated` notification into the context
/// reading the control plane stores.
///
/// Returns `None` when `last.totalTokens`, the tokens the last turn used, is
/// absent, because there is no reading without it. A null or absent
/// `modelContextWindow` is a different case: the harness reported its usage
/// but not its window size. That case returns `Some` with `window` and `pct`
/// absent. Returning `None` there would leave the control plane unable to
/// tell "reported without a window" from "never reported", and the phone
/// shows a different sentence for each.
///
/// **`used` reads `last`, never `total`.** `total` is cumulative across the
/// whole thread and exceeds any window long before the context is full, so a
/// gauge built on it would show a healthy session as overflowing.
///
/// The field `threshold_pct` is always `None`: this harness reports how full its context
/// is but not the threshold at which it compacts, and an invented figure would
/// put an unmeasured sentence on the operator's screen.
fn project_token_usage(model_id: &str, params: &Value) -> Option<ShimToCp> {
    let used = params["tokenUsage"]["last"]["totalTokens"].as_u64()?;
    let window = params["tokenUsage"]["modelContextWindow"].as_u64();
    let pct = window.and_then(|w| used.saturating_mul(100).checked_div(w).map(|p| p as u16));
    Some(ShimToCp::ContextUsage {
        model_id: model_id.to_string(),
        used,
        window,
        pct,
        threshold_pct: None,
    })
}

/// The time of a resumed turn, in milliseconds since the epoch.
///
/// **This harness reports seconds and the control plane uses milliseconds**,
/// and this is the only place a resumed turn's time is converted. Without the
/// multiplication every item of a keyboard period is dated January 1970 and
/// sorts above the operator's whole transcript, where it cannot be corrected
/// afterwards.
///
/// **Three sources are tried in order, because the first two can both be
/// absent.** `completedAt` is when the turn finished. It is null when the
/// harness never wrote the turn's end, which is what the tunnel's stop (a
/// SIGKILL) leaves, so `startedAt` of the same turn is used instead. When both
/// are absent, the previous turn's time is used: turns arrive in order, so it
/// is the latest time this turn is known not to precede, and it keeps an
/// undated item from sorting above the conversation it follows.
///
/// A first turn with neither time gets `previous`'s initial value of zero, the
/// only value that asserts nothing. The item then sorts to the top of the
/// period or is filtered out by the import's bound. Substituting another time,
/// such as the current clock, would be worse than a wrong sort, because the
/// cursor is written from these times and a future time would exclude every
/// real item after it without any error.
fn turn_at(turn: &Value, previous: u64) -> u64 {
    match turn["completedAt"]
        .as_u64()
        .or_else(|| turn["startedAt"].as_u64())
    {
        Some(seconds) => seconds.saturating_mul(1_000),
        None => previous,
    }
}

/// The numeric id of one of this client's requests, read from a reply.
///
/// The type `RequestId` is `string | number` on this protocol. The transport normalises
/// ids with the same rule privately, and the two must agree: an id that
/// resolves an outstanding request in one and not the other loses the state
/// stored against that request.
fn our_id(id: &Value) -> Option<u64> {
    match id {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Whether a handler processed a message, or the session applies its default
/// rule to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handled {
    Yes,
    No,
}

/// The handler for server requests that the operator answers.
///
/// The server blocks on a server request until it is answered. Turning it into
/// a phone card, a refusal or an answer is separate from the conversation in
/// this module. The session refuses every request this handler returns
/// `Handled::No` for with an error naming its id, so a turn never waits on a
/// request nobody will answer.
pub trait Approvals: Send + Sync {
    /// Takes a request the server is blocked on, or returns `Handled::No` to
    /// have the session refuse it.
    fn on_server_request(
        &self,
        session: &Session,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Handled;

    /// Receives a notification before the session's trace rule. The server
    /// withdraws a request already shown to the operator with a notification.
    fn on_notification(&self, _session: &Session, _method: &str, _params: &Value) -> Handled {
        Handled::No
    }

    /// Sends the operator's answer back to the server.
    fn on_decision(
        &self,
        _session: &Session,
        _request_id: &str,
        _decision: &Decision,
        _input: &Value,
    ) -> Handled {
        Handled::No
    }
}

/// The conversation state shared by the link's reader threads and the main
/// loop.
struct Inner {
    pre_thread: VecDeque<(String, Value, bool)>,
    pre_thread_bytes: usize,
    pre_thread_rejected: usize,
    /// The harness's sub-agents, keyed from the harness's own events.
    children: super::children::Children,
    model_id: String,
    rpc: Rpc<Box<dyn Write + Send>>,
    /// The resident's thread id, from the thread reply. While it is `None`,
    /// nothing may be sent into a turn.
    thread: Option<String>,
    /// The history snapshot a pick-up is paging backwards from the two
    /// cursors returned by `thread/resume`. Nothing is emitted until both
    /// collections are complete, so the control plane receives the same
    /// chronological period it received before pagination: every item followed
    /// by `HeldDone`, or on failure `HeldDone` with no items.
    history: Option<HistoryHydration>,
    /// The turn a steer would name, and its owner. Set by `turn/started`,
    /// cleared by `turn/completed`.
    ///
    /// **The owner is a default until corrected.** `turn/started` does not
    /// distinguish an operator's turn from a compaction's (see [`TurnOwner`]),
    /// so every new turn starts as `Operator` and becomes `Compaction` only when
    /// that turn's own `contextCompaction` item arrives
    /// (`note_if_compaction_item`). Steering reads this field, so a steer sent
    /// between a compaction's `turn/started` and its first item can still be
    /// sent into the compaction. The width of that interval was never measured.
    active_turn: Option<(String, TurnOwner)>,
    /// The nonce of a `compact` request sent and not yet resolved. Set when the
    /// request is sent, and read and cleared where the outcome is known: that
    /// turn's `turn/completed`, an `error` notification inside it, or a refusal
    /// of the request. The function `note_if_compaction_item` does not clear it, because
    /// identifying the compaction turn is not knowing its outcome. Only one
    /// compaction can be outstanding (`compact` answers a second one `busy`
    /// while a turn is active), so the nonce stays valid across that
    /// identification.
    compact_nonce: Option<String>,
    /// Turn ids identified by their own `contextCompaction` item as
    /// compactions rather than operator turns.
    ///
    /// When that turn's `turn/completed` arrives, its entry is removed and the
    /// turn is never reported as an ordinary [`ShimToCp::TurnCompleted`],
    /// whether or not `compact_nonce` still names it. The outcome may already
    /// have been sent on the `error` path, and a compaction this client did not
    /// request (whether this harness starts one itself is unmeasured) has no
    /// nonce to answer, but neither is a completed turn for the pick-up bound.
    compacting: BTreeSet<String>,
    /// The model the harness last reported running, in its own naming,
    /// unmapped.
    ///
    /// **Not `model_id`, which identifies the resident.** Set from the
    /// `thread/start` or `thread/resume` reply, and again when a `turn/start`
    /// carrying a different model is accepted. A `None` value means the harness has
    /// not reported a model, which is kept distinct from every value.
    harness_model: Option<String>,
    /// The models this harness offers, from the `model/list` reply.
    ///
    /// The value is `None` until that request is answered, and still `None` when the reply
    /// cannot be parsed. An empty list is the control plane's "no list
    /// reported", which refuses every switch, the correct answer while the
    /// accepted models are unknown.
    harness_models: Option<Vec<String>>,
    /// A model the operator chose that no accepted turn has carried yet.
    ///
    /// The model is a parameter of a `turn/start`, so it is stored until the
    /// next one. Cleared only when a `turn/start` carrying it is accepted: a
    /// refused request never ran, so the next turn must carry the choice again.
    chosen_harness_model: Option<String>,
    /// The model each outstanding `turn/start` carries, keyed by request id.
    /// Kept only until the reply, to tell an accepted turn from a refused one.
    /// The harness emits nothing after a switch, so the accepted turn is the
    /// only evidence that the model was applied.
    turn_harness_model: BTreeMap<u64, String>,
    initialized: bool,
    /// Messages not yet passed to the control plane. One app-server line can
    /// produce zero or several messages, so this is a queue.
    outbound: VecDeque<ShimToCp>,
    /// The text and the named turn of each outstanding steer, keyed by request
    /// id. Kept only until the reply, so a refused steer can be resent as a new
    /// turn instead of losing the operator's text.
    steered: BTreeMap<u64, (String, String)>,
    /// The coordinator's message id and request id for each outstanding
    /// `turn/start` or `turn/steer` carrying a `ResidentMessage`, keyed by RPC
    /// request id, so the reply or refusal is reported for exactly that
    /// message.
    resident_messages: BTreeMap<u64, (String, String)>,
    /// The id of the most recent request, for the tests that answer one.
    last_id: Option<u64>,
    /// The `clientUserMessageId`s this shim created for the operator's
    /// messages.
    ///
    /// The server echoes every user message as a `userMessage` item. Without
    /// this set the operator would see each message twice: once from the
    /// control plane's record of what was sent, and once from the harness's
    /// echo. Matching by id rather than text makes the suppression exact: two
    /// identical messages a minute apart are two messages, and a `userMessage`
    /// the harness creates itself carries no id from this set and is traced.
    ours: BTreeSet<String>,
}

/// A resume-time snapshot, collected newest first, because the app-server's
/// backwards cursors are the only boundary that excludes later live turns.
struct HistoryHydration {
    thread_id: String,
    turns: Vec<Value>,
    items: Vec<Value>,
    items_cursor: Option<String>,
    seen_turn_cursors: BTreeSet<String>,
    seen_item_cursors: BTreeSet<String>,
    pending: Option<HistoryRequest>,
}

struct HistoryRequest {
    id: u64,
    method: &'static str,
    cursor: String,
    limit: u64,
}

/// The owner of the turn `active_turn` names.
///
/// Every match on it has no catch-all arm, as with the control plane's
/// lifecycle states, so adding a third variant fails to compile at every match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOwner {
    /// A turn started by the operator's text, through `turn/start` or
    /// `turn/steer`. Every new `turn/started` gets this owner until corrected
    /// (see the doc comment on `Inner::active_turn`).
    Operator,
    /// A turn started by `thread/compact/start`, identified by that turn's own
    /// `contextCompaction` item and never inferred from notification order. An
    /// operator's turn can start between the request and the compaction's
    /// `turn/started`, so assuming "the next turn to start is mine"
    /// would mislabel whichever of the two arrived first.
    Compaction,
}

/// A conversation with one `codex app-server`.
///
/// Shared behind an `Arc`: the link's reader threads write into it while the
/// main loop reads from it, so every method takes `&self` and the state is
/// behind one mutex. The mutex is never held across a call into the
/// [`Approvals`] handler, because the handler calls back into the session.
pub struct Session {
    inner: Mutex<Inner>,
    history_identity: Arc<Mutex<Option<super::rpc::HistoryIdentity>>>,
    approvals: OnceLock<Arc<dyn Approvals>>,
    authority_generation: Option<String>,
    authority_revision: Option<String>,
}

impl Session {
    #[cfg(test)]
    pub fn new(out: Box<dyn Write + Send>, model_id: &str) -> Self {
        Self::with_authority(out, model_id, None, None)
    }

    fn with_authority(
        out: Box<dyn Write + Send>,
        model_id: &str,
        authority_generation: Option<String>,
        authority_revision: Option<String>,
    ) -> Self {
        let rpc = Rpc::new(out);
        let history_identity = rpc.history_identity();
        Self {
            inner: Mutex::new(Inner {
                pre_thread: VecDeque::new(),
                pre_thread_bytes: 0,
                pre_thread_rejected: 0,
                children: super::children::Children::default(),
                model_id: model_id.to_string(),
                rpc,
                thread: None,
                history: None,
                active_turn: None,
                compact_nonce: None,
                compacting: BTreeSet::new(),
                harness_model: None,
                harness_models: None,
                chosen_harness_model: None,
                turn_harness_model: BTreeMap::new(),
                initialized: false,
                outbound: VecDeque::new(),
                steered: BTreeMap::new(),
                resident_messages: BTreeMap::new(),
                last_id: None,
                ours: BTreeSet::new(),
            }),
            history_identity,
            approvals: OnceLock::new(),
            authority_generation,
            authority_revision,
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.inner.lock().expect("the codex session"))
    }

    /// Installs the approvals handler. Only the first call takes effect, so one
    /// blocked request can never receive two answers.
    pub fn set_approvals(&self, approvals: Arc<dyn Approvals>) {
        let _ = self.approvals.set(approvals);
    }

    fn approvals(&self) -> Option<Arc<dyn Approvals>> {
        self.approvals.get().cloned()
    }

    pub fn model_id(&self) -> String {
        self.with(|inner| inner.model_id.clone())
    }

    /// The approval path compares a request's `threadId` with this session's.
    pub fn thread_id(&self) -> Option<String> {
        self.with(|inner| inner.thread.clone())
    }

    /// Read by this module's tests, which check the turn a steer would name
    /// against the notifications that set it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn active_turn_id(&self) -> Option<String> {
        self.with(|inner| inner.active_turn.as_ref().map(|(id, _)| id.clone()))
    }

    /// The recorded owner of `turn_id` when it is the active turn, else
    /// `None`. Read by this module's tests, which check the owner against the
    /// notifications that set or correct it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn turn_owner(&self, turn_id: &str) -> Option<TurnOwner> {
        self.with(|inner| match &inner.active_turn {
            Some((id, owner)) if id == turn_id => Some(*owner),
            _ => None,
        })
    }

    /// True once the thread id has been reported to the control plane, the
    /// only event that promotes the resident.
    pub fn has_announced_session(&self) -> bool {
        self.with(|inner| inner.thread.is_some())
    }

    /// Sends a request with its own deadline and returns the request id its
    /// reply will carry.
    pub fn request_within(
        &self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> anyhow::Result<u64> {
        self.request_within_tagged(method, params, within, None)
    }

    fn request_within_tagged(
        &self,
        method: &str,
        params: Value,
        within: Duration,
        resident_message: Option<(String, String)>,
    ) -> anyhow::Result<u64> {
        let sent = self.with(|inner| {
            let id = inner.rpc.request_within(method, params, within);
            if let Ok(id) = &id {
                inner.last_id = Some(*id);
                if let Some(correlation) = &resident_message {
                    if inner.resident_messages.len() >= MAX_PENDING_RESIDENT_MESSAGES {
                        inner.resident_messages.pop_first();
                    }
                    inner.resident_messages.insert(*id, correlation.clone());
                }
            }
            id
        });
        if let Err(err) = &sent {
            // A trace record rather than a log line: it is the operator's only
            // indication that a message did not reach the model.
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_not_sent",
                "method": method,
                "error": err.to_string(),
            }));
        }
        sent
    }

    /// Answers a server request.
    pub fn reply(&self, id: &Value, result: Value) -> anyhow::Result<()> {
        self.with(|inner| inner.rpc.reply(id, result))
    }

    /// Refuses a server request with a JSON-RPC error.
    pub fn reply_error(&self, id: &Value, code: i64, message: &str) -> anyhow::Result<()> {
        self.with(|inner| inner.rpc.reply_error(id, code, message))
    }

    pub fn trace(&self, record: Value) {
        self.with(|inner| {
            let model_id = inner.model_id.clone();
            inner
                .outbound
                .push_back(ShimToCp::Trace { model_id, record });
        });
    }

    /// Queues a message for the control plane that is not a trace record.
    pub fn emit(&self, msg: ShimToCp) {
        self.with(|inner| inner.outbound.push_back(msg));
    }

    pub fn take_outbound(&self) -> Option<ShimToCp> {
        self.with(|inner| inner.outbound.pop_front())
    }

    /// Sends the operator's text into the running turn, or into a new turn.
    ///
    /// Both branches deliver the text to the model. Which branch runs depends
    /// on timing that the operator neither sees nor chooses.
    pub fn steer_or_start(&self, text: &str) -> anyhow::Result<()> {
        self.steer_or_start_with_message(text, None)
    }

    fn steer_or_start_resident_message(
        &self,
        text: &str,
        message_id: &str,
        request_id: &str,
    ) -> anyhow::Result<()> {
        self.steer_or_start_with_message(text, Some((message_id.to_owned(), request_id.to_owned())))
    }

    fn steer_or_start_with_message(
        &self,
        text: &str,
        resident_message: Option<(String, String)>,
    ) -> anyhow::Result<()> {
        let (thread, turn) = self.with(|inner| (inner.thread.clone(), inner.active_turn.clone()));
        let Some(thread) = thread else {
            // Unreachable after the handshake. Traced rather than dropped, so
            // undelivered text always leaves a record.
            self.trace(json!({
                "type": "tunel",
                "subtype": "message_undeliverable",
                "detail": "this resident has no thread yet, so there was nowhere to send what was typed",
            }));
            anyhow::bail!("the codex resident has no thread yet");
        };
        match turn {
            // Never steer into a compaction: it is a summarization request,
            // not the operator's conversation, and the effect of adding text
            // to one is unmeasured and unwanted. A new turn is started
            // instead, the same fallback a refused steer uses.
            Some((_, TurnOwner::Compaction)) => self
                .start_turn_with_message(&thread, text, resident_message)
                .map(|_| ()),
            Some((expected, TurnOwner::Operator)) => {
                // The field `expectedTurnId` is a required precondition on
                // `TurnSteerParams` in the installed build, and the request
                // fails when it does not match the active turn. Measured: the
                // steered text arrives as a `userMessage` item inside the
                // running turn, and the turn answers it. The fallback for a
                // refused steer covers a turn that ends between the operator
                // typing and the steer arriving, a race that remains.
                let client_id = self.mint_client_id();
                let params = json!({
                    "threadId": thread,
                    "input": [text_input(text)],
                    "expectedTurnId": expected,
                    "clientUserMessageId": client_id,
                });
                if let Some(correlation) = resident_message {
                    self.request_within_tagged(
                        "turn/steer",
                        params,
                        TURN_DEADLINE,
                        Some(correlation),
                    )?;
                } else {
                    let id = self.request_within("turn/steer", params, TURN_DEADLINE)?;
                    self.with(|inner| {
                        inner
                            .steered
                            .insert(id, (text.to_string(), expected.clone()));
                    });
                }
                Ok(())
            }
            None => self
                .start_turn_with_message(&thread, text, resident_message)
                .map(|_| ()),
        }
    }

    fn start_turn(&self, thread: &str, text: &str) -> anyhow::Result<u64> {
        self.start_turn_with_message(thread, text, None)
    }

    fn start_turn_with_message(
        &self,
        thread: &str,
        text: &str,
        resident_message: Option<(String, String)>,
    ) -> anyhow::Result<u64> {
        let client_id = self.mint_client_id();
        let chosen = self.with(|inner| inner.chosen_harness_model.clone());
        let mut params = json!({
            "threadId": thread,
            "input": [text_input(text)],
            "clientUserMessageId": client_id,
        });
        // The installed build documents `model` on `turn/start` as an override
        // for this turn and every later turn, so one accepted turn completes
        // the switch. In a running resident this is the only request that
        // carries a chosen model. A mid-turn message is sent as `turn/steer`,
        // whose params carry no model, so the switch can take effect later than
        // the operator's next message.
        if let Some(model) = &chosen {
            params["model"] = json!(model);
        }
        let sent =
            self.request_within_tagged("turn/start", params, TURN_DEADLINE, resident_message);
        if let (Ok(id), Some(model)) = (&sent, chosen) {
            // Recorded against the request id, and `chosen_harness_model` is
            // left set until the server accepts the turn. A refused
            // `turn/start` therefore leaves the choice in place for the next
            // turn, instead of losing the operator's choice to a request that
            // never ran.
            self.with(|inner| inner.turn_harness_model.insert(*id, model));
        }
        sent
    }

    /// Creates an id for the operator's text and stores it in `ours`, so the
    /// server's echo of that text is recognised and not traced.
    fn mint_client_id(&self) -> String {
        let id = format!("tunel-{}", uuid_like());
        self.with(|inner| {
            if inner.ours.len() >= MAX_REMEMBERED_CLIENT_IDS {
                if let Some(oldest) = inner.ours.iter().next().cloned() {
                    inner.ours.remove(&oldest);
                }
            }
            inner.ours.insert(id.clone());
        });
        id
    }

    /// True when the item is the server's echo of the operator's text, which
    /// the control plane has already written to the trace.
    fn is_our_own_echo(&self, item: &Value) -> bool {
        if item["type"].as_str() != Some("userMessage") {
            return false;
        }
        let Some(client_id) = item["clientId"].as_str() else {
            // A user message without a client id was added by the harness
            // itself. Suppressing it would remove it from the transcript with
            // no sign that anything happened.
            return false;
        };
        self.with(|inner| inner.ours.contains(client_id))
    }

    /// Marks a turn as a compaction when the item is of type
    /// `contextCompaction`, the only positive evidence of one. Called from both
    /// `item/started` and `item/completed`: whichever arrives first marks the
    /// turn, and the second call inserts an id `compacting` already holds.
    ///
    /// Never inferred from a missing field or from "the next turn to start is
    /// mine": an operator's turn can start between the
    /// `compact` request and the compaction's `turn/started`. This is the only
    /// place that changes a turn's owner from the default.
    fn note_if_compaction_item(&self, params: &Value) {
        if params["item"]["type"].as_str() != Some("contextCompaction") {
            return;
        }
        let Some(turn_id) = params["turnId"].as_str().map(str::to_string) else {
            return;
        };
        self.with(|inner| {
            inner.compacting.insert(turn_id.clone());
            if let Some((id, owner)) = &mut inner.active_turn {
                if *id == turn_id {
                    *owner = TurnOwner::Compaction;
                }
            }
        });
    }

    /// Reports to the control plane the model this resident runs and the
    /// models it offers.
    ///
    /// **Sent whenever either value arrives, not once when both have.** The
    /// thread reply and the `model/list` reply have no defined order. Waiting
    /// for both would lose the model whenever `model/list` is never answered,
    /// which is what a `codex` build without that method does. An empty
    /// `available` is the control plane's "no list reported", so an unread list
    /// refuses every switch rather than showing an empty sheet.
    fn publish_harness_model_state(&self) {
        let msg = self.with(|inner| ShimToCp::HarnessModelState {
            model_id: inner.model_id.clone(),
            harness_model: inner.harness_model.clone(),
            available: inner.harness_models.clone().unwrap_or_default(),
        });
        self.emit(msg);
    }

    /// Stores the models offered in the harness's `model/list` reply, parsed
    /// by the same function the launch wheel uses
    /// (`launch_models::codex::parse_model_list`, which documents the rows it
    /// skips and why `id` is the value sent).
    ///
    /// An unparseable reply leaves the list unreported rather than reported
    /// empty, so the phone says the session has not reported its models
    /// instead of showing an empty sheet.
    fn note_model_list(&self, result: &Value) {
        // The parser takes a whole reply object, and only its result is here.
        let reply = json!({ "result": result });
        let Some(offered) = tunel_cp::launch_models::codex::parse_model_list(&reply) else {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_model_list_unreadable",
                "detail": "the app-server answered `model/list` without a list of models, so \
                           this resident offers none and every model switch will be refused",
            }));
            return;
        };
        self.with(|inner| inner.harness_models = Some(offered));
        self.publish_harness_model_state();
    }

    /// Stores a model for the next turn this client starts.
    ///
    /// **Accepted while a turn is running, unlike the Claude shim, which
    /// refuses.** Nothing is sent to the harness here: the model is a
    /// parameter of a future `turn/start`, so there is no mid-turn delivery
    /// with unmeasured semantics for a `busy` answer to prevent.
    ///
    /// **A message typed mid-turn is sent as `turn/steer`, which carries no
    /// model**, so the next `turn/start` can come after the operator's next
    /// message, as late as the first message after the running turn ends. This
    /// client places no bound on that delay, so the phone draws it as a
    /// session state rather than as a pending answer.
    ///
    /// The ack reports `ok` for a choice that has only been stored. It means
    /// every new turn from now on carries the model, not that the harness is
    /// running it. That is a separate message, emitted when a `turn/start`
    /// carrying the model is accepted.
    pub fn set_harness_model(&self, harness_model: &str, nonce: &str) -> ShimToCp {
        let model_id = self.model_id();
        self.with(|inner| inner.chosen_harness_model = Some(harness_model.to_string()));
        ShimToCp::HarnessModelOutcome {
            model_id,
            nonce: nonce.to_string(),
            ok: true,
            busy: false,
            detail: None,
        }
    }

    /// Asks the harness to summarise its conversation and continue from the
    /// summary.
    ///
    /// Returns `Some` with an outcome known without asking the server: a turn
    /// is running, there is no thread yet, or the request could not be sent.
    /// A `None` result means `thread/compact/start` was sent. The outcome arrives later
    /// from that turn's `turn/completed`, from an `error` notification inside
    /// it (`on_notification`), or from a refusal of the request
    /// (`on_failure`).
    pub fn compact(&self, nonce: &str) -> Option<ShimToCp> {
        let model_id = self.model_id();
        let (thread, busy) = self.with(|inner| (inner.thread.clone(), inner.active_turn.is_some()));
        if busy {
            return Some(ShimToCp::CompactOutcome {
                model_id,
                nonce: nonce.to_string(),
                ok: false,
                busy: true,
                detail: None,
            });
        }
        let Some(thread) = thread else {
            return Some(ShimToCp::CompactOutcome {
                model_id,
                nonce: nonce.to_string(),
                ok: false,
                busy: false,
                detail: Some("this resident has no thread yet".into()),
            });
        };
        match self.request_within(
            "thread/compact/start",
            json!({ "threadId": thread }),
            TURN_DEADLINE,
        ) {
            Ok(_) => {
                self.with(|inner| inner.compact_nonce = Some(nonce.to_string()));
                None
            }
            Err(err) => Some(ShimToCp::CompactOutcome {
                model_id,
                nonce: nonce.to_string(),
                ok: false,
                busy: false,
                detail: Some(err.to_string()),
            }),
        }
    }

    /// Writes one timeout record for each request whose deadline has passed,
    /// and drops the state stored against it.
    pub fn sweep(&self, now: Instant) {
        for (id, pending) in self.with(|inner| inner.rpc.expired(now)) {
            self.with(|inner| inner.steered.remove(&id));
            self.with(|inner| inner.resident_messages.remove(&id));
            // An unanswered `turn/start` confirms no model, and no later reply
            // can match its entry, so the entry is removed.
            // The field `chosen_harness_model` stays set, so the next turn carries it.
            self.with(|inner| inner.turn_harness_model.remove(&id));
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_timed_out",
                "method": pending.method,
                "detail": "the app-server did not answer this request; a malformed request draws \
                           no reply at all from it, so nothing else would ever have ended the wait",
            }));
            if matches!(
                pending.method.as_str(),
                "thread/turns/list" | "thread/items/list"
            ) {
                self.fail_history("a page of the resumed thread's history timed out");
            }
        }
    }

    pub fn on_line(&self, line: &str) {
        self.on_incoming(classify(line));
    }

    pub fn on_incoming(&self, incoming: Incoming) {
        match incoming {
            Incoming::Reply { id, result } => self.on_reply(&id, result),
            Incoming::Failure { id, code, message } => self.on_failure(&id, code, &message),
            Incoming::Notification { method, params } => self.on_notification(&method, params),
            Incoming::ServerRequest { id, method, params } => {
                self.on_server_request(id, &method, params)
            }
            // The only evidence that the protocol changed, so the record keeps
            // the raw text and not only a marker.
            Incoming::Unreadable { raw } => self.trace(json!({
                "type": "tunel",
                "subtype": "harness_line_unreadable",
                "raw": raw,
            })),
        }
    }

    fn on_reply(&self, id: &Value, result: Value) {
        let Some(pending) = self.with(|inner| inner.rpc.resolve(id)) else {
            // No request is outstanding for this id: the reply arrived after
            // `sweep` timed the request out, or answers a request this client
            // never sent. Either is worth a record, and only `sweep` makes the
            // first case possible.
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_reply_unmatched",
                "id": id,
            }));
            return;
        };
        match pending.method.as_str() {
            "initialize" => {
                self.with(|inner| inner.initialized = true);
                self.note_unmeasured_version(&result);
            }
            "thread/list" => {
                let messages = self.with(|inner| {
                    let Some(owner) = inner.thread.clone() else {
                        return Vec::new();
                    };
                    let threads = result["data"].as_array().cloned().unwrap_or_default();
                    inner.children.listed(&inner.model_id, &owner, &threads)
                });
                for message in messages {
                    self.emit(message);
                }
            }
            "model/list" => self.note_model_list(&result),
            "thread/start" => self.on_thread(&pending.method, &result),
            // Only a resume reply starts history paging. A new thread has no
            // keyboard-held period, and the control plane expects no
            // `HeldDone` for it, so the two methods have separate arms.
            "thread/resume" => {
                self.on_thread(&pending.method, &result);
                self.begin_history(&result);
            }
            "thread/turns/list" => self.on_turns_page(&result),
            "thread/items/list" => self.on_items_page(&result),
            "turn/steer" => {
                // The steer was accepted, so the text is in the running turn
                // and does not need resending.
                if let Some(key) = our_id(id) {
                    self.with(|inner| inner.steered.remove(&key));
                }
            }
            // An accepted turn carrying the chosen model is the only
            // confirmation of a switch this harness gives: it names its model
            // in the `thread/start` reply and emits nothing after a switch.
            // The state published here therefore states that the harness took
            // a turn with that parameter, not that the operator's choice took
            // effect, which this client cannot verify.
            "turn/start" => {
                let carried = our_id(id)
                    .and_then(|key| self.with(|inner| inner.turn_harness_model.remove(&key)));
                if let Some(model) = carried {
                    self.with(|inner| {
                        if inner.chosen_harness_model.as_deref() == Some(model.as_str()) {
                            inner.chosen_harness_model = None;
                        }
                        inner.harness_model = Some(model);
                    });
                    self.publish_harness_model_state();
                }
            }
            _ => {}
        }
        if matches!(pending.method.as_str(), "turn/steer" | "turn/start") {
            let correlation =
                our_id(id).and_then(|key| self.with(|inner| inner.resident_messages.remove(&key)));
            if let Some((message_id, request_id)) = correlation {
                self.emit(ShimToCp::ResidentMessageOutcome {
                    model_id: self.model_id(),
                    message_id,
                    request_id,
                    outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
                });
            }
        }
    }

    /// Promotes the resident from a thread reply's id, the only id a later
    /// resume can use.
    fn on_thread(&self, method: &str, result: &Value) {
        let Some(thread) = result["thread"]["id"].as_str() else {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_thread_unusable",
                "method": method,
                "detail": "the app-server answered without a thread id, so this resident has \
                           nothing to send a turn to and nothing a keyboard could resume",
            }));
            return;
        };
        let model_id = self.with(|inner| {
            inner.thread = Some(thread.to_string());
            // The only message in which this harness reports its model
            // unprompted. A reply without a model leaves the last known value
            // unchanged, because an absent field does not mean no model.
            if let Some(model) = result["model"].as_str() {
                inner.harness_model = Some(model.to_string());
            }
            inner.model_id.clone()
        });
        self.emit(ShimToCp::SessionStarted {
            model_id,
            session_id: thread.to_string(),
            authority_generation: self.authority_generation.clone(),
            authority_revision: self.authority_revision.clone(),
            resolved_sandbox: Some(resolved_sandbox(result)),
        });
        self.publish_harness_model_state();
        if method == "thread/resume" {
            // A picked-up owner may have sub-agents spawned before the pick-up.
            // The server lists them, each with its parent.
            let _ = self.request_within_tagged(
                "thread/list",
                json!({"ancestorThreadId": thread, "sourceKinds": ["subAgentThreadSpawn"], "limit": 100}),
                Duration::from_secs(10),
                None,
            );
        }
        let (waiting, rejected) = self.with(|inner| {
            inner.pre_thread_bytes = 0;
            (
                std::mem::take(&mut inner.pre_thread),
                std::mem::take(&mut inner.pre_thread_rejected),
            )
        });
        for (method, params, request) in waiting {
            if request {
                self.route_foreign_notification(&method, &params);
            } else {
                self.on_notification(&method, params);
            }
        }
        if rejected > 0 {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_events_dropped",
                "count": rejected,
                "detail": "events that arrived before this resident's thread existed were past the \
                           buffer's ceiling and were dropped",
            }));
        }
    }

    /// Forwards every item of a resumed thread's history (the legacy,
    /// unpaginated reply shape) to the control plane as `Held` messages, then
    /// `HeldDone`.
    ///
    /// **The shim forwards and filters nothing.** Whether an item is new
    /// depends on a cursor in the control plane's durable registry. This
    /// process restarts on every deploy and holds no reliable state for that
    /// decision. The shim also does not write the boundary record stating that
    /// the tunnel did not observe these items live: that record is written in
    /// one place in the control plane, and a shim writing it could attach it to
    /// items the tunnel did observe. So the whole history is sent on every
    /// pick-up, and the control plane discards what its cursor already covers.
    ///
    /// **`HeldDone` is emitted on every path, including an unreadable reply.**
    /// A pick-up records a pending import that only this message clears, and
    /// the message also releases the pick-up mark. A path that returned without
    /// it would leave no trace record, the import pending, and the mark waiting
    /// for a period that never ends.
    ///
    /// **An empty thread is not a failure.** An empty `turns` is a session
    /// nobody used at a keyboard, and a note there would be noise. The note is
    /// for a structurally wrong reply with no readable `turns`, which means the
    /// history could not be read, not that nothing happened.
    fn forward_legacy_held_period(&self, result: &Value) {
        let model_id = self.model_id();
        match result["thread"]["turns"].as_array() {
            Some(turns) => {
                // Starts at zero and carries across turns (see `turn_at`).
                let mut previous_at = 0;
                for (nth, turn) in turns.iter().enumerate() {
                    let at = turn_at(turn, previous_at);
                    previous_at = at;
                    // A turn without an id is identified by its position, as
                    // the control plane identifies an item without an id. The
                    // id must be the string the next resume produces for the
                    // same turn, or the cursor matches nothing. A position is
                    // stable while the thread's history does not change, a
                    // weaker guarantee than a real id but better than dropping
                    // the turn's items without a record.
                    let turn_id = match turn["id"].as_str() {
                        Some(id) => id.to_string(),
                        None => format!("#{nth}"),
                    };
                    // Absent or unreadable `items` is treated as empty on
                    // purpose. Measured: a turn whose items were not loaded
                    // comes back with `items: []`, which means the harness has
                    // none to give, not that the reply could not be read.
                    let Some(items) = turn["items"].as_array() else {
                        continue;
                    };
                    for item in items {
                        self.emit(ShimToCp::Held {
                            model_id: model_id.clone(),
                            turn_id: turn_id.clone(),
                            item: item.clone(),
                            at,
                        });
                    }
                }
            }
            None => self.trace(json!({
                "type": "tunel",
                "subtype": "harness_history_unreadable",
                "detail": "the app-server answered the resume without this thread's turns, so \
                           whatever was done at the keyboard could not be carried into the trace",
            })),
        }
        self.emit(ShimToCp::HeldDone { model_id });
    }

    /// Starts paging the history snapshot bounded by a resume reply's cursors.
    ///
    /// The paging must start from the backwards cursors: listing from the head
    /// would let a turn that begins after the resume enter both this import and
    /// the live notification stream. Each cursor names the last row that
    /// existed when `thread/resume` answered.
    fn begin_history(&self, result: &Value) {
        if result["thread"]["historyMode"].as_str() != Some("paginated") {
            // Compatibility for the measured legacy shape. The parameter `excludeTurns` is
            // ignored by app-server builds old enough to return that shape.
            self.forward_legacy_held_period(result);
            return;
        }
        let Some(thread_id) = result["thread"]["id"].as_str().map(str::to_string) else {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_history_unreadable",
                "detail": "the app-server resumed a paginated thread without its id, so its history could not be paged",
            }));
            self.emit(ShimToCp::HeldDone {
                model_id: self.model_id(),
            });
            return;
        };
        let turns_cursor = result["turnsBackwardsCursor"].as_str().map(str::to_string);
        let items_cursor = result["itemsBackwardsCursor"].as_str().map(str::to_string);
        let mut hydration = HistoryHydration {
            thread_id,
            turns: Vec::new(),
            items: Vec::new(),
            items_cursor,
            seen_turn_cursors: BTreeSet::new(),
            seen_item_cursors: BTreeSet::new(),
            pending: None,
        };
        if let Some(cursor) = &turns_cursor {
            hydration.seen_turn_cursors.insert(cursor.clone());
        }
        self.with(|inner| inner.history = Some(hydration));
        match turns_cursor {
            Some(cursor) => self.request_turns_page(cursor),
            None => self.begin_items_pages(),
        }
    }

    fn request_turns_page(&self, cursor: String) {
        self.request_history_page("thread/turns/list", cursor, HISTORY_PAGE_LIMIT);
    }

    fn on_turns_page(&self, result: &Value) {
        let Some(rows) = result["data"].as_array().cloned() else {
            self.fail_history("a turn-history page did not contain a readable data array");
            return;
        };
        let next = result["nextCursor"].as_str().map(str::to_string);
        let repeated = self.with(|inner| {
            let Some(history) = inner.history.as_mut() else {
                return false;
            };
            history.turns.extend(rows);
            next.as_ref()
                .is_some_and(|cursor| !history.seen_turn_cursors.insert(cursor.clone()))
        });
        if repeated {
            self.fail_history("the app-server repeated a turn-history cursor");
        } else if let Some(cursor) = next {
            self.request_turns_page(cursor);
        } else {
            self.begin_items_pages();
        }
    }

    fn begin_items_pages(&self) {
        let cursor = self.with(|inner| {
            let history = inner.history.as_mut()?;
            let cursor = history.items_cursor.take();
            if let Some(cursor) = &cursor {
                history.seen_item_cursors.insert(cursor.clone());
            }
            cursor
        });
        match cursor {
            Some(cursor) => self.request_items_page(cursor),
            None => self.finish_history(),
        }
    }

    fn request_items_page(&self, cursor: String) {
        self.request_history_page("thread/items/list", cursor, HISTORY_PAGE_LIMIT);
    }

    fn request_history_page(&self, method: &'static str, cursor: String, limit: u64) {
        let failed = self.with(|inner| {
            let Some(history) = inner.history.as_mut() else {
                return false;
            };
            let mut params = json!({
                "threadId": history.thread_id,
                "cursor": cursor,
                "limit": limit,
                "sortDirection": "desc",
            });
            if method == "thread/turns/list" {
                params["itemsView"] = json!("notLoaded");
            }
            match inner
                .rpc
                .request_within(method, params, HISTORY_PAGE_DEADLINE)
            {
                Ok(id) => {
                    history.pending = Some(HistoryRequest {
                        id,
                        method,
                        cursor,
                        limit,
                    });
                    inner.last_id = Some(id);
                    false
                }
                Err(_) => true,
            }
        });
        if failed {
            self.fail_history("a history page could not be requested");
        }
    }

    /// Matches the exact reply prefix the 0.163.0 serializer was measured to
    /// write, deliberately not a permissive JSON recognizer. A reordered or
    /// unknown envelope gets the ordinary terminal line limit. The comma after
    /// the id keeps request 1 from matching a reply to request 10.
    fn history_prefix(&self, prefix: &[u8]) -> Option<(u64, bool)> {
        let request = (*self.history_identity.lock().unwrap())?;
        if request.deadline <= Instant::now() {
            return None;
        }
        let expected = format!("{{\"id\":{},\"result\":{{\"data\":[", request.id);
        prefix
            .starts_with(expected.as_bytes())
            .then_some((request.id, request.can_shrink))
    }

    fn retry_history(&self, id: u64) -> bool {
        let request = self.with(|inner| {
            let request = inner.history.as_mut()?.pending.take()?;
            if request.id != id || request.limit <= 1 {
                return None;
            }
            inner.rpc.resolve(&json!(id))?;
            Some(request)
        });
        let Some(request) = request else {
            return false;
        };
        self.request_history_page(request.method, request.cursor, request.limit / 2);
        true
    }

    fn terminal_line(&self, invalid_text: bool, detail: &str) {
        *self.history_identity.lock().unwrap() = None;
        // Taking `history` stops a later timeout or end of file from emitting
        // a second `HeldDone`. Buffered partial history is discarded, never
        // emitted.
        if self
            .with(|inner| inner.history.take().is_some() || inner.rpc.has_pending("thread/resume"))
        {
            self.emit(ShimToCp::HeldDone {
                model_id: self.model_id(),
            });
        }
        self.trace(json!({"type":"tunel",
            "subtype":child_group::failure_subtype(invalid_text, detail),
            "detail":detail}));
    }

    fn on_items_page(&self, result: &Value) {
        let Some(rows) = result["data"].as_array().cloned() else {
            self.fail_history("an item-history page did not contain a readable data array");
            return;
        };
        let next = result["nextCursor"].as_str().map(str::to_string);
        let repeated = self.with(|inner| {
            let Some(history) = inner.history.as_mut() else {
                return false;
            };
            history.items.extend(rows);
            next.as_ref()
                .is_some_and(|cursor| !history.seen_item_cursors.insert(cursor.clone()))
        });
        if repeated {
            self.fail_history("the app-server repeated an item-history cursor");
        } else if let Some(cursor) = next {
            self.request_items_page(cursor);
        } else {
            self.finish_history();
        }
    }

    fn fail_history(&self, detail: &str) {
        *self.history_identity.lock().unwrap() = None;
        if self.with(|inner| inner.history.take()).is_none() {
            return;
        }
        self.trace(json!({
            "type": "tunel",
            "subtype": "harness_history_unreadable",
            "detail": detail,
        }));
        self.emit(ShimToCp::HeldDone {
            model_id: self.model_id(),
        });
    }

    fn finish_history(&self) {
        *self.history_identity.lock().unwrap() = None;
        let Some(mut history) = self.with(|inner| inner.history.take()) else {
            return;
        };
        // Both lists were read newest first from the resume-time cursors.
        history.turns.reverse();
        history.items.reverse();

        let mut turns = BTreeMap::new();
        let mut previous_at = 0;
        for (nth, turn) in history.turns.iter().enumerate() {
            let at = turn_at(turn, previous_at);
            previous_at = at;
            let id = turn["id"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("#{nth}"));
            turns.insert(id, at);
        }

        let model_id = self.model_id();
        let mut unreadable = 0_u64;
        let mut previous_item_at = 0;
        for (nth, row) in history.items.into_iter().enumerate() {
            let Some(item) = row.get("item").filter(|item| !item.is_null()).cloned() else {
                unreadable += 1;
                continue;
            };
            let turn_id = row["turnId"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("#item-{nth}"));
            let at = turns.get(&turn_id).copied().unwrap_or_else(|| {
                row["completedAtMs"]
                    .as_u64()
                    .or_else(|| row["startedAtMs"].as_u64())
                    .unwrap_or(previous_item_at)
            });
            previous_item_at = at;
            self.emit(ShimToCp::Held {
                model_id: model_id.clone(),
                turn_id,
                item,
                at,
            });
        }
        if unreadable > 0 {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_history_items_unreadable",
                "count": unreadable,
                "detail": "history rows without an item were skipped; the rest of the resume-time snapshot was preserved",
            }));
        }
        self.emit(ShimToCp::HeldDone { model_id });
    }

    fn on_failure(&self, id: &Value, code: i64, message: &str) {
        let pending = self.with(|inner| inner.rpc.resolve(id));
        if pending.as_ref().is_some_and(|pending| {
            matches!(
                pending.method.as_str(),
                "thread/turns/list" | "thread/items/list"
            )
        }) {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_failed",
                "method": pending.as_ref().map(|pending| pending.method.as_str()),
                "code": code,
                "error": message,
            }));
            self.fail_history("the app-server refused a page of the resumed thread's history");
            return;
        }
        let correlated = if pending
            .as_ref()
            .is_some_and(|pending| matches!(pending.method.as_str(), "turn/steer" | "turn/start"))
        {
            our_id(id).and_then(|key| self.with(|inner| inner.resident_messages.remove(&key)))
        } else {
            None
        };
        if let Some((message_id, request_id)) = correlated {
            self.emit(ShimToCp::ResidentMessageOutcome {
                model_id: self.model_id(),
                message_id,
                request_id,
                outcome: tunel_cp::adapter::ResidentMessageOutcome::Refused {
                    detail: message.to_string(),
                },
            });
            self.trace(json!({
                "type":"tunel",
                "subtype":"coordinator_message_refused",
                "code":code,
                "detail":message,
            }));
            return;
        }
        // A refused `turn/start` never ran, so its model is not confirmed.
        // Only the per-request entry is removed. The choice stays in
        // `chosen_harness_model`, and the next turn carries it again.
        if let Some(key) = our_id(id) {
            self.with(|inner| inner.turn_harness_model.remove(&key));
        }
        // A refused `thread/compact/start` started no turn, so no
        // `turn/completed` will report an outcome. Without this branch the
        // nonce would stay in `compact_nonce` forever, and the operator's
        // request would end only when the phone's deadline expired, which
        // reads as an unresponsive resident rather than a refusal.
        if pending.as_ref().map(|p| p.method.as_str()) == Some("thread/compact/start") {
            if let Some(nonce) = self.with(|inner| inner.compact_nonce.take()) {
                let model_id = self.model_id();
                self.emit(ShimToCp::CompactOutcome {
                    model_id,
                    nonce,
                    ok: false,
                    busy: false,
                    detail: Some(message.to_string()),
                });
            }
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_failed",
                "method": "thread/compact/start",
                "code": code,
                "error": message,
            }));
            return;
        }
        let steered = our_id(id).and_then(|key| self.with(|inner| inner.steered.remove(&key)));
        let Some((text, expected)) = steered else {
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_failed",
                "method": pending.map(|p| p.method),
                "code": code,
                "error": message,
            }));
            return;
        };
        // The turn ended between the operator typing and the steer arriving.
        // The refusal shows the expected turn is no longer active, so the
        // recorded active turn is cleared if it is still that turn.
        let thread = self.with(|inner| {
            if inner.active_turn.as_ref().map(|(id, _)| id.as_str()) == Some(expected.as_str()) {
                inner.active_turn = None;
            }
            inner.thread.clone()
        });
        let sent = match &thread {
            Some(thread) => self.start_turn(thread, &text).map(|_| ()),
            None => Err(anyhow::anyhow!("this resident has no thread")),
        };
        self.trace(json!({
            "type": "tunel",
            "subtype": "steer_fell_back_to_turn_start",
            "expected_turn_id": expected,
            "code": code,
            "error": message,
            "delivered": sent.is_ok(),
            "detail": "the turn this message was meant to join had already ended, so it was sent \
                       as a turn of its own",
        }));
    }

    pub(super) fn native_source_unverified(&self, method: &str, params: &Value) -> bool {
        self.with(|inner| {
            inner.thread.is_none()
                || super::children::foreign_thread(inner.thread.as_deref(), method, params)
                    .is_some()
        })
    }

    fn route_foreign_notification(&self, method: &str, params: &Value) -> bool {
        self.route_foreign_event(method, params, false)
    }

    fn route_foreign_event(&self, method: &str, params: &Value, request: bool) -> bool {
        let waiting = self.with(|inner| {
            if inner.thread.is_some()
                || (!request
                    && params.get("threadId").is_none()
                    && super::children::global_notification(method))
            {
                return false;
            }
            let bytes = params.to_string().len();
            if inner.pre_thread.len() < 128
                && inner.pre_thread_bytes.saturating_add(bytes) <= 512 * 1024
            {
                inner
                    .pre_thread
                    .push_back((method.into(), params.clone(), request));
                inner.pre_thread_bytes += bytes;
            } else {
                inner.pre_thread_rejected += 1;
            }
            true
        });
        if waiting {
            return true;
        }
        let routed = self.with(|inner| {
            let owner = inner.thread.clone()?;
            let model_id = inner.model_id.clone();
            // An inter-agent message carries the owner's thread id but was not
            // written by the owner. Its typed author and recipient fields
            // identify the agents involved.
            if !request
                && method == "rawResponseItem/completed"
                && params["item"]["type"] == "agent_message"
                && params["threadId"].as_str() == Some(owner.as_str())
            {
                return Some(Some(inner.children.inter_agent(&model_id, &owner, params)));
            }
            let thread = super::children::foreign_thread(Some(&owner), method, params)?;
            let thread = (thread != "unattributed").then_some(thread);
            Some(
                inner
                    .children
                    .foreign(&model_id, &owner, thread.as_deref(), method, params),
            )
        });
        match routed {
            Some(message) => {
                if let Some(message) = message {
                    self.emit(message);
                }
                true
            }
            None => false,
        }
    }

    /// Writes one record to the owner's conversation when the app-server's
    /// version is not in `MEASURED_VERSIONS`. Sub-agents are still shown, and
    /// the record names the likely cause if they look wrong.
    fn note_unmeasured_version(&self, result: &Value) {
        let version = result["userAgent"]
            .as_str()
            .and_then(|ua| ua.strip_prefix("tunel/"))
            .and_then(|rest| rest.split(' ').next());
        if version.is_some_and(|v| MEASURED_VERSIONS.contains(&v)) {
            return;
        }
        self.trace(json!({
            "type": "tunel",
            "subtype": "harness_version_unmeasured",
            "harness": "codex",
            "version": version,
            "detail": "harness version not yet measured",
        }));
    }

    pub fn on_notification(&self, method: &str, params: Value) {
        // A child is keyed on the first activity event, `item/started`
        // included: the child's own events start arriving between its activity
        // item's start and its completion (measured on 0.162.1 and 0.163.0).
        if matches!(method, "item/started" | "item/completed")
            && params["item"]["type"] == "subAgentActivity"
        {
            let messages = self.with(|inner| {
                let (Some(owner), Some(thread)) =
                    (inner.thread.clone(), params["threadId"].as_str())
                else {
                    return Vec::new();
                };
                let model_id = inner.model_id.clone();
                inner
                    .children
                    .activity(&model_id, &owner, thread, &params["item"])
            });
            for message in messages {
                self.emit(message);
            }
        }
        if self.route_foreign_notification(method, &params) {
            // A server request id belongs to this RPC connection, not to a
            // thread. Withdraw a card already shown for a request from an
            // unverified source, without passing any foreign event into the
            // owner's conversation or state.
            if method == "serverRequest/resolved" {
                if let Some(approvals) = self.approvals() {
                    approvals.on_notification(self, method, &params);
                }
            }
            return;
        }
        if let Some(approvals) = self.approvals() {
            if approvals.on_notification(self, method, &params) == Handled::Yes {
                return;
            }
        }
        match method {
            // Records the active turn id, which `turn/steer` requires.
            //
            // **The owner defaults to `Operator`, never `Compaction`.** A
            // compaction's `turn/started` is identical to an operator turn's,
            // so this notification carries nothing to decide the owner by.
            // The default is right on the common path and is corrected when
            // `note_if_compaction_item` receives that turn's own item (see the
            // doc comment on `Inner::active_turn`).
            "turn/started" => {
                let turn = params["turn"]["id"].as_str().map(str::to_string);
                self.with(|inner| inner.active_turn = turn.map(|id| (id, TurnOwner::Operator)));
            }
            // The active turn is cleared only when the completion names it. A
            // completion for another turn gives no information about the active turn,
            // and clearing on it would send the next message as a new turn
            // while a turn is still running.
            "turn/completed" => {
                let ended = params["turn"]["id"].as_str().map(str::to_string);
                self.with(|inner| {
                    if inner.active_turn.as_ref().map(|(id, _)| id.as_str()) == ended.as_deref() {
                        inner.active_turn = None;
                    }
                });
                // Every completed turn is reported to the control plane, not
                // only the active one. The reported turns are the bound the
                // next pick-up imports from, and an omitted turn would be
                // delivered live and then imported again as keyboard work.
                //
                // **An interrupted turn is reported here too.** This harness
                // reports an interrupt as an ordinary completion with
                // `status: "interrupted"`, so the bound is correct without
                // reading the status, and the turn the operator stopped is the
                // one whose prompt they will look for. The notification's copy
                // of the turn carries no items, so only the id is used.
                //
                // **A turn identified as a compaction is not reported.** The
                // bound must never be a turn id missing from resumed history,
                // and whether a compaction's id appears there is unmeasured.
                // Not reporting it risks a visible duplicate on pick-up, which
                // is preferred to dropping a whole conversation without a
                // record. If `compact_nonce` is still set, the completion
                // becomes the outcome of the compact request. If it was
                // already taken (an `error` notification arrived first) or
                // never set (this client did not request the compaction), the
                // completion emits no message.
                if let Some(turn_id) = ended {
                    if self.with(|inner| inner.compacting.remove(&turn_id)) {
                        if let Some(nonce) = self.with(|inner| inner.compact_nonce.take()) {
                            // A turn that ended `failed` or `interrupted` is a
                            // compaction that did not complete, which is how a
                            // retried harness error ends when the retries run
                            // out. The turn's own error is the detail. An
                            // absent status counts as success.
                            let status = params["turn"]["status"].as_str();
                            let ok = !matches!(status, Some("failed" | "interrupted"));
                            let detail = if ok {
                                None
                            } else {
                                params["turn"]["error"]["message"]
                                    .as_str()
                                    .map(str::to_string)
                            };
                            let model_id = self.model_id();
                            self.emit(ShimToCp::CompactOutcome {
                                model_id,
                                nonce,
                                ok,
                                busy: false,
                                detail,
                            });
                        }
                    } else {
                        let model_id = self.model_id();
                        self.emit(ShimToCp::TurnCompleted { model_id, turn_id });
                    }
                }
            }
            "item/started" => {
                self.note_if_compaction_item(&params);
                let kind = params["item"]["type"].as_str().unwrap_or_default();
                if TRACED_WHILE_RUNNING.contains(&kind) && !self.is_our_own_echo(&params["item"]) {
                    self.trace(params);
                }
            }
            "item/completed" => {
                self.note_if_compaction_item(&params);
                if !self.is_our_own_echo(&params["item"]) {
                    self.trace(params);
                }
            }
            // The app-server reports a compaction's failure as an `error`
            // notification during the turn `thread/compact/start` started,
            // not as a status on the turn. The arm matches while a compact is
            // outstanding, not by turn id, because measured `error`
            // notifications carry none. An unrelated `error` while no compact
            // is outstanding falls through to the ordinary trace arm.
            //
            // An error with `willRetry: true` is not the compaction's outcome:
            // the attempt continues and ends with the turn's own completion or
            // a later final error. It is traced like any other error. The text
            // is `error.message` from the 0.163.0 schema onwards, and
            // `message` in the older shape.
            "error"
                if params["willRetry"] != Value::Bool(true)
                    && self.with(|inner| inner.compact_nonce.is_some()) =>
            {
                let nonce = self
                    .with(|inner| inner.compact_nonce.take())
                    .expect("checked above");
                let detail = params["error"]["message"]
                    .as_str()
                    .or_else(|| params["message"].as_str())
                    .map(str::to_string);
                let model_id = self.model_id();
                self.emit(ShimToCp::CompactOutcome {
                    model_id,
                    nonce,
                    ok: false,
                    busy: false,
                    detail,
                });
                self.trace(json!({ "method": method, "params": params }));
            }
            "thread/tokenUsage/updated" => {
                let model_id = self.model_id();
                if let Some(msg) = project_token_usage(&model_id, &params) {
                    self.emit(msg);
                }
            }
            _ if BOOKKEEPING.contains(&method) || method.starts_with(BOOKKEEPING_PREFIX) => {}
            // Every other method, including ones this build does not
            // recognise. The record wraps the params with the method name,
            // because an unfamiliar body alone does not show its source.
            _ => self.trace(json!({ "method": method, "params": params })),
        }
    }

    pub fn on_server_request(&self, id: Value, method: &str, params: Value) {
        let mut evidence = if params.is_object() {
            params.clone()
        } else {
            json!({"params":params})
        };
        evidence["requestId"] = id.clone();
        let foreign = self.route_foreign_event(method, &evidence, true);
        if let Some(approvals) = self.approvals() {
            if approvals.on_server_request(self, &id, method, &params) == Handled::Yes {
                return;
            }
        }
        // The server is blocked on this request. Refusing it stops a Codex
        // upgrade that adds a request method from blocking the resident
        // permanently: no card exists, so `APPROVAL_EXPIRY` never ends it, and
        // the turn would wait forever.
        //
        // Measured on 27 August 2026: an error reply to a server request does
        // not end the turn. The turn continued, and `turn/completed` arrived
        // with status `completed`.
        //
        // -32601 is "method not found", which is accurate for this client: it
        // has no way to show the request to the operator.
        let refused = self.reply_error(
            &id,
            -32601,
            "tunel: this resident's adapter has no way to put that request to a person, so it \
             cannot be answered",
        );
        if foreign {
            return;
        }
        self.trace(json!({
            "type": "tunel",
            "subtype": "unknown_server_request",
            "request_id": id,
            "method": method,
            "refused": refused.is_ok(),
            "detail": "the app-server asked something this build does not understand; it was \
                       refused so the turn is not left waiting, and nothing was put to the operator",
        }));
    }
}

/// Reads the sandbox Codex resolved, from the thread reply. The runtime roots
/// are the implicit workspace set, and `sandbox.writableRoots` adds explicit
/// roots. Neither the submitted params nor `cwd` alone is taken as the
/// resolved sandbox.
fn resolved_sandbox(result: &Value) -> tunel_cp::grant::ResolvedSandbox {
    use tunel_cp::grant::ResolvedSandbox;

    match result["sandbox"]["type"].as_str() {
        Some("dangerFullAccess") => ResolvedSandbox::Unrestricted,
        Some("workspaceWrite") => {
            let mut roots = std::collections::BTreeSet::new();
            for value in result["runtimeWorkspaceRoots"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(
                    result["sandbox"]["writableRoots"]
                        .as_array()
                        .into_iter()
                        .flatten(),
                )
            {
                if let Some(path) = value.as_str() {
                    roots.insert(std::path::PathBuf::from(path));
                }
            }
            ResolvedSandbox::Restricted {
                writable_roots: roots.into_iter().collect(),
            }
        }
        Some("readOnlyAccess") => ResolvedSandbox::Restricted {
            writable_roots: Vec::new(),
        },
        _ => ResolvedSandbox::Unknown,
    }
}

impl HarnessSink for Session {
    fn deliver(&self, msg: &CpToShim) -> anyhow::Result<()> {
        match msg {
            CpToShim::UserMessage { text } => self.steer_or_start(text),
            CpToShim::NativeCommand { .. } => {
                anyhow::bail!("unsupported: native commands are disabled for this harness")
            }
            // Always answered, per the contract on `CpToShim::Compact`: `Ok`
            // means the instruction was processed, not that a compaction
            // happened. The method `compact` chooses the outcome: immediately for `busy`
            // or a send failure, later for a compaction that was sent.
            CpToShim::Compact { nonce } => {
                if let Some(outcome) = self.compact(nonce) {
                    self.emit(outcome);
                }
                Ok(())
            }
            // Always answered, per the contract on `CpToShim::SetHarnessModel`:
            // An `Ok` answer means the instruction was processed, not that a turn has run
            // under the new model. On this harness `set_harness_model` always
            // reports the choice as accepted. Its doc comment explains why a
            // running turn is not a reason to refuse.
            CpToShim::SetHarnessModel {
                harness_model,
                nonce,
            } => {
                let outcome = self.set_harness_model(harness_model, nonce);
                self.emit(outcome);
                Ok(())
            }
            CpToShim::ApprovalDecided {
                request_id,
                decision,
                input,
            } => {
                if let Some(approvals) = self.approvals() {
                    if approvals.on_decision(self, request_id, decision, input) == Handled::Yes {
                        return Ok(());
                    }
                }
                // The server stays blocked on this request, and no other
                // message will unblock it, so a trace record tells the operator
                // the answer was not delivered.
                self.trace(json!({
                    "type": "tunel",
                    "subtype": "approval_answer_undeliverable",
                    "request_id": request_id,
                    "detail": "this resident has no approval channel, so an answer to a card \
                               could not be carried back to the harness",
                }));
                anyhow::bail!("no approval channel for request {request_id}");
            }
            CpToShim::McpResponse { .. } => Ok(()),
            CpToShim::SpawnOutcomeNotice {
                operation_id,
                result,
            } => self.steer_or_start(&tunel_cp::adapter::spawn_outcome_notice_text(
                operation_id,
                result,
            )),
            CpToShim::GrantOutcomeNotice {
                operation_id,
                resolution,
            } => self.steer_or_start(&tunel_cp::adapter::grant_outcome_notice_text(
                operation_id,
                resolution,
            )),
            CpToShim::ResidentMessage { .. } => {
                let CpToShim::ResidentMessage {
                    message_id,
                    request_id,
                    text,
                } = msg
                else {
                    unreachable!()
                };
                self.steer_or_start_resident_message(text, message_id, request_id)
            }
        }
    }
}

/// One app-server's stdout, as a stream of messages for the control plane.
pub struct Source {
    session: Arc<Session>,
    /// Lines are read on a separate thread so `next_message` can wake without
    /// a line. A blocking read has no deadline, so `sweep` would never time out
    /// an unanswered request.
    lines: Lines,
    child: Child,
    line_failed: bool,
}

impl HarnessSource for Source {
    fn next_message(&mut self) -> Option<ShimToCp> {
        loop {
            if let Some(msg) = self.session.take_outbound() {
                return Some(msg);
            }
            match self.lines.recv_timeout(SWEEP_INTERVAL) {
                Ok(line) => self.on_line(line),
                Err(RecvTimeoutError::Timeout) => self.session.sweep(Instant::now()),
                // The harness closed its stdout. Messages produced before that
                // were already returned by `take_outbound` above.
                Err(RecvTimeoutError::Disconnected) => return None,
            }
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

impl Source {
    fn on_line(&mut self, line: Line) {
        match line {
            Line::Complete(line) => self.session.on_line(&line),
            Line::HistoryOverflow(id) if self.session.retry_history(id) => {}
            Line::HistoryOverflow(_) => self.stop_line(false, child_group::LINE_LIMIT_DETAIL),
            Line::Failed {
                invalid_text,
                detail,
            } => self.stop_line(invalid_text, detail),
        }
    }
    fn stop_line(&mut self, invalid_text: bool, detail: &str) {
        if self.line_failed {
            return;
        }
        self.line_failed = true;
        self.session.terminal_line(invalid_text, detail);
        self.lines.terminate(&mut self.child);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.lines.terminate(&mut self.child);
    }
}

/// The `config.toml` the harness reads, located by the same rule the control
/// plane uses.
fn codex_config_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    tunel_cp::usage::codex_home_from(std::env::var_os("CODEX_HOME"), &home).join("config.toml")
}

fn spawn_app_server(args: &StartArgs, ollama: Option<&OllamaLaunch>) -> std::io::Result<Child> {
    let resident_bin = std::env::current_exe()?;
    let mut command = std::process::Command::new(&args.harness_bin);
    command
        .args(app_server_args(
            &resident_bin,
            args.mcp_enabled,
            ollama,
            &codex_config_path(),
        ))
        .current_dir(&args.dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let test_identity_opt_in = cfg!(debug_assertions)
        && std::env::var("TUNEL_TEST_FAKE_CODEX_IDENTITY").is_ok_and(|value| value == "1");
    if let Some(resident_key) =
        fake_codex_resident_key_for_test(&args.harness_bin, &args.model_id, test_identity_opt_in)
    {
        command.env("FAKE_CODEX_RESIDENT_KEY", resident_key);
    }
    command
        // Stderr is inherited, as for Claude: the app-server reports an
        // unauthenticated turn there rather than as a protocol error, and the
        // message belongs in the unit's journal.
        .process_group(0)
        .spawn()
}

fn fake_codex_resident_key_for_test(
    harness_bin: &str,
    model_id: &str,
    test_identity_opt_in: bool,
) -> Option<String> {
    let is_fake_codex = std::path::Path::new(harness_bin)
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        == Some("fake-codex-launcher.mjs");
    (test_identity_opt_in && is_fake_codex && !model_id.is_empty()).then(|| model_id.to_owned())
}

/// Starts a Codex resident: the process, the handshake, and the first prompt.
pub fn start(args: &StartArgs) -> Result<Started, StartFailure> {
    start_within(args, HANDSHAKE_DEADLINE, &tunel_cp::ollama::base_url())
}

/// The directory an Ollama session's Codex catalog is written to: writable by
/// the resident, and never the operator's `~/.codex`.
fn catalog_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// Runs `start` with the handshake deadline as a parameter, so a test can bound it.
fn start_within(
    args: &StartArgs,
    deadline: Duration,
    ollama_base: &str,
) -> Result<Started, StartFailure> {
    start_with_ollama(
        args,
        deadline,
        ollama_base,
        tunel_cp::ollama::catalog_url().as_deref(),
        tunel_cp::ollama::LIMITS,
        tunel_cp::ollama::OLLAMA_CATALOG_TIMEOUT,
        &catalog_dir(),
    )
}

/// Runs `start_within` with Ollama's endpoints, limits and deadlines as parameters.
fn start_with_ollama(
    args: &StartArgs,
    deadline: Duration,
    ollama_base: &str,
    ollama_catalog: Option<&str>,
    ollama_limits: tunel_cp::ollama::Limits,
    catalog_timeout: Duration,
    catalog_dir: &std::path::Path,
) -> Result<Started, StartFailure> {
    // No catch-all arm, so a second provider fails to compile until its
    // launch preparation is written here.
    let ollama = args.provider.map(|provider| match provider {
        proto::harness::Provider::Ollama => ask_ollama(
            ollama_base,
            ollama_catalog,
            ollama_limits,
            catalog_timeout,
            args.harness_model.as_deref(),
            catalog_dir,
            &args.model_id,
        ),
    });
    let mut child = match spawn_app_server(args, ollama.as_ref().map(|o| &o.launch)) {
        Ok(child) => child,
        Err(err) => {
            return Err(super::could_not_start(
                &args.model_id,
                &args.harness_bin,
                err,
            ))
        }
    };
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stdin = crate::harness::input::Input::new(stdin);
    let input_status = stdin.status();
    let session = Arc::new(Session::with_authority(
        Box::new(stdin),
        &args.model_id,
        args.authority_generation.clone(),
        args.authority_revision.clone(),
    ));
    // Installed here because this is the last place with the concrete
    // `Session`: `start` returns it as `dyn HarnessSink`, through which no
    // caller can reach `set_approvals`. Installed before the handshake, so a
    // request the server makes during it is shown to the operator rather than
    // refused. Without this line every approval request from a Codex resident
    // is answered with an error and no card reaches a phone.
    session.set_approvals(Arc::new(super::approvals::CodexApprovals::new()));
    let mut source = Source {
        session: Arc::clone(&session),
        lines: {
            let session = Arc::clone(&session);
            child_group::stdout_lines(stdout, child.id(), move |prefix| {
                session.history_prefix(prefix)
            })
            .with_input(input_status)
        },
        child,
        line_failed: false,
    };

    let offer = ollama.map(|o| o.offer);
    if let Err(reason) = handshake(&session, &mut source, args, deadline, offer) {
        return Err(failed_to_start(&mut source, &args.model_id, &reason));
    }

    // A Claude-style tool allowlist has no Codex counterpart: what a Codex
    // resident may do unasked is set by its sandbox and the operator's own
    // configuration. The allowlist is ignored without a record, because such
    // a record described the backend and gave the operator no action to take.

    if let Some(prompt) = &args.prompt {
        // The first prompt takes the same path as every later message.
        if let Err(error) = session.steer_or_start(prompt) {
            source.lines.terminate(&mut source.child);
            // The failing path has already traced the failure. The process
            // group is terminated so it does not outlive a failed launch.
            return Err(StartFailure {
                records: drain(&source),
                error,
            });
        }
    }

    Ok(Started {
        sink: session,
        source: Box::new(source),
    })
}

/// Sends `initialize`, `initialized` and the thread request, and waits for the
/// thread. Returns the reason when no thread was opened.
fn handshake(
    session: &Session,
    source: &mut Source,
    args: &StartArgs,
    deadline: Duration,
    offer: Option<Vec<String>>,
) -> Result<(), String> {
    let until = Instant::now() + deadline;
    session
        .request_within("initialize", initialize_params(true), deadline)
        .map_err(|err| format!("the initialize request could not be sent: {err}"))?;
    if !pump_until(session, source, until, |s| {
        s.with(|inner| inner.initialized)
    }) {
        return Err("the app-server did not answer `initialize`".into());
    }
    // Sent after the `initialize` reply, never before: the notification tells
    // the server the client has read that reply.
    session
        .with(|inner| inner.rpc.notify("initialized", Value::Null))
        .map_err(|err| format!("the initialized notification could not be sent: {err}"))?;

    // Requested here and deliberately not awaited. The reply only decides
    // whether the operator is offered models to switch to, and a server that
    // never answers must still be able to open its thread. The method `on_reply` reads
    // the reply whenever it arrives, and `sweep` times out an unanswered
    // `model/list` like any other request.
    //
    // A resident on another provider already has that provider's offer, and
    // `model/list` would return models it cannot run.
    match offer {
        Some(offer) => {
            session.with(|inner| inner.harness_models = Some(offer));
            session.publish_harness_model_state();
        }
        None => {
            let _ = session.request_within("model/list", json!({}), deadline);
        }
    }

    let (method, params) = thread_params(
        &args.dir,
        args.resume.as_deref(),
        args.harness_model.as_deref(),
    );
    session
        .request_within(method, params, deadline)
        .map_err(|err| format!("the {method} request could not be sent: {err}"))?;
    if !pump_until(session, source, until, Session::has_announced_session) {
        return Err(format!(
            "the app-server did not open a thread for `{method}`"
        ));
    }
    Ok(())
}

/// Reads app-server output until `done`, or until the deadline passes.
fn pump_until(
    session: &Session,
    source: &mut Source,
    until: Instant,
    done: impl Fn(&Session) -> bool,
) -> bool {
    while !done(session) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match source.lines.recv_timeout(left.min(SWEEP_INTERVAL)) {
            Ok(line) => source.on_line(line),
            Err(RecvTimeoutError::Timeout) => {}
            // The app-server exited during the handshake. No further line will
            // arrive, so waiting for the deadline would only delay the failure
            // record.
            Err(RecvTimeoutError::Disconnected) => return done(session),
        }
    }
    true
}

/// Builds the records for a handshake that never finished, ending with the
/// exit that ends the unit.
///
/// Messages the server sent earlier come first: an `error` or a
/// `configWarning` emitted before it stopped answering is usually the whole
/// explanation, and it is already queued when this runs.
fn failed_to_start(source: &mut Source, model_id: &str, reason: &str) -> StartFailure {
    // Terminated rather than left running: this process is about to exit, and
    // an orphaned app-server would keep the unit's cgroup alive.
    source.lines.terminate(&mut source.child);
    let mut records = drain(source);
    if !source.line_failed {
        records.push(ShimToCp::Trace {
            model_id: model_id.to_string(),
            record: json!({
                "type": "tunel",
                "subtype": "harness_handshake_timeout",
                "detail": reason,
            }),
        });
    }
    records.push(ShimToCp::Exited {
        model_id: model_id.to_string(),
        code: HANDSHAKE_FAILED_EXIT,
    });
    StartFailure {
        records,
        error: anyhow::anyhow!("the codex app-server never finished its handshake: {reason}"),
    }
}

fn drain(source: &Source) -> Vec<ShimToCp> {
    std::iter::from_fn(|| source.session.take_outbound()).collect()
}

#[cfg(test)]
mod tests;

/// Tests for a resident on Ollama: its app-server arguments and the models it
/// offers the operator.
#[cfg(test)]
mod ollama_tests;
