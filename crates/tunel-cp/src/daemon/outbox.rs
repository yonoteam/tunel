//! The queue of messages waiting to cross the tunnel link, kept apart from
//! the rest of `Cp`.
//!
//! `publish` holds the queue lock across the store append and sequence
//! assignment, so live frames reach the link in sequence order. That ordering
//! is the reason this type exists rather than a bare
//! `Mutex<VecDeque<CpToTun>>` on `Cp`. The store is a parameter, not a field,
//! because `commands` reads it for history and tail, and the ordering only
//! requires that the two locks are taken here, queue first.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use proto::frame::Frame;
use proto::link::CpToTun;

use crate::store::{TraceStore, MAX_CHUNKED_BYTES, MAX_DELIVER_BYTES};

/// The longest a drainer parks on an empty outbox before checking its stop
/// condition again. `publish` and `queue` wake it sooner.
const DRAIN_PARK: Duration = Duration::from_millis(250);

/// The maximum number of queued messages, which bounds memory while the link
/// is stalled. Persisted deliveries can be replayed from history after an
/// eviction. The constant is `pub`, not `pub(crate)`, because an integration
/// test outside this crate names it (`tunel_cp::daemon::OUTBOX_CAP`).
pub const OUTBOX_CAP: usize = 4096;

/// The kind of a record, for log lines in the system journal: a Codex
/// notification's `method`, else its item's type as `item:<type>`, else a
/// Claude record's `type` with its `subtype` when it has one, else `unknown`.
/// The result is at most `MAX_KIND_CHARS` characters, because the harness
/// supplies every one of these fields.
pub(crate) fn record_kind(body: &serde_json::Value) -> String {
    const MAX_KIND_CHARS: usize = 64;
    let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
    let kind = text(&body["method"])
        .or_else(|| text(&body["item"]["type"]).map(|item| format!("item:{item}")))
        .or_else(|| {
            text(&body["type"]).map(|kind| match text(&body["subtype"]) {
                Some(subtype) => format!("{kind}/{subtype}"),
                None => kind,
            })
        })
        .unwrap_or_else(|| "unknown".to_string());
    kind.chars().take(MAX_KIND_CHARS).collect()
}

pub(crate) struct Outbox {
    queue: Mutex<VecDeque<CpToTun>>,
    ready: Condvar,
    /// The number of messages discarded because the outbox was full. The log
    /// reports this count, so it shows how long a stall lasted without one
    /// line per dropped frame.
    dropped: AtomicU64,
    /// The number of messages ever pushed onto the outbox, evicted or not.
    /// Minus `dropped`, it is the number of messages the link must eventually
    /// carry (see `delivered_target`).
    queued_total: AtomicU64,
}

impl Outbox {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            dropped: AtomicU64::new(0),
            queued_total: AtomicU64::new(0),
        }
    }

    /// Appends the frame to the store, then queues it for delivery. The queue
    /// lock is held across sequence assignment and the enqueue, so live frames
    /// reach the link in sequence order.
    pub(crate) fn publish(&self, store: &TraceStore, f: Frame) -> anyhow::Result<()> {
        let mut queue = self.queue.lock().expect("outbox");
        let stamped = store.append(f)?;
        // The store keeps the full record. Above the frame ceiling the record
        // is delivered in pieces at the same sequence, and above the chunking
        // ceiling a marker is delivered at its sequence instead. Both keep
        // the delivered sequences contiguous with the store, so history and
        // live delivery agree on the record at each sequence.
        let size = serde_json::to_string(&stamped)
            .map(|s| s.len())
            .unwrap_or(usize::MAX);
        let deliver = if size > MAX_CHUNKED_BYTES {
            tracing::warn!(
                channel = %stamped.channel,
                seq = stamped.seq,
                bytes = size,
                kind = %stamped.body.as_ref().map_or_else(|| "unknown".to_string(), record_kind),
                "record too large for the link even in pieces; delivering a marker at its sequence"
            );
            vec![crate::store::oversize_marker(&stamped, size)]
        } else {
            let pieces = crate::store::split_record(&stamped, MAX_DELIVER_BYTES);
            if pieces.len() > 1 {
                tracing::info!(
                    channel = %stamped.channel,
                    seq = stamped.seq,
                    bytes = size,
                    parts = pieces.len(),
                    kind = %stamped.body.as_ref().map_or_else(|| "unknown".to_string(), record_kind),
                    "a record was sent in parts"
                );
            }
            pieces
        };
        for frame in deliver {
            Self::enqueue(
                &mut queue,
                CpToTun::Deliver {
                    channel: frame.channel.clone(),
                    frame,
                },
                &self.dropped,
                &self.queued_total,
            );
        }
        drop(queue);
        self.ready.notify_all();
        Ok(())
    }

    /// Appends a record to the store and queues nothing. It is the same append
    /// as `publish`, under the same lock and sequence assignment, without the
    /// enqueue. It returns the stamped frame, so the caller learns the
    /// record's sequence without reading the channel back.
    ///
    /// It exists for records the phone must be able to *fetch* but must not
    /// *show* unrequested: a conversation held at a keyboard and imported
    /// later, which would otherwise arrive as a flood of live frames for a
    /// screen nobody opened. When the next live frame arrives above silently
    /// appended sequences, the app's gap detection finds the missing range,
    /// so the operator sees the load-earlier marker and fetches the range only
    /// on request. Delivering the record live and not storing it are both
    /// wrong: the record must be in the store, at a real sequence, in order.
    ///
    /// It is `publish` without the delivery, not a second way to write the
    /// store, which is why it lives here rather than as a direct
    /// `store.append` call in an importer. Sequence assignment for a channel
    /// happens under this lock, so the store's order and the link's order
    /// always agree on which record is at which sequence. That holds only if
    /// every writer takes the lock, including this one, which sends nothing.
    ///
    /// The rule of one writer per channel, which `TraceStore`'s per-process
    /// sequence cache depends on, applies here unchanged. A one-shot process
    /// appending to a channel the daemon also writes would assign a sequence
    /// number the daemon has already cached. So the caller must run in the
    /// daemon, beside the other writers, for the same reason as
    /// `record_marker`.
    ///
    /// The caller is `Cp::import_held_period`, which imports a conversation
    /// held at a keyboard into the trace when the session is picked up
    /// again.
    pub(crate) fn append_silently(&self, store: &TraceStore, f: Frame) -> anyhow::Result<Frame> {
        let queue = self.queue.lock().expect("outbox");
        let stamped = store.append(f)?;
        drop(queue);
        Ok(stamped)
    }

    pub(crate) fn queue(&self, msg: CpToTun) {
        let mut queue = self.queue.lock().expect("outbox");
        Self::enqueue(&mut queue, msg, &self.dropped, &self.queued_total);
        drop(queue);
        self.ready.notify_all();
    }

    /// Queues a dictation answer, which is never stored. A queued partial is
    /// replaced only by an answer for the same device, resident and request
    /// id. Returns `false` when the cap discarded the new answer.
    pub(crate) fn dictation(&self, msg: CpToTun) -> bool {
        let mut queue = self.queue.lock().expect("outbox");
        let retained = Self::enqueue_dictation(&mut queue, msg, &self.dropped, &self.queued_total);
        drop(queue);
        self.ready.notify_all();
        retained
    }

    fn enqueue_dictation(
        queue: &mut VecDeque<CpToTun>,
        msg: CpToTun,
        dropped: &AtomicU64,
        queued: &AtomicU64,
    ) -> bool {
        if let CpToTun::Direct { device_id, frame } = &msg {
            if matches!(
                frame.kind.as_str(),
                proto::dictation::DICTATION_PARTIAL
                    | proto::dictation::DICTATION_FINAL
                    | proto::dictation::DICTATION_FAILED
            ) {
                if let Some(index) = queue.iter().position(|old| matches!(old,
                    CpToTun::Direct { device_id: old_device, frame: old_frame }
                    if old_device == device_id && old_frame.kind == proto::dictation::DICTATION_PARTIAL
                    && old_frame.model_id == frame.model_id
                    && old_frame.body.as_ref().and_then(|b| b.get("request_id")) == frame.body.as_ref().and_then(|b| b.get("request_id")))) {
                    queue.remove(index);
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Self::enqueue(queue, msg, dropped, queued)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn enqueue_dictation_for_test(queue: &mut VecDeque<CpToTun>, msg: CpToTun) -> bool {
        Self::enqueue_dictation(queue, msg, &AtomicU64::new(0), &AtomicU64::new(0))
    }

    /// Returns `true` for push notifications and time-sensitive
    /// acknowledgements, which a history replay cannot restore in time to be
    /// useful, and for any message whose loss cannot be repaired by the
    /// device asking again.
    fn must_keep(msg: &CpToTun) -> bool {
        match msg {
            CpToTun::Notify { .. } => true,
            CpToTun::Deliver { frame, .. } => {
                frame.kind == "stop_ack" || frame.kind == "launch_ack"
            }
            // Droppable, as `History` is: both answer a request the phone
            // made and will make again. A tail is what a session shows when it
            // opens, and the operator reopens a session that opens empty. An
            // outbox this full means the link is not draining, and holding
            // megabytes of trace in it would evict the stop and launch
            // acknowledgements, which cannot be requested again.
            CpToTun::History { .. } | CpToTun::Tail { .. } => false,
            // Droppable for the same reason, and must-keep would be worse than
            // wasteful. A direct answer replies to a request one device made
            // and can make again. If it were must-keep, a phone scrubbing a
            // large file would queue windows faster than a stalled link drains
            // them, and once the outbox held nothing droppable the eviction in
            // `enqueue` would fall back to index 0, discarding the stop and
            // launch acknowledgements, which cannot be requested again. A file
            // window must never displace the kill switch's ack.
            //
            // The cost: on a stalled link an answer is dropped without notice,
            // so a phone waiting for it waits forever unless the screen that
            // asked gives its request a deadline and asks again. That deadline
            // is the asking screen's responsibility, and nothing here
            // supplies it.
            CpToTun::Direct { .. } => false,
            // Droppable for the same reason, at a lower cost than the others.
            // A minted preview the link never carries leaves a descriptor held
            // by `tunneld`, which closes it when its own time window ends, and
            // a phone that received no token asks again when the operator taps
            // the file. If it were must-keep, a capability announcement could
            // evict a stop acknowledgement, and a document preview must never
            // take precedence over the kill switch.
            CpToTun::PreviewMinted { .. } => false,
            // Droppable, like a minted preview: a phone that receives no
            // answer reaches its own deadline and opens the app again.
            CpToTun::AppReady { .. } | CpToTun::AppRefused { .. } => false,
            // Must-keep, deliberately: a listener that `tunneld` is never told
            // to release would keep relaying to whatever process next binds
            // that loopback port.
            CpToTun::AppStopped { .. } => true,
        }
    }

    /// Enforces the cap by evicting the oldest droppable message, or the
    /// oldest message when all are must-keep, because bounded daemon memory
    /// takes precedence over any single message. A new `stop_ack` first
    /// evicts a queued dictation partial. A new droppable message is refused
    /// (returns `false`) rather than evicting a must-keep one.
    ///
    /// `queued_total` is incremented at the `push_back` below, not on entry,
    /// so it counts messages that entered the queue, not calls to this
    /// function.
    fn enqueue(
        queue: &mut VecDeque<CpToTun>,
        msg: CpToTun,
        dropped: &AtomicU64,
        queued_total: &AtomicU64,
    ) -> bool {
        let stop_ack = matches!(&msg, CpToTun::Deliver { frame, .. } if frame.kind == "stop_ack");
        while queue.len() >= OUTBOX_CAP {
            let recoverable = if stop_ack {
                queue.iter().position(|m| matches!(m, CpToTun::Direct { frame, .. } if frame.kind == proto::dictation::DICTATION_PARTIAL))
            } else { None }.or_else(|| queue.iter().position(|m| !Self::must_keep(m)));
            // A new droppable message must not evict a must-keep one.
            if recoverable.is_none() && !Self::must_keep(&msg) {
                return false;
            }
            // Index 0, the oldest message, is evicted only when no droppable
            // message is left.
            let victim = recoverable.unwrap_or(0);
            queue.remove(victim);
            let total = dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if recoverable.is_none() {
                // A lost must-keep message cannot be recovered, or not in
                // time to be useful, so every such loss is logged as an error.
                tracing::error!(
                    dropped = total,
                    "the tunnel link has not drained for long enough that the outbox is full of \
                     messages that cannot be recovered; discarding the oldest of them"
                );
            } else if total == 1 || total.is_multiple_of(256) {
                // One line per drop would itself flood the log. The first drop
                // and every 256th are enough to recognise a stalled link.
                tracing::warn!(
                    dropped = total,
                    "the tunnel link is not draining; discarding recoverable or ephemeral queued frames"
                );
            }
        }
        queue.push_back(msg);
        if stop_ack {
            // Moves only the unstored dictation answers behind this ack, so the
            // ack is sent before them. Stored deliveries keep their sequence
            // order relative to each other.
            let mut dictation = VecDeque::new();
            for _ in 0..queue.len() {
                let msg = queue.pop_front().expect("queued frame");
                if matches!(&msg, CpToTun::Direct { frame, .. } if matches!(frame.kind.as_str(), proto::dictation::DICTATION_PARTIAL | proto::dictation::DICTATION_FINAL | proto::dictation::DICTATION_FAILED))
                {
                    dictation.push_back(msg);
                } else {
                    queue.push_back(msg);
                }
            }
            queue.append(&mut dictation);
        }
        queued_total.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Applies the cap and drop policy that `publish` and `queue` enforce to a
    /// queue a test built by hand, with temporary counters. The policy stays
    /// defined once, and a test of the cap needs no full `Outbox` or the
    /// store that `publish` requires.
    #[cfg(feature = "testing")]
    pub(crate) fn enqueue_for_test(queue: &mut VecDeque<CpToTun>, msg: CpToTun) {
        Self::enqueue(queue, msg, &AtomicU64::new(0), &AtomicU64::new(0));
    }

    /// Blocks until the queue is non-empty, then takes the whole queue at
    /// once, so a new `publish` or `queue` call cannot interleave with a
    /// batch in progress. `stop` is called before each wait. It tests whether
    /// the link is closed or the daemon is stopping, and when it returns
    /// `true` this returns `None` instead of waiting. It is a closure so that
    /// `Outbox` does not depend on either condition's type.
    pub(crate) fn take_batch(&self, stop: impl Fn() -> bool) -> Option<VecDeque<CpToTun>> {
        let mut queue = self.queue.lock().expect("outbox");
        while queue.is_empty() {
            if stop() {
                return None;
            }
            queue = self
                .ready
                .wait_timeout(queue, DRAIN_PARK)
                .expect("outbox")
                .0;
        }
        Some(std::mem::take(&mut *queue))
    }

    /// Wakes every thread parked in `take_batch` without queuing anything.
    /// Shutdown and link closure both change the result of `stop()` without
    /// queuing a message, and a drainer re-evaluates `stop()` only when it
    /// wakes.
    pub(crate) fn wake(&self) {
        self.ready.notify_all();
    }

    /// The number of messages waiting in the outbox. It is test-only, because
    /// production code uses the outbox through `publish` and `queue` and
    /// never reads its length.
    #[cfg(feature = "testing")]
    pub(crate) fn len(&self) -> usize {
        self.queue.lock().expect("outbox").len()
    }

    /// The number of messages ever queued and not evicted, which is the count
    /// a reader of a fully drained link must eventually receive. It is
    /// test-only, for the same reason as `len`.
    #[cfg(feature = "testing")]
    pub(crate) fn delivered_target(&self) -> u64 {
        self.queued_total.load(Ordering::Relaxed) - self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{joined_body, split_record};
    use proto::frame::PROTO_V;

    fn frame(channel: &str, text: &str) -> Frame {
        Frame {
            v: PROTO_V,
            channel: channel.to_string(),
            model_id: Some("m1".to_string()),
            seq: 0,
            ts: 7,
            kind: "trace".to_string(),
            content_type: "application/json".to_string(),
            body: Some(serde_json::json!({ "text": text })),
            blob_ref: None,
            part: None,
            parts: None,
        }
    }

    /// Takes everything the outbox holds for the link and returns each
    /// frame's sequence. Asserting on the sequences rather than a count makes
    /// "not delivered" identify *which* record was not delivered. A test that
    /// only counted messages would pass against an outbox that delivered the
    /// imported record and dropped a live one.
    fn delivered_seqs(outbox: &Outbox) -> Vec<u64> {
        outbox
            .take_batch(|| true)
            .unwrap_or_default()
            .into_iter()
            .map(|msg| match msg {
                CpToTun::Deliver { frame, .. } => frame.seq,
                other => panic!("the outbox held something other than a delivery: {other:?}"),
            })
            .collect()
    }

    fn text_of(frame: &Frame) -> String {
        frame.body.as_ref().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Checks both halves of the silent append in one interleaving, because a
    /// broken implementation can pass either half alone. An `append_silently`
    /// that delivered nothing *and stored nothing* passes the delivery
    /// assertion, and one that stored and delivered passes the store
    /// assertion. The record must be stored at a real sequence, in order
    /// between the live records on either side, and must not be on the
    /// link.
    #[test]
    fn a_silent_append_is_readable_at_its_sequence_and_never_reaches_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        let outbox = Outbox::new();

        outbox
            .publish(&store, frame("trace/m1", "witnessed"))
            .unwrap();
        let imported = outbox
            .append_silently(&store, frame("trace/m1", "imported"))
            .unwrap();
        outbox.publish(&store, frame("trace/m1", "later")).unwrap();

        assert_eq!(
            imported.seq, 2,
            "a silent append took no sequence of its own, so the record it \
             stored cannot be told apart from the one before it"
        );

        let held = store.range("trace/m1", 2, 3).unwrap();
        assert_eq!(
            held.len(),
            1,
            "the store holds no record at the sequence the silent append \
             claimed to write"
        );
        assert_eq!(text_of(&held[0]), "imported");

        // The channel reads back in order, including the silent record. This
        // is what the phone receives when the operator expands the gap
        // marker.
        let whole: Vec<String> = store
            .range("trace/m1", 0, u64::MAX)
            .unwrap()
            .iter()
            .map(text_of)
            .collect();
        assert_eq!(whole, vec!["witnessed", "imported", "later"]);

        assert_eq!(
            delivered_seqs(&outbox),
            vec![1, 3],
            "the imported record was pushed to the link; the phone would see \
             a conversation it did not ask for instead of a gap marker"
        );
        assert_eq!(
            outbox.delivered_target(),
            2,
            "the outbox counted a delivery it never made"
        );
    }

    /// The chunking invariant is a property of the *store*, so it must hold
    /// for a record that arrived by the path that never chunks. A silently
    /// appended record is read back later by a history page, which splits it
    /// then. If the silent path stored a record for which `split_record` and
    /// `joined_body` are no longer inverses, the damage would appear only when
    /// the operator taps the gap marker.
    #[test]
    fn a_silently_appended_oversize_record_still_splits_and_rejoins_at_one_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        let outbox = Outbox::new();

        let big = "x".repeat(MAX_DELIVER_BYTES * 2);
        let stamped = outbox
            .append_silently(&store, frame("trace/m1", &big))
            .unwrap();
        assert_eq!(stamped.seq, 1);
        assert!(
            delivered_seqs(&outbox).is_empty(),
            "the pieces of a silently appended record were queued for the link"
        );

        let stored = store.range("trace/m1", 1, 2).unwrap();
        assert_eq!(
            stored.len(),
            1,
            "the store must hold one record at one sequence, whichever path wrote it"
        );

        let pieces = split_record(&stored[0], MAX_DELIVER_BYTES);
        assert!(
            pieces.len() > 1,
            "the fixture is not actually over the frame ceiling, so this test \
             is not exercising the split at all"
        );
        assert!(
            pieces.iter().all(|p| p.seq == stamped.seq),
            "the pieces of one record do not all sit at its sequence"
        );
        assert_eq!(
            joined_body(&pieces).as_ref(),
            stored[0].body.as_ref(),
            "split_record and joined_body are not inverses over a silently \
             appended record"
        );
    }

    /// Checks `must_keep` for a direct frame by its effect on eviction rather
    /// than by asserting the boolean.
    ///
    /// A phone scrubbing a large file queues windows faster than a stalled
    /// link drains them. If they were must-keep, the outbox would fill with
    /// nothing droppable, `enqueue`'s eviction would fall back to index 0,
    /// and the stop acknowledgement, the one message here that cannot be
    /// requested again, would be discarded to make room for a file window.
    /// So the assertion is not that the queue is full, but that the ack is
    /// still in it.
    #[test]
    fn a_full_outbox_discards_direct_answers_rather_than_a_stop_ack() {
        let mut queue: VecDeque<CpToTun> = VecDeque::new();
        let dropped = AtomicU64::new(0);
        let queued_total = AtomicU64::new(0);

        let mut ack = frame("control", "stopped");
        ack.kind = "stop_ack".to_string();
        Outbox::enqueue(
            &mut queue,
            CpToTun::Deliver {
                channel: ack.channel.clone(),
                frame: ack,
            },
            &dropped,
            &queued_total,
        );
        for i in 0..OUTBOX_CAP {
            Outbox::enqueue(
                &mut queue,
                CpToTun::Direct {
                    device_id: "phone".to_string(),
                    frame: frame("control", &format!("window {i}")),
                },
                &dropped,
                &queued_total,
            );
        }

        assert_eq!(
            dropped.load(Ordering::Relaxed),
            1,
            "the fixture did not actually reach the cap, so nothing was \
             evicted and this test is measuring nothing"
        );
        assert!(
            queue
                .iter()
                .any(|m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind == "stop_ack")),
            "a stop acknowledgement was evicted to make room for file windows; \
             the phone is left waiting on a kill it was never told completed"
        );
    }

    /// A stopped app's release is the one app message that cannot be
    /// requested again: a listener `tunneld` is never told to drop would relay
    /// to whatever process next binds that loopback port. The answers to an
    /// open are droppable, because a phone that receives none reaches its own
    /// deadline and opens the app again.
    #[test]
    fn an_app_stop_is_kept_and_the_answers_to_an_open_are_not() {
        assert!(Outbox::must_keep(&CpToTun::AppStopped { port: 8601 }));
        assert!(!Outbox::must_keep(&CpToTun::AppReady {
            device_id: "phone".into(),
            conn: 1,
            nonce: None,
            model_id: "m1".into(),
            path: "site".into(),
            name: "Notes".into(),
            port: 8601,
            started: true,
        }));
        assert!(!Outbox::must_keep(&CpToTun::AppRefused {
            device_id: "phone".into(),
            conn: 1,
            nonce: None,
            model_id: "m1".into(),
            path: "site".into(),
            reason: proto::app::AppRefusal::NotAnApp,
            detail: None,
        }));
    }

    /// `publish` delivers a marker in place of a record above the chunking
    /// ceiling. The silent path delivers nothing and must not start
    /// delivering the marker. The record is stored whole, and any marker is
    /// produced when a history page is built, as for a live record of the
    /// same size.
    #[test]
    fn a_silently_appended_record_beyond_the_chunking_ceiling_delivers_no_marker() {
        let dir = tempfile::tempdir().unwrap();
        let store = TraceStore::open(dir.path(), u64::MAX).unwrap();
        let outbox = Outbox::new();

        let huge = "y".repeat(MAX_CHUNKED_BYTES + 1024);
        outbox
            .append_silently(&store, frame("trace/m1", &huge))
            .unwrap();

        assert!(
            delivered_seqs(&outbox).is_empty(),
            "a silent append delivered an oversize marker to the link"
        );
        let stored = store.range("trace/m1", 0, u64::MAX).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(
            text_of(&stored[0]).len(),
            huge.len(),
            "the record reached the store as a marker rather than whole"
        );
    }

    /// The journal log line names the kind of a large record, so measuring
    /// large records is a journal query: a Codex notification by its method
    /// or its item's type, a Claude record by its type and subtype, and never
    /// an unbounded string.
    #[test]
    fn record_kind_names_codex_methods_items_and_claude_types() {
        use serde_json::json;
        assert_eq!(
            record_kind(&json!({"method": "turn/diff/updated"})),
            "turn/diff/updated"
        );
        assert_eq!(
            record_kind(&json!({"item": {"type": "commandExecution"}, "threadId": "t"})),
            "item:commandExecution"
        );
        assert_eq!(record_kind(&json!({"type": "assistant"})), "assistant");
        assert_eq!(
            record_kind(&json!({"type": "system", "subtype": "init"})),
            "system/init"
        );
        assert_eq!(record_kind(&json!({"text": "a marker"})), "unknown");
        assert_eq!(record_kind(&json!("not an object")), "unknown");
        let long = "é".repeat(100);
        assert_eq!(record_kind(&json!({"method": long})), "é".repeat(64));
    }
}
