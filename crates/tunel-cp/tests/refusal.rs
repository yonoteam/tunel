//! Each refusing control-plane process queues a `MarkKind::Refused` under
//! the registry file lock. Only the daemon appends those marks to the trace.
//! Sharing the lifecycle-mark queue preserves ordering between refusals and
//! lifecycle events.

use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::ServerPayload as _;
use std::sync::Arc;
use tunel_cp::daemon::refusal::RefusalOutcome;
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentState};
use tunel_cp::testing::{register_resident_with_session as register_at, CpBuilder};

#[path = "../../proto/tests/common/signed_payloads.rs"]
mod signed_payloads;

/// The launcher reports all units gone so reconciliation cannot restore a live
/// state during refusal tests.
struct GoneLauncher;

impl ResidentLauncher for GoneLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Read actual frame sequences so tests can verify refusal order in the trace.
fn trace_frames(link: &tunel_cp::testing::CollectedLink) -> Vec<(String, u64, serde_json::Value)> {
    link.sent()
        .into_iter()
        .filter_map(|m| match m {
            proto::link::CpToTun::Deliver { frame, .. } if frame.kind == "trace" => Some((
                frame.channel,
                frame.seq,
                frame.body.unwrap_or(serde_json::Value::Null),
            )),
            _ => None,
        })
        .collect()
}

/// The helper includes all control frames in diagnostics to show unexpected
/// deliveries.
fn control_frames(link: &tunel_cp::testing::CollectedLink) -> Vec<(String, serde_json::Value)> {
    link.sent()
        .into_iter()
        .filter_map(|m| match m {
            proto::link::CpToTun::Deliver { frame, .. } if frame.channel == "control" => {
                Some((frame.kind, frame.body.unwrap_or(serde_json::Value::Null)))
            }
            _ => None,
        })
        .collect()
}

/// The helper keeps the envelope to check the channel and absence of a session
/// id, neither of which is represented in the body.
fn control_refusal_frames(link: &tunel_cp::testing::CollectedLink) -> Vec<proto::frame::Frame> {
    link.sent()
        .into_iter()
        .filter_map(|m| match m {
            proto::link::CpToTun::Deliver { frame, .. }
                if frame.channel == "control" && frame.kind == "refused" =>
            {
                Some(frame)
            }
            _ => None,
        })
        .collect()
}

fn refusals_on_control(link: &tunel_cp::testing::CollectedLink) -> Vec<serde_json::Value> {
    control_refusal_frames(link)
        .into_iter()
        .map(|f| f.body.unwrap_or(serde_json::Value::Null))
        .collect()
}

// Both daemons enforce freshness, single use and strict parsing. The local
// link does not authenticate individual commands, so the control plane must
// not rely solely on boundary checks.

/// The boundary has already verified the signature, so this fixture uses
/// a placeholder signature.
fn inbound_compact(model_id: &str, nonce: &str, issued_at: u64) -> proto::link::TunToCp {
    let payload = serde_json::json!({
        "action": "compact", "model_id": model_id, "nonce": nonce, "issued_at": issued_at,
    })
    .to_string();
    proto::link::TunToCp::Inbound {
        device_id: "dev-phone-1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.to_string()),
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "compact".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "payload": payload, "sig": "x" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

#[test]
fn a_signed_command_from_before_the_freshness_window_is_refused_and_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let six_minutes_ago = proto::frame::now_ms() - 6 * 60 * 1000;
    tunel_cp::testing::deliver(&cp, inbound_compact("proj-aaaa", "n1", six_minutes_ago)).unwrap();

    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a command signed six minutes ago was carried out; trace records seen: {:?}",
        link.bodies("trace")
    );
    assert_eq!(records[0]["command"].as_str(), Some("compact"));
    assert_eq!(records[0]["because"].as_str(), Some("stale"));
}

/// A missing `issued_at` cannot establish freshness. Both enforcers refuse
/// it as `stale`, the same reason used for an expired timestamp.
#[test]
fn a_signed_command_with_no_issued_at_is_refused_as_stale() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let payload =
        serde_json::json!({ "action": "compact", "model_id": "proj-aaaa", "nonce": "n1" })
            .to_string();
    let mut msg = inbound_compact("proj-aaaa", "n1", 0);
    if let proto::link::TunToCp::Inbound { frame, .. } = &mut msg {
        frame.body = Some(serde_json::json!({ "payload": payload, "sig": "x" }));
    }
    tunel_cp::testing::deliver(&cp, msg).unwrap();

    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a command that would not say when it was signed was carried out; trace records seen: {:?}",
        link.bodies("trace")
    );
    assert_eq!(records[0]["command"].as_str(), Some("compact"));
    assert_eq!(records[0]["because"].as_str(), Some("stale"));
}

#[test]
fn the_same_signed_command_delivered_twice_is_carried_out_once() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let now = proto::frame::now_ms();
    tunel_cp::testing::deliver(&cp, inbound_compact("proj-aaaa", "n1", now)).unwrap();
    assert!(
        link.records("refused").is_empty(),
        "the first delivery was refused, so the second proves nothing"
    );

    tunel_cp::testing::deliver(&cp, inbound_compact("proj-aaaa", "n1", now)).unwrap();
    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a replayed command was carried out again; records seen: {:?}",
        link.bodies("trace")
    );
    assert_eq!(records[0]["command"].as_str(), Some("compact"));
    assert_eq!(records[0]["because"].as_str(), Some("replayed"));
}

/// Replay protection must persist across deploy restarts. Reopen the same
/// store with distinct adapter and tunnel sockets: workers may retain the
/// first `Cp` and its singleton guard after the test drops its handle. Socket
/// release is independent of the durable nonce log under test.
#[test]
fn a_command_replayed_after_a_restart_is_still_refused() {
    let dir = tempfile::tempdir().unwrap();
    let now = proto::frame::now_ms();
    let base = CpBuilder::new(dir.path()).config();
    register_at(&base.registry_path, "proj-aaaa", ResidentState::Running);

    let restart = |n: u32| {
        let mut cfg = base.clone();
        cfg.adapter_socket = dir.path().join(format!("adapter-{n}.sock"));
        cfg.tunnel_socket = dir.path().join(format!("cp-{n}.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap();
        let cp = Arc::new(Cp::new(cfg, Arc::new(GoneLauncher)).expect("a control plane"));
        let link = tunel_cp::testing::collect(cp.clone(), listener);
        (cp, link)
    };

    let (first, link) = restart(1);
    tunel_cp::testing::deliver(&first, inbound_compact("proj-aaaa", "n1", now)).unwrap();
    assert!(
        tunel_cp::testing::wait_for_inbound_workers(&first),
        "the first control plane never finished carrying out the command"
    );
    assert!(
        link.records("refused").is_empty(),
        "the first delivery was refused, so the restart proves nothing"
    );
    tunel_cp::testing::shutdown(&first);
    let weak = Arc::downgrade(&first);
    link.close();
    drop(link);
    drop(first);
    proto::testing::wait("the previous daemon to release its spawn store", || {
        Ok(weak.upgrade().is_none().then_some(()))
    });

    let (second, link) = restart(2);
    tunel_cp::testing::deliver(&second, inbound_compact("proj-aaaa", "n1", now)).unwrap();
    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a command spent before the restart was carried out again after it; records seen: {:?}",
        link.bodies("trace")
    );
    assert_eq!(records[0]["because"].as_str(), Some("replayed"));
}

#[test]
fn a_refused_command_becomes_a_record_in_the_trace() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let before = proto::frame::now_ms();
    assert_eq!(
        cp.note_refusal(
            Some("proj-aaaa"),
            RefusedCommand::Stop,
            RefusalReason::MissingField,
        ),
        RefusalOutcome::Recorded,
    );

    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a refused command left no record in the trace; trace records seen: {:?}",
        link.bodies("trace")
    );
    assert_eq!(
        records[0]["command"].as_str(),
        Some("stop"),
        "the record does not say which command was refused"
    );
    assert_eq!(
        records[0]["because"].as_str(),
        Some("missing_field"),
        "the record does not say why the command was refused"
    );
    let when = records[0]["state_since"].as_u64().expect("a time");
    assert!(
        when >= before && when <= proto::frame::now_ms(),
        "the record is stamped with a time the refusal did not happen at"
    );

    let frames = trace_frames(&link);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "trace/proj-aaaa");

    assert!(
        Registry::load_or_create(&registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .is_empty(),
        "the refusal was written and never struck off, so the next pass writes it again"
    );
}

/// Refusal records must contain only the server's closed command and reason
/// vocabularies, with no field that can copy free text from the refused frame.
#[test]
fn a_refusal_record_carries_only_words_the_server_chose() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    assert_eq!(
        cp.note_refusal(
            Some("proj-aaaa"),
            RefusedCommand::ApprovalResponse,
            RefusalReason::UnknownField,
        ),
        RefusalOutcome::Recorded,
    );

    let records = link.records("refused");
    assert_eq!(records.len(), 1);
    let body = records[0].as_object().expect("an object");
    let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["because", "command", "state_since", "subtype", "type"],
        "a refusal record grew a field; if it can hold text the refused frame \
         supplied, an unknown field's name is the sender's own bytes"
    );
    assert_eq!(
        serde_json::from_value::<RefusedCommand>(body["command"].clone()).unwrap(),
        RefusedCommand::ApprovalResponse
    );
    assert_eq!(
        serde_json::from_value::<RefusalReason>(body["because"].clone()).unwrap(),
        RefusalReason::UnknownField
    );
}

/// Append refusals between the trace records that precede and follow them,
/// so conversation order reflects the refused operation.
#[test]
fn a_refusal_lands_in_the_trace_after_what_it_followed() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    tunel_cp::testing::record_trace(
        &cp,
        "proj-aaaa",
        serde_json::json!({ "type": "assistant", "text": "before" }),
    )
    .unwrap();
    assert_eq!(
        cp.note_refusal(
            Some("proj-aaaa"),
            RefusedCommand::Chat,
            RefusalReason::WrongType,
        ),
        RefusalOutcome::Recorded,
    );
    tunel_cp::testing::record_trace(
        &cp,
        "proj-aaaa",
        serde_json::json!({ "type": "assistant", "text": "after" }),
    )
    .unwrap();

    let frames = trace_frames(&link);
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!(frames[1].2["subtype"].as_str(), Some("refused"));
    assert_eq!(
        frames[1].1,
        frames[0].1 + 1,
        "the refusal did not take the next sequence in the session's own channel"
    );
    assert_eq!(
        frames[2].1,
        frames[1].1 + 1,
        "the refusal was written out of line with the records around it"
    );
}

/// Queue the refusal under the registry lock and let only the daemon append
/// it. A one-shot process has a separate sequence cache and no dial loop, so
/// its append could collide with daemon sequences and receive no live delivery.
/// Preserve the refusal timestamp rather than substituting the drain time.
#[test]
fn a_refusal_from_a_process_that_cannot_write_the_trace_is_paid_by_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let refused_at = {
        // A one-shot `Cp::open` holds no singleton claim or adapter listener,
        // so it cannot safely append to the daemon's trace channel.
        let one_shot = builder.open();
        assert_eq!(
            one_shot.note_refusal(
                Some("proj-aaaa"),
                RefusedCommand::Forget,
                RefusalReason::Malformed,
            ),
            RefusalOutcome::Recorded,
        );
        let registry = Registry::load_or_create(&registry_path).unwrap();
        let owed = &registry.get("proj-aaaa").unwrap().marks_owed;
        assert_eq!(owed.len(), 1, "{owed:?}");
        owed[0].state_since
    };

    // Separate refusal and drain timestamps while staying within the
    // reconciliation settle window, so the record is not a sweep candidate.
    proto::testing::window(STAMP_GAP, "the drain's clock must move past the refusal's");

    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    tunel_cp::testing::drain_marks_once(&cp);

    let records = link.records("refused");
    assert_eq!(
        records.len(),
        1,
        "a refusal owed by a process that has since gone was never written by the daemon"
    );
    assert_eq!(records[0]["command"].as_str(), Some("forget"));
    assert_eq!(
        records[0]["state_since"].as_u64(),
        Some(refused_at),
        "the record was stamped when it was written rather than when the refusal happened"
    );
    assert!(
        proto::frame::now_ms().saturating_sub(refused_at) >= STAMP_GAP.as_millis() as u64,
        "this test's own gap between the refusal and the drain closed up"
    );
}

const STAMP_GAP: std::time::Duration = std::time::Duration::from_millis(400);

/// The daemon uses the lifecycle-mark queue for refusals too, so a refusal and
/// a later state transition are appended in their original order.
#[test]
fn a_refusal_and_a_lifecycle_mark_are_written_in_the_order_they_happened() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    {
        let one_shot = builder.open();
        assert_eq!(
            one_shot.note_refusal(
                Some("proj-aaaa"),
                RefusedCommand::Stop,
                RefusalReason::MissingField,
            ),
            RefusalOutcome::Recorded,
        );
    }
    {
        let mut registry = Registry::load_or_create(&registry_path).unwrap();
        registry
            .apply("proj-aaaa", &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap();
    }

    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    tunel_cp::testing::drain_marks_once(&cp);

    let subtypes: Vec<String> = trace_frames(&link)
        .into_iter()
        .filter_map(|(_, _, body)| body["subtype"].as_str().map(String::from))
        .collect();
    assert_eq!(
        subtypes,
        vec!["refused".to_string(), "stopped".to_string()],
        "the refusal and the stop that followed it did not reach the trace in that order"
    );
}

/// Validate the session id against the registry before selecting a trace
/// channel. Otherwise a refused frame could create a durable file under an
/// arbitrary id. Publish the refusal on server-selected `control` instead.
#[test]
fn a_refusal_naming_a_session_the_registry_does_not_hold_mints_no_channel() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let store_dir = builder.config().store_dir;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    assert_eq!(
        cp.note_refusal(
            Some("proj-nosuch"),
            RefusedCommand::Stop,
            RefusalReason::MissingField,
        ),
        RefusalOutcome::NoSuchSession,
    );

    // Check durable files before delivery so an accidental channel creation
    // is diagnosed even when the delivery assertion would also fail.
    let minted: Vec<String> = std::fs::read_dir(&store_dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains("nosuch"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        minted.is_empty(),
        "a device-supplied session id minted a trace channel: {minted:?}"
    );
    assert!(
        trace_frames(&link).is_empty(),
        "a refusal naming a session nothing holds was written into a trace anyway"
    );

    // Report `NoSuchSession` refusals on `control`, which all enrolled
    // devices subscribe to.
    let refusals = refusals_on_control(&link);
    assert_eq!(
        refusals.len(),
        1,
        "a refusal naming a session the registry does not hold told the operator nothing; \
         control frames seen: {:?}",
        control_frames(&link)
    );
    assert_eq!(refusals[0]["command"].as_str(), Some("stop"));
    assert_eq!(refusals[0]["because"].as_str(), Some("missing_field"));
}

/// A malformed launch has no session trace. Publish its refusal on the
/// server-selected `control` channel so enrolled devices can display it.
#[test]
fn a_refusal_that_names_no_session_is_published_on_control() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    let before = proto::frame::now_ms();
    assert_eq!(
        cp.note_refusal(None, RefusedCommand::Launch, RefusalReason::MissingField),
        RefusalOutcome::NoSession,
    );

    let refusals = refusals_on_control(&link);
    assert_eq!(
        refusals.len(),
        1,
        "a refusal with no session to write into told the operator nothing; control frames \
         seen: {:?}",
        control_frames(&link)
    );
    assert_eq!(
        refusals[0]["command"].as_str(),
        Some("launch"),
        "the published refusal does not say which command was refused"
    );
    assert_eq!(
        refusals[0]["because"].as_str(),
        Some("missing_field"),
        "the published refusal does not say why the command was refused"
    );

    assert!(trace_frames(&link).is_empty());
    let frame = control_refusal_frames(&link).remove(0);
    assert_eq!(frame.channel, "control");
    // Check the declared wire kind and round-trip the payload to prevent
    // publishing a refusal under a spelling the app does not parse.
    assert_eq!(frame.kind, proto::payload::REFUSED);
    let refusal = proto::payload::Refused::from_frame(&frame)
        .unwrap_or_else(|err| panic!("a refusal the app cannot read: {err}"));
    assert_eq!(refusal.command, "launch");
    assert_eq!(refusal.because, "missing_field");
    assert_eq!(
        Some(refusal.to_body()),
        frame.body,
        "the refusal on the wire is not what its own type writes"
    );
    assert_eq!(
        frame.model_id, None,
        "the published refusal named a session, and there was none to name"
    );
    assert!(
        frame.ts >= before && frame.ts <= proto::frame::now_ms(),
        "the published refusal is stamped with a time the refusal did not happen at"
    );
}

/// A boundary-refused launch has no session yet, so report it on `control`.
/// Omit the link message's `device_id`: the refusal describes the operation,
/// without identifying the sending device.
#[test]
fn a_refused_launch_reported_by_the_boundary_reaches_control() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Refused {
            device_id: "dev-phone-1".to_string(),
            command: RefusedCommand::Launch,
            reason: RefusalReason::MissingField,
            model_id: None,
            nonce: None,
        },
    )
    .unwrap();

    let refusals = refusals_on_control(&link);
    assert_eq!(
        refusals.len(),
        1,
        "a malformed launch the boundary refused reached the operator as nothing; control \
         frames seen: {:?}",
        control_frames(&link)
    );
    assert_eq!(refusals[0]["command"].as_str(), Some("launch"));
    assert_eq!(refusals[0]["because"].as_str(), Some("missing_field"));
    assert!(
        !serde_json::to_string(&control_refusal_frames(&link)[0])
            .unwrap()
            .contains("dev-phone-1"),
        "the published refusal names the device that sent the refused command"
    );
}

/// An unknown session id may be arbitrary sender text. A published refusal
/// must contain only closed command and reason words, without copying that id.
#[test]
fn a_published_refusal_carries_only_words_the_server_chose() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    assert_eq!(
        cp.note_refusal(
            Some("../../etc/passwd"),
            RefusedCommand::ApprovalResponse,
            RefusalReason::UnknownField,
        ),
        RefusalOutcome::NoSuchSession,
    );

    let refusals = refusals_on_control(&link);
    assert_eq!(refusals.len(), 1);
    let body = refusals[0].as_object().expect("an object");
    let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["because", "command"],
        "a published refusal grew a field; if it can hold text the refused frame supplied, \
         the session id it named is a sender's own bytes and this is the path they arrive on"
    );
    assert!(
        !serde_json::to_string(&control_refusal_frames(&link)[0])
            .unwrap()
            .contains("passwd"),
        "the session id a device supplied travelled to the phone on the refusal"
    );
    assert_eq!(
        serde_json::from_value::<RefusedCommand>(body["command"].clone()).unwrap(),
        RefusedCommand::ApprovalResponse
    );
    assert_eq!(
        serde_json::from_value::<RefusalReason>(body["because"].clone()).unwrap(),
        RefusalReason::UnknownField
    );
}

/// Only the daemon may append to `control`. A one-shot process has a
/// separate sequence cache and no dial loop, so its append could collide
/// with heartbeat sequences and never reach a device. Return `NotRecorded`.
#[test]
fn a_one_shot_control_plane_publishes_no_refusal_on_control() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let store_dir = builder.config().store_dir;
    let one_shot = builder.open();

    assert_eq!(
        one_shot.note_refusal(None, RefusedCommand::Launch, RefusalReason::MissingField),
        RefusalOutcome::NotRecorded,
    );

    let control_log = store_dir.join("control.jsonl");
    assert!(
        !control_log.exists(),
        "a one-shot control plane appended to the control channel the daemon also writes: {}",
        std::fs::read_to_string(&control_log).unwrap_or_default()
    );
}

/// The registry bounds queued refusal marks so malformed traffic cannot grow the
/// registry without limit and slow each heartbeat's registry parsing. It
/// discards the oldest marks for that session so new refusals can still be
/// recorded when the queue is full.
#[test]
fn refusals_cannot_grow_the_registry_without_bound() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);
    let one_shot = builder.open();

    for _ in 0..(tunel_cp::registry::MARKS_OWED_CAP + 5) {
        assert_eq!(
            one_shot.note_refusal(
                Some("proj-aaaa"),
                RefusedCommand::Notify,
                RefusalReason::WrongType,
            ),
            RefusalOutcome::Recorded,
        );
    }

    assert_eq!(
        Registry::load_or_create(&registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .len(),
        tunel_cp::registry::MARKS_OWED_CAP,
    );
}

/// Persist `MarkKind::Refused` so a crash before draining does not lose
/// the pending trace record. Registries written before refusal marks were
/// introduced must still load, including those without `marks_owed`.
#[test]
fn a_refusal_owed_survives_a_reload_of_the_registry() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);
    let one_shot: Arc<Cp> = builder.open();
    assert_eq!(
        one_shot.note_refusal(
            Some("proj-aaaa"),
            RefusedCommand::Resume,
            RefusalReason::UnknownAction,
        ),
        RefusalOutcome::Recorded,
    );
    drop(one_shot);

    let registry = Registry::load_or_create(&registry_path).unwrap();
    let owed = &registry.get("proj-aaaa").unwrap().marks_owed;
    assert_eq!(owed.len(), 1);
    assert_eq!(
        owed[0].mark,
        tunel_cp::lifecycle::MarkKind::Refused {
            command: RefusedCommand::Resume,
            because: RefusalReason::UnknownAction,
        },
        "the refusal did not survive being written to disk and read back"
    );
}

/// Control refusals name no session. Echo the request nonce so a device can
/// correlate its own pending request. Both boundary reports and the control
/// plane's `signed_command` path must supply it.
#[test]
fn a_refusal_published_on_control_carries_the_requests_nonce() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Refused {
            device_id: "dev-phone-1".to_string(),
            command: RefusedCommand::LaunchModels,
            reason: RefusalReason::Stale,
            model_id: None,
            nonce: Some("0a1b2c3d".to_string()),
        },
    )
    .unwrap();

    // The envelope names no session, forcing this stale refusal onto `control`.
    let six_minutes_ago = proto::frame::now_ms() - 6 * 60 * 1000;
    let mut msg = inbound_compact("proj-aaaa", "e5f60718", six_minutes_ago);
    if let proto::link::TunToCp::Inbound { frame, .. } = &mut msg {
        frame.model_id = None;
    }
    tunel_cp::testing::deliver(&cp, msg).unwrap();

    let refusals = refusals_on_control(&link);
    assert_eq!(
        refusals.len(),
        2,
        "control frames seen: {:?}",
        control_frames(&link)
    );
    assert_eq!(refusals[0]["command"].as_str(), Some("launch_models"));
    assert_eq!(
        refusals[0]["nonce"].as_str(),
        Some("0a1b2c3d"),
        "the boundary's refusal lost the nonce on its way to the phone"
    );
    assert_eq!(refusals[1]["command"].as_str(), Some("compact"));
    assert_eq!(refusals[1]["because"].as_str(), Some("stale"));
    assert_eq!(
        refusals[1]["nonce"].as_str(),
        Some("e5f60718"),
        "the control plane's own refusal did not carry the nonce it read"
    );
}

/// Omit the envelope's session id so every kind publishes its refusal on
/// `control`, using the placeholder-signature fixture from [`inbound_compact`].
fn inbound_signed(kind: &str, payload: &serde_json::Value) -> proto::link::TunToCp {
    let mut msg = inbound_compact("proj-aaaa", "unused", 0);
    if let proto::link::TunToCp::Inbound { frame, .. } = &mut msg {
        frame.kind = kind.to_string();
        frame.model_id = None;
        frame.body = Some(serde_json::json!({ "payload": payload.to_string(), "sig": "x" }));
    }
    msg
}

/// The helper counts by acknowledgement kind because a previous command's
/// worker can finish during a later iteration and emit an unrelated
/// acknowledgement.
fn acks_sent(link: &tunel_cp::testing::CollectedLink, ack: &str) -> usize {
    link.sent()
        .into_iter()
        .filter(|m| matches!(m, proto::link::CpToTun::Deliver { frame, .. } if frame.kind == ack))
        .count()
}

/// Enforce empty-nonce refusal in the control plane as well as at the
/// boundary, because the local link does not authenticate commands. Require
/// `malformed`, no echoed nonce and no acknowledgement of execution.
#[test]
fn the_control_plane_refuses_an_empty_nonce_for_every_kind_that_reaches_it() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    for (kind, ack) in [
        ("stop", "stop_ack"),
        ("compact", "compact_ack"),
        ("set_harness_model", "harness_model_ack"),
        ("approval_response", "approval_ack"),
        ("launch", "launch_ack"),
        ("resume", "resume_ack"),
        ("forget", "forget_ack"),
        ("forget_many", "forget_many_ack"),
        ("cancel_native", "cancel_native_ack"),
    ] {
        let mut payload = signed_payloads::minimal(kind);
        payload["nonce"] = serde_json::json!("");
        let refusals_before = refusals_on_control(&link).len();
        let acks_before = acks_sent(&link, ack);
        tunel_cp::testing::deliver(&cp, inbound_signed(kind, &payload)).unwrap();

        let refusals = refusals_on_control(&link);
        assert_eq!(
            refusals.len(),
            refusals_before + 1,
            "{kind} with an empty nonce: control frames seen: {:?}",
            control_frames(&link)
        );
        let refusal = refusals.last().unwrap();
        assert_eq!(refusal["command"].as_str(), Some(kind));
        assert_eq!(refusal["because"].as_str(), Some("malformed"), "{refusal}");
        assert!(
            refusal.get("nonce").is_none_or(serde_json::Value::is_null),
            "{kind}'s refusal carried a nonce: {refusal}"
        );
        assert_eq!(
            acks_sent(&link, ack),
            acks_before,
            "{kind} with an empty nonce was acknowledged: {:?}",
            control_frames(&link)
        );

        payload["nonce"] = serde_json::json!(format!("n-{kind}"));
        let refusals_before = refusals_on_control(&link).len();
        tunel_cp::testing::deliver(&cp, inbound_signed(kind, &payload)).unwrap();
        assert!(
            !refusals_on_control(&link)[refusals_before..]
                .iter()
                .any(|r| r["because"].as_str() == Some("malformed")),
            "{kind} with a nonce was still refused as malformed, so the empty nonce was not what refused it: {:?}",
            control_frames(&link)
        );
    }
}

/// Refuse unknown forwarded kinds to the requesting device by nonce, so the
/// app need not reach its deadline. Unsigned requests carry the nonce in the
/// body, whereas signed requests carry it inside the signed payload.
#[test]
fn a_forwarded_kind_with_no_handler_is_refused_by_its_nonce() {
    let signed = proto::identity::signed_body(
        &proto::identity::Keys::generate(),
        &serde_json::json!({
            "action": "no_handler_here",
            "nonce": "n-signed",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    for (body, nonce) in [
        (serde_json::json!({ "nonce": "n-plain" }), "n-plain"),
        (signed, "n-signed"),
    ] {
        let cp = CpBuilder::new_temp_collecting();
        tunel_cp::testing::deliver_and_settle(
            &cp.cp,
            "asking-phone",
            proto::frame::Frame {
                v: proto::frame::PROTO_V,
                channel: "control".into(),
                model_id: None,
                seq: 0,
                ts: 1,
                kind: "no_handler_here".into(),
                content_type: "application/json".into(),
                body: Some(body),
                blob_ref: None,
                part: None,
                parts: None,
            },
        );
        let refused: Vec<(String, String, String)> = cp
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                proto::link::CpToTun::Direct { device_id, frame }
                    if frame.kind == proto::payload::REQUEST_REFUSED =>
                {
                    let body =
                        proto::payload::RequestRefused::from_body(frame.body.as_ref()?).ok()?;
                    Some((device_id, body.command, body.nonce))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            refused,
            [(
                "asking-phone".to_string(),
                "no_handler_here".to_string(),
                nonce.to_string()
            )],
            "the link carried {:?}",
            cp.sent()
        );
    }
}
