//! Grant phase trace writes run under the owner's lifecycle gate. A failed append must stop
//! the owner under that existing claim, without reacquiring the non-reentrant gate. The grant
//! worker must launch nothing afterwards.

use proto::testing::WAIT;
use std::sync::{mpsc, Arc, Mutex};
use tunel_cp::grant::{
    AuthorityPolicy, GrantOperation, GrantPhase, GrantResolution, GrantTransitionEvidence,
    PolicyInput, ResolvedSandbox,
};
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentState};
use tunel_cp::testing::CpBuilder;

const OWNER: &str = "owner-1";

/// The launcher records launches and stops while selecting whether termination is confirmed.
struct Launcher {
    stop_confirms: bool,
    launches: Mutex<Vec<String>>,
    stops: Mutex<Vec<String>>,
}

impl Launcher {
    fn new(stop_confirms: bool) -> Self {
        Self {
            stop_confirms,
            launches: Mutex::new(Vec::new()),
            stops: Mutex::new(Vec::new()),
        }
    }
}

impl ResidentLauncher for Launcher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launches.lock().unwrap().push(spec.model_id.clone());
        Ok(())
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.stops.lock().unwrap().push(unit.to_owned());
        Ok(if self.stop_confirms {
            StopOutcome::Stopped
        } else {
            StopOutcome::Failed("the unit did not confirm its exit".into())
        })
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Unknown("not observed by this test".into())
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Seed an approved grant that widens a running owner's first authority generation.
fn approved_grant(tmp: &std::path::Path) -> GrantOperation {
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
    let registry_path = tmp.join("registry.json");
    tunel_cp::testing::register_resident_with(
        &registry_path,
        OWNER,
        ResidentState::Running,
        |record| {
            record.dir = workspace.clone();
            record.mandate_path = workspace.join("agents/mandate.md");
            record.harness = proto::harness::Harness::ClaudeCode;
        },
    );
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    registry.set_session_id(OWNER, "session-8").unwrap();
    registry
        .set_launch_authority(OWNER, "generation-1", effective.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            OWNER,
            "generation-1",
            &effective.revision,
            ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    drop(registry);
    let mut operation = GrantOperation::new(
        OWNER.into(),
        "generation-1".into(),
        requested_root,
        effective.revision.clone(),
        effective,
        vec![],
        proto::harness::Harness::ClaudeCode,
        "generation-2".into(),
    )
    .unwrap();
    operation.resumable_session = Some("session-8".into());
    operation
}

/// Pause after the worker acquires the lifecycle gate, then refuse trace appends before its
/// first phase write. Bound completion so a reentrant lock cannot hang the suite.
fn run_grant_with_failing_trace(cp: &Arc<tunel_cp::daemon::Cp>, operation_id: &str) -> GrantPhase {
    let (paused_tx, paused_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    tunel_cp::testing::set_grant_gate_hook(
        cp,
        Arc::new(move |point| {
            if point == "grant-worker-gate-acquired" {
                paused_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        }),
    );
    let (done_tx, done_rx) = mpsc::channel();
    let worker_cp = Arc::clone(cp);
    let worker_id = operation_id.to_owned();
    std::thread::spawn(move || {
        tunel_cp::testing::run_write_grant(&worker_cp, &worker_id);
        done_tx.send(()).unwrap();
    });
    paused_rx
        .recv_timeout(WAIT)
        .expect("the grant worker must reach its gate");
    let phase_at_pause = tunel_cp::testing::grant_operation(cp, operation_id)
        .unwrap()
        .phase;
    tunel_cp::testing::fail_trace_appends(cp, OWNER);
    release_tx.send(()).unwrap();
    done_rx.recv_timeout(WAIT).unwrap_or_else(|_| {
        panic!(
            "the grant worker did not return after its trace append failed; \
             the operation is at {:?}",
            tunel_cp::testing::grant_operation(cp, operation_id).map(|op| op.phase)
        )
    });
    phase_at_pause
}

#[test]
fn a_trace_failure_during_a_grant_stops_the_resident_and_fails_the_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let operation = approved_grant(tmp.path());
    let id = operation.id.clone();
    let launcher = Arc::new(Launcher::new(true));
    let cp = CpBuilder::new(tmp.path()).launcher(launcher.clone()).bind();
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();

    let phase_at_pause = run_grant_with_failing_trace(&cp, &id);
    assert_eq!(phase_at_pause, GrantPhase::ApprovedDesired);

    assert_eq!(
        *launcher.stops.lock().unwrap(),
        vec![tunel_cp::launcher::unit_for(OWNER)],
        "the untraced owner is stopped once, by the trace-failure path"
    );
    let row = tunel_cp::testing::resident_record(&cp, OWNER)
        .unwrap()
        .unwrap();
    assert_eq!(row.state, ResidentState::Stopped);
    let finished = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(finished.phase, GrantPhase::Failed);
    assert_eq!(finished.resolution, Some(GrantResolution::ConfirmedStopped));
    assert!(
        launcher.launches.lock().unwrap().is_empty(),
        "nothing is launched after the trace-failure stop"
    );
}

#[test]
fn an_unconfirmed_stop_during_a_grant_leaves_the_operation_for_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let operation = approved_grant(tmp.path());
    let id = operation.id.clone();
    let launcher = Arc::new(Launcher::new(false));
    let cp = CpBuilder::new(tmp.path()).launcher(launcher.clone()).bind();
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();

    run_grant_with_failing_trace(&cp, &id);

    assert_eq!(
        *launcher.stops.lock().unwrap(),
        vec![tunel_cp::launcher::unit_for(OWNER)],
        "the trace-failure path asked once, and the worker did not go on to stop it itself"
    );
    let operation = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(
        operation.phase,
        GrantPhase::StoppingOld,
        "the phase written before the failed append is kept for recovery"
    );
    assert_eq!(operation.resolution, None);
    assert!(launcher.launches.lock().unwrap().is_empty());
}

#[test]
fn a_trace_failure_writing_awaiting_registration_launches_no_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let operation = approved_grant(tmp.path());
    let id = operation.id.clone();
    let launcher = Arc::new(Launcher::new(true));
    let cp = CpBuilder::new(tmp.path()).launcher(launcher.clone()).bind();
    tunel_cp::testing::seed_grant_operation(&cp, operation).unwrap();
    // Seed `StartingNew` after confirmed old-generation termination, as on recovery. The next
    // trace write is `AwaitingRegistration`, immediately before launch.
    tunel_cp::testing::move_grant_phase(
        &cp,
        &id,
        GrantPhase::ApprovedDesired,
        GrantPhase::StoppingOld,
        GrantTransitionEvidence::NoAdditionalEvidence,
    )
    .unwrap();
    tunel_cp::testing::move_grant_phase(
        &cp,
        &id,
        GrantPhase::StoppingOld,
        GrantPhase::StartingNew,
        GrantTransitionEvidence::OldGenerationStopped,
    )
    .unwrap();

    let phase_at_pause = run_grant_with_failing_trace(&cp, &id);
    assert_eq!(phase_at_pause, GrantPhase::StartingNew);

    assert!(
        launcher.launches.lock().unwrap().is_empty(),
        "no replacement is launched after the awaiting-registration append failed"
    );
    let finished = tunel_cp::testing::grant_operation(&cp, &id).unwrap();
    assert_eq!(finished.phase, GrantPhase::Failed);
    assert_eq!(finished.resolution, Some(GrantResolution::ConfirmedStopped));
}
