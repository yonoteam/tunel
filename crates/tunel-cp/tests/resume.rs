//! Test resume and signed-frame dispatch with launcher doubles in place of
//! systemd. One-shot fixtures open the registry and trace store without sockets.

#[path = "support/group.rs"]
mod owned_group;
use owned_group::Group;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tunel_cp::daemon::{session_in_use, Cp, HolderRule};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::lifecycle::MarkKind;
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{self, deliver_and_settle, CpBuilder, TestCp};

const FAKE_CLAUDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");

/// Wait for the stand-in's exec before testing holder refusal, so the scan
/// can match the harness binary and complete session-id argument.
#[track_caller]
fn held_in_proc(session_id: &str, bin: &str) {
    proto::testing::wait("the stand-in to show as holding the session", || {
        Ok(session_in_use(session_id, Path::new(bin), HolderRule::IdNamed).then_some(()))
    })
}

/// The launcher records launch requests at the launcher boundary without
/// starting processes or adding inspection methods to production `Cp`.
struct RecordingLauncher {
    last: Mutex<Option<LaunchSpec>>,
}

impl RecordingLauncher {
    fn last_launch_spec(&self) -> Option<LaunchSpec> {
        self.last.lock().expect("recording launcher").clone()
    }
}

impl ResidentLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        *self.last.lock().expect("recording launcher") = Some(spec.clone());
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// Simulate launch errors such as an occupied unit name, exhausted resources
/// or systemd refusal. Fix liveness per instance to exercise each failure outcome.
struct FailingLauncher {
    liveness: Liveness,
}

impl ResidentLauncher for FailingLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        anyhow::bail!("this double never launches anything")
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        self.liveness.clone()
    }
}

/// The helper keeps a concrete launcher handle for inspection because `Cp`
/// stores it behind `Arc<dyn ResidentLauncher>`.
fn harness() -> (TestCp, Arc<RecordingLauncher>) {
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| b.launcher(launcher.clone()));
    (cp, launcher)
}

/// The helper uses one-shot `Cp::open` to inspect registry changes on launch
/// failure without the recording launcher or socket fixture.
fn harness_with_failing_launcher(liveness: Liveness) -> (Arc<Cp>, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path()).launcher(Arc::new(FailingLauncher { liveness }));
    let registry_path = builder.config().registry_path;
    (builder.open(), registry_path, tmp)
}

/// Bypass launch to test resume of existing records. The holder scan matches
/// the harness binary at `argv[0]` and the complete session-id argument, so
/// unrelated tooling mentioning an id cannot hold that session.
fn register(cp: &TestCp, model_id: &str, state: ResidentState, session_id: Option<&str>) {
    register_at(&cp.cfg.registry_path, model_id, state, session_id);
}

/// The helper accepts a registry path for failure tests that use a bare `Cp`.
fn register_at(
    registry_path: &Path,
    model_id: &str,
    state: ResidentState,
    session_id: Option<&str>,
) {
    tunel_cp::testing::register_resident_with(registry_path, model_id, state, |record| {
        record.mandate_path = record.dir.join("agents/mandate.md");
        record.session_id = session_id.map(String::from);
        record.last_trace_ts = 0;
        record.created_at = 0;
        record.state_since = 0;
    });
}

fn register_stopped(cp: &TestCp, model_id: &str, session_id: Option<&str>) {
    register(cp, model_id, ResidentState::Stopped, session_id);
}

/// Tests use explicit harness selection only when their behavior depends on it.
fn register_with_harness(
    cp: &TestCp,
    model_id: &str,
    state: ResidentState,
    session_id: Option<&str>,
    harness: proto::harness::Harness,
) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    let mut rec = ResidentRecord {
        model_id: model_id.to_string(),
        unit: unit_for(model_id),
        dir: PathBuf::from(format!("/nonexistent/{model_id}")),
        mandate_path: PathBuf::from(format!("/nonexistent/{model_id}/agents/mandate.md")),
        session_id: session_id.map(String::from),
        state,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 0,
        state_since: 0,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: proto::harness::Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: String::new(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    };
    rec.harness = harness;
    registry.insert(rec).unwrap();
}

fn register_running(cp: &TestCp, model_id: &str, session_id: Option<&str>) {
    register(cp, model_id, ResidentState::Running, session_id);
}

fn register_handed_off(cp: &TestCp, model_id: &str, session_id: Option<&str>) {
    register(cp, model_id, ResidentState::HandedOff, session_id);
}

/// Resume the existing session to retain its conversation context.
#[test]
fn resuming_a_stopped_resident_relaunches_it_on_its_own_session() {
    let (cp, launcher) = harness();
    register_stopped(&cp, "proj-aaaa", Some("sess-relaunch-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.resume.as_deref(), Some("sess-relaunch-1"));
    assert_eq!(spec.prompt, None);
}

/// The stopped-session composer sends its first message with the relaunch.
#[test]
fn a_resume_carries_the_first_message_as_the_prompt() {
    let (cp, launcher) = harness();
    register_stopped(&cp, "proj-aaaa", Some("sess-prompt-1"));

    cp.resume_resident("proj-aaaa", Some("carry on".into()))
        .unwrap();

    let spec = launcher.last_launch_spec().unwrap();
    assert_eq!(spec.prompt.as_deref(), Some("carry on"));
    assert_eq!(spec.resume.as_deref(), Some("sess-prompt-1"));
}

/// Without a session id, launching would start a new unattended conversation
/// while falsely reporting that existing work had resumed.
#[test]
fn a_resident_that_never_reported_a_session_is_not_resumed() {
    let (cp, launcher) = harness();
    register_stopped(&cp, "proj-aaaa", None);

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "no-session");
    assert!(
        launcher.last_launch_spec().is_none(),
        "nothing should have been launched"
    );
}

/// Resuming something already running would put two writers on one transcript.
#[test]
fn a_running_resident_is_not_resumed_again() {
    let (cp, launcher) = harness();
    register_running(&cp, "proj-aaaa", Some("sess-running-1"));

    assert_eq!(
        cp.resume_resident("proj-aaaa", None).unwrap(),
        "already-running"
    );
    assert!(launcher.last_launch_spec().is_none());
}

#[test]
fn resuming_an_unknown_model_is_not_found() {
    let (cp, _launcher) = harness();
    assert_eq!(cp.resume_resident("nope-0000", None).unwrap(), "not-found");
}

/// Once its terminal closes, a handed-off session has no transcript writer
/// and must be available for pick-up from the phone.
#[test]
fn a_handed_off_resident_whose_terminal_has_closed_is_picked_up() {
    let (cp, launcher) = harness();
    register_handed_off(&cp, "proj-aaaa", Some("sess-handoff-closed-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.resume.as_deref(), Some("sess-handoff-closed-1"));
}

// The daemon alone appends trace marks. Resume queues a mark atomically
// with the state through `Registry::apply`. One-shot `Cp::open` has no
// adapter listener and does not drain marks. Delivery tests in `tests/alerts.rs`
// use a daemon plus a separate one-shot handle to exercise that division.

/// Queue `MarkKind::PickedUp` even in the one-shot process, for the daemon
/// to append. The `Launched` transition from `HandedOff` distinguishes pick-up
/// from ordinary resume before a harness message replaces that source state.
#[test]
fn a_pick_up_leaves_its_mark_owed_on_the_record_for_the_daemon_to_write() {
    let (cp, _launcher) = harness();
    register_handed_off(&cp, "proj-aaaa", Some("sess-owed-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    let rec = registry.get("proj-aaaa").unwrap();
    assert_eq!(
        rec.marks_owed
            .iter()
            .map(|owed| owed.mark)
            .collect::<Vec<_>>(),
        vec![MarkKind::PickedUp],
        "the pick-up left the trace nothing to say about itself"
    );
    assert_eq!(
        rec.marks_owed[0].state_since, rec.state_since,
        "the mark is stamped with something other than the boundary's own time"
    );
}

/// A launch from `Stopped` queues `MarkKind::Resumed`, distinguishing it
/// from pick-up after a terminal handoff.
#[test]
fn a_resume_from_a_plain_stop_owes_the_trace_a_resume_and_not_a_pick_up() {
    let (cp, _launcher) = harness();
    register_stopped(&cp, "proj-aaaa", Some("sess-owed-2"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    assert_eq!(
        registry
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .iter()
            .map(|owed| owed.mark)
            .collect::<Vec<_>>(),
        vec![MarkKind::Resumed],
    );
}

/// A terminal still holding the session would create a second transcript
/// writer. Refuse as `in-use` until it closes, as for an already stopped session.
#[test]
fn a_handed_off_resident_whose_terminal_is_open_is_refused_as_in_use() {
    let (cp, launcher) = harness();
    let session_id = "sess-handoff-open-2";
    register_handed_off(&cp, "proj-aaaa", Some(session_id));

    let terminal = Group::spawn(
        std::process::Command::new(FAKE_CLAUDE)
            .arg("--resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.resume_resident("proj-aaaa", None).unwrap();

    drop(terminal);
    assert_eq!(result, "in-use");
    assert!(launcher.last_launch_spec().is_none());
}

/// An unconfirmed handoff kill may leave the resident alive. Refuse with
/// `handing-off` until that operation settles.
#[test]
fn a_handoff_still_in_flight_is_refused_under_its_own_word() {
    let (cp, launcher) = harness();
    register(
        &cp,
        "proj-aaaa",
        ResidentState::HandingOff,
        Some("sess-inflight-3"),
    );

    assert_eq!(
        cp.resume_resident("proj-aaaa", None).unwrap(),
        "handing-off"
    );
    assert!(launcher.last_launch_spec().is_none());
}

/// Unconfirmed death makes resume unsafe because it could add a transcript
/// writer. Return `unreachable`, distinguishing refusal from a failed attempt.
#[test]
fn an_unreachable_resident_is_not_picked_up() {
    let (cp, launcher) = harness();
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Unreachable,
        Some("sess-unreachable-4"),
    );

    assert_eq!(
        cp.resume_resident("proj-aaaa", None).unwrap(),
        "unreachable"
    );
    assert!(launcher.last_launch_spec().is_none());
}

/// The error gives the desk caller the required action and retains the
/// second-writer explanation in the error chain.
#[test]
fn a_desk_pick_up_of_an_unreachable_resident_says_stop_it_first() {
    let (cp, launcher) = harness();
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Unreachable,
        Some("sess-unreachable-desk"),
    );

    let err = cp.resume("proj-aaaa").unwrap_err();
    assert_eq!(err.to_string(), "Stop it first, then pick it up.");
    assert!(format!("{err:#}").contains("second writer"), "{err:#}");
    assert!(launcher.last_launch_spec().is_none());
}

#[test]
fn a_starting_resident_is_refused_separately_from_a_running_one() {
    let (cp, _launcher) = harness();
    register(
        &cp,
        "proj-aaaa",
        ResidentState::Starting,
        Some("sess-starting-5"),
    );
    register(
        &cp,
        "proj-bbbb",
        ResidentState::Running,
        Some("sess-running-5"),
    );

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "starting");
    assert_eq!(
        cp.resume_resident("proj-bbbb", None).unwrap(),
        "already-running"
    );
}

/// A launch error does not establish death: an old unit occupying the name
/// may cause it. Only confirmed absence permits `Stopped`, retry or forget.
#[test]
fn a_launch_failure_the_launcher_confirms_gone_settles_stopped() {
    let (cp, registry_path, _tmp) = harness_with_failing_launcher(Liveness::Gone);
    register_at(
        &registry_path,
        "proj-aaaa",
        ResidentState::Stopped,
        Some("sess-launchfail-gone-1"),
    );

    assert_eq!(
        testing::resume_resident(&cp, "proj-aaaa", None).unwrap(),
        "failed"
    );
    assert_eq!(
        cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

/// An unreadable unit is `Unreachable`, which blocks retry and forget
/// because death is unconfirmed. Stop remains available to establish absence.
#[test]
fn a_launch_failure_the_launcher_cannot_read_settles_unreachable() {
    let (cp, registry_path, _tmp) =
        harness_with_failing_launcher(Liveness::Unknown("systemctl said nothing".into()));
    register_at(
        &registry_path,
        "proj-aaaa",
        ResidentState::Stopped,
        Some("sess-launchfail-unknown-2"),
    );

    assert_eq!(
        testing::resume_resident(&cp, "proj-aaaa", None).unwrap(),
        "failed"
    );
    assert_eq!(
        cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Unreachable
    );
}

/// A launch error can coexist with a live unit occupying the name. Leave
/// that silent unit `Starting` for reconciliation rather than declaring it stopped.
#[test]
fn a_launch_failure_the_launcher_still_sees_it_alive_stays_starting() {
    let (cp, registry_path, _tmp) = harness_with_failing_launcher(Liveness::Alive);
    register_at(
        &registry_path,
        "proj-aaaa",
        ResidentState::Stopped,
        Some("sess-launchfail-alive-3"),
    );

    assert_eq!(
        testing::resume_resident(&cp, "proj-aaaa", None).unwrap(),
        "failed"
    );
    assert_eq!(
        cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Starting
    );
}

/// Both `HandedOff` and `Stopped` must check for a live transcript writer.
/// The handed-off holder test covers the first, and this test covers the second.
#[test]
fn a_resident_whose_session_still_has_a_live_process_is_not_resumed() {
    let (cp, launcher) = harness();
    let session_id = "resume-in-use-test-session-3f2a";
    register_stopped(&cp, "proj-aaaa", Some(session_id));

    // The stand-in matches a terminal left open with the harness binary
    // and session id as a complete argument, as required by the `/proc` scan.
    let holder = Group::spawn(
        std::process::Command::new(FAKE_CLAUDE)
            .arg("--resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    held_in_proc(session_id, FAKE_CLAUDE);

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "in-use");
    assert!(launcher.last_launch_spec().is_none());

    drop(holder);
}

/// Reset `state_since` when resuming an old stopped record. Otherwise the
/// next sweep could treat its new `Starting` state as overdue before the shim
/// reconnects. The fixture uses zero to ensure that an omitted stamp is detected.
#[test]
fn a_resumed_resident_survives_reconciliation_before_its_shim_reconnects() {
    let (cp, _launcher) = harness();
    register_stopped(&cp, "proj-aaaa", Some("sess-sweep-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");
    cp.reconcile_once();

    assert_eq!(
        cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Starting,
        "a resident just resumed was written off as never having arrived"
    );
}

/// The boundary has verified the signature over the payload string, not
/// the outer frame. Add `issued_at` only when absent so freshness refusal
/// does not conceal the field validation under test.
fn resume_frame(payload: serde_json::Value) -> proto::frame::Frame {
    let mut payload = payload;
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("issued_at")
            .or_insert_with(|| proto::frame::now_ms().into());
    }
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "resume".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "payload": payload.to_string(), "sig": "unchecked-here" })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The unsigned frame kind cannot authorize an action different from the
/// signed payload's action. Name a genuinely resumable resident so deleting
/// the action check would launch it, rather than failing for an unrelated id.
/// Wait for the inbound worker before checking acknowledgements and launcher
/// calls: an immediate registry read could pass before the worker runs.
/// An earlier version of this test named no `model_id`, under which a deleted
/// check still routed to `resume_resident("")` and came back `not-found`, so the
/// launcher assertion held regardless of whether the action was ever checked.
/// With the wait removed, or with the inner check it verifies deleted, both
/// assertions below fail, which is how this was confirmed to be a real test
/// rather than one that cannot fail.
#[test]
fn a_body_signed_for_a_launch_is_refused_as_a_resume() {
    let (cp, launcher) = harness();
    let link = cp.collect_link();
    register_stopped(&cp, "proj-aaaa", Some("sess-crossaction-1"));

    deliver_and_settle(
        &cp.cp,
        "d1",
        resume_frame(serde_json::json!({
            "action": "launch",
            "path": "/wherever",
            "create": false,
            "model_id": "proj-aaaa",
            "nonce": "n1",
        })),
    );

    // A cross-action payload receives no `resume_ack` because it is not an
    // authorized resume request.
    assert_eq!(
        link.bodies("resume_ack"),
        Vec::<serde_json::Value>::new(),
        "a payload signed for another action was carried out as a resume"
    );
    assert!(
        launcher.last_launch_spec().is_none(),
        "a payload signed for another action was carried out as a resume"
    );
}

/// Handoff prints the terminal command after stopping the unit. Sending a
/// Codex thread id to Claude would strand the operator at the wrong harness.
/// The Codex CLI help measured on 27 August 2026 accepts a UUID session id
/// for `codex resume`. This test checks the emitted command, not CLI execution.
#[test]
fn a_codex_handoff_names_the_command_that_actually_opens_that_thread() {
    let (cp, _launcher) = harness();
    register_with_harness(
        &cp,
        "proj-codex",
        ResidentState::Running,
        Some("0199-thread-uuid"),
        proto::harness::Harness::Codex,
    );

    assert_eq!(
        cp.handoff("proj-codex").expect("handoff"),
        "codex resume 0199-thread-uuid"
    );
}

/// Check Claude too so choosing a per-harness command cannot replace
/// its `--resume` form with Codex's positional form.
#[test]
fn a_claude_handoff_is_unchanged() {
    let (cp, _launcher) = harness();
    register_running(&cp, "proj-claude", Some("sess-1"));

    assert_eq!(
        cp.handoff("proj-claude").expect("handoff"),
        "claude --resume sess-1"
    );
}

/// A handoff whose kill is unconfirmed must still name the record's harness
/// in its error. Otherwise a manual recovery command targets the wrong harness.
#[test]
fn a_codex_handoff_that_cannot_confirm_the_kill_still_names_codex() {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path()).launcher(Arc::new(FailingStopLauncher));
    let cfg = builder.config();
    let cp = builder.open();
    {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        let mut rec = ResidentRecord {
            model_id: "proj-codex".to_string(),
            unit: unit_for("proj-codex"),
            dir: PathBuf::from("/nonexistent/proj-codex"),
            mandate_path: PathBuf::from("/nonexistent/proj-codex/agents/mandate.md"),
            session_id: Some("0199-thread-uuid".to_string()),
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: 0,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        };
        rec.harness = proto::harness::Harness::Codex;
        registry.insert(rec).unwrap();
    }

    let err = cp
        .handoff("proj-codex")
        .expect_err("a stop that cannot be confirmed must refuse the handover");
    let shown = format!("{err:#}");
    assert!(
        shown.contains("codex resume 0199-thread-uuid"),
        "the refusal sent the operator to the wrong harness: {shown}"
    );
    assert!(
        !shown.contains("claude"),
        "the refusal named Claude for a Codex resident: {shown}"
    );
}

/// Choose the record's harness on pick-up. A launch of the configured default
/// could appear successful while running the wrong program with that session id.
#[test]
fn a_codex_resume_relaunches_the_codex_binary() {
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            .claude_bin("/nonexistent/claude")
            .codex_bin("/nonexistent/codex")
    });
    register_with_harness(
        &cp,
        "proj-codex",
        ResidentState::Stopped,
        Some("0199-thread-uuid"),
        proto::harness::Harness::Codex,
    );

    assert_eq!(cp.resume_resident("proj-codex", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.harness, proto::harness::Harness::Codex);
    assert_eq!(spec.harness_bin, "/nonexistent/codex");
}

/// Check both harnesses so always relaunching one binary cannot pass.
#[test]
fn a_claude_resume_still_relaunches_the_claude_binary() {
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            .claude_bin("/nonexistent/claude")
            .codex_bin("/nonexistent/codex")
    });
    register_stopped(&cp, "proj-claude", Some("sess-1"));

    assert_eq!(cp.resume_resident("proj-claude", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.harness, proto::harness::Harness::ClaudeCode);
    assert_eq!(spec.harness_bin, "/nonexistent/claude");
}

/// Inspect both the launch spec and the registry. Either can independently
/// default to Claude despite a signed Codex selection, breaking the current
/// launch or later handoffs and resumes.
#[test]
fn a_launch_signed_for_codex_starts_a_codex_resident() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            .browse_root(Some(root.clone()))
            .claude_bin("/nonexistent/claude")
            .codex_bin("/nonexistent/codex")
    });
    cp.collect_link();

    deliver_and_settle(
        &cp.cp,
        "d1",
        launch_frame(serde_json::json!({
            "action": "launch",
            "path": proj.to_str().unwrap(),
            "create": false,
            "harness": "codex",
            "nonce": "n-codex",
        })),
    );

    let spec = launcher
        .last_launch_spec()
        .expect("a launch signed for codex started nothing");
    assert_eq!(spec.harness, proto::harness::Harness::Codex);
    assert_eq!(spec.harness_bin, "/nonexistent/codex");
    let rec = Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .get(&spec.model_id)
        .expect("the launch registered a record")
        .clone();
    assert_eq!(
        rec.harness,
        proto::harness::Harness::Codex,
        "the record says Claude, so every later resume and handoff is wrong too"
    );
}

/// Payloads predating harness selection omit the field and require Claude
/// Code as the compatibility default.
#[test]
fn a_launch_naming_no_harness_starts_a_claude_resident() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            .browse_root(Some(root.clone()))
            .claude_bin("/nonexistent/claude")
            .codex_bin("/nonexistent/codex")
    });
    cp.collect_link();

    deliver_and_settle(
        &cp.cp,
        "d1",
        launch_frame(serde_json::json!({
            "action": "launch",
            "path": proj.to_str().unwrap(),
            "create": false,
            "nonce": "n-old-phone",
        })),
    );

    let spec = launcher
        .last_launch_spec()
        .expect("a launch from a phone that predates the field started nothing");
    assert_eq!(spec.harness, proto::harness::Harness::ClaudeCode);
    assert_eq!(spec.harness_bin, "/nonexistent/claude");
}

/// Signature verification belongs to `tunneld`. This fixture tests reading
/// the harness from the signed payload rather than the unsigned outer frame.
fn launch_frame(payload: serde_json::Value) -> proto::frame::Frame {
    proto::frame::Frame {
        kind: "launch".into(),
        ..resume_frame(payload)
    }
}

struct FailingStopLauncher;

impl ResidentLauncher for FailingStopLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Failed("this double confirms nothing".into()))
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// Select the record's harness binary for holder scans. Scanning for Claude
/// would miss a running Codex session. The scan still matches only ids present
/// as complete argv arguments. Picker and `--last` resumes omit the id and
/// therefore remain undetectable by this check.
#[test]
fn the_keyboard_holder_scan_reads_the_records_own_harness() {
    let fixture = FAKE_CLAUDE;
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            // Only the configured Codex binary matches the stand-in. Using
            // `claude_bin` would incorrectly report that the session is free.
            .claude_bin("/nonexistent/claude")
            .codex_bin(fixture)
    });
    let session_id = "codex-in-use-thread-9c41";
    register_with_harness(
        &cp,
        "proj-codex",
        ResidentState::Stopped,
        Some(session_id),
        proto::harness::Harness::Codex,
    );

    let holder = Group::spawn(
        std::process::Command::new(fixture)
            .arg("resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    held_in_proc(session_id, fixture);

    let result = cp.resume_resident("proj-codex", None).unwrap();

    drop(holder);
    assert_eq!(
        result, "in-use",
        "the scan looked for the wrong binary, so a held Codex thread read as free"
    );
    assert!(launcher.last_launch_spec().is_none());
}

struct NoSandboxLauncher;

impl ResidentLauncher for NoSandboxLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        Err(anyhow::Error::new(
            tunel_cp::sandbox_policy::SandboxUnavailable {
                detail: format!("{} was not started: no sandbox", spec.unit),
            },
        ))
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// The daemon reports `sandbox-unavailable` so the phone can explain desk
/// repair. It keeps the stopped record available for another pick-up after the
/// repair.
#[test]
fn a_pick_up_without_a_sandbox_is_answered_with_its_own_word() {
    let cp = CpBuilder::new_temp_with(|b| b.launcher(Arc::new(NoSandboxLauncher)));
    let link = cp.collect_link();
    register_stopped(&cp, "proj-aaaa", Some("sess-nosandbox-1"));

    deliver_and_settle(
        &cp.cp,
        "d1",
        resume_frame(serde_json::json!({
            "action": "resume",
            "model_id": "proj-aaaa",
            "nonce": "n-sbx",
        })),
    );

    assert_eq!(
        link.bodies("resume_ack"),
        vec![serde_json::json!({
            "model_id": "proj-aaaa",
            "nonce": "n-sbx",
            "result": "sandbox-unavailable",
        })]
    );
    assert_eq!(
        cp.registry_state("proj-aaaa").unwrap(),
        ResidentState::Stopped
    );
}

const SANDBOX_SENTENCE: &str =
    "The sandbox on the server is missing or out of date. Run the installer again at the desk.";

/// The launcher simulates sandbox loss and repair. Refused-unit probes consume
/// configured liveness answers, repeating the final one. Accepted launches
/// report alive.
struct SwitchedSandboxLauncher {
    refusing: std::sync::atomic::AtomicBool,
    refused_liveness: Mutex<std::collections::VecDeque<Liveness>>,
    launched: Mutex<Vec<String>>,
}

impl SwitchedSandboxLauncher {
    fn new(refused_liveness: Liveness) -> Arc<Self> {
        Self::answering(vec![refused_liveness])
    }
    fn answering(answers: Vec<Liveness>) -> Arc<Self> {
        Arc::new(Self {
            refusing: std::sync::atomic::AtomicBool::new(true),
            refused_liveness: Mutex::new(answers.into()),
            launched: Mutex::new(Vec::new()),
        })
    }
    fn give_back(&self) {
        self.refusing
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ResidentLauncher for SwitchedSandboxLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        if self.refusing.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(anyhow::Error::new(
                tunel_cp::sandbox_policy::SandboxUnavailable {
                    detail: format!("{} was not started: no sandbox", spec.unit),
                },
            ));
        }
        self.launched.lock().unwrap().push(spec.unit.clone());
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        if self.launched.lock().unwrap().iter().any(|u| u == unit) {
            Liveness::Alive
        } else {
            let mut answers = self.refused_liveness.lock().unwrap();
            if answers.len() > 1 {
                answers.pop_front().unwrap()
            } else {
                answers[0].clone()
            }
        }
    }
}

fn launching_harness(
    launcher: Arc<SwitchedSandboxLauncher>,
) -> (TestCp, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher)
            .browse_root(Some(root.clone()))
            .claude_bin("/nonexistent/claude")
    });
    (cp, proj, tmp)
}

fn launch_named(cp: &TestCp, proj: &Path, name: &str, nonce: &str) {
    deliver_and_settle(
        &cp.cp,
        "d1",
        launch_frame(serde_json::json!({
            "action": "launch",
            "path": proj.to_str().unwrap(),
            "create": false,
            "name": name,
            "nonce": nonce,
        })),
    );
}

fn names_in_registry(cp: &TestCp) -> Vec<String> {
    Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .list()
        .into_iter()
        .map(|r| r.name.clone())
        .collect()
}

/// Remove a sandbox-refused launch only after confirming the unit gone,
/// freeing its name for a later launch. Omitting removal was shown to retain
/// the row and reject the retry as a name conflict.
#[test]
fn a_refused_launch_frees_its_name_for_the_next_launch() {
    let launcher = SwitchedSandboxLauncher::new(Liveness::Gone);
    let (cp, proj, _tmp) = launching_harness(launcher.clone());
    let link = cp.collect_link();

    launch_named(&cp, &proj, "reporter", "n-refused");
    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(acks[0]["result"], "refused", "{acks:?}");
    assert_eq!(acks[0]["reason"], SANDBOX_SENTENCE, "{acks:?}");
    assert!(
        names_in_registry(&cp).is_empty(),
        "the refused launch left a row: {:?}",
        names_in_registry(&cp)
    );

    launcher.give_back();
    launch_named(&cp, &proj, "reporter", "n-again");
    let acks = link.bodies("launch_ack");
    assert_eq!(acks.len(), 2, "{acks:?}");
    assert_eq!(acks[1]["result"], "started", "{acks:?}");
    assert_eq!(names_in_registry(&cp), vec!["reporter".to_string()]);
}

/// The daemon retains the row as a stop target if the removal-time probe cannot
/// confirm absence, even when an earlier probe reported gone. The refusal must
/// still explain the launch failure.
///
/// Mutation: remove the row whatever the launcher answers. Run: the row is
/// gone.
#[test]
fn a_refused_launch_the_launcher_cannot_confirm_gone_keeps_its_row() {
    let launcher = SwitchedSandboxLauncher::answering(vec![
        Liveness::Gone,
        Liveness::Unknown("systemctl said nothing".into()),
    ]);
    let (cp, proj, _tmp) = launching_harness(launcher);
    let link = cp.collect_link();

    launch_named(&cp, &proj, "reporter", "n-unknown");
    let acks = link.bodies("launch_ack");
    assert_eq!(acks[0]["reason"], SANDBOX_SENTENCE, "{acks:?}");
    assert_eq!(names_in_registry(&cp), vec!["reporter".to_string()]);
}

/// Restore the pre-pick-up state, label and timestamp after a confirmed
/// failed launch. Preserve the pending held-period import and the pick-up mark,
/// then queue one stopped mark with the failure reason. Record a native owner's
/// `Failed` outcome in the same transaction. Test both source states and sandbox
/// and other start failures. Applying the startup-deadline event instead of
/// restoration was shown to change the handed-off state and label incorrectly.
/// Omitting `owe_native_owner_outcome` was shown to lose the child's pending outcome.
#[test]
fn a_refused_pick_up_keeps_the_sessions_state_label_and_history() {
    struct Case {
        state: ResidentState,
        reason: Option<&'static str>,
        first_mark: MarkKind,
        sandbox: bool,
        native_child: bool,
    }
    for case in [
        Case {
            state: ResidentState::Stopped,
            reason: None,
            first_mark: MarkKind::Resumed,
            sandbox: true,
            native_child: false,
        },
        Case {
            state: ResidentState::HandedOff,
            reason: Some("handed to a terminal"),
            first_mark: MarkKind::PickedUp,
            sandbox: true,
            native_child: false,
        },
        Case {
            state: ResidentState::Stopped,
            reason: None,
            first_mark: MarkKind::Resumed,
            sandbox: true,
            native_child: true,
        },
        Case {
            state: ResidentState::Stopped,
            reason: Some("Stopped from the phone"),
            first_mark: MarkKind::Resumed,
            sandbox: false,
            native_child: false,
        },
    ] {
        let label = format!(
            "{:?} sandbox={} native_child={}",
            case.state, case.sandbox, case.native_child
        );
        let launcher: Arc<dyn ResidentLauncher> = if case.sandbox {
            SwitchedSandboxLauncher::new(Liveness::Gone)
        } else {
            Arc::new(FailingLauncher {
                liveness: Liveness::Gone,
            })
        };
        let cp = CpBuilder::new_temp_with(|b| b.launcher(launcher));
        tunel_cp::testing::register_resident_with(
            &cp.cfg.registry_path,
            "proj-aaaa",
            case.state,
            |record| {
                record.session_id = Some("sess-refused-pickup-1".into());
                record.reason = case.reason.map(str::to_string);
                record.state_since = 1_234;
            },
        );
        let child_id = case.native_child.then(|| {
            let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
            registry
                .adopt_native(
                    tunel_cp::native::NativeKey {
                        execution_owner_id: "proj-aaaa".into(),
                        harness_session_id: "sess-refused-pickup-1".into(),
                        native_agent_id: "child-1".into(),
                    },
                    tunel_cp::registry::NativeObservation {
                        scope: proto::payload::NativeExecutionScope::OwnerUnit,
                        state: proto::payload::NativeState::Running,
                        capabilities: proto::payload::NativeCapabilities::default(),
                        display_name_hint: Some("child-1".into()),
                        reported_cwd: None,
                        new_activation: false,
                    },
                    |_| tunel_cp::registry::NativeAdmission::Allowed,
                )
                .unwrap()
                .0
        });
        let before = Registry::load_or_create(&cp.cfg.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .clone();

        assert_eq!(
            cp.resume_resident("proj-aaaa", None).unwrap(),
            if case.sandbox {
                "sandbox-unavailable"
            } else {
                "failed"
            },
            "{label}"
        );

        let registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
        let after = registry.get("proj-aaaa").unwrap().clone();
        assert_eq!(after.state, before.state, "{label}");
        assert_eq!(after.reason, before.reason, "{label}");
        assert_eq!(after.state_since, before.state_since, "{label}");
        assert_eq!(
            after.execution.authority, before.execution.authority,
            "{label}"
        );
        assert!(
            after.import_owed.is_some(),
            "{label}: the held period is no longer owed"
        );
        let because = if case.sandbox {
            SANDBOX_SENTENCE
        } else {
            "harness failed to start"
        };
        let owed: Vec<_> = after
            .marks_owed
            .iter()
            .map(|owed| (owed.mark, owed.reason.clone()))
            .collect();
        assert_eq!(
            owed,
            vec![
                (case.first_mark, None),
                (MarkKind::Stopped, Some(because.to_string())),
            ],
            "{label}"
        );
        if let Some(child_id) = child_id {
            let debt = registry
                .get(&child_id)
                .unwrap()
                .execution
                .owner_native_lifecycle_debt
                .clone()
                .unwrap_or_else(|| panic!("{label}: the native child was not told"));
            assert_eq!(debt.owner_id, "proj-aaaa", "{label}");
            assert_eq!(
                debt.outcome,
                tunel_cp::native::NativeOwnerLifecycleOutcome::Failed,
                "{label}"
            );
        }
    }
}
