//! Removal irreversibly deletes the trace, so test refusal paths as well as completed
//! deletion. Use daemon test handles and launcher doubles to exercise both direct calls and
//! signed dispatch.

#[path = "support/group.rs"]
mod owned_group;
#[path = "support/rebind.rs"]
mod rebind;

use owned_group::Group;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tunel_cp::daemon::{session_in_use, HolderRule};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::deliver_and_settle;

const FAKE_CLAUDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");

/// Wait for exec and holder detection so refusal tests cannot pass without an actual matching
/// process.
#[track_caller]
fn held_in_proc(session_id: &str, bin: &str) {
    proto::testing::wait("the stand-in to show as holding the session", || {
        Ok(session_in_use(session_id, Path::new(bin), HolderRule::IdNamed).then_some(()))
    })
}

/// Panic on launch or stop because forgetting an already-down resident must never start or
/// kill a process.
struct NeverLaunches;

impl ResidentLauncher for NeverLaunches {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!(
            "a forget must not launch anything (asked for {})",
            spec.unit
        );
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("a forget must not stop anything (asked for {unit})");
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

/// The helper retains the temporary registry and store directory for the test handle's lifetime.
fn cp_for_test() -> tunel_cp::testing::TestCp {
    let t = tunel_cp::testing::CpBuilder::new_temp_with(|b| b.launcher(Arc::new(NeverLaunches)));
    t.collect_link();
    t
}

/// The helper uses the store's filename mapping because channel slashes are percent-encoded rather than
/// path separators.
fn store_path(cp: &tunel_cp::testing::TestCp, channel: &str) -> PathBuf {
    TraceStore::open(&cp.cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// Seed records directly to isolate removal. Supply session ids explicitly so holder tests can
/// match their terminal fixtures.
fn register(dir: &Path, model_id: &str, state: ResidentState, session_id: Option<&str>) {
    register_as(
        dir,
        model_id,
        state,
        session_id,
        proto::harness::Harness::ClaudeCode,
        &PathBuf::from(format!("/nonexistent/{model_id}")),
    );
}

/// Codex holder cases need a real working directory. The wider scan checks both resume
/// syntax and cwd, which cannot match a nonexistent placeholder path.
fn register_as(
    dir: &Path,
    model_id: &str,
    state: ResidentState,
    session_id: Option<&str>,
    harness: proto::harness::Harness,
    work_dir: &Path,
) {
    let mut registry = Registry::load_or_create(&dir.join("registry.json")).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: work_dir.to_path_buf(),
            mandate_path: work_dir.join("agents/mandate.md"),
            session_id: session_id.map(str::to_string),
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
            harness,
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
        })
        .unwrap();
}

/// The boundary verifies the signature before forwarding this frame. Vary the signed payload
/// string separately from its outer kind.
fn control_frame(kind: &str, body: serde_json::Value) -> proto::frame::Frame {
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Check both deletions: a retained record points the phone at missing history, while a
/// retained trace has no registry entry through which to find it.
#[test]
fn forgetting_a_stopped_resident_removes_its_record_and_its_trace() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();
    let trace = store_path(&cp, "trace/m1");
    assert!(
        trace.exists(),
        "the trace to be forgotten was never written"
    );

    assert_eq!(cp.forget_resident("m1").unwrap(), "forgotten");
    assert!(
        !trace.exists(),
        "the trace outlived the record it belonged to"
    );
    assert!(cp.record("m1").is_none());
}

#[test]
fn production_forget_persists_the_ordered_retirement_tombstone() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = tunel_cp::testing::CpBuilder::new(dir.path())
        .launcher(Arc::new(NeverLaunches))
        .config();
    register(dir.path(), "retired", ResidentState::Stopped, None);
    let cp = tunel_cp::testing::CpBuilder::new(dir.path())
        .launcher(Arc::new(NeverLaunches))
        .bind();

    assert_eq!(
        tunel_cp::testing::forget_resident(&cp, "retired").unwrap(),
        "forgotten"
    );

    let retirement_path = tunel_cp::retirement::RetirementStore::path_under_store(&cfg.store_dir);
    let retirement: serde_json::Value =
        serde_json::from_slice(&std::fs::read(retirement_path).unwrap()).unwrap();
    assert_eq!(retirement["retirements"][0]["model_id"], "retired");
    assert_eq!(retirement["retirements"][0]["phase"], "Forgotten");
    assert!(cp.record("retired").is_none());
    assert!(!store_path_for_config(&cfg, "trace/retired").exists());
}

#[test]
fn startup_finishes_retirement_after_trace_unlink_before_phase_write() {
    let dir = tempfile::tempdir().unwrap();
    let builder = tunel_cp::testing::CpBuilder::new(dir.path()).launcher(Arc::new(NeverLaunches));
    let cfg = builder.config();
    register(dir.path(), "retired", ResidentState::Stopped, None);
    let cp = builder.bind();
    tunel_cp::testing::record_trace(&cp, "retired", serde_json::json!({"type":"assistant"}))
        .unwrap();
    tunel_cp::testing::inject_coordinator_fault(
        &cp,
        tunel_cp::testing::CoordinatorFault::AfterRetirementTraceDeletion,
    );

    let failed = tunel_cp::testing::forget_resident(&cp, "retired");
    assert!(
        failed.is_err(),
        "fault should stop between unlink and phase write"
    );
    assert!(!store_path_for_config(&cfg, "trace/retired").exists());
    assert!(cp.record("retired").is_some());
    drop(cp);

    let reopened = rebind::wait(|| rebind::probe(&cfg, builder.try_bind()));
    assert!(tunel_cp::testing::resident_record(&reopened, "retired")
        .unwrap()
        .is_none());
    assert!(!store_path_for_config(&cfg, "trace/retired").exists());
    let retirement: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tunel_cp::retirement::RetirementStore::path_under_store(
            &cfg.store_dir,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(retirement["retirements"][0]["phase"], "Forgotten");
}

fn store_path_for_config(cfg: &tunel_cp::daemon::CpConfig, channel: &str) -> PathBuf {
    TraceStore::open(&cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// A live resident can still append, so removing its record and trace would lose control and
/// durable history.
#[test]
fn forgetting_a_running_resident_is_refused_and_changes_nothing() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Running, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();

    assert_eq!(cp.forget_resident("m1").unwrap(), "running");
    assert!(
        store_path(&cp, "trace/m1").exists(),
        "a running resident's trace was deleted"
    );
    assert!(
        cp.record("m1").is_some(),
        "a running resident's record was removed"
    );
}

/// A starting resident can be writing its first records when removal arrives. Refuse before
/// deleting its history.
#[test]
fn forgetting_a_resident_that_is_still_starting_is_refused() {
    let cp = cp_for_test();
    register(
        cp.dir.path(),
        "m1",
        ResidentState::Starting,
        Some("sess-m1"),
    );

    assert_eq!(cp.forget_resident("m1").unwrap(), "starting");
    assert!(cp.record("m1").is_some());
}

/// Remove both trace and record when a handed-off session has no detected terminal holder.
#[test]
fn a_handed_off_session_with_no_terminal_is_removed() {
    let cp = cp_for_test();
    register(
        cp.dir.path(),
        "m1",
        ResidentState::HandedOff,
        Some("sess-forget-handoff-1"),
    );
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();

    assert_eq!(cp.forget_resident("m1").unwrap(), "forgotten");
    assert!(cp.record("m1").is_none());
    assert!(
        !store_path(&cp, "trace/m1").exists(),
        "the trace outlived the record it belonged to"
    );
}

/// Without a session id there is no transcript holder to scan. Unlike resume, removal does not
/// require that id for the operation itself.
#[test]
fn a_handed_off_session_with_no_session_id_is_removed() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::HandedOff, None);

    assert_eq!(cp.forget_resident("m1").unwrap(), "forgotten");
    assert!(cp.record("m1").is_none());
}

/// Refuse irreversible removal of a terminal-held session as `in-use`, distinct from the
/// managed resident state `running`.
#[test]
fn a_handed_off_session_with_a_live_terminal_is_refused_as_in_use() {
    let cp = cp_for_test();
    let session_id = "sess-forget-handoff-open-2";
    register(
        cp.dir.path(),
        "m1",
        ResidentState::HandedOff,
        Some(session_id),
    );

    let terminal = Group::spawn(
        std::process::Command::new(FAKE_CLAUDE)
            .arg("--resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.forget_resident("m1").unwrap();

    drop(terminal);
    assert_eq!(result, "in-use");
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}

/// The daemon uses distinct refusal words for `Running`, `Starting`, `HandingOff` and `Unreachable` so the
/// answer matches the row state.
#[test]
fn every_refused_state_answers_with_its_own_word() {
    let cp = cp_for_test();
    register(
        cp.dir.path(),
        "m-run",
        ResidentState::Running,
        Some("sess-forget-run"),
    );
    register(
        cp.dir.path(),
        "m-start",
        ResidentState::Starting,
        Some("sess-forget-start"),
    );
    register(
        cp.dir.path(),
        "m-hand",
        ResidentState::HandingOff,
        Some("sess-forget-hand"),
    );
    register(
        cp.dir.path(),
        "m-unre",
        ResidentState::Unreachable,
        Some("sess-forget-unre"),
    );

    assert_eq!(cp.forget_resident("m-run").unwrap(), "running");
    assert_eq!(cp.forget_resident("m-start").unwrap(), "starting");
    assert_eq!(cp.forget_resident("m-hand").unwrap(), "handing-off");
    assert_eq!(cp.forget_resident("m-unre").unwrap(), "unreachable");
}

/// Even a stopped registry record can have a live terminal holder the control plane did not
/// observe.
#[test]
fn a_stopped_session_with_a_live_terminal_is_refused() {
    let cp = cp_for_test();
    let session_id = "sess-forget-stopped-open-3";
    register(
        cp.dir.path(),
        "m1",
        ResidentState::Stopped,
        Some(session_id),
    );

    let terminal = Group::spawn(
        std::process::Command::new(FAKE_CLAUDE)
            .arg("--resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.forget_resident("m1").unwrap();

    drop(terminal);
    assert_eq!(result, "in-use");
}

#[test]
fn forgetting_what_is_not_there_says_so() {
    let cp = cp_for_test();
    assert_eq!(cp.forget_resident("nobody").unwrap(), "not-found");
}

/// Removal requires no attached shim independently of registry state. A stale `Stopped` record must not
/// permit deletion while a process can still append. Otherwise the next trace could recreate a
/// channel mid-sequence after removal also made Stop return not-found. Current exit handling
/// rejects stale epochs, but removal retains this independent check.
#[test]
fn forgetting_a_resident_whose_shim_is_still_connected_is_refused() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();
    // Keep the shim connected for the whole test so this exercises attachment rather than a
    // closed connection.
    let _shim = cp.connect_shim("m1");

    // Return `attached` rather than `running` because the persisted row is stopped. The
    // phone must explain the remaining connection without contradicting its state label
    // or directing the user to stop a resident already stopped through that control.
    assert_eq!(cp.forget_resident("m1").unwrap(), "attached");
    assert!(
        store_path(&cp, "trace/m1").exists(),
        "the trace of a resident that is still connected was deleted"
    );
    assert!(
        cp.record("m1").is_some(),
        "a resident that is still connected was removed from the registry"
    );
}

/// Delete the trace before the registry record. Deny store directory writes to isolate trace
/// unlink failure: a retained registry entry lets the whole removal be retried, while deleting
/// it first would leave unaddressable history.
#[test]
fn a_trace_that_cannot_be_deleted_leaves_the_record_where_it_is() {
    // Skip uid 0 because its privilege bypasses these permission-based failure injections.
    if unsafe { libc::getuid() } == 0 {
        eprintln!("skipped: file permissions do not constrain root");
        return;
    }
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();

    let store = cp.dir.path().join("store");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500)).unwrap();
    let outcome = cp.forget_resident("m1");
    // Restore permissions before asserting so unwinding can still clean the temporary
    // directory.
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        outcome.is_err(),
        "a trace that could not be deleted was reported as forgotten"
    );
    assert!(
        cp.record("m1").is_some(),
        "the record was removed before the trace it belongs to"
    );
    assert!(store_path(&cp, "trace/m1").exists());
}

/// Echo the signed request nonce in `forget_ack` so the phone can correlate completion with
/// its request.
#[test]
fn a_signed_forget_frame_removes_the_resident_and_is_acked() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();
    let keys = proto::identity::Keys::generate();

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "forget",
            proto::identity::signed_body(
                &keys,
                &serde_json::json!({"action":"forget","model_id":"m1","nonce":"n-forget-1",
                    "issued_at": proto::frame::now_ms()}),
            ),
        ),
    );

    assert_eq!(
        cp.bodies("forget_ack"),
        vec![serde_json::json!({
            "model_id": "m1",
            "nonce": "n-forget-1",
            "result": "forgotten",
        })]
    );
    assert!(cp.record("m1").is_none());
    assert!(!store_path(&cp, "trace/m1").exists());
}

/// A refusal also needs an acknowledgement so the phone does not confuse it with an
/// unreachable server.
#[test]
fn a_signed_forget_of_a_running_resident_is_acked_as_refused() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Running, Some("sess-m1"));
    let keys = proto::identity::Keys::generate();

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "forget",
            proto::identity::signed_body(
                &keys,
                &serde_json::json!({"action":"forget","model_id":"m1","nonce":"n-forget-2",
                    "issued_at": proto::frame::now_ms()}),
            ),
        ),
    );

    assert_eq!(
        cp.bodies("forget_ack"),
        vec![serde_json::json!({
            "model_id": "m1",
            "nonce": "n-forget-2",
            "result": "running",
        })]
    );
    assert!(cp.record("m1").is_some());
}

/// The daemon rejects mismatches between outer frame kind and signed action. Seed a genuinely removable
/// stopped resident so removing the check would cause deletion. Wait for the worker to finish
/// before asserting, or an unread request could pass.
#[test]
fn a_payload_signed_for_another_action_is_not_carried_out_as_a_forget() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();
    let keys = proto::identity::Keys::generate();

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "forget",
            proto::identity::signed_body(
                &keys,
                &serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1",
                    "issued_at": proto::frame::now_ms()}),
            ),
        ),
    );

    assert!(
        cp.record("m1").is_some(),
        "a payload signed for a stop was carried out as a forget"
    );
    assert!(
        store_path(&cp, "trace/m1").exists(),
        "a payload signed for a stop deleted a trace"
    );
    // Do not emit `forget_ack` for a payload whose signed action is stop. Refusal belongs to
    // action validation, not a forget result.
    assert_eq!(
        cp.bodies("forget_ack"),
        Vec::<serde_json::Value>::new(),
        "a payload signed for another action was answered as a forget"
    );
}

// An untargeted Codex resume or --last contains no thread id in argv. Removal therefore also
// checks cwd and resume syntax, returning `maybe-in-use` without claiming an exact session
// match. Exclude app-server, and retain `in-use` when argv names the precise session.

/// The helper includes this process id in UUID-shaped thread ids so another test's process cannot satisfy
/// the whole-proc scan.
fn codex_thread_id(tag: &str) -> String {
    format!("01a030e8-{tag}-7932-93a2-{:012x}", std::process::id())
}

/// Run a script named after the Codex subcommand under sh, with arg0 set to codex and the
/// selected cwd. This retains the exact argv grammar without starting Codex.
fn spawn_codex(dir: &Path, verb: &str, args: &[&str]) -> Group {
    use std::os::unix::process::CommandExt as _;
    std::fs::write(dir.join(verb), "sleep 30\n").expect("write the stand-in subcommand");
    let child = Group::spawn(
        std::process::Command::new("sh")
            .arg0("codex")
            .arg(verb)
            .args(args)
            .current_dir(dir),
    );
    // Wait for the expected subcommand argv after exec, rather than scanning the pre-exec test
    // process.
    let cmdline = format!("/proc/{}/cmdline", child.id());
    let shown: String = std::iter::once(&verb)
        .chain(args)
        .map(|a| format!("\0{a}"))
        .collect();
    proto::testing::wait("the stand-in's exec to show in /proc", || {
        let raw = std::fs::read_to_string(&cmdline).map_err(|e| e.to_string())?;
        Ok(raw.ends_with(&format!("{shown}\0")).then_some(()))
    });
    child
}

/// Create a real cwd for the process holder fixture.
fn work_dir(cp: &tunel_cp::testing::TestCp, name: &str) -> PathBuf {
    let path = cp.dir.path().join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// An untargeted resume in this directory proves possible use, not that this thread is open.
/// Block irreversible removal as `maybe-in-use` rather than claiming exact `in-use` evidence.
#[test]
fn a_codex_session_with_an_untargeted_resume_in_its_directory_is_refused_as_maybe_in_use() {
    let cp = cp_for_test();
    let dir = work_dir(&cp, "codex-untargeted");
    let session_id = codex_thread_id("0f10");
    register_as(
        cp.dir.path(),
        "m1",
        ResidentState::HandedOff,
        Some(&session_id),
        proto::harness::Harness::Codex,
        &dir,
    );
    let keyboard = spawn_codex(&dir, "resume", &["--last"]);

    let result = cp.forget_resident("m1").unwrap();

    drop(keyboard);
    assert_eq!(
        result, "maybe-in-use",
        "a forget deleted a Codex trace while a keyboard was resumed onto that worktree"
    );
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}

/// Exclude `codex app-server` from the untargeted keyboard-holder rule. It runs in the
/// resident directory too and does not establish an interactive resume there.
#[test]
fn a_codex_app_server_in_the_directory_does_not_block_a_forget() {
    let cp = cp_for_test();
    let dir = work_dir(&cp, "codex-app-server");
    let session_id = codex_thread_id("0f20");
    register_as(
        cp.dir.path(),
        "m1",
        ResidentState::HandedOff,
        Some(&session_id),
        proto::harness::Harness::Codex,
        &dir,
    );
    let resident = spawn_codex(&dir, "app-server", &[]);

    let result = cp.forget_resident("m1").unwrap();

    drop(resident);
    assert_eq!(
        result, "forgotten",
        "the tunnel's own resident was read as a second writer on the transcript it wrote"
    );
    assert!(cp.record("m1").is_none(), "the record survived the forget");
}

/// An explicit thread id in resume argv establishes the stronger `in-use` result rather than
/// the cwd-only `maybe-in-use` result.
#[test]
fn a_codex_session_named_in_a_terminals_argv_is_refused_as_in_use() {
    let cp = cp_for_test();
    let dir = work_dir(&cp, "codex-id-named");
    let session_id = codex_thread_id("0f30");
    register_as(
        cp.dir.path(),
        "m1",
        ResidentState::HandedOff,
        Some(&session_id),
        proto::harness::Harness::Codex,
        &dir,
    );
    let keyboard = spawn_codex(&dir, "resume", &[&session_id]);

    let result = cp.forget_resident("m1").unwrap();

    drop(keyboard);
    assert_eq!(
        result, "in-use",
        "a terminal holding this very thread was reported under the hedged word"
    );
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}
