//! Run offer discovery off the link reader so slow harness or Ollama calls cannot delay Stop.
//! Validate launches against the last answered offer without starting another probe. Record
//! recents only for successful launches and accepted switches, or the wheel would promote
//! models the operator never ran. Refuse absent models as `model_not_offered`.
//!
//! A refusal for an unavailable model must direct the user to pick another model.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::payload::{LaunchModelsAnswer, LAUNCH_MODELS, LAUNCH_MODELS_ANSWER};
use proto::testing::{wait, wait_past, PROCESS_START};
use tunel_cp::adapter::ShimToCp;
use tunel_cp::launch_models::OllamaSource;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::ollama::Limits;
use tunel_cp::testing::{CollectedLink, CpBuilder, TestCp};

const ASKED: &str = "phone-a";
const OTHER: &str = "phone-b";

/// The values of Claude 2.1.332's catalogue, in Claude's order, as the fake
/// Claude answers `list_models` (`fixtures/claude-catalog-2.1.332.json`).
const CATALOGUE_VALUES: [&str; 13] = [
    "opus",
    "fable",
    "sonnet",
    "haiku",
    "claude-fable-5-1",
    "claude-haiku-4-5-20251001",
    "claude-sonnet-5",
    "claude-opus-5",
    "claude-fable-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
];

fn launch_models_payload(
    row: &serde_json::Value,
    nonce: &str,
    issued_at: u64,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "action": "launch_models", "nonce": nonce, "issued_at": issued_at,
    });
    for (k, v) in row.as_object().unwrap() {
        payload[k] = v.clone();
    }
    payload
}

fn frame_of(kind: &str, model_id: Option<&str>, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: model_id.map(String::from),
        seq: 0,
        ts: now_ms(),
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn ask_frame(keys: &Keys, row: serde_json::Value, nonce: &str) -> Frame {
    frame_of(
        LAUNCH_MODELS,
        None,
        signed_body(keys, &launch_models_payload(&row, nonce, now_ms())),
    )
}

fn claude() -> serde_json::Value {
    serde_json::json!({})
}

fn codex() -> serde_json::Value {
    serde_json::json!({"harness": "codex"})
}

fn ollama() -> serde_json::Value {
    serde_json::json!({"harness": "codex", "provider": "ollama"})
}

fn stop_frame(keys: &Keys, nonce: &str) -> Frame {
    stop_frame_for(keys, "nobody-here", nonce)
}

fn stop_frame_for(keys: &Keys, model_id: &str, nonce: &str) -> Frame {
    frame_of(
        "stop",
        Some(model_id),
        signed_body(
            keys,
            &serde_json::json!({"action": "stop", "model_id": model_id,
                                "nonce": nonce, "issued_at": now_ms()}),
        ),
    )
}

fn launch_frame(keys: &Keys, fields: serde_json::Value, nonce: &str) -> Frame {
    let mut payload = serde_json::json!({
        "action": "launch", "nonce": nonce, "issued_at": now_ms(),
    });
    for (k, v) in fields.as_object().unwrap() {
        payload[k] = v.clone();
    }
    frame_of("launch", None, signed_body(keys, &payload))
}

fn inbound(device_id: &str, frame: Frame) -> TunToCp {
    TunToCp::Inbound {
        device_id: device_id.into(),
        frame,
    }
}

fn answers_in(sent: Vec<CpToTun>) -> Vec<(String, LaunchModelsAnswer, Frame)> {
    sent.into_iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } if frame.kind == LAUNCH_MODELS_ANSWER => {
                let body = serde_json::from_value(frame.body.clone().unwrap()).unwrap();
                Some((device_id, body, frame))
            }
            _ => None,
        })
        .collect()
}

fn answer_for(cp: &TestCp, nonce: &str) -> LaunchModelsAnswer {
    cp.wait(&format!("the launch_models answer for {nonce}"), || {
        Ok(answers_in(cp.sent())
            .into_iter()
            .find(|(_, a, _)| a.nonce == nonce)
            .map(|(_, a, _)| a))
    })
}

fn stop_acked(sent: &[CpToTun], nonce: &str) -> bool {
    stop_ack(sent, nonce).is_some()
}

fn stop_ack(sent: &[CpToTun], nonce: &str) -> Option<serde_json::Value> {
    sent.iter().find_map(|m| match m {
        CpToTun::Deliver { frame, .. }
            if frame.kind == "stop_ack"
                && frame.body.as_ref().is_some_and(|b| b["nonce"] == nonce) =>
        {
            frame.body.clone()
        }
        _ => None,
    })
}

/// The launcher records launch parameters without starting a process and returns confirmed stops.
#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<LaunchSpec>>,
}

impl RecordingLauncher {
    fn launched(&self) -> usize {
        self.launched.lock().unwrap().len()
    }
}

impl ResidentLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launched.lock().unwrap().push(spec.clone());
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// The fixture keeps the browsable root alive beside the recording control plane and collected link.
struct Launching {
    cp: TestCp,
    launcher: Arc<RecordingLauncher>,
    proj: String,
    _root: tempfile::TempDir,
}

fn launching() -> Launching {
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().join("root");
    std::fs::create_dir_all(root.join("proj")).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp =
        CpBuilder::new_temp_with(|b| b.browse_root(Some(root.clone())).launcher(launcher.clone()));
    cp.collect_link();
    Launching {
        cp,
        launcher,
        proj: root.join("proj").display().to_string(),
        _root: root_dir,
    }
}

/// Wait for the launch worker to finish before reading the acknowledgement and recorded recent
/// model.
fn launch(t: &Launching, keys: &Keys, fields: serde_json::Value, nonce: &str) -> serde_json::Value {
    t.cp.deliver(inbound(ASKED, launch_frame(keys, fields, nonce)))
        .unwrap();
    assert!(
        t.cp.wait_for_inbound_workers(),
        "the launch worker never finished"
    );
    t.cp.bodies("launch_ack")
        .into_iter()
        .find(|a| a["nonce"] == nonce)
        .unwrap_or_else(|| panic!("no launch_ack for {nonce}"))
}

fn ask(cp: &TestCp, device: &str, frame: Frame) {
    cp.deliver(inbound(device, frame)).unwrap();
}

/// The held fixture's time limit is independent of the test and above the test wait deadline.
const BOUND_SECS: u64 = 120;

struct Fakes {
    dir: tempfile::TempDir,
}

impl Fakes {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Complete the Codex handshake, then hold model/list on a FIFO so the test can verify
    /// Stop proceeds before releasing the answer. Count starts and keep stdin open after
    /// replying.
    fn held_codex(&self) -> String {
        let fifo = self.path("release");
        let c = std::ffi::CString::new(fifo.display().to_string()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
        let reply = r#"{"id":2,"result":{"data":[{"id":"gpt-5.6-terra"},{"id":"gpt-5.6-sol"}]}}"#;
        std::fs::write(self.path("model-list.json"), format!("{reply}\n")).unwrap();
        let path = self.path("codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 echo started >> '{starts}'\n\
                 IFS= read -r line\n\
                 echo '{{\"id\":1,\"result\":{{}}}}'\n\
                 IFS= read -r line\n\
                 IFS= read -r line\n\
                 timeout {bound} sh -c \"IFS= read -r go < '{fifo}'\" || exit 1\n\
                 cat '{reply}'\n\
                 exec cat >/dev/null\n",
                // Bound the fixture itself so failure before FIFO release cannot leave it
                // blocked indefinitely.
                bound = BOUND_SECS,
                starts = self.path("starts").display(),
                fifo = fifo.display(),
                reply = self.path("model-list.json").display(),
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// Writes a line to `starts` when started, reads the `list_models`
    /// request, then holds its answer (Claude 2.1.332's catalogue) on a FIFO
    /// until the test releases it.
    fn held_claude(&self) -> String {
        let fifo = self.path("release");
        let c = std::ffi::CString::new(fifo.display().to_string()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
        let path = self.path("claude");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 echo started >> '{starts}'\n\
                 IFS= read -r line\n\
                 timeout {bound} sh -c \"IFS= read -r go < '{fifo}'\" || exit 1\n\
                 cat '{reply}'\n\
                 exec cat >/dev/null\n",
                bound = BOUND_SECS,
                starts = self.path("starts").display(),
                fifo = fifo.display(),
                reply = concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/claude-catalog-2.1.332.json"
                ),
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(self.path("starts"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn release(&self) {
        let mut fifo = std::fs::OpenOptions::new()
            .write(true)
            .open(self.path("release"))
            .unwrap();
        writeln!(fifo, "go").unwrap();
    }
}

/// Signal arrival of the tags request and wait for the returned release channel before
/// answering with local and cloud models.
fn held_ollama() -> (String, Sender<()>, Receiver<()>) {
    const TAGS: &str = r#"{"models":[
      {"name":"qwen3:0.6b","model":"qwen3:0.6b"},
      {"name":"gpt-oss:120b-cloud","model":"gpt-oss:120b-cloud","remote_host":"https://ollama.com:443"}
    ]}"#;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (release, released) = channel::<()>();
    let (arrived, asked) = channel::<()>();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            read_head(&mut conn);
            let _ = arrived.send(());
            let _ = released.recv();
            let _ = write!(
                conn,
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{TAGS}",
                TAGS.len()
            );
        }
    });
    (base, release, asked)
}

fn read_head(conn: &mut TcpStream) {
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        if conn.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        raw.push(byte[0]);
    }
}

fn ollama_at(base: String) -> OllamaSource {
    OllamaSource {
        base,
        catalog: None,
        limits: Limits {
            timeout: Duration::from_secs(30),
            load_timeout: Duration::from_secs(30),
        },
        catalog_timeout: Duration::from_secs(30),
    }
}

#[test]
fn a_signed_launch_models_is_answered_direct_to_the_asking_device_and_never_stored() {
    let cp = CpBuilder::new_temp();
    cp.collect_link();
    let keys = Keys::generate();
    ask(&cp, ASKED, ask_frame(&keys, claude(), "c-1"));
    let answer = answer_for(&cp, "c-1");
    let all = answers_in(cp.sent());
    assert_eq!(all.len(), 1, "{all:?}");
    let (device_id, _, frame) = &all[0];
    assert_eq!(device_id, ASKED);
    assert_eq!(frame.channel, "control");
    assert_eq!(frame.seq, 0, "a direct answer carried a sequence");
    let ids: Vec<&str> = answer.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, CATALOGUE_VALUES);
    let labels: Vec<&str> = answer.models.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(
        labels[..4],
        ["Opus 5.5", "Fable 5.2", "Sonnet 5.5", "Haiku 5.5"]
    );
    assert_eq!(answer.default.as_deref(), Some("opus"));
    assert!(!answer.unreachable);
    assert!(
        cp.bodies(LAUNCH_MODELS_ANSWER).is_empty(),
        "the answer was published to every device"
    );
}

/// The fixture uses a bound daemon to publish refusal records without a resident id.
struct Bound {
    _dir: tempfile::TempDir,
    cp: Arc<tunel_cp::daemon::Cp>,
    link: CollectedLink,
}

fn bound() -> Bound {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path()).bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    Bound {
        _dir: dir,
        cp,
        link,
    }
}

impl Bound {
    fn ask(&self, frame: Frame) {
        tunel_cp::testing::deliver(&self.cp, inbound(ASKED, frame)).unwrap();
    }

    fn refusals(&self) -> Vec<serde_json::Value> {
        self.link
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Deliver { frame, .. } if frame.kind == "refused" => frame.body,
                _ => None,
            })
            .collect()
    }
}

#[test]
fn an_unsigned_a_stale_and_a_replayed_launch_models_are_refused_and_recorded() {
    let t = bound();
    let keys = Keys::generate();

    t.ask(frame_of(
        LAUNCH_MODELS,
        None,
        launch_models_payload(&claude(), "a1", now_ms()),
    ));
    let long_ago = now_ms() - 2 * proto::freshness::FRESHNESS_WINDOW_MS;
    t.ask(frame_of(
        LAUNCH_MODELS,
        None,
        signed_body(&keys, &launch_models_payload(&claude(), "b2", long_ago)),
    ));
    let once = ask_frame(&keys, claude(), "c3");
    t.ask(once.clone());
    t.ask(once);

    let refused = wait("three refusals of launch_models", || {
        let r: Vec<_> = t
            .refusals()
            .into_iter()
            .filter(|b| b["command"] == "launch_models")
            .collect();
        Ok((r.len() >= 3).then_some(r))
    });
    let mut got: Vec<(String, String)> = refused
        .iter()
        .map(|b| {
            (
                b["because"].as_str().unwrap_or_default().to_string(),
                b["nonce"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("malformed".to_string(), String::new()),
            ("replayed".to_string(), "c3".to_string()),
            ("stale".to_string(), "b2".to_string()),
        ]
    );
    // A Claude ask is answered on its row's own thread, not a worker slot, so
    // the wait is for its answer. The replay was refused before reaching it.
    let answered: Vec<String> = wait("the answer to c3", || {
        let answered: Vec<String> = answers_in(t.link.sent())
            .into_iter()
            .map(|(_, a, _)| a.nonce)
            .collect();
        Ok((!answered.is_empty()).then_some(answered))
    });
    assert_eq!(
        answered,
        ["c3"],
        "only the first of the replayed pair is answered"
    );
}

/// The daemon rejects mismatches between frame kind and signed action without dispatching launch, stop or
/// model discovery.
#[test]
fn a_payload_signed_for_launch_models_cannot_be_rekinded() {
    let t = bound();
    let keys = Keys::generate();
    let as_launch = Frame {
        kind: "launch".into(),
        ..ask_frame(&keys, claude(), "d1")
    };
    t.ask(as_launch);
    let as_stop = Frame {
        kind: "stop".into(),
        ..ask_frame(&keys, claude(), "d2")
    };
    t.ask(as_stop);
    let as_ask = Frame {
        kind: LAUNCH_MODELS.into(),
        ..launch_frame(&keys, serde_json::json!({"path": "proj"}), "d3")
    };
    t.ask(as_ask);
    let refused = wait("all three re-kinded payloads are refused", || {
        let r = t.refusals();
        Ok((r.len() >= 3).then_some(r))
    });
    let mut got: Vec<(String, String)> = refused
        .iter()
        .map(|b| {
            (
                b["command"].as_str().unwrap_or_default().to_string(),
                b["because"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("launch".to_string(), "unknown_action".to_string()),
            ("launch_models".to_string(), "unknown_action".to_string()),
            ("stop".to_string(), "unknown_action".to_string()),
        ]
    );
    assert!(tunel_cp::testing::wait_for_inbound_workers(&t.cp));
    // A Claude ask is answered on its row's own thread, in arrival order, so a
    // genuine ask sent last is answered no earlier than one a re-kinded
    // payload could have queued.
    t.ask(ask_frame(&keys, claude(), "d4"));
    let answered: Vec<String> = wait("the answer to d4", || {
        let answered: Vec<String> = answers_in(t.link.sent())
            .into_iter()
            .map(|(_, a, _)| a.nonce)
            .collect();
        Ok(answered.contains(&"d4".to_string()).then_some(answered))
    });
    assert_eq!(answered, ["d4"], "a re-kinded payload was answered");
    assert!(
        !t.link.sent().iter().any(|m| matches!(m,
            CpToTun::Deliver { frame, .. } if frame.kind == "launch_ack" || frame.kind == "stop_ack")),
        "a re-kinded payload was carried out"
    );
}

/// The test holds model discovery while checking a later Stop is acknowledged. Concurrent device
/// requests must share one Codex start and retain their individual nonces.
#[test]
fn codex_asks_run_off_the_reader_and_concurrent_ones_share_one_harness_start() {
    let f = Fakes::new();
    let cp = CpBuilder::new_temp_with(|b| b.codex_bin(f.held_codex()));
    cp.collect_link();
    // Use an isolated Codex home because constructing lean argv reads its config.
    let home = f.path("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    tunel_cp::testing::configure_usage_probe(&cp, |cfg| {
        cfg.codex_home = home;
        cfg.dir = f.path("usage-probe");
        // Disable the cache so a single start proves concurrent request sharing rather than
        // reuse of a completed reading.
        cfg.cache_ms = 0;
    });
    tunel_cp::testing::configure_launch_models(&cp, OllamaSource::for_control_plane());
    let keys = Keys::generate();

    ask(&cp, ASKED, ask_frame(&keys, codex(), "e1"));
    ask(&cp, OTHER, ask_frame(&keys, codex(), "e2"));
    wait_past(PROCESS_START, "Codex has started", || {
        Ok((f.starts() >= 1).then_some(()))
    });
    ask(&cp, ASKED, stop_frame(&keys, "s1"));
    cp.wait("the stop's ack", || {
        Ok(stop_acked(&cp.sent(), "s1").then_some(()))
    });
    assert!(
        answers_in(cp.sent()).is_empty(),
        "Codex's answer came before the stop's, so the ask ran on the reader"
    );

    f.release();
    let first = answer_for(&cp, "e1");
    let second = answer_for(&cp, "e2");
    let routed: Vec<(String, String)> = answers_in(cp.sent())
        .into_iter()
        .map(|(device, a, _)| (device, a.nonce))
        .collect();
    assert_eq!(
        routed,
        [
            (ASKED.to_string(), "e1".to_string()),
            (OTHER.to_string(), "e2".to_string())
        ]
    );
    for answer in [&first, &second] {
        let ids: Vec<&str> = answer.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-5.6-terra", "gpt-5.6-sol"]);
        assert!(!answer.unreachable);
    }
    assert_eq!(f.starts(), 1, "two asks started Codex twice");
}

/// Claude's catalogue asks are coalesced onto one thread, never a worker
/// slot each. More asks than there are slots, all held on one Claude start,
/// leave a Stop its slot, and every ask is answered from that one start.
#[test]
fn stop_succeeds_while_claude_catalogue_requests_exceed_the_worker_pool() {
    let f = Fakes::new();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = CpBuilder::new_temp_with(|b| b.claude_bin(f.held_claude()).launcher(launcher));
    cp.collect_link();
    tunel_cp::testing::configure_usage_probe(&cp, |cfg| cfg.dir = f.path("usage-probe"));
    tunel_cp::testing::configure_launch_models(&cp, OllamaSource::for_control_plane());
    // A clock that stands still, so the held start never reaches its deadline
    // however long the machine takes.
    tunel_cp::testing::set_usage_clock(&cp, Arc::new(|| 1_000_000));
    let keys = Keys::generate();
    let id = cp.register_running("tunel-held");

    let asks = tunel_cp::daemon::MAX_INBOUND_WORKERS + 2;
    for n in 0..asks {
        let device = if n % 2 == 0 { ASKED } else { OTHER };
        ask(&cp, device, ask_frame(&keys, claude(), &format!("m{n}")));
    }
    wait_past(PROCESS_START, "Claude has started", || {
        Ok((f.starts() >= 1).then_some(()))
    });
    ask(&cp, ASKED, stop_frame_for(&keys, &id, "s-pool"));
    let ack = cp.wait("the stop's ack", || Ok(stop_ack(&cp.sent(), "s-pool")));
    assert_eq!(ack["result"], "stopped", "{ack}");
    assert!(
        answers_in(cp.sent()).is_empty(),
        "Claude's answer came before the stop's"
    );

    f.release();
    for n in 0..asks {
        let answer = answer_for(&cp, &format!("m{n}"));
        let ids: Vec<&str> = answer.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, CATALOGUE_VALUES, "m{n}");
    }
    assert_eq!(f.starts(), 1, "the asks started Claude more than once");
}

/// The test holds the Ollama response to verify its socket read cannot block a later Stop on the link
/// reader.
#[test]
fn the_ollama_ask_never_runs_on_the_reader() {
    let (base, release, asked) = held_ollama();
    let cp = CpBuilder::new_temp();
    cp.collect_link();
    tunel_cp::testing::configure_launch_models(&cp, ollama_at(base));
    let keys = Keys::generate();

    ask(&cp, ASKED, ask_frame(&keys, ollama(), "f1"));
    asked
        .recv_timeout(proto::testing::WAIT)
        .unwrap_or_else(|e| {
            panic!(
                "the fake Ollama was never asked ({e}); sent: {:?}",
                cp.sent()
            )
        });
    ask(&cp, ASKED, stop_frame(&keys, "s2"));
    cp.wait("the stop's ack", || {
        Ok(stop_acked(&cp.sent(), "s2").then_some(()))
    });
    assert!(
        answers_in(cp.sent()).is_empty(),
        "Ollama's answer came before the stop's, so the ask ran on the reader"
    );

    release.send(()).unwrap();
    let answer = answer_for(&cp, "f1");
    let ids: Vec<&str> = answer.models.iter().map(|m| m.id.as_str()).collect();
    assert!(ids.contains(&"qwen3:0.6b"), "{ids:?}");
    assert_eq!(answer.default.as_deref(), Some("qwen3:0.6b"));
    assert!(!answer.unreachable);
}

/// The test holds the recents `sync_all` write after launch and verifies Stop still answers. A concurrent
/// Claude offer should already include the new model from memory.
#[test]
fn a_stop_is_acked_and_a_claude_ask_answered_while_a_recents_write_is_held() {
    let t = launching();
    let keys = Keys::generate();
    let hold = tunel_cp::testing::hold_next_recents_write(&t.cp);
    t.cp.deliver(inbound(
        ASKED,
        launch_frame(
            &keys,
            serde_json::json!({"path": t.proj, "harness_model": "sonnet"}),
            "g1",
        ),
    ))
    .unwrap();
    t.cp.wait("the launch reaches the recents write", || {
        match hold.arrived.try_recv() {
            Ok(()) => Ok(Some(())),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    });

    ask(&t.cp, ASKED, stop_frame(&keys, "s3"));
    t.cp.wait("the stop's ack", || {
        Ok(stop_acked(&t.cp.sent(), "s3").then_some(()))
    });
    ask(&t.cp, ASKED, ask_frame(&keys, claude(), "g2"));
    let answer = answer_for(&t.cp, "g2");
    assert_eq!(answer.recent, ["sonnet"]);

    hold.release.send(()).unwrap();
    assert!(
        t.cp.wait_for_inbound_workers(),
        "the held write never finished"
    );
}

#[test]
fn a_successful_launch_records_its_model_and_a_refused_one_does_not() {
    let t = launching();
    let keys = Keys::generate();
    let started = launch(
        &t,
        &keys,
        serde_json::json!({"path": t.proj, "harness_model": "sonnet"}),
        "h1",
    );
    assert_eq!(started["result"], "started", "{started}");
    let refused = launch(
        &t,
        &keys,
        serde_json::json!({"path": format!("{}/missing", t.proj), "harness_model": "haiku"}),
        "h2",
    );
    assert_eq!(refused["result"], "refused", "{refused}");

    ask(&t.cp, ASKED, ask_frame(&keys, claude(), "h3"));
    assert_eq!(answer_for(&t.cp, "h3").recent, ["sonnet"]);
}

fn switch_frame(keys: &Keys, model_id: &str, harness_model: &str, nonce: &str) -> Frame {
    frame_of(
        "set_harness_model",
        Some(model_id),
        signed_body(
            keys,
            &serde_json::json!({"action": "set_harness_model", "model_id": model_id,
                                "harness_model": harness_model, "nonce": nonce,
                                "issued_at": now_ms()}),
        ),
    )
}

fn outcome(model_id: &str, nonce: &str, ok: bool) -> ShimToCp {
    ShimToCp::HarnessModelOutcome {
        model_id: model_id.to_string(),
        nonce: nonce.to_string(),
        ok,
        busy: false,
        detail: None,
    }
}

#[test]
fn an_accepted_switch_records_its_model_and_a_failed_one_does_not() {
    let cp = CpBuilder::new_temp();
    cp.collect_link();
    let keys = Keys::generate();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(ShimToCp::HarnessModelState {
        model_id: id.clone(),
        harness_model: Some("claude-opus-5".into()),
        available: vec!["opus".into(), "sonnet".into(), "haiku".into()],
        entries: Vec::new(),
    })
    .unwrap();

    ask(&cp, ASKED, switch_frame(&keys, &id, "sonnet", "i1"));
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(outcome(&id, "i1", true)).unwrap();

    ask(&cp, ASKED, switch_frame(&keys, &id, "haiku", "i2"));
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(outcome(&id, "i2", false)).unwrap();

    ask(&cp, ASKED, ask_frame(&keys, claude(), "i3"));
    assert_eq!(answer_for(&cp, "i3").recent, ["sonnet"]);
}

#[test]
fn a_launch_outside_the_last_answered_offer_is_refused_model_not_offered() {
    let t = launching();
    let keys = Keys::generate();
    ask(&t.cp, ASKED, ask_frame(&keys, claude(), "j1"));
    answer_for(&t.cp, "j1");

    let ack = launch(
        &t,
        &keys,
        serde_json::json!({"path": t.proj, "harness_model": "gpt-5.6-sol"}),
        "j2",
    );
    assert_eq!(ack["result"], "refused", "{ack}");
    assert_eq!(ack["reason"], "model_not_offered", "{ack}");
    assert_eq!(
        t.launcher.launched(),
        0,
        "a refused launch started something"
    );

    let offered = launch(
        &t,
        &keys,
        serde_json::json!({"path": t.proj, "harness_model": "haiku"}),
        "j3",
    );
    assert_eq!(offered["result"], "started", "{offered}");
}

#[test]
fn a_launch_with_no_answered_offer_is_not_checked() {
    let t = launching();
    let keys = Keys::generate();
    let ack = launch(
        &t,
        &keys,
        serde_json::json!({"path": t.proj, "harness_model": "not-a-model"}),
        "k1",
    );
    assert_eq!(ack["result"], "started", "{ack}");
    assert_eq!(t.launcher.launched(), 1);
}
