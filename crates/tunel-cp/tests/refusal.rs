//! A command that was refused becomes a record in the trace.
//!
//! The trace is the account of a session's life, so a command refused *at* a
//! session is something that happened to it — not a banner that fades, and not
//! a server log nobody reads. These tests pin the mechanism that puts it there:
//! the obligation is written under the registry file lock by whichever control
//! plane process performed the refusal, and the daemon alone pays it into the
//! trace. That is the same shape the lifecycle marks use, deliberately reusing
//! the same queue rather than standing a second one beside it.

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

/// Reports every unit gone, so nothing this file does can be undone by a
/// reconciliation pass deciding a record's resident is still alive.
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

/// Every `trace` frame the link carried, as `(channel, seq, body)`, oldest
/// first. Sequences are read from the frames themselves rather than assumed,
/// because where a refusal lands in the conversation is the whole point of
/// writing it into the trace at all.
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

/// Every frame the link carried on `control`, as `(kind, body)`, oldest first
/// — for a failure message that says what *did* arrive rather than only that
/// the expected thing did not.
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

/// The whole `refused` frames on `control`, envelope included: which channel a
/// refusal travelled on, and whether it named a session, are the properties
/// decision 9 turns on, and neither is in the body.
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

/// The bodies of those frames, oldest first.
fn refusals_on_control(link: &tunel_cp::testing::CollectedLink) -> Vec<serde_json::Value> {
    control_refusal_frames(link)
        .into_iter()
        .map(|f| f.body.unwrap_or(serde_json::Value::Null))
        .collect()
}

// ---------------------------------------------------------------------------
// Freshness and single use, on this side of the link.
//
// `tunneld` runs the same two checks at the trust boundary. This is the second
// enforcer and neither is optional: the link a frame arrives here on is a
// loopback socket with no authentication of its own, so a control plane that
// trusted what came across it would be one misconfigured listener away from
// having no freshness check at all — which is the same reason the strict parse
// is run twice.
// ---------------------------------------------------------------------------

/// A signed `compact` as the boundary forwards one — the body is what `tunneld`
/// has already verified, which is why the signature here is a placeholder.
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

/// An app older than the field signs no `issued_at`, and the zero it leaves is
/// a claim about time that cannot be checked at all. Refused here as well as at
/// the boundary, and under the same word as a command signed too long ago —
/// this end is not the one that could tell the operator anything more. It was
/// carried for one release so that the server and the app could be deployed in
/// either order; that release has shipped.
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

    // The identical bytes, as a capture of the first would be.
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

/// The property an in-process set cannot have: a deploy restarts this daemon,
/// and a payload captured before one must not become usable again after it.
///
/// The second control plane is opened over the **same store directory**, which
/// is where the log lives, and it is what a restart preserves. It binds its own
/// adapter and tunnel sockets rather than reusing the first's: a `Cp` handed to
/// a worker thread outlives the handle a test holds, so the singleton guard on
/// one path cannot be depended on to have been released by the time the next
/// line runs — and what this is measuring is the log on disk, not the socket
/// beside it.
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

/// The decision this exists for: a refusal is drawn into the trace the way a
/// lifecycle mark is, saying what was refused and why.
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

    // The refusal is filed against the session it was aimed at, so it reads in
    // that conversation and not in some other one.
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

/// Nothing a refused frame supplied may ride the record. The refusal's own
/// vocabulary is closed at both ends — every word in the record parses back
/// into the enums the boundary chose from — and the record carries no free-text
/// field at all for anything else to hide in.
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
    // Every word round-trips into the closed set it came from, so nothing a
    // sender chose can be sitting in either of them.
    assert_eq!(
        serde_json::from_value::<RefusedCommand>(body["command"].clone()).unwrap(),
        RefusedCommand::ApprovalResponse
    );
    assert_eq!(
        serde_json::from_value::<RefusalReason>(body["because"].clone()).unwrap(),
        RefusalReason::UnknownField
    );
}

/// A refusal belongs where it happened in the conversation, so it is appended
/// to the session's channel in its turn rather than filed at the end or at the
/// front.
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

/// The 14 August shape, driven at its own guarantee: the obligation is written
/// under the registry file lock by whichever process refused, and **only** the
/// daemon writes the trace. A one-shot control plane has no dial loop and its
/// own per-process sequence cache, so a record written from one collides on
/// sequence and is never delivered live.
///
/// The stamp is the part worth watching. The record must say when the refusal
/// happened, not when somebody got round to writing it.
#[test]
fn a_refusal_from_a_process_that_cannot_write_the_trace_is_paid_by_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(GoneLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    let refused_at = {
        // `Cp::open`, exactly as every one-shot CLI command builds one: no
        // singleton claim, no adapter listener, and therefore no business
        // writing a trace channel the daemon also writes.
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

    // A gap the drain's own clock cannot be mistaken for, and well inside the
    // reconciliation settle window, so this record is not a sweep candidate.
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

/// How far apart the refusal and the drain that writes it are held.
const STAMP_GAP: std::time::Duration = std::time::Duration::from_millis(400);

/// One queue, so one order. A refusal and a lifecycle mark owed by the same
/// record are written in the order they were incurred — which is why the
/// refusal rides the marks queue rather than a second one beside it, where the
/// account of a session could come out of sequence with itself.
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

/// A session id a device supplied is resolved against the registry and never
/// trusted. Writing to `trace/<whatever arrived>` would let a malformed frame
/// mint a channel — a durable file, on the operator's disk, named by whoever
/// sent the frame that was refused. The refusal is still told, on `control`,
/// which is a channel this server named.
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

    // The durable half first, and deliberately: a channel file is what
    // survives, and a check on it that only ever runs after the delivery check
    // has failed is a check nothing has ever exercised.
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

    // Homeless, not silent. The operator hears about it on the one channel
    // every enrolled device is subscribed to.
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

/// The decision this exists for: a refusal with no session to write into — a
/// malformed `launch` is the ordinary case — is the one most worth seeing, and
/// used to be the one nothing recorded. It has no trace channel to ride, so it
/// rides `control`, which every enrolled device is subscribed to and which this
/// server named rather than a sender.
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

    // It is on `control`, and no trace channel was written or minted for it.
    assert!(trace_frames(&link).is_empty());
    let frame = control_refusal_frames(&link).remove(0);
    assert_eq!(frame.channel, "control");
    // And it is the shape the app parses, read back the way a device reads it.
    // The kind is the constant the type declares, so a refusal cannot be
    // published under a spelling nothing on the phone listens for.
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

/// The ordinary case, end to end through the link message it really arrives
/// on: `tunneld` refuses a malformed `launch` at the boundary and reports it,
/// and a launch names no session because it has none yet. The operator hears
/// about it on `control`.
///
/// The device that sent it is dropped here as it is dropped from a trace
/// record — the link message carries `device_id`, and a note says what happened
/// to the session, not who did it.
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

/// Nothing a refused frame supplied may ride the published refusal either. A
/// homeless refusal is the one whose session id is most likely to be a sender's
/// invention — the id resolved against nothing — so the frame carries the two
/// closed words and no field for that id to travel in.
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
    // Every word round-trips into the closed set it came from, so nothing a
    // sender chose can be sitting in either of them.
    assert_eq!(
        serde_json::from_value::<RefusedCommand>(body["command"].clone()).unwrap(),
        RefusedCommand::ApprovalResponse
    );
    assert_eq!(
        serde_json::from_value::<RefusalReason>(body["because"].clone()).unwrap(),
        RefusalReason::UnknownField
    );
}

/// One writer per channel, and `control` is a channel the daemon writes on
/// every heartbeat. A one-shot control plane holds its own per-process sequence
/// cache and no dial loop, so a refusal published from one would collide on
/// sequence with the daemon's own control frames and be delivered to nobody. It
/// publishes nothing and says nothing was recorded, rather than appearing to
/// have told the operator.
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

/// The queue a refusal rides is bounded, and refusals are bounded by it. A
/// device that sends malformed frames faster than the daemon drains them can
/// cost the operator the oldest notes about that session; it cannot cost them
/// the registry file, which is reparsed on every heartbeat tick.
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

/// The obligation is durable, so a control plane that dies between the refusal
/// and the drain still owes the record — and a registry written by an older
/// build, which knew nothing of refusals, still loads.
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

/// A refusal published on `control` names no session, so the phone holding an
/// ask could not tell its own from another device's — unless it carries the
/// nonce of the command that was refused. Both enforcers fill it: the boundary
/// reports it on the link, and this side's own `signed_command` reads it from
/// the payload it parsed.
#[test]
fn a_refusal_published_on_control_carries_the_requests_nonce() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(GoneLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    // The boundary's refusal, reported with the nonce it read.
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

    // This side's own refusal: a stale signed command naming no session.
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

/// A signed command as the boundary forwards one, kinded `kind`, carrying
/// `payload` — built like [`inbound_compact`], with no session named on the
/// envelope so a refusal is published on `control` for every kind alike.
fn inbound_signed(kind: &str, payload: &serde_json::Value) -> proto::link::TunToCp {
    let mut msg = inbound_compact("proj-aaaa", "unused", 0);
    if let proto::link::TunToCp::Inbound { frame, .. } = &mut msg {
        frame.kind = kind.to_string();
        frame.model_id = None;
        frame.body = Some(serde_json::json!({ "payload": payload.to_string(), "sig": "x" }));
    }
    msg
}

/// How many acknowledgements of kind `ack` the link has carried so far.
///
/// Counted per kind rather than in total: a command carried out in an earlier
/// iteration acknowledges from a worker, whenever that finishes, and its
/// acknowledgement is a different kind from the one being asked about.
fn acks_sent(link: &tunel_cp::testing::CollectedLink, ack: &str) -> usize {
    link.sent()
        .into_iter()
        .filter(|m| matches!(m, proto::link::CpToTun::Deliver { frame, .. } if frame.kind == ack))
        .count()
}

/// The second enforcer refuses an empty nonce on its own, as the boundary
/// does: the link a frame arrives on carries no authentication, so this side
/// cannot rely on `tunneld` having refused it. Malformed, with no nonce on the
/// refusal, and the command is not carried out.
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

/// A kind `tunneld` forwarded that this daemon has no handler for used to be
/// dropped with no answer, no record and no log, leaving the phone waiting
/// out its deadline. It is refused to the device that sent it, correlated by
/// the nonce it carries: in the body for an unsigned command, and inside the
/// signed payload for a signed one, which is where a signed command's nonce
/// is.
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
