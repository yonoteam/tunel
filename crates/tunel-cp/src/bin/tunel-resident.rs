//! The per-resident shim: the link between one resident and the control plane.
//!
//! What harness the resident actually is lives in `harness/`, behind two
//! traits. Nothing in this file writes a harness's wire format or reads its
//! records: it moves messages, spools them when it cannot, and redials.
//!
//! The shim is its unit's main process, so when it exits the manager tears the
//! unit's cgroup down and the harness dies with it. That is what makes the
//! adapter connection's failure modes load-bearing: a shim that treated a
//! closed socket as fatal would turn every restart of the control plane — which
//! a re-install performs — into the silent death of every resident, mid-turn.
//! So nothing about the connection is fatal here. Records that cannot be
//! delivered wait in a bounded spool file, the shim redials until the control
//! plane is back, re-identifies itself, and drains what it held.

mod harness;

use clap::Parser;
use harness::HarnessSink;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd as _;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::adapter::{McpRequest, McpResponse, ResidentMessageOutcome};
use tunel_cp::mcp::{self, RelayReply, RelayRequest};
use tunel_cp::spool::Spool;

/// How much of a resident's trace may wait on disk for a control plane that is
/// not there.
///
/// The case this is sized for is a control plane restarting, which takes
/// seconds and costs kilobytes. The case it has to be *bounded* for is a
/// control plane that never comes back: without a cap a resident left running
/// would fill the disk the trace store shares. Eight mebibytes is roughly an
/// hour of continuous tracing at the record sizes the harness emits — far more
/// than any restart needs — while staying small next to the store on the same
/// disk, and small enough that the whole spool can be read into memory once
/// when it is drained.
const SPOOL_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// How often a shim with no control plane tries to get one back. Short,
/// because a resident whose socket is unregistered cannot be sent chat until
/// it reconnects; bounded, so a control plane that is gone for good does not
/// turn into a connect syscall per record.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(250);

/// How long the shim keeps trying to hand over what it is still holding —
/// its final `Exited` above all — before exiting anyway. A control plane
/// restarting is back well inside this; one that is not coming back must not
/// keep the unit alive indefinitely.
const FINAL_DRAIN: Duration = Duration::from_secs(5);

/// How long the shim stays alive, after it has nothing left to hand over, for
/// the control plane to finish with the connection.
///
/// A write to a socket returns once the kernel has buffered it, which can be
/// well before anything reads it. The control plane establishes which resident
/// a connection belongs to by inspecting the sending *process*, so a shim that
/// exits the moment its writes return can already be gone when it is looked
/// at — and everything it sent is refused, including the record explaining why
/// a harness could not start. That is the case where the record matters most.
///
/// A quarter of a second is some hundreds of times the gap being covered, and
/// it is only ever paid by a resident that has already finished: nothing is
/// waiting on it. A connection that is refused is closed immediately, and this
/// returns as soon as that happens rather than waiting out the budget.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum in-flight resident MCP requests held by one shim.
const MAX_MCP_RELAY_WAITERS: usize = 32;
const MCP_RELAY_SOCKET_PATH: &str = mcp::RELAY_SOCKET_PATH;
struct McpWaiter {
    identity: Arc<()>,
    sender: mpsc::SyncSender<McpResponse>,
}

type McpWaiters = Arc<Mutex<std::collections::HashMap<String, McpWaiter>>>;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    model_id: String,
    #[arg(long)]
    socket: std::path::PathBuf,
    #[arg(long)]
    dir: std::path::PathBuf,
    /// Which harness this resident is to become. The launcher names it
    /// explicitly rather than letting this binary assume: a word this build
    /// cannot become is refused below, because running the wrong harness
    /// against a resumed session is silent and unrecoverable.
    #[arg(long, default_value = "claude-code")]
    harness: String,
    /// The binary for the harness named above. `--claude-bin` remains an alias
    /// so a shim that outlived a deploy still parses the argv it was given.
    #[arg(long = "harness-bin", alias = "claude-bin", default_value = "claude")]
    harness_bin: String,
    /// The first user message, on the command line.
    ///
    /// **Kept for one release and not used by any current launcher.** A
    /// deploy replaces the binaries on disk but not a resident already
    /// running, so a launcher older than this shim can still hand it argv in
    /// the old shape; removing the flag outright would make those launches
    /// fail to parse. Everything current uses `--prompt-credential` or
    /// `--prompt-file`, neither of which puts the operator's words where
    /// `/proc/<pid>/cmdline` can show them to every other resident on the
    /// machine.
    #[arg(long)]
    prompt: Option<String>,
    /// The name of a systemd credential holding the first user message.
    ///
    /// Read from `$CREDENTIALS_DIRECTORY`, which the manager populates on a
    /// tmpfs private to this unit, mode 0400, before `execve`. This is how a
    /// resident launched under systemd is given its opening words.
    #[arg(long)]
    prompt_credential: Option<String>,
    /// A file holding the first user message, unlinked once read.
    ///
    /// For a resident launched as a plain child, which has no manager and so
    /// no credential directory. The unlink is this side's job because the
    /// launcher cannot know when the file has been consumed.
    #[arg(long)]
    prompt_file: Option<std::path::PathBuf>,
    #[arg(long)]
    resume: Option<String>,
    #[arg(long)]
    allowed_tools: Option<String>,
    /// Which model the harness is to run. Absent leaves the harness's own
    /// configuration to decide, which is what a launch does; the control plane
    /// fills this in on a relaunch of a session whose model the operator chose,
    /// because a relaunch has no session to send a `/model` message into.
    ///
    /// Named `harness-model`, never `model`: `--model-id` is this resident.
    #[arg(long)]
    harness_model: Option<String>,
    /// Who serves the model, where it is not the harness's own account:
    /// `ollama`, or absent. A word this build does not know stops the start,
    /// because running on the harness's default provider instead would spend
    /// on an account nobody chose for this session.
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    authority_generation: Option<String>,
    #[arg(long)]
    authority_revision: Option<String>,
    /// Where records wait while the control plane is away. Defaults into the
    /// unit's own private tmp, which is destroyed with the unit.
    #[arg(long)]
    spool: Option<PathBuf>,
    /// The spool's ceiling. Past it the newest records are dropped and the
    /// loss is reported in the trace rather than hidden.
    #[arg(long, default_value_t = SPOOL_MAX_BYTES)]
    spool_max_bytes: u64,
}

/// Bound distinct filesystem identities, not the number of warning episodes:
/// a known filesystem can replace its receipt throughout the shim's lifetime.
const MAX_DISK_RECEIPT_FILESYSTEMS: usize = 128;

#[derive(Default)]
struct DiskReceipts {
    reader: u64,
    latest: std::collections::BTreeMap<String, DiskReceipt>,
}
struct DiskReceipt {
    id: tunel_cp::adapter::DiskNoticeId,
    reader: u64,
    outcome: Option<ResidentMessageOutcome>,
    /// Reader-generated terminal outcomes wait here for the current Link,
    /// never on the socket of a reader that may have been replaced meanwhile.
    forward_pending: bool,
}
enum DiskAdmission {
    Forward,
    Pending,
    Replay(ResidentMessageOutcome),
}
impl DiskReceipts {
    fn refuse(detail: &str) -> DiskAdmission {
        DiskAdmission::Replay(ResidentMessageOutcome::Refused {
            detail: detail.into(),
        })
    }
    fn begin(&mut self, message_id: &str, request_id: &str, reader: u64) -> DiskAdmission {
        use tunel_cp::adapter::DiskNoticeId;
        let Some(id) = DiskNoticeId::parse(message_id).filter(|_| message_id == request_id) else {
            return Self::refuse("Malformed disk notice correlation.");
        };
        if reader != self.reader {
            return Self::refuse("Disk notice belongs to an older connection.");
        }
        if let Some(old) = self.latest.get_mut(&id.filesystem) {
            if old.id.instance == id.instance {
                let order = (id.episode, id.attempt).cmp(&(old.id.episode, old.id.attempt));
                match order {
                    std::cmp::Ordering::Less => {
                        return Self::refuse("Disk notice has been superseded.")
                    }
                    std::cmp::Ordering::Equal => {
                        old.reader = reader;
                        return old
                            .outcome
                            .clone()
                            .map(DiskAdmission::Replay)
                            .unwrap_or(DiskAdmission::Pending);
                    }
                    std::cmp::Ordering::Greater => {
                        if id.episode == old.id.episode
                            && !matches!(old.outcome, Some(ResidentMessageOutcome::Refused { .. }))
                        {
                            return Self::refuse("Disk notice attempt has not been refused.");
                        }
                    }
                }
            } else if reader <= old.reader {
                // A new Cp instance must arrive on a newer socket generation.
                // Once adopted, an old reader/instance cannot replace it again.
                return Self::refuse("Disk notice belongs to an older control plane.");
            }
        } else if self.latest.len() >= MAX_DISK_RECEIPT_FILESYSTEMS {
            return Self::refuse("Too many filesystem notice identities for this resident.");
        }
        self.latest.insert(
            id.filesystem.clone(),
            DiskReceipt {
                id,
                reader,
                outcome: None,
                forward_pending: false,
            },
        );
        DiskAdmission::Forward
    }
    fn complete(&mut self, message: &ShimToCp) {
        self.complete_for_route(message, false);
    }
    fn defer_to_link(&mut self, message: &ShimToCp) {
        self.complete_for_route(message, true);
    }
    fn complete_for_route(&mut self, message: &ShimToCp, forward_pending: bool) {
        let ShimToCp::ResidentMessageOutcome {
            message_id,
            request_id,
            outcome,
            ..
        } = message
        else {
            return;
        };
        let Some(id) =
            tunel_cp::adapter::DiskNoticeId::parse(message_id).filter(|_| message_id == request_id)
        else {
            return;
        };
        if let Some(entry) = self.latest.get_mut(&id.filesystem) {
            if entry.id == id && entry.outcome.is_none() {
                entry.outcome = Some(outcome.clone());
                entry.forward_pending = forward_pending;
            }
        }
    }
    fn pending_outcomes(&self, model_id: &str) -> Vec<ShimToCp> {
        self.latest
            .values()
            .filter(|entry| entry.forward_pending)
            .filter_map(|entry| {
                entry.outcome.clone().map(|outcome| {
                    let id = entry.id.encode();
                    ShimToCp::ResidentMessageOutcome {
                        model_id: model_id.into(),
                        message_id: id.clone(),
                        request_id: id,
                        outcome,
                    }
                })
            })
            .collect()
    }
    fn forwarded(&mut self, message: &ShimToCp) {
        let ShimToCp::ResidentMessageOutcome { message_id, .. } = message else {
            return;
        };
        let Some(id) = tunel_cp::adapter::DiskNoticeId::parse(message_id) else {
            return;
        };
        if let Some(entry) = self.latest.get_mut(&id.filesystem) {
            if entry.id == id {
                entry.forward_pending = false;
            }
        }
    }
}

/// Reader recreation retains the same sink-lifetime receipts. Disk receipts
/// retain only the latest identity per filesystem; episodes/attempts replace
/// older entries, while delayed identities fail closed. No new durable spool.
#[derive(Clone, Default)]
struct OutcomeReceipts {
    spawn: Arc<Mutex<std::collections::HashSet<String>>>,
    grant: Arc<Mutex<std::collections::HashSet<String>>>,
    disk: Arc<Mutex<DiskReceipts>>,
}
struct ReaderReceipts {
    shared: OutcomeReceipts,
    generation: u64,
}
impl OutcomeReceipts {
    fn reader(&self) -> ReaderReceipts {
        let mut disk = self.disk.lock().expect("disk receipts");
        disk.reader += 1;
        ReaderReceipts {
            shared: self.clone(),
            generation: disk.reader,
        }
    }
}

/// The shim's end of the adapter socket, and everything needed to get it back.
struct Link {
    socket: PathBuf,
    model_id: String,
    sock: Option<UnixStream>,
    spool: Spool,
    /// Where a message from the control plane goes, handed to each
    /// connection's reader thread. `None` only when there is no harness to
    /// deliver to — a start that failed, whose trace still has to be sent.
    sink: Option<Arc<dyn HarnessSink>>,
    /// Whether the current adapter connection has a reader thread. A relay
    /// call can open it before the harness exists; attaching that harness must
    /// start the reader on this already-connected socket.
    reader_started: bool,
    /// Serializes complete JSON lines written by the harness/link side and the
    /// control-plane reader thread, both of which hold clones of this stream.
    adapter_write: Arc<Mutex<()>>,
    /// The earliest a redial may be attempted, so a control plane that is gone
    /// is not dialled once per record.
    next_attempt: Instant,
    /// The last [`ShimToCp::HarnessModelState`] this link forwarded, kept so it
    /// can be said again on a fresh connection.
    ///
    /// The control plane holds which model a resident is running in memory, so
    /// every restart of it — which is every deploy — empties that from every
    /// row until each resident happens to speak again. Unlike a context
    /// reading, which has to be asked for, this is state the shim already
    /// holds and can simply repeat.
    ///
    /// It lives here rather than in a harness module because a harness module
    /// is never told a reconnect happened: the `Hello` that re-registers this
    /// resident is minted below, the source is a pull stream, and the spool
    /// replays only what was never delivered — not state delivered before the
    /// control plane restarted. One mechanism, both harnesses.
    last_harness_model_state: Option<ShimToCp>,
    /// Whether the connection now held has been told the state above. Set when
    /// a connection is opened and cleared when the replay is written, so a
    /// write that fails is retried on the next redial instead of being lost.
    replay_state_pending: bool,
    mcp_waiters: McpWaiters,
    /// Outcome ids accepted by this shim process, not by one socket reader.
    /// A control-plane reconnect replaces the reader while the harness sink
    /// and this dedupe lifetime both remain alive.
    receipts: OutcomeReceipts,
}

impl Link {
    fn new(args: &Args, sink: Option<Arc<dyn HarnessSink>>) -> Self {
        let spool_path = args.spool.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("tunel-resident-{}.spool", args.model_id))
        });
        Self {
            socket: args.socket.clone(),
            model_id: args.model_id.clone(),
            sock: None,
            spool: Spool::new(spool_path, args.spool_max_bytes),
            sink,
            reader_started: false,
            adapter_write: Arc::new(Mutex::new(())),
            next_attempt: Instant::now(),
            last_harness_model_state: None,
            replay_state_pending: false,
            mcp_waiters: Arc::new(Mutex::new(std::collections::HashMap::new())),
            receipts: OutcomeReceipts::default(),
        }
    }

    /// Hands one message to the control plane, or spools it. Deliberately
    /// infallible: a control plane that is not there must not end the harness.
    fn send(&mut self, msg: &ShimToCp) {
        // Cache the actual terminal outcome before any socket write/reconnect:
        // a lost acknowledgement must not cause a second harness input.
        if matches!(msg, ShimToCp::ResidentMessageOutcome { .. }) {
            self.receipts
                .disk
                .lock()
                .expect("disk receipts")
                .complete(msg);
        }
        let line = match serde_json::to_string(msg) {
            Ok(line) => line,
            Err(err) => {
                tracing::error!(error = %err, "a message to the control plane could not be encoded");
                return;
            }
        };
        if let Err(err) = self.deliver(&line) {
            tracing::debug!(error = %err, "spooling a record the control plane could not take");
            self.spool.push(&line);
        }
        // Remembered *after* the delivery above, not before it. Armed first,
        // the connection this very message opens would count as a reconnect
        // and the state would be written twice on it. Saying it twice is
        // harmless — it is state, so a repeat says the same thing — but it is
        // the common path, and a doubled message on every first connection is
        // the kind of noise a later reader has to work out from scratch.
        if matches!(msg, ShimToCp::HarnessModelState { .. }) {
            self.last_harness_model_state = Some(msg.clone());
        }
    }

    /// Delivers one already-encoded message, whatever is spooled ahead of it
    /// first: the trace is a sequence, and a record that overtook the backlog
    /// would put the transcript out of order.
    fn deliver(&mut self, line: &str) -> anyhow::Result<()> {
        self.connect()?;
        self.drain()?;
        self.write_line(line)
    }

    fn send_mcp_request(&mut self, request_id: &str, request: McpRequest) -> anyhow::Result<()> {
        self.connect()?;
        self.drain()?;
        let line = serde_json::to_string(&ShimToCp::McpRequest {
            model_id: self.model_id.clone(),
            request_id: request_id.to_owned(),
            request,
        })?;
        self.write_line(&line)
    }

    fn attach_sink(&mut self, sink: Arc<dyn HarnessSink>) {
        self.sink = Some(sink);
        self.start_control_plane_reader();
    }

    fn start_control_plane_reader(&mut self) {
        if self.reader_started {
            return;
        }
        let (Some(sink), Some(sock)) = (&self.sink, &self.sock) else {
            return;
        };
        let Ok(inbound) = sock.try_clone() else {
            tracing::warn!("could not clone the adapter connection for its reader");
            return;
        };
        let sink = Arc::clone(sink);
        let model_id = self.model_id.clone();
        let mcp_waiters = Arc::clone(&self.mcp_waiters);
        let adapter_write = Arc::clone(&self.adapter_write);
        // Allocate the generation before spawning; scheduler order must not
        // let an older reader become newer than its replacement.
        let receipts = self.receipts.reader();
        std::thread::spawn(move || {
            read_control_plane(
                inbound,
                sink,
                model_id,
                mcp_waiters,
                adapter_write,
                receipts,
            )
        });
        self.reader_started = true;
    }

    /// Opens a connection if there is not one already, and announces the
    /// resident on it.
    ///
    /// The announcement is what makes a reconnect a reconnect. The control
    /// plane binds a connection to a model on its first message, and a
    /// resident between turns has no record to send — without this its socket
    /// would stay unregistered, and chat to it would go nowhere, until the
    /// harness happened to speak again.
    ///
    /// "Not one already" has to mean a connection that still has somebody on
    /// the other end. Holding one is otherwise indistinguishable here from
    /// being connected, and a socket whose peer has gone is only discovered by
    /// writing to it — which an idle resident, the one case the redial exists
    /// for, never does. That closes a loop: the keeper below redials on a
    /// schedule, finds a socket, returns satisfied, and the resident stays
    /// unreachable for the rest of its life.
    fn connect(&mut self) -> anyhow::Result<()> {
        if let Some(sock) = self.sock.as_ref() {
            if !peer_hung_up(sock) {
                self.start_control_plane_reader();
                return Ok(());
            }
            // Whatever the control plane knew about this connection went with
            // it, so the reader thread on the other side of it is finished too
            // (its read returned EOF). Dropping the socket here is what lets
            // the dial below run, and with it the announcement that re-registers
            // this resident.
            tracing::info!("the control plane closed the adapter connection; redialling");
            self.sock = None;
            self.reader_started = false;
        }
        if Instant::now() < self.next_attempt {
            anyhow::bail!("the control plane is not connected");
        }
        self.next_attempt = Instant::now() + RECONNECT_INTERVAL;
        let mut sock = UnixStream::connect(&self.socket)?;
        let hello = serde_json::to_string(&ShimToCp::Hello {
            model_id: self.model_id.clone(),
        })?;
        // Hello shares the line lock too. No reader has started yet on a new
        // socket, but using the same guard keeps every adapter write under one
        // invariant if connection setup changes later.
        write_adapter_line(&self.adapter_write, &mut sock, &hello)?;
        // The `Hello` re-registers the resident; this re-states what the
        // control plane forgot while it was away. Written by `drain`, which
        // every caller runs immediately after this, so it lands behind
        // whatever was spooled rather than ahead of it — an older state still
        // in the spool would otherwise arrive last and undo the replay.
        self.replay_state_pending = self.last_harness_model_state.is_some();
        // Messages from the control plane are read on their own thread so a
        // long-running turn never blocks them. There is no stop verb in the
        // adapter contract (see adapter.rs), so it is never joined: it ends
        // when its own connection does.
        self.sock = Some(sock);
        self.reader_started = false;
        self.start_control_plane_reader();
        Ok(())
    }

    fn write_line(&mut self, line: &str) -> anyhow::Result<()> {
        let Some(sock) = self.sock.as_mut() else {
            anyhow::bail!("the control plane is not connected");
        };
        let written = write_adapter_line(&self.adapter_write, sock, line);
        if let Err(err) = written {
            // The connection is finished either way; holding it would only
            // make the next write fail the same way instead of redialling.
            self.sock = None;
            self.reader_started = false;
            return Err(err.into());
        }
        Ok(())
    }

    /// Sends everything held, oldest first, then says what was lost.
    fn drain(&mut self) -> anyhow::Result<()> {
        if self.spool.bytes() > 0 {
            let text = self.spool.read_all()?;
            let mut sent = 0usize;
            for line in text.lines() {
                if let Err(err) = self.write_line(line) {
                    // Whatever has not been handed over stays spooled,
                    // starting with the line that just failed.
                    if let Err(err) = self.spool.keep(&text[sent..]) {
                        tracing::error!(error = %err, "the spool could not be rewritten; records were lost");
                    }
                    return Err(err);
                }
                sent += line.len() + 1;
            }
            self.spool.keep("")?;
        }
        // A sink may return an immediate error on an old reader after its
        // replacement suppressed the same Pending ID. Only the current Link
        // may route that terminal outcome. The existing keeper drains while
        // the harness is idle, too. Failed writes leave the bounded receipt
        // pending for the next reconnect/drain; no extra queue or spool.
        let pending = self
            .receipts
            .disk
            .lock()
            .expect("disk receipts")
            .pending_outcomes(&self.model_id);
        for outcome in pending {
            self.write_line(&serde_json::to_string(&outcome)?)?;
            self.receipts
                .disk
                .lock()
                .expect("disk receipts")
                .forwarded(&outcome);
        }
        self.report_drops()?;
        self.replay_harness_model_state()
    }

    /// Re-states the resident's model on a connection that has just been
    /// opened. See [`Link::last_harness_model_state`] for why the link says
    /// this and not the harness module that learned it.
    fn replay_harness_model_state(&mut self) -> anyhow::Result<()> {
        if !self.replay_state_pending {
            return Ok(());
        }
        let Some(state) = self.last_harness_model_state.clone() else {
            self.replay_state_pending = false;
            return Ok(());
        };
        let line = serde_json::to_string(&state)?;
        self.write_line(&line)?;
        self.replay_state_pending = false;
        Ok(())
    }

    /// Puts the loss in the trace itself. A spool that silently discarded
    /// records would leave a transcript with a hole in it that reads exactly
    /// like a resident that had nothing to say.
    fn report_drops(&mut self) -> anyhow::Result<()> {
        if self.spool.dropped_records() == 0 {
            return Ok(());
        }
        let record = serde_json::json!({
            "type": "tunel",
            "subtype": "spool_overflow",
            "dropped_records": self.spool.dropped_records(),
            "dropped_bytes": self.spool.dropped_bytes(),
            "spool_max_bytes": self.spool.max_bytes(),
        });
        let line = serde_json::to_string(&ShimToCp::Trace {
            model_id: self.model_id.clone(),
            record,
        })?;
        self.write_line(&line)?;
        self.spool.forget_losses();
        Ok(())
    }

    /// Keeps trying, up to `budget`, to hand over what is still held. Called
    /// on the way out: the last thing spooled is usually the `Exited` message,
    /// and losing that is what leaves a finished resident on the activity map
    /// as though it were still working.
    fn flush_before_exit(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        while self.spool.holding() && Instant::now() < deadline {
            // The redial floor exists to bound a shim that is producing
            // records, not to make this wait out an interval it has already
            // waited out below.
            self.next_attempt = Instant::now();
            if self.connect().is_ok() {
                let _ = self.drain();
            }
            if self.spool.holding() {
                std::thread::sleep(RECONNECT_INTERVAL);
            }
        }
        if self.spool.holding() {
            tracing::warn!(
                path = %self.spool.path().display(),
                bytes = self.spool.bytes(),
                dropped = self.spool.dropped_records(),
                "the control plane never came back; records were left in the spool"
            );
        }
        // Everything was delivered, so the file says nothing and nobody will
        // ever read it. Under systemd it would die with the unit's private
        // tmpfs; outside systemd nothing else cleans it up. A spool that is
        // still holding is kept by `discard` itself — it is the evidence the
        // warning above points at.
        self.spool.discard();
        self.settle(SETTLE_TIMEOUT);
    }

    /// Waits for the control plane to be done with this connection, or for
    /// `budget` to expire. See [`SETTLE_TIMEOUT`] for why the wait exists.
    ///
    /// `poll` rather than a read: the inbound half of this same socket is
    /// being read by another thread, and consuming bytes here would take a
    /// user's message out from under it. `POLLRDHUP` reports that the peer has
    /// closed its end without touching the stream.
    fn settle(&mut self, budget: Duration) {
        let Some(sock) = self.sock.as_ref() else {
            return;
        };
        let mut fd = libc::pollfd {
            fd: sock.as_raw_fd(),
            events: libc::POLLRDHUP,
            revents: 0,
        };
        let ms = budget.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: one initialised `pollfd` describing a descriptor this
        // `Link` owns for the duration of the call.
        unsafe {
            libc::poll(&mut fd, 1, ms);
        }
    }
}

/// Whether the peer has closed its end of `sock`.
///
/// `poll` with no timeout to wait out, and reading nothing: the inbound half of
/// this socket belongs to another thread, and consuming a byte here would take
/// a user's message out from under it. `POLLRDHUP` reports the peer's close
/// without touching the stream; `POLLHUP`, `POLLERR` and `POLLNVAL` are
/// reported whether or not they were asked for, and all mean the same thing to
/// a caller deciding whether this connection is still worth holding.
///
/// A `poll` that fails or reports nothing reads as "still connected". The cost
/// of being wrong that way is one redial interval; the cost of the opposite is
/// a connection dropped out from under a working link.
fn peer_hung_up(sock: &UnixStream) -> bool {
    let mut fd = libc::pollfd {
        fd: sock.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: one initialised `pollfd` describing a descriptor the caller owns
    // for the duration of the call.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    if ready <= 0 {
        return false;
    }
    fd.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// One connection's inbound half: what the operator sent, handed to the
/// harness. Ends when the connection does.
///
/// It decodes the adapter's own message and stops there. What that message has
/// to become before a harness will read it is the harness's business, and a
/// link that encoded it would be writing one harness's format into whatever
/// process it happened to be holding.
fn read_control_plane(
    inbound: UnixStream,
    sink: Arc<dyn HarnessSink>,
    model_id: String,
    mcp_waiters: McpWaiters,
    adapter_write: Arc<Mutex<()>>,
    receipts: ReaderReceipts,
) {
    let accepted_spawn_outcomes = &receipts.shared.spawn;
    let accepted_grant_outcomes = &receipts.shared.grant;
    let mut inbound = BufReader::new(inbound);
    let mut line = String::new();
    loop {
        match inbound.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) => {
                tracing::warn!("control plane input channel read error: {err}");
                break;
            }
        }
        match serde_json::from_str::<CpToShim>(&line) {
            Ok(msg) => match msg {
                CpToShim::McpResponse {
                    request_id,
                    response,
                } => {
                    if let Some(waiter) =
                        mcp_waiters.lock().expect("MCP waiters").remove(&request_id)
                    {
                        let _ = waiter.sender.send(response);
                    } else {
                        tracing::debug!(request_id, "unmatched MCP response from control plane");
                    }
                }
                CpToShim::ResidentMessage {
                    message_id,
                    request_id,
                    text,
                } => {
                    if message_id.starts_with("disk-warning:") {
                        let admission = receipts.shared.disk.lock().expect("disk receipts").begin(
                            &message_id,
                            &request_id,
                            receipts.generation,
                        );
                        match admission {
                            DiskAdmission::Pending => {
                                line.clear();
                                continue;
                            }
                            DiskAdmission::Replay(outcome) => {
                                let replay = ShimToCp::ResidentMessageOutcome {
                                    model_id: model_id.clone(),
                                    message_id,
                                    request_id,
                                    outcome,
                                };
                                if let Ok(encoded) = serde_json::to_string(&replay) {
                                    let _ = write_adapter_line(
                                        &adapter_write,
                                        inbound.get_mut(),
                                        &encoded,
                                    );
                                }
                                line.clear();
                                continue;
                            }
                            DiskAdmission::Forward => {}
                        }
                    }
                    if let Err(err) = sink.deliver(&CpToShim::ResidentMessage {
                        message_id: message_id.clone(),
                        request_id: request_id.clone(),
                        text,
                    }) {
                        let outcome = ShimToCp::ResidentMessageOutcome {
                            model_id: model_id.clone(),
                            message_id,
                            request_id,
                            outcome: ResidentMessageOutcome::Refused {
                                detail: err.to_string(),
                            },
                        };
                        if let ShimToCp::ResidentMessageOutcome { message_id, .. } = &outcome {
                            if message_id.starts_with("disk-warning:") {
                                receipts
                                    .shared
                                    .disk
                                    .lock()
                                    .expect("disk receipts")
                                    .defer_to_link(&outcome);
                                line.clear();
                                continue;
                            }
                        }
                        if let Err(err) = serde_json::to_string(&outcome).and_then(|line| {
                            write_adapter_line(&adapter_write, inbound.get_mut(), &line)
                                .map_err(serde_json::Error::io)
                        }) {
                            tracing::debug!(error = %err, "could not return resident message refusal");
                        }
                    }
                }
                CpToShim::SpawnOutcomeNotice {
                    operation_id,
                    result,
                } => {
                    let mut accepted_outcomes = accepted_spawn_outcomes
                        .lock()
                        .expect("accepted spawn outcomes");
                    let accepted = if accepted_outcomes.contains(&operation_id) {
                        true
                    } else if sink
                        .deliver(&CpToShim::SpawnOutcomeNotice {
                            operation_id: operation_id.clone(),
                            result,
                        })
                        .is_ok()
                    {
                        accepted_outcomes.insert(operation_id.clone());
                        true
                    } else {
                        false
                    };
                    drop(accepted_outcomes);
                    if accepted {
                        let ack = ShimToCp::SpawnOutcomeAck {
                            model_id: model_id.clone(),
                            operation_id,
                        };
                        if let Err(err) = serde_json::to_string(&ack).and_then(|line| {
                            write_adapter_line(&adapter_write, inbound.get_mut(), &line)
                                .map_err(serde_json::Error::io)
                        }) {
                            tracing::debug!(error = %err, "could not acknowledge accepted spawn outcome");
                        }
                    }
                }
                CpToShim::GrantOutcomeNotice {
                    operation_id,
                    resolution,
                } => {
                    let mut accepted = accepted_grant_outcomes
                        .lock()
                        .expect("accepted grant outcomes");
                    let delivered = if accepted.contains(&operation_id) {
                        true
                    } else if sink
                        .deliver(&CpToShim::GrantOutcomeNotice {
                            operation_id: operation_id.clone(),
                            resolution,
                        })
                        .is_ok()
                    {
                        accepted.insert(operation_id.clone());
                        true
                    } else {
                        false
                    };
                    drop(accepted);
                    if delivered {
                        let ack = ShimToCp::GrantOutcomeAck {
                            model_id: model_id.clone(),
                            operation_id,
                        };
                        if let Err(err) = serde_json::to_string(&ack).and_then(|line| {
                            write_adapter_line(&adapter_write, inbound.get_mut(), &line)
                                .map_err(serde_json::Error::io)
                        }) {
                            tracing::debug!(error = %err, "could not acknowledge accepted write-grant outcome");
                        }
                    }
                }
                other => {
                    if let Err(err) = sink.deliver(&other) {
                        tracing::warn!(
                            "the harness did not take a message from the control plane: {err:#}"
                        );
                    }
                }
            },
            Err(err) => tracing::debug!("unrecognised message from the control plane: {err}"),
        }
        line.clear();
    }
}

/// Write one full newline-delimited adapter frame while holding the per-link
/// lock. The shim and its reader use cloned `UnixStream`s, so the kernel's
/// stream ordering alone does not keep concurrent JSON lines intact.
fn write_adapter_line<W: std::io::Write>(
    adapter_write: &Mutex<()>,
    writer: &mut W,
    line: &str,
) -> std::io::Result<()> {
    let _guard = adapter_write.lock().expect("adapter write lock");
    writeln!(writer, "{line}")?;
    writer.flush()
}

fn bind_mcp_relay(
    path: &std::path::Path,
    synthetic_path: Option<&std::path::Path>,
) -> anyhow::Result<std::os::unix::net::UnixListener> {
    if path != std::path::Path::new(MCP_RELAY_SOCKET_PATH) && synthetic_path != Some(path) {
        anyhow::bail!(
            "the MCP relay socket must use the unit-private fixed path {MCP_RELAY_SOCKET_PATH} or the matching explicit synthetic scratch path"
        );
    }
    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|err| anyhow::anyhow!("binding private MCP relay {}: {err}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn serve_mcp_relay(
    listener: std::os::unix::net::UnixListener,
    link: Arc<Mutex<Link>>,
    waiters: McpWaiters,
) {
    let clients = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for accepted in listener.incoming() {
            match accepted {
                Ok(stream) => {
                    let deadline = Instant::now() + mcp::RELAY_TIMEOUT;
                    // Reject before cloning state or creating a handler thread.
                    // The outstanding waiter ceiling is the same size, so the
                    // client bound also keeps operation admission finite.
                    if waiters.lock().expect("MCP waiters").len() >= MAX_MCP_RELAY_WAITERS {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        continue;
                    }
                    let Some(permit) = McpRelayClientPermit::try_acquire(Arc::clone(&clients))
                    else {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        continue;
                    };
                    let link = Arc::clone(&link);
                    let waiters = Arc::clone(&waiters);
                    std::thread::spawn(move || {
                        serve_mcp_client_admitted_until(stream, link, waiters, permit, deadline)
                    });
                }
                Err(err) => tracing::warn!(error = %err, "private MCP relay accept failed"),
            }
        }
    });
}

struct McpRelayClientPermit(Arc<AtomicUsize>);

impl McpRelayClientPermit {
    fn try_acquire(clients: Arc<AtomicUsize>) -> Option<Self> {
        clients
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < mcp::MAX_MCP_RELAY_CLIENTS).then_some(active + 1)
            })
            .ok()
            .map(|_| Self(clients))
    }
}

impl Drop for McpRelayClientPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
fn serve_mcp_client(stream: UnixStream, link: Arc<Mutex<Link>>, waiters: McpWaiters) {
    let Some(permit) = McpRelayClientPermit::try_acquire(Arc::new(AtomicUsize::new(0))) else {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };
    serve_mcp_client_admitted_until(
        stream,
        link,
        waiters,
        permit,
        Instant::now() + mcp::RELAY_TIMEOUT,
    );
}

fn serve_mcp_client_admitted_until(
    mut stream: UnixStream,
    link: Arc<Mutex<Link>>,
    waiters: McpWaiters,
    _permit: McpRelayClientPermit,
    deadline: Instant,
) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(reader) => reader,
        Err(_) => return,
    });
    let line =
        match mcp::read_bounded_line_until(&mut reader, mcp::MCP_RELAY_MAX_REQUEST_BYTES, deadline)
        {
            Ok(line) => line,
            Err(_) => return,
        };
    let Ok(request) = serde_json::from_slice::<RelayRequest>(&line) else {
        return;
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    let waiter_identity = Arc::new(());
    {
        let mut slots = waiters.lock().expect("MCP waiters");
        if slots.len() >= MAX_MCP_RELAY_WAITERS || slots.contains_key(&request.request_id) {
            let reply = RelayReply {
                request_id: request.request_id,
                response: McpResponse::Unsupported {
                    detail: "private relay is at capacity or request id is duplicated".into(),
                },
            };
            let _ = write_mcp_relay_reply(&mut stream, &reply);
            return;
        }
        slots.insert(
            request.request_id.clone(),
            McpWaiter {
                identity: Arc::clone(&waiter_identity),
                sender,
            },
        );
    }
    let sent = link
        .lock()
        .expect("link")
        .send_mcp_request(&request.request_id, request.request);
    if let Err(err) = sent {
        remove_mcp_waiter(&waiters, &request.request_id, &waiter_identity);
        let reply = RelayReply {
            request_id: request.request_id,
            response: McpResponse::Unsupported {
                detail: format!("authenticated shim link unavailable: {err}"),
            },
        };
        let _ = write_mcp_relay_reply(&mut stream, &reply);
        return;
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            remove_mcp_waiter(&waiters, &request.request_id, &waiter_identity);
            return;
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(response) => {
                if Instant::now() >= deadline {
                    return;
                }
                let reply = RelayReply {
                    request_id: request.request_id.clone(),
                    response,
                };
                let _ = write_mcp_relay_reply(&mut stream, &reply);
                return;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                remove_mcp_waiter(&waiters, &request.request_id, &waiter_identity);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if peer_hung_up(&stream) => {
                remove_mcp_waiter(&waiters, &request.request_id, &waiter_identity);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn remove_mcp_waiter(waiters: &McpWaiters, request_id: &str, identity: &Arc<()>) {
    let mut waiters = waiters.lock().expect("MCP waiters");
    if waiters
        .get(request_id)
        .is_some_and(|waiter| Arc::ptr_eq(&waiter.identity, identity))
    {
        waiters.remove(request_id);
    }
}

fn write_mcp_relay_reply(stream: &mut UnixStream, reply: &RelayReply) -> std::io::Result<()> {
    let encoded = mcp::bounded_json_line(reply, mcp::MCP_RELAY_MAX_RESPONSE_BYTES)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    stream.write_all(&encoded)?;
    stream.flush()
}

/// Which harness a word on this process's command line names.
///
/// Read through the same type the signed launch and the registry use, so the
/// vocabulary is declared in one place: a word this build does not know is
/// refused here rather than becoming a harness by default. Running the wrong
/// harness against a resumed session is silent and unrecoverable — the wrong
/// binary is handed another one's session id and writes its work somewhere
/// nobody will look for it.
fn harness_named(word: &str) -> anyhow::Result<proto::harness::Harness> {
    serde_json::from_value(serde_json::Value::String(word.to_string())).map_err(|_| {
        anyhow::anyhow!(
            "this resident cannot become the harness {word:?}; it implements {:?} and {:?}",
            proto::harness::Harness::ClaudeCode.as_str(),
            proto::harness::Harness::Codex.as_str(),
        )
    })
}

fn provider_named(word: &str) -> anyhow::Result<proto::harness::Provider> {
    proto::harness::Provider::from_word(word).ok_or_else(|| {
        anyhow::anyhow!(
            "this resident cannot run on the provider {word:?}; it knows only {:?}",
            proto::harness::Provider::Ollama.as_str(),
        )
    })
}

/// Start the harness this resident was launched as.
///
/// The match is exhaustive and has no catch-all: a third harness cannot be
/// added to the type without this failing to compile, which is the point at
/// which the place that has to learn about it announces itself. Without this
/// dispatch every line of a harness module is unreachable code — a resident
/// launched as one would silently run the other.
fn start_harness(
    harness: proto::harness::Harness,
    args: &harness::StartArgs,
) -> Result<harness::Started, harness::StartFailure> {
    match harness {
        proto::harness::Harness::ClaudeCode => harness::claude::start(args),
        proto::harness::Harness::Codex => harness::codex::session::start(args),
    }
}

/// What this process's command line says a harness needs to start.
///
/// Its own function so a test can read it. Inline in `main` it was only
/// reachable by starting a harness, and a field that never made the crossing —
/// which is what a chosen model looks like when it silently reverts to the
/// harness's default — would look exactly like a harness that ignored it.
/// The opening prompt, from whichever of the three ways it was handed over.
///
/// Ordered most private first. A credential lives on a tmpfs the manager
/// created for this unit alone; a file is 0600 and unlinked on read; argv is
/// readable by anything running as this user and is only still here so a
/// launcher that predates this shim keeps working.
///
/// A named source that cannot be read is an error rather than a silent
/// absence. A resident started with no words to say looks exactly like one
/// whose operator sent an empty message, and the two want completely
/// different responses.
fn opening_prompt(args: &Args) -> anyhow::Result<Option<String>> {
    if let Some(name) = &args.prompt_credential {
        let dir = std::env::var("CREDENTIALS_DIRECTORY").map_err(|_| {
            anyhow::anyhow!(
                "--prompt-credential {name} was given but this process has no                  CREDENTIALS_DIRECTORY; the unit is missing its LoadCredential="
            )
        })?;
        let path = std::path::Path::new(&dir).join(name);
        return Ok(Some(std::fs::read_to_string(&path).map_err(|e| {
            anyhow::anyhow!(
                "could not read the prompt credential at {}: {e}",
                path.display()
            )
        })?));
    }
    if let Some(path) = &args.prompt_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("could not read the prompt at {}: {e}", path.display()))?;
        // Best-effort: the words are already in this process's memory, and
        // failing the launch because a temporary file outlived its purpose
        // would trade a working session for tidiness.
        if let Err(err) = std::fs::remove_file(path) {
            tracing::warn!(path = %path.display(), error = %err, "the prompt file could not be removed after reading");
        }
        return Ok(Some(text));
    }
    Ok(args.prompt.clone())
}

fn start_args_for(
    args: &Args,
    prompt: Option<String>,
    mcp_enabled: bool,
    claude_correlated_echo_acceptance_enabled: bool,
) -> anyhow::Result<harness::StartArgs> {
    Ok(harness::StartArgs {
        model_id: args.model_id.clone(),
        dir: args.dir.clone(),
        harness_bin: args.harness_bin.clone(),
        mcp_enabled,
        claude_correlated_echo_acceptance_enabled,
        prompt,
        resume: args.resume.clone(),
        allowed_tools: args.allowed_tools.clone(),
        harness_model: args.harness_model.clone(),
        provider: args.provider.as_deref().map(provider_named).transpose()?,
        authority_generation: args.authority_generation.clone(),
        authority_revision: args.authority_revision.clone(),
    })
}

/// Takes `NOTIFY_SOCKET` out of this process's environment and returns it.
///
/// First thing in `main`, before any thread or child exists: the socket is
/// the manager's channel for this unit's main process alone, and a harness or
/// any of its tools inheriting it could report the unit ready, or stopping,
/// on the shim's behalf.
fn take_notify_socket() -> Option<std::ffi::OsString> {
    let socket = std::env::var_os("NOTIFY_SOCKET");
    // Single-threaded here, which is what makes changing the environment sound.
    std::env::remove_var("NOTIFY_SOCKET");
    socket.filter(|s| !s.is_empty())
}

/// Tells the manager this unit is up: one `READY=1` datagram from this
/// process, which is the unit's main pid. No socket means no manager is
/// waiting (a plain child, a test), which is not an error. A send that fails
/// is logged; the manager then times the start out and the launch is refused,
/// which is the answer for a resident the manager cannot hear from.
fn notify_ready(socket: Option<&std::ffi::OsStr>) {
    use std::os::unix::ffi::OsStrExt as _;
    let Some(socket) = socket else {
        return;
    };
    let sent = (|| -> std::io::Result<()> {
        let sock = std::os::unix::net::UnixDatagram::unbound()?;
        let bytes = socket.as_bytes();
        if let Some(name) = bytes.strip_prefix(b"@") {
            use std::os::linux::net::SocketAddrExt as _;
            let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
            sock.send_to_addr(b"READY=1", &addr)?;
        } else {
            sock.send_to(b"READY=1", socket)?;
        }
        Ok(())
    })();
    if let Err(err) = sent {
        tracing::warn!(error = %err, "could not tell the manager this resident is ready");
    }
}

fn main() -> anyhow::Result<()> {
    let notify_socket = take_notify_socket();
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "sudo") {
        let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        std::process::exit(harness::root_client::run(&rest));
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--mcp-bridge")
    {
        if std::env::args_os()
            .nth(2)
            .is_some_and(|arg| arg == "--help")
        {
            println!("tunel-resident --mcp-bridge\nRun the resident's restricted MCP stdio relay.");
            return Ok(());
        }
        return mcp::run_stdio_bridge();
    }
    // Diagnostics to stderr: this process is spawned with the launching
    // process's own stdout, and that stdout carries the model id `tunel-cp
    // start` prints for a caller to read.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let harness = harness_named(&args.harness)?;
    // The model id names this resident's unit everywhere else, and it becomes
    // part of the spool's file name here. It is held to the same rule the rest
    // of the control plane holds it to rather than trusted because it arrived
    // on this process's own command line.
    tunel_cp::launcher::validate_unit_name(&tunel_cp::launcher::unit_for(&args.model_id))?;

    // Read before anything else uses it, so a credential the manager failed
    // to place stops the launch here with a sentence naming the cause rather
    // than starting a session with nothing to say.
    let prompt = opening_prompt(&args)?;
    // Ready once the prompt is in hand and before the first thread or child:
    // the launch is acknowledged only for a shim that is running inside its
    // view with what it was started to say.
    notify_ready(notify_socket.as_deref());
    let (mcp_version_supported, claude_version) = match harness {
        proto::harness::Harness::Codex => (mcp::codex_mcp_supported(&args.harness_bin), None),
        proto::harness::Harness::ClaudeCode => {
            let version = mcp::claude_version(&args.harness_bin);
            (version.is_some(), version)
        }
    };
    let synthetic_relay_path = if mcp::synthetic_mcp_relay_enabled() {
        let instance = std::env::var(mcp::TEST_ONLY_MCP_RELAY_INSTANCE_ENV).map_err(|_| {
            anyhow::anyhow!("synthetic MCP relay launch has no per-launch identity")
        })?;
        Some(mcp::synthetic_relay_socket_path_for_instance(
            &args.socket,
            &args.model_id,
            &instance,
        )?)
    } else {
        None
    };
    let mcp_enabled = mcp::resident_mcp_enabled(
        harness,
        mcp_version_supported,
        mcp::synthetic_mcp_relay_enabled(),
    );
    let claude_echo_acceptance_enabled = if harness == proto::harness::Harness::ClaudeCode {
        let echo_fixture =
            std::env::var_os(mcp::TEST_ONLY_CLAUDE_ECHO_FIXTURE_ENV).map(PathBuf::from);
        mcp::claude_correlated_echo_acceptance_enabled(claude_version.as_deref())
            || mcp::synthetic_claude_correlated_echo_acceptance_enabled(
                std::path::Path::new(&args.harness_bin),
                echo_fixture.as_deref(),
                mcp::synthetic_mcp_relay_enabled(),
            )
    } else {
        false
    };
    let start_args = start_args_for(&args, prompt, mcp_enabled, claude_echo_acceptance_enabled)?;
    let link = Arc::new(Mutex::new(Link::new(&args, None)));
    if mcp_enabled {
        if let Some(path) = std::env::var_os(mcp::RELAY_SOCKET_ENV).map(PathBuf::from) {
            let listener = bind_mcp_relay(&path, synthetic_relay_path.as_deref())?;
            let waiters = Arc::clone(&link.lock().expect("link").mcp_waiters);
            serve_mcp_relay(listener, Arc::clone(&link), waiters);
        }
    }
    // Which model this resident is starting on, in the journal as well as in
    // the argv. A launch takes the harness's own default and a relaunch takes
    // whatever the operator last chose; nothing else on this side of the link
    // records which of the two just happened.
    if let Some(harness_model) = start_args.harness_model.as_deref() {
        tracing::info!(harness_model, "starting on the model the operator chose");
    }
    let started = match start_harness(harness, &start_args) {
        Ok(started) => started,
        Err(failure) => {
            // Whatever the harness had to say about why it never ran goes into
            // the resident's own trace, where the phone reads it, before this
            // process ends. Without it the model sits on the activity map as
            // `starting` with nothing anywhere saying why.
            if !failure.records.is_empty() {
                let mut link = Link::new(&args, None);
                for record in &failure.records {
                    link.send(record);
                }
                link.flush_before_exit(FINAL_DRAIN);
            }
            return Err(failure.error);
        }
    };
    let harness::Started { sink, mut source } = started;

    link.lock().expect("link").attach_sink(sink);
    // Reconnecting only when there is a record to send would leave a resident
    // that is waiting on its user unreachable for as long as it stayed quiet:
    // the socket the control plane writes chat to is registered by connecting,
    // not by tracing. So the link is kept up on its own schedule too.
    let keeper = Arc::clone(&link);
    std::thread::spawn(move || loop {
        std::thread::sleep(RECONNECT_INTERVAL);
        let mut link = keeper.lock().expect("link");
        if link.connect().is_ok() {
            let _ = link.drain();
        }
    });

    while let Some(msg) = source.next_message() {
        link.lock().expect("link").send(&msg);
    }

    let code = source.wait();
    let mut link = link.lock().expect("link");
    link.send(&ShimToCp::Exited {
        model_id: args.model_id.clone(),
        code,
    });
    link.flush_before_exit(FINAL_DRAIN);
    Ok(())
}

#[cfg(test)]
#[path = "tunel-resident/tests.rs"]
mod tests;
