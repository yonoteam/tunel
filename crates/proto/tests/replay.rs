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
    pre.seq = 41; // the control plane owns numbering (companion spec §3.2)
    assert_eq!(log.append(pre).seq, 41);
    assert_eq!(log.append(f(2)).seq, 42); // unstamped frames continue the sequence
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
    dup.seq = 41; // exact duplicate redelivery
    assert_eq!(log.append(dup).seq, 41);

    let mut older = f(3);
    older.seq = 5; // out-of-order redelivery
    assert_eq!(log.append(older).seq, 5);

    // neither was inserted; the sequence never went backward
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
    // A split record repeats its sequence on purpose. Dedup that keys on the
    // sequence alone reads pieces 1..3 as duplicates of piece 0 and drops
    // them, leaving a record nothing can rejoin.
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
    // The behaviour the sequence check exists for must survive: the same
    // whole record arriving twice is still one record.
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
    log.append(next); // ring is full; this evicts seq 1's part 0

    // Parts 1 and 2 of seq 1 are still physically in the ring, but part 0 is
    // gone: the record can never be rejoined, so `oldest_held` must not
    // treat it as available the way a genuinely complete record would be.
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
    // A whole record arrives and completes normally: it sits at the front of
    // the ring and would satisfy the old front-only check on its own.
    let mut whole = f(1);
    whole.seq = 1;
    log.append(whole);
    // A 3-part record's middle piece never reaches this log at all -- lost
    // upstream (the control plane's own outbox can evict a queued piece
    // under overflow) rather than evicted from this ring. From in here that
    // looks identical to eviction: the seq is present, the piece isn't.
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
    // A later record closes seq 2's delivery window, so its incompleteness
    // is now permanent rather than possibly still in flight.
    let mut next = f(3);
    next.seq = 3;
    log.append(next);

    // The broken record does not sit at the front of the ring -- a
    // front-only check would see the complete whole record at seq 1 and
    // stop looking, reporting Complete and handing over seq 2's orphaned
    // pieces as if they were fine.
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
    log.append(fr); // exact redelivery of the same piece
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

    // A stale redelivery of the now fully-evicted piece must be rejected,
    // not re-admitted at the back of the ring: appending it there out of
    // order would break the ascending sequence replay_from depends on.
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
