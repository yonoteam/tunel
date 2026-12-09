//! Merge reported models in the shared publication path so both screens receive updates
//! immediately. Persist accepted choices for resume and interrupt relaunches. Distinguish an
//! unoffered model from a session with no offer list because their recovery actions differ. A
//! deployed daemon must also return an outcome when an older running shim never answers.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use proto::payload::{HarnessModelEntry, HarnessModelResult};
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::daemon::{StopMode, SET_HARNESS_MODEL_DEADLINE};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::{next_to_shim, CpBuilder, TestCp};

/// The launcher records launch specs and confirms kills so tests can inspect both resume and interrupt
/// relaunch parameters.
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

/// Seed a stored choice directly to isolate relaunch behavior. Persistence of accepted
/// switches is tested by
/// `a_taken_switch_is_stored_on_the_record_and_is_still_there_after_a_reload`.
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

/// Load a fresh registry so a memory-only choice cannot satisfy the persistence assertion.
fn record(cp: &TestCp, model_id: &str) -> ResidentRecord {
    Registry::load_or_create(&cp.cfg.registry_path)
        .unwrap()
        .get(model_id)
        .expect("the record is still there")
        .clone()
}

/// The boundary verifies the signature before forwarding this command.
fn inbound_switch(model_id: &str, harness_model: &str, nonce: &str) -> proto::link::TunToCp {
    let payload = serde_json::json!({
        "action": "set_harness_model",
        "model_id": model_id,
        "harness_model": harness_model,
        "nonce": nonce,
        // Include `issued_at` so freshness validation admits the request.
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
        entries: Vec::new(),
    }
}

/// Read after inbound workers finish so any command they wrote is already buffered and a
/// nonblocking read is sufficient.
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
    // Represent unreported models as absent rather than blank so the phone can explain older
    // shims that do not report them.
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
fn offered_models_reach_the_row_with_their_names_beside_their_ids() {
    // The sheet shows a name and sends an id. The ids stay on the row too,
    // in the same order, for a phone that reads only them.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let entries = vec![
        HarnessModelEntry {
            id: "opus".into(),
            label: "Opus 5.5".into(),
            resolved: Some("claude-opus-5-5".into()),
        },
        HarnessModelEntry {
            id: "claude-opus-4-8".into(),
            label: "Opus 4.8".into(),
            resolved: Some("claude-opus-4-8".into()),
        },
    ];
    cp.deliver_shim_message(ShimToCp::HarnessModelState {
        model_id: id.clone(),
        harness_model: Some("claude-opus-5-5".into()),
        available: vec!["opus".into(), "claude-opus-4-8".into()],
        entries: entries.clone(),
    })
    .unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(
        row.harness_models,
        Some(vec!["opus".to_string(), "claude-opus-4-8".to_string()])
    );
    assert_eq!(row.harness_model_entries, Some(entries));
}

/// A resident started before this deploy keeps running its old shim, whose
/// model state carries no names. It still parses, its row carries the ids
/// and no names, so the phone falls back to the ids, and a switch to one of
/// them is still sent to the harness.
#[test]
fn a_pre_deploy_shim_message_still_renders_and_switches() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let shim = cp.connect_shim(&id);
    let line = format!(
        r#"{{"op":"harness_model_state","model_id":"{id}","harness_model":"claude-opus-5","available":["opus","sonnet","haiku","fable"]}}"#
    );
    let old: ShimToCp = serde_json::from_str(&line).expect("an older shim's line still parses");
    cp.deliver_shim_message(old).unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(
        row.harness_models,
        Some(
            ["opus", "sonnet", "haiku", "fable"]
                .map(String::from)
                .to_vec()
        )
    );
    assert_eq!(row.harness_model_entries, None);
    let published = cp.bodies(proto::payload::MODELS);
    let last = published.last().expect("the report published the map");
    assert!(
        last["models"][0].get("harness_model_entries").is_none(),
        "names were invented for a shim that sent none: {last}"
    );
    cp.deliver(inbound_switch(&id, "sonnet", "n1")).unwrap();
    match next_to_shim(&shim) {
        CpToShim::SetHarnessModel { harness_model, .. } => assert_eq!(harness_model, "sonnet"),
        other => panic!("the switch reached the shim as {other:?}"),
    }
}

#[test]
fn a_harness_that_named_no_model_still_carries_the_list_it_offers() {
    // The offered list is useful even when the current model is absent. Publish each
    // independently.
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
    // Publish model reports immediately so the chosen model appears on both screens without
    // waiting for the heartbeat. This test runs no heartbeat wait.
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
    // A harness can repeat its model each turn. Suppress unchanged reports to avoid a control
    // frame and screen redraw per turn.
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
    // Use `SetHarnessModel`: Claude interprets `/model sonnet` as a local command, while Codex
    // would receive it as literal chat text.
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
    // Validate against the resident's reported offer list before forwarding an unchecked model
    // name.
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
    // Refuse every model without an offer list. Explain that an older session may need
    // restarting, distinct from choosing another entry from a reported list.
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
    // An empty offer list permits no switch and uses the same explanation as an absent list.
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
    // Provide an offer so the request reaches shim delivery. A missing connection should fail
    // immediately instead of waiting for `Unanswered`.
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
    // Deploys leave running residents on their existing shim. An older shim may drop
    // unsupported instructions at debug level without answering.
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
    // Display `Busy` with a retryable tone because no switch was attempted.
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
    // An unknown nonce can be a duplicate or an answer to a request this daemon never sent. Do
    // not display a new outcome after the operator closed the sheet.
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
    // Persist accepted choices because resume and interrupt can run in a separate process.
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
    assert_eq!(
        record(&cp, &id).harness_model.as_deref(),
        Some("sonnet"),
        "a switch the harness took was not written where a relaunch reads it"
    );
}

#[test]
fn a_switch_the_harness_did_not_take_stores_nothing() {
    // Persist only after acceptance. Saving at dispatch would reapply a refused choice on
    // later relaunches.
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
    // Both phone and terminal resume read the choice from the registry. The terminal command
    // has no signed payload to supply it.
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
    // Leave an absent choice to the harness's own operator configuration.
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
    // The one-shot interrupt relaunch also reads the choice from the registry without a signed
    // model payload.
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
    // This fixture reuses a removed resident id. Clear its reported model and offer list so
    // the new conversation cannot inherit either.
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

/// The helper keeps the browsable root's temporary directory alive beside the recording control plane.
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

/// Persist both provider and model for Ollama pick-up. Omitting the model would select Codex's
/// OpenAI default, which Ollama does not serve, and fail every turn.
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

    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.provider, Some(proto::harness::Provider::Ollama));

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

fn make_ollama(cp: &TestCp, model_id: &str) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    let mut rec = registry.get(model_id).unwrap().clone();
    rec.harness = proto::harness::Harness::Codex;
    rec.provider = Some(proto::harness::Provider::Ollama);
    registry.insert(rec).unwrap();
}

/// The handoff command includes provider and model so terminal resume cannot switch an
/// Ollama thread to Codex's own backend.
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
