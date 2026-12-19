#[path = "support/rebind.rs"]
mod rebind;

use proto::action::ApprovalTargetKind;
use proto::testing::WAIT;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{
    io::{BufRead, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
};
use tunel_cp::approval::{ApprovalCard, ApprovalRequest};
use tunel_cp::grant::{
    AuthorityPolicy, GrantOperation, GrantPhase, GrantStore, GrantTransitionEvidence, PolicyInput,
    ResolvedSandbox,
};
use tunel_cp::launcher::{
    ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::pending::{PendingRecord, PendingStore, PendingWriteGrant};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::CpBuilder;

fn daemon_cp(tmp: &std::path::Path) -> std::sync::Arc<tunel_cp::daemon::Cp> {
    cp_with_launcher(tmp, Arc::new(ChildLauncher::default()))
}

#[derive(Default)]
struct RecordingLauncher {
    launches: Mutex<Vec<RecordedLaunch>>,
    stops: Mutex<Vec<String>>,
}

type RecordedLaunch = (String, Option<String>, Option<AuthorityPolicy>);

impl ResidentLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launches.lock().unwrap().push((
            spec.model_id.clone(),
            spec.authority_generation.clone(),
            spec.authority_policy.clone(),
        ));
        Ok(())
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.stops.lock().unwrap().push(unit.to_owned());
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

struct LiveRecordingLauncher;

impl ResidentLauncher for LiveRecordingLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct LifecycleRecordingLauncher {
    alive: std::sync::atomic::AtomicBool,
    launches: Mutex<Vec<(String, Option<String>)>>,
}

impl LifecycleRecordingLauncher {
    fn new() -> Self {
        Self {
            alive: std::sync::atomic::AtomicBool::new(true),
            launches: Mutex::new(Vec::new()),
        }
    }
}

impl ResidentLauncher for LifecycleRecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.alive.store(true, std::sync::atomic::Ordering::SeqCst);
        self.launches
            .lock()
            .unwrap()
            .push((spec.model_id.clone(), spec.authority_generation.clone()));
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        self.alive.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        if self.alive.load(std::sync::atomic::Ordering::SeqCst) {
            Liveness::Alive
        } else {
            Liveness::Gone
        }
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

fn authority_fixture(tmp: &std::path::Path) -> (AuthorityPolicy, std::path::PathBuf, String) {
    let workspace = tmp.join("workspace");
    let requested_root = tmp.join("generated");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&requested_root).unwrap();
    let effective = AuthorityPolicy::compile(PolicyInput {
        writable_roots: vec![workspace.clone()],
        readonly_pins: vec![],
        permanent_exclusions: vec![],
        sandbox: ResolvedSandbox::Unrestricted,
    })
    .unwrap();
    let model_id = "owner-1".to_owned();
    let path = tmp.join("registry.json");
    let mut registry = Registry::load_or_create(&path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.clone(),
            unit: tunel_cp::launcher::unit_for(&model_id),
            dir: workspace.clone(),
            mandate_path: workspace.join("agents/mandate.md"),
            session_id: Some("session-8".into()),
            state: ResidentState::Running,
            last_trace_ts: 1,
            disk_bytes: 0,
            reason: None,
            created_at: 1,
            state_since: 1,
            legacy_declared_at: None,
            marks_owed: vec![],
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: "owner".into(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    registry.set_session_id(&model_id, "session-8").unwrap();
    registry
        .set_launch_authority(&model_id, "generation-1", effective.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            &model_id,
            "generation-1",
            &effective.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    drop(registry);
    (effective, requested_root, model_id)
}

fn operation_fixture(
    tmp: &std::path::Path,
    phase: GrantPhase,
) -> (GrantOperation, AuthorityPolicy, std::path::PathBuf, String) {
    let (effective, requested_root, model_id) = authority_fixture(tmp);
    let mut operation = GrantOperation::new(
        model_id,
        "generation-1".into(),
        requested_root.clone(),
        effective.revision.clone(),
        effective.clone(),
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    operation.resumable_session = Some("session-8".into());
    let store_dir = tmp.join("store");
    {
        let mut store = GrantStore::open(&store_dir).unwrap();
        store.request(operation.clone()).unwrap();
        if phase != GrantPhase::ApprovedDesired {
            store
                .compare_and_set(
                    &operation.id,
                    GrantPhase::ApprovedDesired,
                    GrantPhase::StoppingOld,
                    GrantTransitionEvidence::NoAdditionalEvidence,
                )
                .unwrap();
            operation.phase = GrantPhase::StoppingOld;
        }
        if matches!(
            phase,
            GrantPhase::StartingNew | GrantPhase::AwaitingRegistration | GrantPhase::RollingBack
        ) {
            store
                .compare_and_set(
                    &operation.id,
                    GrantPhase::StoppingOld,
                    GrantPhase::StartingNew,
                    GrantTransitionEvidence::OldGenerationStopped,
                )
                .unwrap();
            operation.phase = GrantPhase::StartingNew;
        }
        if matches!(
            phase,
            GrantPhase::AwaitingRegistration | GrantPhase::RollingBack
        ) {
            store
                .compare_and_set(
                    &operation.id,
                    GrantPhase::StartingNew,
                    GrantPhase::AwaitingRegistration,
                    GrantTransitionEvidence::ReplacementMayHaveStarted,
                )
                .unwrap();
            operation.phase = GrantPhase::AwaitingRegistration;
        }
        if phase == GrantPhase::RollingBack {
            store
                .compare_and_set(
                    &operation.id,
                    GrantPhase::AwaitingRegistration,
                    GrantPhase::RollingBack,
                    GrantTransitionEvidence::HarnessConfigurationChanged,
                )
                .unwrap();
            operation.phase = GrantPhase::RollingBack;
        }
    }
    let operation = GrantStore::open(&store_dir)
        .unwrap()
        .get(&operation.id)
        .unwrap()
        .clone();
    if phase != GrantPhase::ApprovedDesired {
        let mut registry = Registry::load_or_create(&tmp.join("registry.json")).unwrap();
        registry
            .apply(
                &operation.owner_id,
                &tunel_cp::lifecycle::Event::ReconfigurationDeclared,
            )
            .unwrap();
        if matches!(
            phase,
            GrantPhase::StartingNew | GrantPhase::AwaitingRegistration | GrantPhase::RollingBack
        ) {
            registry
                .set_launch_authority(
                    &operation.owner_id,
                    &operation.replacement_generation,
                    operation.desired_policy.clone(),
                )
                .unwrap();
        }
    }
    (operation, effective, requested_root, "owner-1".into())
}

#[track_caller]
fn cp_with_launcher(
    tmp: &std::path::Path,
    launcher: Arc<dyn ResidentLauncher>,
) -> Arc<tunel_cp::daemon::Cp> {
    let builder = CpBuilder::new(tmp).launcher(launcher);
    rebind::wait(|| rebind::probe(&builder.config(), builder.try_bind()))
}

#[test]
fn restart_waits_for_retained_startup_singleton_ownership() {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path()).launcher(Arc::new(RecordingLauncher::default()));
    let cp = builder.bind();
    let mut retained = Some(tunel_cp::testing::resident_safety(&cp));
    drop(cp);

    let mut contentions = 0;
    let reopened = rebind::wait(|| {
        let result = rebind::probe(&builder.config(), builder.try_bind())?;
        if result.is_none() {
            contentions += 1;
            // Release the descriptor only after the probe observes singleton contention.
            drop(retained.take());
        }
        Ok(result)
    });
    assert!(
        contentions > 0,
        "the retained startup owner must exclude restart"
    );
    drop(reopened);
}

#[test]
fn restart_probe_propagates_non_contention_singleton_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path());
    std::fs::create_dir_all(proto::lockfile::sibling(
        &builder.config().adapter_socket,
        ".pid",
    ))
    .unwrap();
    assert!(
        rebind::probe(&builder.config(), builder.try_bind()).is_err(),
        "a malformed pidfile is an immediate error"
    );
}

/// Every grant worker holds an inbound worker slot until it has finished.
#[track_caller]
fn grant_workers_finish(cp: &Arc<tunel_cp::daemon::Cp>) {
    assert!(tunel_cp::testing::wait_for_inbound_workers(cp));
}

#[test]
fn disk_emergency_and_a_failed_proof_latch_refuse_grant_replacement_and_rollback_before_mutation() {
    use tunel_cp::resident_slice::DiskDecision;
    for phase in [GrantPhase::ApprovedDesired, GrantPhase::RollingBack] {
        let tmp = tempfile::tempdir().unwrap();
        let (operation, _, _, owner) = operation_fixture(tmp.path(), phase);
        let launcher = Arc::new(RecordingLauncher::default());
        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        let before = cp.record(&owner).unwrap();
        for failed_write in [false, true] {
            tunel_cp::testing::set_disk_admission(&cp, DiskDecision::Allowed);
            tunel_cp::testing::refuse_disk_proof_writes(&cp, failed_write);
            let publication =
                tunel_cp::testing::try_set_disk_admission(&cp, DiskDecision::Emergency);
            assert_eq!(publication.is_err(), failed_write);
            if phase == GrantPhase::RollingBack {
                tunel_cp::testing::run_grant_rollback(&cp, &operation.id);
            } else {
                tunel_cp::testing::run_write_grant(&cp, &operation.id);
            }
            assert!(launcher.launches.lock().unwrap().is_empty());
            assert!(launcher.stops.lock().unwrap().is_empty());
            assert_eq!(
                tunel_cp::testing::grant_operation(&cp, &operation.id)
                    .unwrap()
                    .phase,
                phase
            );
            let after = cp.record(&owner).unwrap();
            assert_eq!(
                (after.state, after.state_since),
                (before.state, before.state_since)
            );
        }
    }
}

fn read_grant_notice(peer: &UnixStream) -> Option<serde_json::Value> {
    let mut line = String::new();
    match std::io::BufReader::new(peer.try_clone().unwrap()).read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            None
        }
        Err(error) => panic!("reading grant outcome notice failed: {error}"),
    }
}

#[test]
fn grant_stop_deadlock_child() {
    let Ok(root) = std::env::var("GRANT_STOP_ROOT") else {
        return;
    };
    let ack_path = std::env::var("GRANT_STOP_ACK").unwrap();
    let calls_path = std::env::var("GRANT_STOP_CALLS").unwrap();
    let mut ack = UnixStream::connect(ack_path).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = CpBuilder::new(std::path::Path::new(&root))
        .launcher(launcher.clone())
        .bind();
    cp.stop_resident("owner-1", tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    std::fs::write(calls_path, launcher.stops.lock().unwrap().len().to_string()).unwrap();
    ack.write_all(b"done").unwrap();
}

#[test]
fn failed_grant_outcome_append_does_not_reenter_the_held_lifecycle_claim() {
    let scratch_root = std::path::Path::new("../../tmp/t/multi-resident-workspaces");
    std::fs::create_dir_all(scratch_root).unwrap();
    let tmp = tempfile::tempdir_in(scratch_root).unwrap();
    let policy_root = tmp.path().canonicalize().unwrap();
    let (operation, _, _, owner) =
        operation_fixture(&policy_root, GrantPhase::AwaitingRegistration);
    let grant_id = operation.id.clone();
    let trace_store =
        tunel_cp::store::TraceStore::open(&tmp.path().join("store"), u64::MAX).unwrap();
    let outcome_channel = trace_store.channel_path(&format!("trace/{owner}"));
    std::fs::create_dir_all(&outcome_channel)
        .expect("a directory at the exact trace target deterministically rejects append");

    let short_root = tmp
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap();
    let ack_path = short_root.join("stop-ack.sock");
    let calls_path = short_root.join("stop-calls.txt");
    let listener = UnixListener::bind(&ack_path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("grant_stop_deadlock_child")
        .arg("--nocapture")
        .env("GRANT_STOP_ROOT", short_root)
        .env("GRANT_STOP_ACK", &ack_path)
        .env("GRANT_STOP_CALLS", &calls_path)
        .spawn()
        .unwrap();
    let (mut ack, _) = listener.accept().unwrap();
    ack.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut result = [0; 4];
    let read = ack.read_exact(&mut result);
    if let Err(error) = read {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "one-shot stop did not complete its bounded lifecycle-claim handshake after the injected append failure: {error}"
        );
    }
    assert_eq!(&result, b"done");
    assert!(child.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(&calls_path).unwrap(), "1");
    assert_eq!(
        GrantStore::open(&tmp.path().join("store"))
            .unwrap()
            .get(&grant_id)
            .unwrap()
            .phase,
        GrantPhase::Failed
    );

    // Verify both lifecycle locks can be reacquired after the subprocess completes.
    let launcher = Arc::new(RecordingLauncher::default());
    let mut cfg = CpBuilder::new(tmp.path())
        .launcher(launcher.clone())
        .config();
    cfg.adapter_socket = short_root.join("adapter-reacquire.sock");
    let cp = std::sync::Arc::new(tunel_cp::daemon::Cp::new(cfg, launcher.clone()).unwrap());
    assert_eq!(
        cp.stop_resident(&owner, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );
    assert_eq!(launcher.stops.lock().unwrap().len(), 1);
}

fn write_grant_request() -> ApprovalRequest {
    ApprovalRequest {
        request_id: "grant-operation-1".into(),
        tool_use_id: None,
        tool_name: "request_access".into(),
        display_name: "Write access request".into(),
        description: Some("Need to write generated artifacts".into()),
        reason: Some("resident-requested-access".into()),
        card: ApprovalCard::WriteGrant {
            operation_id: "grant-operation-1".into(),
            owner_id: "owner-1".into(),
            owner_generation: "generation-1".into(),
            reason: "Need to write generated artifacts".into(),
            requested_root: "/workspace/shared".into(),
            effective_revision: "effective-r4".into(),
            desired_revision: "desired-r5".into(),
            approved_readonly_pins: vec!["/workspace/shared/.ssh".into()],
            permanent_exclusions: vec!["/var/lib/tunel".into()],
            warnings: vec![tunel_cp::grant::GrantWarning::SensitivePins(vec![
                "/workspace/shared/.ssh".into(),
            ])],
            harness: proto::harness::Harness::ClaudeCode,
            resumable_session: "session-8".into(),
            owner_scope: "independent-resident unit".into(),
            consequence: "Stop and restart the owner unit".into(),
        },
        suggestions: vec![],
        input: serde_json::json!({"path":"/workspace/shared"}),
    }
}

fn binding_for(request: &ApprovalRequest) -> PendingWriteGrant {
    let ApprovalCard::WriteGrant {
        operation_id,
        owner_id,
        owner_generation,
        requested_root,
        effective_revision,
        desired_revision,
        approved_readonly_pins,
        permanent_exclusions,
        warnings,
        harness,
        resumable_session,
        ..
    } = &request.card
    else {
        panic!("write grant fixture")
    };
    PendingWriteGrant {
        operation_id: operation_id.clone(),
        owner_id: owner_id.clone(),
        owner_generation: owner_generation.clone(),
        requested_root: requested_root.into(),
        effective_revision: effective_revision.clone(),
        desired_revision: desired_revision.clone(),
        approved_readonly_pins: approved_readonly_pins.iter().map(Into::into).collect(),
        permanent_exclusions: permanent_exclusions.iter().map(Into::into).collect(),
        warnings: warnings.clone(),
        harness: *harness,
        resumable_session: resumable_session.clone(),
    }
}

fn signed_approval_frame(mut payload: serde_json::Value) -> proto::frame::Frame {
    payload
        .as_object_mut()
        .unwrap()
        .entry("issued_at")
        .or_insert_with(|| proto::frame::now_ms().into());
    let keys = proto::identity::Keys::generate();
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "approval_response".into(),
        content_type: "application/json".into(),
        body: Some(proto::identity::signed_body(&keys, &payload)),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn compatibility_default_permission_response_cannot_approve_a_stored_write_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("registry.json");
    tunel_cp::testing::register_resident_at(
        &registry_path,
        "owner-1",
        tunel_cp::registry::ResidentState::Running,
    );
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let request = write_grant_request();
    tunel_cp::testing::request_write_grant(
        &cp,
        "owner-1".into(),
        "grant-operation-1".into(),
        binding_for(&request),
        request,
    )
    .unwrap();

    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "device-1".into(),
            frame: signed_approval_frame(serde_json::json!({
                "action":"approval_response",
                "model_id":"owner-1",
                "request_id":"grant-operation-1",
                "decision":"allow",
                "nonce":"default-subtype-nonce"
            })),
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    drop(cp);

    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert!(grants.operations().next().is_none());
    let pending =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&registry_path)).unwrap();
    assert_eq!(pending.records().len(), 1);
    assert_eq!(
        pending.records()[0].target_kind,
        ApprovalTargetKind::WriteGrant
    );
}

#[test]
fn fresh_signed_write_grant_allow_dispatches_one_matching_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let (effective, requested_root, owner) = authority_fixture(tmp.path());
    std::fs::create_dir_all(tmp.path().join("home")).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let classification = effective
        .classify_grant_root(&requested_root, &tmp.path().join("home"), &[])
        .unwrap();
    let operation = GrantOperation::new(
        owner.clone(),
        "generation-1".into(),
        classification.requested_root.clone(),
        effective.revision.clone(),
        effective.clone(),
        classification.readonly_pins.clone(),
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    let mut binding = PendingWriteGrant {
        operation_id: operation.id.clone(),
        owner_id: owner.clone(),
        owner_generation: "generation-1".into(),
        requested_root: classification.requested_root.clone(),
        effective_revision: effective.revision.clone(),
        desired_revision: operation.desired_revision.clone(),
        approved_readonly_pins: classification.readonly_pins.clone(),
        permanent_exclusions: operation.desired_policy.permanent_exclusions.clone(),
        warnings: classification.warnings.clone(),
        harness: proto::harness::Harness::ClaudeCode,
        resumable_session: "session-8".into(),
    };
    binding.operation_id = operation.id.clone();
    let request_id = format!("grant-{}", operation.id);
    let request = ApprovalRequest {
        request_id: request_id.clone(),
        tool_use_id: None,
        tool_name: "request_access".into(),
        display_name: "Write access request".into(),
        description: Some("test requested write access".into()),
        reason: Some("resident-requested-access".into()),
        card: ApprovalCard::WriteGrant {
            operation_id: operation.id.clone(),
            owner_id: owner.clone(),
            owner_generation: "generation-1".into(),
            reason: "presentation only".into(),
            requested_root: classification.requested_root.to_string_lossy().into_owned(),
            effective_revision: effective.revision.clone(),
            desired_revision: operation.desired_revision.clone(),
            approved_readonly_pins: classification
                .readonly_pins
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            permanent_exclusions: operation
                .desired_policy
                .permanent_exclusions
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            warnings: classification.warnings,
            harness: proto::harness::Harness::ClaudeCode,
            resumable_session: "session-8".into(),
            owner_scope: "presentation only".into(),
            consequence: "presentation only".into(),
        },
        suggestions: vec![],
        input: serde_json::json!({"path":classification.requested_root}),
    };
    tunel_cp::testing::request_write_grant(
        &cp,
        owner.clone(),
        operation.id.clone(),
        binding,
        request,
    )
    .unwrap();

    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "device-1".into(),
            frame: signed_approval_frame(serde_json::json!({
                "action":"approval_response",
                "model_id":owner.clone(),
                "request_id":request_id.clone(),
                "target_kind":"write_grant",
                "decision":"allow",
                "nonce":"stale-write-grant",
                "issued_at":1
            })),
        },
    )
    .unwrap();
    let valid = signed_approval_frame(serde_json::json!({
        "action":"approval_response",
        "model_id":owner.clone(),
        "request_id":request_id.clone(),
        "target_kind":"write_grant",
        "decision":"allow",
        "nonce":"fresh-write-grant"
    }));
    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "device-1".into(),
            frame: valid.clone(),
        },
    )
    .unwrap();
    tunel_cp::testing::deliver(
        &cp,
        proto::link::TunToCp::Inbound {
            device_id: "device-1".into(),
            frame: valid,
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let stored = tunel_cp::testing::grant_operation(&cp, &operation.id)
        .expect("dispatcher creates the matching durable operation");
    assert_eq!(stored.id, operation.id);
    assert!(matches!(
        stored.phase,
        GrantPhase::AwaitingRegistration | GrantPhase::StartingNew
    ));
    assert_eq!(launcher.launches.lock().unwrap().len(), 1);
}

#[test]
fn dispatcher_rejects_wrong_model_and_request_operation_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("registry.json");
    tunel_cp::testing::register_resident_at(
        &registry_path,
        "owner-1",
        tunel_cp::registry::ResidentState::Running,
    );
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let request = write_grant_request();
    tunel_cp::testing::request_write_grant(
        &cp,
        "owner-1".into(),
        "grant-operation-1".into(),
        binding_for(&request),
        request,
    )
    .unwrap();

    for (model_id, request_id, nonce) in [
        ("other-owner", "grant-operation-1", "wrong-model"),
        ("owner-1", "grant-other-operation", "wrong-operation"),
    ] {
        tunel_cp::testing::deliver(
            &cp,
            proto::link::TunToCp::Inbound {
                device_id: "device-1".into(),
                frame: signed_approval_frame(serde_json::json!({
                    "action":"approval_response",
                    "model_id":model_id,
                    "request_id":request_id,
                    "target_kind":"write_grant",
                    "decision":"allow",
                    "nonce":nonce
                })),
            },
        )
        .unwrap();
    }
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    drop(cp);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert!(grants.operations().next().is_none());
    assert!(launcher.launches.lock().unwrap().is_empty());
    assert!(launcher.stops.lock().unwrap().is_empty());
    let pending =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&registry_path)).unwrap();
    assert_eq!(pending.records().len(), 1);
}

#[test]
fn dispatcher_rejects_old_generation_revision_and_changed_session_bindings() {
    for changed in ["generation", "revision", "session"] {
        let tmp = tempfile::tempdir().unwrap();
        let (effective, _, owner) = authority_fixture(tmp.path());
        let launcher = Arc::new(RecordingLauncher::default());
        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        let mut request = write_grant_request();
        let mut binding = binding_for(&request);
        match (&mut request.card, changed) {
            (
                ApprovalCard::WriteGrant {
                    owner_generation, ..
                },
                "generation",
            ) => {
                *owner_generation = "old-generation".into();
                binding.owner_generation = "old-generation".into();
            }
            (
                ApprovalCard::WriteGrant {
                    effective_revision, ..
                },
                "revision",
            ) => {
                *effective_revision = "old-revision".into();
                binding.effective_revision = "old-revision".into();
            }
            (
                ApprovalCard::WriteGrant {
                    resumable_session, ..
                },
                "session",
            ) => {
                *resumable_session = "old-session".into();
                binding.resumable_session = "old-session".into();
            }
            _ => unreachable!(),
        }
        // Ensure the revision case reaches the revision check. The other cases fail at
        // generation or session comparison.
        if changed == "revision" {
            assert_ne!(effective.revision, binding.effective_revision);
        }
        tunel_cp::testing::request_write_grant(
            &cp,
            owner.clone(),
            "grant-operation-1".into(),
            binding,
            request,
        )
        .unwrap();
        tunel_cp::testing::deliver(
            &cp,
            proto::link::TunToCp::Inbound {
                device_id: "device-1".into(),
                frame: signed_approval_frame(serde_json::json!({
                    "action":"approval_response",
                    "model_id":owner,
                    "request_id":"grant-operation-1",
                    "target_kind":"write_grant",
                    "decision":"allow",
                    "nonce":format!("stale-{changed}")
                })),
            },
        )
        .unwrap();
        assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
        drop(cp);
        let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
        assert!(
            grants.operations().next().is_none(),
            "{changed} mismatch granted authority"
        );
        assert!(
            launcher.launches.lock().unwrap().is_empty(),
            "{changed} mismatch launched a replacement"
        );
        assert!(
            launcher.stops.lock().unwrap().is_empty(),
            "{changed} mismatch stopped the owner"
        );
        let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
            &tmp.path().join("registry.json"),
        ))
        .unwrap();
        assert!(
            pending.records().is_empty(),
            "{changed} stale answer must settle the old request"
        );
    }
}

#[test]
fn write_grant_pending_subtype_and_operation_binding_survive_reload() {
    let temp = tempfile::tempdir().unwrap();
    let path = tunel_cp::pending::path_beside(&temp.path().join("registry.json"));
    let request = ApprovalRequest {
        request_id: "grant-op-17".into(),
        tool_use_id: None,
        tool_name: "request_access".into(),
        display_name: "Write access".into(),
        description: Some("Allow writes under the exact approved root".into()),
        reason: Some("Build generated test artifacts".into()),
        card: ApprovalCard::WriteGrant {
            operation_id: "grant-op-17".into(),
            owner_id: "owner".into(),
            owner_generation: "owner-generation-2".into(),
            reason: "Build generated test artifacts".into(),
            requested_root: "/workspace/shared".into(),
            effective_revision: "effective-r4".into(),
            desired_revision: "desired-r5".into(),
            approved_readonly_pins: vec!["/home/operator/.ssh".into()],
            permanent_exclusions: vec!["/var/lib/tunel".into()],
            warnings: vec![tunel_cp::grant::GrantWarning::SensitivePins(vec![
                "/home/operator/.ssh".into(),
            ])],
            harness: proto::harness::Harness::ClaudeCode,
            resumable_session: "session-8".into(),
            owner_scope: "owner-unit".into(),
            consequence: "Restart owner-unit work".into(),
        },
        suggestions: vec![],
        input: serde_json::json!({"path":"/workspace/shared"}),
    };
    let pending = PendingRecord {
        model_id: "owner".into(),
        request_id: "grant-op-17".into(),
        asked_at: 42,
        request,
        target_kind: ApprovalTargetKind::WriteGrant,
        operation_id: Some("grant-op-17".into()),
        write_grant: Some(PendingWriteGrant {
            operation_id: "grant-op-17".into(),
            owner_id: "owner".into(),
            owner_generation: "owner-generation-2".into(),
            requested_root: "/workspace/shared".into(),
            effective_revision: "effective-r4".into(),
            desired_revision: "desired-r5".into(),
            approved_readonly_pins: vec!["/home/operator/.ssh".into()],
            permanent_exclusions: vec!["/var/lib/tunel".into()],
            warnings: vec![tunel_cp::grant::GrantWarning::SensitivePins(vec![
                "/home/operator/.ssh".into(),
            ])],
            harness: proto::harness::Harness::ClaudeCode,
            resumable_session: "session-8".into(),
        }),
    };
    {
        let mut store = PendingStore::load_or_create(&path).unwrap();
        store.replace(vec![pending.clone()]).unwrap();
    }
    let store = PendingStore::load_or_create(&path).unwrap();
    assert_eq!(store.records(), &[pending]);
}

#[test]
fn duplicate_preapproval_reuses_the_same_durable_card_after_daemon_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("registry.json");
    tunel_cp::testing::register_resident_at(
        &registry_path,
        "owner-1",
        tunel_cp::registry::ResidentState::Running,
    );
    let request = write_grant_request();
    let binding = binding_for(&request);
    {
        let cp = daemon_cp(tmp.path());
        assert!(tunel_cp::testing::request_write_grant(
            &cp,
            "owner-1".into(),
            "grant-operation-1".into(),
            binding.clone(),
            request.clone()
        )
        .unwrap());
        assert!(!tunel_cp::testing::request_write_grant(
            &cp,
            "owner-1".into(),
            "grant-operation-1".into(),
            binding.clone(),
            request.clone()
        )
        .unwrap());
    }
    {
        let cp = daemon_cp(tmp.path());
        assert!(!tunel_cp::testing::request_write_grant(
            &cp,
            "owner-1".into(),
            "grant-operation-1".into(),
            binding,
            request
        )
        .unwrap());
    }
    let store =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&registry_path)).unwrap();
    assert_eq!(store.records().len(), 1);
    assert_eq!(
        store.records()[0].target_kind,
        ApprovalTargetKind::WriteGrant
    );
    assert_eq!(
        store.records()[0].operation_id.as_deref(),
        Some("grant-operation-1")
    );
}

#[test]
fn signed_allow_with_stale_owner_authority_creates_no_approved_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("registry.json");
    tunel_cp::testing::register_resident_at(
        &registry_path,
        "owner-1",
        tunel_cp::registry::ResidentState::Running,
    );
    let cp = daemon_cp(tmp.path());
    let request = write_grant_request();
    tunel_cp::testing::request_write_grant(
        &cp,
        "owner-1".into(),
        "grant-operation-1".into(),
        binding_for(&request),
        request,
    )
    .unwrap();
    assert_eq!(
        tunel_cp::testing::approve_write_grant(
            &cp,
            "owner-1",
            "grant-operation-1",
            "grant-operation-1",
            "allow",
        ),
        "stale"
    );
    drop(cp);
    let store = tunel_cp::grant::GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(store.operations().count(), 0);
    let pending =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&registry_path)).unwrap();
    assert!(pending.records().is_empty());
}

#[test]
fn card_projection_mismatch_cannot_change_preapproval_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("registry.json");
    tunel_cp::testing::register_resident_at(
        &registry_path,
        "owner-1",
        tunel_cp::registry::ResidentState::Running,
    );
    let cp = daemon_cp(tmp.path());
    let mut request = write_grant_request();
    let binding = binding_for(&request);
    if let ApprovalCard::WriteGrant { requested_root, .. } = &mut request.card {
        *requested_root = "/workspace/other".into();
    }
    tunel_cp::testing::request_write_grant(
        &cp,
        "owner-1".into(),
        "grant-operation-1".into(),
        binding,
        request,
    )
    .unwrap();

    assert_eq!(
        tunel_cp::testing::approve_write_grant(
            &cp,
            "owner-1",
            "grant-operation-1",
            "grant-operation-1",
            "allow",
        ),
        "stale"
    );
    drop(cp);
    let store = tunel_cp::grant::GrantStore::open(&tmp.path().join("store")).unwrap();
    assert!(store.operations().next().is_none());
}

#[test]
fn grant_worker_stops_old_generation_launches_exact_session_and_matching_registration_effects() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, effective, _requested_root, owner) =
        operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();

    tunel_cp::testing::run_write_grant(&cp, &id);

    let phase = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(phase.phase, GrantPhase::AwaitingRegistration);
    assert_eq!(launcher.stops.lock().unwrap().len(), 1);
    let launched = launcher.launches.lock().unwrap();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].0, owner);
    assert_eq!(launched[0].1.as_deref(), Some("generation-2"));
    assert_eq!(
        launched[0].2.as_ref().unwrap().revision,
        phase.desired_revision
    );
    drop(launched);

    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner.clone(),
            session_id: "session-8".into(),
            authority_generation: Some("generation-2".into()),
            authority_revision: Some(phase.desired_revision.clone()),
            resolved_sandbox: Some(ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    let finished = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(finished.phase, GrantPhase::Effective);
    assert_eq!(
        finished.registered_desired_policy.unwrap().revision,
        phase.desired_revision
    );
    let row = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap();
    assert_eq!(row.state, ResidentState::Running);
    assert_eq!(
        row.execution.authority.effective.as_ref().unwrap().revision,
        phase.desired_revision
    );
    assert_eq!(effective.revision, finished.effective_revision);
}

#[test]
fn daemon_recovery_after_each_durable_phase_never_double_launches_an_ambiguous_generation() {
    for phase in [
        GrantPhase::ApprovedDesired,
        GrantPhase::StoppingOld,
        GrantPhase::StartingNew,
        GrantPhase::AwaitingRegistration,
        GrantPhase::RollingBack,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (operation, _, _, _) = operation_fixture(tmp.path(), phase);
        let id = operation.id.clone();
        let launcher = Arc::new(RecordingLauncher::default());
        {
            let cp = cp_with_launcher(tmp.path(), launcher.clone());
            tunel_cp::testing::recover_write_grants(&cp);
            match phase {
                GrantPhase::ApprovedDesired | GrantPhase::StoppingOld | GrantPhase::StartingNew => {
                    grant_workers_finish(&cp);
                    assert_eq!(
                        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
                        GrantPhase::AwaitingRegistration,
                        "recovery stalled at {phase:?}"
                    );
                    assert_eq!(launcher.launches.lock().unwrap().len(), 1);
                }
                GrantPhase::AwaitingRegistration => {
                    assert_eq!(
                        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
                        phase
                    );
                    assert!(launcher.launches.lock().unwrap().is_empty());
                }
                GrantPhase::RollingBack => {
                    grant_workers_finish(&cp);
                    assert!(
                        tunel_cp::testing::grant_operation(&cp, &id)
                            .unwrap()
                            .rollback_may_have_started
                    );
                    assert_eq!(launcher.launches.lock().unwrap().len(), 1);
                }
                _ => unreachable!(),
            }
            tunel_cp::testing::recover_write_grants(&cp);
            grant_workers_finish(&cp);
            assert_eq!(
                launcher.launches.lock().unwrap().len(),
                usize::from(phase != GrantPhase::AwaitingRegistration)
            );
        }
        // Persisted may-have-started evidence must prevent another launch after reopening the
        // daemon.
        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        tunel_cp::testing::recover_write_grants(&cp);
        grant_workers_finish(&cp);
        assert_eq!(
            launcher.launches.lock().unwrap().len(),
            usize::from(phase != GrantPhase::AwaitingRegistration)
        );
    }
}

#[test]
fn worker_saturation_retries_durable_recovery_and_rollback_without_queue_growth() {
    // Saturation must leave recovery in durable state, with no deferred in-memory claims or
    // launches.
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, _) = operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    tunel_cp::testing::install_self_ref(&cp);
    let held = tunel_cp::testing::hold_all_worker_slots(&cp);
    for _ in 0..3 {
        tunel_cp::testing::retry_write_grant_work(&cp);
    }
    assert!(launcher.launches.lock().unwrap().is_empty());
    assert_eq!(
        tunel_cp::testing::grant_worker_claim_count(&cp),
        0,
        "saturated recovery must not retain an unbounded deferred queue"
    );
    drop(held);
    tunel_cp::testing::retry_write_grant_work(&cp);
    grant_workers_finish(&cp);
    assert_eq!(launcher.launches.lock().unwrap().len(), 1);
    tunel_cp::testing::recover_write_grants(&cp);
    assert_eq!(launcher.launches.lock().unwrap().len(), 1);
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );

    // A registration mismatch persists `GrantPhase::RollingBack` even when no worker permit is
    // free. Retry that operation once permits return.
    let rollback_tmp = tempfile::tempdir().unwrap();
    let (rollback_op, _, _, owner) =
        operation_fixture(rollback_tmp.path(), GrantPhase::AwaitingRegistration);
    let rollback_id = rollback_op.id.clone();
    let rollback_launcher = Arc::new(RecordingLauncher::default());
    let rollback_cp = cp_with_launcher(rollback_tmp.path(), rollback_launcher.clone());
    tunel_cp::testing::install_self_ref(&rollback_cp);
    let held = tunel_cp::testing::hold_all_worker_slots(&rollback_cp);
    let _peer = tunel_cp::testing::connect_shim(&rollback_cp, &owner);
    tunel_cp::testing::deliver_registered_shim_message(
        &rollback_cp,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner,
            session_id: "session-8".into(),
            authority_generation: Some(rollback_op.replacement_generation.clone()),
            authority_revision: Some(rollback_op.desired_revision.clone()),
            resolved_sandbox: Some(ResolvedSandbox::Restricted {
                writable_roots: vec![rollback_op.effective_policy.writable_roots[0].clone()],
            }),
        },
    )
    .unwrap();
    assert_eq!(
        tunel_cp::testing::grant_operation(&rollback_cp, &rollback_id)
            .unwrap()
            .phase,
        GrantPhase::RollingBack
    );
    for _ in 0..3 {
        tunel_cp::testing::recover_write_grants(&rollback_cp);
    }
    assert!(rollback_launcher.launches.lock().unwrap().is_empty());
    assert_eq!(tunel_cp::testing::grant_worker_claim_count(&rollback_cp), 0);
    drop(held);
    tunel_cp::testing::retry_write_grant_work(&rollback_cp);
    grant_workers_finish(&rollback_cp);
    assert!(
        tunel_cp::testing::grant_operation(&rollback_cp, &rollback_id)
            .unwrap()
            .rollback_may_have_started
    );
    tunel_cp::testing::retry_write_grant_work(&rollback_cp);
    assert_eq!(rollback_launcher.launches.lock().unwrap().len(), 1);
}

#[test]
fn awaiting_registration_status_crosses_the_persisted_deadline_without_changing_phase() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::AwaitingRegistration);
    let id = operation.id.clone();
    let since = operation
        .awaiting_registration_since_ms
        .expect("entering AwaitingRegistration persists its deadline origin");
    let deadline = tunel_cp::grant::GRANT_OUTCOME_DEADLINE_MS;
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let before_deadline =
        tunel_cp::testing::operation_status_at(&cp, &owner, &id, since + deadline - 1);
    let tunel_cp::adapter::McpResponse::OperationStatus { state, .. } = before_deadline else {
        panic!("owner operation status should remain available")
    };
    assert_eq!(state["phase"], "awaiting-registration");
    assert_eq!(state["detail"], "awaiting owner registration");
    drop(cp);

    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let at_deadline = tunel_cp::testing::operation_status_at(&cp, &owner, &id, since + deadline);
    let tunel_cp::adapter::McpResponse::OperationStatus { state, .. } = at_deadline else {
        panic!("owner operation status should remain available")
    };
    assert_eq!(state["phase"], "awaiting-registration");
    assert_eq!(state["detail"], "authority outcome unknown");
    let after_deadline =
        tunel_cp::testing::operation_status_at(&cp, &owner, &id, since + deadline + 1);
    let tunel_cp::adapter::McpResponse::OperationStatus { state, .. } = after_deadline else {
        panic!("owner operation status should remain available")
    };
    assert_eq!(state["detail"], "authority outcome unknown");
    tunel_cp::testing::recover_write_grants(&cp);
    let repeated = tunel_cp::testing::operation_status_at(&cp, &owner, &id, since + deadline + 1);
    let tunel_cp::adapter::McpResponse::OperationStatus { state, .. } = repeated else {
        panic!("owner operation status should remain available")
    };
    assert_eq!(state["detail"], "authority outcome unknown");
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );
    assert!(launcher.launches.lock().unwrap().is_empty());
}

#[test]
fn hard_stop_at_every_nonterminal_grant_phase_prevents_recovery_launch() {
    for phase in [
        GrantPhase::ApprovedDesired,
        GrantPhase::StoppingOld,
        GrantPhase::StartingNew,
        GrantPhase::AwaitingRegistration,
        GrantPhase::RollingBack,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (operation, _, _, owner) = operation_fixture(tmp.path(), phase);
        let id = operation.id.clone();
        let launcher = Arc::new(RecordingLauncher::default());
        {
            let cp = cp_with_launcher(tmp.path(), launcher.clone());
            assert_eq!(
                cp.stop_resident(&owner, tunel_cp::daemon::StopMode::Stop)
                    .unwrap(),
                "stopped"
            );
            assert_eq!(
                tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
                GrantPhase::Failed,
                "{phase:?}"
            );
        }
        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        tunel_cp::testing::recover_write_grants(&cp);
        grant_workers_finish(&cp);
        assert!(launcher.launches.lock().unwrap().is_empty(), "{phase:?}");
    }
}

#[test]
fn hard_stop_settles_under_the_owner_gate_before_recovery_can_pass_it() {
    for phase in [
        GrantPhase::ApprovedDesired,
        GrantPhase::StoppingOld,
        GrantPhase::StartingNew,
        GrantPhase::RollingBack,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (operation, _, _, owner) = operation_fixture(tmp.path(), phase);
        let id = operation.id.clone();
        let launcher = Arc::new(RecordingLauncher::default());
        let cp = cp_with_launcher(tmp.path(), launcher.clone());

        let (events_tx, events_rx) = std::sync::mpsc::channel();
        let (stop_release_tx, stop_release_rx) = std::sync::mpsc::channel();
        let (worker_release_tx, worker_release_rx) = std::sync::mpsc::channel();
        let stop_release_rx = Arc::new(Mutex::new(stop_release_rx));
        let worker_release_rx = Arc::new(Mutex::new(worker_release_rx));
        tunel_cp::testing::set_grant_gate_hook(
            &cp,
            Arc::new({
                let events_tx = events_tx.clone();
                let stop_release_rx = Arc::clone(&stop_release_rx);
                let worker_release_rx = Arc::clone(&worker_release_rx);
                move |point| match point {
                    "hard-stop-gate-released" => {
                        events_tx.send(point).unwrap();
                        stop_release_rx.lock().unwrap().recv().unwrap();
                    }
                    "grant-worker-gate-acquired" => {
                        events_tx.send(point).unwrap();
                        worker_release_rx.lock().unwrap().recv().unwrap();
                    }
                    "grant-worker-before-gate" => {
                        events_tx.send(point).unwrap();
                    }
                    "grant-worker-start" => {
                        events_tx.send(point).unwrap();
                    }
                    _ => {}
                }
            }),
        );

        let stopping_cp = Arc::clone(&cp);
        let stop_thread = std::thread::spawn(move || {
            stopping_cp
                .stop_resident(&owner, tunel_cp::daemon::StopMode::Stop)
                .unwrap()
        });
        assert_eq!(
            events_rx
                .recv_timeout(WAIT)
                .expect("hard stop must reach the post-gate barrier"),
            "hard-stop-gate-released"
        );

        // Pause Stop immediately after it releases the resident gate. Settlement must already
        // be durable when a grant worker acquires the gate.
        let worker_cp = Arc::clone(&cp);
        let worker_id = id.clone();
        let worker_started_tx = events_tx.clone();
        let worker_thread = std::thread::spawn(move || {
            worker_started_tx
                .send("grant-worker-thread-started")
                .unwrap();
            if phase == GrantPhase::RollingBack {
                tunel_cp::testing::run_grant_rollback(&worker_cp, &worker_id);
            } else {
                tunel_cp::testing::run_write_grant(&worker_cp, &worker_id);
            }
        });
        let phase_before_worker = tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase;
        let phase_when_worker_entered =
            if phase == GrantPhase::RollingBack && phase_before_worker == GrantPhase::Failed {
                // Rollback checks `GrantPhase::Failed` before taking the gate and returns
                // without work.
                worker_thread.join().unwrap();
                phase_before_worker
            } else {
                assert_eq!(
                    events_rx
                        .recv_timeout(WAIT)
                        .expect("grant worker thread must start"),
                    "grant-worker-thread-started"
                );
                assert_eq!(
                    events_rx
                        .recv_timeout(WAIT)
                        .expect("grant worker must enter its runner"),
                    "grant-worker-start"
                );
                assert_eq!(
                    events_rx
                        .recv_timeout(WAIT)
                        .expect("grant worker must reach its gate"),
                    "grant-worker-before-gate"
                );
                assert_eq!(
                    events_rx.recv_timeout(WAIT).unwrap_or_else(|_| panic!(
                        "grant worker did not acquire gate at {phase:?}"
                    )),
                    "grant-worker-gate-acquired"
                );
                let observed = tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase;
                worker_release_tx.send(()).unwrap();
                worker_thread.join().unwrap();
                observed
            };
        stop_release_tx.send(()).unwrap();
        assert_eq!(stop_thread.join().unwrap(), "stopped");
        assert_eq!(
            phase_when_worker_entered,
            GrantPhase::Failed,
            "the hard-stop settlement must be durable before recovery enters"
        );
        grant_workers_finish(&cp);
        assert_eq!(
            tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
            GrantPhase::Failed
        );
        assert!(launcher.launches.lock().unwrap().is_empty(), "{phase:?}");
    }
}

#[test]
fn mismatched_sandbox_is_positively_stopped_before_old_authority_rollback_and_registration() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, effective, _, owner) =
        operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let (registration_reached_tx, registration_reached_rx) = std::sync::mpsc::channel();
    let (registration_release_tx, registration_release_rx) = std::sync::mpsc::channel();
    let registration_release_rx = Arc::new(Mutex::new(registration_release_rx));
    let registration_paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new({
            let registration_release_rx = Arc::clone(&registration_release_rx);
            let registration_paused = Arc::clone(&registration_paused);
            move |point| {
                if point == "session-authority-registered"
                    && !registration_paused.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    registration_reached_tx.send(()).unwrap();
                    registration_release_rx.lock().unwrap().recv().unwrap();
                }
            }
        }),
    );
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();
    tunel_cp::testing::install_self_ref(&cp);
    tunel_cp::testing::run_write_grant(&cp, &id);
    let awaiting = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(awaiting.phase, GrantPhase::AwaitingRegistration);

    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let authority_before_mismatched_registration = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap()
        .execution
        .authority;
    let registration_cp = Arc::clone(&cp);
    let registration_owner = owner.clone();
    let replacement_generation = awaiting.replacement_generation.clone();
    let desired_revision = awaiting.desired_revision.clone();
    let mismatched_root = effective.writable_roots[0].clone();
    let registration = std::thread::spawn(move || {
        tunel_cp::testing::deliver_registered_shim_message(
            &registration_cp,
            tunel_cp::adapter::ShimToCp::SessionStarted {
                model_id: registration_owner,
                session_id: "session-8".into(),
                authority_generation: Some(replacement_generation),
                authority_revision: Some(desired_revision),
                resolved_sandbox: Some(ResolvedSandbox::Restricted {
                    writable_roots: vec![mismatched_root],
                }),
            },
        )
    });
    registration_reached_rx
        .recv_timeout(WAIT)
        .expect("registration must pause after registry authority promotion");
    let authority_after_mismatched_registration = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap()
        .execution
        .authority;
    registration_release_tx.send(()).unwrap();
    registration.join().unwrap().unwrap();
    assert_eq!(
        authority_after_mismatched_registration.effective_generation,
        authority_before_mismatched_registration.effective_generation,
        "mismatched registration must not publish an effective generation"
    );
    assert_eq!(
        authority_after_mismatched_registration.effective,
        authority_before_mismatched_registration.effective,
        "mismatched registration must not publish roots, revision, or sandbox"
    );
    grant_workers_finish(&cp);
    let rollback = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(rollback.phase, GrantPhase::RollingBack);
    assert!(rollback.replacement_stopped);
    let launches = launcher.launches.lock().unwrap();
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].1.as_deref(), Some("generation-2"));
    let rollback_generation = rollback.rollback_generation.as_deref().unwrap();
    assert_eq!(launches[1].1.as_deref(), Some(rollback_generation));
    assert_eq!(launches[1].2.as_ref().unwrap().revision, effective.revision);
    drop(launches);
    assert_eq!(launcher.stops.lock().unwrap().len(), 2);

    tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner.clone(),
            session_id: "session-8".into(),
            authority_generation: Some(rollback_generation.to_owned()),
            authority_revision: Some(effective.revision.clone()),
            resolved_sandbox: Some(ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    let failed = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(failed.phase, GrantPhase::Failed);
    assert_eq!(
        failed.resolution,
        Some(tunel_cp::grant::GrantResolution::RollbackRegistered)
    );
    assert_eq!(
        tunel_cp::testing::resident_record(&cp, &owner)
            .unwrap()
            .unwrap()
            .state,
        ResidentState::Running
    );
    let restored = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap()
        .execution
        .authority;
    assert_eq!(
        restored.effective_generation.as_deref(),
        Some(rollback_generation)
    );
    let restored_policy = restored.effective.unwrap();
    assert_eq!(restored_policy.revision, effective.revision);
    assert_eq!(restored_policy.writable_roots, effective.writable_roots);
    assert_eq!(restored_policy.sandbox, ResolvedSandbox::Unrestricted);
}

#[test]
fn terminal_grant_notice_waits_for_known_resume_and_replays_idempotently_after_daemon_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();
    tunel_cp::testing::install_self_ref(&cp);
    tunel_cp::testing::run_write_grant(&cp, &id);
    let awaiting = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(awaiting.phase, GrantPhase::AwaitingRegistration);

    let peer = tunel_cp::testing::connect_shim(&cp, &owner);
    peer.set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        tunel_cp::adapter::ShimToCp::Hello {
            model_id: owner.clone(),
        },
    )
    .unwrap();
    assert!(
        read_grant_notice(&peer).is_none(),
        "Hello is not a known resume"
    );
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );

    tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner.clone(),
            session_id: "session-8".into(),
            authority_generation: Some(awaiting.replacement_generation.clone()),
            authority_revision: Some(awaiting.desired_revision.clone()),
            resolved_sandbox: Some(ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    let first = read_grant_notice(&peer).expect("registered desired grant sends its outcome");
    assert_eq!(first["op"], "grant_outcome_notice");
    assert_eq!(first["operation_id"], id);
    assert_eq!(first["resolution"], "desired-registered");
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id)
            .unwrap()
            .outcome_notice_delivery,
        Some(tunel_cp::grant::GrantOutcomeNoticeDelivery::Dispatching)
    );

    // Simulate a crash between notice dispatch and acknowledgement.
    // A durable `GrantOutcomeNoticeDelivery::Dispatching` record must replay the same operation
    // id on authenticated owner-session registration.
    drop(peer);
    drop(cp);
    let reopened = cp_with_launcher(tmp.path(), launcher.clone());
    tunel_cp::testing::recover_write_grants(&reopened);
    let resumed_peer = tunel_cp::testing::connect_shim(&reopened, &owner);
    resumed_peer
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    tunel_cp::testing::deliver_registered_shim_message(
        &reopened,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner.clone(),
            session_id: "session-8".into(),
            authority_generation: Some(awaiting.replacement_generation.clone()),
            authority_revision: Some(awaiting.desired_revision.clone()),
            resolved_sandbox: Some(ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    let replay = read_grant_notice(&resumed_peer).expect("unacked notice is replayed");
    assert_eq!(replay["operation_id"], id);
    assert_eq!(replay["resolution"], "desired-registered");

    tunel_cp::testing::deliver_registered_shim_message(
        &reopened,
        tunel_cp::adapter::ShimToCp::GrantOutcomeAck {
            model_id: owner.clone(),
            operation_id: id.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        tunel_cp::testing::grant_operation(&reopened, &id)
            .unwrap()
            .outcome_notice_delivery,
        Some(tunel_cp::grant::GrantOutcomeNoticeDelivery::Delivered)
    );
    tunel_cp::testing::deliver_registered_shim_message(
        &reopened,
        tunel_cp::adapter::ShimToCp::GrantOutcomeAck {
            model_id: owner.clone(),
            operation_id: id.clone(),
        },
    )
    .unwrap();
    let final_peer = tunel_cp::testing::connect_shim(&reopened, &owner);
    final_peer
        .set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    tunel_cp::testing::deliver_registered_shim_message(
        &reopened,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner,
            session_id: "session-8".into(),
            authority_generation: Some(awaiting.replacement_generation),
            authority_revision: Some(awaiting.desired_revision),
            resolved_sandbox: Some(ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    assert!(read_grant_notice(&final_peer).is_none());
}

#[test]
fn a_native_event_outside_the_owners_session_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, _, owner) = authority_fixture(tmp.path());
    let cp = daemon_cp(tmp.path());
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let result = tunel_cp::testing::deliver_registered_shim_message(
        &cp,
        tunel_cp::adapter::ShimToCp::NativeEvent {
            model_id: owner.clone(),
            envelope: tunel_cp::native::NativeEventEnvelope {
                harness_session_id: "another-session".into(),
                native_agent_id: "native-child-1".into(),
                native_generation: Some(1),
                source_cursor: 1,
                event: tunel_cp::native::NativeEventKind::Child {
                    parent: None,
                    label: None,
                    name: None,
                    state: proto::payload::NativeState::Completed,
                },
            },
        },
    );
    assert!(result.is_err());
    let row = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap();
    assert_eq!(row.model_id, owner);
    assert!(row.parent_id.is_none());
}

#[test]
fn connected_request_access_returns_already_authorized_without_durable_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let (effective, _, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);

    let response = tunel_cp::testing::request_access(
        &cp,
        &owner,
        effective.writable_roots[0].to_str().unwrap(),
        "The path is already writable",
    );
    assert_eq!(
        response,
        tunel_cp::adapter::McpResponse::AlreadyAuthorized {
            detail: "the requested path is already writable".into(),
        }
    );

    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert!(
        pending.records().is_empty(),
        "already-authorized result created a pending card"
    );
    drop(pending);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(
        grants.operations().count(),
        0,
        "already-authorized result created a grant operation"
    );
}

#[test]
fn connected_request_access_returns_permanent_exclusion_without_durable_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let (effective, requested_root, owner) = authority_fixture(tmp.path());
    let excluded = AuthorityPolicy::compile(PolicyInput {
        writable_roots: effective.writable_roots.clone(),
        readonly_pins: effective.readonly_pins.clone(),
        permanent_exclusions: vec![requested_root.clone()],
        sandbox: effective.sandbox,
    })
    .unwrap();
    let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry
        .set_launch_authority(&owner, "generation-1", excluded.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            &owner,
            "generation-1",
            &excluded.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    drop(registry);
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);

    let response = tunel_cp::testing::request_access(
        &cp,
        &owner,
        requested_root.to_str().unwrap(),
        "The path is excluded",
    );
    assert_eq!(
        response,
        tunel_cp::adapter::McpResponse::Refused {
            reason: tunel_cp::adapter::RequestAccessRefusalReason::PermanentExclusion,
            detail: "this path is permanently excluded".into(),
        }
    );

    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert!(
        pending.records().is_empty(),
        "permanent exclusion created a pending card"
    );
    drop(pending);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(
        grants.operations().count(),
        0,
        "permanent exclusion created a grant operation"
    );
}

#[test]
fn connected_request_access_expansion_persists_one_typed_preapproval_card() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);

    let response = tunel_cp::testing::request_access(
        &cp,
        &owner,
        requested_root.to_str().unwrap(),
        "Write generated test artifacts",
    );
    let operation_id = match response {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending write grant, got {other:?}"),
    };

    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert_eq!(
        pending.records().len(),
        1,
        "expansion must persist exactly one approval card"
    );
    let card = &pending.records()[0];
    assert_eq!(card.target_kind, ApprovalTargetKind::WriteGrant);
    assert_eq!(card.operation_id.as_deref(), Some(operation_id.as_str()));
    assert_eq!(
        card.write_grant.as_ref().unwrap().operation_id,
        operation_id
    );
    assert!(matches!(card.request.card, ApprovalCard::WriteGrant { .. }));
    drop(pending);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(
        grants.operations().count(),
        0,
        "preapproval must not create approved grant state"
    );
}

#[test]
fn request_access_write_grant_card_cap_refuses_without_trace_or_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);

    for index in 0..tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS {
        let path = requested_root.join(format!("cap-{index}"));
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            tunel_cp::testing::request_access(
                &cp,
                &owner,
                path.to_str().unwrap(),
                "Need a generated output directory",
            ),
            tunel_cp::adapter::McpResponse::Pending { .. }
        ));
    }
    let extra = requested_root.join("over-cap");
    std::fs::create_dir_all(&extra).unwrap();
    assert_eq!(
        tunel_cp::testing::request_access(
            &cp,
            &owner,
            extra.to_str().unwrap(),
            "Need one more generated output directory",
        ),
        tunel_cp::adapter::McpResponse::Refused {
            reason: tunel_cp::adapter::RequestAccessRefusalReason::PendingGrantCapacity,
            detail: "too many write-access requests are already awaiting approval".into(),
        }
    );

    let trace = std::fs::read_to_string(tmp.path().join("store/trace%2Fowner-1.jsonl")).unwrap();
    assert_eq!(
        trace.matches("approval_request").count(),
        tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS
    );
    drop(_peer);
    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert_eq!(
        pending
            .records()
            .iter()
            .filter(|record| record.target_kind == ApprovalTargetKind::WriteGrant)
            .count(),
        tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS
    );
    drop(pending);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(grants.operations().count(), 0);
}

#[test]
fn request_access_reuses_an_exact_duplicate_at_the_write_grant_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let first_path = requested_root.join("duplicate-at-cap");
    std::fs::create_dir_all(&first_path).unwrap();
    let first_operation = match tunel_cp::testing::request_access(
        &cp,
        &owner,
        first_path.to_str().unwrap(),
        "Need a generated output directory",
    ) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending grant, got {other:?}"),
    };
    for index in 1..tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS {
        let path = requested_root.join(format!("duplicate-fill-{index}"));
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            tunel_cp::testing::request_access(
                &cp,
                &owner,
                path.to_str().unwrap(),
                "Need a generated output directory",
            ),
            tunel_cp::adapter::McpResponse::Pending { .. }
        ));
    }
    let over_cap = requested_root.join("duplicate-over-cap");
    std::fs::create_dir_all(&over_cap).unwrap();
    assert!(matches!(
        tunel_cp::testing::request_access(
            &cp,
            &owner,
            over_cap.to_str().unwrap(),
            "Need one more output directory",
        ),
        tunel_cp::adapter::McpResponse::Refused {
            reason: tunel_cp::adapter::RequestAccessRefusalReason::PendingGrantCapacity,
            ..
        }
    ));
    assert_eq!(
        tunel_cp::testing::request_access(
            &cp,
            &owner,
            first_path.to_str().unwrap(),
            "Need a generated output directory",
        ),
        tunel_cp::adapter::McpResponse::Pending {
            operation_id: first_operation,
        }
    );
    drop(_peer);
    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert_eq!(
        pending.records().len(),
        tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS
    );
}

#[test]
fn settling_one_write_grant_releases_exactly_one_capacity_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let mut first = None;
    for index in 0..tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS {
        let path = requested_root.join(format!("settle-fill-{index}"));
        std::fs::create_dir_all(&path).unwrap();
        let operation_id = match tunel_cp::testing::request_access(
            &cp,
            &owner,
            path.to_str().unwrap(),
            "Need a generated output directory",
        ) {
            tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
            other => panic!("expected a pending grant, got {other:?}"),
        };
        first.get_or_insert(operation_id);
    }
    let denied = requested_root.join("settle-before");
    std::fs::create_dir_all(&denied).unwrap();
    assert!(matches!(
        tunel_cp::testing::request_access(
            &cp,
            &owner,
            denied.to_str().unwrap(),
            "Need another output directory",
        ),
        tunel_cp::adapter::McpResponse::Refused {
            reason: tunel_cp::adapter::RequestAccessRefusalReason::PendingGrantCapacity,
            ..
        }
    ));
    let operation_id = first.unwrap();
    assert_eq!(
        tunel_cp::testing::approve_write_grant(
            &cp,
            &owner,
            &offered_card(tmp.path(), &operation_id),
            &operation_id,
            "decline",
        ),
        "declined"
    );
    let replacement = requested_root.join("settle-after");
    std::fs::create_dir_all(&replacement).unwrap();
    assert!(matches!(
        tunel_cp::testing::request_access(
            &cp,
            &owner,
            replacement.to_str().unwrap(),
            "Need a replacement output directory",
        ),
        tunel_cp::adapter::McpResponse::Pending { .. }
    ));
    drop(_peer);
    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert_eq!(
        pending.records().len(),
        tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS
    );
}

#[test]
fn concurrent_final_write_grant_slot_has_one_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    for index in 0..tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS - 1 {
        let path = requested_root.join(format!("concurrent-fill-{index}"));
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            tunel_cp::testing::request_access(
                &cp,
                &owner,
                path.to_str().unwrap(),
                "Need a generated output directory",
            ),
            tunel_cp::adapter::McpResponse::Pending { .. }
        ));
    }
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let contenders: Vec<_> = (0..2)
        .map(|index| {
            let cp = cp.clone();
            let owner = owner.clone();
            let barrier = Arc::clone(&barrier);
            let path = requested_root.join(format!("concurrent-final-{index}"));
            std::fs::create_dir_all(&path).unwrap();
            std::thread::spawn(move || {
                barrier.wait();
                tunel_cp::testing::request_access(
                    &cp,
                    &owner,
                    path.to_str().unwrap(),
                    "Need a final output directory",
                )
            })
        })
        .collect();
    barrier.wait();
    let outcomes: Vec<_> = contenders
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, tunel_cp::adapter::McpResponse::Pending { .. }))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(
                outcome,
                tunel_cp::adapter::McpResponse::Refused {
                    reason: tunel_cp::adapter::RequestAccessRefusalReason::PendingGrantCapacity,
                    ..
                }
            ))
            .count(),
        1
    );
    drop(_peer);
    drop(cp);
    let pending = PendingStore::load_or_create(&tunel_cp::pending::path_beside(
        &tmp.path().join("registry.json"),
    ))
    .unwrap();
    assert_eq!(
        pending.records().len(),
        tunel_cp::daemon::MAX_PENDING_WRITE_GRANTS
    );
}

#[test]
fn hard_stop_before_approval_revalidation_makes_allow_stale_without_recovery_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let path = requested_root.join("stop-before-revalidation");
    std::fs::create_dir_all(&path).unwrap();
    let operation_id = match tunel_cp::testing::request_access(
        &cp,
        &owner,
        path.to_str().unwrap(),
        "Need a generated output directory",
    ) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending grant, got {other:?}"),
    };
    let request_id = offered_card(tmp.path(), &operation_id);
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new({
            let release_rx = Arc::clone(&release_rx);
            move |point| {
                if point == "write-grant-approval-before-gate" {
                    events_tx.send(point).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                }
            }
        }),
    );
    let approval_cp = Arc::clone(&cp);
    let approval_owner = owner.clone();
    let approval_request = request_id.clone();
    let approval_operation = operation_id.clone();
    let approval = std::thread::spawn(move || {
        tunel_cp::testing::approve_write_grant(
            &approval_cp,
            &approval_owner,
            &approval_request,
            &approval_operation,
            "allow",
        )
    });
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        "write-grant-approval-before-gate"
    );
    assert_eq!(
        cp.stop_resident(&owner, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );
    release_tx.send(()).unwrap();
    assert_eq!(approval.join().unwrap(), "stale");
    assert!(tunel_cp::testing::grant_operation(&cp, &operation_id).is_none());
    tunel_cp::testing::recover_write_grants(&cp);
    assert_eq!(
        tunel_cp::testing::resume_resident(&cp, &owner, None).unwrap(),
        "resumed"
    );
    tunel_cp::testing::recover_write_grants(&cp);
    assert_eq!(
        launcher.launches.lock().unwrap().len(),
        1,
        "only the later resume may launch"
    );
}

#[test]
fn hard_stop_waits_for_revalidated_allow_and_settles_inserted_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let path = requested_root.join("stop-after-revalidation");
    std::fs::create_dir_all(&path).unwrap();
    let operation_id = match tunel_cp::testing::request_access(
        &cp,
        &owner,
        path.to_str().unwrap(),
        "Need a generated output directory",
    ) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending grant, got {other:?}"),
    };
    let request_id = offered_card(tmp.path(), &operation_id);
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let (approval_release_tx, approval_release_rx) = std::sync::mpsc::channel();
    let approval_release_rx = Arc::new(Mutex::new(approval_release_rx));
    let (stop_release_tx, stop_release_rx) = std::sync::mpsc::channel();
    let stop_release_rx = Arc::new(Mutex::new(stop_release_rx));
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new({
            let approval_release_rx = Arc::clone(&approval_release_rx);
            let stop_release_rx = Arc::clone(&stop_release_rx);
            move |point| match point {
                "write-grant-approval-after-revalidation" => {
                    events_tx.send(point).unwrap();
                    approval_release_rx.lock().unwrap().recv().unwrap();
                }
                "hard-stop-before-gate" => {
                    events_tx.send(point).unwrap();
                    stop_release_rx.lock().unwrap().recv().unwrap();
                }
                "hard-stop-gate-acquired" => events_tx.send(point).unwrap(),
                _ => {}
            }
        }),
    );
    let approval_cp = Arc::clone(&cp);
    let approval_owner = owner.clone();
    let approval_request = request_id.clone();
    let approval_operation = operation_id.clone();
    let approval = std::thread::spawn(move || {
        tunel_cp::testing::approve_write_grant(
            &approval_cp,
            &approval_owner,
            &approval_request,
            &approval_operation,
            "allow",
        )
    });
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        "write-grant-approval-after-revalidation"
    );
    let stop_cp = Arc::clone(&cp);
    let stop_owner = owner.clone();
    let stop = std::thread::spawn(move || {
        stop_cp
            .stop_resident(&stop_owner, tunel_cp::daemon::StopMode::Stop)
            .unwrap()
    });
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        "hard-stop-before-gate"
    );
    stop_release_tx.send(()).unwrap();
    let stop_entered_gate_while_approval_held =
        events_rx.recv_timeout(Duration::from_millis(100)).ok();
    approval_release_tx.send(()).unwrap();
    assert_eq!(approval.join().unwrap(), "pending");
    assert_eq!(stop.join().unwrap(), "stopped");
    assert!(
        stop_entered_gate_while_approval_held.is_none(),
        "Hard Stop passed the owner gate before approval completed its durable insert"
    );
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &operation_id)
            .unwrap()
            .phase,
        GrantPhase::Failed
    );
    tunel_cp::testing::recover_write_grants(&cp);
    assert!(launcher.launches.lock().unwrap().is_empty());
}

#[test]
fn hard_stop_waits_until_allow_removes_card_after_operation_insertion() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, requested_root, owner) = authority_fixture(tmp.path());
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let path = requested_root.join("stop-after-operation-insert");
    std::fs::create_dir_all(&path).unwrap();
    let operation_id = match tunel_cp::testing::request_access(
        &cp,
        &owner,
        path.to_str().unwrap(),
        "Need a generated output directory",
    ) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending grant, got {other:?}"),
    };
    let request_id = offered_card(tmp.path(), &operation_id);
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let (approval_release_tx, approval_release_rx) = std::sync::mpsc::channel();
    let approval_release_rx = Arc::new(Mutex::new(approval_release_rx));
    let (stop_release_tx, stop_release_rx) = std::sync::mpsc::channel();
    let stop_release_rx = Arc::new(Mutex::new(stop_release_rx));
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new({
            let approval_release_rx = Arc::clone(&approval_release_rx);
            let stop_release_rx = Arc::clone(&stop_release_rx);
            move |point| match point {
                "write-grant-approval-operation-inserted" => {
                    events_tx.send(point).unwrap();
                    approval_release_rx.lock().unwrap().recv().unwrap();
                }
                "hard-stop-before-gate" => {
                    events_tx.send(point).unwrap();
                    stop_release_rx.lock().unwrap().recv().unwrap();
                }
                "hard-stop-gate-acquired" => events_tx.send(point).unwrap(),
                _ => {}
            }
        }),
    );
    let approval_cp = Arc::clone(&cp);
    let approval_owner = owner.clone();
    let approval_request = request_id.clone();
    let approval_operation = operation_id.clone();
    let approval = std::thread::spawn(move || {
        tunel_cp::testing::approve_write_grant(
            &approval_cp,
            &approval_owner,
            &approval_request,
            &approval_operation,
            "allow",
        )
    });
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        "write-grant-approval-operation-inserted"
    );
    let stop_cp = Arc::clone(&cp);
    let stop_owner = owner.clone();
    let stop = std::thread::spawn(move || {
        stop_cp
            .stop_resident(&stop_owner, tunel_cp::daemon::StopMode::Stop)
            .unwrap()
    });
    assert_eq!(
        events_rx.recv_timeout(WAIT).unwrap(),
        "hard-stop-before-gate"
    );
    stop_release_tx.send(()).unwrap();
    let stop_entered_gate_while_approval_held =
        events_rx.recv_timeout(Duration::from_millis(100)).ok();
    approval_release_tx.send(()).unwrap();
    assert_eq!(approval.join().unwrap(), "pending");
    assert_eq!(stop.join().unwrap(), "stopped");
    assert!(
        stop_entered_gate_while_approval_held.is_none(),
        "Hard Stop passed the owner gate before approval removed its pending card"
    );
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &operation_id)
            .unwrap()
            .phase,
        GrantPhase::Failed
    );
    tunel_cp::testing::recover_write_grants(&cp);
    assert!(launcher.launches.lock().unwrap().is_empty());
}

fn connected_pending_grant(
    tmp: &std::path::Path,
    launcher: Arc<LifecycleRecordingLauncher>,
) -> (Arc<tunel_cp::daemon::Cp>, UnixStream, String, String, u64) {
    let (_, requested_root, owner) = authority_fixture(tmp);
    let cp = cp_with_launcher(tmp, launcher);
    let peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let path = requested_root.join("expiry-boundary");
    std::fs::create_dir_all(&path).unwrap();
    let operation_id = match tunel_cp::testing::request_access(
        &cp,
        &owner,
        path.to_str().unwrap(),
        "Need a generated output directory",
    ) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected a pending grant, got {other:?}"),
    };
    let request_id = offered_card(tmp, &operation_id);
    let pending =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&tmp.join("registry.json")))
            .unwrap();
    let asked_at = pending
        .records()
        .iter()
        .find(|record| record.request_id == request_id)
        .unwrap()
        .asked_at;
    drop(pending);
    (cp, peer, owner, operation_id, asked_at)
}

#[test]
fn write_grant_allow_is_expired_at_the_exact_boundary_without_authority_effect() {
    let tmp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let (cp, peer, owner, operation_id, asked_at) =
        connected_pending_grant(tmp.path(), launcher.clone());
    let outcome = tunel_cp::testing::approve_write_grant_at(
        &cp,
        &owner,
        &offered_card(tmp.path(), &operation_id),
        &operation_id,
        "allow",
        asked_at + tunel_cp::daemon::APPROVAL_EXPIRY.as_millis() as u64,
    );
    assert_eq!(outcome, "expired");
    assert!(tunel_cp::testing::grant_operation(&cp, &operation_id).is_none());
    assert!(tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty());
    assert_eq!(tunel_cp::testing::grant_worker_claim_count(&cp), 0);
    assert!(launcher.launches.lock().unwrap().is_empty());
    drop(peer);
    drop(cp);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(grants.operations().count(), 0);
}

#[test]
fn write_grant_allow_one_millisecond_before_expiry_remains_answerable() {
    let tmp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let (cp, peer, owner, operation_id, asked_at) =
        connected_pending_grant(tmp.path(), launcher.clone());
    let outcome = tunel_cp::testing::approve_write_grant_at(
        &cp,
        &owner,
        &offered_card(tmp.path(), &operation_id),
        &operation_id,
        "allow",
        asked_at + tunel_cp::daemon::APPROVAL_EXPIRY.as_millis() as u64 - 1,
    );
    assert_eq!(outcome, "pending");
    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &operation_id)
            .unwrap()
            .phase,
        GrantPhase::ApprovedDesired
    );
    assert!(tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty());
    assert_eq!(tunel_cp::testing::grant_worker_claim_count(&cp), 0);
    assert!(launcher.launches.lock().unwrap().is_empty());
    drop(peer);
    drop(cp);
}

#[test]
fn write_grant_allow_rechecks_expiry_after_waiting_for_owner_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let (cp, peer, owner, operation_id, asked_at) =
        connected_pending_grant(tmp.path(), launcher.clone());
    let boundary = asked_at + tunel_cp::daemon::APPROVAL_EXPIRY.as_millis() as u64;
    let (before_gate_tx, before_gate_rx) = std::sync::mpsc::channel();
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new(move |point| {
            if point == "write-grant-approval-before-gate" {
                before_gate_tx.send(()).unwrap();
            }
        }),
    );

    let request_id = offered_card(tmp.path(), &operation_id);
    let result = tunel_cp::testing::with_stop_gate_held(&cp, &owner, || {
        let cp = cp.clone();
        let owner = owner.clone();
        let operation_id = operation_id.clone();
        let approval = std::thread::spawn(move || {
            tunel_cp::testing::approve_write_grant_at_readings(
                &cp,
                &owner,
                &request_id,
                &operation_id,
                "allow",
                boundary - 1,
                boundary,
            )
        });
        before_gate_rx
            .recv_timeout(WAIT)
            .expect("approval must reach the owner gate while it is held");
        approval
    });
    assert_eq!(result.join().unwrap(), "expired");
    assert!(tunel_cp::testing::grant_operation(&cp, &operation_id).is_none());
    assert!(tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty());
    assert_eq!(tunel_cp::testing::grant_worker_claim_count(&cp), 0);
    assert!(launcher.launches.lock().unwrap().is_empty());
    drop(peer);
    drop(cp);
    let grants = GrantStore::open(&tmp.path().join("store")).unwrap();
    assert_eq!(grants.operations().count(), 0);
}

const SANDBOX_SENTENCE: &str =
    "The sandbox on the server is missing or out of date. Run the installer again at the desk.";

/// Returns `StopOutcome::Stopped` and refuses launches with `SandboxUnavailable`. Liveness is
/// independently configurable.
struct NoSandboxLauncher {
    liveness: Mutex<Liveness>,
}

impl NoSandboxLauncher {
    fn new(liveness: Liveness) -> Self {
        Self {
            liveness: Mutex::new(liveness),
        }
    }
}

impl ResidentLauncher for NoSandboxLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        Err(anyhow::Error::new(
            tunel_cp::sandbox_policy::SandboxUnavailable {
                detail: format!("{} was not started: no sandbox", spec.unit),
            },
        ))
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        self.liveness.lock().unwrap().clone()
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// `(phase, reason)` of every write-grant phase record in the owner's trace,
/// oldest first.
fn grant_phase_records(tmp: &std::path::Path, owner: &str) -> Vec<(String, Option<String>)> {
    let store = tunel_cp::store::TraceStore::open(&tmp.join("store"), u64::MAX).unwrap();
    store
        .range(&format!("trace/{owner}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|frame| frame.body)
        .filter(|body| body["subtype"] == "write-grant-phase")
        .map(|body| {
            (
                body["phase"].as_str().unwrap().to_owned(),
                body["reason"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// A refused replacement remains in `GrantPhase::AwaitingRegistration`. Re-record that phase
/// with the sandbox repair instruction.
#[test]
fn a_replacement_refused_for_the_sandbox_re_records_its_phase_with_the_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let cp = cp_with_launcher(tmp.path(), Arc::new(NoSandboxLauncher::new(Liveness::Gone)));
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();

    tunel_cp::testing::run_write_grant(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::AwaitingRegistration
    );
    let records = grant_phase_records(tmp.path(), &owner);
    assert_eq!(
        records[records.len() - 2..],
        [
            ("awaiting-registration".to_owned(), None),
            (
                "awaiting-registration".to_owned(),
                Some(SANDBOX_SENTENCE.to_owned())
            ),
        ],
        "{records:?}"
    );
}

/// With `Liveness::Gone`, a refused rollback reaches `GrantPhase::Failed` and records the sandbox
/// repair instruction.
#[test]
fn a_rollback_refused_for_the_sandbox_that_fails_says_so_with_the_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::RollingBack);
    let id = operation.id;
    let cp = cp_with_launcher(tmp.path(), Arc::new(NoSandboxLauncher::new(Liveness::Gone)));

    tunel_cp::testing::run_grant_rollback(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::Failed,
        "this case exercises the transition to failed"
    );
    assert_eq!(
        grant_phase_records(tmp.path(), &owner),
        [("failed".to_owned(), Some(SANDBOX_SENTENCE.to_owned()))]
    );
}

/// Without `Liveness::Gone`, a refused rollback stays in `GrantPhase::RollingBack` and records the
/// sandbox repair instruction.
#[test]
fn a_rollback_refused_for_the_sandbox_that_stays_rolling_back_says_so_with_the_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::RollingBack);
    let id = operation.id;
    let cp = cp_with_launcher(
        tmp.path(),
        Arc::new(NoSandboxLauncher::new(Liveness::Alive)),
    );

    tunel_cp::testing::run_grant_rollback(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::RollingBack,
        "this case exercises the transition not being made"
    );
    assert_eq!(
        grant_phase_records(tmp.path(), &owner),
        [("rolling-back".to_owned(), Some(SANDBOX_SENTENCE.to_owned()))]
    );
}

/// Once `Liveness::Gone` permits `GrantPhase::Failed`, publish that phase so the phone agrees with
/// the store. This retry has no launch error to report.
#[test]
fn a_rollback_retried_after_its_unit_is_gone_records_that_it_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::RollingBack);
    let id = operation.id;
    let launcher = Arc::new(NoSandboxLauncher::new(Liveness::Alive));
    let cp = cp_with_launcher(tmp.path(), launcher.clone());

    tunel_cp::testing::run_grant_rollback(&cp, &id);
    let stayed = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(stayed.phase, GrantPhase::RollingBack);
    assert!(stayed.rollback_may_have_started);

    *launcher.liveness.lock().unwrap() = Liveness::Gone;
    tunel_cp::testing::run_grant_rollback(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::Failed
    );
    assert_eq!(
        grant_phase_records(tmp.path(), &owner),
        [
            ("rolling-back".to_owned(), Some(SANDBOX_SENTENCE.to_owned())),
            ("failed".to_owned(), None),
        ]
    );
}

/// Changes the grant from `from` to `to` during launch, then returns `SandboxUnavailable`.
struct MovedOnLauncher {
    cp: std::sync::OnceLock<std::sync::Weak<tunel_cp::daemon::Cp>>,
    operation_id: String,
    from: GrantPhase,
    to: GrantPhase,
    evidence: GrantTransitionEvidence,
}

impl ResidentLauncher for MovedOnLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        let cp = self.cp.get().unwrap().upgrade().unwrap();
        tunel_cp::testing::move_grant_phase(
            &cp,
            &self.operation_id,
            self.from,
            self.to,
            self.evidence.clone(),
        )
        .unwrap();
        Err(anyhow::Error::new(
            tunel_cp::sandbox_policy::SandboxUnavailable {
                detail: format!("{} was not started: no sandbox", spec.unit),
            },
        ))
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

fn moved_on_cp(
    tmp: &std::path::Path,
    operation_id: &str,
    from: GrantPhase,
    to: GrantPhase,
    evidence: GrantTransitionEvidence,
) -> Arc<tunel_cp::daemon::Cp> {
    let launcher = Arc::new(MovedOnLauncher {
        cp: std::sync::OnceLock::new(),
        operation_id: operation_id.to_owned(),
        from,
        to,
        evidence,
    });
    let cp = cp_with_launcher(tmp, launcher.clone());
    launcher.cp.set(Arc::downgrade(&cp)).unwrap();
    cp
}

/// A concurrent transition to `GrantPhase::RollingBack` must prevent publication of a stale
/// `GrantPhase::AwaitingRegistration` reason.
#[test]
fn a_replacement_refused_for_the_sandbox_after_the_grant_moved_on_records_nothing_more() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::ApprovedDesired);
    let id = operation.id.clone();
    let cp = moved_on_cp(
        tmp.path(),
        &id,
        GrantPhase::AwaitingRegistration,
        GrantPhase::RollingBack,
        GrantTransitionEvidence::HarnessConfigurationChanged,
    );
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();

    tunel_cp::testing::run_write_grant(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::RollingBack,
        "this case exercises a grant that moved on"
    );
    let records = grant_phase_records(tmp.path(), &owner);
    assert!(
        records.iter().all(|(_, reason)| reason.is_none()),
        "{records:?}"
    );
}

/// A concurrent transition to `GrantPhase::Failed` must prevent publication of a stale
/// `GrantPhase::RollingBack` reason.
#[test]
fn a_rollback_refused_for_the_sandbox_after_the_grant_moved_on_records_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (operation, _, _, owner) = operation_fixture(tmp.path(), GrantPhase::RollingBack);
    let id = operation.id;
    let cp = moved_on_cp(
        tmp.path(),
        &id,
        GrantPhase::RollingBack,
        GrantPhase::Failed,
        GrantTransitionEvidence::NoProcessesRemain,
    );

    tunel_cp::testing::run_grant_rollback(&cp, &id);

    assert_eq!(
        tunel_cp::testing::grant_operation(&cp, &id).unwrap().phase,
        GrantPhase::Failed,
        "this case exercises a grant that moved on"
    );
    assert_eq!(grant_phase_records(tmp.path(), &owner), []);
}

fn offered_card(tmp: &std::path::Path, operation_id: &str) -> String {
    let store =
        PendingStore::load_or_create(&tunel_cp::pending::path_beside(&tmp.join("registry.json")))
            .unwrap();
    let mut matching = store
        .records()
        .iter()
        .filter(|r| r.operation_id.as_deref() == Some(operation_id));
    let record = matching.next().expect("pending grant");
    assert_eq!(record.request_id, record.request.request_id);
    assert!(
        matching.next().is_none(),
        "multiple offers for one operation"
    );
    record.request_id.clone()
}

fn ask_grant(
    cp: &tunel_cp::daemon::Cp,
    owner: &str,
    path: &std::path::Path,
    reason: &str,
) -> String {
    match tunel_cp::testing::request_access(cp, owner, path.to_str().unwrap(), reason) {
        tunel_cp::adapter::McpResponse::Pending { operation_id } => operation_id,
        other => panic!("expected pending grant, got {other:?}"),
    }
}

#[test]
fn a_new_offer_never_accepts_an_answer_to_a_declined_or_expired_card() {
    for expire in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (cp, peer, owner, operation, asked_at) =
            connected_pending_grant(tmp.path(), Arc::new(LifecycleRecordingLauncher::new()));
        let path = tmp.path().join("generated/expiry-boundary");
        let first = offered_card(tmp.path(), &operation);
        let decide = |id: &str, word: &str| {
            tunel_cp::testing::approve_write_grant(&cp, &owner, id, &operation, word)
        };
        if expire {
            assert_eq!(
                tunel_cp::testing::approve_write_grant_at(
                    &cp,
                    &owner,
                    &first,
                    &operation,
                    "allow",
                    asked_at + tunel_cp::daemon::APPROVAL_EXPIRY.as_millis() as u64
                ),
                "expired"
            );
        } else {
            assert_eq!(decide(&first, "decline"), "declined");
        }
        assert_eq!(
            ask_grant(&cp, &owner, &path, "Request output again"),
            operation
        );
        let next = offered_card(tmp.path(), &operation);
        assert_ne!(first, next, "a closed card id must never be reused");
        assert_eq!(
            ask_grant(&cp, &owner, &path, "Same live request"),
            operation
        );
        assert_eq!(decide(&first, "allow"), "stale");
        assert_eq!(decide(&first, "decline"), "stale");
        assert_eq!(offered_card(tmp.path(), &operation), next);
        assert!(tunel_cp::testing::grant_operation(&cp, &operation).is_none());
        drop(peer);
        drop(cp);
        let reopened = cp_with_launcher(tmp.path(), Arc::new(LifecycleRecordingLauncher::new()));
        assert_eq!(
            tunel_cp::testing::approve_write_grant(&reopened, &owner, &next, &operation, "decline"),
            "declined"
        );
        assert!(tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty());
    }
}

#[test]
fn concurrent_identical_offers_publish_one_card_and_one_trace() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let (_, root, owner) = authority_fixture(tmp.path());
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let (observed, events) = std::sync::mpsc::channel();
    let (release, parked) = std::sync::mpsc::channel();
    let parked = Mutex::new(parked);
    let first = AtomicBool::new(true);
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new(move |point| {
            if point == "write-offer-after-miss" {
                let park = first.swap(false, Ordering::SeqCst);
                observed.send(point).unwrap();
                if park {
                    parked.lock().unwrap().recv_timeout(WAIT).unwrap();
                }
            } else if point == "write-offer-contended" {
                observed.send(point).unwrap();
            }
        }),
    );
    let (operation, signal) = std::thread::scope(|scope| {
        let a = scope.spawn(|| ask_grant(&cp, &owner, &root, "Write report"));
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "write-offer-after-miss");
        let b = scope.spawn(|| ask_grant(&cp, &owner, &root, "Write a different report"));
        let signal = events.recv_timeout(WAIT).unwrap();
        release.send(()).unwrap();
        let operation = a.join().unwrap();
        assert_eq!(b.join().unwrap(), operation);
        (operation, signal)
    });
    let id = offered_card(tmp.path(), &operation);
    assert_eq!(signal, "write-offer-contended");
    assert_eq!(
        tunel_cp::testing::pending_approval_counts(&cp).get(&owner),
        Some(&1)
    );
    tunel_cp::testing::set_session(&cp, &owner, "different-session").unwrap();
    assert!(matches!(
        tunel_cp::testing::request_access(&cp, &owner, root.to_str().unwrap(), "Changed session"),
        tunel_cp::adapter::McpResponse::Refused {
            reason: tunel_cp::adapter::RequestAccessRefusalReason::ExistingRequestBindingChanged,
            ..
        }
    ));
    assert_eq!(
        tunel_cp::testing::approve_write_grant(&cp, &owner, &id, &operation, "decline"),
        "declined"
    );
    assert!(tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty());
    drop(cp);
    let store = tunel_cp::store::TraceStore::open(&tmp.path().join("store"), u64::MAX).unwrap();
    let cards: Vec<_> = store
        .range(&format!("trace/{owner}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .filter(|body| body["subtype"] == "approval_request")
        .map(|body| body["request_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(cards, [id]);
}

fn register_launch(
    cp: &Arc<tunel_cp::daemon::Cp>,
    owner: &str,
    sandbox: ResolvedSandbox,
) -> UnixStream {
    let authority = tunel_cp::testing::resident_record(cp, owner)
        .unwrap()
        .unwrap()
        .execution
        .authority;
    let peer = tunel_cp::testing::connect_shim(cp, owner);
    tunel_cp::testing::deliver_registered_shim_message(
        cp,
        tunel_cp::adapter::ShimToCp::SessionStarted {
            model_id: owner.into(),
            session_id: "session-8".into(),
            authority_generation: authority.launch_generation,
            authority_revision: Some(authority.launch_policy.unwrap().revision),
            resolved_sandbox: Some(sandbox),
        },
    )
    .unwrap();
    let row = tunel_cp::testing::resident_record(cp, owner)
        .unwrap()
        .unwrap();
    assert_eq!(row.state, ResidentState::Running);
    assert!(row.execution.authority.can_delegate());
    peer
}

fn signed_grant(cp: &Arc<tunel_cp::daemon::Cp>, owner: &str, id: &str, nonce: &str) {
    let frame = signed_approval_frame(serde_json::json!({
        "action":"approval_response", "model_id":owner, "request_id":id,
        "target_kind":"write_grant", "decision":"allow", "nonce":nonce,
    }));
    tunel_cp::testing::deliver(
        cp,
        proto::link::TunToCp::Inbound {
            device_id: "device-1".into(),
            frame,
        },
    )
    .unwrap();
    grant_workers_finish(cp);
}

fn grant_and_register(
    tmp: &std::path::Path,
    cp: &Arc<tunel_cp::daemon::Cp>,
    owner: &str,
    name: &str,
) -> (String, UnixStream) {
    let path = tmp.join(name);
    std::fs::create_dir_all(&path).unwrap();
    let op = ask_grant(cp, owner, &path, "Write generated reports");
    signed_grant(cp, owner, &offered_card(tmp, &op), name);
    let operation = tunel_cp::testing::grant_operation(cp, &op).expect("signed grant admitted");
    assert_eq!(operation.phase, GrantPhase::AwaitingRegistration);
    let peer = register_launch(cp, owner, ResolvedSandbox::Unrestricted);
    let stored = tunel_cp::testing::grant_operation(cp, &op).unwrap();
    assert_eq!(stored.phase, GrantPhase::Effective);
    assert!(stored
        .registered_desired_policy
        .unwrap()
        .writable_roots
        .contains(&path));
    (op, peer)
}

fn pick_up(cp: &Arc<tunel_cp::daemon::Cp>, owner: &str, sandbox: ResolvedSandbox) -> UnixStream {
    assert_eq!(
        cp.stop_resident(owner, tunel_cp::daemon::StopMode::Stop)
            .unwrap(),
        "stopped"
    );
    assert_eq!(
        tunel_cp::testing::resume_resident(cp, owner, None).unwrap(),
        "resumed"
    );
    register_launch(cp, owner, sandbox)
}

#[test]
fn a_refused_grant_after_pick_up_remains_answerable_without_a_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let sandbox = ResolvedSandbox::Restricted {
        writable_roots: vec![tmp.path().to_owned()],
    };
    let (_, path, owner) = authority_fixture(tmp.path());
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let cp = cp_with_launcher(tmp.path(), launcher.clone());
    let _initial = tunel_cp::testing::connect_shim(&cp, &owner);
    let (first, _effective) = grant_and_register(tmp.path(), &cp, &owner, "first");
    let _new_peer = pick_up(&cp, &owner, sandbox.clone());
    let stored = tunel_cp::testing::grant_operation(&cp, &first).unwrap();
    let authority = tunel_cp::testing::resident_record(&cp, &owner)
        .unwrap()
        .unwrap()
        .execution
        .authority;
    assert_ne!(
        authority.effective_generation.as_deref(),
        Some(stored.replacement_generation.as_str())
    );
    let current = authority.effective.unwrap();
    assert_eq!(current.revision, stored.desired_revision);
    assert_eq!(current.sandbox, sandbox);
    let op = ask_grant(&cp, &owner, &path, "Write new reports");
    let card = offered_card(tmp.path(), &op);
    let launches = launcher.launches.lock().unwrap().len();
    let decision = |word| tunel_cp::testing::approve_write_grant(&cp, &owner, &card, &op, word);
    assert_eq!(decision("allow"), "invalid");
    assert_eq!(offered_card(tmp.path(), &op), card);
    assert!(tunel_cp::testing::grant_operation(&cp, &op).is_none());
    assert_eq!(tunel_cp::testing::grant_worker_claim_count(&cp), 0);
    assert_eq!(launcher.launches.lock().unwrap().len(), launches);
    assert_eq!(decision("decline"), "declined");
}

#[test]
fn grant_io_failure_preserves_the_offer_for_decline() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, _peer, owner, op, _) =
        connected_pending_grant(tmp.path(), Arc::new(LifecycleRecordingLauncher::new()));
    let card = offered_card(tmp.path(), &op);
    let path = GrantStore::path_under_store(&tmp.path().join("store"));
    std::fs::create_dir_all(path).unwrap();
    let decision = |word| tunel_cp::testing::approve_write_grant(&cp, &owner, &card, &op, word);
    assert_eq!(decision("allow"), "busy");
    assert_eq!(offered_card(tmp.path(), &op), card);
    assert!(tunel_cp::testing::grant_operation(&cp, &op).is_none());
    assert_eq!(decision("decline"), "declined");
}

#[test]
fn an_unanswered_offer_does_not_hold_up_another_resident() {
    let tmp = tempfile::tempdir().unwrap();
    let (policy, path, owner) = authority_fixture(tmp.path());
    let other = "owner-2";
    {
        let mut registry = Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
        let mut row = registry.get(&owner).unwrap().clone();
        row.model_id = other.into();
        row.unit = tunel_cp::launcher::unit_for(other);
        row.session_id = Some("session-9".into());
        row.execution = Default::default();
        registry.insert(row).unwrap();
        registry
            .set_launch_authority(other, "other-generation", policy.clone())
            .unwrap();
        assert!(registry
            .register_authority(
                other,
                "other-generation",
                &policy.revision,
                ResolvedSandbox::Unrestricted
            )
            .unwrap());
    }
    let cp = cp_with_launcher(tmp.path(), Arc::new(LiveRecordingLauncher));
    let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
    let _other_peer = tunel_cp::testing::connect_shim(&cp, other);
    let first = ask_grant(&cp, &owner, &path, "Report one");
    let second = ask_grant(&cp, other, &path, "Report two");
    assert_ne!(
        offered_card(tmp.path(), &first),
        offered_card(tmp.path(), &second)
    );
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).len(),
        2
    );
}

#[test]
fn registration_cannot_replace_the_session_between_revalidation_and_admission() {
    let tmp = tempfile::tempdir().unwrap();
    let (cp, _peer, owner, op, _) =
        connected_pending_grant(tmp.path(), Arc::new(LifecycleRecordingLauncher::new()));
    let card = offered_card(tmp.path(), &op);
    let (events, observed) = std::sync::mpsc::channel();
    let (release, parked) = std::sync::mpsc::channel();
    let parked = Mutex::new(parked);
    tunel_cp::testing::set_grant_gate_hook(
        &cp,
        Arc::new(move |point| match point {
            "write-grant-approval-after-revalidation" => {
                events.send(point).unwrap();
                parked.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            "session-started-before-atomic-registration" => events.send(point).unwrap(),
            _ => {}
        }),
    );
    std::thread::scope(|scope| {
        let approval = scope
            .spawn(|| tunel_cp::testing::approve_write_grant(&cp, &owner, &card, &op, "allow"));
        assert_eq!(
            observed.recv_timeout(WAIT).unwrap(),
            "write-grant-approval-after-revalidation"
        );
        let locked = cp.grant_registry_is_locked_for_test();
        let registration = scope.spawn(|| {
            tunel_cp::testing::deliver_registered_shim_message(
                &cp,
                tunel_cp::adapter::ShimToCp::SessionStarted {
                    model_id: owner.clone(),
                    session_id: "changed".into(),
                    authority_generation: None,
                    authority_revision: None,
                    resolved_sandbox: None,
                },
            )
        });
        let contender = observed.recv_timeout(WAIT);
        let still_locked = cp.grant_registry_is_locked_for_test();
        release.send(()).unwrap();
        assert!(
            locked && still_locked,
            "registry must remain locked through admission"
        );
        assert_eq!(
            contender.unwrap(),
            "session-started-before-atomic-registration"
        );
        assert_eq!(approval.join().unwrap(), "pending");
        registration.join().unwrap().unwrap();
    });
    let grant = tunel_cp::testing::grant_operation(&cp, &op).unwrap();
    assert_eq!(grant.owner_generation, "generation-1");
    assert_eq!(grant.resumable_session.as_deref(), Some("session-8"));
}

#[test]
fn registry_io_failure_keeps_the_card_for_decline() {
    let tmp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(LifecycleRecordingLauncher::new());
    let (cp, _peer, owner, op, _) = connected_pending_grant(tmp.path(), launcher.clone());
    let card = offered_card(tmp.path(), &op);
    let decide = |word| tunel_cp::testing::approve_write_grant(&cp, &owner, &card, &op, word);
    let registry = tmp.path().join("registry.json");
    let backup = tmp.path().join("saved-registry");
    let pending = tunel_cp::pending::path_beside(&registry);
    let before = std::fs::read(&pending).unwrap();
    std::fs::rename(&registry, &backup).unwrap();
    std::fs::create_dir(&registry).unwrap();
    let result = decide("allow");
    std::fs::remove_dir(&registry).unwrap();
    std::fs::rename(backup, &registry).unwrap();
    assert_eq!(result, "busy");
    assert_eq!(std::fs::read(pending).unwrap(), before);
    assert!(tunel_cp::testing::grant_operation(&cp, &op).is_none());
    assert!(launcher.launches.lock().unwrap().is_empty());
    assert_eq!(decide("decline"), "declined");
}

#[test]
fn recover_a_linked_grant_to_registration_or_rollback_and_extend_the_result() {
    for rollback in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (_, path, owner) = authority_fixture(tmp.path());
        let launcher = Arc::new(LifecycleRecordingLauncher::new());
        let (first, authority) = {
            let cp = cp_with_launcher(tmp.path(), launcher.clone());
            let _initial = tunel_cp::testing::connect_shim(&cp, &owner);
            let (first, _effective) = grant_and_register(tmp.path(), &cp, &owner, "first");
            let _picked = pick_up(&cp, &owner, ResolvedSandbox::Unrestricted);
            let row = tunel_cp::testing::resident_record(&cp, &owner)
                .unwrap()
                .unwrap();
            (first, row.execution.authority)
        };
        let policy = authority.effective.unwrap();
        let mut op = GrantOperation::new(
            owner.clone(),
            authority.effective_generation.unwrap(),
            path,
            policy.revision.clone(),
            policy,
            vec![],
            proto::harness::Harness::ClaudeCode,
            "replacement-after-pickup".into(),
        )
        .unwrap();
        op.resumable_session = Some("session-8".into());
        let id = op.id.clone();
        let dir = tmp.path().join("store");
        GrantStore::open(&dir)
            .unwrap()
            .write_linked_fixture(op)
            .unwrap();

        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        let stored = || tunel_cp::testing::grant_operation(&cp, &id).unwrap();
        assert_eq!(stored().phase, GrantPhase::ApprovedDesired);
        assert_eq!(stored().predecessor_id.as_ref(), Some(&first));
        tunel_cp::testing::recover_write_grants(&cp);
        grant_workers_finish(&cp);
        assert_eq!(stored().phase, GrantPhase::AwaitingRegistration);
        if rollback {
            let _peer = tunel_cp::testing::connect_shim(&cp, &owner);
            tunel_cp::testing::deliver_registered_shim_message(
                &cp,
                tunel_cp::adapter::ShimToCp::SessionStarted {
                    model_id: owner.clone(),
                    session_id: "session-8".into(),
                    authority_generation: Some(stored().replacement_generation),
                    authority_revision: Some(stored().desired_revision),
                    resolved_sandbox: Some(ResolvedSandbox::Restricted {
                        writable_roots: vec![tmp.path().join("workspace")],
                    }),
                },
            )
            .unwrap();
            grant_workers_finish(&cp);
            assert_eq!(stored().phase, GrantPhase::RollingBack);
            assert!(stored().replacement_stopped);
        }
        let _registered = register_launch(&cp, &owner, ResolvedSandbox::Unrestricted);
        let done = stored();
        let (expected, generation) = if rollback {
            (GrantPhase::Failed, done.rollback_generation.unwrap())
        } else {
            (GrantPhase::Effective, done.replacement_generation)
        };
        assert_eq!(done.phase, expected);
        drop(cp);

        let reopened = cp_with_launcher(tmp.path(), launcher);
        let _peer = tunel_cp::testing::connect_shim(&reopened, &owner);
        let terminal = tunel_cp::testing::grant_operation(&reopened, &id).unwrap();
        assert_eq!(terminal.phase, expected);
        assert_eq!(terminal.predecessor_id.as_ref(), Some(&first));
        let (third, _third_peer) = grant_and_register(tmp.path(), &reopened, &owner, "third");
        let next = tunel_cp::testing::grant_operation(&reopened, &third).unwrap();
        assert_eq!(next.owner_generation, generation);
        assert_eq!(next.predecessor_id, None);
    }
}

#[test]
fn signed_grants_follow_repeated_pick_up_and_interrupt_across_a_reopen() {
    use tunel_cp::daemon::StopMode;
    for interrupt in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (_, path, owner) = authority_fixture(tmp.path());
        let launcher = Arc::new(LifecycleRecordingLauncher::new());
        let cp = cp_with_launcher(tmp.path(), launcher.clone());
        let _initial = tunel_cp::testing::connect_shim(&cp, &owner);
        let (first, _effective) = grant_and_register(tmp.path(), &cp, &owner, "first");
        let prior = tunel_cp::testing::grant_operation(&cp, &first).unwrap();
        let old = ask_grant(&cp, &owner, &path, "Write report before restart");
        let card = offered_card(tmp.path(), &old);
        let _live = if interrupt {
            assert_eq!(
                cp.stop_resident(&owner, StopMode::Interrupt).unwrap(),
                "interrupted"
            );
            register_launch(&cp, &owner, ResolvedSandbox::Unrestricted)
        } else {
            let _picked = pick_up(&cp, &owner, ResolvedSandbox::Unrestricted);
            pick_up(&cp, &owner, ResolvedSandbox::Unrestricted)
        };
        signed_grant(&cp, &owner, &card, "old-offer");
        assert!(tunel_cp::testing::grant_operation(&cp, &old).is_none());
        let (second, _second_peer) = grant_and_register(tmp.path(), &cp, &owner, "generated");
        let linked = tunel_cp::testing::grant_operation(&cp, &second).unwrap();
        assert_ne!(linked.owner_generation, prior.replacement_generation);
        assert_eq!(linked.predecessor_id.as_ref(), Some(&first));
        assert_eq!(
            Some(&linked.effective_policy),
            prior.registered_desired_policy.as_ref()
        );
        assert_eq!(
            tunel_cp::testing::grant_operation(&cp, &first)
                .unwrap()
                .replacement_generation,
            prior.replacement_generation
        );
        drop(cp);
        let reopened = cp_with_launcher(tmp.path(), launcher);
        let _peer = tunel_cp::testing::connect_shim(&reopened, &owner);
        let (third, _third_peer) = grant_and_register(tmp.path(), &reopened, &owner, "third");
        let direct = tunel_cp::testing::grant_operation(&reopened, &third).unwrap();
        assert_eq!(direct.owner_generation, linked.replacement_generation);
        assert_eq!(direct.predecessor_id, None);
        assert_eq!(
            tunel_cp::testing::grant_operation(&reopened, &second)
                .unwrap()
                .predecessor_id,
            Some(first)
        );
    }
}
