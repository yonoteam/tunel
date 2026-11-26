//! The per-resident shim, which connects one resident to the control plane.
//!
//! Harness-specific code lives in `harness/`, behind two traits. This file
//! neither writes a harness's wire format nor reads its records: it forwards
//! messages, spools them when the control plane is unreachable, and redials.
//!
//! The shim is its unit's main process, so when it exits the manager stops the
//! unit's cgroup and the harness is killed with it. A shim that treated a
//! closed adapter socket as fatal would therefore kill every resident, mid-turn
//! and without a record, on every control-plane restart (a re-install performs
//! one). No connection error is fatal here. Records that cannot be delivered
//! are written to a bounded spool file, and the shim redials until the control
//! plane accepts the connection, sends `Hello` again, and sends the spooled
//! records.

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

/// The maximum size of the on-disk spool that holds trace records while the
/// control plane is unreachable.
///
/// A control-plane restart takes seconds and spools kilobytes. The cap exists
/// for a control plane that never returns: without it a running resident would
/// fill the disk the trace store shares. Eight mebibytes is roughly an hour of
/// continuous tracing at the record sizes the harness emits, far more than a
/// restart needs, small next to the store on the same disk, and small enough to
/// read the whole spool into memory once when it is drained.
const SPOOL_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// The minimum interval between redials while the control plane is
/// unreachable. It is short because chat cannot reach a resident until its
/// socket is registered again. It exists so that a control plane that never
/// returns does not cost one `connect` syscall per record.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(250);

/// How long an exiting shim keeps trying to deliver spooled records, above all
/// its final `Exited`, before it exits anyway. A restarting control plane
/// returns well inside this. One that does not return must not keep the unit
/// alive indefinitely.
const FINAL_DRAIN: Duration = Duration::from_secs(5);

/// How long the shim stays alive after delivering everything, so the control
/// plane can finish reading the connection.
///
/// A socket write returns once the kernel has buffered it, which can be well
/// before the peer reads it. The control plane identifies a connection's
/// resident by inspecting the sending process, so a shim that exits as soon as
/// its writes return can be gone by then, and everything it sent is refused.
/// That includes the record explaining why a harness could not start, the case
/// where the record matters most.
///
/// A quarter of a second is some hundreds of times the gap being covered, and
/// only a resident that has already finished waits it out. When the control
/// plane closes the connection, the wait ends at once.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(250);

/// The maximum number of resident MCP requests one shim holds awaiting a
/// response.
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

/// The cap counts distinct filesystem identities, not warning episodes. A
/// filesystem already present may replace its receipt for the shim's whole
/// lifetime.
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
    /// Set when a reader thread produced the terminal outcome. The current
    /// `Link` sends it, never the socket of a reader that may since have been
    /// replaced.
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
                // A new control-plane instance must arrive on a newer reader
                // generation. Once it is recorded, an older reader or instance
                // cannot replace it.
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

/// Outcome receipts that live as long as the harness sink, shared by every
/// reader thread a reconnect creates. Disk receipts keep only the latest
/// identity per filesystem: a newer episode or attempt replaces the older
/// entry, and a delayed older identity is refused. Receipts are held in
/// memory only, never spooled.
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

/// The shim's end of the adapter socket, with the state needed to redial and
/// resend.
struct Link {
    socket: PathBuf,
    model_id: String,
    sock: Option<UnixStream>,
    spool: Spool,
    /// The receiver of control-plane messages, passed to each connection's
    /// reader thread. It is `None` only when there is no harness, after a failed
    /// start whose trace must still be sent.
    sink: Option<Arc<dyn HarnessSink>>,
    /// Whether the current adapter connection has a reader thread. A relay
    /// call can open the connection before the harness exists, so attaching
    /// the harness must start the reader on the already-connected socket.
    reader_started: bool,
    /// Serializes whole JSON lines written by the link and by the
    /// control-plane reader thread, which both hold clones of the stream.
    adapter_write: Arc<Mutex<()>>,
    /// The earliest time of the next redial (see [`RECONNECT_INTERVAL`]).
    next_attempt: Instant,
    /// The last [`ShimToCp::HarnessModelState`] this link forwarded, resent on
    /// each new connection.
    ///
    /// The control plane holds each resident's model in memory only, so every
    /// restart of it (every deploy) clears the model from every row until the
    /// resident sends the state again. Unlike a context reading, which must be
    /// requested, this state is already held by the shim and can be resent.
    ///
    /// It is stored here rather than in a harness module because no harness
    /// module is notified of a reconnect: the `Hello` that re-registers the
    /// resident is written by [`Link::connect`], and the spool resends only
    /// records that were never delivered, not state delivered before the
    /// control plane restarted. The same code serves both harnesses.
    last_harness_model_state: Option<ShimToCp>,
    /// True while the current connection has not yet been sent
    /// `last_harness_model_state`. Set when a connection opens and cleared once
    /// the resend is written, so a failed write is retried on the next redial.
    replay_state_pending: bool,
    mcp_waiters: McpWaiters,
    /// Outcome ids accepted by this shim process, not by one socket reader. A
    /// control-plane reconnect replaces the reader while the harness sink and
    /// these deduplication sets stay alive.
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

    /// Sends one message to the control plane, or spools it. Returns nothing
    /// because an unreachable control plane must not end the harness.
    fn send(&mut self, msg: &ShimToCp) {
        // The terminal outcome is recorded before any socket write or redial,
        // so a lost acknowledgement cannot cause a second harness input.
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
        // Stored after the delivery, not before. Stored first, the connection
        // this message opens would resend the state and it would be written
        // twice on that connection. A repeated state is harmless, but this is
        // the common path, and a doubled message on every first connection
        // would confuse anyone reading the adapter traffic.
        if matches!(msg, ShimToCp::HarnessModelState { .. }) {
            self.last_harness_model_state = Some(msg.clone());
        }
    }

    /// Delivers one encoded message after everything already spooled. A record
    /// sent ahead of the spooled backlog would put the transcript out of order.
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
        // The generation is allocated before spawning, so thread scheduling
        // cannot give an older reader a newer generation than its replacement.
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

    /// Opens a connection unless one with a live peer is held, and sends
    /// `Hello` on it.
    ///
    /// The control plane binds a connection to a model on its first message,
    /// and a resident between turns has no record to send. Without `Hello` the
    /// new socket would stay unregistered, and chat to the resident would be
    /// dropped, until the harness next wrote a record.
    ///
    /// A held socket counts only if its peer is still connected. A socket whose
    /// peer has closed is otherwise discovered only by writing to it, which an
    /// idle resident never does, and the idle resident is the case the redial
    /// exists for. Without the [`peer_hung_up`] check the keeper thread in
    /// `main` would find the dead socket, return, and leave the resident
    /// unreachable for the rest of its life.
    fn connect(&mut self) -> anyhow::Result<()> {
        if let Some(sock) = self.sock.as_ref() {
            if !peer_hung_up(sock) {
                self.start_control_plane_reader();
                return Ok(());
            }
            // The control plane discarded its registration with the closed
            // connection, and this connection's reader thread has ended on EOF.
            // Dropping the socket lets the dial below run and send the `Hello`
            // that re-registers the resident.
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
        // The `Hello` message is written under the line lock as well. No reader has started
        // on a new socket yet, but one guard for every adapter write keeps the
        // invariant if connection setup changes.
        write_adapter_line(&self.adapter_write, &mut sock, &hello)?;
        // The `Hello` re-registers the resident, and the model state is resent
        // because the control plane lost it on restart. The function `drain`, which every
        // caller runs right after this, writes it after the spooled records. An
        // older state still in the spool would otherwise arrive last and
        // overwrite the resent one.
        self.replay_state_pending = self.last_harness_model_state.is_some();
        // Control-plane messages are read on their own thread so a long turn
        // never blocks them. The adapter contract has no stop message (see
        // adapter.rs), so the thread is never joined. It ends when its
        // connection closes.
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
            // The connection is unusable after a failed write. Holding it would
            // make the next write fail the same way instead of redialling.
            self.sock = None;
            self.reader_started = false;
            return Err(err.into());
        }
        Ok(())
    }

    /// Sends every spooled record, oldest first, then pending disk outcomes,
    /// the spool-overflow record and the model state.
    fn drain(&mut self) -> anyhow::Result<()> {
        if self.spool.bytes() > 0 {
            let text = self.spool.read_all()?;
            let mut sent = 0usize;
            for line in text.lines() {
                if let Err(err) = self.write_line(line) {
                    // Undelivered lines stay spooled, starting with the line
                    // whose write failed.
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
        // replacement answered the same id as `Pending`. Only the current
        // `Link` sends that terminal outcome. The keeper thread in `main`
        // drains while the harness is idle as well. A failed write leaves the receipt marked
        // pending for the next redial and drain, with no extra queue or spool.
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

    /// Resends the resident's model on a newly opened connection. See
    /// [`Link::last_harness_model_state`] for why the link resends it rather
    /// than the harness module.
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

    /// Writes a `spool_overflow` record into the trace. Without it a transcript
    /// missing dropped records would read exactly like a resident that wrote
    /// nothing in that time.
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

    /// Retries delivering the spool for up to `budget`, on exit. The last
    /// spooled message is usually `Exited`, and losing it leaves a finished
    /// resident on the activity map as though it were still working.
    fn flush_before_exit(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        while self.spool.holding() && Instant::now() < deadline {
            // The redial interval limits a shim that is producing records. This
            // loop already sleeps that interval between attempts, so it resets
            // the floor.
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
        // Under systemd the spool file is removed with the unit's private
        // tmpfs, but outside systemd nothing else removes it. The function `discard` keeps
        // a spool that still holds records, because the warning above names it.
        self.spool.discard();
        self.settle(SETTLE_TIMEOUT);
    }

    /// Waits until the control plane closes this connection, or for `budget`.
    /// See [`SETTLE_TIMEOUT`] for why the wait exists.
    ///
    /// It uses `poll`, not a read: another thread reads the inbound half of
    /// this socket, and a read here would consume an operator's message.
    /// The event `POLLRDHUP` reports the peer's close without reading from the stream.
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
/// The check is a zero-timeout `poll` that reads nothing, because another
/// thread reads the inbound half of this socket and a read here would consume
/// an operator's message. The event `POLLRDHUP` reports the peer's close without reading.
/// The events `POLLHUP`, `POLLERR` and `POLLNVAL` are reported whether or not requested,
/// and each means the connection is no longer usable.
///
/// A `poll` that fails or reports nothing counts as connected. Being wrong in
/// that direction costs one redial interval, and the opposite error would drop
/// a working connection.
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

/// Reads one connection's inbound messages and passes them to the harness
/// sink, until the connection closes.
///
/// It decodes only the adapter message. Converting it into a harness's input
/// format is the harness module's job. A link that encoded it would write one
/// harness's format to whichever harness process it held.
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

/// Writes one newline-terminated adapter line while holding the per-link lock.
/// The link and its reader thread write through cloned `UnixStream`s, and
/// without the lock their concurrent JSON lines could interleave.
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
                    // The connection is refused before any state is cloned or a
                    // handler thread is created. The waiter cap and the client
                    // cap together bound the number of requests in flight.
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

/// Parses the `--harness` word.
///
/// It deserializes through the same type the signed launch and the registry
/// use, so the accepted words are declared in one place. An unrecognised word
/// is refused rather than defaulted. Running the wrong harness against a
/// resumed session fails without any error and cannot be undone: the wrong
/// binary receives another harness's session id and writes its work where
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

/// Starts the harness this resident was launched as.
///
/// The match has no catch-all arm, so adding a third harness to the type
/// fails to compile here until its start is written.
fn start_harness(
    harness: proto::harness::Harness,
    args: &harness::StartArgs,
) -> Result<harness::Started, harness::StartFailure> {
    match harness {
        proto::harness::Harness::ClaudeCode => harness::claude::start(args),
        proto::harness::Harness::Codex => harness::codex::session::start(args),
    }
}

/// Reads the opening prompt from whichever of the three sources was given.
///
/// The sources are tried most private first. A credential is on a tmpfs the
/// manager created for this unit alone. A file is 0600 and unlinked on read.
/// The argv value is readable by every process running as this user and is
/// accepted only so that an older launcher still works.
///
/// A named source that cannot be read is an error, not an absent prompt. A
/// resident started with no prompt looks exactly like one whose operator sent
/// an empty message, and the two need different responses.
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
        // Removal is best-effort. The prompt is already in memory, and failing
        // the launch over a leftover temporary file would lose a working
        // session.
        if let Err(err) = std::fs::remove_file(path) {
            tracing::warn!(path = %path.display(), error = %err, "the prompt file could not be removed after reading");
        }
        return Ok(Some(text));
    }
    Ok(args.prompt.clone())
}

// Builds the harness start arguments from the command line. It is a separate
// function so a test can call it. Inside `main` it was reachable only by
// starting a harness, and a field lost on the way (a chosen model reverting to
// the harness's default) would look exactly like a harness ignoring it.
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

/// Removes `NOTIFY_SOCKET` from this process's environment and returns it.
///
/// The function `main` calls it first, before any thread or child exists. The socket is the
/// manager's channel for the unit's main process only, and a harness or one of
/// its tools that inherited it could report the unit ready, or stopping, in
/// the shim's place.
fn take_notify_socket() -> Option<std::ffi::OsString> {
    let socket = std::env::var_os("NOTIFY_SOCKET");
    // No other thread exists yet, so changing the environment is sound.
    std::env::remove_var("NOTIFY_SOCKET");
    socket.filter(|s| !s.is_empty())
}

/// Sends one `READY=1` datagram to the manager from this process, the unit's
/// main pid. With no socket (a plain child, a test) no manager is waiting and
/// nothing is sent. A failed send is logged. The manager then times the start
/// out and the launch is refused, which is the intended result for a resident
/// that cannot notify the manager.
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
    // Diagnostics go to stderr. This process inherits the launcher's stdout,
    // which carries the model id `tunel-cp start` prints for its caller.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let harness = harness_named(&args.harness)?;
    // The model id names this resident's unit and becomes part of the spool's
    // file name. It is validated with the control plane's unit-name rule
    // rather than trusted because it arrived on the command line.
    tunel_cp::launcher::validate_unit_name(&tunel_cp::launcher::unit_for(&args.model_id))?;

    // Read first, so a credential the manager failed to place stops the
    // launch with an error naming the cause instead of starting a session
    // with no prompt.
    let prompt = opening_prompt(&args)?;
    // Readiness is reported after the prompt is read and before the first
    // thread or child, so the launch is acknowledged only for a shim running
    // inside its unit with its prompt in hand.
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
    // Logs the starting model. A launch uses the harness's default and a
    // relaunch uses the operator's last choice, and nothing else on the shim
    // side records which of the two happened.
    if let Some(harness_model) = start_args.harness_model.as_deref() {
        tracing::info!(harness_model, "starting on the model the operator chose");
    }
    let started = match start_harness(harness, &start_args) {
        Ok(started) => started,
        Err(failure) => {
            // The harness's failure records are sent to the resident's trace,
            // which the phone reads, before this process ends. Without them the
            // row stays `starting` on the activity map with no reason shown.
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
    // The control plane registers the chat socket when the shim connects, not
    // when it sends a record. If the shim redialled only to send a record, an
    // idle resident waiting for the operator would stay unreachable. This
    // keeper thread therefore redials on a fixed interval.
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
