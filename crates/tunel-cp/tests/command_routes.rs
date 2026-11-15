//! Every command `tunneld` forwards to the control plane is carried out here,
//! and every command the table routes elsewhere is refused here.
//!
//! The expected answers are written out in this file, independently of
//! `proto::command::CommandKind::spec`: a test that read the route from the
//! table would only check that dispatch follows the table, and would pass
//! with a row routed wrongly or an arm emptied out. What is checked is what a
//! phone would see: the answer a command produces, carrying the nonce of the
//! request it answers.

use std::sync::{Arc, Mutex};

use proto::frame::{Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::testing::{CpBuilder, TestCp};

#[path = "../../proto/tests/common/signed_payloads.rs"]
mod signed_payloads;

/// The device every exemplar is sent from.
const DEVICE: &str = "dev-phone-1";
/// The resident every exemplar that names one names: the id
/// `signed_payloads::minimal` writes into its payloads.
const RESIDENT: &str = "tunel-a1b2";

/// Starts nothing and stops whatever it is asked to, so a stop is answered
/// with the harness's ordinary outcome and no process is involved.
struct FakeLauncher;

impl ResidentLauncher for FakeLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// A control plane with one running resident and a collecting link, whose
/// harnesses and usage probe are paths that start nothing.
///
/// The harness paths are under a directory handed back beside the control
/// plane and kept for as long as it is, so they name nothing for the whole
/// test rather than a directory that has already gone.
fn control_plane() -> (TestCp, tempfile::TempDir) {
    let scratch = tempfile::tempdir().expect("scratch");
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(Arc::new(FakeLauncher))
            .claude_bin(scratch.path().join("no-claude").display().to_string())
            .codex_bin(scratch.path().join("no-codex").display().to_string())
    });
    let probe = cp.dir.path().join("usage-probe");
    let codex_home = cp.dir.path().join("codex-home");
    std::fs::create_dir_all(&probe).unwrap();
    std::fs::create_dir_all(&codex_home).unwrap();
    tunel_cp::testing::configure_usage_probe(&cp, |cfg| {
        cfg.dir = probe;
        cfg.codex_home = codex_home;
    });
    cp.collect_link();
    cp.register_running(RESIDENT);
    (cp, scratch)
}

/// Delivers `msg` on this thread under a log subscriber scoped to the call,
/// and hands back what it logged. Every arm runs on the reader first, so a
/// refusal made there is in the text, whatever a worker logs later.
fn deliver_logged(cp: &TestCp, msg: TunToCp) -> String {
    let log = Captured::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tunel_cp::testing::deliver(&cp.cp, msg).expect("the frame is handled")
    });
    log.text()
}

fn frame(kind: &str, model_id: Option<&str>, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: model_id.map(str::to_string),
        seq: 0,
        ts: proto::frame::now_ms(),
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// A signed command as `tunneld` forwards one: the payload `minimal` builds
/// for `action`, under the frame kind `kind`. The control plane does not
/// verify the signature, which is the boundary's job, so any will do.
fn signed(kind: &str, action: &str) -> (Frame, String) {
    let payload = signed_payloads::minimal(action);
    let nonce = payload["nonce"].as_str().unwrap().to_string();
    let body = serde_json::json!({ "payload": payload.to_string(), "sig": "x" });
    (frame(kind, Some(RESIDENT), body), nonce)
}

/// Where an answer goes, and which kinds of it count.
#[derive(Debug, Clone, Copy)]
enum Answer {
    /// Published on `control`, as one of these frame kinds.
    Published(&'static [&'static str]),
    /// Sent to the asking device alone, as one of these frame kinds.
    Direct(&'static [&'static str]),
    /// A direct answer that carries no nonce: the usage limits.
    DirectWithoutNonce(&'static str),
    /// `AppReady` or `AppRefused`, to the asking device.
    App,
}

/// One message on the link as `(how, kind, device, nonce)`, or `None` for one
/// that answers no request.
fn as_answer(m: &CpToTun) -> Option<(&'static str, String, Option<String>, Option<String>)> {
    let nonce_of = |frame: &Frame| {
        frame
            .body
            .as_ref()
            .and_then(|b| b.get("nonce"))
            .and_then(|n| n.as_str())
            .map(str::to_string)
    };
    match m {
        CpToTun::Deliver { frame, .. } if frame.channel == "control" => {
            Some(("published", frame.kind.clone(), None, nonce_of(frame)))
        }
        CpToTun::Direct { device_id, frame } => Some((
            "direct",
            frame.kind.clone(),
            Some(device_id.clone()),
            nonce_of(frame),
        )),
        CpToTun::AppReady {
            device_id, nonce, ..
        } => Some((
            "app",
            "app_ready".into(),
            Some(device_id.clone()),
            nonce.clone(),
        )),
        CpToTun::AppRefused {
            device_id, nonce, ..
        } => Some((
            "app",
            "app_refused".into(),
            Some(device_id.clone()),
            nonce.clone(),
        )),
        _ => None,
    }
}

/// Whether `kind` is a refusal: what a command that was not carried out is
/// answered with, so a row that wants something else fails on it at once
/// rather than waiting out the deadline.
fn is_refusal(how: &str, kind: &str) -> bool {
    (how == "direct" && kind == "request_refused") || (how == "published" && kind == "refused")
}

/// Delivers `msg`, then waits for the answer `want` describes or for a
/// refusal, and checks that what arrived is the answer, to the asking device,
/// carrying `nonce`.
///
/// It also checks that the command was not turned away as one for another
/// daemon. A row whose own handler can answer `request_refused` (a preview on
/// a server with no preview socket) would otherwise read the same whether it
/// was carried out here or never reached its arm.
fn assert_answered(row: &str, msg: TunToCp, want: Answer, nonce: &str) {
    let (cp, _scratch) = control_plane();
    let log = deliver_logged(&cp, msg);
    assert!(
        !log.contains("not for this daemon"),
        "{row} was turned away as a command for another daemon: {log:?}"
    );
    let wanted = |how: &str, kind: &str| match want {
        Answer::Published(kinds) => how == "published" && kinds.contains(&kind),
        Answer::Direct(kinds) => how == "direct" && kinds.contains(&kind),
        Answer::DirectWithoutNonce(k) => how == "direct" && kind == k,
        Answer::App => how == "app",
    };
    let (how, kind, device, got) = cp.wait(&format!("{row}'s answer"), || {
        Ok(cp
            .sent()
            .iter()
            .filter_map(as_answer)
            .find(|(how, kind, _, _)| wanted(how, kind) || is_refusal(how, kind)))
    });
    assert!(
        wanted(how, &kind),
        "{row} was answered with a {how} {kind}, not {want:?}; the link carried {:?}",
        cp.sent()
    );
    if how != "published" {
        assert_eq!(
            device.as_deref(),
            Some(DEVICE),
            "{row}'s answer went to another device"
        );
    }
    if !matches!(want, Answer::DirectWithoutNonce(_)) {
        assert_eq!(
            got.as_deref(),
            Some(nonce),
            "{row}'s {kind} did not carry the request's nonce"
        );
    }
    assert!(cp.wait_for_inbound_workers(), "{}", cp.state());
}

fn inbound(frame: Frame) -> TunToCp {
    TunToCp::Inbound {
        device_id: DEVICE.into(),
        frame,
    }
}

/// One exemplar of every command `tunneld` forwards to the control plane, and
/// the answer it must produce here. Each runs against its own control plane,
/// so one command's effect (a stop, a forget) cannot answer for another's.
#[test]
fn every_kind_routed_to_the_control_plane_is_carried_out_here() {
    use Answer::*;
    let signed_rows: [(&str, &str, Answer); 12] = [
        ("stop", "stop", Published(&["stop_ack"])),
        ("compact", "compact", Published(&["compact_ack"])),
        (
            "set_harness_model",
            "set_harness_model",
            Published(&["harness_model_ack"]),
        ),
        (
            "approval_response",
            "approval_response",
            Published(&["approval_ack"]),
        ),
        ("launch", "launch", Published(&["launch_ack"])),
        ("resume", "resume", Published(&["resume_ack"])),
        ("forget", "forget", Published(&["forget_ack"])),
        (
            "forget_many",
            "forget_many",
            Published(&["forget_many_ack"]),
        ),
        (
            "cancel_native",
            "cancel_native",
            Published(&["cancel_native_ack"]),
        ),
        (
            "usage_limits",
            "usage_limits",
            DirectWithoutNonce("usage_limits"),
        ),
        (
            "launch_models",
            "launch_models",
            Direct(&["launch_models_answer"]),
        ),
        (
            "preview",
            "preview",
            Direct(&["preview_ready", "request_refused"]),
        ),
    ];
    for (kind, action, want) in signed_rows {
        let (frame, nonce) = signed(kind, action);
        assert_answered(kind, inbound(frame), want, &nonce);
    }

    let session_rows: [(&str, serde_json::Value, Answer); 6] = [
        (
            "chat",
            serde_json::json!({ "text": "hello", "nonce": "n-chat" }),
            Published(&["chat_ack"]),
        ),
        (
            "browse",
            serde_json::json!({ "path": "", "nonce": "n-browse" }),
            Published(&["listing"]),
        ),
        (
            "read",
            serde_json::json!({ "model_id": RESIDENT, "path": "", "nonce": "n-read" }),
            Direct(&["file_listing", "file_window"]),
        ),
        (
            "found_transcript",
            serde_json::json!({ "model_id": "found-1234", "nonce": "n-found_transcript" }),
            Direct(&["found_transcript"]),
        ),
        (
            "resolve_paths",
            serde_json::json!({
                "model_id": RESIDENT, "nonce": "n-resolve_paths", "candidates": ["notes.md"],
            }),
            Direct(&["resolve_paths_answer"]),
        ),
        (
            "finished_children",
            serde_json::json!({ "model_id": RESIDENT, "nonce": "n-finished_children" }),
            Direct(&["finished_children_answer"]),
        ),
    ];
    for (kind, body, want) in session_rows {
        let nonce = body["nonce"].as_str().unwrap().to_string();
        assert_answered(
            kind,
            inbound(frame(kind, Some(RESIDENT), body)),
            want,
            &nonce,
        );
    }

    // An app open reaches the control plane as its own message, not as an
    // `Inbound`, and is answered on the app's own two messages.
    let (frame, nonce) = signed("open_app", "open_app");
    assert_answered(
        "open_app",
        TunToCp::OpenApp {
            device_id: DEVICE.into(),
            conn: 7,
            frame,
            tunel_origin: "https://10.7.0.1:8443".into(),
        },
        Answer::App,
        &nonce,
    );
}

/// A writer into a buffer the test reads back, for a log subscriber scoped to
/// one call.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// A deploy, an enrolment, a root approval, a revoke or a dictation start that
/// reached the control plane is not carried out here. It is refused to the
/// device that sent it by the nonce inside its signed payload, and the
/// operator's log says it was not for this daemon.
///
/// The refusal runs on the reader, so a subscriber scoped to the delivering
/// thread sees its log line.
#[test]
fn a_kind_not_for_this_daemon_is_refused_by_its_nonce_and_logged() {
    for (kind, action) in [
        ("deploy_response", "deploy"),
        ("deploy_enroll", "deploy_enroll"),
        ("root_response", "root_response"),
        ("revoke_device", "revoke_device"),
        ("dictate_begin", "dictate_begin"),
    ] {
        let (cp, _scratch) = control_plane();
        let (frame, nonce) = signed(kind, action);
        let text = deliver_logged(&cp, inbound(frame));
        assert!(cp.wait_for_inbound_workers(), "{}", cp.state());

        let answers: Vec<_> = cp.sent().iter().filter_map(as_answer).collect();
        // The refusal and nothing else: no ack, no publish, no app answer.
        assert_eq!(
            answers,
            [(
                "direct",
                "request_refused".to_string(),
                Some(DEVICE.to_string()),
                Some(nonce.clone())
            )],
            "{kind} was answered with more than its refusal"
        );
        let refused: Vec<_> = cp
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Direct { device_id, frame } if frame.kind == "request_refused" => {
                    let body = frame.body.unwrap_or_default();
                    Some((
                        device_id,
                        body["command"].as_str().unwrap_or_default().to_string(),
                        body["nonce"].as_str().unwrap_or_default().to_string(),
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            refused,
            [(DEVICE.to_string(), kind.to_string(), nonce.clone())],
            "{kind}: the link carried {answers:?}"
        );
        assert!(
            text.contains(kind) && text.contains("not for this daemon"),
            "{kind}: the log did not say it was not for this daemon: {text:?}"
        );
    }
}
