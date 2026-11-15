//! Which model a resident's harness runs: what it reports, what the operator
//! chooses, and what survives a stop.
//!
//! Four properties this file exists to hold, each of which fails silently if it
//! is lost:
//!
//! * the **reported** model reaches the row both screens read, through the one
//!   publish funnel and as soon as it moves — folded at a composition site
//!   instead, whichever site was forgotten would publish rows naming no model;
//! * the **chosen** model is durable and is carried into *both* relaunch doors,
//!   which are the two paths that run with nobody watching;
//! * the two refusals stay different sentences, because one is answered by
//!   picking another model and the other by stopping and starting the session;
//! * a shim that answers nothing still produces an outcome, because a deploy
//!   does not restart a running resident.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use proto::payload::HarnessModelResult;
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::daemon::{StopMode, SET_HARNESS_MODEL_DEADLINE};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{next_to_shim, CpBuilder, TestCp};

/// Records the `LaunchSpec` it was handed and confirms every kill, so both
/// relaunch doors can be driven: a resume needs the launch recorded, and an
/// interrupt reaches its relaunch only through a stop the launcher confirms.
#[derive(Default)]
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
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

fn recording_cp() -> (TestCp, Arc<RecordingLauncher>) {
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = CpBuilder::new_temp_with(|b| b.launcher(launcher.clone()));
    (cp, launcher)
}

/// A record written straight to disk, because these tests are about what a
/// relaunch does with a choice already stored rather than about how one gets
/// there — which `a_taken_switch_is_stored_on_the_record` covers on its own.
fn register(cp: &TestCp, model_id: &str, state: ResidentState, harness_model: Option<&str>) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: PathBuf::from(format!("/nonexistent/{model_id}")),
            mandate_path: PathBuf::from(format!("/nonexistent/{model_id}/agents/mandate.md")),
            session_id: Some("sess-1".into()),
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
            harness_model: harness_model.map(String::from),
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

/// The record as it is on disk right now, read through a fresh `Registry` so a
/// value that never left memory cannot pass.
fn record(cp: &TestCp, model_id: &str) -> ResidentRecord {
    Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .get(model_id)
        .expect("the record is still there")
        .clone()
}

/// A `set_harness_model` frame as the boundary forwards one: signed upstream,
/// so the body here is what `tunneld` has already verified.
fn inbound_switch(model_id: &str, harness_model: &str, nonce: &str) -> proto::link::TunToCp {
    let payload = serde_json::json!({
        "action": "set_harness_model",
        "model_id": model_id,
        "harness_model": harness_model,
        "nonce": nonce,
        // Stamped as the app stamps every command it signs: an unstamped one is
        // refused as stale and never reaches this end.
        "issued_at": proto::frame::now_ms(),
    })
    .to_string();
    proto::link::TunToCp::Inbound {
        device_id: "device-1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.to_string()),
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "set_harness_model".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "payload": payload, "sig": "x" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn state(model_id: &str, harness_model: Option<&str>, available: &[&str]) -> ShimToCp {
    ShimToCp::HarnessModelState {
        model_id: model_id.to_string(),
        harness_model: harness_model.map(String::from),
        available: available.iter().map(|s| s.to_string()).collect(),
    }
}

/// Whether anything at all was written to the shim end. Read once the inbound
/// workers have finished, so anything the switch wrote is already buffered and
/// a non-blocking read is the whole answer.
fn nothing_reached_the_shim(stream: &UnixStream) -> bool {
    stream.set_nonblocking(true).expect("a non-blocking read");
    let mut byte = [0u8; 1];
    matches!(
        std::io::Read::read(&mut { stream }, &mut byte),
        Err(_) | Ok(0)
    )
}

#[test]
fn a_resident_that_has_not_reported_carries_no_model_on_its_row() {
    // Absent, never blank. "Not reported" is what a shim older than this
    // instruction looks like, and the screen answers it with its own sentence.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.harness_model, None);
    assert_eq!(row.harness_models, None);
}

#[test]
fn a_reported_model_and_the_list_it_offers_reach_the_row_both_screens_read() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.harness_model.as_deref(), Some("claude-opus-5"));
    assert_eq!(
        row.harness_models,
        Some(vec!["opus".to_string(), "sonnet".to_string()]),
        "the picker draws a row per entry and has no list of its own"
    );
}

#[test]
fn a_harness_that_named_no_model_still_carries_the_list_it_offers() {
    // Two facts, and the second is worth having without the first: the operator
    // can still change model on a session that has not said what it is running.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(state(&id, None, &["opus", "sonnet"]))
        .unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.harness_model, None);
    assert_eq!(
        row.harness_models,
        Some(vec!["opus".to_string(), "sonnet".to_string()])
    );
}

#[test]
fn a_reported_model_publishes_the_map_without_waiting_for_a_heartbeat() {
    // The value is on the operator's screen twice over, so a switch they just
    // asked for must not take up to a whole heartbeat interval to appear. This
    // control plane's heartbeat is ten seconds and this test does not wait.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    assert!(
        cp.bodies(proto::payload::MODELS).is_empty(),
        "something published the map before the report did"
    );
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus"]))
        .unwrap();
    let published = cp.bodies(proto::payload::MODELS);
    let last = published.last().expect("the report published the map");
    assert_eq!(last["models"][0]["harness_model"], "claude-opus-5");
}

#[test]
fn a_report_that_changed_nothing_publishes_nothing() {
    // One harness re-states the same name on every turn. A publish apiece would
    // put a control frame on the wire per turn per resident, and a redraw under
    // the operator's fingers with it.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus"]))
        .unwrap();
    let after_first = cp.bodies(proto::payload::MODELS).len();
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus"]))
        .unwrap();
    assert_eq!(
        cp.bodies(proto::payload::MODELS).len(),
        after_first,
        "a report saying exactly what the last one said published the map again"
    );
    cp.deliver_shim_message(state(&id, Some("claude-sonnet-5"), &["opus"]))
        .unwrap();
    assert!(
        cp.bodies(proto::payload::MODELS).len() > after_first,
        "a report naming a different model published nothing"
    );
}

#[test]
fn a_switch_reaches_the_resident_as_its_own_verb_and_not_as_a_message() {
    // Delivered as chat, a switch would be a literal `/model sonnet` on one
    // harness and eight-and-a-bit characters of nothing on the other.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    match next_to_shim(&shim) {
        CpToShim::SetHarnessModel {
            harness_model,
            nonce,
        } => {
            assert_eq!(harness_model, "sonnet");
            assert_eq!(nonce, "n1");
        }
        other => panic!("a model switch reached the shim as {other:?}"),
    }
}

#[test]
fn a_model_this_session_does_not_offer_is_refused_before_the_harness_is_asked() {
    // The list is closed at the control plane. A name the resident never
    // offered is a string sent to a harness nothing has checked.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "gpt-9", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    let ack = cp
        .last_harness_model_ack()
        .expect("a refused switch is acked");
    assert_eq!(ack.result, HarnessModelResult::Refused);
    assert_eq!(ack.nonce, "n1");
    assert_eq!(
        ack.detail.as_deref(),
        Some("That model is not one this session offers.")
    );
    assert!(
        nothing_reached_the_shim(&shim),
        "a model the session does not offer was sent to the harness anyway"
    );
}

#[test]
fn a_session_that_reported_no_list_refuses_every_model_and_says_why() {
    // The empty-`pinned_signers` shape: nothing reported refuses everything.
    // The sentence is the other one on purpose — this is answered by stopping
    // and starting the session, and the first is not.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let shim = cp.connect_shim(&id);
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    let ack = cp
        .last_harness_model_ack()
        .expect("a refused switch is acked");
    assert_eq!(ack.result, HarnessModelResult::Refused);
    assert_eq!(
        ack.detail.as_deref(),
        Some(
            "This session has not said which models it offers yet. If it was started before the \
             last update it never will — stop and start it to change the model."
        )
    );
    assert!(
        nothing_reached_the_shim(&shim),
        "a session that offered no list was sent a model anyway"
    );
}

#[test]
fn a_reported_list_with_nothing_in_it_refuses_like_no_list_at_all() {
    // A resident offering nothing to switch to and a resident that has not
    // spoken are the same fact for the operator, and get the same sentence.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &[]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    let ack = cp
        .last_harness_model_ack()
        .expect("a refused switch is acked");
    assert_eq!(ack.result, HarnessModelResult::Refused);
    assert!(
        ack.detail
            .as_deref()
            .is_some_and(|d| d.starts_with("This session has not said which models it offers")),
        "an empty list was explained as though a model had been off it: {:?}",
        ack.detail
    );
    // And the row says nothing rather than carrying an empty picker.
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.harness_models, None);
}

#[test]
fn a_switch_to_a_resident_with_no_shim_is_acked_failed_rather_than_left_pending() {
    // No connection to write to, so nothing will ever answer. A definite
    // outcome now beats a three-minute wait for `Unanswered`. The session
    // offered a list once, so the switch passes the list check and reaches the
    // write, which has no connection to go down.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    let ack = cp
        .last_harness_model_ack()
        .expect("an undeliverable switch is acked");
    assert_eq!(ack.result, HarnessModelResult::Failed);
    assert_eq!(
        ack.detail.as_deref(),
        Some("Session not connected. Try again.")
    );
}

#[test]
fn a_shim_that_never_answers_is_acked_unanswered_rather_than_left_silent() {
    // The case this deadline exists for. A deploy does not restart a running
    // resident, and a shim older than this instruction drops it at `debug`.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.expire_pending_harness_models(
        SET_HARNESS_MODEL_DEADLINE + std::time::Duration::from_secs(1),
    );
    let ack = cp
        .last_harness_model_ack()
        .expect("an unanswered switch is acked");
    assert_eq!(ack.result, HarnessModelResult::Unanswered);
    assert_eq!(ack.nonce, "n1");
    assert_eq!(
        record(&cp, &id).harness_model,
        None,
        "a switch nothing answered was stored as the session's model anyway"
    );
}

#[test]
fn a_busy_outcome_acks_busy_and_never_failed() {
    // Different sentences on the phone, drawn in different tones. Nothing was
    // attempted, and asking again in a moment works.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::HarnessModelOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: false,
        busy: true,
        detail: None,
    })
    .unwrap();
    let ack = cp.last_harness_model_ack().expect("an outcome is acked");
    assert_eq!(ack.result, HarnessModelResult::Busy);
}

#[test]
fn a_harness_s_own_sentence_survives_to_the_ack() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::HarnessModelOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: false,
        busy: false,
        detail: Some("I do not know that model.".into()),
    })
    .unwrap();
    let ack = cp.last_harness_model_ack().expect("an outcome is acked");
    assert_eq!(ack.result, HarnessModelResult::Failed);
    assert_eq!(ack.detail.as_deref(), Some("I do not know that model."));
}

#[test]
fn an_outcome_quoting_an_unknown_nonce_acks_nothing() {
    // Either a duplicate of one already answered or an answer to a switch this
    // daemon never sent. A second ack lands on the phone as a fresh outcome for
    // a sheet the operator has already closed.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(ShimToCp::HarnessModelOutcome {
        model_id: id.clone(),
        nonce: "never-sent".into(),
        ok: true,
        busy: false,
        detail: None,
    })
    .unwrap();
    assert!(cp.last_harness_model_ack().is_none());
    assert_eq!(
        record(&cp, &id).harness_model,
        None,
        "an outcome nobody was holding wrote a model onto the record"
    );
}

#[test]
fn a_taken_switch_is_stored_on_the_record_and_is_still_there_after_a_reload() {
    // The whole reason the choice is durable: it has to outlive this process,
    // because the two relaunch doors that matter run in a different one.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::HarnessModelOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: true,
        busy: false,
        detail: None,
    })
    .unwrap();
    assert_eq!(
        cp.last_harness_model_ack()
            .expect("an outcome is acked")
            .result,
        HarnessModelResult::Accepted
    );
    // Read through a `Registry` loaded from the file, so a value that never
    // left memory cannot pass this.
    assert_eq!(
        record(&cp, &id).harness_model.as_deref(),
        Some("sonnet"),
        "a switch the harness took was not written where a relaunch reads it"
    );
}

#[test]
fn a_switch_the_harness_did_not_take_stores_nothing() {
    // A choice stored on the way out would be re-applied on every later
    // relaunch of a session that refused it, so a tap the harness threw away
    // would become the terms of every turn after the next stop.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus", "sonnet"]))
        .unwrap();
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::HarnessModelOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: false,
        busy: true,
        detail: None,
    })
    .unwrap();
    assert_eq!(record(&cp, &id).harness_model, None);
}

#[test]
fn a_resume_carries_the_stored_model_into_the_launch() {
    // The phone's signed `resume` and the terminal's own `tunel-cp resume` are
    // this same function, and the terminal one has no payload to carry
    // anything on — so the launch reads the record or the choice is lost.
    let (cp, launcher) = recording_cp();
    register(&cp, "proj-aaaa", ResidentState::Stopped, Some("sonnet"));

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    let spec = launcher.last_launch_spec().expect("a launch was issued");
    assert_eq!(
        spec.harness_model.as_deref(),
        Some("sonnet"),
        "a resumed session came back on whatever the harness defaults to"
    );
}

#[test]
fn a_resume_of_a_session_nobody_chose_a_model_for_names_none() {
    // Absent is not a value to fill in: the harness's own configuration decides,
    // and that is the operator's decision made somewhere this cannot see.
    let (cp, launcher) = recording_cp();
    register(&cp, "proj-aaaa", ResidentState::Stopped, None);

    assert_eq!(cp.resume_resident("proj-aaaa", None).unwrap(), "resumed");

    assert_eq!(
        launcher
            .last_launch_spec()
            .expect("a launch was issued")
            .harness_model,
        None
    );
}

#[test]
fn an_interrupt_carries_the_stored_model_into_its_relaunch() {
    // The other unwatched door, and the one no signed payload reaches at all:
    // `stop --interrupt` builds its relaunch from the registry record in a
    // one-shot CLI process.
    let (cp, launcher) = recording_cp();
    register(&cp, "proj-aaaa", ResidentState::Running, Some("sonnet"));

    assert_eq!(
        cp.cp
            .stop_resident("proj-aaaa", StopMode::Interrupt)
            .unwrap(),
        "interrupted"
    );

    let spec = launcher.last_launch_spec().expect("a relaunch was issued");
    assert_eq!(spec.resume.as_deref(), Some("sess-1"));
    assert_eq!(
        spec.harness_model.as_deref(),
        Some("sonnet"),
        "an interrupted session came back on whatever the harness defaults to"
    );
}

#[test]
fn a_removed_resident_leaves_no_model_behind_for_the_next_one() {
    // Ids are derived from the folder, so a session started again in the same
    // place takes the same id — and would inherit the previous occupant's model
    // on a conversation that has reported none.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_stopped("tunel-aaaa");
    cp.deliver_shim_message(state(&id, Some("claude-opus-5"), &["opus"]))
        .unwrap();
    assert_eq!(cp.forget_resident(&id).unwrap(), "forgotten");

    let again = cp.register_running(&id);
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == again)
        .expect("the resident is on the map");
    assert_eq!(row.harness_model, None);
    assert_eq!(row.harness_models, None);
}

// --- A Codex resident on Ollama -------------------------------------------

/// A control plane whose launches land under a browsable root, recording every
/// launch. The root lives in its own directory, kept alive by the caller.
fn recording_cp_with_root() -> (TestCp, Arc<RecordingLauncher>, tempfile::TempDir, PathBuf) {
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().join("root");
    std::fs::create_dir_all(root.join("proj")).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp =
        CpBuilder::new_temp_with(|b| b.browse_root(Some(root.clone())).launcher(launcher.clone()));
    cp.collect_link();
    (cp, launcher, root_dir, root)
}

/// A signed `launch` as the boundary forwards one.
fn inbound_launch(fields: serde_json::Value) -> proto::link::TunToCp {
    let mut payload = serde_json::json!({
        "action": "launch",
        "issued_at": proto::frame::now_ms(),
    });
    for (k, v) in fields.as_object().unwrap() {
        payload[k] = v.clone();
    }
    proto::link::TunToCp::Inbound {
        device_id: "device-1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: None,
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "launch".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "payload": payload.to_string(), "sig": "x" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

/// Launches through the wire and answers the ack for `nonce`.
fn launch_ack(cp: &TestCp, fields: serde_json::Value, nonce: &str) -> serde_json::Value {
    let mut fields = fields;
    fields["nonce"] = nonce.into();
    cp.deliver(inbound_launch(fields)).unwrap();
    assert!(
        cp.wait_for_inbound_workers(),
        "the launch worker never finished"
    );
    cp.bodies("launch_ack")
        .into_iter()
        .find(|a| a["nonce"] == nonce)
        .unwrap_or_else(|| panic!("no launch_ack for {nonce}"))
}

#[test]
fn ollama_with_a_harness_other_than_codex_or_an_unknown_provider_is_refused() {
    let (cp, launcher, _root_dir, root) = recording_cp_with_root();
    let proj = root.join("proj");
    let proj = proj.to_str().unwrap();

    let claude = launch_ack(
        &cp,
        serde_json::json!({
            "path": proj, "harness": "claude-code",
            "provider": "ollama", "harness_model": "qwen3:0.6b",
        }),
        "n-claude",
    );
    assert_eq!(claude["result"], "refused", "{claude}");
    assert_eq!(claude["reason"], "Ollama works only with Codex", "{claude}");

    let unknown = launch_ack(
        &cp,
        serde_json::json!({
            "path": proj, "harness": "codex",
            "provider": "openrouter", "harness_model": "x",
        }),
        "n-unknown",
    );
    assert_eq!(unknown["result"], "refused", "{unknown}");
    assert_eq!(
        unknown["reason"], "Ollama works only with Codex",
        "{unknown}"
    );

    assert!(
        launcher.last_launch_spec().is_none(),
        "a refused launch started something"
    );
}

#[test]
fn an_ollama_launch_with_no_model_is_refused() {
    let (cp, launcher, _root_dir, root) = recording_cp_with_root();
    let proj = root.join("proj");
    let proj = proj.to_str().unwrap();

    let cases = [
        (
            "n-absent",
            serde_json::json!({ "path": proj, "harness": "codex", "provider": "ollama" }),
        ),
        (
            "n-empty",
            serde_json::json!({ "path": proj, "harness": "codex", "provider": "ollama", "harness_model": "" }),
        ),
        (
            "n-blank",
            serde_json::json!({ "path": proj, "harness": "codex", "provider": "ollama", "harness_model": "  " }),
        ),
    ];
    for (nonce, fields) in cases {
        let ack = launch_ack(&cp, fields, nonce);
        assert_eq!(ack["result"], "refused", "{nonce}: {ack}");
        assert_eq!(ack["reason"], "no model was chosen", "{nonce}: {ack}");
    }
    assert!(
        launcher.last_launch_spec().is_none(),
        "a refused launch started something"
    );
}

/// The launch writes the provider and the model onto the record, and a pick-up
/// of a session nobody switched comes back on both. Without the model on the
/// record a pick-up would fall back to Codex's own default, an OpenAI name
/// Ollama does not serve, and every turn would fail.
#[test]
fn an_ollama_launch_keeps_its_provider_and_model_across_a_pick_up() {
    let (cp, launcher, _root_dir, root) = recording_cp_with_root();
    let proj = root.join("proj");

    let ack = launch_ack(
        &cp,
        serde_json::json!({
            "path": proj.to_str().unwrap(), "harness": "codex",
            "provider": "ollama", "harness_model": "qwen3:0.6b",
        }),
        "n-ollama",
    );
    assert_eq!(ack["result"], "started", "{ack}");
    let id = ack["model_id"].as_str().unwrap().to_string();

    let rec = record(&cp, &id);
    assert_eq!(rec.provider, Some(proto::harness::Provider::Ollama));
    assert_eq!(rec.harness_model.as_deref(), Some("qwen3:0.6b"));

    let first = launcher.last_launch_spec().expect("the launch was issued");
    assert_eq!(first.provider, Some(proto::harness::Provider::Ollama));
    assert_eq!(first.harness_model.as_deref(), Some("qwen3:0.6b"));

    // The row both screens read says who serves the model.
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.provider, Some(proto::harness::Provider::Ollama));

    // Stop, then pick up.
    {
        let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
        registry.set_session_id(&id, "thread-1").unwrap();
    }
    assert_eq!(cp.cp.stop_resident(&id, StopMode::Stop).unwrap(), "stopped");
    assert_eq!(cp.resume_resident(&id, None).unwrap(), "resumed");

    let again = launcher.last_launch_spec().expect("a relaunch was issued");
    assert_eq!(again.resume.as_deref(), Some("thread-1"));
    assert_eq!(
        again.provider,
        Some(proto::harness::Provider::Ollama),
        "a picked-up Ollama session came back on Codex's own backend"
    );
    assert_eq!(
        again.harness_model.as_deref(),
        Some("qwen3:0.6b"),
        "a picked-up Ollama session came back on Codex's default model"
    );
}

/// The interrupt's relaunch is the other door that runs with nobody watching.
#[test]
fn an_interrupt_keeps_an_ollama_resident_on_ollama() {
    let (cp, launcher) = recording_cp();
    register(&cp, "proj-aaaa", ResidentState::Running, Some("qwen3:0.6b"));
    make_ollama(&cp, "proj-aaaa");

    assert_eq!(
        cp.cp
            .stop_resident("proj-aaaa", StopMode::Interrupt)
            .unwrap(),
        "interrupted"
    );
    let spec = launcher.last_launch_spec().expect("a relaunch was issued");
    assert_eq!(spec.provider, Some(proto::harness::Provider::Ollama));
    assert_eq!(spec.harness_model.as_deref(), Some("qwen3:0.6b"));
}

/// Turns a registered record into a Codex resident on Ollama.
fn make_ollama(cp: &TestCp, model_id: &str) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    let mut rec = registry.get(model_id).unwrap().clone();
    rec.harness = proto::harness::Harness::Codex;
    rec.provider = Some(proto::harness::Provider::Ollama);
    registry.insert(rec).unwrap();
}

/// A keyboard pick-up stays on Ollama: the line `handoff` prints names the
/// provider and the model, or `codex resume` would reopen the thread on
/// Codex's own backend.
#[test]
fn the_handoff_line_of_an_ollama_resident_keeps_it_on_ollama() {
    let (cp, _launcher) = recording_cp();
    register(&cp, "proj-aaaa", ResidentState::Running, Some("qwen3:0.6b"));
    make_ollama(&cp, "proj-aaaa");

    assert_eq!(
        cp.cp.handoff("proj-aaaa").unwrap(),
        "codex resume sess-1 -c model_provider=ollama -m qwen3:0.6b"
    );
}
