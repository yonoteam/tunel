use std::collections::VecDeque;

use crate::frame::Frame;
use crate::payload::MODELS;

#[derive(Debug)]
pub struct ChannelLog {
    cap: usize,
    next_seq: u64,
    buf: VecDeque<Frame>,
    /// The latest activity-map frame, kept for the life of this log rather
    /// than bounded by `cap`.
    ///
    /// The map is published only when it changes. Heartbeats arrive every few
    /// seconds and carry no map, so on a channel with no changes they evict
    /// the map from `buf` long before the map is out of date. A device that
    /// subscribed after that eviction received no map until the next change:
    /// a phone closed for hours opened to a session list without sessions
    /// that were running, even though the file explorer, which requests its
    /// data, showed them active.
    ///
    /// One frame for a whole map, or every piece of a split map in `part`
    /// order. A map grows with every finished sub-agent row and can exceed
    /// one frame. Keeping only whole maps then kept nothing, and a phone
    /// opened after a restart drew an empty session list.
    latest_map: Vec<Frame>,
    /// The pieces received so far of a split map. They replace `latest_map`
    /// only once every piece is present, so a subscriber never receives part
    /// of a map.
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

/// The sequence `append` gave a frame, and whether this call stored it.
///
/// A caller deciding whether to rebroadcast a frame live cannot infer that
/// from `seq` alone: a split record repeats its sequence across several
/// frames, so an advanced sequence means a new frame only for a whole record.
/// The `stored` field is `false` for a duplicate or stale redelivery, and for
/// a piece that duplicates one already held, so no caller has to derive it
/// from a sequence comparison that is wrong for split records.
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

    /// Keeps a nonzero sequence already stamped on the frame, because the
    /// control plane assigns sequences, and assigns the next sequence only to
    /// a frame that arrives with sequence 0. A stamped sequence at or below
    /// `last_seq()` is a duplicate or out-of-order redelivery (for example a
    /// replay after the control plane reconnects). Storing it would move the
    /// sequence backwards and break the ascending order `replay_from` depends
    /// on, so it is dropped, except for a missing piece of a split record
    /// (see `is_new_piece`).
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
        // Recorded before the ring eviction. A piece of a split map is kept
        // in `arriving_map` until the other pieces arrive, because no reader
        // can use part of a map as the latest map.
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

    /// Whether this is a missing piece of a record already partly held,
    /// rather than a record arriving a second time.
    ///
    /// A record too large for one frame is delivered as several frames sharing
    /// its sequence, distinguished by `part`. The sequence alone does not
    /// identify a frame, and a check that assumed it did would keep only the
    /// first piece. The record could then never be rejoined, and the phone
    /// would show a blank in place of the resident's largest output.
    ///
    /// Requires `f.seq` to be no older than the front of the ring. Otherwise a
    /// stale redelivery of a piece whose record was already evicted would not
    /// match any held frame, because the ring keeps no record of evicted
    /// frames, and would be pushed onto the back of the ring at its old, small
    /// sequence. That would break the ascending order `replay_from` relies on.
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
    /// For the kinds that carry state rather than an event, the activity map
    /// above all, a subscriber needs the current state, not only the events
    /// since its cursor.
    ///
    /// The activity map is answered from `latest_map`, which `cap` does not
    /// bound, rather than from a scan of `buf`. A scan would find the map
    /// only while the ring still held it, which depends on the ring's capacity
    /// rather than on whether a map was received. Every other kind is answered
    /// from `buf`: no caller asks for another kind, and keeping a durable copy
    /// of one would use memory for nothing.
    pub fn latest_of_kind(&self, kind: &str) -> Option<&Frame> {
        if kind == MODELS {
            // Only a whole map is one frame. A split map has no single frame
            // that represents it, and `latest_map` returns its pieces.
            return match self.latest_map.as_slice() {
                [whole] if whole.parts.is_none() => Some(whole),
                _ => None,
            };
        }
        self.buf.iter().rev().find(|f| f.kind == kind)
    }

    /// Frames with sequence above `after`, with everything already evicted
    /// reported as missing. A record present in the ring but missing a piece
    /// that can no longer arrive is excluded as if it had been evicted, so it
    /// is never returned alongside a gap that reports it missing. With
    /// `after = u64::MAX` nothing is replayed, and the subscriber receives
    /// only live frames.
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

    /// Like `replay_from`, keeping only the newest `tail` records and
    /// reporting everything older as missing.
    ///
    /// A phone opening a session needs the end of the conversation. Without a
    /// tail it received every record the ring held, rendered one after
    /// another, for a trace whose store had grown to eleven megabytes. The
    /// shortened history must still say it is shortened: the records cut are
    /// reported through the same `Truncated` an eviction produces, so the app
    /// draws its existing gap marker and can request them.
    ///
    /// A `tail` of 0 means no limit, which a reconnect uses: it carries its
    /// own cursor and needs everything after it.
    ///
    /// The count is of *records*, not frames: a record too large for one frame
    /// is several frames sharing a sequence, and sending only some of them
    /// made the resident's largest output render as a blank.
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
        // Distinct sequences, oldest first, so the cut falls between records
        // when a record occupies several frames.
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
    /// A record can lack a piece in two ways. The ring evicts by frame, not by
    /// record, so it can evict some pieces of a split record and keep the
    /// rest. Or a piece never reaches this log: the control plane's outbox
    /// evicts on overflow before sending, and in this log that looks the same
    /// as a piece the ring evicted. In both cases, reporting the record's
    /// sequence as held would let a replay send a client a fragment it can
    /// never rejoin with no gap reported, the silent loss this log exists to
    /// prevent. So the scan must not stop at the front of the ring: a record
    /// with missing pieces can be anywhere in the buffer, between intact
    /// records.
    ///
    /// A record is reported missing only once its delivery has finished, that
    /// is once `next_seq` exceeds `seq + 1`, which happens only after a frame
    /// of a *later* record has been appended. Delivery is ordered, so by then
    /// every piece of the earlier record has been sent to the log, and a
    /// record still incomplete will never be completed. Before then, an
    /// incomplete record cannot be distinguished from one still arriving, and
    /// reporting it missing would be wrong.
    ///
    /// The boundary returned is one past the *last* finished incomplete
    /// record, not the first, because every record from the boundary on must
    /// be whole. The cost is that an intact record before or between
    /// incomplete ones is also reported missing, because `Truncated` can
    /// express only one contiguous gap. The alternative, a hole in `available`
    /// with no gap reported, is what this function exists to prevent, so the
    /// trade is deliberate.
    ///
    /// Not detected: a record whose later pieces evict its earlier ones before
    /// any following record exists. Its delivery has not finished, so nothing
    /// in the log distinguishes it from a record still being appended.
    fn oldest_held(&self) -> u64 {
        let Some(front_seq) = self.buf.front().map(|f| f.seq) else {
            return self.next_seq;
        };
        // Only a split record can be incomplete, and only a piece of a split
        // record carries `parts`. If no frame in the ring carries it, every
        // record is whole and the completeness scan would return the front of
        // the ring, so return that directly. This runs inside `replay_from`,
        // on every `Subscribe` while the hub's single mutex is held, so the
        // common case (the control channel, and any trace channel that has
        // never split a record) must not pay for a scan that is
        // O(distinct seqs * ring length) with a `Vec` allocation per sequence.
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
    /// A whole record carries no `parts`, so any frame for `seq` is enough. A
    /// split record is complete only when a frame for every index `0..parts`
    /// is present. Each piece carries its own `parts` count, so the check
    /// works even when part 0 is the piece that was evicted.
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

    /// A phone opening a session needs the end of the conversation, not all
    /// of it: a trace that ran overnight replayed every record visibly, one
    /// after another, and the channel held 11 MB. Everything older must still
    /// arrive as a reported gap, which the app draws as a marker to tap.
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

    /// A tail longer than the log is not a gap. Reporting one would show a
    /// marker for records that were never written, and tapping it would
    /// always fetch nothing.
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
    /// is several frames sharing a sequence, and sending only some of them
    /// made the resident's largest output render as a blank. A record is
    /// either wholly in the tail or wholly behind the gap marker.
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

    /// A reconnect asks for a tail of 0, which must behave as the plain replay
    /// does rather than reporting a gap over the whole channel.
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

    /// The completeness scan of `oldest_held` without its short-circuit, kept
    /// as a test oracle. It is O(distinct seqs * ring length) whether or not
    /// anything in the ring is split, the cost the short-circuit avoids on
    /// the common channel that never splits a record.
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

    /// Every frame here is a whole record, so the short-circuit in
    /// `oldest_held` is taken on every call. It must return exactly what the
    /// full completeness scan returns, including once the ring is full and
    /// evicting, when `front_seq` moves.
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

    /// Pins the short-circuit's value, not only its agreement with the
    /// oracle: with nothing split in the ring, the oldest held sequence is the
    /// front of the ring.
    #[test]
    fn short_circuit_reports_the_front_of_the_ring_directly() {
        let mut log = ChannelLog::new(3);
        for n in 1..=10u64 {
            log.append(f(n));
        }
        assert_eq!(log.oldest_held(), log.buf.front().unwrap().seq);
    }

    /// The short-circuit's condition, that no frame in the ring carries
    /// `parts`, must stop holding as soon as a split piece is appended. A
    /// record still arriving must go through the full scan and be reported
    /// missing once its delivery finishes incomplete, rather than be returned
    /// as held by the short-circuit.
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

    /// A phone closed long enough for heartbeats alone to fill the ring past
    /// its capacity must still receive the activity map when it reconnects.
    /// A scan of `buf` finds the map only while it is within the ring's
    /// `cap` frames, and after eviction returns nothing. Neither this log nor
    /// `tunneld` reports that as a gap, because the map is state, not a
    /// channel position.
    #[test]
    fn the_activity_map_survives_being_evicted_from_the_ring_by_heartbeats() {
        let mut log = ChannelLog::new(4);
        log.append(models_frame());
        // More heartbeats than the ring can hold, so a scan of `buf` alone
        // would find no frame of kind `models`.
        for _ in 0..20 {
            log.append(heartbeat_frame());
        }
        let latest = log
            .latest_of_kind(MODELS)
            .expect("the activity map must still be answerable after the ring evicted it");
        assert_eq!(latest.body.as_ref().unwrap()["models"][0]["id"], "m1");
    }

    /// A later map replaces an earlier one: the log keeps the latest map,
    /// not the first one received.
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

    /// A map delivered in pieces must still be returned to a device that
    /// subscribes after it arrived. Keeping only whole maps left a phone
    /// opened after a restart with an empty session list once the map
    /// exceeded one frame.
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

    /// A newer map's pieces must not replace the older complete map until the
    /// newer map is complete, and then the newer map replaces it.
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

    /// For any kind other than the activity map, `latest_of_kind` must answer
    /// from the ring, not from a durable copy. Extending the durable copy to
    /// every kind looks like a simplification and would otherwise pass
    /// unnoticed. This test detects it by pinning that a non-map kind evicted
    /// from the ring is no longer returned.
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
