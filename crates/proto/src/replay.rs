use std::collections::VecDeque;

use crate::frame::Frame;
use crate::payload::MODELS;

#[derive(Debug)]
pub struct ChannelLog {
    cap: usize,
    next_seq: u64,
    buf: VecDeque<Frame>,
    /// The latest activity-map frame, held for the life of this log rather
    /// than bounded by `cap`.
    ///
    /// The map is published only when it changes, so a channel that goes
    /// quiet for long enough — heartbeats keep coming every few seconds and
    /// say nothing about what exists — evicts it from `buf` the ordinary way
    /// long before the map itself is stale. A device that subscribes after
    /// that point is not told what is running until something changes it,
    /// which on a phone that was closed for hours is indistinguishable from
    /// the bug this field exists to close: sessions confirmed active
    /// elsewhere (the file explorer, which asks rather than waiting to be
    /// told) simply do not appear on the list that opens.
    ///
    /// One frame for a whole map, or every piece of a split one in `part`
    /// order. A map grows with every finished sub-agent row and does outgrow
    /// one frame; holding whole maps only then held nothing, and a phone
    /// opened after a restart drew an empty session list.
    latest_map: Vec<Frame>,
    /// The pieces of a split map still arriving. It replaces `latest_map`
    /// only once complete, so a subscriber is never handed half a map.
    arriving_map: Vec<Frame>,
}

#[derive(Debug)]
pub enum Replay {
    Complete(Vec<Frame>),
    Truncated {
        available: Vec<Frame>,
        missing_from: u64,
        missing_to: u64,
    },
}

/// Where `append` put a frame, and whether this call is what put it there.
///
/// A caller deciding whether to rebroadcast a frame live cannot infer that
/// from `seq` alone: a split record deliberately repeats its sequence across
/// several frames, so "the sequence advanced" and "this frame is new" are
/// the same question only for a whole record. `stored` answers the real
/// question directly — `false` for a genuine duplicate or stale redelivery,
/// and for a piece that duplicates one already held — so nothing downstream
/// has to re-derive it from a comparison that only works by coincidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    pub seq: u64,
    pub stored: bool,
}

impl ChannelLog {
    pub fn new(cap: usize) -> Self {
        assert!(cap > 0);
        Self {
            cap,
            next_seq: 1,
            buf: VecDeque::new(),
            latest_map: Vec::new(),
            arriving_map: Vec::new(),
        }
    }

    /// Adopts a pre-stamped (nonzero) seq — the control plane owns numbering —
    /// and assigns the next seq only when the frame arrives with seq == 0.
    /// A pre-stamped seq at or below `last_seq()` is a duplicate or
    /// out-of-order redelivery (e.g. control-plane reconnect replay):
    /// adopting it would rewind the monotonic sequence and break the
    /// ascending order `replay_from` depends on, so it is ignored.
    pub fn append(&mut self, mut f: Frame) -> Appended {
        if f.seq == 0 {
            f.seq = self.next_seq;
        } else if f.seq < self.next_seq && !self.is_new_piece(&f) {
            return Appended {
                seq: f.seq,
                stored: false,
            };
        }
        self.next_seq = self.next_seq.max(f.seq.saturating_add(1));
        // Recorded before the ring eviction below. A piece of a split map
        // waits in `arriving_map` until its siblings are here: a fragment
        // standing in as "the latest map" is something nothing downstream can
        // use.
        if f.kind == MODELS {
            self.note_map(&f);
        }
        if self.buf.len() == self.cap {
            self.buf.pop_front();
        }
        let seq = f.seq;
        self.buf.push_back(f);
        Appended { seq, stored: true }
    }

    /// Whether this is a piece of a record already partly held, rather than a
    /// record arriving a second time.
    ///
    /// A record too large for one frame is delivered as several frames sharing
    /// its sequence, told apart by `part`. The sequence alone therefore no
    /// longer identifies a frame, and a check that assumes it does silently
    /// keeps only the first piece — leaving a record that can never be
    /// rejoined and, on the phone, a blank where the largest thing a resident
    /// did should be.
    ///
    /// Requires `f.seq` to be no older than the front of the ring. Without
    /// that, a stale redelivery of a piece whose whole record has already
    /// been evicted would read as "not seen before" — it *is* gone, just not
    /// recorded anywhere once evicted — and get pushed onto the back of the
    /// ring at its old, small seq: exactly the ascending order `append`'s own
    /// contract promises `replay_from` can rely on, broken by the piece path
    /// specifically.
    fn is_new_piece(&self, f: &Frame) -> bool {
        f.part.is_some()
            && self.buf.front().is_some_and(|front| f.seq >= front.seq)
            && !self.buf.iter().any(|h| h.seq == f.seq && h.part == f.part)
    }

    fn note_map(&mut self, f: &Frame) {
        let (Some(part), Some(parts)) = (f.part, f.parts) else {
            self.latest_map = vec![f.clone()];
            self.arriving_map.clear();
            return;
        };
        if self
            .arriving_map
            .first()
            .is_some_and(|p| p.seq != f.seq || p.parts != f.parts)
        {
            self.arriving_map.clear();
        }
        if !self.arriving_map.iter().any(|p| p.part == Some(part)) {
            self.arriving_map.push(f.clone());
        }
        if self.arriving_map.len() == parts as usize {
            self.arriving_map.sort_by_key(|p| p.part);
            self.latest_map = std::mem::take(&mut self.arriving_map);
        }
    }

    /// The latest complete activity map: one frame, or every piece of a split
    /// one in order. Empty until a whole map has arrived.
    pub fn latest_map(&self) -> &[Frame] {
        &self.latest_map
    }

    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// The newest frame of a kind still held, if any.
    ///
    /// For the kinds that carry state rather than an event — the activity map
    /// above all — this is what a subscriber needs in order to know where
    /// things stand, as opposed to what has happened since it last looked.
    ///
    /// The activity map answers from `latest_map`, which `cap` does not
    /// bound, rather than from a scan of `buf`: a scan would return exactly
    /// the frame `buf` still happens to hold, which is the ring's transport
    /// capacity, not a fact about whether the map is known. Every other kind
    /// still answers from `buf` — nothing today asks this of one, and holding
    /// a durable copy of a kind nobody asks for would be memory spent on
    /// nothing.
    pub fn latest_of_kind(&self, kind: &str) -> Option<&Frame> {
        if kind == MODELS {
            // Only a whole map is one frame; a split one has no single frame
            // that stands for it. See `latest_map` for the pieces.
            return match self.latest_map.as_slice() {
                [whole] if whole.parts.is_none() => Some(whole),
                _ => None,
            };
        }
        self.buf.iter().rev().find(|f| f.kind == kind)
    }

    /// Frames with seq > `after`, honestly reporting anything already evicted
    /// — including a record present in the ring but missing a piece it will
    /// never get, which is excluded here exactly as if it had been evicted
    /// outright, so it is never handed over next to a notice that calls it
    /// missing. `after = u64::MAX` therefore means "live only, replay
    /// nothing".
    pub fn replay_from(&self, after: u64) -> Replay {
        let oldest_held = self.oldest_held();
        let frames: Vec<Frame> = self
            .buf
            .iter()
            .filter(|f| f.seq > after && f.seq >= oldest_held)
            .cloned()
            .collect();
        if after.saturating_add(1) >= oldest_held {
            Replay::Complete(frames)
        } else {
            Replay::Truncated {
                available: frames,
                missing_from: after + 1,
                missing_to: oldest_held - 1,
            }
        }
    }

    /// `replay_from`, keeping only the newest `tail` records and reporting
    /// everything older as missing.
    ///
    /// A phone opening a session wants the end of the conversation. It used to
    /// be handed the whole of it — every record the ring held, rendered one
    /// after another, for a trace whose store had grown to eleven megabytes.
    /// What it must not be handed is a shortened history that says nothing
    /// about being shortened: the records that were cut are reported through
    /// the same `Truncated` an eviction produces, so the app draws them as the
    /// gap marker it already has and can ask for them.
    ///
    /// `tail = 0` means no limit, which is what a reconnect asks for — it
    /// carries its own cursor and wants everything after it.
    ///
    /// The count is of *records*, not frames: a record too large for one frame
    /// is several frames sharing a sequence, and handing over part of one is
    /// how the largest thing a resident did once came to render as a blank.
    pub fn replay_tail(&self, after: u64, tail: usize) -> Replay {
        let replay = self.replay_from(after);
        if tail == 0 {
            return replay;
        }
        let (available, missing_from, already_truncated) = match replay {
            Replay::Complete(frames) => (frames, after.saturating_add(1), false),
            Replay::Truncated {
                available,
                missing_from,
                ..
            } => (available, missing_from, true),
        };
        // Distinct sequences, oldest first, so the cut lands between records
        // wherever a record occupies several frames.
        let mut seqs: Vec<u64> = available.iter().map(|f| f.seq).collect();
        seqs.dedup();
        if seqs.len() <= tail {
            return if already_truncated {
                Replay::Truncated {
                    missing_to: available.first().map_or(self.last_seq(), |f| f.seq - 1),
                    available,
                    missing_from,
                }
            } else {
                Replay::Complete(available)
            };
        }
        let keep_from = seqs[seqs.len() - tail];
        Replay::Truncated {
            available: available
                .into_iter()
                .filter(|f| f.seq >= keep_from)
                .collect(),
            missing_from,
            missing_to: keep_from - 1,
        }
    }

    /// The oldest sequence from which the log holds every record completely.
    ///
    /// A record can go missing a piece two ways: the ring evicts by frame,
    /// not by record, so it can evict some pieces of a split record while
    /// keeping the rest; or a piece can simply never arrive here at all — the
    /// control plane's own outbox evicts under overflow before a piece ever
    /// reaches this log, which looks identical from in here to a piece the
    /// ring itself pushed out. Either way, reporting that record's seq as
    /// held would let a replay hand a client a fragment it can never rejoin,
    /// with no gap reported — the exact silent loss this log exists to rule
    /// out. So this must not stop at the front of the ring: a record whose
    /// own pieces are broken can sit anywhere in the buffer, behind other,
    /// perfectly intact records that arrived before or after it.
    ///
    /// A record is only ever reported missing once its delivery window has
    /// definitely closed — once `next_seq` has moved past `seq + 1`, which
    /// only happens once a frame belonging to a *later* record has been
    /// appended. Delivery is ordered, so that can only happen after every
    /// piece of the earlier record was already sent into the log; found
    /// incomplete at that point, the rest is gone for good. Before then, an
    /// incomplete record cannot be told apart from one still in the middle of
    /// arriving, and calling it missing would be a false alarm.
    ///
    /// The boundary returned is one past the *last* closed-and-incomplete
    /// record found, not the first: "holds every record completely from here
    /// on" can only be true past every break, not just the earliest one. That
    /// is also the cost of this approach — an intact record sitting before or
    /// between broken ones is swept into "missing" too, because a single
    /// contiguous gap is all `Truncated` can express. The alternative, a
    /// gap-shaped hole in `available` with nothing said about it, is the
    /// thing this function exists to rule out, so the trade is deliberate.
    ///
    /// Left uncaught for the same reason as before: a record whose own later
    /// pieces evict its own earlier ones, all before any following record
    /// exists, is closed by nothing yet — nothing currently in the log
    /// distinguishes that from an ordinary record still being appended.
    fn oldest_held(&self) -> u64 {
        let Some(front_seq) = self.buf.front().map(|f| f.seq) else {
            return self.next_seq;
        };
        // A record can only be incomplete by missing a piece, and a piece is
        // exactly what `f.part` names. If nothing currently in the ring
        // carries one, every record here is whole by construction and the
        // completeness scan below can only ever agree with "held from the
        // front" — so skip straight to that answer. This runs inside
        // `replay_from`, called on every `Subscribe` while the hub's single
        // mutex is held, so the common case (the control channel, and any
        // trace channel that has never split a record) must not pay for a
        // scan that is O(distinct seqs * ring length) with a `Vec`
        // allocation per sequence.
        if self.buf.iter().all(|f| f.parts.is_none()) {
            return front_seq;
        }
        let mut seqs: Vec<u64> = self.buf.iter().map(|f| f.seq).collect();
        seqs.dedup();
        let mut boundary = front_seq;
        for seq in seqs {
            let closed = self.next_seq > seq + 1;
            if closed && !self.record_complete(seq) {
                boundary = seq + 1;
            }
        }
        boundary
    }

    /// Whether every piece of the record at `seq` is present in the ring.
    ///
    /// A whole record carries no `parts`, so seeing any frame for `seq` is
    /// enough. A split record is complete only once a frame for every index
    /// `0..parts` has been seen — each surviving piece carries its own
    /// `parts` count, so this holds even when the piece that would have
    /// carried part 0 is the one that got evicted.
    fn record_complete(&self, seq: u64) -> bool {
        let pieces: Vec<&Frame> = self.buf.iter().filter(|f| f.seq == seq).collect();
        match pieces.iter().find_map(|f| f.parts) {
            None => true,
            Some(total) => (0..total).all(|part| pieces.iter().any(|f| f.part == Some(part))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PROTO_V;

    fn f(seq: u64) -> Frame {
        Frame {
            v: PROTO_V,
            channel: "trace/m1".into(),
            model_id: Some("m1".into()),
            seq,
            ts: seq,
            kind: "trace".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "n": seq })),
            blob_ref: None,
            part: None,
            parts: None,
        }
    }

    /// A phone opening a session wants the end of the conversation, not the
    /// whole of it: a trace that ran overnight replayed every record it had,
    /// visibly, one after another, and one of them was 11 MB of channel. What
    /// it does not want is silence about the rest — everything older has to
    /// arrive as a stated gap, which the app already draws as something to
    /// tap.
    #[test]
    fn a_tail_replay_carries_the_end_and_names_the_rest_as_missing() {
        let mut log = ChannelLog::new(64);
        for seq in 1..=20 {
            log.append(f(seq));
        }
        match log.replay_tail(0, 5) {
            Replay::Truncated {
                available,
                missing_from,
                missing_to,
            } => {
                assert_eq!(
                    available.iter().map(|fr| fr.seq).collect::<Vec<_>>(),
                    vec![16, 17, 18, 19, 20],
                );
                assert_eq!((missing_from, missing_to), (1, 15));
            }
            other => panic!("expected a truncated replay, got {other:?}"),
        }
    }

    /// Asking for more than there is is not a gap. Reporting one would put a
    /// marker on the screen for records that were never written, and tapping
    /// it would fetch nothing forever.
    #[test]
    fn a_tail_larger_than_the_log_is_a_complete_replay() {
        let mut log = ChannelLog::new(64);
        for seq in 1..=3 {
            log.append(f(seq));
        }
        match log.replay_tail(0, 100) {
            Replay::Complete(frames) => {
                assert_eq!(
                    frames.iter().map(|fr| fr.seq).collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
            }
            other => panic!("expected a complete replay, got {other:?}"),
        }
    }

    /// The tail counts records, not frames. A record too large for one frame
    /// is several frames sharing a sequence, and handing over some of its
    /// pieces is the defect that made the largest thing a resident did render
    /// as a blank: a record is either wholly in the tail or wholly behind the
    /// gap marker.
    #[test]
    fn a_tail_never_cuts_a_record_in_half() {
        let mut log = ChannelLog::new(64);
        log.append(f(1));
        for part in 0..3 {
            let mut piece = f(2);
            piece.part = Some(part);
            piece.parts = Some(3);
            log.append(piece);
        }
        log.append(f(3));
        match log.replay_tail(0, 2) {
            Replay::Truncated {
                available,
                missing_from,
                missing_to,
            } => {
                assert_eq!(
                    available
                        .iter()
                        .map(|fr| (fr.seq, fr.part))
                        .collect::<Vec<_>>(),
                    vec![(2, Some(0)), (2, Some(1)), (2, Some(2)), (3, None)],
                );
                assert_eq!((missing_from, missing_to), (1, 1));
            }
            other => panic!("expected a truncated replay, got {other:?}"),
        }
    }

    /// A tail of nothing is what a reconnect asks for, and it must behave as
    /// the plain replay does rather than becoming a gap over the whole
    /// channel.
    #[test]
    fn no_tail_replays_everything_after_the_cursor() {
        let mut log = ChannelLog::new(64);
        for seq in 1..=6 {
            log.append(f(seq));
        }
        match log.replay_tail(4, 0) {
            Replay::Complete(frames) => {
                assert_eq!(
                    frames.iter().map(|fr| fr.seq).collect::<Vec<_>>(),
                    vec![5, 6]
                );
            }
            other => panic!("expected a complete replay, got {other:?}"),
        }
    }

    /// The completeness scan `oldest_held` ran before it learned to
    /// short-circuit, kept here only as an oracle. It is O(distinct seqs *
    /// ring length) regardless of whether anything in the ring is split,
    /// which is exactly the cost the short-circuit exists to avoid on the
    /// common channel that never splits a record.
    fn full_scan_oldest_held(log: &ChannelLog) -> u64 {
        let Some(front_seq) = log.buf.front().map(|fr| fr.seq) else {
            return log.next_seq;
        };
        let mut seqs: Vec<u64> = log.buf.iter().map(|fr| fr.seq).collect();
        seqs.dedup();
        let mut boundary = front_seq;
        for seq in seqs {
            let closed = log.next_seq > seq + 1;
            if closed && !log.record_complete(seq) {
                boundary = seq + 1;
            }
        }
        boundary
    }

    /// Every frame here is a whole record, so `oldest_held`'s short-circuit
    /// fires on every call. It must still land on exactly what the full
    /// completeness scan it replaces would have computed — including once
    /// the ring is full and evicting, where `front_seq` moves.
    #[test]
    fn short_circuit_agrees_with_a_full_scan_on_whole_records() {
        for cap in [2usize, 3, 5, 64] {
            let mut log = ChannelLog::new(cap);
            for n in 1..=10u64 {
                log.append(f(n));
                assert_eq!(
                    log.oldest_held(),
                    full_scan_oldest_held(&log),
                    "cap={cap} n={n}: short-circuit and full scan disagree"
                );
            }
        }
    }

    /// Pins the short-circuit's actual answer, not just its agreement with
    /// the oracle: with nothing split in the ring, "held from here on" can
    /// only be the very front of the ring.
    #[test]
    fn short_circuit_reports_the_front_of_the_ring_directly() {
        let mut log = ChannelLog::new(3);
        for n in 1..=10u64 {
            log.append(f(n));
        }
        assert_eq!(log.oldest_held(), log.buf.front().unwrap().seq);
    }

    /// The short-circuit's own condition — "no frame in the ring carries
    /// `parts`" — must stop applying the moment a split piece is appended,
    /// even though `is_new_piece` also requires `part.is_some()` for the
    /// very first piece to be accepted at all. A record still in the middle
    /// of arriving must fall through to the full scan and be reported
    /// missing once its window closes, not waved through by the fast path.
    #[test]
    fn a_single_split_frame_disables_the_short_circuit() {
        let mut log = ChannelLog::new(64);
        let mut part0 = f(1);
        part0.part = Some(0);
        part0.parts = Some(2);
        log.append(part0);
        // Part 1 never arrives. A later whole record closes seq 1's window.
        log.append(f(2));

        assert_eq!(
            log.oldest_held(),
            2,
            "an unclosed split record must still be found incomplete, not \
             skipped by the whole-records fast path"
        );
    }

    fn models_frame() -> Frame {
        Frame {
            channel: "control".into(),
            model_id: None,
            kind: MODELS.into(),
            body: Some(serde_json::json!({ "models": [{"id": "m1", "state": "running"}] })),
            ..f(0)
        }
    }

    fn heartbeat_frame() -> Frame {
        Frame {
            channel: "control".into(),
            model_id: None,
            kind: "heartbeat".into(),
            body: Some(serde_json::json!({})),
            ..f(0)
        }
    }

    /// The property this round exists to fix: a phone closed for long enough
    /// that heartbeats alone have carried the ring past its capacity must
    /// still be told what is running when it reconnects. Before this field
    /// existed, `latest_of_kind` scanned `buf` — correct while the map was
    /// still inside the ring's `cap` frames, and silently wrong the moment
    /// eviction carried it out, which nothing here or in `tunneld` announced
    /// as a gap because the map is state, not a channel position.
    #[test]
    fn the_activity_map_survives_being_evicted_from_the_ring_by_heartbeats() {
        let mut log = ChannelLog::new(4);
        log.append(models_frame());
        // Far more heartbeats than the ring can hold, so a scan of `buf`
        // alone would find no frame of kind `models` left in it at all.
        for _ in 0..20 {
            log.append(heartbeat_frame());
        }
        let latest = log
            .latest_of_kind(MODELS)
            .expect("the activity map must still be answerable after the ring evicted it");
        assert_eq!(latest.body.as_ref().unwrap()["models"][0]["id"], "m1");
    }

    /// A later map supersedes an earlier one rather than the two coexisting:
    /// this field remembers "the latest", not "the first ever seen".
    #[test]
    fn a_later_activity_map_replaces_the_held_one() {
        let mut log = ChannelLog::new(4);
        log.append(models_frame());
        let mut second = models_frame();
        second.body = Some(serde_json::json!({ "models": [] }));
        log.append(second);
        for _ in 0..10 {
            log.append(heartbeat_frame());
        }
        let latest = log.latest_of_kind(MODELS).expect("a held map");
        assert_eq!(
            latest.body.as_ref().unwrap()["models"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    fn map_piece(seq: u64, part: u32, parts: u32) -> Frame {
        Frame {
            seq,
            part: Some(part),
            parts: Some(parts),
            body: Some(serde_json::json!({ "chunk": format!("{seq}/{part}") })),
            ..models_frame()
        }
    }

    /// A map large enough to be delivered in pieces must still be answerable
    /// to a device that subscribes after it arrived. Holding only whole maps
    /// left a phone opened after a restart with no session list at all once
    /// the map outgrew one frame.
    #[test]
    fn a_split_activity_map_is_held_whole_once_every_piece_has_arrived() {
        let mut log = ChannelLog::new(4);
        log.append(map_piece(7, 0, 2));
        assert!(
            log.latest_map().is_empty(),
            "half a map was answered as though it were the whole of one"
        );
        log.append(map_piece(7, 1, 2));
        for _ in 0..20 {
            log.append(heartbeat_frame());
        }
        let held = log.latest_map();
        let parts: Vec<_> = held.iter().map(|f| (f.seq, f.part)).collect();
        assert_eq!(parts, vec![(7, Some(0)), (7, Some(1))]);
    }

    /// A newer map's first piece must not displace the older complete map
    /// until it is itself complete — and once it is, the older one goes.
    #[test]
    fn a_complete_map_stands_until_a_newer_one_is_complete() {
        let mut log = ChannelLog::new(64);
        log.append(models_frame());
        let whole_seq = log.last_seq();
        log.append(map_piece(whole_seq + 1, 0, 2));
        let held: Vec<_> = log.latest_map().iter().map(|f| f.seq).collect();
        assert_eq!(
            held,
            vec![whole_seq],
            "an incomplete map displaced a whole one"
        );
        log.append(map_piece(whole_seq + 1, 1, 2));
        let held: Vec<_> = log.latest_map().iter().map(|f| (f.seq, f.part)).collect();
        assert_eq!(
            held,
            vec![(whole_seq + 1, Some(0)), (whole_seq + 1, Some(1))]
        );
    }

    /// A kind nothing asks `latest_of_kind` about must not silently start
    /// answering from a durable copy meant only for the activity map. Without
    /// this, a change that generalised the durable slot to every kind — the
    /// natural-looking simplification — would pass unnoticed: this is the
    /// test that would catch it, by pinning that a kind the ring has evicted
    /// stays lost.
    #[test]
    fn a_non_models_kind_is_still_lost_to_ring_eviction() {
        let mut log = ChannelLog::new(2);
        log.append(heartbeat_frame());
        // Two more frames of a different kind fill the ring's two slots,
        // evicting the heartbeat above entirely.
        log.append(models_frame());
        log.append(models_frame());
        assert!(
            log.latest_of_kind("heartbeat").is_none(),
            "a heartbeat frame answered latest_of_kind after the ring evicted \
             it, which only a durable slot for every kind would explain"
        );
    }
}
