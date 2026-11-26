//! Live connections to residents' adapter sockets, kept apart from the rest
//! of `Cp`.
//!
//! Every registered connection is tagged with an epoch, a new number assigned
//! each time a model id is registered or registered again. The rule this type
//! enforces is that **a stale connection must not remove the replacement that
//! superseded it**. When a resident is interrupted and relaunched, or its
//! shim only redials, the old connection can report an exit or close after
//! the new one has registered. The rule is implemented once, in
//! [`Shims::drop_if_current`], and every other read goes through
//! [`Shims::is_connected`] or [`Shims::send`], so no call site has to repeat
//! the epoch comparison.
//!
//! `accept` and `serve_shim` are free functions taking `&Arc<Cp>` or `&Cp`
//! rather than methods on `Shims`, for the same reason `link.rs`'s
//! `dial_loop` and `serve` are free functions: serving a connection
//! dispatches into the command layer (registry, launcher, pending approvals,
//! trace), which a connection-table type must not hold (see the lock-order
//! paragraph below).
//!
//! When an owner's lifecycle state changes, callers first take the
//! per-resident local gate and cross-process lifecycle flock, then run short
//! registry transactions. The registry lock is never held while waiting on
//! launcher or socket I/O. The connection table is only read or changed in
//! short operations, and `Shims` holds neither a registry lock nor a
//! lifecycle lock.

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

use super::{Cp, OwnerHardStopIntentResolution, LIVENESS_POLL, LOST_RESIDENT_DEADLINE};

/// The write timeout on a shim socket, so a harness that stops reading cannot
/// hold a worker forever.
const SHIM_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// The longest adapter line read: the default ceiling of an ordinary trace
/// channel plus one complete protocol frame for the adapter envelope. It does
/// not follow the configuration, so no configuration can turn an untrusted
/// line into an unbounded allocation.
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

/// The result of one write to a resident's shim.
///
/// `NotConnected` and `Failed` are different facts, not two names for one
/// failure. `NotConnected` means no socket is registered for this resident.
/// `Failed` means one was, and the bytes were not written to it. A caller
/// holding a request the harness is blocked on must distinguish them.
pub(crate) enum ShimWrite {
    Sent,
    NotConnected,
    Failed(anyhow::Error),
}

/// One registered connection. Writers to this socket serialise on its writer
/// mutex, and its `active` flag lets a replacement or drop invalidate leases
/// without waiting for a write that may be blocked.
struct ShimConnection {
    epoch: u64,
    registered_at_ms: u64,
    active: AtomicBool,
    writer: Mutex<UnixStream>,
}

/// A reference to exactly one authenticated owner connection, taken under the
/// short connection-table lock. The `active` check made under the writer
/// mutex orders the send against a replacement or drop. A lease whose
/// connection was invalidated can never send again.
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
        // The writer mutex is held while `authorize` and `before_write` run,
        // and those open registry transactions, so the writer ranks above the
        // registry.
        #[cfg(debug_assertions)]
        let _order = super::lock_order::Held::enter(
            super::lock_order::Rank::ShimWriter,
            &self.0.writer,
            None,
        );
        let mut writer = self.0.writer.lock().expect("shim writer");
        if !self.is_active() {
            return ShimWrite::NotConnected;
        }
        if let Err(err) = authorize() {
            return ShimWrite::Failed(err);
        }
        // At this point the writer mutex is held and the final `active` and
        // authorization checks have passed, but no global lock is held. Those
        // checks order the send: a replacement or drop after them takes effect
        // after this send, and one before them makes the send fail.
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

/// Live shim sockets, tagged so a stale connection cannot remove its
/// replacement, and the listener that accepts new ones.
pub(crate) struct Shims {
    /// The current connection per owner. Its registration time is the half of
    /// the rule "a stopped resident stays stopped" that the lifecycle table
    /// does not record (see `Cp::promote_if_fresh`).
    conns: Mutex<HashMap<String, Arc<ShimConnection>>>,
    epoch: AtomicU64,
    /// Set when the daemon is constructed, and absent for one-shot operator
    /// commands.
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

    /// Returns a new epoch, unique for the lifetime of this `Shims`.
    fn next_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Registers a connection for `model_id` under a fresh epoch, returning
    /// it so the caller can tag messages it reads from the same connection.
    ///
    /// Records the registration time from the clock the registry uses for
    /// `state_since`. The two times are comparable only because they come
    /// from the same clock.
    pub(crate) fn register(&self, model_id: &str, sock: UnixStream) -> u64 {
        let mut conns = self.conns.lock().expect("shims");
        // The epoch is assigned while the table lock is held, so two
        // concurrent registrations cannot insert an older epoch after a newer
        // one and make a stale connection current.
        let epoch = self.next_epoch();
        let connection = Arc::new(ShimConnection {
            epoch,
            registered_at_ms: proto::frame::now_ms(),
            active: AtomicBool::new(true),
            writer: Mutex::new(sock),
        });
        // Clearing the old connection's `active` flag orders the replacement
        // against any sender already holding the old lease. Only after that
        // does the new connection become the table's current entry.
        if let Some(previous) = conns.get(model_id) {
            previous.active.store(false, Ordering::Release);
        }
        conns.insert(model_id.to_string(), connection);
        epoch
    }

    /// Returns the registration time of the connection registered under
    /// `epoch` for `model_id`, or `None` if that is no longer the registered
    /// connection.
    ///
    /// It removes nothing, unlike [`Shims::drop_if_current`], because the
    /// caller is deciding whether to act on a message, and the connection
    /// stays registered either way.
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

    /// Whether a shim is currently registered for `model_id`. Callers read it
    /// wherever a connected shim is stronger evidence than a record or a
    /// launcher probe: a forget refusal, a reconciliation pass, or a
    /// lost-connection handler checking again after a registry write during
    /// which it did not hold the lock.
    pub(crate) fn is_connected(&self, model_id: &str) -> bool {
        self.conns
            .lock()
            .expect("shims")
            .get(model_id)
            .is_some_and(|connection| connection.active.load(Ordering::Acquire))
    }

    /// Removes `model_id`'s registered connection only if `epoch` is `None`
    /// (the caller was never tracking one) or matches the epoch currently
    /// registered, and returns whether it removed it. This is the whole epoch
    /// rule: a connection whose epoch no longer matches, because a
    /// replacement has registered under the same model id, must not remove
    /// that replacement, whether the stale connection is reporting its own
    /// exit or only closing.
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

    /// Writes one message to a resident's shim. It takes a lease on the
    /// connection before the blocking write, which has a timeout, so a
    /// harness that stops reading cannot hold the connection table and block
    /// registration or cleanup.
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

    /// Takes a lease on the currently registered connection, if its epoch is
    /// `expected_epoch`, under the short table lock. The lease's own `active`
    /// check orders its later write against a replacement or drop without
    /// keeping the table locked.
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
    /// `model_id`, for a test that stands in for a harness that has stopped
    /// reading its socket. Production sets its timeout once, in `serve_shim`
    /// on connect, and never changes it.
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

/// Runs the adapter accept loop until shutdown. It does nothing on a `Cp`
/// with no bound listener, which is a one-shot command opened through
/// `Cp::open`.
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
        if cp.shutdown.stopping() {
            return;
        }
        let Ok(stream) = stream else { continue };
        let me = cp.clone();
        std::thread::spawn(move || serve_shim(&me, stream));
    }
}

/// The maximum serialized size of a native event's metadata, which is
/// everything in the envelope except a record's body. The identifiers and a
/// child's `label` and `name` are written to `native.json` and the activity
/// map, so they are limited here. A record body is not limited here: the line
/// it arrived on is already limited by `MAX_ADAPTER_LINE_BYTES`, and the
/// outbox stores it whole, sends it in parts, and replaces it with a marker
/// above `MAX_CHUNKED_BYTES`, as for the owner's own records.
const MAX_NATIVE_METADATA_BYTES: usize = 2 * proto::frame::MAX_FRAME_BYTES;

/// The limit a native event exceeded, its size, and the kind of event.
struct NativeExcess {
    bound: &'static str,
    limit: usize,
    size: usize,
    /// `child`, or the record's kind as the outbox writes it in its own log
    /// lines, so one journal query finds both a refusal and a split record.
    event: String,
}

/// Returns `None` when the event's metadata fits its limit. A record is
/// measured with its body replaced by `null`, and any other event is measured
/// whole. A size that cannot be measured counts as exceeding the limit.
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

/// The number of characters of a refused event's `native_agent_id` that the
/// journal line keeps. The id is untrusted and is often the field that
/// exceeded the limit, so printed whole it could fill most of a line of
/// `MAX_ADAPTER_LINE_BYTES`.
const MAX_LOGGED_AGENT_ID_CHARS: usize = 64;

/// Writes the journal line for a refused native event. The line always
/// carries the event type and size, and carries the owner and limit only
/// once the peer is bound to that owner. The child's id is cut to a prefix,
/// with its full length beside it.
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

/// Serves one shim connection until EOF. The kernel's peer identity, checked
/// by the launcher, binds the connection to the first model id it claims.
/// Without that check, a resident under the same UID could forge another
/// resident's trace or exit.
fn serve_shim(cp: &Arc<Cp>, stream: UnixStream) {
    // The kernel's peer identity is read before any message from the peer is
    // acted on.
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
                // The reader stops one byte past the limit and leaves the rest
                // of the line unread, so the next read would start mid-line.
                // Framing is lost and the connection cannot continue. A bound
                // peer must reach the epoch-checked unregister below, or the
                // retained writer keeps its dead socket open.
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
                // A peer not yet bound that opens with an oversized event is
                // disconnected.
                if bound.is_none() {
                    break;
                }
                // For a bound peer the line parsed, so framing is intact. Only
                // this record is refused and reading continues. Disconnecting
                // would make the shim redial, and each close would be reported
                // as the resident ending.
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
                    // Logs the claimed and the kernel-observed identities, then
                    // drops the connection, because it may not act for this
                    // model.
                    tracing::warn!(
                        claimed = %model_id,
                        peer_pid = peer.pid,
                        peer_uid = peer.uid,
                        reason = %err,
                        "a connection on the adapter socket claimed a resident it does not belong to; refused"
                    );
                    // The activity map shows only the refusal, not the peer's
                    // identity details.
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
                    // A write timeout, so a forwarder that stops reading cannot
                    // block this thread.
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
        // The first harness message on a connection promotes `Starting`.
        // `Hello` proves only that the shim started, not the harness.
        // `SessionStarted` is not promoted here: its own handler writes the
        // session id and promotes in one registry transaction. Publishing
        // `Running` before the session id is written leaves an interval in
        // which an interrupt finds no session to relaunch and turns the
        // requested restart into a stop.
        let session_started = matches!(&msg, ShimToCp::SessionStarted { .. });
        let first_harness_message =
            !promoted && !matches!(&msg, ShimToCp::Hello { .. } | ShimToCp::NativeEvent { .. });
        if first_harness_message && !session_started {
            promoted = true;
            let model_id = msg.model_id().to_string();
            // The promotion goes through the registration-time check, not
            // directly to the registry. A process that a stop has already
            // killed can still have a message buffered on this socket, and
            // acting on it would undo the stop.
            let promote = cp.promote_if_fresh(&model_id, epoch);
            match promote {
                // Only a promotion out of `Starting` drops older pending
                // approvals: of the five states this event promotes,
                // `Starting` is the one a live harness cannot be in. The drop
                // runs outside the registry transaction, because releasing a
                // request writes the approvals mirror.
                Ok(Some((ResidentState::Starting, stamped))) => {
                    cp.drop_pending_approvals_asked_before(&model_id, stamped);
                }
                // Either nothing changed (a resident already running, which is
                // every redial onto a healthy record), or the record left a
                // state whose harness may be the one that asked.
                // `drop_pending_approvals_asked_before` explains why the other
                // four states release nothing.
                Ok(Some(_)) | Ok(None) => {}
                Err(err) => tracing::warn!(error = %err, "could not mark a resident running"),
            }
            // The first harness message needs no trace record of its own. The
            // pick-up and the resume are marked by the `Launched` transition
            // that started them, which is the only transition that can tell
            // the two apart. But that transition is often written by another
            // process: the operator's own `tunel-cp resume` records the pending
            // mark and exits before the harness it launched connects. So the
            // first message on a connection is the daemon's first chance to
            // append a mark another process recorded, and the drain runs here
            // rather than waiting up to one interval for a reconciliation pass.
            //
            // **The drain must run before this message is handled.** The other
            // pending item a `tunel-cp resume` records is the conversation the
            // operator had at the keyboard, and this message is the first
            // record the relaunched harness appends to the same channel.
            // Drained here, the held period is appended after the last record
            // of the earlier session and before the relaunched harness's first
            // record. Drained after this message, it would appear after the
            // start of the resumed session.
            //
            // In the common case the drain costs little and does nothing: it
            // reads the record's own pending queue, never the trace, and reads
            // a transcript only for a record whose pick-up import is still
            // pending.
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
    // A cgroup SIGKILL sends no `Exited`, so EOF must remove the dead
    // connection.
    let (Some(model_id), Some(mine)) = (bound, epoch) else {
        return;
    };
    // Removal only at the current epoch makes the exit announcement happen
    // once, whether the exit was clean or lost. A replaced connection leaves
    // its replacement untouched.
    if cp.shims.drop_if_current(&model_id, Some(mine)) {
        announce_lost_resident(cp, &model_id);
        // The drain runs after that handler, never inside it, because the
        // handler holds the model's gate around its reads and writes, and the
        // drain takes the same gate. The marks the handler may have recorded
        // (a lost shim, an unreachable unit) are appended to the trace now,
        // with any mark recorded by the one-shot process whose kill closed
        // this connection.
        cp.drain_owed(&model_id);
    }
}

/// Announces a lost resident on connection evidence, but writes `Stopped`
/// only after the launcher confirms the unit is gone. That state allows
/// resume and irreversible forget, and a shim EOF alone cannot prove the
/// harness is gone.
fn announce_lost_resident(cp: &Cp, model_id: &str) {
    announce_lost_resident_inner(cp, model_id);
    #[cfg(feature = "testing")]
    cp.test_hooks.lost_resident_complete(model_id);
}

/// Publishes a lost resident's end on the control channel, and sends no push
/// notification. Returns whether the record's state called for an
/// announcement.
///
/// The frame is published on connection evidence alone, but the push is not.
/// A connection can close while its unit is still alive (a shim redialling),
/// and a push for each such close would show a banner per redial while the
/// resident keeps working. The push is sent with the `stopped` mark that the
/// confirming transition records (`Obligation::push_exit`), whichever path or
/// pass confirms it.
fn publish_lost_resident_exit(cp: &Cp, model_id: &str, state: ResidentState) -> bool {
    if matches!(
        state,
        ResidentState::Starting | ResidentState::HandingOff | ResidentState::HandedOff
    ) {
        return false;
    }
    // This end was inferred from a connection closing, so no exit code was
    // reported. [`ResidentExited::code`] is an `Option` for this case, and the
    // null it writes states that fact. `0` would state the opposite, a harness
    // that finished cleanly.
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
    // The gate serialises this handler with lifecycle work in this process.
    // The intent that a handoff or interrupt writes to the registry before its
    // kill orders this handler against those operations in one-shot CLI
    // processes.
    let gate = cp.lifecycle.gate(model_id);
    let (rec, gone_committed) = {
        let settling = gate.lock();
        let claim = match settling.flock(&cp.cfg.store_dir) {
            Ok(claim) => claim,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "a resident's connection ended but its lifecycle claim could not be acquired"
                );
                return;
            }
        };

        // The shim table is not held while the registry is locked below. A
        // replacement connection is newer liveness evidence than the closing
        // one.
        if cp.shims.is_connected(model_id) {
            return;
        }
        let rec = match cp
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
        {
            Ok(Some(rec)) => rec,
            // The record was forgotten while this handler waited, so there is
            // nothing to announce.
            Ok(None) => return,
            // A registry failure says nothing about the resident's state, so
            // nothing is changed.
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
        let resolution = match cp.reconcile_owner_hard_stop_intent_locked(&claim) {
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
        // Committing the hard Stop intent as gone already dropped the pending
        // approvals and wrote the operator outcome. This is still the first
        // point after EOF, so the ordinary null-code announcement is published
        // when the earlier state calls for one, and the generic `ShimLost`
        // event is not applied.
        publish_lost_resident_exit(cp, model_id, rec.state);
        return;
    }
    // A handoff's kill closed this connection, and no other code reports it.
    // `handoff` runs in a one-shot CLI process, whose copy of the pending map
    // is a snapshot taken when it was built, which it does not own or write,
    // so the drop beside its kill changes nothing that outlives the process.
    // The early return below also skips the `Gone` drop at the end of this
    // handler. Left in place, the entries would be found by the expiry sweep
    // after `APPROVAL_EXPIRY`, which writes `expired` into the transcript and
    // so records a killed resident as one whose operator was only away.
    //
    // Only the handoff states drop here, not `Starting`. A handoff is a kill
    // with no replacement, so this connection's close is the last event for
    // that harness. A `Starting` record whose shim closed may be redialling
    // into a launch that is still starting, and a restart declaration's kill
    // has a replacement: a new harness, whose first message releases what the
    // old one was holding (see `drop_pending_approvals_asked_before`).
    if matches!(
        rec.state,
        ResidentState::HandingOff | ResidentState::HandedOff
    ) {
        cp.drop_pending_approvals(model_id);
    }
    // `Starting` may be an initial launch or a replacement, and the two
    // handoff states record an intentional transfer whose kill closes this
    // connection. None of them is a session ending unexpectedly for the
    // operator. `Stopped` must still be announced.
    if !publish_lost_resident_exit(cp, model_id, rec.state) {
        return;
    }

    // Only a positive launcher result allows `Stopped`, which authorizes
    // resume and irreversible removal. A unit whose end cannot be confirmed
    // gets its own state, `Unreachable`, from which the phone offers a stop.
    let liveness = cp.liveness_after_close(&rec.unit);
    #[cfg(feature = "testing")]
    cp.test_hooks.lost_resident_after_probe(model_id);
    if liveness != Liveness::Gone {
        tracing::warn!(
            model_id,
            unit = %rec.unit,
            observed = ?liveness,
            "a resident's connection ended and its unit was not confirmed gone"
        );
    }
    // The gate was not held across the liveness poll, so it is taken again
    // here and the state read again.
    let settling = gate.lock();
    let claim = match settling.flock(&cp.cfg.store_dir) {
        Ok(claim) => claim,
        Err(err) => {
            tracing::warn!(
                model_id,
                error = %err,
                "a resident's connection ended but its lifecycle claim could not be reacquired"
            );
            return;
        }
    };
    // A replacement shim that connected during the poll takes precedence over
    // the poll's result.
    if cp.shims.is_connected(model_id) {
        return;
    }
    match cp.reconcile_owner_hard_stop_intent_locked(&claim) {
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
    // Only a unit confirmed gone drops the approvals it was waiting on. A shim
    // that closed while its unit is still running may be redialling, and its
    // harness is still blocked on an answer this control plane can deliver
    // once the new connection registers.
    if liveness == Liveness::Gone {
        cp.drop_pending_approvals(model_id);
    }
    let confirmed_gone = liveness == Liveness::Gone;
    let event = lifecycle::Event::ShimLost { liveness };
    let wrote = if confirmed_gone {
        cp.apply_confirmed_owner_outcome(
            &claim,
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

impl Cp {
    /// Polls briefly, because a connection close may happen before systemd
    /// moves the unit from deactivating to gone, then returns the last result.
    /// A unit that is still alive and one that could not be read are
    /// different facts and lead to different states.
    fn liveness_after_close(&self, unit: &str) -> Liveness {
        let deadline = std::time::Instant::now() + LOST_RESIDENT_DEADLINE;
        loop {
            let last = self.launcher.liveness(unit);
            if last == Liveness::Gone
                || std::time::Instant::now() >= deadline
                || self.shutdown.stopping()
            {
                return last;
            }
            std::thread::sleep(LIVENESS_POLL);
        }
    }

    /// Records a refused, unverified connection claim only when the record is
    /// still `Starting` and its unit is confirmed gone. `Unknown` liveness
    /// changes nothing.
    ///
    /// The two checks here are the only evidence on which `ConnectionRefused`
    /// may be applied. The launcher probe is why they cannot run inside the
    /// registry transaction: it is a subprocess, and the file lock is the only
    /// ordering shared with one-shot CLI processes. The state check here is
    /// therefore a cheap filter that avoids the probe, and the authoritative
    /// check is the event's own `Starting` arm, evaluated under the lock. A
    /// handoff or a replacement launch written while the probe ran takes
    /// precedence, which a read followed by a separate write would not
    /// guarantee.
    pub(crate) fn note_refused_connection(&self, model_id: &str) {
        let Some(rec) = self.record(model_id) else {
            return;
        };
        if rec.state != ResidentState::Starting {
            return;
        }
        if self.launcher.liveness(&rec.unit) != Liveness::Gone {
            return;
        }
        let gate = self.lifecycle.gate(model_id);
        let wrote = {
            let local = gate.lock();
            let claim = match local.flock(&self.cfg.store_dir) {
                Ok(claim) => claim,
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "could not claim lifecycle after a refused connection");
                    return;
                }
            };
            let unchanged = self.registry.with(|registry| {
                Ok(registry.get(model_id).is_some_and(|current| {
                    current.state == ResidentState::Starting
                        && current.state_since == rec.state_since
                }))
            });
            if !matches!(unchanged, Ok(true)) {
                return;
            }
            self.apply_confirmed_owner_outcome(
                &claim,
                &lifecycle::Event::ConnectionRefused,
                crate::native::NativeOwnerLifecycleOutcome::Failed,
            )
            .map(|_| ())
        };
        if let Err(err) = wrote {
            tracing::warn!(model_id, error = %err, "could not record a refused connection");
        }
        // The refusal's explanation is carried only by the mark this queued.
        // No state word says that a launch ended because its connection claim
        // was refused rather than because the harness never connected.
        self.drain_owed(model_id);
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

    /// Returns what `log_native_refusal` writes for `envelope`, with or
    /// without a bound `owner`, captured by a subscriber scoped to this
    /// thread.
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

    /// A refusal can be found in the journal by the refused event's kind and
    /// size, whether or not the peer was bound yet.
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
        // Each character is two bytes, so a cut by bytes would land inside a
        // character.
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
