//! The queue of messages waiting to cross the tunnel link, kept apart from
//! the rest of `Cp`.
//!
//! `publish` holds the queue lock across the store append and sequence
//! assignment so live frames cannot overtake one another on their way to the
//! link — that ordering is the reason this type exists rather than a bare
//! `Mutex<VecDeque<CpToTun>>` on `Cp`. The store is a parameter, not a field:
//! `commands` reads it for history and tail, and the invariant only needs the
//! two locks taken here, in this order.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use proto::frame::Frame;
use proto::link::CpToTun;

use crate::store::{TraceStore, MAX_CHUNKED_BYTES, MAX_DELIVER_BYTES};

/// Empty-outbox polling floor; `publish`/`queue` wake the drainer sooner.
const DRAIN_PARK: Duration = Duration::from_millis(250);

/// Bounds memory while a link is stalled; persisted deliveries are replayable.
/// `pub`, not `pub(crate)`: an integration test outside this crate names it
/// directly (`tunel_cp::daemon::OUTBOX_CAP`).
pub const OUTBOX_CAP: usize = 4096;

/// What a record is, for the journal: a Codex notification's `method`, else
/// its item's type as `item:<type>`, else a Claude record's `type` with its
/// `subtype` when it has one, else `unknown`. At most `MAX_KIND_CHARS`
/// characters, because every one of these fields is harness-supplied.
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
    /// Deliveries discarded because the outbox was full, counted so the log
    /// says how bad a stall got without one line per dropped frame.
    dropped: AtomicU64,
    /// Every message ever pushed onto the outbox, evicted or not. Paired with
    /// `dropped` this tells a caller exactly how many messages are still owed
    /// to the link — see `delivered_target`.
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

    /// Stores before delivery and holds the outbox across sequence assignment
    /// and enqueue so live frames cannot overtake one another.
    pub(crate) fn publish(&self, store: &TraceStore, f: Frame) -> anyhow::Result<()> {
        let mut queue = self.queue.lock().expect("outbox");
        let stamped = store.append(f)?;
        // Persist full records. Above the frame ceiling a record travels in
        // pieces at the same sequence; beyond the chunking ceiling it is a
        // marker, as it always was. Both keep delivery contiguous with the
        // store, which is what lets history and live agree at a sequence.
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

    /// Stores a record and delivers nothing: the same append, under the same
    /// lock and the same sequence assignment as `publish`, with the enqueue
    /// left out. Returns the stamped frame, so a caller learns which sequence
    /// its record landed at without reading the channel back.
    ///
    /// This exists for records the phone must be able to *reach* but must not
    /// be *shown* unasked — a conversation held at a keyboard and imported
    /// afterwards, which would otherwise arrive as a flood of live frames for
    /// a screen nobody opened. Silently appended sequences are exactly the
    /// hole the app's own gap detection notices when the next live frame
    /// arrives above them, so the operator gets the load-earlier marker and
    /// fetches the span only if they want it. Delivering it live and
    /// delivering it not at all are therefore both wrong: the record has to be
    /// in the store, at a real sequence, in order.
    ///
    /// It is a `publish` with one half removed, not a second way to write the
    /// store, and that is why it lives here rather than being `store.append`
    /// called directly by an importer. Sequence assignment for a channel
    /// happens under this lock, so the order the store holds records in and
    /// the order the link carries them in can never disagree about which
    /// record sits at which sequence — a rule that only means anything if
    /// every writer obeys it, including the writer that sends nothing.
    ///
    /// The one-writer-per-channel rule `TraceStore`'s per-process sequence
    /// cache depends on applies here unchanged: a one-shot process appending
    /// to a channel the daemon is also writing would hand out a sequence the
    /// daemon has already cached. A caller belongs in the daemon, next to the
    /// other writers, for the same reason `record_marker` does.
    ///
    /// The caller is `Cp::import_held_period`, which carries a conversation
    /// held at a keyboard into the trace when the session is picked back up.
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

    /// Dictation is ephemeral: replace a superseded partial only for the
    /// same immutable phone/resident/request binding, and report actual loss.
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

    /// Marks push and time-sensitive acknowledgements that replay cannot
    /// recover soon enough to preserve their contract.
    fn must_keep(msg: &CpToTun) -> bool {
        match msg {
            CpToTun::Notify { .. } => true,
            CpToTun::Deliver { frame, .. } => {
                frame.kind == "stop_ack" || frame.kind == "launch_ack"
            }
            // Droppable for the same reason `History` is: both are answers to
            // a question the phone asked and will ask again. A tail is what a
            // session shows on opening, and a session that opens to nothing is
            // reopened; an outbox this full means the link is not draining, and
            // holding megabytes of trace in it would evict the stop and launch
            // acknowledgements that cannot be asked for a second time.
            CpToTun::History { .. } | CpToTun::Tail { .. } => false,
            // Droppable for that same reason, and the alternative is worse
            // than merely wasteful. A direct answer replies to a question one
            // device asked and can ask again. Marked must-keep, a phone
            // scrubbing a large file would queue windows faster than a stalled
            // link drains them, and once the outbox holds nothing droppable
            // the eviction below falls back to index 0 — discarding the stop
            // and launch acknowledgements that cannot be asked for a second
            // time. A file window is not worth the kill switch's ack.
            //
            // What this costs, so the next reader meets it rather than
            // discovers it: on a stalled link an answer is dropped in silence,
            // so a phone waiting for one waits forever unless the screen that
            // asked gives its request a deadline and asks again. That deadline
            // belongs to whoever builds the asking screen; nothing here
            // supplies it.
            CpToTun::Direct { .. } => false,
            // Droppable for the same reason, and it costs less than the others
            // do: a minted preview the link never carries leaves a descriptor
            // on `tunneld`'s desk, which its own window closes, and a phone
            // that never heard a token asks again by tapping the file. Marked
            // must-keep it would be a capability announcement able to evict a
            // stop acknowledgement — a screen of a document outranking the
            // kill switch, which it does not.
            CpToTun::PreviewMinted { .. } => false,
            // Re-askable, like a minted preview: a phone that never heard the
            // answer reaches its own deadline and opens again.
            CpToTun::AppReady { .. } | CpToTun::AppRefused { .. } => false,
            // The opposite, and deliberately: a listener `tunneld` is never
            // told to release would go on relaying to whatever next binds
            // that loopback port.
            CpToTun::AppStopped { .. } => true,
        }
    }

    /// Enforces the cap by evicting the oldest recoverable frame, or the oldest
    /// frame if all are must-keep; daemon survival outranks any single message.
    ///
    /// `queued_total` is incremented at the `push_back` below, not on entry —
    /// it counts messages that entered the queue, not calls to this function.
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
            // A new droppable reply cannot destroy an irreversible ack.
            if recoverable.is_none() && !Self::must_keep(&msg) {
                return false;
            }
            // Index 0 — the oldest — only once nothing recoverable is left.
            let victim = recoverable.unwrap_or(0);
            queue.remove(victim);
            let total = dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if recoverable.is_none() {
                // Must-keep loss is irreversible or too late to be useful.
                tracing::error!(
                    dropped = total,
                    "the tunnel link has not drained for long enough that the outbox is full of \
                     messages that cannot be recovered; discarding the oldest of them"
                );
            } else if total == 1 || total.is_multiple_of(256) {
                // One line per drop would itself become the flood; the first
                // and then every 256th say enough to recognise a stalled link.
                tracing::warn!(
                    dropped = total,
                    "the tunnel link is not draining; discarding recoverable or ephemeral queued frames"
                );
            }
        }
        queue.push_back(msg);
        if stop_ack {
            // Move only ephemeral dictation answers behind this ack. Durable
            // deliveries retain their existing sequence order with each other.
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

    /// Applies the same cap and drop policy `publish`/`queue` enforce to a
    /// queue a test built by hand, with throwaway counters — there is nowhere
    /// else for a test exercising only cap behaviour to get them from. Keeps
    /// the policy defined once, so a test pins it without needing a full
    /// `Outbox` (and the store `publish` would require) just to fill a queue.
    #[cfg(feature = "testing")]
    pub(crate) fn enqueue_for_test(queue: &mut VecDeque<CpToTun>, msg: CpToTun) {
        Self::enqueue(queue, msg, &AtomicU64::new(0), &AtomicU64::new(0));
    }

    /// Blocks for the next non-empty batch, taking the whole queue at once so
    /// a drainer never interleaves with a fresh `publish`/`queue` mid-batch.
    /// `stop` is polled between waits — the "link closed or shutting down"
    /// test — and returning `true` unparks this with `None` rather than
    /// waiting out the full park. Kept as a closure so `Outbox` never learns
    /// about either condition.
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

    /// Wakes anything parked in `take_batch`, without anything new to drain —
    /// shutdown and link-close both need a drainer to notice a `stop()` that
    /// changed with nothing queued to wake it otherwise.
    pub(crate) fn wake(&self) {
        self.ready.notify_all();
    }

    /// How many messages currently sit in the outbox, waiting to be drained to
    /// the link. Test-only: production drives the outbox through `publish`
    /// and `queue`, never inspects its length.
    #[cfg(feature = "testing")]
    pub(crate) fn len(&self) -> usize {
        self.queue.lock().expect("outbox").len()
    }

    /// How many messages the outbox has ever handed out that were not later
    /// evicted — the count a drained link and an attentive reader must
    /// eventually reach. Test-only, for the same reason as `len`.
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

    /// Everything the outbox is currently holding for the link, as the
    /// sequence of each frame it would hand over. Asserting on this rather
    /// than on a count is what makes "not delivered" a statement about *which*
    /// record failed to arrive: a test that only counted messages would pass
    /// against an outbox that delivered the imported record and dropped a
    /// witnessed one.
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

    /// Both halves of the silent append in one interleaving, because each
    /// half alone is satisfied by a broken implementation: an `append_silently`
    /// that delivered nothing *and stored nothing* passes the delivery
    /// assertion, and one that stored and delivered passes the store
    /// assertion. The record must be at a real sequence, in order, with the
    /// live records either side of it, and absent from the link.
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

        // The channel reads back in order, silent record included: this is
        // what the phone gets when it asks the gap marker to expand.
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

    /// The chunking invariant is a property of the *store*, so it must survive
    /// a record that arrived by the path which never chunks anything. A
    /// silently appended record is read back later by a history page, which
    /// splits it then — so if the silent path stored something `split_record`
    /// and `joined_body` are no longer inverses over, the damage appears only
    /// when the operator taps the gap marker.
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

    /// What `must_keep` answers for a direct frame, measured where the answer
    /// costs something rather than asserted as a boolean.
    ///
    /// A phone scrubbing a large file queues windows faster than a stalled
    /// link drains them. Were they must-keep, the outbox would fill with
    /// nothing droppable, `enqueue`'s eviction would fall through to index 0,
    /// and the stop acknowledgement — the one message here that cannot be
    /// asked for a second time — would be discarded to make room for a file
    /// window. So the assertion is not "the queue is full": it is that the ack
    /// is the message still in it.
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

    /// A stopped app's release is the one app message that cannot be asked for
    /// again: a listener `tunneld` is never told to drop would relay to
    /// whatever next binds that loopback port. The answers to an open are the
    /// opposite, since a phone that never hears one reaches its own deadline
    /// and opens again.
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

    /// `publish` substitutes a marker for a record beyond the chunking ceiling
    /// and delivers that. The silent path has no delivery to substitute for,
    /// and must not acquire one: the record goes to the store whole, and the
    /// marker — if it is ever needed — is produced when a history page is
    /// built, exactly as it is for a witnessed record of the same size.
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

    /// The journal names what a large record was, so the next measurement
    /// is a query: a Codex notification by its method or its item's type, a
    /// Claude record by its type and subtype, and nothing unbounded.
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
