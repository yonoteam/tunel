//! Live connections to residents' adapter sockets, kept apart from the rest
//! of `Cp`.
//!
//! Every registered connection is tagged with an epoch, minted fresh each
//! time a model id is (re)registered. The rule this type exists to carry is
//! that **a stale connection must not retract the replacement that
//! superseded it**: a resident that is interrupted and relaunched, or whose
//! shim merely redials, can have its old connection report an exit or close
//! after the new one has already registered. Before this type, that rule was
//! a comparison repeated at each of `serve_shim`'s several touch points and
//! the registration/liveness reads scattered through the rest of the daemon;
//! here it is one method, [`Shims::drop_if_current`], and every other read
//! goes through [`Shims::is_connected`] or [`Shims::send`]. The invariant
//! that used to depend on every call site remembering the same comparison is
//! now a property `Shims` itself upholds.
//!
//! `accept` and `serve_shim` are free functions taking `&Arc<Cp>`/`&Cp` rather
//! than methods on `Shims`, for the same reason `link.rs`'s `dial_loop` and
//! `serve` are free functions: serving a connection dispatches into the
//! command layer (registry, launcher, pending approvals, trace) that a
//! connection-table type must not hold — see the lock-order note below.
//!
//! When owner lifecycle state changes, callers first take the per-resident
//! local gate and cross-process lifecycle flock, then perform short Registry
//! transactions. The Registry lock is never held while waiting on launcher or
//! socket I/O. The connection table itself is only read or changed in short
//! operations; `Shims` holds neither a Registry nor lifecycle lock.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proto::payload::{ResidentExited, ServerPayload as _, RESIDENT_EXITED};
use sha2::{Digest, Sha256};

use crate::adapter::{CpToShim, ShimToCp};
use crate::launcher::Liveness;
use crate::lifecycle;
use crate::registry::ResidentState;

use super::{Cp, OwnerHardStopIntentResolution};

/// Bounds shim writes so a wedged harness cannot hold a worker forever.
const SHIM_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Includes the configured default ordinary-trace channel ceiling plus one
/// complete protocol frame of adapter-envelope overhead. Fixed across configs
/// so an operator cannot turn an untrusted line into an unbounded allocation.
pub(crate) const MAX_ADAPTER_LINE_BYTES: usize =
    crate::store::DEFAULT_TRACE_CAP_BYTES as usize + proto::frame::MAX_FRAME_BYTES;

enum BoundedLine {
    Complete(Vec<u8>),
    TooLong(Vec<u8>),
}

fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<BoundedLine>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                None
            } else {
                Some(BoundedLine::Complete(line))
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let content_len = newline.unwrap_or(available.len());
        let room = limit.saturating_add(1).saturating_sub(line.len());
        let take = content_len.min(room);
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if take < content_len || line.len() > limit {
            return Ok(Some(BoundedLine::TooLong(line)));
        }
        if let Some(newline_at) = newline {
            debug_assert_eq!(newline_at, take);
            reader.consume(1);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(BoundedLine::Complete(line)));
        }
    }
}

/// What became of one write to a resident's shim.
///
/// `NotConnected` and `Failed` are different facts, not two spellings of
/// failure: the first says no socket is registered for this resident, the
/// second that one was and the bytes did not get through it. A caller holding
/// something the harness is blocked on has to tell them apart.
pub(crate) enum ShimWrite {
    Sent,
    NotConnected,
    Failed(anyhow::Error),
}

/// One registered connection. Writers for this socket serialize against one
/// another, while its active bit lets replacement/drop invalidate leases
/// without waiting for a possibly blocked write.
struct ShimConnection {
    epoch: u64,
    registered_at_ms: u64,
    active: AtomicBool,
    writer: Mutex<UnixStream>,
}

/// A reference to exactly one authenticated owner connection, captured under
/// the short registration-table lock. Its final active check is the send's
/// linearization point relative to replacement/drop; an invalidated lease
/// cannot be reused as the current route.
#[derive(Clone)]
pub(crate) struct ShimLease(Arc<ShimConnection>);

impl ShimLease {
    fn send(&self, msg: &CpToShim) -> ShimWrite {
        self.send_authorized_with_hook(msg, || Ok(()), || {})
    }

    pub(crate) fn is_active(&self) -> bool {
        self.0.active.load(Ordering::Acquire)
    }

    pub(crate) fn send_authorized_with_hook(
        &self,
        msg: &CpToShim,
        authorize: impl FnOnce() -> anyhow::Result<()>,
        before_write: impl FnOnce(),
    ) -> ShimWrite {
        self.send_authorized_with_hooks_and_writer(
            msg,
            authorize,
            || {
                before_write();
                Ok(())
            },
            |writer, line| writer.write_all(line).and_then(|()| writer.flush()),
        )
    }

    pub(crate) fn send_authorized_with_hooks_and_writer(
        &self,
        msg: &CpToShim,
        authorize: impl FnOnce() -> anyhow::Result<()>,
        before_write: impl FnOnce() -> anyhow::Result<()>,
        write: impl FnOnce(&mut UnixStream, &[u8]) -> io::Result<()>,
    ) -> ShimWrite {
        let line = match serialize_message(msg) {
            Ok(line) => line,
            Err(err) => return ShimWrite::Failed(err),
        };
        let mut writer = self.0.writer.lock().expect("shim writer");
        if !self.is_active() {
            return ShimWrite::NotConnected;
        }
        if let Err(err) = authorize() {
            return ShimWrite::Failed(err);
        }
        // This point is after per-connection serialization and after the
        // final authorization/invalidation check, but no global lock is held.
        // That check is the send's linearization point: a replacement/drop
        // after it orders after this admitted send; one before it fails closed.
        if let Err(error) = before_write() {
            return ShimWrite::Failed(error);
        }
        match write(&mut writer, &line) {
            Ok(()) => ShimWrite::Sent,
            Err(err) => ShimWrite::Failed(err.into()),
        }
    }
}

fn serialize_message(msg: &CpToShim) -> anyhow::Result<Vec<u8>> {
    let mut line = match msg {
        CpToShim::McpResponse { .. } => {
            crate::mcp::bounded_json_line(msg, crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES)?
        }
        _ => {
            let mut line = serde_json::to_vec(msg)?;
            line.push(b'\n');
            line
        }
    };
    if !line.ends_with(b"\n") {
        line.push(b'\n');
    }
    Ok(line)
}

/// Live shim sockets, tagged so a stale connection cannot retract a
/// replacement, plus the listener new ones arrive on.
pub(crate) struct Shims {
    /// Current connection per owner. The stamp is when it registered, which
    /// is the half of the stop-that-stays-stopped rule the lifecycle table
    /// cannot see — see `Cp::promote_if_fresh`.
    conns: Mutex<HashMap<String, Arc<ShimConnection>>>,
    epoch: AtomicU64,
    /// Bound by daemon construction; absent for one-shot operator commands.
    listener: Mutex<Option<UnixListener>>,
}

impl Shims {
    pub(crate) fn new(listener: Option<UnixListener>) -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            epoch: AtomicU64::new(0),
            listener: Mutex::new(listener),
        }
    }

    pub(crate) fn bind(&self, listener: UnixListener) {
        let mut current = self.listener.lock().expect("shim listener");
        assert!(current.is_none(), "adapter listener bound twice");
        *current = Some(listener);
    }

    /// Whether this daemon bound an adapter listener. `false` for a `Cp`
    /// opened for a one-shot command, which cannot serve residents.
    pub(crate) fn is_bound(&self) -> bool {
        self.listener.lock().expect("shim listener").is_some()
    }

    /// A fresh epoch, unique for the lifetime of this `Shims`.
    fn next_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Registers a connection for `model_id` under a fresh epoch, returning
    /// it so the caller can tag messages it reads from the same connection.
    ///
    /// Stamps the moment it registered, from the same clock the registry
    /// stamps `state_since` with — the two are only comparable because they
    /// are the same clock.
    pub(crate) fn register(&self, model_id: &str, sock: UnixStream) -> u64 {
        let mut conns = self.conns.lock().expect("shims");
        // Mint while holding the table lock so two racing registrations cannot
        // insert an older epoch after a newer one and make a stale route current.
        let epoch = self.next_epoch();
        let connection = Arc::new(ShimConnection {
            epoch,
            registered_at_ms: proto::frame::now_ms(),
            active: AtomicBool::new(true),
            writer: Mutex::new(sock),
        });
        // Invalidation is the replacement linearization point for any sender
        // already holding the old lease. Only after it is inactive does this
        // new connection become the table's current route.
        if let Some(previous) = conns.get(model_id) {
            previous.active.store(false, Ordering::Release);
        }
        conns.insert(model_id.to_string(), connection);
        epoch
    }

    /// When the connection registered under `epoch` for `model_id` registered,
    /// or `None` if that is no longer the registered connection.
    ///
    /// Non-destructive, unlike [`Shims::drop_if_current`], because the caller
    /// asking this is deciding whether to believe a message and the connection
    /// goes on living either way.
    pub(crate) fn registered_at(&self, model_id: &str, epoch: u64) -> Option<u64> {
        self.conns
            .lock()
            .expect("shims")
            .get(model_id)
            .filter(|connection| {
                connection.epoch == epoch && connection.active.load(Ordering::Acquire)
            })
            .map(|connection| connection.registered_at_ms)
    }

    pub(crate) fn current_epoch(&self, model_id: &str) -> Option<u64> {
        self.conns
            .lock()
            .expect("shims")
            .get(model_id)
            .filter(|connection| connection.active.load(Ordering::Acquire))
            .map(|connection| connection.epoch)
    }

    /// Whether a shim is currently registered for `model_id`. Read wherever a
    /// connected shim is stronger evidence than a record or a launcher probe
    /// — a forget refusal, a reconciliation pass, a lost-connection handler
    /// re-checking after a registry write it did not hold the lock through.
    pub(crate) fn is_connected(&self, model_id: &str) -> bool {
        self.conns
            .lock()
            .expect("shims")
            .get(model_id)
            .is_some_and(|connection| connection.active.load(Ordering::Acquire))
    }

    /// Removes `model_id`'s registered connection only if `epoch` is `None`
    /// (the caller was never tracking one) or matches the epoch currently
    /// registered, and reports whether it did. This is the epoch rule in
    /// full: a connection whose epoch no longer matches — because a
    /// replacement has already registered under the same model id — must not
    /// retract that replacement, whether the stale connection is reporting
    /// its own exit or merely closing.
    pub(crate) fn drop_if_current(&self, model_id: &str, epoch: Option<u64>) -> bool {
        let mut conns = self.conns.lock().expect("shims");
        let current =
            epoch.is_none() || conns.get(model_id).map(|connection| connection.epoch) == epoch;
        if current {
            if let Some(connection) = conns.get(model_id) {
                connection.active.store(false, Ordering::Release);
            }
            conns.remove(model_id);
        }
        current
    }

    /// Writes one message to a resident's shim. Clones the socket before its
    /// bounded blocking write so one wedged harness cannot hold the
    /// connection table and block registration or cleanup.
    pub(crate) fn send(&self, model_id: &str, msg: &CpToShim) -> ShimWrite {
        let Some(lease) = self.lease_current(model_id) else {
            return ShimWrite::NotConnected;
        };
        lease.send(msg)
    }

    fn lease_current(&self, model_id: &str) -> Option<ShimLease> {
        self.conns
            .lock()
            .expect("shims")
            .get(model_id)
            .filter(|connection| connection.active.load(Ordering::Acquire))
            .cloned()
            .map(ShimLease)
    }

    /// Captures the exact currently registered connection under the short
    /// table lock. The lease's per-connection active check orders its later
    /// write against replacement/drop without keeping this global table locked.
    pub(crate) fn lease_if_epoch(&self, owner_id: &str, expected_epoch: u64) -> Option<ShimLease> {
        self.conns
            .lock()
            .expect("shims")
            .get(owner_id)
            .filter(|connection| {
                connection.epoch == expected_epoch && connection.active.load(Ordering::Acquire)
            })
            .cloned()
            .map(ShimLease)
    }

    /// Sets a write timeout on the socket currently registered for
    /// `model_id`, for a test standing in for a harness that has stopped
    /// reading its socket. Test-only: production binds the same kind of
    /// bound in `serve_shim`, on connect, and never touches it again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_write_timeout_for_test(&self, model_id: &str, timeout: Duration) {
        let connection = self.conns.lock().expect("shims").get(model_id).cloned();
        if let Some(connection) = connection {
            connection
                .writer
                .lock()
                .expect("shim writer")
                .set_write_timeout(Some(timeout))
                .expect("write timeout");
        }
    }
}

/// Runs the adapter accept loop until shutdown. A no-op on a `Cp` with no
/// bound listener — a one-shot command opened through `Cp::open`.
pub(crate) fn accept(cp: &Arc<Cp>) {
    let listener = {
        let listener = cp.shims.listener.lock().expect("shim listener");
        let Some(listener) = listener.as_ref() else {
            return;
        };
        match listener.try_clone() {
            Ok(listener) => listener,
            Err(error) => {
                tracing::error!(error = %error, "could not clone resident adapter listener");
                return;
            }
        }
    };
    for stream in listener.incoming() {
        if cp.stopping() {
            return;
        }
        let Ok(stream) = stream else { continue };
        let me = cp.clone();
        std::thread::spawn(move || serve_shim(&me, stream));
    }
}

/// The most a native event's metadata may serialize to: everything in the
/// envelope except a record's body. The identifiers and a child's `label` and
/// `name` reach `native.json` and the activity map, so they stay fenced. A
/// record body is not fenced here: the line it came on is already bounded by
/// `MAX_ADAPTER_LINE_BYTES`, and the outbox stores it whole, sends it in parts
/// and replaces it with a marker past `MAX_CHUNKED_BYTES`, as it does for the
/// owner's own records.
const MAX_NATIVE_METADATA_BYTES: usize = 2 * proto::frame::MAX_FRAME_BYTES;

/// Which bound a native event broke, by how much, and what the event was.
struct NativeExcess {
    bound: &'static str,
    limit: usize,
    size: usize,
    /// `child`, or the record's kind as the outbox names it in its own logs,
    /// so a refusal is found by the same journal query as a split record.
    event: String,
}

/// `None` when the event's metadata fits its bound. A record is measured with
/// its body replaced by `null`; any other event is measured whole. A size that
/// cannot be measured is reported as exceeding, as before.
fn native_event_excess(envelope: &crate::native::NativeEventEnvelope) -> Option<NativeExcess> {
    use crate::native::{NativeEventEnvelope, NativeEventKind};
    let (event, size) = match &envelope.event {
        NativeEventKind::Record { record } => (
            super::outbox::record_kind(record),
            serde_json::to_vec(&NativeEventEnvelope {
                harness_session_id: envelope.harness_session_id.clone(),
                native_agent_id: envelope.native_agent_id.clone(),
                native_generation: envelope.native_generation,
                source_cursor: envelope.source_cursor,
                event: NativeEventKind::Record {
                    record: serde_json::Value::Null,
                },
            }),
        ),
        NativeEventKind::Child { .. } => ("child".to_string(), serde_json::to_vec(envelope)),
    };
    let size = size.map_or(usize::MAX, |bytes| bytes.len());
    (size > MAX_NATIVE_METADATA_BYTES).then_some(NativeExcess {
        bound: "native metadata",
        limit: MAX_NATIVE_METADATA_BYTES,
        size,
        event,
    })
}

/// How much of a refused event's `native_agent_id` the journal line keeps.
/// The id is untrusted and is often the very field that broke the bound, so
/// printed whole it could be most of a line `MAX_ADAPTER_LINE_BYTES` allows.
const MAX_LOGGED_AGENT_ID_CHARS: usize = 64;

/// The journal line for a refused native event: the event type and size on
/// both, the owner and bound only once the peer is bound to it. The child's
/// id is cut to a prefix, with its full length beside it.
fn log_native_refusal(
    owner: Option<&str>,
    envelope: &crate::native::NativeEventEnvelope,
    excess: &NativeExcess,
) {
    match owner {
        Some(model_id) => tracing::warn!(
            model_id = %model_id,
            native_agent_id = %envelope
                .native_agent_id
                .chars()
                .take(MAX_LOGGED_AGENT_ID_CHARS)
                .collect::<String>(),
            native_agent_id_bytes = envelope.native_agent_id.len(),
            event = %excess.event,
            bound = excess.bound,
            limit_bytes = excess.limit,
            size_bytes = excess.size,
            "a native event exceeded its byte bound; that record was refused"
        ),
        None => tracing::warn!(
            event = %excess.event,
            size_bytes = excess.size,
            "oversized unauthenticated native envelope refused"
        ),
    }
}

/// Serves one shim to EOF. Kernel peer identity plus launcher verification
/// binds its first claimed model; otherwise same-UID residents could forge
/// another resident's trace or exit.
fn serve_shim(cp: &Arc<Cp>, stream: UnixStream) {
    // Read kernel peer identity before believing caller-controlled messages.
    let peer = match crate::launcher::Peer::of(&stream) {
        Ok(peer) => peer,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "a connection on the adapter socket could not be identified; refused"
            );
            return;
        }
    };
    let Ok(dup) = stream.try_clone() else { return };
    let mut bound: Option<String> = None;
    let mut epoch: Option<u64> = None;
    let mut promoted = false;
    let mut reader = BufReader::new(dup);
    loop {
        let line = match read_bounded_line(&mut reader, MAX_ADAPTER_LINE_BYTES) {
            Ok(Some(BoundedLine::Complete(line))) => line,
            Ok(Some(BoundedLine::TooLong(prefix))) => {
                if let Some(owner) = bound.as_deref() {
                    tracing::warn!(
                        model_id = owner,
                        limit_bytes = MAX_ADAPTER_LINE_BYTES,
                        read_bytes = prefix.len(),
                        "an adapter line exceeded the line bound; the connection was closed"
                    );
                    let digest = Sha256::digest(&prefix);
                    let short_hash = digest[..8]
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>();
                    let _ = cp.record_trace(
                        owner,
                        serde_json::json!({
                            "type": "native_adapter_refused",
                            "reason": "adapter line exceeded the fixed byte limit",
                            "prefix_sha256_64": short_hash,
                        }),
                    );
                } else {
                    tracing::warn!("oversized unauthenticated adapter line refused");
                }
                // The reader stops one byte past the bound and leaves the rest
                // of the line unread, so the next read would start mid-line:
                // framing is lost and the connection cannot go on. A bound
                // peer must reach the epoch-safe unregister below; otherwise
                // the retained writer keeps its dead socket alive.
                break;
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(error = %error, "could not read resident adapter line");
                break;
            }
        };
        let Ok(msg) = serde_json::from_slice::<ShimToCp>(&line) else {
            if bound.is_none() {
                tracing::warn!("unparseable first line from an unauthenticated resident shim");
            }
            continue;
        };
        if let ShimToCp::NativeEvent { model_id, envelope } = &msg {
            if let Some(excess) = native_event_excess(envelope) {
                let owner =
                    (bound.as_deref() == Some(model_id.as_str())).then_some(model_id.as_str());
                log_native_refusal(owner, envelope, &excess);
                if owner.is_some() {
                    let _ = cp.record_trace(
                        model_id,
                        serde_json::json!({
                            "type": "native_adapter_refused",
                            "reason": "native event metadata exceeded the fixed byte limit",
                        }),
                    );
                }
                // An unauthenticated peer that opens with an oversized event
                // gets no further reading: hang up.
                if bound.is_none() {
                    break;
                }
                // Once bound, the line parsed, so framing is intact: refuse
                // this one record and go on reading. Hanging up here made the
                // shim redial, and each close read as the resident ending.
                continue;
            }
        }
        match &bound {
            Some(owner) if owner != msg.model_id() => {
                tracing::warn!(
                    bound = %owner,
                    claimed = %msg.model_id(),
                    "a resident shim named another model; message rejected"
                );
                continue;
            }
            Some(_) => {}
            None => {
                let model_id = msg.model_id().to_string();
                if let Err(err) = cp.launcher.verify_peer(&model_id, peer) {
                    // Log claimed and kernel-observed identities, then drop
                    // the connection because it cannot speak for this model.
                    tracing::warn!(
                        claimed = %model_id,
                        peer_pid = peer.pid,
                        peer_uid = peer.uid,
                        reason = %err,
                        "a connection on the adapter socket claimed a resident it does not belong to; refused"
                    );
                    // Expose only safe refusal detail on the activity map.
                    cp.note_refused_connection(&model_id);
                    return;
                }
                if let ShimToCp::NativeEvent { envelope, .. } = &msg {
                    if let Err(error) = cp.validate_native_ancestry(&model_id, envelope) {
                        tracing::warn!(
                            model_id,
                            reason = %error,
                            "a first native event failed ancestry validation; refused before registration"
                        );
                        return;
                    }
                }
                if let Ok(dup) = stream.try_clone() {
                    // Bound replies so a stuck forwarder cannot hang this thread.
                    let _ = dup.set_write_timeout(Some(SHIM_WRITE_TIMEOUT));
                    epoch = Some(cp.shims.register(&model_id, dup));
                }
                bound = Some(model_id);
            }
        }
        if let ShimToCp::NativeEvent { model_id, envelope } = &msg {
            if let Err(error) = cp.validate_native_envelope(model_id, envelope, epoch) {
                tracing::warn!(
                    model_id,
                    reason = %error,
                    "a native event did not match its authenticated owner session; refused"
                );
                continue;
            }
        }
        // Any harness message promotes `Starting` once. `Hello` proves only
        // that the shim, not the harness, could start. `SessionStarted` is the
        // exception to doing that here: its dedicated handler writes the
        // session id and promotes in one registry transaction. Publishing
        // `Running` first leaves a real interval in which an interrupt sees
        // no session to relaunch and turns the requested restart into a stop.
        let session_started = matches!(&msg, ShimToCp::SessionStarted { .. });
        let first_harness_message =
            !promoted && !matches!(&msg, ShimToCp::Hello { .. } | ShimToCp::NativeEvent { .. });
        if first_harness_message && !session_started {
            promoted = true;
            let model_id = msg.model_id().to_string();
            // Through the registration-time rule, not straight at the table: a
            // process a stop has already killed can still have a message
            // buffered on this socket, and believing it would undo the stop.
            let promote = cp.promote_if_fresh(&model_id, epoch);
            match promote {
                // Out of `Starting`, and only out of `Starting`: it is the
                // one of the five states this event lifts that a live
                // harness cannot be sitting in. Outside the registry
                // transaction, because releasing a request writes the
                // mirror.
                Ok(Some((ResidentState::Starting, stamped))) => {
                    cp.drop_pending_approvals_asked_before(&model_id, stamped);
                }
                // Nothing moved — a resident that was already running, which
                // is every redial onto a healthy record — or it moved out of
                // a state whose harness may be the one that asked. See
                // `drop_pending_approvals_asked_before` for why the other
                // four release nothing.
                Ok(Some(_)) | Ok(None) => {}
                Err(err) => tracing::warn!(error = %err, "could not mark a resident running"),
            }
            // A harness speaking owes the trace nothing itself — the pick-up
            // and the resume are marked by the `Launched` that ordered them,
            // which is the only transition that can tell one from the other.
            // But the process that ordered it is often not this one: the
            // operator's own `tunel-cp resume` writes the obligation and exits
            // before the harness it launched ever connects. So the first
            // message on a connection is the daemon's first chance to pay a
            // debt somebody else recorded, and the drain runs here rather than
            // leaving it to a reconciliation pass up to an interval away.
            //
            // **Before this message is handled, and that is load bearing.** The
            // other debt a `tunel-cp resume` records is the conversation the
            // operator had at the keyboard, and this is the first record the
            // relaunched harness will put in the same channel. Drained here, the
            // held period is filed under the words that ended it; drained after,
            // it arrives on top of the session that resumed.
            //
            // Cheap and a no-op in the common case: it reads the record's own
            // queue, never the trace, and reaches a transcript only for a record
            // whose pick-up is still outstanding.
            cp.drain_owed(&model_id);
        }
        match cp.on_shim_message(msg, epoch, first_harness_message && session_started) {
            Ok(()) if first_harness_message && session_started => promoted = true,
            Ok(()) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to handle a message from a resident shim")
            }
        }
    }
    // Cgroup SIGKILL sends no `Exited`; EOF must retract the dead socket.
    let (Some(model_id), Some(mine)) = (bound, epoch) else {
        return;
    };
    // Current-epoch removal makes clean and lost exit announcement single-shot;
    // replaced connections leave the replacement untouched.
    if cp.shims.drop_if_current(&model_id, Some(mine)) {
        announce_lost_resident(cp, &model_id);
        // After that handler, never inside it: it holds the model's gate around
        // its own reads and writes and the drain takes the same gate. What it
        // may have recorded — a lost shim, an unreachable unit — is owed to the
        // trace now, and so is anything the one-shot process whose kill closed
        // this connection recorded on its way out.
        cp.drain_owed(&model_id);
    }
}

/// Announces loss from connection evidence, but writes `Stopped` only after
/// launcher-confirmed death. That state enables resume and irreversible forget;
/// shim EOF alone cannot prove the harness is gone.
fn announce_lost_resident(cp: &Cp, model_id: &str) {
    announce_lost_resident_inner(cp, model_id);
    #[cfg(feature = "testing")]
    cp.lost_resident_complete_for_test(model_id);
}

/// Publishes a lost resident's end on the control channel, and pushes
/// nothing. Returns whether the record's state made the end one to announce.
///
/// The frame goes out on connection evidence alone; the push does not. A
/// connection can close under a unit that is still alive — a shim redialling
/// — and a push for each of those is a banner per redial while the resident
/// works on. The push rides the `stopped` mark the confirming transition owes
/// (`Obligation::push_exit`), whichever path or pass confirms it.
fn publish_lost_resident_exit(cp: &Cp, model_id: &str, state: ResidentState) -> bool {
    if matches!(
        state,
        ResidentState::Starting | ResidentState::HandingOff | ResidentState::HandedOff
    ) {
        return false;
    }
    // This end was read from a connection closing, so no code was ever
    // reported. That is what [`ResidentExited::code`] is an `Option` for, and
    // the null it writes is the fact itself: `0` is the one number that would
    // say the opposite — a harness that finished cleanly.
    if let Err(err) = cp.publish(super::frame(
        "control",
        Some(model_id),
        RESIDENT_EXITED,
        ResidentExited {
            model_id: model_id.to_string(),
            code: None,
        }
        .to_body(),
    )) {
        tracing::warn!(model_id, error = %err, "a resident's end could not be published");
    }
    true
}

fn announce_lost_resident_inner(cp: &Cp, model_id: &str) {
    // The gate handles local races; pre-kill registry intent orders this
    // handler against handoff/interrupt running in one-shot CLI processes.
    let gate = cp.stop_gate(model_id);
    let (rec, gone_committed) = {
        let _settling = gate.lock().expect("settle gate");
        let _lifecycle = match cp.resident_lifecycle_lock(model_id) {
            Ok(lock) => lock,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "a resident's connection ended but its lifecycle claim could not be acquired"
                );
                return;
            }
        };

        // Never nest shim then registry locks. A replacement connection is
        // newer liveness evidence than the closing connection.
        if cp.shims.is_connected(model_id) {
            return;
        }
        let rec = match cp
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
        {
            Ok(Some(rec)) => rec,
            // Forgotten while this waited. Nothing left to say it about.
            Ok(None) => return,
            // Registry failure is not a resident state; mutate nothing.
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "a resident's connection ended and its record could not be read; \
                     its end was neither recorded nor announced"
                );
                return;
            }
        };
        let resolution = match cp.reconcile_owner_hard_stop_intent_locked(model_id) {
            Ok(resolution) => resolution,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "a resident's durable hard Stop intent could not be resolved before EOF handling"
                );
                return;
            }
        };
        match resolution {
            OwnerHardStopIntentResolution::NoIntent => (rec, false),
            OwnerHardStopIntentResolution::GoneCommitted => (rec, true),
            OwnerHardStopIntentResolution::Handled => return,
        }
    };
    if gone_committed {
        // The exact Gone intent commit already released pending approvals and
        // wrote the operator outcome. This is still the first EOF checkpoint,
        // so preserve the ordinary null-code announcement when the prior
        // lifecycle state was eligible, then do not apply generic ShimLost.
        publish_lost_resident_exit(cp, model_id, rec.state);
        return;
    }
    // A handoff's kill is what closed this connection, and nothing else
    // here will report it. `handoff` runs in a one-shot CLI process, whose
    // own copy of the pending map is a build-time snapshot it does not own
    // and does not write, so the drop beside its kill reaches nothing that
    // outlives it; and the early return below means the `Gone` drop at the
    // end of this handler is never reached either. Left in place, the
    // entries are found by the sweep fifteen minutes later, which writes
    // `expired` into the transcript — a resident that was killed recorded
    // as one the operator was merely away from.
    //
    // Only the handoff states, not `Starting`: a handover is a kill with
    // nothing coming back, so the close of this connection is the last
    // thing that will ever be said about that harness. A `Starting` record
    // whose shim closed may simply be redialling into a launch that is
    // still coming up, and a restart declaration's kill *does* have
    // something coming back — a new harness, whose first message releases
    // what the old one was holding. See
    // `drop_pending_approvals_asked_before`.
    if matches!(
        rec.state,
        ResidentState::HandingOff | ResidentState::HandedOff
    ) {
        cp.drop_pending_approvals(model_id);
    }
    // `Starting` may be an initial launch or a replacement, and the two
    // handoff states record an intentional transfer whose kill closes this
    // very connection; none of them is a session ending under the user.
    // `Stopped` must still announce.
    if !publish_lost_resident_exit(cp, model_id, rec.state) {
        return;
    }

    // Only positive launcher evidence permits `Stopped`, which authorizes
    // resume and irreversible removal. Death that cannot be read is its own
    // state, and the phone offers a stop from it.
    let liveness = cp.liveness_after_close(&rec.unit);
    #[cfg(feature = "testing")]
    cp.lost_resident_after_probe_for_test(model_id);
    if liveness != Liveness::Gone {
        tracing::warn!(
            model_id,
            unit = %rec.unit,
            observed = ?liveness,
            "a resident's connection ended and its unit was not confirmed gone"
        );
    }
    // Do not hold the gate across polling; reacquire and re-read newer state.
    let _settling = gate.lock().expect("settle gate");
    let _lifecycle = match cp.resident_lifecycle_lock(model_id) {
        Ok(lock) => lock,
        Err(err) => {
            tracing::warn!(
                model_id,
                error = %err,
                "a resident's connection ended but its lifecycle claim could not be reacquired"
            );
            return;
        }
    };
    // A replacement shim connected during polling overrides the old verdict.
    if cp.shims.is_connected(model_id) {
        return;
    }
    match cp.reconcile_owner_hard_stop_intent_locked(model_id) {
        Ok(OwnerHardStopIntentResolution::NoIntent) => {}
        Ok(
            OwnerHardStopIntentResolution::Handled | OwnerHardStopIntentResolution::GoneCommitted,
        ) => return,
        Err(err) => {
            tracing::warn!(
                model_id,
                error = %err,
                "a resident's durable hard Stop intent could not be resolved after EOF polling"
            );
            return;
        }
    }
    let unchanged = cp.registry.with(|registry| {
        Ok(registry.get(model_id).is_some_and(|current| {
            current.state == rec.state && current.state_since == rec.state_since
        }))
    });
    if !matches!(unchanged, Ok(true)) {
        return;
    }
    // Only a unit positively gone releases what it was waiting on. A shim
    // that closed while its unit is still there may be redialling, and its
    // harness is still blocked on an answer this control plane can deliver
    // once the new connection lands.
    if liveness == Liveness::Gone {
        cp.drop_pending_approvals(model_id);
    }
    let confirmed_gone = liveness == Liveness::Gone;
    let event = lifecycle::Event::ShimLost { liveness };
    let wrote = if confirmed_gone {
        cp.apply_confirmed_owner_outcome(
            model_id,
            &event,
            crate::native::NativeOwnerLifecycleOutcome::Failed,
        )
        .map(|_| ())
    } else {
        cp.registry
            .with(|registry| registry.apply(model_id, &event).map(|_| ()))
    };
    if let Err(err) = wrote {
        tracing::warn!(
            model_id,
            error = %err,
            "a resident is gone but its record could not be corrected"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        log_native_refusal, native_event_excess, read_bounded_line, BoundedLine, ShimWrite, Shims,
        MAX_ADAPTER_LINE_BYTES, MAX_LOGGED_AGENT_ID_CHARS,
    };
    use crate::adapter::{CpToShim, McpResponse};
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::net::UnixStream;

    struct StreamingLine {
        prefix: &'static [u8],
        limit: usize,
        position: usize,
    }

    impl Read for StreamingLine {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            if output.is_empty() {
                return Ok(0);
            }
            let count = output.len().min(8192);
            for (offset, byte) in output[..count].iter_mut().enumerate() {
                let position = self.position + offset;
                *byte = if position < self.prefix.len() {
                    self.prefix[position]
                } else if position <= self.limit {
                    b'x'
                } else {
                    b'\n'
                };
            }
            self.position += count;
            Ok(count)
        }
    }

    /// What `log_native_refusal` writes for `envelope`, bound to `owner` or
    /// not, captured by a subscriber scoped to this thread.
    fn refusal_log(owner: Option<&str>, envelope: &crate::native::NativeEventEnvelope) -> String {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || CapturedLog(writer.clone()))
            .finish();
        let excess = native_event_excess(envelope).expect("the event exceeds its bound");
        tracing::subscriber::with_default(subscriber, || {
            log_native_refusal(owner, envelope, &excess)
        });
        let bytes = buffer.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A refusal is found in the journal by what was refused and how large it
    /// was, whether or not the peer had been bound yet.
    #[test]
    fn a_native_refusal_logs_its_event_type_and_size_bound_or_not() {
        use crate::native::{NativeEventEnvelope, NativeEventKind};
        use proto::payload::NativeState;
        let agent = "x".repeat(2 * proto::frame::MAX_FRAME_BYTES + 1);
        let envelope = |event| NativeEventEnvelope {
            harness_session_id: "session-a".into(),
            native_agent_id: agent.clone(),
            native_generation: None,
            source_cursor: 1,
            event,
        };
        let record = envelope(NativeEventKind::Record {
            record: json!({"method": "item/completed"}),
        });
        let child = envelope(NativeEventKind::Child {
            parent: None,
            label: None,
            name: None,
            state: NativeState::Running,
        });
        let size = native_event_excess(&record).unwrap().size;
        for owner in [Some("m1"), None] {
            let line = refusal_log(owner, &record);
            assert!(
                line.contains("event=item/completed"),
                "{owner:?}: {line:.300}"
            );
            assert!(
                line.contains(&format!("size_bytes={size}")),
                "{owner:?}: {line:.300}"
            );
            let line = refusal_log(owner, &child);
            assert!(line.contains("event=child"), "{owner:?}: {line:.300}");
        }
    }

    /// An oversized child id is logged as a prefix cut on a character
    /// boundary, with its full byte length, never whole.
    ///
    /// Mutation: log `native_agent_id` whole again. Run: the length assertion
    /// fails.
    #[test]
    fn a_native_refusal_logs_an_oversized_agent_id_cut() {
        use crate::native::{NativeEventEnvelope, NativeEventKind};
        // Two bytes a character, so a cut by bytes would land mid-character.
        let agent = "é".repeat(proto::frame::MAX_FRAME_BYTES + 1);
        let envelope = NativeEventEnvelope {
            harness_session_id: "session-a".into(),
            native_agent_id: agent.clone(),
            native_generation: None,
            source_cursor: 1,
            event: NativeEventKind::Record {
                record: json!({"method": "item/completed"}),
            },
        };
        let line = refusal_log(Some("m1"), &envelope);
        assert!(
            line.len() < 4096,
            "the line carried the id whole: {} bytes",
            line.len()
        );
        let prefix = "é".repeat(MAX_LOGGED_AGENT_ID_CHARS);
        assert!(
            line.contains(&format!("native_agent_id={prefix} ")),
            "{line:.400}"
        );
        assert!(
            line.contains(&format!("native_agent_id_bytes={}", agent.len())),
            "{line:.400}"
        );
    }

    #[test]
    fn oversized_native_event_is_bounded_before_deserialization() {
        let prefix =
            br#"{"op":"native_event","model_id":"owner","envelope":{"native_agent_id":"child"}"#;
        let source = StreamingLine {
            prefix,
            limit: MAX_ADAPTER_LINE_BYTES,
            position: 0,
        };
        let mut reader = BufReader::with_capacity(8192, source);
        let line = read_bounded_line(&mut reader, MAX_ADAPTER_LINE_BYTES)
            .unwrap()
            .expect("stream contains an oversized native line");
        let BoundedLine::TooLong(accumulated) = line else {
            panic!("over-limit native message was presented for deserialization")
        };
        assert_eq!(accumulated.len(), MAX_ADAPTER_LINE_BYTES + 1);
        assert!(accumulated.starts_with(prefix));
    }

    fn operation_status_line_for_len(target_len: usize) -> CpToShim {
        let mut message = CpToShim::McpResponse {
            request_id: "operation-17".into(),
            response: McpResponse::OperationStatus {
                operation_id: "operation-17".into(),
                state: json!({"state":""}),
            },
        };
        let base_len = serde_json::to_vec(&message).unwrap().len() + 1;
        let CpToShim::McpResponse {
            response: McpResponse::OperationStatus { state, .. },
            ..
        } = &mut message
        else {
            unreachable!()
        };
        *state = json!({"state":"x".repeat(target_len - base_len)});
        assert_eq!(serde_json::to_vec(&message).unwrap().len() + 1, target_len);
        message
    }

    #[test]
    fn an_over_limit_mcp_status_writes_no_adapter_bytes() {
        let (shim, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let shims = Shims::new(None);
        shims.register("resident-a", shim);
        let message = operation_status_line_for_len(crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES + 1);

        assert!(matches!(
            shims.send("resident-a", &message),
            ShimWrite::Failed(_)
        ));
        let mut byte = [0; 1];
        assert_eq!(
            peer.read(&mut byte).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "oversized MCP status wrote adapter bytes before refusal"
        );
    }

    #[test]
    fn an_at_limit_mcp_status_is_written_as_one_complete_adapter_line() {
        let (shim, peer) = UnixStream::pair().unwrap();
        let shims = Shims::new(None);
        shims.register("resident-a", shim);
        let message = operation_status_line_for_len(crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES);

        assert!(matches!(
            shims.send("resident-a", &message),
            ShimWrite::Sent
        ));
        let mut reader = BufReader::new(peer);
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).unwrap();
        assert_eq!(line.len(), crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES);
        assert_eq!(line.last(), Some(&b'\n'));
    }

    #[test]
    fn ordinary_shim_messages_are_not_given_the_mcp_response_ceiling() {
        let (shim, peer) = UnixStream::pair().unwrap();
        let shims = Shims::new(None);
        shims.register("resident-a", shim);
        let message = CpToShim::UserMessage {
            text: "x".repeat(crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES),
        };

        assert!(matches!(
            shims.send("resident-a", &message),
            ShimWrite::Sent
        ));
        let mut reader = BufReader::new(peer);
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).unwrap();
        assert!(line.len() > crate::mcp::MCP_RELAY_MAX_RESPONSE_BYTES);
    }
}
