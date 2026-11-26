use std::path::Path;
use std::sync::Arc;

use proto::frame::{now_ms, Frame, PROTO_V};
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::scratch_dir;

struct NeverLaunches;

impl ResidentLauncher for NeverLaunches {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("retirement cannot launch a resident")
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("retirement cannot stop resident {unit}")
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("no test process uses {unit}"))
    }
}

struct Fixture {
    _scratch: tempfile::TempDir,
    cfg: CpConfig,
    cp: Arc<Cp>,
}

fn config(scratch: &tempfile::TempDir) -> CpConfig {
    let builder =
        tunel_cp::testing::CpBuilder::new(scratch.path()).launcher(Arc::new(NeverLaunches));
    let mut cfg = builder.config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    cfg
}

fn register(
    cfg: &CpConfig,
    model_id: &str,
    state: ResidentState,
    parent_id: Option<&str>,
    dir: &Path,
) {
    std::fs::create_dir_all(dir).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.into(),
            unit: tunel_cp::launcher::unit_for(model_id),
            dir: dir.into(),
            mandate_path: dir.join("mandate.md"),
            session_id: None,
            state,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: now_ms(),
            state_since: now_ms(),
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: model_id.into(),
            parent_id: parent_id.map(str::to_string),
            origin: if parent_id.is_some() {
                proto::payload::ResidentOrigin::TunelSpawned
            } else {
                proto::payload::ResidentOrigin::Operator
            },
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
}

fn bind(scratch: tempfile::TempDir, cfg: CpConfig) -> Fixture {
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(NeverLaunches)).unwrap());
    Fixture {
        _scratch: scratch,
        cfg,
        cp,
    }
}

fn signed_control(model_id: &str, kind: &str, payload: serde_json::Value) -> proto::link::TunToCp {
    let mut payload = payload;
    payload["action"] = serde_json::Value::String(kind.to_string());
    if kind != "forget_many" {
        payload["model_id"] = serde_json::Value::String(model_id.to_string());
    }
    payload["issued_at"] = serde_json::json!(now_ms());
    proto::link::TunToCp::Inbound {
        device_id: "phone-a".into(),
        frame: Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.into()),
            seq: 0,
            ts: now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({
                "payload": payload.to_string(),
                "sig": "verified-upstream"
            })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

fn ack_frames(fixture: &Fixture) -> Vec<Frame> {
    TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .range("control", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter(|frame| frame.kind == proto::payload::FORGET_MANY_ACK)
        .collect()
}

fn record_trace(fixture: &Fixture, model_id: &str) {
    tunel_cp::testing::record_trace(
        &fixture.cp,
        model_id,
        serde_json::json!({"type":"assistant","text":"still here"}),
    )
    .unwrap();
}

fn deliver_many(fixture: &Fixture, model_ids: Vec<&str>, nonce: &str) {
    tunel_cp::testing::deliver(
        &fixture.cp,
        signed_control(
            "bulk-origin",
            "forget_many",
            serde_json::json!({"model_ids":model_ids,"nonce":nonce}),
        ),
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&fixture.cp));
}

fn has_trace(fixture: &Fixture, model_id: &str) -> bool {
    TraceStore::open(&fixture.cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(&format!("trace/{model_id}"))
        .exists()
}

#[test]
fn bulk_retirement_is_sequential_deduplicated_ordered_and_preserves_workspaces() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let work = scratch.path().join("work");
    let good_dir = work.join("good");
    let live_dir = work.join("live");
    let parent_dir = work.join("parent");
    let child_dir = parent_dir.join("child");
    register(&cfg, "good", ResidentState::Stopped, None, &good_dir);
    register(&cfg, "live", ResidentState::Running, None, &live_dir);
    register(&cfg, "parent", ResidentState::Stopped, None, &parent_dir);
    register(
        &cfg,
        "child",
        ResidentState::Stopped,
        Some("parent"),
        &child_dir,
    );
    for dir in [&good_dir, &live_dir, &parent_dir, &child_dir] {
        std::fs::write(dir.join("sentinel.txt"), "workspace stays").unwrap();
    }
    let fixture = bind(scratch, cfg);
    for id in ["good", "live", "parent", "child"] {
        record_trace(&fixture, id);
    }

    deliver_many(
        &fixture,
        vec!["live", "good", "parent", "child", "good"],
        "bulk-one",
    );

    let acks = ack_frames(&fixture);
    assert_eq!(acks.len(), 1, "one signed request must produce one ack");
    assert_eq!(
        acks[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce": "bulk-one",
            "results": [
                {"model_id":"live","result":"running"},
                {"model_id":"good","result":"forgotten"},
                {"model_id":"parent","result":"forgotten"},
                {"model_id":"child","result":"forgotten"}
            ]
        }),
        "a parent named before its child is reached after it, and answered in request order"
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get("live").is_some());
    assert!(registry.get("parent").is_none());
    assert!(registry.get("good").is_none());
    assert!(registry.get("child").is_none());
    assert!(!has_trace(&fixture, "good"));
    assert!(!has_trace(&fixture, "child"));
    assert!(!has_trace(&fixture, "parent"));
    assert!(has_trace(&fixture, "live"));
    for dir in [&good_dir, &live_dir, &parent_dir, &child_dir] {
        assert_eq!(
            std::fs::read_to_string(dir.join("sentinel.txt")).unwrap(),
            "workspace stays"
        );
    }
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn duplicate_only_bulk_retirement_is_refused_without_touching_its_target() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let work = scratch.path().join("work");
    let target_dir = work.join("target");
    register(&cfg, "target", ResidentState::Stopped, None, &target_dir);
    std::fs::write(target_dir.join("sentinel.txt"), "preserve").unwrap();
    let fixture = bind(scratch, cfg);
    record_trace(&fixture, "target");

    deliver_many(
        &fixture,
        vec!["target", "target", "target"],
        "duplicates-only",
    );

    let acks = ack_frames(&fixture);
    assert_eq!(acks.len(), 1);
    assert_eq!(
        acks[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce": "duplicates-only",
            "results": [{"model_id":"target","result":"duplicate-only"}]
        })
    );
    assert!(Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get("target")
        .is_some());
    assert!(has_trace(&fixture, "target"));
    assert_eq!(
        std::fs::read_to_string(target_dir.join("sentinel.txt")).unwrap(),
        "preserve"
    );
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn replaying_a_bulk_nonce_cannot_retire_a_different_record() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let work = scratch.path().join("work");
    let first_dir = work.join("first");
    let second_dir = work.join("second");
    register(&cfg, "first", ResidentState::Stopped, None, &first_dir);
    register(&cfg, "second", ResidentState::Stopped, None, &second_dir);
    std::fs::write(first_dir.join("sentinel.txt"), "first stays").unwrap();
    std::fs::write(second_dir.join("sentinel.txt"), "second stays").unwrap();
    let fixture = bind(scratch, cfg);
    record_trace(&fixture, "first");
    record_trace(&fixture, "second");

    deliver_many(&fixture, vec!["first"], "bulk-replay");
    deliver_many(&fixture, vec!["second"], "bulk-replay");

    let acks = ack_frames(&fixture);
    assert_eq!(
        acks.len(),
        1,
        "the spent nonce must not produce a second ack"
    );
    assert_eq!(
        acks[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce":"bulk-replay",
            "results":[{"model_id":"first","result":"forgotten"}]
        })
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get("first").is_none());
    assert!(registry.get("second").is_some());
    assert!(!has_trace(&fixture, "first"));
    assert!(has_trace(&fixture, "second"));
    assert_eq!(
        std::fs::read_to_string(second_dir.join("sentinel.txt")).unwrap(),
        "second stays"
    );
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn one_request_retires_a_stopped_tree_named_root_first_and_keeps_every_directory() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let work = scratch.path().join("work");
    let root_dir = work.join("root");
    let a_dir = root_dir.join("a");
    let b_dir = root_dir.join("b");
    let leaf_dir = a_dir.join("leaf");
    register(&cfg, "root", ResidentState::Stopped, None, &root_dir);
    register(&cfg, "a", ResidentState::Stopped, Some("root"), &a_dir);
    register(&cfg, "b", ResidentState::Stopped, Some("root"), &b_dir);
    register(&cfg, "leaf", ResidentState::Stopped, Some("a"), &leaf_dir);
    for dir in [&root_dir, &a_dir, &b_dir, &leaf_dir] {
        std::fs::write(dir.join("sentinel.txt"), "workspace stays").unwrap();
    }
    let fixture = bind(scratch, cfg);
    for id in ["root", "a", "b", "leaf"] {
        record_trace(&fixture, id);
    }

    // Send ancestors before their descendants to exercise server-side removal ordering.
    deliver_many(&fixture, vec!["root", "a", "leaf", "b"], "tree");

    let acks = ack_frames(&fixture);
    assert_eq!(acks.len(), 1);
    assert_eq!(
        acks[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce": "tree",
            "results": [
                {"model_id":"root","result":"forgotten"},
                {"model_id":"a","result":"forgotten"},
                {"model_id":"leaf","result":"forgotten"},
                {"model_id":"b","result":"forgotten"}
            ]
        })
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    for id in ["root", "a", "b", "leaf"] {
        assert!(registry.get(id).is_none(), "{id} survived");
        assert!(!has_trace(&fixture, id), "{id} trace survived");
    }
    for dir in [&root_dir, &a_dir, &b_dir, &leaf_dir] {
        assert_eq!(
            std::fs::read_to_string(dir.join("sentinel.txt")).unwrap(),
            "workspace stays",
            "a removal touched {}",
            dir.display()
        );
    }
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn bulk_retirement_never_cascades_to_a_descendant_the_request_omits() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let parent_dir = scratch.path().join("work/parent");
    let named_dir = parent_dir.join("named");
    let omitted_dir = parent_dir.join("omitted");
    register(&cfg, "parent", ResidentState::Stopped, None, &parent_dir);
    register(
        &cfg,
        "named",
        ResidentState::Stopped,
        Some("parent"),
        &named_dir,
    );
    register(
        &cfg,
        "omitted",
        ResidentState::Stopped,
        Some("parent"),
        &omitted_dir,
    );
    let fixture = bind(scratch, cfg);
    for id in ["parent", "named", "omitted"] {
        record_trace(&fixture, id);
    }

    deliver_many(&fixture, vec!["parent", "named"], "omitted-child");

    assert_eq!(
        ack_frames(&fixture)[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce": "omitted-child",
            "results": [
                {"model_id":"parent","result":"has-children"},
                {"model_id":"named","result":"forgotten"}
            ]
        })
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    assert!(registry.get("parent").is_some());
    assert!(registry.get("omitted").is_some());
    assert!(registry.get("named").is_none());
    assert!(has_trace(&fixture, "parent"));
    assert!(has_trace(&fixture, "omitted"));
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn a_live_descendant_keeps_every_ancestor_named_beside_it() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let root_dir = scratch.path().join("work/root");
    let middle_dir = root_dir.join("middle");
    let live_dir = middle_dir.join("live");
    register(&cfg, "root", ResidentState::Stopped, None, &root_dir);
    register(
        &cfg,
        "middle",
        ResidentState::Stopped,
        Some("root"),
        &middle_dir,
    );
    register(
        &cfg,
        "live",
        ResidentState::Running,
        Some("middle"),
        &live_dir,
    );
    let fixture = bind(scratch, cfg);
    for id in ["root", "middle", "live"] {
        record_trace(&fixture, id);
    }

    deliver_many(&fixture, vec!["root", "middle", "live"], "live-leaf");

    assert_eq!(
        ack_frames(&fixture)[0].body.as_ref().unwrap(),
        &serde_json::json!({
            "nonce": "live-leaf",
            "results": [
                {"model_id":"root","result":"has-children"},
                {"model_id":"middle","result":"has-children"},
                {"model_id":"live","result":"running"}
            ]
        })
    );
    let registry = Registry::load_or_create(&fixture.cfg.registry_path).unwrap();
    for id in ["root", "middle", "live"] {
        assert!(registry.get(id).is_some(), "{id} was removed");
        assert!(has_trace(&fixture, id), "{id} trace was removed");
    }
    tunel_cp::testing::shutdown(&fixture.cp);
}

#[test]
fn single_forget_refuses_a_parent_with_any_extant_child() {
    let scratch = scratch_dir("forget-many-");
    let cfg = config(&scratch);
    let parent_dir = scratch.path().join("work/parent");
    let child_dir = parent_dir.join("child");
    register(&cfg, "parent", ResidentState::Stopped, None, &parent_dir);
    register(
        &cfg,
        "child",
        ResidentState::Stopped,
        Some("parent"),
        &child_dir,
    );
    std::fs::write(parent_dir.join("sentinel.txt"), "preserve").unwrap();
    let fixture = bind(scratch, cfg);
    record_trace(&fixture, "parent");

    assert_eq!(
        tunel_cp::testing::forget_resident(&fixture.cp, "parent").unwrap(),
        "has-children"
    );
    assert!(Registry::load_or_create(&fixture.cfg.registry_path)
        .unwrap()
        .get("parent")
        .is_some());
    assert!(has_trace(&fixture, "parent"));
    assert_eq!(
        std::fs::read_to_string(parent_dir.join("sentinel.txt")).unwrap(),
        "preserve"
    );
    tunel_cp::testing::shutdown(&fixture.cp);
}
