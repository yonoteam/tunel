use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;

use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::message_journal::{MessageDirection, MessageDraft, MessageJournal};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::CpBuilder;

struct TestLauncher;

impl ResidentLauncher for TestLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

fn record(model_id: &str, name: &str, workspace: &Path) -> ResidentRecord {
    ResidentRecord {
        model_id: model_id.into(),
        unit: format!("unit-{model_id}"),
        dir: workspace.into(),
        mandate_path: workspace.join("agents/mandate.md"),
        session_id: Some(format!("session-{model_id}")),
        state: ResidentState::Running,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 1,
        state_since: 1,
        legacy_declared_at: None,
        marks_owed: Vec::new(),
        imported_through: None,
        import_owed: None,
        harness: proto::harness::Harness::ClaudeCode,
        last_seen_turn_id: None,
        harness_model: None,
        provider: None,
        name: name.into(),
        parent_id: None,
        origin: proto::payload::ResidentOrigin::Operator,
        capabilities: proto::payload::ResidentCapabilities {
            coordinator: false,
            can_spawn: false,
        },
        execution: Default::default(),
    }
}

#[test]
fn startup_repairs_both_missing_message_projections_without_resending_text() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record("coordinator", "Planner", dir.path()))
        .unwrap();
    registry
        .insert(record("worker", "Implementer", dir.path()))
        .unwrap();
    drop(registry);

    let mut journal = MessageJournal::open(&cfg.store_dir).unwrap();
    let message = journal
        .append_pending(MessageDraft {
            exchange_id: "exchange-recovery-1".into(),
            sender_id: "coordinator".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms: proto::frame::now_ms(),
            text: "Inspect the parser failure.".into(),
            native_context: None,
        })
        .unwrap();
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            tunel_cp::message_journal::MessageOutcome::TransportAccepted,
            message.created_at_ms + 1,
        )
        .unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            tunel_cp::message_journal::MessageOutcome::HarnessAccepted,
            message.created_at_ms + 2,
        )
        .unwrap();
    drop(journal);

    // Simulate a crash after the correlated harness outcome but before either trace
    // projection. Recovery must append every durable stage without dispatching text. Its data
    // carries no dispatch token or send operation.
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    let mut coordinator = tunel_cp::testing::connect_shim(&cp, "coordinator");
    let mut worker = tunel_cp::testing::connect_shim(&cp, "worker");
    for stream in [&mut coordinator, &mut worker] {
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(100)))
            .unwrap();
        let mut line = String::new();
        let error = std::io::BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .expect_err("recovery repairs trace views but never replays message text");
        assert!(matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
    }
    drop(coordinator);
    drop(worker);
    drop(cp);

    let journal_path = MessageJournal::path_under_store(&cfg.store_dir);
    let journal_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(journal_path).unwrap()).unwrap();
    let projection_secret = journal_json["messages"][0]["projection_secret"]
        .as_str()
        .unwrap();
    assert_eq!(projection_secret.len(), 64);
    let mut projection_ids = std::collections::HashSet::new();
    let store = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    for participant in ["coordinator", "worker"] {
        let frames = store
            .range(&format!("trace/{participant}"), 0, u64::MAX)
            .unwrap();
        assert_eq!(frames.len(), 3, "missing or duplicate {participant} stages");
        let bodies = frames
            .iter()
            .map(|frame| frame.body.as_ref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bodies[0]["stage"], "pending");
        assert_eq!(bodies[1]["stage"], "transport-accepted");
        assert_eq!(bodies[2]["stage"], "harness-accepted");
        for body in bodies {
            assert_eq!(body["subtype"], "coordinator_message");
            assert_eq!(body["message_id"], message.message_id);
            assert_eq!(body["exchange_id"], "exchange-recovery-1");
            assert_eq!(body["sender_id"], "coordinator");
            assert_eq!(body["sender_name"], "Planner");
            assert_eq!(body["recipient_id"], "worker");
            assert_eq!(body["recipient_name"], "Implementer");
            assert_eq!(body["direction"], "coordinator-to-resident");
            assert_eq!(body["text"], "Inspect the parser failure.");
            assert!(body["projection_id"].as_str().is_some());
            assert_eq!(body["participant_id"], participant);
            assert!(projection_ids.insert(body["projection_id"].as_str().unwrap().to_owned()));
            assert!(!body.to_string().contains(projection_secret));
            assert_eq!(body["coordinator_origin"]["version"], 1);
        }
    }
    assert_eq!(projection_ids.len(), 6);
}

#[test]
fn recovery_projects_only_the_survivor_after_a_retirement_tombstone() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record("coordinator", "Planner", dir.path()))
        .unwrap();
    registry
        .insert(record("worker", "Implementer", dir.path()))
        .unwrap();
    registry.remove("worker").unwrap();
    drop(registry);

    let mut journal = MessageJournal::open(&cfg.store_dir).unwrap();
    journal
        .append_pending(MessageDraft {
            exchange_id: "exchange-retiring-1".into(),
            sender_id: "coordinator".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms: proto::frame::now_ms(),
            text: "Do not recreate the forgotten trace.".into(),
            native_context: None,
        })
        .unwrap();
    drop(journal);
    tunel_cp::retirement::RetirementStore::open(&cfg.store_dir)
        .unwrap()
        .begin_retirement("worker", proto::frame::now_ms())
        .unwrap();

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    drop(cp);
    let store = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    let surviving = store.range("trace/coordinator", 0, u64::MAX).unwrap();
    assert_eq!(surviving.len(), 2);
    assert!(surviving.iter().any(|frame| {
        frame.body.as_ref().is_some_and(|body| {
            body["subtype"] == "coordinator_message" && body["stage"] == "pending"
        })
    }));
    assert!(surviving.iter().any(|frame| {
        frame.body.as_ref().is_some_and(|body| {
            body["subtype"] == "coordinator_message" && body["stage"] == "unknown"
        })
    }));
    assert!(store.range("trace/worker", 0, u64::MAX).unwrap().is_empty());
    let registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    assert!(registry.get("worker").is_none());
}

#[test]
fn recovery_does_not_trust_a_structural_trace_marker_without_its_receipt_id() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record("coordinator", "Planner", dir.path()))
        .unwrap();
    registry
        .insert(record("worker", "Implementer", dir.path()))
        .unwrap();
    drop(registry);
    let mut journal = MessageJournal::open(&cfg.store_dir).unwrap();
    let message = journal
        .append_pending(MessageDraft {
            exchange_id: "exchange-partial-1".into(),
            sender_id: "coordinator".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms: proto::frame::now_ms(),
            text: "Repair without duplicating the sender projection.".into(),
            native_context: None,
        })
        .unwrap();
    drop(journal);

    // This structural marker lacks the secret-derived projection id, so it cannot satisfy a
    // journal receipt. Recovery must append both authoritative projections without dispatching
    // text.
    let trace = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    trace
        .append(proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "trace/coordinator".into(),
            model_id: Some("coordinator".into()),
            seq: 0,
            ts: message.created_at_ms,
            kind: "trace".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "type":"tunel",
                "subtype":"coordinator_message",
                "message_id":message.message_id,
                "exchange_id":"exchange-partial-1",
                "sender_id":"coordinator",
                "sender_name":"Planner",
                "recipient_id":"worker",
                "recipient_name":"Implementer",
                "direction":"coordinator-to-resident",
                "timestamp_ms":message.created_at_ms,
                "text":"Repair without duplicating the sender projection.",
                "stage":"pending",
                "coordinator_origin":{
                    "version":1,
                    "coordinator_id":"coordinator",
                    "coordinator_name":"Planner"
                }
            })),
            blob_ref: None,
            part: None,
            parts: None,
        })
        .unwrap();
    drop(trace);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    drop(cp);
    let trace = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    for (participant, expected_frames) in [("coordinator", 2), ("worker", 1)] {
        let frames = trace
            .range(&format!("trace/{participant}"), 0, u64::MAX)
            .unwrap();
        assert_eq!(
            frames.len(),
            expected_frames,
            "duplicate/missing {participant} projection"
        );
        assert_eq!(
            frames[0].body.as_ref().unwrap()["message_id"],
            message.message_id
        );
    }
    let journal = MessageJournal::open(&cfg.store_dir).unwrap();
    let persisted = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(persisted.projection_receipts.len(), 2);
}

#[test]
fn recovery_deduplicates_an_authoritative_append_that_lost_its_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = CpBuilder::new(dir.path()).config();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(record("coordinator", "Planner", dir.path()))
        .unwrap();
    registry
        .insert(record("worker", "Implementer", dir.path()))
        .unwrap();
    drop(registry);
    let mut journal = MessageJournal::open(&cfg.store_dir).unwrap();
    let message = journal
        .append_pending(MessageDraft {
            exchange_id: "exchange-authenticated-partial-1".into(),
            sender_id: "coordinator".into(),
            sender_name: "Planner".into(),
            recipient_id: "worker".into(),
            recipient_name: "Implementer".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms: proto::frame::now_ms(),
            text: "Append once, receipt after.".into(),
            native_context: None,
        })
        .unwrap();
    let projection = journal
        .projection_work()
        .unwrap()
        .into_iter()
        .find(|projection| projection.participant_id == "coordinator")
        .unwrap();
    drop(journal);

    // Simulate a crash after the authoritative trace append but before its participant
    // receipt. The secret-derived projection id permits deduplication without trusting
    // structural resident content.
    let trace = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    trace
        .append(proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "trace/coordinator".into(),
            model_id: Some("coordinator".into()),
            seq: 0,
            ts: projection.timestamp_ms,
            kind: "trace".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "type":"tunel",
                "subtype":"coordinator_message",
                "participant_id":projection.participant_id,
                "projection_id":projection.projection_id,
                "message_id":projection.message_id,
                "exchange_id":projection.exchange_id,
                "sender_id":projection.sender_id,
                "sender_name":projection.sender_name,
                "recipient_id":projection.recipient_id,
                "recipient_name":projection.recipient_name,
                "direction":"coordinator-to-resident",
                "timestamp_ms":projection.timestamp_ms,
                "text":projection.text,
                "stage":"pending",
                "coordinator_origin":{
                    "version":1,
                    "coordinator_id":"coordinator",
                    "coordinator_name":"Planner"
                }
            })),
            blob_ref: None,
            part: None,
            parts: None,
        })
        .unwrap();
    drop(trace);

    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(TestLauncher))
        .bind();
    drop(cp);
    let trace = TraceStore::open(&cfg.store_dir, tunel_cp::store::DEFAULT_TRACE_CAP_BYTES).unwrap();
    let coordinator = trace.range("trace/coordinator", 0, u64::MAX).unwrap();
    let worker = trace.range("trace/worker", 0, u64::MAX).unwrap();
    assert_eq!(coordinator.len(), 1);
    assert_eq!(worker.len(), 1);
    assert_eq!(
        coordinator[0].body.as_ref().unwrap()["projection_id"],
        projection.projection_id
    );
    let journal = MessageJournal::open(&cfg.store_dir).unwrap();
    let persisted = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(persisted.projection_receipts.len(), 2);
}
