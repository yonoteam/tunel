//! The Codex conversation: handshake, thread, turns, and what a notification
//! means to a resident's trace.
//!
//! `rpc` below this file moves lines; this file is what those lines *mean*. It
//! owns four things and nothing else owns any of them:
//!
//! - **The handshake.** `initialize`, then the `initialized` notification, then
//!   a thread. A resident whose app-server never answers says so in its own
//!   trace rather than sitting on the activity map as `starting` with nothing
//!   anywhere explaining it.
//! - **What promotes a resident.** Only the thread reply's `thread.id`, which
//!   becomes `SessionStarted`. Measured: `configWarning` and
//!   `remoteControl/status/changed` arrive *before* the thread exists, so a
//!   session announced by the first thing the server said would name a thread
//!   nobody could resume.
//! - **What reaches the trace.** Finished items, the notifications that carry
//!   news, and — deliberately — anything this build has never heard of. A
//!   method nobody wrote a branch for produces a visible line; it never
//!   produces silence.
//! - **Where the operator's words go.** Into the running turn if there is one
//!   (`turn/steer`), into a new turn if there is not, and into a new turn
//!   anyway if the steer is refused. A message that silently went nowhere is
//!   the worst outcome available here, so every path ends in the words having
//!   been sent and the trace saying which path carried them.
//!
//! The part a person answers — an approval — is deliberately not here. It
//! arrives as a server request, and where those go is decided by an
//! [`Approvals`] handler installed beside this file.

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

/// The subcommand that makes `codex` speak this protocol at all.
const APP_SERVER: &str = "app-server";
const MAX_PENDING_RESIDENT_MESSAGES: usize = 128;

/// The config overrides that make a resident able to ask the operator a
/// question at all.
///
/// Two independent switches, and both are needed. The first attaches
/// `item/tool/requestUserInput` to a turn running in Default collaboration
/// mode; without it the tool is not in the model's tool list, so no instruction
/// can elicit it. The second is the table that lets the tool exist at all — it
/// is a table and not a boolean, and a bare `= true` is refused at
/// `thread/start` before any turn.
///
/// **Passed as `-c` overrides rather than written to a config file**, so the
/// operator's own `~/.codex/config.toml` is never touched and a resident's
/// settings cannot outlive it.
///
/// **`-c features.<name>` and not `--enable <name>`**, though the CLI documents
/// them as equivalent. They differ in exactly one way that matters here:
/// `--enable` rejects an unknown feature name at spawn, and
/// `default_mode_request_user_input` is an under-development flag that may be
/// renamed or retired by a later `codex`. Using `--enable` would make every
/// Codex resident fail to start on that day, taking chat, stop and browse down
/// with the question tool. A `-c` override of a key the binary does not know is
/// accepted in silence, so the same day costs a switched-off question tool and
/// nothing else.
///
/// **Whether the first flag does what its name says is unverified here.**
/// Nothing in this file measures it, and no test can: it is a claim about a
/// live server's conduct on a paid turn.
const TOOL_OVERRIDES: [&str; 4] = [
    "-c",
    "features.default_mode_request_user_input=true",
    "-c",
    "tools.experimental_request_user_input.enabled=true",
];

/// The config override that keeps Codex from announcing, at the start of every
/// session, that under-development features are switched on.
///
/// The warning exists because tunel itself switches on the question feature
/// above, so it tells the operator about a choice this file made and they
/// cannot act on. Kept beside [`TOOL_OVERRIDES`] rather than inside it: the
/// compatibility probes read that array and pin what it holds, and this is a
/// different reason to pass a flag.
const WARNING_OVERRIDES: [&str; 2] = ["-c", "suppress_unstable_features_warning=true"];

/// Everything after the binary, in order.
///
/// Split out from the spawn so it can be asserted on. That matters more than it
/// looks: an unrecognised `-c` dotted path is accepted in silence, so a typo in
/// one of these strings switches the tool off and reports nothing, at spawn or
/// afterwards. A test that checks the subcommand is present would not see it.
/// Pinning the exact strings is the only thing that does.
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
    // Last, so nothing above can be read as overriding them. The model itself
    // is not here: it travels in the thread params like any other choice.
    if let Some(ollama) = ollama {
        args.extend(["-c".into(), "model_provider=ollama".into()]);
        // A TOML string, never a bare value: `-c` parses what follows `=` as
        // TOML, and a path is not a bare TOML value.
        if let Some(catalog) = &ollama.catalog {
            let path = toml::Value::String(catalog.to_string_lossy().into_owned());
            args.extend(["-c".into(), format!("model_catalog_json={path}")]);
        }
        // Codex does not know the window Ollama serves a model with, and
        // without it the context ring measures against the wrong figure. No
        // window read means no override, and Codex's own figure stands.
        if let Some(window) = ollama.window {
            args.extend(["-c".into(), format!("model_context_window={window}")]);
        }
        // Measured: a turn on a local model sent 48,632 tokens and was
        // refused at a 32,768 window; with hooks, plugins, apps and the
        // configured MCP servers off it sent 12,629. Tunel's own server stays.
        // A config that cannot be read still gets the lean start, because a
        // refused start takes the session down.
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

/// Every delta this build asks the server not to send.
///
/// The operator chose finished items: the trace store keeps records verbatim
/// and the shim's spool was sized for harness-sized records, not one per token.
/// Opting out is a request the server may ignore — a param name it has never
/// had is accepted in silence, measured — so this list is not evidence that
/// nothing streams; what it is, is the only place that decides.
///
/// `turn/started` and `turn/completed` are deliberately absent. They are the
/// only source of the active turn id, and `turn/steer` requires it.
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

/// The item kinds worth a record while they are still running.
///
/// The rest are traced when they finish and not before: a half-written message
/// in the transcript reads as something the model said and then unsaid. These
/// two are the exception because they are the slow ones — a build with nothing
/// in the trace until it ends is a session that looks stopped for minutes at a
/// time.
///
/// A command therefore produces **two** records and draws as two rows, which
/// is the shape a Claude tool call already has: a row for the call and a row
/// for its result.
///
/// `reasoning` is here for a different reason: its start is the only record
/// that says the model is thinking *while* it thinks. The item is empty on
/// every model measured, so the phone reads it as a signal (turning gears)
/// rather than as words, and the finished item that follows draws nothing new.
pub(super) const TRACED_WHILE_RUNNING: [&str; 3] = ["commandExecution", "fileChange", "reasoning"];

/// Notifications this side reads and does not keep.
///
/// Bookkeeping: the turn pair carries the active turn id (each has an arm of
/// its own, above where this is checked, so neither ever reaches this list in
/// practice) and `thread/status/changed` is a counter that would bury the
/// transcript. Everything not named here and not an item is traced, including
/// methods this build has never heard of.
///
/// **`thread/tokenUsage/updated` is deliberately absent.** It used to be read
/// and discarded here; it now has an arm of its own that projects it into a
/// reading the control plane keeps, because how full the context is is not
/// bookkeeping — it is the one thing a gauge on the phone needs.
const BOOKKEEPING: [&str; 1] = ["thread/status/changed"];

/// The auto-approval review pair, which is bookkeeping about a decision the
/// server made without anybody being asked. Matched by prefix because it is a
/// family rather than a method.
pub(super) const BOOKKEEPING_PREFIX: &str = "item/autoApprovalReview/";

/// How long the whole handshake may take before the resident says so and dies.
///
/// It covers a local process answering two requests, one of which touches
/// sqlite and git. A minute is far more than that has ever needed; what it is
/// really for is the other case, where the server answers nothing at all — a
/// malformed line draws no reply from this server, measured, so nothing in the
/// protocol will ever end that wait.
/// App-server versions whose sub-agent records were measured: 0.162.1
/// (17 October 2026) and 0.163.0, whose
/// contract came back unchanged and whose captures replay green. Any other
/// version is admitted; the owner's conversation says once that it is
/// unmeasured.
const MEASURED_VERSIONS: [&str; 2] = ["0.162.1", "0.163.0"];

const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(60);

/// One page of a resumed thread's snapshot.
///
/// The app-server gives `thread/resume` two cursors that anchor the history at
/// the instant of the resume. Pages are then local file/sqlite reads, so the
/// handshake-sized deadline is generous without letting a malformed request
/// leave the control plane's held-period debt open forever.
const HISTORY_PAGE_DEADLINE: Duration = Duration::from_secs(60);
const HISTORY_PAGE_LIMIT: u64 = 4;

/// The deadline on anything that carries the operator's words into a turn.
///
/// **Deliberately far longer than `rpc`'s default.** It is not established
/// whether `turn/start` replies when the turn is accepted or when it finishes;
/// the second is a real possibility and was never measured. If the reply comes
/// at completion, a one-minute deadline writes a timeout record into the trace
/// for every turn longer than a minute — which is most of the ones worth
/// watching — and that record would be a lie about work that is proceeding
/// normally. The cost of being generous is the opposite and much smaller: a
/// `turn/start` whose reply is genuinely lost goes unaccounted for hours. That
/// silence is covered from another direction anyway, because a turn that is
/// running says so in `turn/started` and every item it produces, and the
/// control plane ages a resident by when it last spoke.
/// How many of this shim's own message ids are remembered at once. The echo
/// of a message arrives inside its own turn, so only the recent ones can still
/// be needed; the cap keeps a long-lived resident from growing one entry per
/// message it was ever sent.
const MAX_REMEMBERED_CLIENT_IDS: usize = 64;

/// A value distinct within this process, which is all a `clientUserMessageId`
/// has to be: it is matched only against ids this same shim minted, never
/// against anything the server or another resident chose.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

const TURN_DEADLINE: Duration = Duration::from_secs(6 * 60 * 60);

/// How often the source wakes with nothing to read, to sweep requests whose
/// deadline has passed. Short enough that a timeout is reported while somebody
/// is still watching; long enough that an idle resident is not a busy loop.
const SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// The exit reported for a resident whose app-server never finished the
/// handshake.
///
/// `EX_UNAVAILABLE` from `sysexits`: the service could not be reached. It is
/// not 127 — that is the shell's "cannot be executed", and this binary
/// executed perfectly well; saying otherwise would send whoever reads it
/// looking for a missing binary that is right there.
const HANDSHAKE_FAILED_EXIT: i32 = 69;

/// The `initialize` params this client sends.
///
/// `experimentalApi` and `requestAttestation` are required fields on
/// `InitializeCapabilities` in the installed build. Experimental metadata is
/// required for ancestor-filtered thread/list; attestation stays false because
/// it is a request kind this client could not answer. Declaring a capability
/// this side cannot honour is how a server comes to ask something that then
/// blocks a turn forever.
fn initialize_params(native_metadata: bool) -> Value {
    json!({
        "clientInfo": {
            "name": "tunel",
            // Required and nullable in the installed build's own types. A
            // missing required field is refused loudly; a null one is what the
            // type asks for.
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

/// The params that open a thread, or rejoin one.
///
/// **`sandbox` and `approvalPolicy` are deliberately absent, so the harness
/// resolves both from the operator's own configuration** — `~/.codex/config.toml`
/// and its per-project `trust_level` — exactly as it does when they run `codex`
/// at their desk in the same directory. Sending either here is an override: a
/// param on `thread/start` beats the config file, so a resident launched from
/// the phone used to be confined more tightly than the same repository is at
/// the keyboard, with nothing on either surface saying so.
///
/// What that resolves to is a property of the machine, not of this code. The
/// measurement of 31 August 2026
/// records the configuration that existed then, not a permanent meaning of
/// `trust_level = "trusted"`; read the live config before making a current
/// claim.
///
/// Sandbox access and approval prompting are independent. `never`, or a
/// disabled category in a granular approval policy, means Codex rejects that
/// category without emitting a request the approval broker can turn into a
/// phone card. The failure may still appear in the ordinary trace, but there
/// is no Approve action. `on-request`, or an enabled granular category, lets
/// the corresponding request reach `approvals.rs`. The config file remains the
/// one place where every Codex client reads both choices.
///
/// The confinement a resident still has regardless is the unit's, not the
/// harness's: `ProtectHome=read-only` with an explicit `ReadWritePaths`, and
/// the control sockets held inaccessible — see `launcher::systemd_run_argv`.
///
/// **`model` is named here and `sandbox` is not, and that is not
/// inconsistent.** The model is a choice the operator made in this app, about
/// this session, and stored so a relaunch keeps it; the sandbox is a choice
/// they made in `~/.codex/config.toml` and never made here. Sending the first
/// honours a decision, sending the second would overrule one. `None` is not a
/// default to fill in: it is nobody having chosen, and the harness then reads
/// its own configuration.
fn thread_params(
    dir: &std::path::Path,
    resume: Option<&str>,
    harness_model: Option<&str>,
) -> (&'static str, Value) {
    let mut params = json!({
        "cwd": dir.display().to_string(),
    });
    // Both methods take the same optional `model`, so a choice made once is
    // re-applied on every pick-up as well as on a first launch — which is what
    // makes a switch survive a stop without a `/model` line appearing in the
    // transcript the operator reads.
    if let Some(model) = harness_model {
        params["model"] = json!(model);
    }
    match resume {
        Some(thread_id) => {
            params["threadId"] = json!(thread_id);
            // Paginated threads no longer hydrate `thread.turns` on a resume.
            // More importantly, the reply supplies snapshot cursors: paging
            // from those cannot absorb a turn that starts after the resident
            // has already resumed and is also arriving on the live stream.
            params["excludeTurns"] = json!(true);
            ("thread/resume", params)
        }
        None => ("thread/start", params),
    }
}

/// One piece of user input, in the shape `UserInput` takes.
///
/// `text_elements` is a required field of the text variant rather than an
/// optional one, and it is empty because nothing here spans or annotates what
/// the operator typed.
fn text_input(text: &str) -> Value {
    json!({ "type": "text", "text": text, "text_elements": [] })
}

/// What `thread/tokenUsage/updated` says about how full the harness's context
/// is, projected into the shape the control plane reads.
///
/// `None` when there is nothing worth reporting: `last.totalTokens` is what
/// the turn just gone actually used, and without it there is no reading to
/// send at all. A null (or absent) `modelContextWindow` is a different case —
/// the harness is saying what it used and declining to say how large its
/// window is — so that case still returns `Some`, with `window` and `pct`
/// both absent. Sending nothing there would be simpler and wrong: the control
/// plane could not tell "reported without a window" from "never reported",
/// and the phone says a different sentence for each.
///
/// **`used` reads `last`, never `total`.** `total` is cumulative across the
/// whole thread and passes any window long before the window is actually
/// full; a gauge built on it would read a healthy session as overflowing.
///
/// `threshold_pct` is always `None`: this harness reports how full its
/// context is and not what it does about it, and inventing a figure here
/// would put a sentence on the operator's screen nobody measured.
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

/// When a resumed turn happened, in milliseconds since the epoch.
///
/// **This harness counts in seconds and the control plane counts in
/// milliseconds**, and nothing else on either side of the socket converts
/// between them: a resumed turn's time is read here and nowhere else. Without
/// the multiplication every item a keyboard period carries is filed in January
/// 1970 — above the whole of the operator's transcript, which is the one place
/// a wrong time is impossible to miss and impossible to correct after the fact.
///
/// **Three sources, in this order, because the first two can both be absent.**
/// `completedAt` is what the turn actually finished at. It is null on a turn
/// whose harness never got to write its ending — which is the shape the
/// tunnel's own stop leaves, since a stop is a SIGKILL — so `startedAt` stands
/// in, and it is the same turn either way. When neither is there the previous
/// turn's time stands in: turns arrive in order, so it is the latest moment
/// this turn is known not to precede, and it keeps an item with no time of its
/// own from sorting above the conversation it belongs after.
///
/// A first turn with neither time falls to `previous`'s seed of zero. It is the
/// only value that claims nothing, and the cost is bounded: the item sorts to
/// the top of the period, or is filtered by whatever bound the import is under.
/// Inventing a time — the clock now, say — would be worse than a wrong sort,
/// because the cursor is written from these times and a time in the future
/// would silently exclude every genuine item that came after it.
fn turn_at(turn: &Value, previous: u64) -> u64 {
    match turn["completedAt"]
        .as_u64()
        .or_else(|| turn["startedAt"].as_u64())
    {
        Some(seconds) => seconds.saturating_mul(1_000),
        None => previous,
    }
}

/// The id of one of *our* requests as it comes back.
///
/// `RequestId` is `string | number` on this protocol. The transport normalises
/// this too, privately; the same rule is applied here because the two have to
/// agree — an id that resolves an outstanding request in one and not the other
/// loses whatever this side was holding against it.
fn our_id(id: &Value) -> Option<u64> {
    match id {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Whether something was dealt with, or falls to the session's own rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handled {
    Yes,
    No,
}

/// The part of the conversation a person answers.
///
/// A server request is a question the server is *blocked* on, and what becomes
/// of it — a card on a phone, a refusal, an answer — is a separate concern
/// from the conversation this file holds. Anything this handler does not take
/// is refused by the session with an error naming its id, so a turn is never
/// left waiting on a question nobody will ever answer.
pub trait Approvals: Send + Sync {
    /// Take a request the server is blocked on, or leave it to be refused.
    fn on_server_request(
        &self,
        session: &Session,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Handled;

    /// Take a notification before the trace rule sees it. The withdrawal of a
    /// request that was put to the operator arrives this way.
    fn on_notification(&self, _session: &Session, _method: &str, _params: &Value) -> Handled {
        Handled::No
    }

    /// Carry the operator's answer back to the server.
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

/// Everything about the conversation that two threads both touch.
struct Inner {
    pre_thread: VecDeque<(String, Value, bool)>,
    pre_thread_bytes: usize,
    pre_thread_rejected: usize,
    /// The harness's sub-agents, keyed from its own announcements.
    children: super::children::Children,
    model_id: String,
    rpc: Rpc<Box<dyn Write + Send>>,
    /// The thread this resident is, once the server has said so. `None` until
    /// then, and nothing may be sent into a turn without it.
    thread: Option<String>,
    /// The history snapshot a pick-up is paging backwards from the two
    /// cursors returned by `thread/resume`. Nothing is emitted until both
    /// collections are complete, so the control plane receives the same
    /// chronological, all-or-ended period it received before pagination.
    history: Option<HistoryHydration>,
    /// The turn a steer would name, and who it belongs to. Set by
    /// `turn/started`, cleared by `turn/completed`.
    ///
    /// **The owner set here is a default, not a fact.** `turn/started` cannot
    /// tell an operator's turn from a compaction's — see [`TurnOwner`] — so
    /// every fresh turn starts out `Operator` and is corrected to `Compaction`
    /// only once that turn's own `contextCompaction` item is seen
    /// (`note_if_compaction_item`). Steering reads this field, so the window
    /// between a compaction's `turn/started` and its own first item is the one
    /// place a steer could still reach it; nothing here has measured that
    /// window's width.
    active_turn: Option<(String, TurnOwner)>,
    /// The nonce of a `compact` this side has sent and not yet resolved, if
    /// any. Set when the request is sent, read (and cleared) wherever the
    /// answer is finally known: that turn's own `turn/completed`, an `error`
    /// notification inside it, or the request being refused outright. Left
    /// alone by `note_if_compaction_item` — identifying *which* turn is the
    /// compaction is not the same as knowing how it came out, and only one
    /// compaction can be outstanding at a time (`compact` refuses a second one
    /// with `busy` while a turn is active), so this stays valid across that
    /// identification rather than being consumed by it.
    compact_nonce: Option<String>,
    /// Turn ids confirmed, by their own `contextCompaction` item, to be a
    /// compaction rather than something the operator asked for.
    ///
    /// Consulted, and the entry removed, when that turn's `turn/completed`
    /// arrives, to decide whether to report it as an ordinary
    /// [`ShimToCp::TurnCompleted`] at all — never, regardless of whether
    /// `compact_nonce` still names it: an outcome may already have gone out
    /// through the `error` path, and a compaction this side never asked for
    /// (unmeasured whether this harness ever raises one on its own) has no
    /// nonce to answer with either way, but is not a completed turn as far as
    /// the pick-up bound is concerned.
    compacting: BTreeSet<String>,
    /// The model this harness has last said it is running, in its own
    /// vocabulary and unmapped.
    ///
    /// **Not `model_id`, which is this resident.** Set from the `thread/start`
    /// or `thread/resume` reply, which names it and which this file used to
    /// read only for its thread id, and again when a `turn/start` carrying a
    /// different model is accepted. `None` is the harness not having said,
    /// which is a different fact from any value and is left as one.
    harness_model: Option<String>,
    /// The models this harness offers, as `model/list` answered.
    ///
    /// `None` until that request is answered, and it stays `None` when the
    /// answer cannot be read — deliberately, because an empty list is the
    /// control plane's "no list reported" and refusing every switch is the
    /// right answer while nothing is known about what this harness accepts.
    harness_models: Option<Vec<String>>,
    /// A model the operator has chosen and no accepted turn has carried yet.
    ///
    /// Held rather than delivered: there is nothing to deliver, since the model
    /// is a parameter of a `turn/start` this side has not made. Cleared when a
    /// `turn/start` carrying it is accepted, and not before — a request the
    /// server refuses never ran, so the choice is still owed a turn.
    chosen_harness_model: Option<String>,
    /// The model each outstanding `turn/start` carries, by the id its reply
    /// will quote. Kept only until that reply, and only so an accepted turn can
    /// be told from a refused one: this harness says nothing at all after a
    /// switch, so the turn it accepted under the parameter is the whole of the
    /// evidence available.
    turn_harness_model: BTreeMap<u64, String>,
    initialized: bool,
    /// What the control plane has not been handed yet. A line of app-server
    /// output may produce no messages or several, so this is a queue and not a
    /// slot.
    outbound: VecDeque<ShimToCp>,
    /// The words each outstanding steer is carrying, and the turn it named.
    /// Kept only until the reply, and only so a refused steer can be resent as
    /// a turn of its own rather than losing what the operator typed.
    steered: BTreeMap<u64, (String, String)>,
    /// Exact coordinator message ids awaiting their own turn RPC outcome.
    resident_messages: BTreeMap<u64, (String, String)>,
    /// The id of the most recent request, for the tests that answer one.
    last_id: Option<u64>,
    /// The `clientUserMessageId`s this shim minted for words the operator
    /// typed.
    ///
    /// The server echoes every user message back as a `userMessage` item, so
    /// without this the operator sees their own message twice: once from the
    /// control plane's own account of what they sent, and once from the
    /// harness repeating it. Matching on the id rather than on the text is
    /// what makes the suppression exact — two identical messages a minute
    /// apart are two messages, and a `userMessage` the harness invents for
    /// itself carries no id of ours and is traced like anything else.
    ours: BTreeSet<String>,
}

/// A resume-time snapshot, collected newest-first because the app-server's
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

/// Whose turn `active_turn` names.
///
/// Matched exhaustively everywhere it appears, with no catch-all, the same
/// discipline the control plane's own lifecycle states are held to: a third
/// kind could not be added without every match failing to compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOwner {
    /// A turn the operator's own words started, by `turn/start` or
    /// `turn/steer`. What every fresh `turn/started` is given until proven
    /// otherwise — see the doc comment on `Inner::active_turn`.
    Operator,
    /// A turn `thread/compact/start` caused, confirmed by that turn's own
    /// `contextCompaction` item and never guessed from notification order:
    /// an operator's own turn can start between the request and the
    /// compaction's own `turn/started`, and "the next turn to start is mine"
    /// would mis-attribute whichever of the two turned up first.
    Compaction,
}

/// A conversation with one `codex app-server`.
///
/// Held behind an `Arc` and shared: the link's reader threads deliver into it
/// while the main loop reads out of it, which is why every method takes
/// `&self` and the state is behind one mutex. The mutex is never held across a
/// call into the [`Approvals`] handler, which calls back in.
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

    /// Install the handler for the part a person answers. Once: a second
    /// handler would mean two answers to one blocked question.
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

    /// Read by this file's tests, which is where the turn a steer would name
    /// is checked against the notifications that set it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn active_turn_id(&self) -> Option<String> {
        self.with(|inner| inner.active_turn.as_ref().map(|(id, _)| id.clone()))
    }

    /// Who this file currently believes a given turn belongs to, if it is the
    /// one turn being tracked. Read by this file's tests, which is where an
    /// attribution is checked against the notifications that set or correct
    /// it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn turn_owner(&self, turn_id: &str) -> Option<TurnOwner> {
        self.with(|inner| match &inner.active_turn {
            Some((id, owner)) if id == turn_id => Some(*owner),
            _ => None,
        })
    }

    /// Whether this resident has a thread the control plane has been told
    /// about. Nothing else promotes it.
    pub fn has_announced_session(&self) -> bool {
        self.with(|inner| inner.thread.is_some())
    }

    /// Send a request with a deadline of its own, and report the id its reply
    /// will carry.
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
            // The trace rather than a log line: this is the operator's only
            // account of a message that did not reach their model.
            self.trace(json!({
                "type": "tunel",
                "subtype": "harness_request_not_sent",
                "method": method,
                "error": err.to_string(),
            }));
        }
        sent
    }

    /// Answer a request the server made of us.
    pub fn reply(&self, id: &Value, result: Value) -> anyhow::Result<()> {
        self.with(|inner| inner.rpc.reply(id, result))
    }

    /// Refuse a request the server made of us, in the shape it expects.
    pub fn reply_error(&self, id: &Value, code: i64, message: &str) -> anyhow::Result<()> {
        self.with(|inner| inner.rpc.reply_error(id, code, message))
    }

    /// Put one record in this resident's trace.
    pub fn trace(&self, record: Value) {
        self.with(|inner| {
            let model_id = inner.model_id.clone();
            inner
                .outbound
                .push_back(ShimToCp::Trace { model_id, record });
        });
    }

    /// Hand the control plane something that is not a trace record.
    pub fn emit(&self, msg: ShimToCp) {
        self.with(|inner| inner.outbound.push_back(msg));
    }

    /// The next thing the control plane should hear, if there is one.
    pub fn take_outbound(&self) -> Option<ShimToCp> {
        self.with(|inner| inner.outbound.pop_front())
    }

    /// The operator's words, into the turn that is running or into a new one.
    ///
    /// Both branches are the same promise: what was typed reaches the model.
    /// Which one carried it is a property of timing the operator cannot see
    /// and did not choose.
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
            // Not reachable once the handshake has finished, and traced rather
            // than dropped because the alternative is words that went nowhere
            // with nothing anywhere saying so.
            self.trace(json!({
                "type": "tunel",
                "subtype": "message_undeliverable",
                "detail": "this resident has no thread yet, so there was nowhere to send what was typed",
            }));
            anyhow::bail!("the codex resident has no thread yet");
        };
        match turn {
            // Never steer into a compaction: it is a summarization request,
            // not the operator's conversation, and injecting a sentence into
            // one is behaviour nobody has measured and nobody wants. A new
            // turn is started instead, the same fallback a refused steer
            // already uses below.
            Some((_, TurnOwner::Compaction)) => self
                .start_turn_with_message(&thread, text, resident_message)
                .map(|_| ()),
            Some((expected, TurnOwner::Operator)) => {
                // `expectedTurnId` is a required precondition on
                // `TurnSteerParams` in the installed build and the request
                // fails when it does not match the active turn. That a steer
                // lands on a running turn at all was an assumption when this
                // was written and has since been measured: the steered words
                // arrive as a `userMessage` item inside the running turn and
                // the turn answers them. The fallback below is kept for the
                // turn that ends between the operator typing and the steer
                // arriving, which is a race no measurement removes.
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
        // `model` on `turn/start` is documented by the installed build as an
        // override for this turn and every turn after it, so one accepted turn
        // is the whole of the switch. This is the only door a chosen model goes
        // through in a running resident — a mid-turn message leaves by
        // `turn/steer`, whose params carry no model at all, so the turn that
        // applies a switch can be later than the next thing the operator says.
        if let Some(model) = &chosen {
            params["model"] = json!(model);
        }
        let sent =
            self.request_within_tagged("turn/start", params, TURN_DEADLINE, resident_message);
        if let (Ok(id), Some(model)) = (&sent, chosen) {
            // Noted against the request rather than taken out of
            // `chosen_harness_model`, because nothing is spent until the server
            // accepts it: a refused `turn/start` leaves the choice where it was
            // and the next turn carries it again, rather than the operator's tap
            // being lost to a request that never ran.
            self.with(|inner| inner.turn_harness_model.insert(*id, model));
        }
        sent
    }

    /// A fresh id for words the operator typed, remembered so the server's
    /// echo of them can be told from anything else and left untraced.
    fn mint_client_id(&self) -> String {
        let id = format!("tunel-{}", uuid_like());
        self.with(|inner| {
            // Bounded: a resident that ran for a very long time would
            // otherwise accumulate one entry per message it was ever sent.
            // The echo arrives within its own turn, so only the recent ones
            // can still be needed.
            if inner.ours.len() >= MAX_REMEMBERED_CLIENT_IDS {
                if let Some(oldest) = inner.ours.iter().next().cloned() {
                    inner.ours.remove(&oldest);
                }
            }
            inner.ours.insert(id.clone());
        });
        id
    }

    /// Whether this item is the server repeating words the operator typed,
    /// which the control plane has already written to the trace itself.
    fn is_our_own_echo(&self, item: &Value) -> bool {
        if item["type"].as_str() != Some("userMessage") {
            return false;
        }
        let Some(client_id) = item["clientId"].as_str() else {
            // A user message with no id of ours is not ours: the harness
            // injects these for itself, and one that vanished from the
            // transcript would be a hole that reads exactly like nothing
            // having happened.
            return false;
        };
        self.with(|inner| inner.ours.contains(client_id))
    }

    /// The one positive signal that a turn is a compaction: an item of type
    /// `contextCompaction` inside it. Called from both `item/started` and
    /// `item/completed` — whichever this build emits first for the item is
    /// enough, and calling it from both is harmless, since a turn already
    /// recorded in `compacting` is left alone.
    ///
    /// Never inferred from a missing field or from "the next turn to start is
    /// mine": both race an operator's own turn that can start between the
    /// `compact` request and the compaction's own `turn/started`. This is the
    /// only place that turns a guess into a fact.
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

    /// Tell the control plane which model this resident is running and which
    /// ones it can be asked for.
    ///
    /// **Sent again whenever either half is learned, rather than once when both
    /// are.** The thread reply and the `model/list` reply are two requests with
    /// no ordering between them, and holding the first until the second arrived
    /// would lose the model outright whenever `model/list` is the one that goes
    /// unanswered — which is what a `codex` build without that method looks
    /// like. An empty `available` is exactly the control plane's "no list
    /// reported", so an unread list refuses every switch rather than offering
    /// an empty sheet.
    fn publish_harness_model_state(&self) {
        let msg = self.with(|inner| ShimToCp::HarnessModelState {
            model_id: inner.model_id.clone(),
            harness_model: inner.harness_model.clone(),
            available: inner.harness_models.clone().unwrap_or_default(),
        });
        self.emit(msg);
    }

    /// The models this harness offers, taken from its own answer rather than
    /// from a list written down here, read by the same function the launch
    /// wheel reads Codex's offer with (`launch_models::codex::parse_model_list`,
    /// which says which rows are left out and why `id` is what travels).
    ///
    /// A reply this side cannot read leaves the list *unreported* rather than
    /// reported-and-empty, so the operator is told this session has not said
    /// what it offers instead of being shown an empty sheet.
    fn note_model_list(&self, result: &Value) {
        // The parser takes the whole reply line; this side holds its result.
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

    /// Run a different model from the next turn this side starts.
    ///
    /// **Taken while a turn is running, deliberately, and unlike the Claude
    /// shim which refuses.** Nothing is delivered into the harness here: the
    /// model is a parameter of a `turn/start` that has not been made, so there
    /// is no mid-turn arrival whose semantics are unmeasured and nothing for a
    /// `busy` to protect. Refusing would refuse an operation whose whole
    /// meaning is that it takes effect later.
    ///
    /// **A message typed mid-turn leaves as `turn/steer`, and `turn/steer`
    /// carries no model**, so the next `turn/start` can be later than the next
    /// message — as late as whatever the operator says after the running turn
    /// ends. Nothing on this side bounds that wait, which is why the phone
    /// draws it as a state the session is in rather than as an answer about to
    /// arrive.
    ///
    /// The ack says the switch was accepted for a switch that has only been
    /// stored, and that is the claim the word is for: the choice is held and
    /// every fresh turn from here on carries it. What it is not is a claim that
    /// the harness is running it — that is a separate message, emitted when a
    /// `turn/start` carrying this model is accepted.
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

    /// Ask the harness to summarise its conversation and carry on from the
    /// summary, or say why not.
    ///
    /// `Some` is an answer already known without asking the server: a turn is
    /// running, there is no thread yet, or the request itself could not be
    /// sent. `None` means `thread/compact/start` was sent and accepted — the
    /// answer is not yet known, and arrives later from that turn's own
    /// `turn/completed`, from an `error` notification inside it
    /// (`on_notification`), or from the request being refused outright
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

    /// Requests whose deadline has passed, each accounted for once.
    pub fn sweep(&self, now: Instant) {
        for (id, pending) in self.with(|inner| inner.rpc.expired(now)) {
            self.with(|inner| inner.steered.remove(&id));
            self.with(|inner| inner.resident_messages.remove(&id));
            // A `turn/start` nobody answered confirms nothing, and the note
            // kept against it would otherwise outlive every reply that could
            // read it. The choice itself stays put, so the next turn carries it.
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

    /// One line of app-server stdout.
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
            // The only evidence that the protocol moved. A marker without the
            // text would be a silence with a timestamp.
            Incoming::Unreadable { raw } => self.trace(json!({
                "type": "tunel",
                "subtype": "harness_line_unreadable",
                "raw": raw,
            })),
        }
    }

    fn on_reply(&self, id: &Value, result: Value) {
        let Some(pending) = self.with(|inner| inner.rpc.resolve(id)) else {
            // Nothing was waiting on it: a reply that arrived after its
            // deadline was swept, or one to a request this client never sent.
            // News either way, and cheap — the sweep above is the only thing
            // that makes it possible at all.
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
            // A resume is the only reply that begins history hydration. A
            // fresh thread has no period a keyboard held and owes the control
            // plane no end to one, so the two are deliberately not one arm.
            "thread/resume" => {
                self.on_thread(&pending.method, &result);
                self.begin_history(&result);
            }
            "thread/turns/list" => self.on_turns_page(&result),
            "thread/items/list" => self.on_items_page(&result),
            "turn/steer" => {
                // It landed, so the words are in the running turn and there is
                // nothing left to resend.
                if let Some(key) = our_id(id) {
                    self.with(|inner| inner.steered.remove(&key));
                }
            }
            // A turn the server accepted under a model this side named is the
            // only confirmation of a switch this harness offers: it names its
            // model in the `thread/start` reply and says nothing whatever after
            // one, so there is no notification to wait for. What is reported
            // here is therefore a claim about the harness — it took a turn
            // under that parameter — and never a claim that the operator's tap
            // worked, which nothing on this side could support.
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

    /// The one thing that promotes a resident: a thread it can be resumed by.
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
            // The one place this harness volunteers its model. It was received
            // and discarded until the operator was given something to change it
            // with; a reply that does not name one leaves the last known value
            // alone, because "the reply did not say" is not "there is none".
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
            // A picked-up owner may have children from before; the server
            // lists them, each with its own parent.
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

    /// Everything a resumed thread says was done while this tunnel was not
    /// watching, handed to the control plane one item at a time.
    ///
    /// **This side forwards and decides nothing.** Whether an item is new is a
    /// question about a cursor that lives in the registry, which is the control
    /// plane's and durable; this process is restarted by every deploy and has
    /// no state to be sure with. It does not mint the record that says the
    /// tunnel did not witness this, either — that word is written in one place,
    /// and a shim that wrote it could claim it for something the tunnel *did*
    /// witness. So a whole thread's history crosses the socket on every pick-up
    /// and is discarded on the far side if the cursor already covers it.
    ///
    /// **The end is emitted on every path out of here, including the one where
    /// the reply could not be read.** A pick-up records a debt that this
    /// message and nothing else discharges, and it is also what releases the
    /// mark announcing the pick-up — so a path that returned without it would
    /// leave the session's own trace saying nothing, the debt outstanding, and
    /// the mark held behind a period that will never end.
    ///
    /// **A thread with nothing in it is not a failure.** An empty `turns` is a
    /// session nobody touched at a keyboard, and a note there would be noise
    /// standing where an absence of news belongs. The note is for a reply that
    /// is structurally wrong — no readable `turns` at all — which is a
    /// different claim: not "nothing happened" but "we could not tell".
    fn forward_legacy_held_period(&self, result: &Value) {
        let model_id = self.model_id();
        match result["thread"]["turns"].as_array() {
            Some(turns) => {
                // Seeded at zero and carried across turns: see `turn_at`.
                let mut previous_at = 0;
                for (nth, turn) in turns.iter().enumerate() {
                    let at = turn_at(turn, previous_at);
                    previous_at = at;
                    // A turn with no id of its own is stood in for by its
                    // position, the same way the control plane stands in for an
                    // item with no id. The identity has to be the string the
                    // *next* resume produces for the same turn or the cursor
                    // matches nothing, and a position is that as long as the
                    // thread's history does not change under it — which is a
                    // weaker guarantee than a minted id and a better one than
                    // dropping the turn's items in silence.
                    let turn_id = match turn["id"].as_str() {
                        Some(id) => id.to_string(),
                        None => format!("#{nth}"),
                    };
                    // Absent or unreadable rather than empty is treated as
                    // empty deliberately: a turn is measured to come back with
                    // `items: []` when its items were not loaded, and that is
                    // this harness saying it has none to give, not a reply this
                    // side failed to read.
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

    /// Begin reading the immutable history boundary returned by a resume.
    ///
    /// The backwards cursors are load-bearing: listing from the head would let
    /// a turn that begins after the resume enter both this import and the live
    /// notification stream. Each cursor instead names the last row that
    /// existed when `thread/resume` answered.
    fn begin_history(&self, result: &Value) {
        if result["thread"]["historyMode"].as_str() != Some("paginated") {
            // Compatibility for the measured legacy shape. `excludeTurns` is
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

    /// Exact measured 0.163.0 serializer prefix, deliberately not a permissive
    /// JSON recognizer. Reordered/unknown envelopes get the ordinary terminal
    /// limit. The id's comma prevents matching 1 against request 10.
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
        // Taking the hydration debt makes a later timeout/EOF unable to emit
        // a second completion. No buffered partial history escapes.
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
        // Both endpoints were read newest-first from resume-time anchors.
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
        // A `turn/start` this server refused never ran, so the model it named
        // is not spent and nothing about it is confirmed. Dropping only the
        // note leaves the choice in `chosen_harness_model`, and the next turn
        // carries it again.
        if let Some(key) = our_id(id) {
            self.with(|inner| inner.turn_harness_model.remove(&key));
        }
        // A refused `thread/compact/start` is the request itself being turned
        // away — nothing was ever running, so there is no turn whose
        // `turn/completed` could tell the control plane what happened. Without
        // this arm the nonce would sit in `compact_nonce` forever and the
        // operator's tap would only ever resolve by the phone's own deadline
        // expiring, which reads as a dead resident rather than a plain
        // refusal.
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
        // The turn ended between the operator typing and the steer landing.
        // The server has just said this turn is not the active one, so the
        // belief that produced the steer is the thing that was wrong.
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
            // An inter-agent message carries the owner's thread id but is not
            // the owner's words; its typed author and recipient say whose.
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

    /// Says once, in the owner's conversation, that this app-server is a
    /// version nobody has measured sub-agents against. Sub-agents are still
    /// shown; this is what to suspect if they look wrong.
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
        // Keyed on first sight: the child's own events start arriving between
        // its activity item's start and its completion (measured, 0.162.1 and
        // 0.163.0).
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
            // The request id belongs to this RPC connection, not a turn.
            // Withdraw an already actionable unverified-source card without
            // admitting any foreign event to owner conversation/state.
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
            // The active turn id, which `turn/steer` cannot work without.
            //
            // **Defaulted to `Operator`, never `Compaction`.** This is the one
            // notification a compaction and an operator's turn look identical
            // on, so there is nothing here to attribute by; guessing either
            // way "compiles cleanly and mis-attributes" the other. The default
            // costs nothing on the common path and is corrected the moment
            // `note_if_compaction_item` sees that turn's own item — see the
            // doc comment on `Inner::active_turn`.
            "turn/started" => {
                let turn = params["turn"]["id"].as_str().map(str::to_string);
                self.with(|inner| inner.active_turn = turn.map(|id| (id, TurnOwner::Operator)));
            }
            // Cleared only when it is the turn this side believes is running:
            // a completion for some other turn says nothing about the one in
            // hand, and clearing on it would send the next message as a new
            // turn while a turn is still going.
            "turn/completed" => {
                let ended = params["turn"]["id"].as_str().map(str::to_string);
                self.with(|inner| {
                    if inner.active_turn.as_ref().map(|(id, _)| id.as_str()) == ended.as_deref() {
                        inner.active_turn = None;
                    }
                });
                // Told to the control plane whichever turn it was, and not only
                // the one this side believed was running: it is the bound the
                // next pick-up measures from, and a turn left out of it is a
                // turn the tunnel delivered live and then delivers again as
                // though it had been done at a keyboard.
                //
                // **An interrupted turn ends here too.** This harness announces
                // an interrupt as an ordinary completion carrying
                // `status: "interrupted"` inside, so nothing needs to read the
                // status for the bound to be right — and the turn the operator
                // stopped is exactly the one whose prompt they will look for.
                // The notification's own copy of the turn carries no items, so
                // the id is all there is to take from it.
                //
                // **Unless the turn is a confirmed compaction.** That bound
                // must never be a turn id that will not appear in resumed
                // history — whether it does is unmeasured, and not reporting
                // it is the side of that unknown this contract prefers: a
                // pick-up shows a visible duplicate rather than silently
                // dropping a whole conversation. `compact_nonce` still naming
                // this compaction becomes the answer to the request that
                // caused it; already spent (an `error` got there first) or
                // never set (nothing here asked for this one) both mean the
                // completion is dropped with no message at all.
                if let Some(turn_id) = ended {
                    if self.with(|inner| inner.compacting.remove(&turn_id)) {
                        if let Some(nonce) = self.with(|inner| inner.compact_nonce.take()) {
                            // A turn that ended `failed` or `interrupted` is a
                            // compaction that did not happen — what an error
                            // the harness retried comes to when the retries
                            // run out. The turn's own error is the detail. An
                            // absent status reads as before, as a success.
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
            // A compaction turn's failure, per the app-server's own shape: an
            // `error` notification during the turn `thread/compact/start`
            // caused, rather than a status on the turn itself. Scoped to
            // "a compact is currently outstanding" rather than to the turn id
            // — this method carries none in what has been measured — so an
            // unrelated `error` while nothing here is waiting on a compaction
            // still falls through to the ordinary trace below.
            //
            // An error the harness says it will retry (`willRetry: true`) is not
            // the compaction's outcome: the attempt goes on, and is answered by
            // the turn's own end or by a later error that is final. It is
            // traced like any other error. The text is `error.message` from
            // 0.163.0's schema on; `message` is the older shape.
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
            // Everything else, including a method this build has never heard
            // of. The envelope names it, because a line whose only content is
            // an unfamiliar body tells whoever reads it nothing about where it
            // came from.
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
        // The server is blocked on this. Refusing it is what keeps a Codex
        // upgrade that adds a method from parking the resident for good: no
        // card exists, so the fifteen-minute expiry has nothing to expire, and
        // the turn would wait forever.
        //
        // **Assumption, unmeasured:** that an error reply to a server request
        // lets the turn continue rather than aborting it. Nothing has been
        // observed doing either.
        //
        // -32601 is "method not found", which is the truth from this side: the
        // request is one this client has no way to put to a person.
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

/// Reads Codex's own resolved sandbox reply. The runtime roots are the
/// implicit workspace set and `sandbox.writableRoots` adds explicit roots;
/// neither the submitted params nor `cwd` alone is treated as its answer.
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
            // here means the instruction was handled, not that a compaction
            // happened. `compact` itself decides what the operator is told —
            // immediately for `busy` or a send failure, later for a real one.
            CpToShim::Compact { nonce } => {
                if let Some(outcome) = self.compact(nonce) {
                    self.emit(outcome);
                }
                Ok(())
            }
            // Always answered, per the contract on `CpToShim::SetHarnessModel`:
            // `Ok` here means the instruction was handled, not that a turn has
            // run under the new model. `set_harness_model` decides what the
            // operator is told, and on this harness that is always that the
            // choice was taken — see its own comment for why a running turn is
            // not a reason to refuse.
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
                // The server is blocked on this answer and nothing else will
                // arrive to unblock it, so the operator is owed the news that
                // their tap did not land.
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
    /// Lines arrive on a thread of their own so this side can wake without
    /// one: a blocking read has no deadline, and the sweep that accounts for a
    /// request nobody answered would never run.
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
                // The harness closed its stdout: end of stream. Anything it
                // produced on the way out has already been taken above.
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

/// The `config.toml` the harness will read, found as the control plane finds it.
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
        // stderr is inherited, as Claude's is: the app-server reports an
        // unauthenticated turn there rather than as a protocol error, and the
        // unit's journal is where that belongs.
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

/// Start a Codex resident: the process, the handshake, and its first words.
pub fn start(args: &StartArgs) -> Result<Started, StartFailure> {
    start_within(args, HANDSHAKE_DEADLINE, &tunel_cp::ollama::base_url())
}

/// Where an Ollama session's Codex catalog is written: somewhere the resident
/// can write, and never the operator's `~/.codex`.
fn catalog_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// The same, with the handshake's patience spelled out so a test can bound it.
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

/// The same, with Ollama's deadlines spelled out too.
fn start_with_ollama(
    args: &StartArgs,
    deadline: Duration,
    ollama_base: &str,
    ollama_catalog: Option<&str>,
    ollama_limits: tunel_cp::ollama::Limits,
    catalog_timeout: Duration,
    catalog_dir: &std::path::Path,
) -> Result<Started, StartFailure> {
    // Exhaustive on purpose: a second provider must say here what it asks.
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
    // Installed here because this is the last place that holds the session
    // itself: what `start` returns is the sink behind `dyn HarnessSink`, and
    // no caller can reach `set_approvals` through that. Before the handshake,
    // so a request the server makes during it is put to the operator rather
    // than refused. Without this line every approval a Codex resident raises
    // comes back to it as an error and nothing reaches a phone.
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

    // A Claude-style tool allowlist has no counterpart here — what a Codex
    // resident may do without being asked is its sandbox and the operator's
    // own configuration — and it is ignored without a record, because a note
    // about it told the operator about the backend and gave them nothing to do.

    if let Some(prompt) = &args.prompt {
        // The same path a later message takes, because it is the same thing:
        // the operator's first words.
        if let Err(error) = session.steer_or_start(prompt) {
            source.lines.terminate(&mut source.child);
            // The failure has already been traced by the path that hit it;
            // the terminated group must not survive a failed launch.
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

/// `initialize`, `initialized`, and a thread — or the reason there was none.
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
    // Sent after the reply and not before: this server answers `initialize`
    // first, and the notification is the client saying it has read that answer.
    session
        .with(|inner| inner.rpc.notify("initialized", Value::Null))
        .map_err(|err| format!("the initialized notification could not be sent: {err}"))?;

    // Asked here and deliberately not waited on. What it answers decides only
    // whether the operator is offered a list of models to switch to, and a
    // server that never answers it must still be allowed to open its thread —
    // so the reply is read by `on_reply` whenever it turns up, like any other,
    // and a `model/list` that draws silence is accounted for by the same sweep
    // that accounts for every other unanswered request.
    //
    // A resident on another provider already has its offer, from that
    // provider, and `model/list` would answer with models it cannot run.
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
            // The app-server died during its own handshake. Nothing further
            // will arrive, so waiting out the deadline would only delay the
            // account of it.
            Err(RecvTimeoutError::Disconnected) => return done(session),
        }
    }
    true
}

/// The account of a handshake that never finished, and the exit that ends the
/// unit.
///
/// Whatever the server managed to say first goes in front of it: an `error` or
/// a `configWarning` emitted before it fell silent is usually the whole
/// explanation, and it is already in the queue by the time this runs.
fn failed_to_start(source: &mut Source, model_id: &str, reason: &str) -> StartFailure {
    // Killed rather than left: this process is about to exit, and an
    // app-server whose parent is gone would otherwise hold the unit's cgroup.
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

/// Everything the session has queued and nobody has taken.
fn drain(source: &Source) -> Vec<ShimToCp> {
    std::iter::from_fn(|| source.session.take_outbound()).collect()
}

#[cfg(test)]
mod tests;

/// A resident on Ollama: what its app-server is started with, and what it
/// offers the operator to switch to.
#[cfg(test)]
mod ollama_tests;
