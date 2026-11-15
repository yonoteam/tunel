use proto::frame::{Frame, PROTO_V};
use tunneld::hub::Hub;

fn f(channel: &str) -> Frame {
    Frame {
        v: PROTO_V,
        channel: channel.into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({})),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[tokio::test]
async fn ingest_stamps_per_channel_seq_and_ts_and_broadcasts() {
    let mut hub = Hub::new(16);
    let mut rx = hub.subscribe_live();
    let a1 = hub.ingest(f("trace/a"));
    let b1 = hub.ingest(f("trace/b"));
    let a2 = hub.ingest(f("trace/a"));
    assert_eq!((a1.seq, b1.seq, a2.seq), (1, 1, 2));
    assert!(a1.ts > 0);
    assert_eq!(rx.recv().await.unwrap().channel, "trace/a");
    assert_eq!(rx.recv().await.unwrap().channel, "trace/b");
    assert_eq!(rx.recv().await.unwrap().seq, 2);
}

#[tokio::test]
async fn oversized_frame_is_not_stored_or_broadcast() {
    let mut hub = Hub::new(16);
    let mut rx = hub.subscribe_live();

    let mut huge = f("trace/a");
    huge.body = Some(serde_json::json!({ "blob": "x".repeat(60 * 1024) }));
    hub.ingest(huge);

    let normal = f("trace/a");
    hub.ingest(normal);

    assert_eq!(rx.recv().await.unwrap().seq, 1);
    match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
        Err(_) => {} // no second frame arrived: oversized frame was never broadcast
        Ok(other) => panic!("unexpected extra frame: {other:?}"),
    }

    let frames = match hub.replay("trace/a", 0, 0) {
        proto::replay::Replay::Complete(frames) => frames,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].seq, 1);
}

#[tokio::test]
async fn duplicate_prestamped_frame_is_not_broadcast() {
    let mut hub = Hub::new(16);
    let mut rx = hub.subscribe_live();

    let mut first = f("trace/a");
    first.seq = 3;
    hub.ingest(first);

    let mut dup = f("trace/a");
    dup.seq = 3; // control-plane redelivery of the same seq
    hub.ingest(dup);

    let mut next = f("trace/a");
    next.seq = 4;
    hub.ingest(next);

    assert_eq!(rx.recv().await.unwrap().seq, 3);
    // the duplicate was rejected by the log, so it must not appear here:
    assert_eq!(rx.recv().await.unwrap().seq, 4);
}

#[tokio::test]
async fn every_piece_of_a_split_record_is_broadcast_live() {
    let mut hub = Hub::new(16);
    let mut rx = hub.subscribe_live();
    // A record too large for one frame arrives as several frames sharing its
    // sequence, told apart by `part` — exactly as the control plane delivers
    // them. A dedup gate that infers "is this new" from "did the sequence
    // advance" sees every piece after the first as a repeat of the first and
    // never broadcasts it, so a live subscriber would see only part 0 of the
    // largest thing a resident did.
    for part in 0..3u32 {
        let mut piece = f("trace/a");
        piece.seq = 1;
        piece.part = Some(part);
        piece.parts = Some(3);
        hub.ingest(piece);
    }
    let mut got = Vec::new();
    for _ in 0..3u32 {
        let frame = tokio::time::timeout(proto::testing::WAIT, rx.recv())
            .await
            .expect("timed out waiting for a piece to be broadcast")
            .unwrap();
        got.push(frame.part);
    }
    assert_eq!(got, vec![Some(0), Some(1), Some(2)]);
}
