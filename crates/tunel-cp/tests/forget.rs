//! `Cp::forget_resident` and the signed `forget` frame that reaches it.
//!
//! The one irreversible operation the phone can ask for: a trace is the only
//! account of what a model did, and nothing here can put one back. So the
//! tests below are as much about what a forget *refuses* to do as about what
//! it does.
//!
//! Harness shape follows `tests/resume.rs`: a launcher double standing in for
//! systemd, and `CpBuilder::open` (`Cp::open` underneath), which touches the
//! registry and the trace store but binds no socket.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tunel_cp::daemon::{session_in_use, HolderRule};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::deliver_and_settle;

const FAKE_CLAUDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");

/// Waits until the holder scan sees `bin` resumed onto `session_id` — the
/// stand-in has exec'd, so the refusal under test has something to find.
#[track_caller]
fn held_in_proc(session_id: &str, bin: &str) {
    proto::testing::wait("the stand-in to show as holding the session", || {
        Ok(session_in_use(session_id, Path::new(bin), HolderRule::IdNamed).then_some(()))
    })
}

/// A forget starts nothing and stops nothing — it removes a record and a file
/// belonging to a resident that is already down. Both verbs panic rather than
/// returning something plausible, so a forget that ever grew a call into the
/// launcher fails the whole suite loudly instead of quietly killing or
/// relaunching something on a path nobody expected it to.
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

/// The control plane under test, with the temporary directory holding its
/// registry and trace store kept alive as `cp.dir` — dropping it would delete
/// the store out from under the test.
fn cp_for_test() -> tunel_cp::testing::TestCp {
    let t = tunel_cp::testing::CpBuilder::new_temp_with(|b| b.launcher(Arc::new(NeverLaunches)));
    t.collect_link();
    t
}

/// The on-disk path a channel maps to under the store's own naming — not a
/// plain path join, since a channel like `trace/m1` is percent-encoded
/// rather than treated as a path separator. `store_dir` is a test *input*
/// (`cp.cfg.store_dir`); this reads it the same way `TraceStore` itself does.
fn store_path(cp: &tunel_cp::testing::TestCp, channel: &str) -> PathBuf {
    TraceStore::open(&cp.cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// Inserts a resident record directly, bypassing `start_resident` entirely:
/// these tests are about what `forget_resident` does with a record already on
/// disk, not about how one gets there. `session_id` is a parameter, not a
/// derived default, because a record with none can never be refused as
/// in-use — the in-use tests need one that matches the terminal they spawn.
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

/// The same insert, for a record whose harness and working directory are what
/// the test is about. The second-writer check `forget` runs reads both — a
/// Codex keyboard holder is recognised by its resume grammar and by running in
/// the resident's own directory — so a test about it cannot use the placeholder
/// path above, which no process can have as its `cwd`.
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

/// A `forget` frame as it reaches the control plane: `tunneld` has already
/// checked the signature over the envelope, and the payload it covers is the
/// JSON string these tests vary.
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

/// Both halves, in one test, because leaving either behind is its own defect:
/// a record with no trace is a session the phone can open onto nothing, and a
/// trace with no record is a file nothing will ever name again.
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

    let reopened = builder.bind();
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

/// The one rule this frame has. A running resident's trace is the record of
/// something still happening, and deleting it is not recoverable.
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

/// `Starting` is not yet running but is on its way to it, and the resident it
/// stands for may be writing its first records at the moment the forget lands.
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

/// A handed-off record with no live terminal on its session is exactly as
/// removable as any other down resident — its trace goes along with its
/// record, not just the record on its own.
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

/// A handed-off record with no session id at all has no transcript a terminal
/// could be holding, so there is nothing for the liveness check to examine —
/// unlike `resume`, which cannot act without a session id to resume, forget
/// only ever consulted one to look for a live holder.
#[test]
fn a_handed_off_session_with_no_session_id_is_removed() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::HandedOff, None);

    assert_eq!(cp.forget_resident("m1").unwrap(), "forgotten");
    assert!(cp.record("m1").is_none());
}

/// Removal is irreversible, so a session someone is actively working in is
/// refused — and under the word for that fact, not the word for running.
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

    let mut terminal = std::process::Command::new(FAKE_CLAUDE)
        .arg("--resume")
        .arg(session_id)
        .arg("--hold-open")
        .spawn()
        .expect("failed to spawn a stand-in for an attached terminal");
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.forget_resident("m1").unwrap();

    let _ = terminal.kill();
    let _ = terminal.wait();
    assert_eq!(result, "in-use");
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}

/// Each refused state carries its own word: `running`, `starting` and
/// `handing-off` are three distinct facts, and none of them is truthfully
/// reported under any of the others' words.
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

/// A stopped session can still have a terminal on its transcript that the
/// control plane never saw, and removal cannot be undone.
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

    let mut terminal = std::process::Command::new(FAKE_CLAUDE)
        .arg("--resume")
        .arg(session_id)
        .arg("--hold-open")
        .spawn()
        .expect("failed to spawn a stand-in for an attached terminal");
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.forget_resident("m1").unwrap();

    let _ = terminal.kill();
    let _ = terminal.wait();
    assert_eq!(result, "in-use");
}

#[test]
fn forgetting_what_is_not_there_says_so() {
    let cp = cp_for_test();
    assert_eq!(cp.forget_resident("nobody").unwrap(), "not-found");
}

/// The state alone is not enough, because it can be wrong in exactly this
/// direction. `ShimToCp::Exited` writes `Stopped` unconditionally — including
/// when it describes a connection the resident has already replaced, which the
/// epoch guard three lines below it exists to handle — and nothing lifts a
/// record back out of `Stopped`: `serve_shim` promotes only from `Starting`,
/// and only once per connection. So a live resident can sit behind a `Stopped`
/// record indefinitely, still tracing.
///
/// Forgetting one would be the worst outcome this frame has: the trace is
/// deleted and then recreated mid-sequence by the very next record, and with
/// the registry entry gone `stop_resident` answers `not-found`, so neither the
/// phone nor the CLI can reach the unit that is still running.
#[test]
fn forgetting_a_resident_whose_shim_is_still_connected_is_refused() {
    let cp = cp_for_test();
    register(cp.dir.path(), "m1", ResidentState::Stopped, Some("sess-m1"));
    cp.record_trace("m1", serde_json::json!({"type":"assistant"}))
        .unwrap();
    // Held for the length of the test: a shim that has hung up is not the case
    // under test, and the entry is what every other liveness check consults.
    let _shim = cp.connect_shim("m1");

    // Not `running`, which is the word the lifecycle table answers for a
    // record that says so. This record says `stopped`, and telling the
    // operator to "stop it first" sends them to a control that has already
    // been used: what is actually here is a process still attached to a
    // session the record has written off, and the only thing to do is wait
    // for it. One word per fact, so a refusal never contradicts the label
    // beside it.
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

/// The order the two deletions happen in, which is otherwise asserted by a
/// comment and nothing else.
///
/// The store is its own directory in the tempdir, separate from the registry
/// and its lockfile, so taking write permission off it makes `remove_file` fail
/// with `EACCES` and nothing else in the call is affected. If the record were
/// removed first, the registry would be gone here and the trace would be a file
/// nothing can ever name again; because the trace goes first, a failure leaves
/// both in place and the whole forget can simply be asked for again.
#[test]
fn a_trace_that_cannot_be_deleted_leaves_the_record_where_it_is() {
    // Permission bits do not bind uid 0, which would make every assertion below
    // hold for the wrong reason. `smoke-root.sh` is where root-only behaviour
    // is exercised; this is not that.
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
    // Restored before anything is asserted, so a failing assertion still leaves
    // a directory the tempdir's own cleanup can remove.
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

/// The whole path the phone actually drives: a signed frame in, a `forget_ack`
/// out carrying the nonce that was asked with, so the app can match the answer
/// to the request rather than guessing which one it belongs to.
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

/// A refusal is acked too. The phone is holding a screen open on the answer,
/// and silence there is indistinguishable from the server being gone.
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

/// The frame arrives as a `forget`, but what the device signed is what counts.
///
/// The payload names a resident that is genuinely registered and genuinely
/// forgettable (`m1`, stopped) rather than an absent one: were the inner
/// action check deleted, `forget_resident` would have everything it needs to
/// actually remove it. That is what makes the assertions below load-bearing.
///
/// Observed after `wait_for_inbound_workers`, not straight after the
/// frame is handed in: the forget would run on a worker thread, and a registry
/// read taken before that thread finished would pass whether or not the action
/// was ever checked.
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
    // Not even an ack: a payload asking for something else is not a forget
    // this server has been asked to answer, so there is nothing to answer it
    // with.
    assert_eq!(
        cp.bodies("forget_ack"),
        Vec::<serde_json::Value>::new(),
        "a payload signed for another action was answered as a forget"
    );
}

// --- The Codex keyboard holder that names no thread ---
//
// `codex resume` reached through its picker, and `codex resume --last`, put no
// thread id in argv at all, so the check that looks for the id sees nothing and
// an irreversible deletion goes ahead over a live keyboard. `forget` therefore
// also asks the wider rule, which reads an untargeted `codex resume` in the
// resident's own directory as a holder. Three tests below are the whole of it:
// what the wider rule must now catch and under which word, the thing it must
// never catch — the control plane's own resident, which runs `codex app-server`
// in exactly that directory — and the narrow match that keeps the definite word
// rather than being swept into the hedge.

/// A UUID-shaped thread id in the shape the app-server mints, unique to this
/// run: the check reads the whole of `/proc`, so a shared literal would let one
/// test's stand-in answer another's question.
fn codex_thread_id(tag: &str) -> String {
    format!("01a030e8-{tag}-7932-93a2-{:012x}", std::process::id())
}

/// A live process with an exact `argv` and working directory. `sh <name> <args>`
/// runs the script `<name>` from the process's own working directory, so a file
/// written there called `resume` or `app-server` puts that word in argv exactly
/// where the real harness puts its subcommand, and `arg0` supplies the harness
/// name the control plane is configured with.
fn spawn_codex(dir: &Path, verb: &str, args: &[&str]) -> std::process::Child {
    use std::os::unix::process::CommandExt as _;
    std::fs::write(dir.join(verb), "sleep 30\n").expect("write the stand-in subcommand");
    let child = std::process::Command::new("sh")
        .arg0("codex")
        .arg(verb)
        .args(args)
        .current_dir(dir)
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn the stand-in for `codex {verb}`: {e}"));
    // Exec'd once `/proc` shows the command line under test, not the test's.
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

/// A directory a process can really have as its `cwd`, standing in for the
/// worktree a resident was launched on.
fn work_dir(cp: &tunel_cp::testing::TestCp, name: &str) -> PathBuf {
    let path = cp.dir.path().join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// The deletion this whole clause exists for. An operator with `codex resume
/// --last` open on the resident's worktree names no thread anywhere, so the
/// id-matching rule reports the session free and the trace — the only account
/// of what the model did — is removed out from under them.
///
/// The word is the hedged one, and that is the point of it: this scan has
/// established that a terminal here is resumed onto *something*, not that it
/// is resumed onto this transcript. `in-use` would claim the stronger fact,
/// and the phone draws a sentence saying exactly that.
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
    let mut keyboard = spawn_codex(&dir, "resume", &["--last"]);

    let result = cp.forget_resident("m1").unwrap();

    let _ = keyboard.kill();
    let _ = keyboard.wait();
    assert_eq!(
        result, "maybe-in-use",
        "a forget deleted a Codex trace while a keyboard was resumed onto that worktree"
    );
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}

/// The other half, and the expensive one. Every Codex resident this control
/// plane runs is a `codex app-server` process whose `cwd` is the resident's own
/// directory. If that counted as a holder, no Codex resident could ever be
/// forgotten — and the operator would be told a session was in use by the very
/// process the tunnel had just confirmed dead.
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
    let mut resident = spawn_codex(&dir, "app-server", &[]);

    let result = cp.forget_resident("m1").unwrap();

    let _ = resident.kill();
    let _ = resident.wait();
    assert_eq!(
        result, "forgotten",
        "the tunnel's own resident was read as a second writer on the transcript it wrote"
    );
    assert!(cp.record("m1").is_none(), "the record survived the forget");
}

/// The narrow half of the same clause, and the reason the hedged word is not
/// the only one a Codex forget can answer with. A `codex resume <thread-id>`
/// names the transcript in argv, so the id-matching rule sees it directly and
/// the refusal is about *this* session rather than about the directory. That
/// distinction is the whole of the operator's sentence: one says a terminal
/// has this session open, the other says a terminal here may have some Codex
/// session open.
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
    let mut keyboard = spawn_codex(&dir, "resume", &[&session_id]);

    let result = cp.forget_resident("m1").unwrap();

    let _ = keyboard.kill();
    let _ = keyboard.wait();
    assert_eq!(
        result, "in-use",
        "a terminal holding this very thread was reported under the hedged word"
    );
    assert!(cp.record("m1").is_some(), "the record was removed anyway");
}
