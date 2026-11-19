//! `Cp::resume_resident` and the signed `resume` frame that reaches it.
//!
//! Mirrors the harness shape `tests/browse.rs` already uses: a launcher
//! double standing in for systemd, and `Cp::open`, which touches the
//! registry and the trace store but binds no socket.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tunel_cp::daemon::{session_in_use, Cp, HolderRule};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::lifecycle::MarkKind;
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{self, deliver_and_settle, CpBuilder, TestCp};

const FAKE_CLAUDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");

/// Waits until the holder scan sees `bin` resumed onto `session_id` — the
/// stand-in has exec'd, so the refusal under test has something to find.
#[track_caller]
fn held_in_proc(session_id: &str, bin: &str) {
    proto::testing::wait("the stand-in to show as holding the session", || {
        Ok(session_in_use(session_id, Path::new(bin), HolderRule::IdNamed).then_some(()))
    })
}

/// Records the `LaunchSpec` it was handed instead of starting anything, so a
/// test can see exactly what a resume asked the launcher to do without the
/// production code needing to expose that at all.
///
/// `last_launch_spec` lives here rather than on a wrapper around `Cp`: the
/// launcher is the thing that was asked, so it is the honest place for a
/// record of what it was asked.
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

/// Fails every launch, standing in for a broken relaunch attempt — a stale
/// unit still occupying the name, a resource limit, systemd refusing the
/// unit file. Its `liveness` answer is fixed per instance so a test can drive
/// each of the three readings the failure branch's `StartupDeadlinePassed`
/// event can receive.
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

/// The control plane under test, built through `CpBuilder::open` (registry and
/// trace store touched, no socket bound), with the recording launcher double
/// handed back separately: `Cp` only ever holds its launcher behind
/// `Arc<dyn ResidentLauncher>`, so a test that wants to see what was launched
/// has to keep its own handle on the concrete double rather than recover one
/// from `Cp`.
fn harness() -> (TestCp, Arc<RecordingLauncher>) {
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| b.launcher(launcher.clone()));
    (cp, launcher)
}

/// A resident under a launcher whose every launch fails, for exercising the
/// registry write `resume_resident` makes on a launch failure. Returns the
/// bare `Arc<Cp>` rather than `TestCp`: nothing here needs `last_launch_spec`,
/// and `Cp::registry_state` is what these tests read instead.
fn harness_with_failing_launcher(liveness: Liveness) -> (Arc<Cp>, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path()).launcher(Arc::new(FailingLauncher { liveness }));
    let registry_path = builder.config().registry_path;
    (builder.open(), registry_path, tmp)
}

/// Inserts a resident record directly, bypassing `start_resident` entirely:
/// these tests are about what `resume_resident` does with a record already on
/// disk, not about how one gets there.
///
/// Session ids may repeat across tests: the scan requires the harness binary's
/// own name at `argv[0]` and the id as a whole argument, so one test's tooling
/// cannot be read as another test's live session.
fn register(cp: &TestCp, model_id: &str, state: ResidentState, session_id: Option<&str>) {
    register_at(&cp.cfg.registry_path, model_id, state, session_id);
}

/// The same insert `register` does, taking a registry path directly rather
/// than a `TestCp` — for the launch-failure tests, which drive a bare `Cp`
/// with no `RecordingLauncher` behind it.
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

/// The same insert with a harness named, for the tests about a resident that
/// is not Claude. Kept separate rather than widening `register`: every other
/// test in this file is about a rule that has nothing to do with which harness
/// the record is, and reading `Harness::ClaudeCode` at forty call sites would
/// suggest it does.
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

/// A resident that was stopped is the whole point of the feature: it must come
/// back on its own session rather than as a fresh, contextless model.
#[test]
fn resuming_a_stopped_resident_relaunches_it_on_its_own_session() {
    let (cp, launcher) = harness();
    register_stopped(&cp, "proj-aaaa", Some("sess-relaunch-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.resume.as_deref(), Some("sess-relaunch-1"));
    assert_eq!(spec.prompt, None);
}

/// The composer on a stopped session sends the operator's first message with
/// the relaunch, which is what makes typing feel like picking the work back up.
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

/// Without a session id there is nothing to resume, and relaunching anyway
/// would start a brand-new unattended model in the project directory while
/// telling the phone its work had been picked back up.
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

/// Resuming something already running would put two models on one transcript.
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

/// The defect this round exists to remove. A session handed to a terminal that
/// has since been closed is an ordinary stopped session: nothing is writing its
/// transcript, and refusing it left the operator with no way back in from the
/// phone at all.
#[test]
fn a_handed_off_resident_whose_terminal_has_closed_is_picked_up() {
    let (cp, launcher) = harness();
    register_handed_off(&cp, "proj-aaaa", Some("sess-handoff-closed-1"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(spec.resume.as_deref(), Some("sess-handoff-closed-1"));
}

// `resume_resident` itself writes no trace marker on a pick-up. It records
// what the pick-up owes the trace — `Registry::apply` does that, under the
// registry lock, in the same save as the state — and the daemon writes it.
// This file's `harness()` is a bare `Cp::open`: no adapter socket, no accept
// loop, no real process, and the drain declines to run on it, which is the
// same refusal a one-shot `tunel-cp resume` gets. `tests/alerts.rs` carries
// the marker tests instead, against a real daemon and a real second `Cp::open`
// handle standing in for the one-shot CLI, which is the shape a handoff and
// its pick-up always run in.

/// A pick-up records what it owes the trace even where nothing can write it,
/// which is the property that lets the transition and the record of it happen
/// in different processes.
///
/// The mark is `picked_up` and not `resumed` because the record was
/// `HandedOff`: `Launched` is the only transition that can tell a session
/// coming back from a terminal from one coming back from a stop, since by the
/// time a harness speaks the from-state is gone.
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

/// The pairing case, and the reason the two marks are different words: a
/// session coming back from a plain stop was never held by a terminal, so
/// nothing about it is a pick-up.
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

/// The one case the operator asked to keep refusing: a terminal really is
/// attached, and resuming would put two writers on one transcript. It is
/// answered as `in-use` — the same word an ordinary stopped session with a
/// stray terminal gets — because it is the same fact, and it resolves when the
/// terminal closes.
#[test]
fn a_handed_off_resident_whose_terminal_is_open_is_refused_as_in_use() {
    let (cp, launcher) = harness();
    let session_id = "sess-handoff-open-2";
    register_handed_off(&cp, "proj-aaaa", Some(session_id));

    let mut terminal = std::process::Command::new(FAKE_CLAUDE)
        .arg("--resume")
        .arg(session_id)
        .arg("--hold-open")
        .spawn()
        .expect("failed to spawn a stand-in for an attached terminal");
    held_in_proc(session_id, FAKE_CLAUDE);

    let result = cp.resume_resident("proj-aaaa", None).unwrap();

    let _ = terminal.kill();
    let _ = terminal.wait();
    assert_eq!(result, "in-use");
    assert!(launcher.last_launch_spec().is_none());
}

/// A kill still in flight is not a completed handover: the resident may be
/// alive, and its own word says so rather than borrowing another state's.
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

/// Death is unproven, so a relaunch could be the second writer. Refused under a
/// word of its own rather than as `failed`, which would read as the server
/// having tried.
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

/// The desk's pick-up says what to do in the operator's words, and keeps why
/// beneath it for whoever reads the whole chain.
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

/// `Starting` and `Running` are different facts and no longer share a word.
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

/// A launch failure does not prove the unit is down — a stale unit still
/// holding the name from a previous attempt is exactly what makes a launch
/// fail — so the registry write on failure runs the same
/// `StartupDeadlinePassed` event reconciliation uses, read from what the
/// launcher can actually see rather than forced to `Stopped` regardless of
/// evidence. A launcher that can confirm the unit gone settles the record
/// `Stopped`, which is what authorizes a retry pick-up or a `forget`.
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

/// The launcher could not read the unit at all, so the record settles
/// `Unreachable` rather than `Stopped` — the same distinction `Unreachable`
/// exists for everywhere else: a probe that could not tell must not be read
/// as confirmed death. `Unreachable` refuses both a retry pick-up and a
/// `forget`; a `Stop` is still available to clear it, so this is not a dead
/// end, but it is a user-visible state the earlier code never produced
/// here (that code force-wrote `Stopped` on every launch failure).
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

/// The launcher can still see the unit alive despite the reported launch
/// error — plausible when a stale unit from a previous attempt is what made
/// the launch fail in the first place. `StartupDeadlinePassed` treats
/// "alive and silent" as not yet decided, so the record stays `Starting`
/// rather than being written off; the next reconciliation re-evaluates it
/// once the deadline has genuinely passed.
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

/// Refuses a session with a live process attached, documented in
/// `Cp::resume`'s bail arm as "two processes on one session corrupt the
/// transcript". `HandedOff` and `Stopped` are the two resting states that
/// reach this same liveness check —
/// `a_handed_off_resident_whose_terminal_is_open_is_refused_as_in_use` pins
/// it for `HandedOff`, and this test pins it for `Stopped`.
#[test]
fn a_resident_whose_session_still_has_a_live_process_is_not_resumed() {
    let (cp, launcher) = harness();
    let session_id = "resume-in-use-test-session-3f2a";
    register_stopped(&cp, "proj-aaaa", Some(session_id));

    // Stands in for a forgotten `claude --resume <session_id>` left open in a
    // terminal: the configured harness binary, with the session id as one of
    // its arguments, which is what the /proc scan looks for.
    let mut holder = std::process::Command::new(FAKE_CLAUDE)
        .arg("--resume")
        .arg(session_id)
        .arg("--hold-open")
        .spawn()
        .expect("failed to spawn a stand-in for a live session");
    held_in_proc(session_id, FAKE_CLAUDE);

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "in-use");
    assert!(launcher.last_launch_spec().is_none());

    let _ = holder.kill();
    let _ = holder.wait();
}

/// A resident the operator stopped is stale by construction — that gap is the
/// whole point of resuming it — so its record is already past every deadline
/// (here, the fixed zero `register` seeds every record with). The `Starting`
/// write is what restarts the clock reconciliation ages by; without it the
/// next pass sees a `Starting` record long past the startup deadline with no
/// shim connected yet, and answers on the launcher alone while the resident is
/// actually coming up.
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

/// A `resume` frame as it reaches the control plane: `tunneld` has already
/// checked the signature over the envelope, and the payload it covers is the
/// JSON string these tests vary.
///
/// A payload naming no `issued_at` is stamped with the clock here: a command
/// that says nothing about when it was signed is refused as stale by both
/// daemons, so an unstamped one never reaches this end and a fixture without
/// one would be exercising the freshness check rather than the field it varies.
/// A payload that sets the field keeps what it set.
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

/// A body signed for one action must not be usable as another. The handler
/// reads the action from inside the signed payload, and this is what proves
/// it: a payload whose inner action is `launch` must not resume anything when
/// it arrives wearing a `resume` frame's kind.
///
/// The payload names a `model_id` for a resident that is genuinely registered
/// and resumable (`proj-aaaa`, stopped, with a session) rather than an absent
/// one: were the inner action check to be deleted, `resume_resident` would
/// have everything it needs to actually resume it. That is what makes both
/// assertions below load-bearing — an earlier version of this test named no
/// `model_id`, under which a deleted check still routed to `resume_resident("")`
/// and came back `not-found`, so the launcher assertion held regardless of
/// whether the action was ever checked.
///
/// Observed on the ack and on the launcher, not on the registry: the resume is
/// carried out on a worker thread, and `testing::deliver` returns before it
/// has reached the registry, so a registry read taken straight afterwards
/// would say nothing about whether the action was checked — exactly the gap
/// that let the equivalent check for `launch` pass once while checking
/// nothing. Waiting for the worker via `testing::wait_for_inbound_workers`
/// before asserting is what makes this test actually observe the refusal
/// instead of assuming it: with the wait removed, or with the inner check it
/// verifies deleted, both assertions below fail, which is how this was
/// confirmed to be a real test rather than one that cannot fail.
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

    // Not even an ack: a payload asking for something else is not a resume
    // this server has been asked to answer, so there is nothing to answer it
    // with.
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

// --- Which harness a record is, on the paths that name one -----------------

/// The line `tunel-cp handoff` prints is what the operator types. A hardcoded
/// `claude --resume` against a Codex thread id sends them to a harness that has
/// never heard of it, and the mistake is only visible once they have already
/// closed the session down — the kill happens before the line is printed.
///
/// **`codex resume <id>` is an assumption, not a measured fact.** The id is the
/// right one: `thread.id` and `thread.sessionId` are the same string on a
/// persisted thread, so the registry stores what `codex resume` takes as its
/// first positional argument. What nothing has yet shown is that `codex resume`
/// accepts it at all. This test pins the string the daemon emits so the day
/// that is measured, one assertion moves rather than an investigation starting.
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

/// The other half, and the one that would otherwise be broken silently by a
/// per-harness command: a Claude record still gets the line it always got.
#[test]
fn a_claude_handoff_is_unchanged() {
    let (cp, _launcher) = harness();
    register_running(&cp, "proj-claude", Some("sess-1"));

    assert_eq!(
        cp.handoff("proj-claude").expect("handoff"),
        "claude --resume sess-1"
    );
}

/// The refusal path names a command too, and it is the one the operator reads
/// when the handoff could *not* confirm the kill — the moment they are most
/// likely to go and open the session by hand. A refusal naming `claude
/// --resume` for a Codex thread is the same defect as the success path's, in
/// the place it does the most damage.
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

/// A pick-up has to relaunch the binary the record is, not the one the config
/// happens to call its default. Getting this wrong is invisible from the
/// phone: the row goes to `starting`, a resident really does come up, and it
/// is the wrong program on the wrong thread id.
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

/// The complement, which is what catches a change that hands every relaunch
/// the same binary.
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

/// The whole point of the field on the wire: a phone that signs
/// `harness: "codex"` gets a Codex resident. Without this the operator taps
/// Codex, a resident starts, and nothing anywhere says it is the wrong harness
/// — the ack says `started`, the row appears, and the trace is Claude's.
///
/// Asserted on the registry *and* on the spec, because they are two different
/// hardcodings in two different places and either one alone leaves the other
/// silently wrong.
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

/// A phone built before the field existed signs no harness at all, and the
/// harness it meant is the only one that existed. This is the compatibility
/// half, and it is what a defaulting mistake in the *other* direction breaks.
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

/// The same shape `resume_frame` builds, for the other kind. The signature is
/// not checked at this seam — `tunneld` does that — so what this exercises is
/// the handler reading the harness out of the signed payload rather than off
/// the frame around it, which nothing signed.
fn launch_frame(payload: serde_json::Value) -> proto::frame::Frame {
    proto::frame::Frame {
        kind: "launch".into(),
        ..resume_frame(payload)
    }
}

/// Confirms nothing stopped, so `handoff` takes its refusal branch.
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

/// The keyboard-holder scan reads the *record's* harness, not the config's
/// default. With the record's harness ignored, a Codex thread is scanned for
/// under Claude's binary name, which nothing running Codex will ever match —
/// so the check answers "free" for every Codex session, always.
///
/// **This is a weakening, not protection.** Even read correctly, the scan wants
/// the thread id as a whole argument of a process whose `argv[0]` is the Codex
/// binary; `codex resume` reached through its picker or with `--last` puts no
/// thread id in argv at all. What is pinned here is that the check consults the
/// right binary — the narrow case where the id was typed out is the only one it
/// can see.
#[test]
fn the_keyboard_holder_scan_reads_the_records_own_harness() {
    let fixture = FAKE_CLAUDE;
    let launcher = Arc::new(RecordingLauncher {
        last: Mutex::new(None),
    });
    let cp = CpBuilder::new_temp_with(|b| {
        b.launcher(launcher.clone())
            // Deliberately crossed: the *only* binary name a live process here
            // can match is the one declared for Codex, so a scan that reaches
            // for `claude_bin` finds nothing and reports the session free.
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

    let mut holder = std::process::Command::new(fixture)
        .arg("resume")
        .arg(session_id)
        .arg("--hold-open")
        .spawn()
        .expect("failed to spawn a stand-in for a keyboard holding the thread");
    held_in_proc(session_id, fixture);

    let result = cp.resume_resident("proj-codex", None).unwrap();

    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(
        result, "in-use",
        "the scan looked for the wrong binary, so a held Codex thread read as free"
    );
    assert!(launcher.last_launch_spec().is_none());
}

/// A server whose sandbox is missing: every launch is refused as the sandbox
/// being unavailable, and nothing is left running.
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

/// A pick-up from the phone on a server whose sandbox cannot be used is
/// answered with its own word, so the phone can say what to do about it,
/// and the record is settled exactly as any failed pick-up's: confirmed
/// gone, so `Stopped`, ready for a pick-up once the desk has fixed it.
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

/// A server whose sandbox can be taken away and given back: while `refusing`
/// every launch is refused as the sandbox being unavailable and nothing is
/// started. A refused unit's probes are answered from `refused_liveness` in
/// order, the last answer repeating. A launch it let through reads as alive.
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

/// A control plane under `launcher` that may launch into `<tmp>/root/proj`.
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

/// The operator's ruling for a refused launch: free the name. A launch the
/// sandbox refused started nothing, and the launcher confirms the unit gone,
/// so its row goes, and the same name launches once the sandbox is back.
///
/// Mutation: skip the removal after a confirmed-gone launch error. Run: the
/// row is still in the registry and the second launch is refused as the name
/// already in use.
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

/// The row is the stop target, so only a unit the launcher confirms gone
/// gives it up, on a probe of its own. Here the probe that settles the
/// failed launch reads the unit gone, and the one asked before the removal
/// cannot read it: the row stays, and the phone is still told why the launch
/// was refused.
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

/// The operator's ruling for a refused pick-up: keep the history. The record
/// goes back to the state, label and stamp it had before the pick-up, never
/// to "Never started", and the trace keeps the pick-up's own line and gains
/// one stopped line saying why it did not come back. The held period the
/// pick-up owed stays owed. Both resting states a pick-up starts from are
/// checked, a refusal that is not the sandbox's reads as the failed start it
/// is, and a native child of the session is told its owner failed in the
/// same transaction.
///
/// Mutations, each caught here: apply the startup-deadline event instead of
/// the restore (the handed-off state and the label are wrong); drop
/// `owe_native_owner_outcome` from the restore (the child has no debt).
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
