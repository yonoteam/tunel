use proto::frame::{Frame, PROTO_V};
use proto::identity::Keys;
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait_async, window_async, WAIT};
use proto::wire::{ClientMsg, ServerMsg};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tunneld::config::Config;
use tunneld::pairing_bundle::sha256_fingerprint;
use tunneld::registry::Registry;

fn dictation_begin(keys: &Keys, request: &str) -> Frame {
    Frame {
        channel: "control".into(),
        kind: "dictate_begin".into(),
        seq: 0,
        body: Some(proto::identity::signed_body(
            keys,
            &serde_json::json!({
                "action": "dictate_begin", "model_id": "m1", "request_id": request,
                "left_context": "", "right_context": "", "nonce": format!("begin-{request}"),
                "issued_at": proto::frame::now_ms()
            }),
        )),
        ..trace(0)
    }
}

async fn assert_dictation_http(response: reqwest::Response, status: u16) {
    assert_eq!(response.status().as_u16(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.bytes().await.unwrap().is_empty());
}

async fn dictation_packet(
    stream: &mut tokio::net::UnixStream,
) -> (proto::dictation::DictationIngress, Vec<u8>) {
    use proto::dictation::*;
    tokio::time::timeout(WAIT, async {
        let len = stream.read_u32().await.unwrap() as usize;
        assert!(len <= DICTATION_MAX_HEADER_BYTES);
        let mut bytes = vec![0; len + 4];
        bytes[..4].copy_from_slice(&(len as u32).to_be_bytes());
        stream.read_exact(&mut bytes[4..]).await.unwrap();
        let header: serde_json::Value = serde_json::from_slice(&bytes[4..]).unwrap();
        let body_len = header["body_len"].as_u64().unwrap() as usize;
        assert!(body_len <= DICTATION_MAX_BODY_BYTES);
        let start = bytes.len();
        bytes.resize(start + body_len, 0);
        stream.read_exact(&mut bytes[start..]).await.unwrap();
        read_packet(
            &mut bytes.as_slice(),
            DICTATION_MAX_HEADER_BYTES,
            DICTATION_MAX_BODY_BYTES,
        )
        .unwrap()
    })
    .await
    .expect("dictation packet")
}

async fn dictation_phone(cfg: &Config, served: &tunneld::Served) -> (Keys, client_core::Client) {
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let keys = Keys::generate();
    let server = Keys::load(&cfg.keys_path).unwrap();
    let client = client_core::pair(
        &format!("ws://{}/ws", served.addr),
        &token,
        "phone",
        &keys,
        &server.noise_pub,
    )
    .await
    .unwrap();
    (keys, client)
}

async fn dictation_ready(client: &mut client_core::Client) -> proto::dictation::DictationReady {
    use proto::payload::ServerPayload;
    let ServerMsg::Frame { frame } = recv_frame(client).await else {
        panic!("not a frame")
    };
    assert_eq!(frame.channel, "control");
    assert_eq!(frame.seq, 0);
    proto::dictation::DictationReady::from_frame(&frame).unwrap()
}

#[tokio::test]
async fn dictation_final_returns_to_its_origin_when_the_same_phone_has_two_connections() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut relay = tokio::net::UnixStream::connect(cfg.dictation_socket_path())
        .await
        .unwrap();
    wait_async("dictation connection", || async {
        Ok(served.app.dictation.connected().then_some(()))
    })
    .await;
    let control = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_control_read, mut control_write) = control.into_split();
    let (keys, mut speaking) = dictation_phone(&cfg, &served).await;
    let server = Keys::load(&cfg.keys_path).unwrap();
    let mut other = client_core::resume(
        &format!("ws://{}/ws", served.addr),
        &keys,
        &server.noise_pub,
    )
    .await
    .unwrap();

    speaking
        .send(&ClientMsg::SendFrame {
            frame: dictation_begin(&keys, "from-installed-app"),
        })
        .await
        .unwrap();
    let _ready = dictation_ready(&mut speaking).await;
    let _start = dictation_packet(&mut relay).await;

    let final_frame = Frame {
        channel: "control".into(),
        kind: proto::dictation::DICTATION_FINAL.into(),
        seq: 0,
        body: Some(serde_json::json!({
            "model_id": "m1",
            "request_id": "from-installed-app",
            "revision": 1,
            "text": "the final words",
        })),
        ..trace(0)
    };
    let reply = serde_json::to_string(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: final_frame,
    })
    .unwrap();
    control_write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();

    let ServerMsg::Frame { frame } = recv_frame(&mut speaking).await else {
        panic!("the originating connection did not receive a frame")
    };
    assert_eq!(frame.kind, proto::dictation::DICTATION_FINAL);
    assert_eq!(frame.body.unwrap()["text"], "the final words");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), other.recv())
            .await
            .is_err(),
        "the phone's other connection received the dictation final"
    );
    served.handle.abort();
}

// Answers must reach the requesting connection when Safari and the Home Screen
// app are open together.
// Exercise connection-specific routing with real WebSockets and `tunneld::serve`. Register
// routes through the connection handler rather than inserting them in tests. A fake control
// plane on `cfg.unix_socket` reads forwarded requests and sends replies, including
// overlapping connections from one phone.

const QUIET: Duration = Duration::from_millis(250);

/// Connection ids follow registration order. Wait for the older handler to serve before
/// opening the newer connection.
const OLDER: u64 = 1;
const NEWER: u64 = 2;

type CpLines = tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>;

struct FakeCp {
    lines: CpLines,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl FakeCp {
    async fn dial(cfg: &Config) -> Self {
        let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
            .await
            .unwrap();
        let (read, write) = cp.into_split();
        Self {
            lines: BufReader::new(read).lines(),
            write,
        }
    }

    async fn next(&mut self) -> TunToCp {
        let line = tokio::time::timeout(WAIT, self.lines.next_line())
            .await
            .expect("nothing reached the control plane")
            .unwrap()
            .expect("the control-plane link closed");
        serde_json::from_str(&line).unwrap()
    }

    async fn next_tail_ask(&mut self) -> u64 {
        match self.next().await {
            TunToCp::TailRequest { ask, .. } => ask,
            other => panic!("expected a tail request, got {other:?}"),
        }
    }

    async fn send(&mut self, msg: &CpToTun) {
        let line = serde_json::to_string(msg).unwrap();
        self.write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
}

fn issue_token(cfg: &Config) -> String {
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap()
}

async fn pair_on(
    cfg: &Config,
    served: &tunneld::Served,
    name: &str,
) -> (Keys, client_core::Client) {
    let token = issue_token(cfg);
    let keys = Keys::generate();
    let server = Keys::load(&cfg.keys_path).unwrap();
    let client = client_core::pair(
        &format!("ws://{}/ws", served.addr),
        &token,
        name,
        &keys,
        &server.noise_pub,
    )
    .await
    .unwrap();
    (keys, client)
}

async fn resume_on(cfg: &Config, served: &tunneld::Served, keys: &Keys) -> client_core::Client {
    let server = Keys::load(&cfg.keys_path).unwrap();
    client_core::resume(&format!("ws://{}/ws", served.addr), keys, &server.noise_pub)
        .await
        .unwrap()
}

fn control(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        channel: "control".into(),
        model_id: None,
        kind: kind.into(),
        body: Some(body),
        ..trace(0)
    }
}

/// A `list_devices` response establishes that the connection loop has registered its id and
/// device route.
async fn until_serving(client: &mut client_core::Client) {
    client
        .send(&ClientMsg::SendFrame {
            frame: control("list_devices", serde_json::json!({})),
        })
        .await
        .unwrap();
    match recv_frame(client).await {
        ServerMsg::Frame { frame } if frame.kind == proto::payload::DEVICE_LIST => {}
        other => panic!("the connection did not answer its own list_devices: {other:?}"),
    }
}

async fn subscribe_tail(client: &mut client_core::Client, channel: &str) {
    client
        .send(&ClientMsg::Subscribe {
            channel: channel.into(),
            after_seq: 0,
            tail: 3,
        })
        .await
        .unwrap();
}

fn usage_frame(keys: &Keys, nonce: &str) -> Frame {
    control(
        proto::payload::USAGE_LIMITS,
        proto::identity::signed_body(
            keys,
            &serde_json::json!({
                "action": "usage_limits", "nonce": nonce,
                "issued_at": proto::frame::now_ms()
            }),
        ),
    )
}

fn read_frame(nonce: &str) -> Frame {
    Frame {
        model_id: Some("m1".into()),
        ..control(
            "read",
            serde_json::json!({ "model_id": "m1", "path": "notes.md", "nonce": nonce }),
        )
    }
}

fn on_channel(channel: &str, n: u64) -> Frame {
    Frame {
        channel: channel.into(),
        ..trace(n)
    }
}

fn tail_answer(device: &str, channel: &str, ask: u64) -> CpToTun {
    CpToTun::Tail {
        device_id: device.into(),
        channel: channel.into(),
        frames: vec![on_channel(channel, 8), on_channel(channel, 9)],
        missing_from: 1,
        missing_to: 7,
        ask,
    }
}

async fn expect_tail(client: &mut client_core::Client, channel: &str, who: &str) -> Vec<u64> {
    let mut seqs = Vec::new();
    loop {
        match recv_frame(client).await {
            ServerMsg::ReplayGap { channel: c, .. } => assert_eq!(c, channel, "{who}"),
            ServerMsg::Frame { frame } => {
                assert_eq!(frame.channel, channel, "{who}");
                seqs.push(frame.seq);
            }
            ServerMsg::TailComplete { channel: c } => {
                assert_eq!(c, channel, "{who}");
                return seqs;
            }
            other => panic!("{who} received {other:?} in place of its tail"),
        }
    }
}

async fn hears_nothing(client: &mut client_core::Client, why: &str) {
    tokio::select! {
        got = client.recv() => panic!("{why}: it received {:?}", got.unwrap()),
        () = window_async(QUIET, why) => {}
    }
}

async fn pending(served: &tunneld::Served, conn: u64) -> usize {
    served.app.answers.pending_for_conn(conn).await
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
///
/// Overlapping tail and range requests on one channel must use separate routes, deliver
/// only to their requesters and release both routes after answers.
#[tokio::test]
async fn overlapping_tail_and_range_on_one_channel_each_return_to_their_asker() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let device = keys.device_id();

    subscribe_tail(&mut older, "trace/m1").await;
    let tail_ask = cp.next_tail_ask().await;
    newer
        .send(&ClientMsg::RangeRequest {
            channel: "trace/m1".into(),
            from_seq: 1,
            to_seq: 4,
            from_part: 0,
            rid: None,
        })
        .await
        .unwrap();
    let range_ask = match cp.next().await {
        TunToCp::RangeRequest { ask, .. } => ask,
        other => panic!("expected a range request, got {other:?}"),
    };
    assert_ne!(tail_ask, range_ask, "two asks were given one id");

    // Reverse reply order to catch routing that assumes requests and answers are FIFO.
    cp.send(&CpToTun::History {
        device_id: device.clone(),
        channel: "trace/m1".into(),
        frames: (1..=4).map(trace).collect(),
        ask: range_ask,
    })
    .await;
    cp.send(&tail_answer(&device, "trace/m1", tail_ask)).await;

    match recv_frame(&mut newer).await {
        ServerMsg::History {
            channel,
            frames,
            rid,
        } => {
            assert_eq!(channel, "trace/m1");
            assert_eq!(rid, None, "a request without a rid was answered with one");
            assert_eq!(
                frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
                [1, 2, 3, 4]
            );
        }
        other => panic!("the range's asker received {other:?} in place of its history"),
    }
    assert_eq!(
        expect_tail(&mut older, "trace/m1", "the tail's asker").await,
        [8, 9]
    );
    hears_nothing(
        &mut older,
        "the older connection received an answer it did not ask for",
    )
    .await;
    hears_nothing(
        &mut newer,
        "the newer connection received an answer it did not ask for",
    )
    .await;
    assert_eq!(
        pending(&served, OLDER).await,
        0,
        "the tail's route outlived its answer"
    );
    assert_eq!(
        pending(&served, NEWER).await,
        0,
        "the range's route outlived its answer"
    );
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
///
/// Connection-specific routing must also preserve delivery to the newest connection, which
/// a device-wide route would select by default.
#[tokio::test]
async fn a_tail_from_the_newer_connection_still_reaches_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;

    subscribe_tail(&mut newer, "trace/m1").await;
    let ask = cp.next_tail_ask().await;
    cp.send(&tail_answer(&keys.device_id(), "trace/m1", ask))
        .await;

    assert_eq!(
        expect_tail(&mut newer, "trace/m1", "the newer connection").await,
        [8, 9]
    );
    hears_nothing(
        &mut older,
        "the older connection received the newer one's tail",
    )
    .await;
    assert_eq!(
        pending(&served, NEWER).await,
        0,
        "the newer connection's route outlived its answer"
    );
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
#[tokio::test]
async fn a_read_answer_returns_to_the_connection_that_sent_its_nonce() {
    // Safari and the Home Screen app can connect as the same device concurrently.
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;

    older
        .send(&ClientMsg::SendFrame {
            frame: read_frame("r1"),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { frame, .. } => assert_eq!(frame.kind, "read"),
        other => panic!("the read did not reach the control plane: {other:?}"),
    }
    cp.send(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: control(
            proto::payload::FILE_WINDOW,
            serde_json::json!({ "model_id": "m1", "nonce": "r1", "text": "the window" }),
        ),
    })
    .await;

    match recv_frame(&mut older).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.kind, proto::payload::FILE_WINDOW);
            assert_eq!(frame.body.unwrap()["nonce"], "r1");
        }
        other => panic!("the reader received {other:?} in place of its window"),
    }
    hears_nothing(
        &mut newer,
        "the newer connection received the older one's read",
    )
    .await;
    assert_eq!(pending(&served, OLDER).await, 0);
    served.handle.abort();
}

#[tokio::test]
async fn a_resolve_paths_answer_goes_only_to_the_asking_device() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut asking) = pair_on(&cfg, &served, "asking phone").await;
    until_serving(&mut asking).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let (_, mut other) = pair_on(&cfg, &served, "other phone").await;
    until_serving(&mut other).await;
    let channels = ["control", "trace/m1", "trace/m2"];
    for client in [&mut asking, &mut newer, &mut other] {
        for channel in channels {
            client
                .send(&ClientMsg::Subscribe {
                    channel: channel.into(),
                    after_seq: 0,
                    tail: 0,
                })
                .await
                .unwrap();
            if channel == "control" {
                assert!(
                    matches!(recv_frame(client).await, ServerMsg::Frame { frame } if frame.kind == proto::payload::NOTIFY_STATE)
                );
            }
        }
        until_serving(client).await;
    }
    let mut live = served.app.hub.lock().await.subscribe_live();
    let body = serde_json::json!({
        "model_id": "m1", "nonce": "paths-1", "candidates": ["notes.md"]
    });
    asking
        .send(&ClientMsg::SendFrame {
            frame: control(proto::payload::RESOLVE_PATHS, body.clone()),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { device_id, frame } => {
            assert_eq!(device_id, keys.device_id());
            assert_eq!(frame.kind, proto::payload::RESOLVE_PATHS);
            assert_eq!(frame.body, Some(body));
        }
        other => panic!("resolve_paths did not reach the control plane: {other:?}"),
    }
    let answer = control(
        proto::payload::RESOLVE_PATHS_ANSWER,
        serde_json::json!({
            "nonce": "paths-1", "results": [{"path": "notes.md"}]
        }),
    );
    cp.send(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: answer.clone(),
    })
    .await;
    match recv_frame(&mut asking).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.seq, 0, "a direct answer must have no trace sequence");
            assert_eq!(frame, answer);
        }
        other => panic!("the asking connection received {other:?}"),
    }
    assert_eq!(pending(&served, OLDER).await, 0);
    assert!(matches!(
        live.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    for channel in channels {
        assert!(
            matches!(served.app.hub.lock().await.replay(channel, 0, 0), proto::replay::Replay::Complete(frames) if frames.is_empty()),
            "a direct answer entered {channel}'s replay"
        );
    }
    for client in [&mut asking, &mut newer, &mut other] {
        for channel in channels {
            client
                .send(&ClientMsg::Subscribe {
                    channel: channel.into(),
                    after_seq: 0,
                    tail: 0,
                })
                .await
                .unwrap();
            if channel == "control" {
                assert!(
                    matches!(recv_frame(client).await, ServerMsg::Frame { frame } if frame.kind == proto::payload::NOTIFY_STATE)
                );
            }
        }
        until_serving(client).await;
    }
    hears_nothing(&mut newer, "another connection received the path answer").await;
    hears_nothing(&mut other, "another device received the path answer").await;
    served.handle.abort();
}

#[tokio::test]
async fn a_finished_children_answer_goes_only_to_the_asking_connection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut asking) = pair_on(&cfg, &served, "asking phone").await;
    until_serving(&mut asking).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let (_, mut other) = pair_on(&cfg, &served, "other phone").await;
    until_serving(&mut other).await;
    for client in [&mut asking, &mut newer, &mut other] {
        client
            .send(&ClientMsg::Subscribe {
                channel: "control".into(),
                after_seq: 0,
                tail: 0,
            })
            .await
            .unwrap();
        assert!(
            matches!(recv_frame(client).await, ServerMsg::Frame { frame } if frame.kind == proto::payload::NOTIFY_STATE)
        );
        until_serving(client).await;
    }
    let mut live = served.app.hub.lock().await.subscribe_live();
    let body = serde_json::json!({
        "model_id": "m1", "nonce": "finished-1"
    });
    asking
        .send(&ClientMsg::SendFrame {
            frame: control(proto::payload::FINISHED_CHILDREN, body.clone()),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { device_id, frame } => {
            assert_eq!(device_id, keys.device_id());
            assert_eq!(frame.kind, proto::payload::FINISHED_CHILDREN);
            assert_eq!(frame.body, Some(body));
        }
        other => panic!("finished_children did not reach the control plane: {other:?}"),
    }
    let answer = control(
        proto::payload::FINISHED_CHILDREN_ANSWER,
        serde_json::json!({
            "nonce": "finished-1", "finished_generation": "opaque",
            "rows": [], "total": 0
        }),
    );
    cp.send(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: answer.clone(),
    })
    .await;
    match recv_frame(&mut asking).await {
        ServerMsg::Frame { frame } => assert_eq!(frame, answer),
        other => panic!("the asking connection received {other:?}"),
    }
    assert!(matches!(
        live.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(
        matches!(served.app.hub.lock().await.replay("control", 0, 0), proto::replay::Replay::Complete(frames) if frames.is_empty())
    );
    hears_nothing(
        &mut newer,
        "another connection received the finished answer",
    )
    .await;
    hears_nothing(&mut other, "another device received the finished answer").await;
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
///
/// Correlate the launch screen’s model answer by nonce and release its route after delivery
/// to the requesting connection.
#[tokio::test]
async fn a_launch_models_answer_returns_to_the_connection_that_asked() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;

    older
        .send(&ClientMsg::SendFrame {
            frame: control(
                proto::payload::LAUNCH_MODELS,
                proto::identity::signed_body(
                    &keys,
                    &serde_json::json!({
                        "action": "launch_models", "nonce": "a1b2",
                        "issued_at": proto::frame::now_ms()
                    }),
                ),
            ),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { frame, .. } => assert_eq!(frame.kind, proto::payload::LAUNCH_MODELS),
        other => panic!("the ask did not reach the control plane: {other:?}"),
    }
    cp.send(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: control(
            proto::payload::LAUNCH_MODELS_ANSWER,
            serde_json::json!({
                "nonce": "a1b2", "models": [{ "id": "opus", "label": "opus" }],
                "recent": [], "default": "opus", "unreachable": false
            }),
        ),
    })
    .await;

    match recv_frame(&mut older).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.kind, proto::payload::LAUNCH_MODELS_ANSWER);
            assert_eq!(frame.body.unwrap()["nonce"], "a1b2");
        }
        other => panic!("the asker received {other:?} in place of its answer"),
    }
    hears_nothing(
        &mut newer,
        "the newer connection received the older one's launch models",
    )
    .await;
    assert_eq!(pending(&served, OLDER).await, 0);
    served.handle.abort();
}

/// A preview is signed, and its answer is not a frame the control plane
/// built: `tunneld` builds the `preview_ready` from a `PreviewMinted`. The
/// capability it carries reaches only the connection whose signed payload
/// carried the nonce, and the route is released once delivered.
#[tokio::test]
async fn a_signed_preview_answer_returns_to_the_connection_that_asked() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;

    older
        .send(&ClientMsg::SendFrame {
            frame: Frame {
                model_id: Some("m1".into()),
                ..control(
                    "preview",
                    proto::identity::signed_body(
                        &keys,
                        &serde_json::json!({
                            "action": "preview", "model_id": "m1", "path": "docs/report.pdf",
                            "nonce": "p1", "issued_at": proto::frame::now_ms()
                        }),
                    ),
                )
            },
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { frame, .. } => assert_eq!(frame.kind, "preview"),
        other => panic!("the preview did not reach the control plane: {other:?}"),
    }
    cp.send(&CpToTun::PreviewMinted {
        device_id: keys.device_id(),
        model_id: "m1".into(),
        token: "ab".repeat(32),
        kind: proto::payload::PREVIEW_KIND_PDF.into(),
        nonce: Some("p1".into()),
        native: None,
    })
    .await;

    match recv_frame(&mut older).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.kind, proto::payload::PREVIEW_READY);
            let body = frame.body.unwrap();
            assert_eq!(body["nonce"], "p1");
            assert_eq!(body["token"], "ab".repeat(32));
        }
        other => panic!("the asker received {other:?} in place of its preview"),
    }
    hears_nothing(
        &mut newer,
        "the newer connection received the older one's preview",
    )
    .await;
    assert_eq!(pending(&served, OLDER).await, 0);
    served.handle.abort();
}

/// A found conversation's page is an unsigned read whose request carries no
/// envelope model id, because a found id contains `/`. Its answer reaches
/// only the connection that asked, and the route is released once delivered.
#[tokio::test]
async fn a_found_transcript_answer_returns_to_the_connection_that_asked() {
    const FOUND: &str = "found/someone/4242-987654321";
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;

    older
        .send(&ClientMsg::SendFrame {
            frame: control(
                proto::payload::FOUND_TRANSCRIPT,
                serde_json::json!({ "model_id": FOUND, "nonce": "f1" }),
            ),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { frame, .. } => {
            assert_eq!(frame.kind, proto::payload::FOUND_TRANSCRIPT)
        }
        other => panic!("the found ask did not reach the control plane: {other:?}"),
    }
    let answer = control(
        proto::payload::FOUND_TRANSCRIPT,
        serde_json::json!({
            "model_id": FOUND, "nonce": "f1", "records": [], "from": 0, "end": 0, "size": 0
        }),
    );
    cp.send(&CpToTun::Direct {
        device_id: keys.device_id(),
        frame: answer.clone(),
    })
    .await;

    match recv_frame(&mut older).await {
        ServerMsg::Frame { frame } => assert_eq!(frame, answer),
        other => panic!("the asker received {other:?} in place of its page"),
    }
    hears_nothing(
        &mut newer,
        "the newer connection received the older one's found page",
    )
    .await;
    assert_eq!(pending(&served, OLDER).await, 0);
    served.handle.abort();
}

/// Each part of a save is its own signed command with its own nonce, and
/// each part's answer returns to the connection that sent it. A save's
/// answers carry what happened to the operator's file, so they never reach
/// another connection or device, and are never stored.
#[tokio::test]
async fn a_write_file_frame_is_forwarded_and_answered_to_the_asking_connection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let (_, mut other) = pair_on(&cfg, &served, "other phone").await;
    until_serving(&mut other).await;
    let mut live = served.app.hub.lock().await.subscribe_live();

    for (part, nonce) in [(0u32, "e1"), (1, "e2")] {
        older
            .send(&ClientMsg::SendFrame {
                frame: control(
                    proto::payload::WRITE_FILE,
                    proto::identity::signed_body(
                        &keys,
                        &serde_json::json!({
                            "action": "write_file", "model_id": "m1", "path": "a.md",
                            "upload_id": "0a1b", "part": part, "parts": 2,
                            "base_sha256": "e".repeat(64), "text": "half",
                            "nonce": nonce, "issued_at": proto::frame::now_ms()
                        }),
                    ),
                ),
            })
            .await
            .unwrap();
        match cp.next().await {
            TunToCp::Inbound { device_id, frame } => {
                assert_eq!(device_id, keys.device_id());
                assert_eq!(frame.kind, proto::payload::WRITE_FILE);
            }
            other => panic!("the part did not reach the control plane: {other:?}"),
        }
    }
    for (part, nonce, outcome) in [(0u32, "e1", "received"), (1, "e2", "saved")] {
        let mut body = serde_json::json!({
            "model_id": "m1", "path": "a.md", "upload_id": "0a1b", "part": part,
            "outcome": outcome, "nonce": nonce
        });
        if outcome == "saved" {
            body["sha256"] = serde_json::json!("f".repeat(64));
        }
        cp.send(&CpToTun::Direct {
            device_id: keys.device_id(),
            frame: control(proto::payload::FILE_WRITE, body),
        })
        .await;
        match recv_frame(&mut older).await {
            ServerMsg::Frame { frame } => {
                assert_eq!(frame.kind, proto::payload::FILE_WRITE);
                assert_eq!(frame.body.unwrap()["nonce"], nonce);
            }
            other => panic!("the asker received {other:?} in place of its answer"),
        }
    }
    assert!(matches!(
        live.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    hears_nothing(&mut newer, "another connection received a save's answer").await;
    hears_nothing(&mut other, "another device received a save's answer").await;
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
///
/// One control-plane usage check can answer several waiting connections with one message.
/// Deliver to all waiters, excluding connections that never requested it.
#[tokio::test]
async fn usage_answers_reach_every_waiting_asker_and_only_them() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let answer = || CpToTun::Direct {
        device_id: keys.device_id(),
        frame: control(
            proto::payload::USAGE_LIMITS,
            serde_json::json!({ "harnesses": [] }),
        ),
    };
    let expect_usage = |who: &'static str| {
        move |msg: ServerMsg| match msg {
            ServerMsg::Frame { frame } => {
                assert_eq!(frame.kind, proto::payload::USAGE_LIMITS, "{who}")
            }
            other => panic!("{who} received {other:?} in place of the usage answer"),
        }
    };

    older
        .send(&ClientMsg::SendFrame {
            frame: usage_frame(&keys, "u-older-1"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    cp.send(&answer()).await;
    expect_usage("the only asker")(recv_frame(&mut older).await);
    hears_nothing(
        &mut newer,
        "a connection that never asked received the usage answer",
    )
    .await;

    older
        .send(&ClientMsg::SendFrame {
            frame: usage_frame(&keys, "u-older-2"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    newer
        .send(&ClientMsg::SendFrame {
            frame: usage_frame(&keys, "u-newer-1"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    cp.send(&answer()).await;
    expect_usage("the older asker")(recv_frame(&mut older).await);
    expect_usage("the newer asker")(recv_frame(&mut newer).await);
    hears_nothing(&mut older, "the older asker received the answer twice").await;
    hears_nothing(&mut newer, "the newer asker received the answer twice").await;
    assert_eq!(pending(&served, OLDER).await, 0);
    assert_eq!(pending(&served, NEWER).await, 0);
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
#[tokio::test]
async fn a_closed_asker_loses_its_routes_and_its_late_answer_reaches_no_one() {
    // Closing Safari must retire its routes without redirecting late answers to the
    // Home Screen app connected as the same device.
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut older) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut older).await;
    let mut newer = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut newer).await;
    let device = keys.device_id();

    subscribe_tail(&mut older, "trace/m1").await;
    let older_ask = cp.next_tail_ask().await;
    older
        .send(&ClientMsg::SendFrame {
            frame: read_frame("r5"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    older
        .send(&ClientMsg::SendFrame {
            frame: usage_frame(&keys, "u-closing"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    subscribe_tail(&mut newer, "trace/m1").await;
    let newer_ask = cp.next_tail_ask().await;
    assert_eq!(
        pending(&served, OLDER).await,
        3,
        "the older connection's three asks were not all routed"
    );
    assert_eq!(pending(&served, NEWER).await, 1);

    drop(older);
    let app = served.app.clone();
    wait_async("the closed connection's routes to go", || {
        let app = app.clone();
        async move {
            let left = (
                app.answers.pending_for_conn(OLDER).await,
                app.answers.pending_for_conn(NEWER).await,
            );
            Ok((left == (0, 1)).then_some(()))
        }
    })
    .await;

    cp.send(&tail_answer(&device, "trace/m1", older_ask)).await;
    hears_nothing(
        &mut newer,
        "a closed connection's late tail reached the other connection",
    )
    .await;

    cp.send(&tail_answer(&device, "trace/m1", newer_ask)).await;
    assert_eq!(
        expect_tail(&mut newer, "trace/m1", "the surviving connection").await,
        [8, 9]
    );
    served.handle.abort();
}

/// Answers must reach the requesting connection when Safari and the Home Screen
/// app are open together.
///
/// The control plane can retain answers across a tunnel restart. Restarted request counters
/// could assign a stale answer to a fresh route. Check stale, wrong-device and correct
/// replies, including that invalid replies neither deliver nor consume fresh routes.
#[tokio::test]
async fn a_stale_answer_held_across_a_restart_neither_delivers_nor_consumes_a_fresh_route() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());

    let first = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut a) = pair_on(&cfg, &first, "phone").await;
    until_serving(&mut a).await;
    subscribe_tail(&mut a, "trace/m1").await;
    let stale_ask = cp.next_tail_ask().await;
    let device = keys.device_id();
    let held = tail_answer(&device, "trace/m1", stale_ask);

    first.shutdown.trigger();
    first.handle.await.unwrap();
    drop(a);
    drop(cp);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;

    let mut b = resume_on(&cfg, &served, &keys).await;
    until_serving(&mut b).await;
    subscribe_tail(&mut b, "trace/m1").await;
    let b_ask = cp.next_tail_ask().await;
    let (c_keys, mut c) = pair_on(&cfg, &served, "tablet").await;
    until_serving(&mut c).await;
    subscribe_tail(&mut c, "trace/m2").await;
    let _c_ask = cp.next_tail_ask().await;
    let (b_conn, c_conn) = (1, 2);

    cp.send(&held).await;
    cp.send(&tail_answer(&c_keys.device_id(), "trace/m2", stale_ask))
        .await;
    hears_nothing(
        &mut b,
        "an answer held across the restart reached the reconnected phone",
    )
    .await;
    hears_nothing(
        &mut c,
        "an answer held across the restart reached another device",
    )
    .await;
    assert_eq!(
        pending(&served, b_conn).await,
        1,
        "a stale answer consumed a fresh route"
    );
    assert_eq!(
        pending(&served, c_conn).await,
        1,
        "a stale answer consumed a fresh route"
    );

    cp.send(&tail_answer(&c_keys.device_id(), "trace/m1", b_ask))
        .await;
    hears_nothing(
        &mut b,
        "an answer addressed to another device reached the asker",
    )
    .await;
    hears_nothing(
        &mut c,
        "an answer for another device's ask reached this one",
    )
    .await;
    assert_eq!(
        pending(&served, b_conn).await,
        1,
        "an answer addressed to another device consumed the asker's route"
    );

    cp.send(&tail_answer(&device, "trace/m1", b_ask)).await;
    assert_eq!(
        expect_tail(&mut b, "trace/m1", "the reconnected phone").await,
        [8, 9]
    );
    assert_eq!(
        pending(&served, b_conn).await,
        0,
        "the fresh route outlived its answer"
    );
    served.handle.abort();
}

#[tokio::test]
async fn dictation_same_request_on_two_enrolled_devices_never_aliases_capabilities_or_replies() {
    use proto::dictation::*;
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = tokio::net::UnixStream::connect(cfg.dictation_socket_path())
        .await
        .unwrap();
    let store = &served.app.dictation;
    wait_async("dictation connection", || async {
        Ok(store.connected().then_some(()))
    })
    .await;
    let (ka, mut a) = dictation_phone(&cfg, &served).await;
    let (kb, mut b) = dictation_phone(&cfg, &served).await;
    a.send(&ClientMsg::SendFrame {
        frame: dictation_begin(&ka, "shared"),
    })
    .await
    .unwrap();
    let ra = dictation_ready(&mut a).await;
    let (sa, _) = dictation_packet(&mut cp).await;
    b.send(&ClientMsg::SendFrame {
        frame: dictation_begin(&kb, "shared"),
    })
    .await
    .unwrap();
    let rb = dictation_ready(&mut b).await;
    let (sb, _) = dictation_packet(&mut cp).await;
    let DictationIngress::Start {
        ingress_id: ia,
        device_id: da,
        frame: fa,
        ..
    } = sa
    else {
        panic!()
    };
    let DictationIngress::Start {
        ingress_id: ib,
        device_id: db,
        frame: fb,
        ..
    } = sb
    else {
        panic!()
    };
    assert_eq!(da, ka.device_id());
    assert_eq!(db, kb.device_id());
    assert_eq!(
        fa.body.as_ref().unwrap()["payload"]
            .as_str()
            .unwrap()
            .parse::<serde_json::Value>()
            .unwrap()["model_id"],
        "m1"
    );
    assert_eq!(fb.model_id.as_deref(), Some("m1"));
    assert_eq!(ra.request_id, rb.request_id);
    assert_ne!(ra.token, rb.token);
    assert_ne!(ia, ib);
    // A fresh signed retry from A is busy, and must not replace B's binding.
    let mut duplicate = dictation_begin(&ka, "shared");
    let mut payload: serde_json::Value = serde_json::from_str(
        duplicate.body.as_ref().unwrap()["payload"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    payload["nonce"] = "new-nonce".into();
    duplicate.body = Some(proto::identity::signed_body(&ka, &payload));
    a.send(&ClientMsg::SendFrame { frame: duplicate })
        .await
        .unwrap();
    let ServerMsg::Frame { frame } = recv_frame(&mut a).await else {
        panic!()
    };
    assert_eq!(frame.kind, DICTATION_FAILED, "B's ready must not reach A");
    assert_eq!(frame.seq, 0);
    assert_eq!(frame.body.as_ref().unwrap()["reason"], "busy");
    assert_eq!(store.len(), 2);
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let base = format!("https://{}/dictation", served.https_addr);
    for (token, id, pcm) in [(&ra.token, &ia, vec![1, 2]), (&rb.token, &ib, vec![3, 4])] {
        assert_dictation_http(
            http.post(format!("{base}/{token}/chunk/0"))
                .header("content-type", "application/octet-stream")
                .body(pcm.clone())
                .send()
                .await
                .unwrap(),
            204,
        )
        .await;
        let (packet, body) = dictation_packet(&mut cp).await;
        assert!(
            matches!(packet, DictationIngress::Chunk { ingress_id, chunk_seq: 0 } if &ingress_id == id)
        );
        assert_eq!(body, pcm);
    }
    assert_dictation_http(
        http.post(format!("{base}/{}/finish/1", ra.token))
            .send()
            .await
            .unwrap(),
        204,
    )
    .await;
    assert!(
        matches!(dictation_packet(&mut cp).await.0, DictationIngress::Finish { ingress_id, .. } if ingress_id == ia)
    );
    assert_dictation_http(
        http.delete(format!("{base}/{}", rb.token))
            .send()
            .await
            .unwrap(),
        204,
    )
    .await;
    assert!(
        matches!(dictation_packet(&mut cp).await.0, DictationIngress::Cancel { ingress_id } if ingress_id == ib)
    );
    assert!(store.contains(&ra.token));
    // A stale `Terminal` for B must not reclaim A’s capability. Only A’s own
    // acknowledgement can reclaim it.
    let mut terminal = Vec::new();
    write_packet(
        &mut terminal,
        &DictationEgress::Terminal { ingress_id: ib },
        &[],
    )
    .unwrap();
    write_packet(
        &mut terminal,
        &DictationEgress::Terminal { ingress_id: ia },
        &[],
    )
    .unwrap();
    cp.write_all(&terminal).await.unwrap();
    wait_async("terminal acknowledgement reclaims A", || async {
        Ok(store.is_empty().then_some(()))
    })
    .await;
    assert_dictation_http(
        http.delete(format!("{base}/{}", ra.token))
            .send()
            .await
            .unwrap(),
        404,
    )
    .await;
    assert!(
        matches!(served.app.hub.lock().await.replay("control", 0, 0), proto::replay::Replay::Complete(frames) if frames.is_empty())
    );
    served.handle.abort();
}

#[tokio::test]
async fn dictation_full_relay_answers_busy_without_delaying_a_later_stop() {
    use proto::dictation::*;
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let (keys, mut phone) = dictation_phone(&cfg, &served).await;
    let control = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let mut lines = BufReader::new(control).lines();
    // A bounded, deliberately undrained writer makes saturation deterministic.
    let _relay = served.app.dictation.test_relay();
    let token = match served
        .app
        .dictation
        .begin("fixture", dictation_begin(&keys, "full"))
    {
        tunneld::dictation::BeginOutcome::Ready(r) => r.token,
        _ => panic!(),
    };
    for seq in 0..DICTATION_RELAY_CAPACITY - 1 {
        assert_eq!(
            served
                .app
                .dictation
                .append(&token, seq as u32, vec![0, 0])
                .as_u16(),
            204
        );
    }
    phone
        .send(&ClientMsg::SendFrame {
            frame: dictation_begin(&keys, "busy"),
        })
        .await
        .unwrap();
    let mut stop = trace(0);
    stop.channel = "control".into();
    stop.kind = "stop".into();
    stop.body = Some(proto::identity::signed_body(
        &keys,
        &serde_json::json!({
            "action": "stop", "model_id": "m1", "nonce": "stop-after-busy", "issued_at": proto::frame::now_ms()
        }),
    ));
    phone
        .send(&ClientMsg::SendFrame { frame: stop })
        .await
        .unwrap();
    let ServerMsg::Frame { frame } = recv_frame(&mut phone).await else {
        panic!()
    };
    assert_eq!(frame.kind, DICTATION_FAILED);
    assert_eq!(frame.seq, 0);
    assert_eq!(frame.body.unwrap()["reason"], "busy");
    let line = tokio::time::timeout(WAIT, lines.next_line())
        .await
        .expect("Stop blocked behind dictation")
        .unwrap()
        .unwrap();
    assert!(
        matches!(serde_json::from_str::<TunToCp>(&line).unwrap(), TunToCp::Inbound { frame, .. } if frame.kind == "stop")
    );
    served.shutdown.trigger();
    // Close the client so graceful drain can release its connection guard before awaiting
    // shutdown.
    drop(phone);
    served.handle.await.unwrap();
    assert!(served.app.dictation.is_empty());
}

#[tokio::test]
async fn dictation_uses_the_resolved_cgroup_check_before_admission() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.cp_peer_check = Some(tunneld::config::PeerCheck::Unit(
        "impossible-dictation-cp.service".into(),
    ));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut rejected = tokio::net::UnixStream::connect(cfg.dictation_socket_path())
        .await
        .unwrap();
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(WAIT, rejected.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let (keys, mut phone) = dictation_phone(&cfg, &served).await;
    phone
        .send(&ClientMsg::SendFrame {
            frame: dictation_begin(&keys, "unavailable"),
        })
        .await
        .unwrap();
    let ServerMsg::Frame { frame } = recv_frame(&mut phone).await else {
        panic!()
    };
    assert_eq!(frame.kind, proto::dictation::DICTATION_FAILED);
    assert_eq!(frame.seq, 0);
    let body = frame.body.unwrap();
    assert_eq!(body["model_id"], "m1");
    assert_eq!(body["request_id"], "unavailable");
    assert_eq!(body["stage"], "admission");
    assert_eq!(body["reason"], "unavailable");
    assert!(!served.app.dictation.connected());
    assert!(served.app.dictation.is_empty());
    served.handle.abort();
}

#[tokio::test]
async fn dictation_stalled_https_body_times_out_without_delaying_stop() {
    use std::io::{Read, Write};
    use tunneld::dictation::{BeginOutcome, BODY_DEADLINE};
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let _relay = served.app.dictation.test_relay();
    let (keys, mut phone) = dictation_phone(&cfg, &served).await;
    let control = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let mut lines = BufReader::new(control).lines();
    let BeginOutcome::Ready(ready) = served
        .app
        .dictation
        .begin(&keys.device_id(), dictation_begin(&keys, "slow"))
    else {
        panic!()
    };
    let addr = served.https_addr;
    let token = ready.token.clone();
    // Own a real TLS socket and send headers without the promised body. This
    // exercises the handler's deadline, not a reqwest/client timeout.
    let slow = tokio::task::spawn_blocking(move || {
        let mut connector =
            openssl::ssl::SslConnector::builder(openssl::ssl::SslMethod::tls()).unwrap();
        connector.set_verify(openssl::ssl::SslVerifyMode::NONE);
        let tcp = std::net::TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(BODY_DEADLINE + WAIT)).unwrap();
        tcp.set_write_timeout(Some(WAIT)).unwrap();
        let mut tls = connector.build().connect("localhost", tcp).unwrap();
        write!(tls, "POST /dictation/{token}/chunk/0 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/octet-stream\r\nContent-Length: 2\r\nConnection: close\r\n\r\n").unwrap();
        let mut response = String::new();
        tls.read_to_string(&mut response).unwrap();
        response
    });
    let store = &served.app.dictation;
    wait_async("server is reading the stalled body", || async {
        Ok((store.reading_bodies() == 1).then_some(()))
    })
    .await;
    let mut stop = trace(0);
    stop.channel = "control".into();
    stop.kind = "stop".into();
    stop.body = Some(proto::identity::signed_body(
        &keys,
        &serde_json::json!({
            "action": "stop", "model_id": "m1", "nonce": "stop-during-body", "issued_at": proto::frame::now_ms()
        }),
    ));
    phone
        .send(&ClientMsg::SendFrame { frame: stop })
        .await
        .unwrap();
    let line = tokio::time::timeout(WAIT, lines.next_line())
        .await
        .expect("body blocked Stop")
        .unwrap()
        .unwrap();
    assert!(
        matches!(serde_json::from_str::<TunToCp>(&line).unwrap(), TunToCp::Inbound { frame, .. } if frame.kind == "stop")
    );
    let response = slow.await.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 408"), "{headers}");
    assert!(headers.contains("cache-control: no-store"));
    assert!(body.is_empty());
    assert_eq!(store.cancel(&ready.token).as_u16(), 404);
    assert_eq!(store.retained_bytes(), 0);
    served.handle.abort();
}

#[tokio::test]
async fn dictation_http_refusals_are_empty_uncacheable_and_body_validation_reclaims() {
    use tunneld::dictation::BeginOutcome;
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg).await.unwrap();
    let _relay = served.app.dictation.test_relay();
    let keys = Keys::generate();
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let base = format!("https://{}/dictation", served.https_addr);
    for unknown in ["bad".to_string(), "%FF".into(), "0".repeat(64)] {
        for suffix in ["/chunk/0", "/finish/0"] {
            assert_dictation_http(
                http.post(format!("{base}/{unknown}{suffix}"))
                    .send()
                    .await
                    .unwrap(),
                404,
            )
            .await;
        }
        assert_dictation_http(
            http.delete(format!("{base}/{unknown}"))
                .send()
                .await
                .unwrap(),
            404,
        )
        .await;
    }
    let BeginOutcome::Ready(expired) = served
        .app
        .dictation
        .begin("a", dictation_begin(&keys, "expired"))
    else {
        panic!()
    };
    served.app.dictation.test_expire_at(
        std::time::Instant::now()
            + Duration::from_millis(proto::dictation::DICTATION_CAPABILITY_TTL_MS),
    );
    for suffix in ["/chunk/0", "/finish/0"] {
        assert_dictation_http(
            http.post(format!("{base}/{}{suffix}", expired.token))
                .send()
                .await
                .unwrap(),
            404,
        )
        .await;
    }
    assert_dictation_http(
        http.delete(format!("{base}/{}", expired.token))
            .send()
            .await
            .unwrap(),
        404,
    )
    .await;
    for (request, suffix, bytes, expected) in [
        (
            "oversize",
            "/chunk/0",
            vec![0; proto::dictation::DICTATION_MAX_BODY_BYTES + 1],
            413,
        ),
        ("finish-body", "/finish/0", vec![0], 413),
        ("bad-seq", "/chunk/not-a-sequence", vec![0; 2], 409),
    ] {
        let BeginOutcome::Ready(ready) = served
            .app
            .dictation
            .begin("a", dictation_begin(&keys, request))
        else {
            panic!()
        };
        assert_dictation_http(
            http.post(format!("{base}/{}{suffix}", ready.token))
                .header("content-type", "application/octet-stream")
                .body(bytes)
                .send()
                .await
                .unwrap(),
            expected,
        )
        .await;
        assert!(!served.app.dictation.contains(&ready.token));
    }
    let BeginOutcome::Ready(ready) = served
        .app
        .dictation
        .begin("a", dictation_begin(&keys, "delete-body"))
    else {
        panic!()
    };
    assert_dictation_http(
        http.delete(format!("{base}/{}", ready.token))
            .body("x")
            .send()
            .await
            .unwrap(),
        413,
    )
    .await;
    assert_eq!(served.app.dictation.retained_bytes(), 0);
    served.handle.abort();
}

#[tokio::test]
async fn dictation_relay_full_during_http_upload_is_empty_503_and_invalidates_tokens() {
    use proto::dictation::*;
    use tunneld::dictation::BeginOutcome;
    let dir = tempfile::tempdir().unwrap();
    let served = tunneld::serve(test_config(dir.path())).await.unwrap();
    let keys = Keys::generate();
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let base = format!("https://{}/dictation", served.https_addr);
    for operation in ["chunk", "finish", "cancel"] {
        let mut relay = served.app.dictation.test_relay();
        let BeginOutcome::Ready(ready) = served
            .app
            .dictation
            .begin("a", dictation_begin(&keys, operation))
        else {
            panic!()
        };
        for seq in 0..DICTATION_RELAY_CAPACITY - 1 {
            assert_eq!(
                served
                    .app
                    .dictation
                    .append(&ready.token, seq as u32, vec![0, 0])
                    .as_u16(),
                204
            );
        }
        let seq = DICTATION_RELAY_CAPACITY - 1;
        let response = if operation == "cancel" {
            http.delete(format!("{base}/{}", ready.token))
                .send()
                .await
                .unwrap()
        } else {
            let request = http.post(format!("{base}/{}/{operation}/{seq}", ready.token));
            if operation == "chunk" {
                request
                    .header("content-type", "application/octet-stream")
                    .body(vec![0, 0])
                    .send()
                    .await
                    .unwrap()
            } else {
                request.send().await.unwrap()
            }
        };
        assert_dictation_http(response, if operation == "cancel" { 204 } else { 503 }).await;
        assert!(relay.closed.try_recv().is_ok());
        assert!(served.app.dictation.is_empty());
        assert_eq!(served.app.dictation.retained_bytes(), 0);
        assert_dictation_http(
            http.post(format!("{base}/{}/chunk/{seq}", ready.token))
                .header("content-type", "application/octet-stream")
                .body(vec![0, 0])
                .send()
                .await
                .unwrap(),
            404,
        )
        .await;
    }
    served.handle.abort();
}

#[tokio::test]
async fn dictation_https_finish_racing_delete_reclaims_audio_and_orders_relay_packets() {
    use proto::dictation::*;
    use tunneld::dictation::BeginOutcome;
    let dir = tempfile::tempdir().unwrap();
    let served = tunneld::serve(test_config(dir.path())).await.unwrap();
    let store = &served.app.dictation;
    let mut relay = store.test_relay();
    let BeginOutcome::Ready(ready) = store.begin("a", dictation_begin(&Keys::generate(), "race"))
    else {
        panic!("not ready")
    };
    let DictationIngress::Start { ingress_id, .. } = relay.rx.try_recv().unwrap().header else {
        panic!("not Start")
    };
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let base = format!("https://{}/dictation/{}", served.https_addr, ready.token);
    assert_dictation_http(
        http.post(format!("{base}/chunk/0"))
            .header("content-type", "application/octet-stream")
            .body(vec![1, 2])
            .send()
            .await
            .unwrap(),
        204,
    )
    .await;
    let chunk = relay.rx.try_recv().unwrap();
    assert_eq!(
        chunk.header,
        DictationIngress::Chunk {
            ingress_id: ingress_id.clone(),
            chunk_seq: 0,
        }
    );
    assert_eq!(chunk.body, vec![1, 2]);
    assert_eq!(store.retained_bytes(), 2);
    let (finish, cancel) = tokio::join!(
        http.post(format!("{base}/finish/1")).send(),
        http.delete(&base).send()
    );
    let finish = finish.unwrap();
    let finish_status = finish.status().as_u16();
    assert!(matches!(finish_status, 204 | 404));
    assert_dictation_http(finish, finish_status).await;
    assert_dictation_http(cancel.unwrap(), 204).await;
    assert!(store.is_empty());
    assert_eq!(store.retained_bytes(), 0);
    assert!(!store.contains(&ready.token));
    let mut packets = Vec::new();
    while let Ok(packet) = relay.rx.try_recv() {
        assert!(packet.body.is_empty());
        packets.push(packet.header);
    }
    let mut expected = Vec::new();
    if finish_status == 204 {
        expected.push(DictationIngress::Finish {
            ingress_id: ingress_id.clone(),
            chunk_seq: 1,
        });
    }
    expected.push(DictationIngress::Cancel { ingress_id });
    assert_eq!(
        packets, expected,
        "only Cancel or Finish then Cancel is legal"
    );
    for suffix in ["/chunk/1", "/finish/1"] {
        assert_dictation_http(
            http.post(format!("{base}{suffix}")).send().await.unwrap(),
            404,
        )
        .await;
    }
    assert_dictation_http(http.delete(&base).send().await.unwrap(), 404).await;
    assert!(relay.rx.try_recv().is_err());
    served.handle.abort();
}

#[tokio::test]
async fn dictation_https_finish_cancel_terminal_disconnect_and_shutdown() {
    use proto::dictation::*;
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let path = dictation_ingress_socket_beside(&cfg.unix_socket);
    let cp = std::os::unix::net::UnixStream::connect(path).unwrap();
    cp.set_read_timeout(Some(WAIT)).unwrap();
    let store = &served.app.dictation;
    wait_async("dictation relay installed", || async {
        Ok(store.connected().then_some(()))
    })
    .await;
    let keys = Keys::generate();
    let token = match store.begin("a", dictation_begin(&keys, "r")) {
        tunneld::dictation::BeginOutcome::Ready(r) => r.token,
        _ => panic!("not ready"),
    };
    let mut cp = cp;
    let (start, _cp) = tokio::task::spawn_blocking(move || {
        let packet = read_packet::<_, DictationIngress>(
            &mut cp,
            DICTATION_MAX_HEADER_BYTES,
            DICTATION_MAX_BODY_BYTES,
        )
        .unwrap();
        (packet, cp)
    })
    .await
    .unwrap();
    let DictationIngress::Start { ingress_id, .. } = start.0 else {
        panic!()
    };
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let base = format!("https://{}/dictation", served.https_addr);
    for token in ["malformed".to_string(), "a".repeat(64)] {
        assert_dictation_http(
            http.post(format!("{base}/{token}/chunk/0"))
                .send()
                .await
                .unwrap(),
            404,
        )
        .await;
    }
    assert_dictation_http(
        http.post(format!("{base}/{token}/chunk/0"))
            .body("xx")
            .send()
            .await
            .unwrap(),
        415,
    )
    .await;
    assert_dictation_http(
        http.post(format!("{base}/{token}/chunk/0"))
            .header("content-type", "application/octet-stream")
            .body(vec![1, 2])
            .send()
            .await
            .unwrap(),
        204,
    )
    .await;
    let finish = format!("{base}/{token}/finish/1");
    let (a, b) = tokio::join!(http.post(&finish).send(), http.post(&finish).send());
    let statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    assert!(statuses.contains(&204));
    assert!(statuses.contains(&409));
    assert_dictation_http(
        http.delete(format!("{base}/{token}")).send().await.unwrap(),
        204,
    )
    .await;
    assert_eq!(store.len(), 0);
    assert_dictation_http(
        http.delete(format!("{base}/{token}")).send().await.unwrap(),
        404,
    )
    .await;
    assert_eq!(store.retained_bytes(), 0);
    assert!(!ingress_id.is_empty());
    let tunneld::dictation::BeginOutcome::Ready(shutdown_ready) =
        store.begin("a", dictation_begin(&keys, "shutdown"))
    else {
        panic!()
    };
    assert_eq!(
        store.append(&shutdown_ready.token, 0, vec![1, 2]).as_u16(),
        204
    );
    assert_eq!(store.retained_bytes(), 2);
    served.shutdown.trigger();
    served.handle.await.unwrap();
    assert_eq!(store.len(), 0);
    assert_eq!(store.retained_bytes(), 0);
    assert!(!store.connected());
}

#[path = "common/nodelay.rs"]
mod nodelay;
#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

#[path = "common/frames.rs"]
mod frames;
use frames::recv_frame;

fn trace(n: u64) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "trace/m1".into(),
        model_id: Some("m1".into()),
        seq: n,
        ts: 0,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "n": n })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Provide startup-required TLS, VAPID and CA files in one fixture using ephemeral ports.
fn test_config(dir: &std::path::Path) -> Config {
    let (tls_cert_path, tls_key_path) = provision_tls(dir);
    let pwa_dir = dir.join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.join("cp.sock"),
        keys_path: dir.join("keys.json"),
        registry_path: dir.join("registry.json"),
        vapid_key_path: dir.join("vapid.pem"),
        ca_cert_path: dir.join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path,
        tls_key_path,
        https_listen: "127.0.0.1:0".into(),
        pwa_dir,
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    }
}

/// Fail startup with the bound address if HTTPS cannot listen, rather than leaving an
/// active unit no phone can reach. Spawn startup separately to bound hangs, and use
/// multiple runtime threads to exercise the race between caller and server task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_taken_https_port_fails_the_start_with_the_address() {
    let dir = tempfile::tempdir().unwrap();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = held.local_addr().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.https_listen = taken.to_string();
    let start = tokio::spawn(tunneld::serve(cfg));
    wait_async("serve to return on a taken https port", || {
        let finished = start.is_finished();
        async move { Ok(finished.then_some(())) }
    })
    .await;
    let err = match start.await.unwrap() {
        Ok(served) => {
            served.handle.abort();
            panic!("serve started on an https port another socket holds");
        }
        Err(err) => format!("{err:#}"),
    };
    assert!(
        err.contains(&taken.to_string()),
        "the error does not name the taken address {taken}: {err}"
    );
    drop(held);
}

/// The test exercises the listener through `tunneld::serve` to establish daemon wiring.
/// Tests that bind a listener themselves cannot detect a missing spawn. Redeem from
/// `Served::app`, the same store the HTTP route uses.
#[tokio::test]
async fn a_configured_preview_socket_is_bound_by_the_daemon_and_fills_its_store() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.preview_socket = Some(dir.path().join("preview.sock"));
    let served = tunneld::serve(cfg.clone()).await.unwrap();

    let root = dir.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("doc.pdf"), b"%PDF-1.7 through the daemon").unwrap();
    let verified = tunel_cp::preview::open_preview(&root, "doc.pdf").expect("verifiable");
    tunel_cp::preview::hand_over(
        cfg.preview_socket.as_deref().unwrap(),
        "phone-a",
        "t1",
        verified,
    )
    .expect("the daemon had not bound the preview socket");

    let previews = &served.app.previews;
    let held = wait_async("the daemon to serve the bound socket", || async move {
        Ok(previews.redeem("t1"))
    })
    .await;
    assert_eq!(held.kind(), "pdf");
    let mut got = Vec::new();
    std::io::Read::read_to_end(&mut held.into_reader(), &mut got).unwrap();
    assert_eq!(got, b"%PDF-1.7 through the daemon");

    served.handle.abort();
}

/// Forward tail subscriptions to the store and send its `replay_gap` followed by `Frame`
/// messages. Sending `History` instead would make the app treat the newest tail sequence as
/// the end of an older-history reply and conceal records never loaded.
#[tokio::test]
async fn a_tail_reaches_the_phone_as_a_marker_then_frames() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, mut cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 3,
        })
        .await
        .unwrap();

    // An empty channel ring cannot answer the subscription. Require forwarding to the
    // control-plane store.
    let asked: TunToCp =
        serde_json::from_str(&cp_lines.next_line().await.unwrap().unwrap()).unwrap();
    match asked {
        TunToCp::TailRequest {
            device_id,
            channel,
            after_seq,
            tail,
            ..
        } => {
            assert_eq!(device_id, keys.device_id());
            assert_eq!(channel, "trace/m1");
            assert_eq!((after_seq, tail), (0, 3));
        }
        other => panic!("the subscribe did not reach the store: {other:?}"),
    }

    let reply = serde_json::to_string(&CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: vec![trace(8), trace(9), trace(10)],
        missing_from: 1,
        missing_to: 7,
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::ReplayGap {
            channel,
            missing_from,
            missing_to,
        } => {
            assert_eq!(channel, "trace/m1");
            assert_eq!((missing_from, missing_to), (1, 7));
        }
        other => panic!("the marker did not arrive first: {other:?}"),
    }
    for n in 8..=10 {
        match recv_frame(&mut client).await {
            ServerMsg::Frame { frame } => {
                assert_eq!(frame.seq, n);
                assert_eq!(frame.body.unwrap()["n"], n);
            }
            ServerMsg::History { .. } => panic!(
                "the tail arrived as history; the app would take the tail for an older-history reply over records it \
                 has never seen"
            ),
            other => panic!("unexpected {other:?}"),
        }
    }
    served.handle.abort();
}

/// End every relayed tail with `TailComplete`, including an empty tail. Without an explicit
/// terminator, an empty answer is indistinguishable from one that has not arrived, leaving
/// conversation loading unresolved.
#[tokio::test]
async fn a_relayed_tail_ends_with_tail_complete_even_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    let full = CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: vec![trace(8), trace(9)],
        missing_from: 1,
        missing_to: 7,
        ask: 0,
    };
    let empty = CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: vec![],
        missing_from: 0,
        missing_to: 0,
        ask: 0,
    };
    // Send relays sequentially because separate relay tasks can legally interleave when run
    // concurrently.
    for (label, reply, expected) in [("full", full, 3usize), ("empty", empty, 0usize)] {
        let line = serde_json::to_string(&reply).unwrap();
        cp_write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut before = Vec::new();
        loop {
            let next = tokio::time::timeout(WAIT, client.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("the {label} tail never ended in tail_complete; it sent {before:?}")
                })
                .unwrap()
                .expect("closed");
            match next {
                ServerMsg::TailComplete { channel } => {
                    assert_eq!(channel, "trace/m1");
                    break;
                }
                other => before.push(other),
            }
        }
        assert_eq!(
            before.len(),
            expected,
            "the {label} tail's tail_complete did not follow the gap and every frame: {before:?}"
        );
    }
    served.handle.abort();
}

/// Exceed the direct channel’s 64-message capacity. Using `try_send` as for a single
/// `History` reply would discard tail frames without a `replay_gap`.
#[tokio::test]
async fn a_tail_longer_than_the_direct_queue_arrives_whole() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    let total = 200u64;
    let reply = serde_json::to_string(&CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: (1..=total).map(trace).collect(),
        missing_from: 0,
        missing_to: 0,
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();

    let mut seqs = Vec::new();
    while (seqs.len() as u64) < total {
        match recv_frame(&mut client).await {
            ServerMsg::Frame { frame } => seqs.push(frame.seq),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(
        seqs,
        (1..=total).collect::<Vec<u64>>(),
        "the tail arrived short or out of order"
    );
    served.handle.abort();
}

#[tokio::test]
async fn pair_subscribe_and_receive_delivered_frames() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, mut cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();

    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".into(),
        frame: trace(1),
    })
    .unwrap();
    cp_write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    match client.recv().await.unwrap() {
        Some(ServerMsg::Frame { frame }) => {
            assert_eq!(frame.seq, 1);
            assert_eq!(frame.body.unwrap()["n"], 1);
        }
        other => panic!("unexpected {other:?}"),
    }

    let chat = Frame {
        channel: "chat/m1".into(),
        kind: "chat".into(),
        seq: 0,
        ..trace(0)
    };
    client
        .send(&ClientMsg::SendFrame { frame: chat })
        .await
        .unwrap();
    let inbound: TunToCp =
        serde_json::from_str(&cp_lines.next_line().await.unwrap().unwrap()).unwrap();
    match inbound {
        TunToCp::Inbound { device_id, frame } => {
            assert_eq!(device_id, keys.device_id());
            assert_eq!(frame.kind, "chat");
        }
        other => panic!("unexpected {other:?}"),
    }
    served.handle.abort();
}

#[tokio::test]
async fn resume_with_unenrolled_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_keys = Keys::load(&cfg.keys_path).unwrap();
    let stranger = Keys::generate();
    assert!(client_core::resume(&url, &stranger, &server_keys.noise_pub)
        .await
        .is_err());
    served.handle.abort();
}

#[tokio::test]
async fn history_routes_to_current_connection_after_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();
    drop(client);
    window_async(Duration::from_millis(100), "the first session closes").await;

    let mut client = client_core::resume(&url, &keys, &server_pub).await.unwrap();
    window_async(Duration::from_millis(100), "the resumed session registers").await;

    let hist = CpToTun::History {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: vec![trace(1)],
        ask: 0,
    };
    let line = serde_json::to_string(&hist).unwrap();
    cp_write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();

    let msg = tokio::time::timeout(WAIT, client.recv())
        .await
        .expect("timed out waiting for history")
        .unwrap()
        .expect("connection closed");
    match msg {
        ServerMsg::History { frames, .. } => assert_eq!(frames.len(), 1),
        other => panic!("unexpected {other:?}"),
    }
    served.handle.abort();
}

#[tokio::test]
async fn no_duplicate_frames_when_subscribing_after_live_ingest() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    // Allow the live receiver to register after handshake, then ingest before Subscribe is
    // processed. This reproduces one frame queued for live delivery and also available for
    // replay.
    window_async(Duration::from_millis(100), "the live receiver is created").await;
    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".into(),
        frame: trace(1),
    })
    .unwrap();
    cp_write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let hub = &served.app.hub;
    wait_async("frame 1 in the ring", || async move {
        Ok(hub.lock().await.latest("trace/m1", "trace").map(|_| ()))
    })
    .await;

    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => assert_eq!(frame.seq, 1),
        other => panic!("unexpected {other:?}"),
    }

    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".into(),
        frame: trace(2),
    })
    .unwrap();
    cp_write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => assert_eq!(frame.seq, 2),
        other => panic!("unexpected {other:?}"),
    }
    served.handle.abort();
}

async fn http_get_body(addr: std::net::SocketAddr, path: &str) -> Vec<u8> {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no header/body separator in response");
    raw[split + 4..].to_vec()
}

#[tokio::test]
async fn ca_endpoint_serves_cert_matching_pairing_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    let ca_pem = b"-----BEGIN CERTIFICATE-----\nc29tZS10aHJvd2F3YXktY2EtY2VydC1ieXRlcw==\n-----END CERTIFICATE-----\n";
    std::fs::write(dir.path().join("ca.pem"), ca_pem).unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let served = tunneld::serve(cfg).await.unwrap();

    let body = http_get_body(served.http_addr, "/ca.crt").await;
    assert_eq!(body, ca_pem);
    assert_eq!(sha256_fingerprint(&body), sha256_fingerprint(ca_pem));
    served.handle.abort();
}

/// Trust the provisioned CA to exercise the PWA index over the real `axum-server` OpenSSL
/// TLS acceptor.
#[tokio::test]
async fn https_serves_pwa_index_to_ca_trusting_client() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();

    let ca = tunneld::provision::generate_ca("127.0.0.1").unwrap();
    let (tls_cert_pem, tls_key_pem) =
        tunneld::provision::generate_server_cert(&ca, "127.0.0.1").unwrap();
    let tls_cert_path = dir.path().join("tls.crt");
    let tls_key_path = dir.path().join("tls.key");
    std::fs::write(&tls_cert_path, &tls_cert_pem).unwrap();
    std::fs::write(&tls_key_path, &tls_key_pem).unwrap();

    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(pwa_dir.join("index.html"), b"<html>tunel pwa stub</html>").unwrap();

    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path,
        tls_key_path,
        https_listen: "127.0.0.1:0".into(),
        pwa_dir,
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let served = tunneld::serve(cfg).await.unwrap();

    let cert = reqwest::Certificate::from_pem(ca.ca_cert_pem.as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .add_root_certificate(cert)
        .build()
        .unwrap();
    let resp = client
        .get(format!("https://{}/", served.https_addr))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    // The key-bearing PWA surface must ship a restrictive security policy.
    let csp = resp
        .headers()
        .get("content-security-policy")
        .expect("CSP header present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("default-src 'none'"), "csp: {csp}");
    assert!(csp.contains("script-src 'self'"), "csp: {csp}");
    assert!(
        !csp.contains("unsafe-eval"),
        "csp must not allow eval: {csp}"
    );
    assert!(
        !csp.contains("script-src 'self' 'unsafe-inline'"),
        "script-src must not allow inline: {csp}"
    );
    assert!(csp.contains("object-src 'none'"), "csp: {csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "csp: {csp}");
    assert_eq!(
        resp.headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        resp.headers()
            .get("referrer-policy")
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    let body = resp.text().await.unwrap();
    assert!(body.contains("tunel pwa stub"));
    served.handle.abort();
}

/// The daemon bounds connections that send no `Hello`, or idle handshakes can retain
/// tasks and descriptors needed for watch and stop traffic. Shorten
/// `TUNNELD_HANDSHAKE_TIMEOUT_MS` for this test.
#[tokio::test]
async fn stalled_handshake_is_dropped_after_the_deadline() {
    std::env::set_var("TUNNELD_HANDSHAKE_TIMEOUT_MS", "300");
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path,
        tls_key_path,
        https_listen: "127.0.0.1:0".into(),
        pwa_dir,
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let served = tunneld::serve(cfg).await.unwrap();
    std::env::remove_var("TUNNELD_HANDSHAKE_TIMEOUT_MS");

    let url = format!("ws://{}/ws", served.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    use futures_util::StreamExt;
    let dropped = tokio::time::timeout(WAIT, async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) => break true,
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => break true,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(
        matches!(dropped, Ok(true)),
        "server did not drop the stalled handshake within the deadline"
    );
    served.handle.abort();
}

// Check headers on served responses. The `security_headers` layer overwrites CSP,
// content-type options and cache policy. Registering preview inside that layer would
// replace its own policy with the app’s `frame-ancestors 'none'`. Checking constants alone
// cannot detect route-layer placement.

struct Got {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

impl Got {
    fn status(&self) -> u16 {
        self.status
    }

    fn body(&self) -> &[u8] {
        &self.body
    }

    /// The helper requires the header to exist. A missing header and an empty value are
    /// different results.
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .unwrap_or_else(|| panic!("no {name} header on the response"))
            .to_str()
            .unwrap_or_else(|_| panic!("{name} is not text"))
    }

    fn has_header(&self, name: &str) -> bool {
        self.headers.contains_key(name)
    }
}

/// The fixture keeps the temporary files alive and aborts the serving task on drop to
/// avoid leaking listeners after the test.
struct PreviewStack {
    _dir: tempfile::TempDir,
    served: tunneld::Served,
    client: reqwest::Client,
}

impl PreviewStack {
    async fn get(&self, path: &str) -> Got {
        self.request(path, None).await
    }

    async fn get_range(&self, path: &str, range: &str) -> Got {
        self.request(path, Some(range)).await
    }

    async fn get_with(&self, path: &str, name: &str, value: &str) -> Got {
        self.request_with(path, None, Some((name, value))).await
    }

    async fn request(&self, path: &str, range: Option<&str>) -> Got {
        self.request_with(path, range, None).await
    }

    async fn request_with(
        &self,
        path: &str,
        range: Option<&str>,
        extra: Option<(&str, &str)>,
    ) -> Got {
        let mut req = self
            .client
            .get(format!("https://{}{path}", self.served.https_addr));
        if let Some(range) = range {
            req = req.header("range", range);
        }
        if let Some((name, value)) = extra {
            req = req.header(name, value);
        }
        let resp = req.send().await.expect("the daemon answered nothing");
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.bytes().await.unwrap().to_vec();
        Got {
            status,
            headers,
            body,
        }
    }
}

impl Drop for PreviewStack {
    fn drop(&mut self) {
        self.served.handle.abort();
    }
}

/// Insert into the same `TokenStore` used by handoff and HTTP redemption. Parameterize
/// `kind` to exercise route validation even though socket admission permits only `pdf`.
async fn serve_with_token(token: &str, bytes: &[u8], kind: &str) -> PreviewStack {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    // Replace the fixture certificate after `test_config` writes it, using a CA retained by
    // this test. Otherwise the client cannot trust the daemon’s certificate.
    let ca = tunneld::provision::generate_ca("127.0.0.1").unwrap();
    let (cert_pem, key_pem) = tunneld::provision::generate_server_cert(&ca, "127.0.0.1").unwrap();
    std::fs::write(&cfg.tls_cert_path, cert_pem).unwrap();
    std::fs::write(&cfg.tls_key_path, key_pem).unwrap();
    std::fs::write(
        cfg.pwa_dir.join("index.html"),
        b"<html>tunel pwa stub</html>",
    )
    .unwrap();

    let served = tunneld::serve(cfg).await.unwrap();

    let file_path = dir.path().join("held");
    std::fs::write(&file_path, bytes).unwrap();
    let file = std::fs::File::open(&file_path).unwrap();
    let len = bytes.len() as u64;
    assert!(
        served
            .app
            .previews
            .put(token, tunneld::preview::HeldPreview::new(file, kind, len)),
        "the token was already held"
    );

    let client = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(ca.ca_cert_pem.as_bytes()).unwrap())
        .build()
        .unwrap();
    PreviewStack {
        _dir: dir,
        served,
        client,
    }
}

#[tokio::test]
async fn a_served_preview_carries_its_own_policy_and_not_the_app_s() {
    // Inspect the response because a correct constant does not prove that the HTTP
    // handler applied it.
    let s = serve_with_token("t1", b"%PDF-1.7 a document", "pdf").await;
    let r = s.get("/preview/t1").await;
    assert_eq!(r.status(), 200);
    // Compare the entire CSP so added or missing directives cannot pass a partial
    // `frame-ancestors` assertion.
    let csp = r.header("content-security-policy");
    assert_eq!(
        csp,
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
         frame-ancestors 'self'; form-action 'none'; base-uri 'none'"
    );
    assert!(
        !csp.contains("frame-ancestors 'none'"),
        "the app's policy was stamped over it: {csp}"
    );
    assert!(
        directive(csp, "script-src").is_none(),
        "no script-src under default-src 'none': {csp}"
    );
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("content-disposition"), "inline");
    assert_eq!(r.header("content-type"), "application/pdf");
    assert_eq!(r.body(), b"%PDF-1.7 a document");
}

/// Parse directives independently. A substring such as `frame-src 'self'` also matches a
/// policy permitting arbitrary additional origins, and `'self'` can appear in other
/// directives.
fn directive<'a>(csp: &'a str, name: &str) -> Option<Vec<&'a str>> {
    csp.split(';').map(str::trim).find_map(|d| {
        let mut words = d.split_whitespace();
        (words.next() == Some(name)).then(|| words.collect())
    })
}

/// PDF navigation uses top-level `window.location.assign`. A response CSP `sandbox`
/// disables the native PDF viewer there, with no fallback. The browser engines used by this
/// suite do not render PDFs, so check the response policy explicitly to prevent a
/// phone-only failure.
#[tokio::test]
async fn a_pdf_preview_is_never_sandboxed_by_the_response() {
    let s = serve_with_token("t1", b"%PDF-1.4\n", "pdf").await;
    let r = s.get("/preview/t1").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.header("content-type"), "application/pdf");
    let csp = r.header("content-security-policy");
    assert_eq!(
        csp,
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
         frame-ancestors 'self'; form-action 'none'; base-uri 'none'"
    );
    assert!(
        directive(csp, "sandbox").is_none(),
        "a sandboxed top-level document has no viewer to draw it: {csp}"
    );
}

#[tokio::test]
async fn the_app_s_own_pages_still_carry_the_app_s_policy() {
    let s = serve_with_token("t1", b"x", "pdf").await;
    let page = s.get("/index.html").await;
    let csp = page.header("content-security-policy");
    assert!(csp.contains("frame-ancestors 'none'"), "got {csp}");
    assert!(csp.contains("frame-src 'self'"), "got {csp}");
}

/// Permit frames only from this origin and HTTPS on the daemon’s host with app ports.
/// Compare complete directives because a prefix assertion also accepts additional
/// unrestricted origins.
#[tokio::test]
async fn the_app_s_policy_frames_only_itself_and_its_apps() {
    let s = serve_with_token("t1", b"x", "pdf").await;
    let page = s.get("/index.html").await;
    let csp = page.header("content-security-policy");
    assert_eq!(
        directive(csp, "frame-src"),
        Some(vec!["'self'", "https://127.0.0.1:*"]),
        "{csp}"
    );
    assert_eq!(
        directive(csp, "frame-ancestors"),
        Some(vec!["'none'"]),
        "{csp}"
    );
    assert_eq!(directive(csp, "default-src"), Some(vec!["'none'"]), "{csp}");
}

#[tokio::test]
async fn a_preview_answers_a_byte_range() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;
    let r = s.get_range("/preview/t1", "bytes=2-5").await;
    assert_eq!(r.status(), 206);
    assert_eq!(r.body(), b"2345");
    assert_eq!(r.header("content-range"), "bytes 2-5/10");
    assert_eq!(r.header("content-type"), "application/pdf");
    // Range responses need the same document policy as full responses so PDF paging does
    // not change permissions between requests.
    assert_eq!(
        r.header("content-security-policy"),
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
         frame-ancestors 'self'; form-action 'none'; base-uri 'none'"
    );

    // Require the same policy on an unsatisfiable-range response as on successful preview
    // responses.
    let past = s.get_range("/preview/t1", "bytes=999-1000").await;
    assert_eq!(past.status(), 416);
    assert_eq!(
        past.header("content-security-policy"),
        r.header("content-security-policy")
    );
}

/// Clamp range ends to the verified length and refuse starts outside it. File growth after
/// verification must not widen the readable range.
#[tokio::test]
async fn a_range_cannot_read_past_the_verified_length() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;

    let over = s.get_range("/preview/t1", "bytes=6-999").await;
    assert_eq!(over.status(), 206);
    assert_eq!(over.body(), b"6789");
    assert_eq!(over.header("content-range"), "bytes 6-9/10");

    let open = s.get_range("/preview/t1", "bytes=8-").await;
    assert_eq!(open.status(), 206);
    assert_eq!(open.body(), b"89");
    assert_eq!(open.header("content-range"), "bytes 8-9/10");

    let suffix = s.get_range("/preview/t1", "bytes=-3").await;
    assert_eq!(suffix.status(), 206);
    assert_eq!(suffix.body(), b"789");
    assert_eq!(suffix.header("content-range"), "bytes 7-9/10");

    let past = s.get_range("/preview/t1", "bytes=10-12").await;
    assert_eq!(past.status(), 416);
    assert_eq!(past.header("content-range"), "bytes */10");
    assert!(past.body().is_empty());
}

/// Reloads and PDF byte-range paging require repeated requests to succeed with one token.
#[tokio::test]
async fn a_token_answers_a_second_request() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;
    assert_eq!(s.get("/preview/t1").await.status(), 200);
    assert_eq!(s.get("/preview/t1").await.body(), b"0123456789");
    assert_eq!(s.get_range("/preview/t1", "bytes=0-1").await.body(), b"01");
    assert_eq!(s.get("/preview/t1").await.status(), 200);
}

#[tokio::test]
async fn an_unknown_or_expired_token_is_refused_and_says_nothing_else() {
    let s = serve_with_token("t1", b"x", "pdf").await;
    let r = s.get("/preview/nope").await;
    assert_eq!(r.status(), 404);
    assert!(r.body().is_empty(), "the refusal carried a body");
    assert!(
        !r.has_header("content-disposition"),
        "the refusal answered as if it were a preview"
    );

    // A valid token must still succeed, ruling out a route that refuses every lookup.
    assert_eq!(s.get("/preview/t1").await.status(), 200);
}

/// The directives `form-action` and `base-uri` do not inherit `default-src`. Require both
/// explicit restrictions to prevent document form submission and base-URL changes despite
/// `default-src 'none'`.
#[tokio::test]
async fn a_preview_forbids_forms_and_a_base_element() {
    let s = serve_with_token("t1", b"%PDF-1.7", "pdf").await;
    let r = s.get("/preview/t1").await;
    let csp = r.header("content-security-policy");
    assert!(csp.contains("form-action 'none'"), "got {csp}");
    assert!(csp.contains("base-uri 'none'"), "got {csp}");
}

/// The preview URL contains the capability. Require `no-referrer` so navigation cannot
/// disclose `/preview/<token>` in a Referer header. Advertise byte ranges for PDF paging.
#[tokio::test]
async fn a_preview_says_no_referrer_and_advertises_ranges() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;
    let r = s.get("/preview/t1").await;
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert_eq!(r.header("accept-ranges"), "bytes");
    assert_eq!(r.header("content-length"), "10");
}

/// The daemon rejects unsupported kinds at the HTTP route too. Socket admission
/// already restricts kinds to `pdf`, but the route must never fall back to inline
/// `application/octet-stream` for arbitrary bytes or HTML.
#[tokio::test]
async fn a_kind_this_daemon_cannot_serve_is_refused() {
    for (bytes, kind) in [
        (&b"MZ\x90\x00"[..], "exe"),
        (&b"<!doctype html><p>hi"[..], "html"),
    ] {
        let s = serve_with_token("t1", bytes, kind).await;
        let r = s.get("/preview/t1").await;
        assert_eq!(r.status(), 404, "{kind}");
        assert!(!r.has_header("content-disposition"), "{kind}");
        assert!(r.body().is_empty(), "{kind}");
    }
}

/// The HTTP route ignores unsupported or malformed ranges and serves the full document.
/// A valid empty suffix `bytes=-0` instead requires HTTP 416, or a client could place a
/// full response at an incorrect offset.
#[tokio::test]
async fn a_range_that_is_malformed_is_ignored_and_an_empty_one_is_refused() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;

    for spec in ["chapters=1-2", "bytes=oops", "bytes=1-2,4-5", "bytes=5-3"] {
        let r = s.get_range("/preview/t1", spec).await;
        assert_eq!(r.status(), 200, "{spec} was not ignored");
        assert_eq!(r.body(), b"0123456789", "{spec}");
        assert!(!r.has_header("content-range"), "{spec} answered as a range");
    }

    let empty = s.get_range("/preview/t1", "bytes=-0").await;
    assert_eq!(empty.status(), 416);
    assert_eq!(empty.header("content-range"), "bytes */10");
    assert!(empty.body().is_empty());
}

/// Derive the fixture size from `PREVIEW_CHUNK_BYTES` so it always exercises multiple
/// streamed chunks. Check the full body and a range spanning a boundary for missing or
/// duplicated bytes.
#[tokio::test]
async fn a_preview_spanning_several_chunks_is_stitched_back_exactly() {
    let chunk = tunneld::app::PREVIEW_CHUNK_BYTES;
    let bytes: Vec<u8> = (0..chunk * 3 + 517).map(|i| (i % 251) as u8).collect();
    let s = serve_with_token("t1", &bytes, "pdf").await;

    let whole = s.get("/preview/t1").await;
    assert_eq!(whole.status(), 200);
    assert_eq!(whole.header("content-length"), bytes.len().to_string());
    assert_eq!(whole.body(), &bytes[..], "the stitched body differs");

    let start = chunk - 5;
    let end = chunk + 4;
    let across = s
        .get_range("/preview/t1", &format!("bytes={start}-{end}"))
        .await;
    assert_eq!(across.status(), 206);
    assert_eq!(across.body(), &bytes[start..=end]);
    assert_eq!(
        across.header("content-range"),
        format!("bytes {start}-{end}/{}", bytes.len())
    );
}

/// A streamed read can fail after HTTP status and headers have been sent, so the client
/// must detect an incomplete body. Use a write-only regular file: it passes the file-type
/// check but `pread` returns `EBADF`. Removing `content-length` was measured to return
/// `Ok(b"")` instead of a client error. This checks the length header, not the stream’s
/// error arm: returning `Ok(None)` truncates identically and hyper aborts on the declared
/// length either way. Only the `preview_body` warning differs, and no test asserts that
/// log.
#[tokio::test]
async fn a_read_that_fails_aborts_the_response_rather_than_truncating_it() {
    let s = serve_with_token("t1", b"0123456789", "pdf").await;

    // Insert a write-only descriptor into the route’s real store to force read failure
    // without changing routing.
    let unreadable = s._dir.path().join("write-only.pdf");
    std::fs::write(&unreadable, b"0123456789").unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&unreadable)
        .unwrap();
    assert!(s
        .served
        .app
        .previews
        .put("t2", tunneld::preview::HeldPreview::new(file, "pdf", 10)));

    let resp = s
        .client
        .get(format!("https://{}/preview/t2", s.served.https_addr))
        .send()
        .await
        .expect("the headers are sent before any byte is read");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("10")
    );
    // An undetected truncation would return an empty successful body here.
    assert!(
        resp.bytes().await.is_err(),
        "a failed read was served as a complete, empty document"
    );

    // The failed response must affect only its own connection. The daemon must still serve
    // a valid preview.
    assert_eq!(s.get("/preview/t1").await.body(), b"0123456789");
}

/// A stack whose `pwa_dir` holds stand-ins for the four viewer files, an app
/// script and a file under `pdfjs/` that is not on the allowlist.
async fn serve_with_viewer_files() -> PreviewStack {
    let s = serve_with_token("t1", b"x", "pdf").await;
    let pwa = s._dir.path().join("pwa");
    std::fs::create_dir_all(pwa.join("pdfjs")).unwrap();
    for (name, body) in [
        ("pdf-viewer.html", "<html>viewer</html>"),
        ("pdf-viewer.js", "export const viewer = 1;"),
        ("pdfjs/pdf.min.mjs", "export const pdfjs = 1;"),
        ("pdfjs/pdf.worker.min.mjs", "export const worker = 1;"),
        ("pdfjs/other.js", "export const other = 1;"),
        ("app.js", "export const app = 1;"),
    ] {
        std::fs::write(pwa.join(name), body).unwrap();
    }
    s
}

const VIEWER_SCRIPTS: [&str; 3] = [
    "/pdf-viewer.js",
    "/pdfjs/pdf.min.mjs",
    "/pdfjs/pdf.worker.min.mjs",
];

#[tokio::test]
async fn the_pdf_viewer_page_is_framable_by_the_app_and_nothing_else() {
    let s = serve_with_viewer_files().await;
    let r = s.get("/pdf-viewer.html").await;
    assert_eq!(r.status(), 200);
    let csp = r.header("content-security-policy");
    assert_eq!(
        csp,
        "sandbox allow-scripts; default-src 'none'; script-src 'self'; \
         style-src 'unsafe-inline'; img-src blob: data:; frame-ancestors 'self'; \
         form-action 'none'; base-uri 'none'"
    );
    assert!(
        directive(csp, "sandbox").is_some_and(|d| d == ["allow-scripts"]),
        "the page must be an opaque origin by its own response: {csp}"
    );
    assert!(
        !csp.contains("frame-ancestors 'none'") && !csp.contains("connect-src"),
        "the app's policy was stamped over it: {csp}"
    );
    assert_eq!(r.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(r.header("cache-control"), "no-cache");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert!(r.has_header("last-modified"));
    assert!(!r.has_header("access-control-allow-origin"));
    assert_eq!(r.body(), b"<html>viewer</html>");
}

#[tokio::test]
async fn the_viewer_scripts_carry_cors_for_an_opaque_origin() {
    let s = serve_with_viewer_files().await;
    for path in VIEWER_SCRIPTS {
        let r = s.get(path).await;
        assert_eq!(r.status(), 200, "{path}");
        assert_eq!(r.header("content-type"), "text/javascript", "{path}");
        assert_eq!(r.header("access-control-allow-origin"), "*", "{path}");
        assert_eq!(r.header("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(r.header("cache-control"), "no-cache", "{path}");
        assert!(r.has_header("last-modified"), "{path}");
        assert!(!r.body().is_empty(), "{path}");
    }
}

#[tokio::test]
async fn a_path_outside_the_viewer_allowlist_keeps_the_app_headers() {
    let s = serve_with_viewer_files().await;
    for path in [
        "/pdfjs/../app.js",
        "/pdfjs/%2e%2e/app.js",
        "/pdfjs/other.js",
        "/pdfjs/",
        "/app.js",
    ] {
        let r = s.get(path).await;
        assert!(
            !r.has_header("access-control-allow-origin"),
            "{path} was served with viewer CORS"
        );
        if r.status() == 200 {
            let csp = r.header("content-security-policy");
            assert!(csp.contains("frame-ancestors 'none'"), "{path}: {csp}");
        }
    }
    let r = s.get("/pdfjs/other.js").await;
    assert_eq!(r.status(), 200, "the stand-in is served by the app's route");
    assert!(r
        .header("content-security-policy")
        .contains("frame-ancestors 'none'"));
}

#[tokio::test]
async fn a_revalidated_viewer_script_is_answered_304_without_a_body() {
    let s = serve_with_viewer_files().await;
    for path in ["/pdf-viewer.html"].into_iter().chain(VIEWER_SCRIPTS) {
        let first = s.get(path).await;
        let modified = first.header("last-modified").to_string();
        let again = s.get_with(path, "if-modified-since", &modified).await;
        assert_eq!(again.status(), 304, "{path}");
        assert!(again.body().is_empty(), "{path}");
        assert_eq!(again.header("cache-control"), "no-cache", "{path}");
        // The 304 carries the viewer's own headers, not the app's.
        if path == "/pdf-viewer.html" {
            assert!(again
                .header("content-security-policy")
                .starts_with("sandbox"));
        } else {
            assert_eq!(again.header("access-control-allow-origin"), "*", "{path}");
        }
    }
}

#[tokio::test]
async fn a_missing_viewer_file_is_not_found_not_a_listing() {
    let s = serve_with_token("t1", b"x", "pdf").await;
    let r = s.get("/pdf-viewer.js").await;
    assert_eq!(r.status(), 404);
    assert!(!r.has_header("access-control-allow-origin"));
}

/// Once written, unanswered store reads must survive more than one control-plane
/// restart without replaying ordinary commands or delivering duplicate answers.
#[tokio::test]
async fn a_tail_request_lost_with_its_control_plane_is_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let mut cp = FakeCp::dial(&cfg).await;
    let (keys, mut phone) = pair_on(&cfg, &served, "phone").await;
    until_serving(&mut phone).await;
    phone
        .send(&ClientMsg::SendFrame {
            frame: read_frame("ordinary-read"),
        })
        .await
        .unwrap();
    assert!(matches!(cp.next().await, TunToCp::Inbound { .. }));
    subscribe_tail(&mut phone, "trace/m1").await;
    let original = cp.next().await;
    let ask = match &original {
        TunToCp::TailRequest { ask, .. } => *ask,
        other => panic!("expected tail, got {other:?}"),
    };
    for _ in 0..2 {
        drop(cp);
        cp = FakeCp::dial(&cfg).await;
        let resent = cp.next().await;
        assert_eq!(
            serde_json::to_value(&resent).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
    }
    let answer = tail_answer(&keys.device_id(), "trace/m1", ask);
    cp.send(&answer).await;
    cp.send(&answer).await;
    assert_eq!(
        expect_tail(&mut phone, "trace/m1", "restarted tail").await,
        [8, 9]
    );
    hears_nothing(&mut phone, "a duplicate tail answer must be dropped").await;
    phone
        .send(&ClientMsg::RangeRequest {
            channel: "trace/m1".into(),
            from_seq: 1,
            to_seq: 4,
            from_part: 0,
            rid: Some(41),
        })
        .await
        .unwrap();
    let original = cp.next().await;
    let ask = match &original {
        TunToCp::RangeRequest { ask, .. } => *ask,
        other => panic!("expected range, got {other:?}"),
    };
    for _ in 0..2 {
        drop(cp);
        cp = FakeCp::dial(&cfg).await;
        let resent = cp.next().await;
        assert_eq!(
            serde_json::to_value(&resent).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
    }
    let answer = CpToTun::History {
        device_id: keys.device_id(),
        channel: "trace/m1".into(),
        frames: (1..=4).map(trace).collect(),
        ask,
    };
    cp.send(&answer).await;
    cp.send(&answer).await;
    match recv_frame(&mut phone).await {
        ServerMsg::History {
            channel,
            frames,
            rid,
        } => {
            assert_eq!(channel, "trace/m1");
            assert_eq!(rid, Some(41), "the replayed range's answer lost its rid");
            assert_eq!(
                frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
                [1, 2, 3, 4]
            );
        }
        other => panic!("range answer missing: {other:?}"),
    }
    hears_nothing(&mut phone, "a duplicate range answer must be dropped").await;
    drop(cp);
    let mut cp = FakeCp::dial(&cfg).await;
    // A new forwarded request is a barrier: completed reads and the earlier
    // Inbound must not precede it on the new link.
    phone
        .send(&ClientMsg::SendFrame {
            frame: read_frame("after-restarts"),
        })
        .await
        .unwrap();
    match cp.next().await {
        TunToCp::Inbound { frame, .. } => {
            assert_eq!(frame.body.unwrap()["nonce"], "after-restarts")
        }
        other => panic!("a completed ask was replayed: {other:?}"),
    }
    served.handle.abort();
}

/// One request on a kept-open connection proves the daemon has accepted it and
/// run its acceptors; the stream is returned so the socket stays open.
fn one_request_kept_open(
    addr: std::net::SocketAddr,
    tls: bool,
) -> (std::net::SocketAddr, Box<dyn std::any::Any + Send>) {
    use std::io::{Read, Write};
    let tcp = std::net::TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(WAIT)).unwrap();
    let local = tcp.local_addr().unwrap();
    let request = b"GET /nothing HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let mut head = [0u8; 12];
    if tls {
        let mut connector =
            openssl::ssl::SslConnector::builder(openssl::ssl::SslMethod::tls()).unwrap();
        connector.set_verify(openssl::ssl::SslVerifyMode::NONE);
        let mut stream = connector.build().connect("localhost", tcp).unwrap();
        stream.write_all(request).unwrap();
        stream.read_exact(&mut head).unwrap();
        (local, Box::new(stream))
    } else {
        let mut tcp = tcp;
        tcp.write_all(request).unwrap();
        tcp.read_exact(&mut head).unwrap();
        (local, Box::new(tcp))
    }
}

#[tokio::test]
async fn accepted_https_and_tunnel_streams_set_tcp_nodelay() {
    let dir = tempfile::tempdir().unwrap();
    let served = tunneld::serve(test_config(dir.path())).await.unwrap();
    for (name, addr, tls) in [
        ("https", served.https_addr, true),
        ("tunnel", served.addr, false),
    ] {
        let (local, _open) = tokio::task::spawn_blocking(move || one_request_kept_open(addr, tls))
            .await
            .unwrap();
        assert_eq!(
            nodelay::server_side_nodelay(addr, local),
            Some(true),
            "the {name} listener's accepted socket should set TCP_NODELAY"
        );
    }
    served.handle.abort();
}
