use proto::frame::{Frame, PROTO_V};
use proto::replay::{ChannelLog, Replay};

fn f(n: u64) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "trace/m1".into(),
        model_id: Some("m1".into()),
        seq: 0,
        ts: n,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "n": n })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn seqs(frames: &[Frame]) -> Vec<u64> {
    frames.iter().map(|x| x.seq).collect()
}

#[test]
fn assigns_monotonic_seq_from_1() {
    let mut log = ChannelLog::new(10);
    assert_eq!(
        (1..=3).map(|n| log.append(f(n)).seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(log.last_seq(), 3);
}

#[test]
fn replay_complete_from_middle_and_from_zero() {
    let mut log = ChannelLog::new(10);
    for n in 1..=5 {
        log.append(f(n));
    }
    match log.replay_from(2) {
        Replay::Complete(v) => assert_eq!(seqs(&v), vec![3, 4, 5]),
        _ => panic!("expected Complete"),
    }
    match log.replay_from(0) {
        Replay::Complete(v) => assert_eq!(seqs(&v), vec![1, 2, 3, 4, 5]),
        _ => panic!("expected Complete"),
    }
}

#[test]
fn replay_empty_when_up_to_date() {
    let mut log = ChannelLog::new(10);
    log.append(f(1));
    match log.replay_from(1) {
        Replay::Complete(v) => assert!(v.is_empty()),
        _ => panic!("expected Complete"),
    }
}

#[test]
fn replay_truncated_after_eviction() {
    let mut log = ChannelLog::new(3);
    for n in 1..=10 {
        log.append(f(n));
    }
    match log.replay_from(2) {
        Replay::Truncated {
            available,
            missing_from,
            missing_to,
        } => {
            assert_eq!(seqs(&available), vec![8, 9, 10]);
            assert_eq!((missing_from, missing_to), (3, 7));
        }
        _ => panic!("expected Truncated"),
    }
}

#[test]
fn adopts_prestamped_seq_from_control_plane() {
    let mut log = ChannelLog::new(10);
    let mut pre = f(1);
    pre.seq = 41; // the control plane assigns sequence numbers
    assert_eq!(log.append(pre).seq, 41);
    assert_eq!(log.append(f(2)).seq, 42);
    assert_eq!(log.last_seq(), 42);
}

#[test]
fn replay_from_u64_max_means_live_only() {
    let mut log = ChannelLog::new(3);
    log.append(f(1));
    match log.replay_from(u64::MAX) {
        Replay::Complete(v) => assert!(v.is_empty()),
        _ => panic!("expected Complete"),
    }
}

#[test]
fn ignores_duplicate_and_lower_prestamped_seq() {
    let mut log = ChannelLog::new(10);
    let mut pre = f(1);
    pre.seq = 41;
    log.append(pre);

    let mut dup = f(2);
    dup.seq = 41;
    assert_eq!(log.append(dup).seq, 41);

    let mut older = f(3);
    older.seq = 5;
    assert_eq!(log.append(older).seq, 5);

    // Neither redelivery was inserted, so the sequence did not go backward.
    assert_eq!(log.last_seq(), 41);
    match log.replay_from(0) {
        Replay::Truncated {
            available,
            missing_from,
            missing_to,
        } => {
            assert_eq!(
                available.iter().map(|x| x.seq).collect::<Vec<_>>(),
                vec![41]
            );
            assert_eq!((missing_from, missing_to), (1, 40));
        }
        _ => panic!("expected Truncated"),
    }
}

#[test]
fn every_piece_of_a_split_record_is_held() {
    let mut log = ChannelLog::new(64);
    for part in 0..4u32 {
        let mut fr = f(7);
        fr.seq = 7;
        fr.part = Some(part);
        fr.parts = Some(4);
        log.append(fr);
    }
    // Every piece of a split record carries the same sequence number.
    // Deduplication keyed on the sequence alone drops pieces 1 to 3 as
    // duplicates of piece 0, and the record can no longer be rejoined.
    let held = match log.replay_from(6) {
        Replay::Complete(fs) => fs,
        Replay::Truncated { available, .. } => available,
    };
    assert_eq!(held.len(), 4);
    assert_eq!(
        held.iter().filter_map(|fr| fr.part).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
}

#[test]
fn a_genuine_replay_of_a_whole_record_is_still_dropped() {
    // The sequence check still drops a whole record delivered twice.
    let mut log = ChannelLog::new(64);
    let mut fr = f(7);
    fr.seq = 7;
    log.append(fr.clone());
    log.append(fr);
    let held = match log.replay_from(6) {
        Replay::Complete(fs) => fs,
        Replay::Truncated { available, .. } => available,
    };
    assert_eq!(held.len(), 1);
}

#[test]
fn a_record_missing_its_earliest_piece_is_reported_truncated_not_complete() {
    let mut log = ChannelLog::new(3);
    for part in 0..3u32 {
        let mut fr = f(1);
        fr.seq = 1;
        fr.part = Some(part);
        fr.parts = Some(3);
        log.append(fr);
    }
    let mut next = f(2);
    next.seq = 2;
    log.append(next); // the ring is full, so this evicts part 0 of seq 1

    // Parts 1 and 2 of seq 1 are still in the ring, but without part 0 the
    // record cannot be rejoined, so `oldest_held` must not count it as
    // available.
    match log.replay_from(0) {
        Replay::Truncated {
            missing_from,
            missing_to,
            ..
        } => {
            assert_eq!((missing_from, missing_to), (1, 1));
        }
        Replay::Complete(fs) => panic!("expected Truncated, got Complete({fs:?})"),
    }
}

#[test]
fn a_record_that_never_finished_arriving_is_reported_missing_even_mid_buffer() {
    let mut log = ChannelLog::new(64);
    // A complete unsplit record at the front of the ring. A check of the
    // front record alone would pass on it.
    let mut whole = f(1);
    whole.seq = 1;
    log.append(whole);
    // The middle piece of a 3-part record never reaches this log. The
    // control plane's outbox can evict a queued piece when it overflows. The
    // log cannot tell that from eviction out of its own ring: the sequence
    // number is present and the piece is not.
    let mut part0 = f(2);
    part0.seq = 2;
    part0.part = Some(0);
    part0.parts = Some(3);
    log.append(part0);
    let mut part2 = f(2);
    part2.seq = 2;
    part2.part = Some(2);
    part2.parts = Some(3);
    log.append(part2);
    // A later record means no further piece of seq 2 will arrive, so the
    // record is permanently incomplete rather than still in flight.
    let mut next = f(3);
    next.seq = 3;
    log.append(next);

    // The incomplete record is not at the front of the ring. A check of the
    // front record alone would find seq 1 complete, report `Complete`, and
    // return the two pieces of seq 2 as if the record were whole.
    match log.replay_from(0) {
        Replay::Truncated {
            available,
            missing_from,
            missing_to,
        } => {
            assert_eq!((missing_from, missing_to), (1, 2));
            assert_eq!(
                available.iter().map(|fr| fr.seq).collect::<Vec<_>>(),
                vec![3]
            );
        }
        Replay::Complete(fs) => panic!("expected Truncated, got Complete({fs:?})"),
    }
}

#[test]
fn a_duplicate_piece_is_not_held_twice() {
    let mut log = ChannelLog::new(64);
    let mut fr = f(7);
    fr.seq = 7;
    fr.part = Some(1);
    fr.parts = Some(3);
    log.append(fr.clone());
    log.append(fr);
    let held = match log.replay_from(6) {
        Replay::Complete(fs) => fs,
        Replay::Truncated { available, .. } => available,
    };
    assert_eq!(held.len(), 1, "the same piece was held twice: {held:?}");
}

#[test]
fn a_redelivered_piece_whose_record_was_fully_evicted_is_not_re_admitted_out_of_order() {
    let mut log = ChannelLog::new(2);
    let mut part0 = f(1);
    part0.seq = 1;
    part0.part = Some(0);
    part0.parts = Some(2);
    log.append(part0.clone());

    let mut part1 = f(1);
    part1.seq = 1;
    part1.part = Some(1);
    part1.parts = Some(2);
    log.append(part1);

    // Two more whole records push both pieces of seq 1 out of a 2-slot ring.
    let mut w2 = f(2);
    w2.seq = 2;
    log.append(w2);
    let mut w3 = f(3);
    w3.seq = 3;
    log.append(w3);

    // A redelivery of a piece whose record was fully evicted must be
    // dropped. Appending it at the back of the ring would break the
    // ascending sequence order that `replay_from` depends on.
    log.append(part0);

    let seqs: Vec<u64> = match log.replay_from(0) {
        Replay::Complete(fs) => fs.iter().map(|fr| fr.seq).collect(),
        Replay::Truncated { available, .. } => available.iter().map(|fr| fr.seq).collect(),
    };
    assert_eq!(seqs, vec![2, 3]);
    assert!(
        seqs.windows(2).all(|w| w[0] <= w[1]),
        "sequence order broke: {seqs:?}"
    );
}
