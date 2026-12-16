use axum::http::StatusCode;
use proto::dictation::*;
use proto::frame::{Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tunel_cp::daemon::Cp;
use tunel_cp::registry::ResidentState;
use tunel_cp::testing::{self as cp_testing, CollectedLink, CpBuilder};
use tunneld::dictation::{BeginOutcome, DictationIngressStore};

struct StopRig {
    cp: Arc<Cp>,
    link: CollectedLink,
    _dir: tempfile::TempDir,
}

impl StopRig {
    fn new() -> Self {
        std::fs::create_dir_all("../../tmp/t").unwrap();
        let dir = tempfile::Builder::new()
            .prefix("dict-stop-")
            .tempdir_in("../../tmp/t")
            .unwrap();
        let base = dir
            .path()
            .strip_prefix(std::env::current_dir().unwrap())
            .unwrap();
        let builder = CpBuilder::new(base);
        let cfg = builder.config();
        let cp = builder.open();
        cp_testing::register_resident_at(&cfg.registry_path, "other", ResidentState::Stopped);
        let link = cp_testing::collect(
            cp.clone(),
            std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap(),
        );
        Self {
            cp,
            link,
            _dir: dir,
        }
    }

    fn stop(&self, nonce: &str) {
        let payload = serde_json::json!({
            "action":"stop", "model_id":"other", "nonce":nonce,
            "issued_at":proto::frame::now_ms()
        });
        cp_testing::deliver(
            &self.cp,
            TunToCp::Inbound {
                device_id: "phone".into(),
                frame: Frame {
                    v: PROTO_V,
                    channel: "control".into(),
                    model_id: Some("other".into()),
                    seq: 0,
                    ts: 0,
                    kind: "stop".into(),
                    content_type: "application/json".into(),
                    body: Some(serde_json::json!({
                        "payload":payload.to_string(), "sig":"verified"
                    })),
                    blob_ref: None,
                    part: None,
                    parts: None,
                },
            },
        )
        .unwrap();
        proto::testing::wait("stop acknowledgement under dictation pressure", || {
            Ok(self
                .link
                .sent()
                .iter()
                .any(|message| {
                    matches!(message,
                    CpToTun::Deliver { frame, .. }
                    if frame.kind == "stop_ack"
                    && frame.body.as_ref().is_some_and(|body| body["nonce"] == nonce))
                })
                .then_some(()))
        });
    }
}

impl Drop for StopRig {
    fn drop(&mut self) {
        cp_testing::shutdown(&self.cp);
        self.link.close();
    }
}

fn frame(request: &str) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: Some("untrusted-outer".into()),
        seq: 0,
        ts: 0,
        kind: "dictate_begin".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({"payload": serde_json::json!({
            "action": "dictate_begin", "model_id": "resident", "request_id": request,
            "left_context": "", "right_context": "", "nonce": "nonce", "issued_at": 1
        }).to_string(), "sig": "already-verified-by-session"})),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn begin(store: &DictationIngressStore, device: &str, request: &str) -> String {
    match store.begin(device, frame(request)) {
        BeginOutcome::Ready(ready) => {
            assert_eq!(ready.model_id, "resident");
            ready.token
        }
        _ => panic!("admission failed"),
    }
}

#[test]
fn admission_is_bounded_unique_and_preserves_the_signed_frame() {
    let store = DictationIngressStore::default();
    assert!(matches!(
        store.begin("a", frame("same")),
        BeginOutcome::Failed(DictationFailureReason::Unavailable)
    ));
    let mut relay = store.test_relay();
    let mut tokens = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for i in 0..DICTATION_MAX_ACTIVE_CAPABILITIES {
        let token = begin(&store, &i.to_string(), "same");
        assert_eq!(token.len(), 64);
        assert!(token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(tokens.insert(token.clone()));
        let packet = relay.rx.try_recv().unwrap();
        let DictationIngress::Start {
            ingress_id,
            device_id,
            request_id,
            frame: original,
        } = packet.header
        else {
            panic!("not Start")
        };
        assert_eq!(ingress_id.len(), 64);
        assert!(ingress_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_ne!(ingress_id, token);
        assert!(ids.insert(ingress_id));
        assert_eq!(device_id, i.to_string());
        assert_eq!(request_id, "same");
        assert_eq!(*original, frame("same"));
    }
    assert!(matches!(
        store.begin("0", frame("same")),
        BeginOutcome::Failed(DictationFailureReason::Busy)
    ));
    assert!(matches!(
        store.begin("extra", frame("new")),
        BeginOutcome::Failed(DictationFailureReason::Busy)
    ));
}

#[test]
fn lost_ack_retries_forward_only_one_chunk_and_conflicting_retries_are_terminal() {
    let store = DictationIngressStore::default();
    let mut relay = store.test_relay();
    let token = begin(&store, "a", "r");
    relay.rx.try_recv().unwrap();
    assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::NO_CONTENT);
    // The phone lost the first response, and repeats exactly those bytes.
    assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::NO_CONTENT);
    assert!(matches!(
        relay.rx.try_recv().unwrap().header,
        DictationIngress::Chunk { chunk_seq: 0, .. }
    ));
    assert!(relay.rx.try_recv().is_err());
    assert_eq!(store.retained_bytes(), 2);
    assert_eq!(
        store.append(&token, 1, vec![3, 4, 5, 6]),
        StatusCode::NO_CONTENT
    );
    assert_eq!(store.retained_bytes(), 4);
    relay.rx.try_recv().unwrap();
    assert_eq!(store.append(&token, 1, vec![9, 9]), StatusCode::CONFLICT);
    assert!(matches!(
        relay.rx.try_recv().unwrap().header,
        DictationIngress::Cancel { .. }
    ));
    assert_eq!(store.retained_bytes(), 0);
    assert_eq!(store.finish(&token, 2), StatusCode::NOT_FOUND);
    for wrong in [0, 3, u32::MAX] {
        let token = begin(&store, "a", "r");
        assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::NO_CONTENT);
        assert_eq!(store.append(&token, 1, vec![3, 4]), StatusCode::NO_CONTENT);
        assert_eq!(
            store.append(&token, wrong, vec![3, 4]),
            StatusCode::CONFLICT
        );
        assert_eq!(store.append(&token, 2, vec![3, 4]), StatusCode::NOT_FOUND);
    }
}

#[test]
fn expiry_is_from_admission_and_terminal_only_reclaims_finalizing_identity() {
    let now = Arc::new(Mutex::new(Instant::now()));
    let clock = now.clone();
    let store = DictationIngressStore::with_clock(move || *clock.lock().unwrap());
    let mut relay = store.test_relay();
    let token = begin(&store, "a", "r");
    let DictationIngress::Start { ingress_id, .. } = relay.rx.try_recv().unwrap().header else {
        panic!()
    };
    store.test_terminal(&ingress_id);
    assert_eq!(store.len(), 1, "early Terminal cannot revoke recording");
    *now.lock().unwrap() += Duration::from_millis(DICTATION_CAPABILITY_TTL_MS - 1);
    assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::NO_CONTENT);
    *now.lock().unwrap() += Duration::from_millis(1);
    store.expire();
    assert_eq!(store.len(), 0);
    assert_eq!(store.retained_bytes(), 0);
    assert_eq!(store.cancel(&token), StatusCode::NOT_FOUND);
    let token = begin(&store, "a", "r");
    let id = loop {
        if let DictationIngress::Start { ingress_id, .. } = relay.rx.try_recv().unwrap().header {
            break ingress_id;
        }
    };
    assert_eq!(store.finish(&token, 0), StatusCode::NO_CONTENT);
    store.test_terminal("stale");
    assert_eq!(store.len(), 1);
    store.test_terminal(&id);
    assert_eq!(store.cancel(&token), StatusCode::NOT_FOUND);
}

#[test]
fn finish_is_single_use_and_cancel_retains_authority_while_finalizing() {
    let store = DictationIngressStore::default();
    let mut relay = store.test_relay();
    let token = begin(&store, "a", "r");
    let DictationIngress::Start { ingress_id, .. } = relay.rx.try_recv().unwrap().header else {
        panic!("not Start")
    };
    assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::NO_CONTENT);
    relay.rx.try_recv().unwrap();
    assert_eq!(store.retained_bytes(), 2);
    let barrier = std::sync::Barrier::new(3);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| {
            barrier.wait();
            store.finish(&token, 1)
        });
        let b = s.spawn(|| {
            barrier.wait();
            store.finish(&token, 1)
        });
        barrier.wait();
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!([a, b].contains(&StatusCode::NO_CONTENT));
    assert!([a, b].contains(&StatusCode::CONFLICT));
    let finish = relay.rx.try_recv().unwrap();
    assert_eq!(
        finish.header,
        DictationIngress::Finish {
            ingress_id: ingress_id.clone(),
            chunk_seq: 1,
        }
    );
    assert!(finish.body.is_empty());
    assert!(
        relay.rx.try_recv().is_err(),
        "duplicate Finish was forwarded"
    );
    assert_eq!(store.retained_bytes(), 0);
    assert_eq!(store.cancel(&token), StatusCode::NO_CONTENT);
    assert_eq!(store.cancel(&token), StatusCode::NOT_FOUND);
    assert_eq!(
        relay.rx.try_recv().unwrap().header,
        DictationIngress::Cancel { ingress_id }
    );
    assert!(relay.rx.try_recv().is_err());
}

#[test]
fn pcm_body_and_cumulative_limits_are_enforced_and_cleanup_is_terminal() {
    let store = DictationIngressStore::default();
    let mut relay = store.test_relay();
    let token = begin(&store, "a", "r");
    assert_eq!(
        store.append(&token, 0, vec![0; DICTATION_MAX_BODY_BYTES + 1]),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(store.len(), 0);
    let token = begin(&store, "a", "r");
    let mut total = 0;
    let mut seq = 0;
    while total < DICTATION_MAX_PCM_BYTES {
        while relay.rx.try_recv().is_ok() {}
        let n = DICTATION_MAX_BODY_BYTES.min(DICTATION_MAX_PCM_BYTES - total);
        assert_eq!(
            store.append(&token, seq, vec![0; n]),
            StatusCode::NO_CONTENT
        );
        total += n;
        seq += 1;
    }
    assert_eq!(
        store.append(&token, seq, vec![0; 2]),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(store.retained_bytes(), 0);
}

#[test]
fn relay_saturation_never_waits_and_terminal_saturation_severs_all_sessions() {
    for operation in ["chunk", "finish", "cancel"] {
        let store = DictationIngressStore::default();
        let mut relay = store.test_relay();
        let token = begin(&store, "a", "r");
        for seq in 0..DICTATION_RELAY_CAPACITY - 1 {
            assert_eq!(
                store.append(&token, seq as u32, vec![1, 2]),
                StatusCode::NO_CONTENT
            );
        }
        assert!(matches!(
            store.begin("b", frame("r")),
            BeginOutcome::Failed(DictationFailureReason::Busy)
        ));
        let seq = (DICTATION_RELAY_CAPACITY - 1) as u32;
        let status = match operation {
            "chunk" => store.append(&token, seq, vec![1, 2]),
            "finish" => store.finish(&token, seq),
            _ => store.cancel(&token),
        };
        assert_eq!(
            status,
            if operation == "cancel" {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        );
        assert_eq!(store.len(), 0);
        assert_eq!(store.retained_bytes(), 0);
        assert!(relay.closed.try_recv().is_ok());
        assert_eq!(store.append(&token, seq, vec![1, 2]), StatusCode::NOT_FOUND);
        assert!(matches!(
            store.begin("a", frame("r")),
            BeginOutcome::Failed(DictationFailureReason::Unavailable)
        ));
    }
}

#[tokio::test]
async fn body_held_open_at_the_maximum_allowance_is_bounded_and_erased_on_deadline() {
    use axum::body::Body;
    use futures_util::StreamExt;
    use tunneld::dictation::BODY_DEADLINE;
    assert_eq!(BODY_DEADLINE, Duration::from_secs(5));
    assert_eq!(DICTATION_MAX_BODY_BYTES, 65_536);
    assert_eq!(DICTATION_MAX_PCM_BYTES, 3_840_000);
    assert_eq!(DICTATION_CAPABILITY_TTL_MS, 180_000);
    assert_eq!(DICTATION_RELAY_CAPACITY, 64);
    let store = DictationIngressStore::default();
    let _relay = store.test_relay();
    let token = begin(&store, "a", "r");
    assert_eq!(
        store
            .body(
                &token,
                Body::from(vec![0; DICTATION_MAX_BODY_BYTES + 1]),
                DICTATION_MAX_BODY_BYTES
            )
            .await,
        Err(StatusCode::PAYLOAD_TOO_LARGE)
    );
    assert_eq!(store.len(), 0);
    let token = begin(&store, "a", "r");
    store.append(&token, 0, vec![1, 2]);
    // The client has filled the entire per-request allowance but withholds
    // EOF. Keeping this exact pressure live is the mechanism-level half of
    // the real-Noise Stop isolation walkthrough.
    let at_limit_then_open = futures_util::stream::once(async {
        Ok::<Vec<u8>, std::io::Error>(vec![0; DICTATION_MAX_BODY_BYTES])
    })
    .chain(futures_util::stream::pending());
    let body_store = store.clone();
    let body_token = token.clone();
    let held = tokio::spawn(async move {
        body_store
            .body(
                &body_token,
                Body::from_stream(at_limit_then_open),
                DICTATION_MAX_BODY_BYTES,
            )
            .await
    });
    proto::testing::wait_async("maximum-sized body remains held open", || async {
        Ok((store.reading_bodies() == 1).then_some(()))
    })
    .await;
    assert_eq!(
        store.len(),
        1,
        "body pressure ended before the control-path check"
    );
    let stop = StopRig::new();
    stop.stop("maximum-body-pressure");
    assert_eq!(
        store.reading_bodies(),
        1,
        "body pressure ended before Stop completed"
    );
    assert_eq!(
        store.len(),
        1,
        "the held capability disappeared before Stop completed"
    );
    let result = tokio::time::timeout(BODY_DEADLINE + proto::testing::WAIT, held)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result, Err(StatusCode::REQUEST_TIMEOUT));
    assert_eq!(store.retained_bytes(), 0);
    assert_eq!(store.len(), 0);
}

#[test]
fn a_full_dedicated_relay_queue_remains_full_when_the_real_control_handler_acks_stop() {
    let store = DictationIngressStore::default();
    let _relay = store.test_relay();
    let token = begin(&store, "a", "r");
    // The `Start` packet occupies one slot. Fill every remaining slot before checking Stop
    // isolation.
    for seq in 0..DICTATION_RELAY_CAPACITY - 1 {
        assert_eq!(
            store.append(&token, seq as u32, vec![1, 2]),
            StatusCode::NO_CONTENT
        );
    }
    let stop = StopRig::new();
    stop.stop("full-dictation-relay");
    assert_eq!(store.len(), 1, "relay pressure ended before Stop completed");
    assert_eq!(
        store.append(&token, (DICTATION_RELAY_CAPACITY - 1) as u32, vec![1, 2]),
        StatusCode::SERVICE_UNAVAILABLE,
        "the dedicated relay was not still full at Stop completion"
    );
}

#[tokio::test]
async fn simultaneous_body_readers_are_globally_bounded() {
    use axum::body::Body;
    let store = DictationIngressStore::default();
    let _relay = store.test_relay();
    let token = begin(&store, "a", "r");
    let mut readers = Vec::new();
    for _ in 0..DICTATION_MAX_ACTIVE_CAPABILITIES {
        let store = store.clone();
        let token = token.clone();
        readers.push(tokio::spawn(async move {
            let stalled = Body::from_stream(futures_util::stream::pending::<
                Result<Vec<u8>, std::io::Error>,
            >());
            store.body(&token, stalled, DICTATION_MAX_BODY_BYTES).await
        }));
    }
    proto::testing::wait_async("bounded readers all started", || async {
        Ok((store.reading_bodies() == DICTATION_MAX_ACTIVE_CAPABILITIES).then_some(()))
    })
    .await;
    assert_eq!(
        store.body(&token, Body::empty(), 0).await,
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert!(store.is_empty());
    for task in readers {
        task.abort();
        let _ = task.await;
    }
    assert_eq!(store.reading_bodies(), 0);
}

#[test]
fn pcm_samples_are_little_endian_i16_and_finalizing_chunks_cannot_revive_recording() {
    assert_eq!(DICTATION_PCM_SAMPLE_RATE_HZ, 16_000);
    assert_eq!(DICTATION_PCM_CHANNELS, 1);
    assert_eq!(DICTATION_PCM_SAMPLE_BYTES, 2);
    assert_eq!(
        serde_json::to_value(DictationAudioFormat::PcmS16le16khzMono).unwrap(),
        "pcm_s16le_16khz_mono"
    );
    let store = DictationIngressStore::default();
    let mut relay = store.test_relay();
    let token = begin(&store, "a", "r");
    assert_eq!(store.append(&token, 0, vec![1]), StatusCode::CONFLICT);
    assert_eq!(store.len(), 0);
    let token = begin(&store, "a", "r");
    assert_eq!(store.finish(&token, 0), StatusCode::NO_CONTENT);
    assert_eq!(store.append(&token, 0, vec![1, 2]), StatusCode::CONFLICT);
    assert_eq!(store.cancel(&token), StatusCode::NO_CONTENT);
    let mut kinds = Vec::new();
    while let Ok(packet) = relay.rx.try_recv() {
        kinds.push(packet.header);
    }
    assert!(!kinds
        .iter()
        .any(|h| matches!(h, DictationIngress::Chunk { .. })));
}

#[tokio::test]
async fn rejected_cgroup_cannot_install_or_consume_and_verified_reconnect_starts_empty() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dictation.sock");
    let listener = tunneld::dictation_link::bind(&path).unwrap();
    let store = DictationIngressStore::default();
    let verified = Arc::new(AtomicBool::new(false));
    let read_verified = verified.clone();
    let runner = tokio::spawn(tunneld::dictation_link::run(
        store.clone(),
        Some(listener),
        Some("cp.service".into()),
        move |_| {
            Ok(if read_verified.load(Ordering::SeqCst) {
                "0::/cp.service"
            } else {
                "0::/resident-cp.service-x"
            }
            .to_string())
        },
    ));
    let mut rejected = tokio::net::UnixStream::connect(&path).await.unwrap();
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(proto::testing::WAIT, rejected.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(!store.connected());
    assert!(matches!(
        store.begin("a", frame("r")),
        BeginOutcome::Failed(DictationFailureReason::Unavailable)
    ));
    verified.store(true, Ordering::SeqCst);
    let mut accepted = tokio::net::UnixStream::connect(&path).await.unwrap();
    proto::testing::wait_async("verified relay installed", || async {
        Ok(store.connected().then_some(()))
    })
    .await;
    let token = begin(&store, "a", "r");
    store.append(&token, 0, vec![1, 2]);
    accepted.shutdown().await.unwrap();
    drop(accepted);
    proto::testing::wait_async("disconnect erases capabilities", || async {
        Ok((!store.connected()).then_some(()))
    })
    .await;
    assert_eq!(store.len(), 0);
    assert_eq!(store.retained_bytes(), 0);
    let mut next = tokio::net::UnixStream::connect(&path).await.unwrap();
    proto::testing::wait_async("new relay installed", || async {
        Ok(store.connected().then_some(()))
    })
    .await;
    assert_eq!(store.append(&token, 1, vec![3, 4]), StatusCode::NOT_FOUND);
    let fresh = begin(&store, "a", "fresh");
    let len = next.read_u32().await.unwrap() as usize;
    let mut json = vec![0; len];
    next.read_exact(&mut json).await.unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(
        envelope["header"]["request_id"], "fresh",
        "nothing from previous relay may replay"
    );
    assert_ne!(fresh, token);
    runner.abort();
    let _ = runner.await;
    assert!(store.is_empty());
}

#[tokio::test]
async fn saturated_cancel_closes_the_real_duplex_socket_and_erases_other_sessions() {
    use tokio::io::AsyncReadExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dictation.sock");
    let listener = tunneld::dictation_link::bind(&path).unwrap();
    let store = DictationIngressStore::default();
    let runner = tokio::spawn(tunneld::dictation_link::run(
        store.clone(),
        Some(listener),
        Some("cp.service".into()),
        |_| Ok("0::/cp.service".into()),
    ));
    let mut cp = tokio::net::UnixStream::connect(&path).await.unwrap();
    proto::testing::wait_async("real relay installed", || async {
        Ok(store.connected().then_some(()))
    })
    .await;
    // No await between admission and saturation: on this current-thread
    // runtime the real writer cannot drain while these synchronous calls run.
    let a = begin(&store, "a", "r");
    let b = begin(&store, "b", "r");
    for seq in 0..DICTATION_RELAY_CAPACITY - 2 {
        assert_eq!(
            store.append(&a, seq as u32, vec![1, 2]),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(store.cancel(&a), StatusCode::NO_CONTENT);
    assert_eq!(store.cancel(&b), StatusCode::NOT_FOUND);
    assert_eq!(store.retained_bytes(), 0);
    let mut bytes = Vec::new();
    tokio::time::timeout(
        proto::testing::WAIT,
        (&mut cp)
            .take(
                (DICTATION_RELAY_CAPACITY
                    * (DICTATION_MAX_HEADER_BYTES + DICTATION_MAX_BODY_BYTES + 4)
                    + 1) as u64,
            )
            .read_to_end(&mut bytes),
    )
    .await
    .expect("severed relay did not close its socket")
    .unwrap();
    assert!(!store.connected());
    runner.abort();
    let _ = runner.await;
}
