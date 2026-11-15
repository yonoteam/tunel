use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier};

use proto::frame::now_ms;
use sha2::{Digest, Sha256};
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::testing::scratch_dir;

struct LifecycleLauncher {
    launches: AtomicUsize,
    launch_entered: Option<mpsc::Sender<()>>,
    release_launch: Option<Arc<Barrier>>,
}

impl LifecycleLauncher {
    fn immediate() -> Arc<Self> {
        Arc::new(Self {
            launches: AtomicUsize::new(0),
            launch_entered: None,
            release_launch: None,
        })
    }

    fn held_launch() -> (Arc<Self>, mpsc::Receiver<()>, Arc<Barrier>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let release = Arc::new(Barrier::new(2));
        (
            Arc::new(Self {
                launches: AtomicUsize::new(0),
                launch_entered: Some(entered_tx),
                release_launch: Some(release.clone()),
            }),
            entered_rx,
            release,
        )
    }
}

impl ResidentLauncher for LifecycleLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = &self.launch_entered {
            entered.send(()).unwrap();
        }
        if let Some(release) = &self.release_launch {
            release.wait();
        }
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }

    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

fn lifecycle_lock_path(store_dir: &Path, model_id: &str) -> PathBuf {
    let digest = Sha256::digest(model_id.as_bytes());
    store_dir.join("control").join(format!(
        "lifecycle-{}.lock",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

fn register_stopped(cfg: &tunel_cp::daemon::CpConfig, workdir: &Path, model_id: &str) {
    std::fs::create_dir_all(workdir).unwrap();
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_owned(),
            unit: tunel_cp::launcher::unit_for(model_id),
            dir: workdir.to_path_buf(),
            mandate_path: workdir.join("mandate.md"),
            session_id: Some(format!("session-{model_id}")),
            state: ResidentState::Stopped,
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
            name: model_id.to_owned(),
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

#[test]
fn forget_claim_serializes_one_shot_resume_across_retirement_preflight() {
    let scratch = scratch_dir(".tmp");
    let launcher = LifecycleLauncher::immediate();
    let builder = tunel_cp::testing::CpBuilder::new(scratch.path()).launcher(launcher.clone());
    let mut cfg = builder.config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    let workdir = scratch.path().join("workspace");
    let model_id = "retiring-resident";
    register_stopped(&cfg, &workdir, model_id);
    let daemon = Arc::new(Cp::new(cfg.clone(), launcher.clone()).unwrap());
    tunel_cp::testing::record_trace(&daemon, model_id, serde_json::json!({"type":"user"})).unwrap();

    let (selected, release_forget) =
        tunel_cp::testing::pause_after_retirement_capacity_preflight(&daemon);
    let forgetting_cp = daemon.clone();
    let forgetting =
        std::thread::spawn(move || tunel_cp::testing::forget_resident(&forgetting_cp, model_id));
    selected.wait();

    // This independent open is the cross-process seam: while forget is held
    // after its capacity check, another file description must not acquire the
    // resident's lifecycle claim.
    let claim_is_held =
        proto::lockfile::exclusive(&lifecycle_lock_path(&cfg.store_dir, model_id), false).is_err();

    let one_shot = Arc::new(Cp::open(cfg.clone(), launcher.clone()).unwrap());
    let (contended_tx, contended_rx) = mpsc::channel();
    tunel_cp::testing::on_lifecycle_flock_contention(
        &one_shot,
        Arc::new(move |id| {
            if id == model_id {
                let _ = contended_tx.send(());
            }
        }),
    );
    let resuming_cp = one_shot.clone();
    let resuming = std::thread::spawn(move || {
        tunel_cp::testing::resume_resident(&resuming_cp, model_id, None)
    });
    if contended_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .is_err()
    {
        release_forget.wait();
        let _ = forgetting.join();
        let _ = resuming.join();
        panic!("resume must report real contention on the production lifecycle flock");
    }
    release_forget.wait();

    assert_eq!(forgetting.join().unwrap().unwrap(), "forgotten");
    assert_eq!(resuming.join().unwrap().unwrap(), "not-found");
    assert!(
        claim_is_held,
        "forget did not hold the cross-process lifecycle claim"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(lifecycle_lock_path(&cfg.store_dir, model_id))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "the durable lifecycle claim must be owner-only"
        );
    }
    assert_eq!(launcher.launches.load(Ordering::SeqCst), 0);
    assert!(Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(model_id)
        .is_none());
    assert!(!tunel_cp::store::TraceStore::open(&cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(&format!("trace/{model_id}"))
        .exists());
}

#[test]
fn resume_claim_wins_before_forget_and_preserves_the_live_generation() {
    let scratch = scratch_dir(".tmp");
    let (launcher, launch_entered, release_launch) = LifecycleLauncher::held_launch();
    let builder = tunel_cp::testing::CpBuilder::new(scratch.path()).launcher(launcher.clone());
    let mut cfg = builder.config();
    cfg.adapter_socket = scratch
        .path()
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap()
        .join("adapter.sock");
    let workdir = scratch.path().join("workspace");
    let model_id = "resuming-resident";
    register_stopped(&cfg, &workdir, model_id);
    let daemon = Arc::new(Cp::new(cfg.clone(), launcher.clone()).unwrap());
    tunel_cp::testing::record_trace(&daemon, model_id, serde_json::json!({"type":"user"})).unwrap();
    let one_shot = Arc::new(Cp::open(cfg.clone(), launcher.clone()).unwrap());

    let resuming_cp = one_shot.clone();
    let resuming = std::thread::spawn(move || {
        tunel_cp::testing::resume_resident(&resuming_cp, model_id, None)
    });
    launch_entered.recv().unwrap();
    assert_eq!(
        Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get(model_id)
            .unwrap()
            .state,
        ResidentState::Starting
    );
    assert!(
        proto::lockfile::exclusive(&lifecycle_lock_path(&cfg.store_dir, model_id), false,).is_err()
    );

    let (contended_tx, contended_rx) = mpsc::channel();
    tunel_cp::testing::on_lifecycle_flock_contention(
        &daemon,
        Arc::new(move |id| {
            if id == model_id {
                let _ = contended_tx.send(());
            }
        }),
    );
    let forgetting_cp = daemon.clone();
    let forgetting =
        std::thread::spawn(move || tunel_cp::testing::forget_resident(&forgetting_cp, model_id));
    if contended_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .is_err()
    {
        release_launch.wait();
        let _ = resuming.join();
        let _ = forgetting.join();
        panic!("forget must report real contention on the production lifecycle flock");
    }
    release_launch.wait();

    assert_eq!(resuming.join().unwrap().unwrap(), "resumed");
    assert_eq!(forgetting.join().unwrap().unwrap(), "starting");
    assert_eq!(launcher.launches.load(Ordering::SeqCst), 1);
    assert_eq!(
        Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get(model_id)
            .unwrap()
            .state,
        ResidentState::Starting
    );
    assert!(tunel_cp::store::TraceStore::open(&cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(&format!("trace/{model_id}"))
        .exists());
}
