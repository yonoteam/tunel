use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use proto::harness::Harness;
use proto::payload::ResidentOrigin;
use proto::testing::{wait, WAIT};
use tunel_cp::adapter::{CpToShim, McpRequest, McpResponse, ShimToCp};
use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentState};
use tunel_cp::testing::{wait_for_spawn_workers_idle, CpBuilder};

#[derive(Default)]
struct RecordingLauncher {
    specs: Mutex<Vec<LaunchSpec>>,
    child_gate: Mutex<Option<Arc<ChildLaunchGate>>>,
    parent_liveness: Mutex<Option<Liveness>>,
    child_failure: Mutex<Option<String>>,
    failed_child_units: Mutex<Vec<String>>,
}

struct ChildLaunchGate {
    entered: mpsc::SyncSender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

type AuthenticatedTestParent = (String, UnixStream, std::path::PathBuf);

impl RecordingLauncher {
    fn specs(&self) -> Vec<LaunchSpec> {
        self.specs.lock().unwrap().clone()
    }

    fn set_parent_liveness(&self, liveness: Liveness) {
        *self.parent_liveness.lock().unwrap() = Some(liveness);
    }

    fn fail_child_launch(&self, reason: &str) {
        *self.child_failure.lock().unwrap() = Some(reason.to_owned());
    }

    fn gate_child_launches(&self) -> (mpsc::Receiver<()>, mpsc::SyncSender<()>) {
        let (entered_tx, entered_rx) = mpsc::sync_channel(8);
        let (release_tx, release_rx) = mpsc::sync_channel(8);
        *self.child_gate.lock().unwrap() = Some(Arc::new(ChildLaunchGate {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        }));
        (entered_rx, release_tx)
    }
}

impl ResidentLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.specs.lock().unwrap().push(spec.clone());
        if spec.prompt.is_some() {
            let gate = self.child_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.entered.send(()).unwrap();
                gate.release.lock().unwrap().recv().unwrap();
            }
            if let Some(reason) = self.child_failure.lock().unwrap().take() {
                self.failed_child_units
                    .lock()
                    .unwrap()
                    .push(spec.unit.clone());
                anyhow::bail!(reason);
            }
        }
        Ok(())
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn liveness(&self, unit: &str) -> Liveness {
        if self
            .failed_child_units
            .lock()
            .unwrap()
            .iter()
            .any(|failed| failed == unit)
        {
            return Liveness::Gone;
        }
        self.parent_liveness
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Liveness::Alive)
    }

    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
}

fn daemon(
    temp: &tempfile::TempDir,
) -> (
    Arc<tunel_cp::daemon::Cp>,
    Arc<RecordingLauncher>,
    std::path::PathBuf,
) {
    let root = temp.path().join("workspace");
    std::fs::create_dir_all(root.join("project")).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .browse_root(Some(root.clone()))
        .codex_bin("/bin/true")
        .launcher(launcher.clone())
        .bind();
    tunel_cp::testing::set_mcp_launch_resident_enabled_for_test(&cp, true);
    (cp, launcher, root)
}

/// Waits until a shim's `session_started` has registered effective authority.
#[track_caller]
fn effective_authority(cp: &Cp, model_id: &str) {
    wait("the shim to register effective authority", || {
        Ok(cp
            .record(model_id)
            .and_then(|record| record.execution.authority.effective)
            .map(drop))
    })
}

/// What the daemon says when another holds the singleton lock.
const ALREADY_OWNS: &str = "another tunel-cp daemon already owns";

/// Builds the control plane that replaces one just dropped on the same state
/// directory. The old singleton lock can outlive its daemon for an instant —
/// a process forked while it was held keeps the descriptor until it execs — so
/// the refusal naming it means "not yet", and any other error is a failure.
#[track_caller]
fn rebind(builder: CpBuilder) -> Arc<Cp> {
    wait(
        "the previous control plane to release its singleton",
        || match builder.try_bind() {
            Ok(cp) => Ok(Some(cp)),
            Err(e) if e.to_string().contains(ALREADY_OWNS) => Ok(None),
            Err(e) => Err(format!("{e:#}")),
        },
    )
}

fn spawn_state(temp: &tempfile::TempDir) -> serde_json::Value {
    let path = temp.path().join("store/control/spawn-state-v2.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn spawn_operation(temp: &tempfile::TempDir, operation_id: &str) -> serde_json::Value {
    let state = spawn_state(temp);
    let operations = state["operations"].as_array().unwrap();
    let found = operations
        .iter()
        .find(|op| op["operation_id"] == operation_id);
    found.unwrap().clone()
}

fn authenticated_parent(
    cp: &Arc<tunel_cp::daemon::Cp>,
    launcher: &RecordingLauncher,
    dir: &std::path::Path,
) -> (String, UnixStream, JoinHandle<anyhow::Result<()>>) {
    authenticated_parent_as(cp, launcher, dir, Harness::Codex)
}

fn authenticated_parent_as(
    cp: &Arc<tunel_cp::daemon::Cp>,
    launcher: &RecordingLauncher,
    dir: &std::path::Path,
    harness: Harness,
) -> (String, UnixStream, JoinHandle<anyhow::Result<()>>) {
    let parent = cp
        .start_resident_as(dir, &dir.join("agents/mandate.md"), None, harness)
        .unwrap();
    let spec = launcher.specs().last().unwrap().clone();
    let cp_for_adapter = Arc::clone(cp);
    let adapter = std::thread::spawn(move || tunel_cp::testing::serve_adapter(cp_for_adapter));
    let mut shim = UnixStream::connect(cp_config_adapter_path(cp, dir)).unwrap();
    serde_json::to_writer(
        &mut shim,
        &ShimToCp::SessionStarted {
            model_id: parent.clone(),
            session_id: "codex-parent-session".into(),
            authority_generation: spec.authority_generation,
            authority_revision: spec.authority_policy.map(|policy| policy.revision),
            resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    effective_authority(cp, &parent);
    assert_eq!(cp.record(&parent).unwrap().state, ResidentState::Running);
    (parent, shim, adapter)
}

fn registered_test_shim(
    cp: &Arc<tunel_cp::daemon::Cp>,
    model_id: &str,
    dir: &std::path::Path,
    session_id: &str,
) -> UnixStream {
    let record = cp.record(model_id).unwrap();
    let authority = &record.execution.authority;
    let mut shim = UnixStream::connect(cp_config_adapter_path(cp, dir)).unwrap();
    serde_json::to_writer(
        &mut shim,
        &ShimToCp::SessionStarted {
            model_id: model_id.into(),
            session_id: session_id.into(),
            authority_generation: authority.launch_generation.clone(),
            authority_revision: authority
                .launch_policy
                .as_ref()
                .map(|policy| policy.revision.clone()),
            resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unrestricted),
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    effective_authority(cp, model_id);
    assert!(
        cp.record(model_id)
            .unwrap()
            .execution
            .authority
            .can_delegate(),
        "fixture shim did not register effective authority"
    );
    shim
}

fn authenticated_parents(
    cp: &Arc<tunel_cp::daemon::Cp>,
    launcher: &RecordingLauncher,
    root: &std::path::Path,
    count: usize,
) -> (Vec<AuthenticatedTestParent>, JoinHandle<anyhow::Result<()>>) {
    let mut parents = Vec::new();
    for index in 0..count {
        let dir = root.join(format!("parent-{index}"));
        std::fs::create_dir_all(&dir).unwrap();
        let parent = cp
            .start_resident_as(&dir, &dir.join("agents/mandate.md"), None, Harness::Codex)
            .unwrap();
        parents.push((parent, dir));
    }
    let specs = launcher.specs();
    let cp_for_adapter = Arc::clone(cp);
    let adapter = std::thread::spawn(move || tunel_cp::testing::serve_adapter(cp_for_adapter));
    let mut connected = Vec::new();
    for (index, (parent, dir)) in parents.into_iter().enumerate() {
        let spec = specs.get(index).unwrap();
        let mut shim = UnixStream::connect(cp_config_adapter_path(cp, &dir)).unwrap();
        serde_json::to_writer(
            &mut shim,
            &ShimToCp::SessionStarted {
                model_id: parent.clone(),
                session_id: format!("codex-parent-session-{index}"),
                authority_generation: spec.authority_generation.clone(),
                authority_revision: spec
                    .authority_policy
                    .as_ref()
                    .map(|policy| policy.revision.clone()),
                resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unrestricted),
            },
        )
        .unwrap();
        shim.write_all(b"\n").unwrap();
        shim.flush().unwrap();
        effective_authority(cp, &parent);
        assert!(cp
            .record(&parent)
            .unwrap()
            .execution
            .authority
            .can_delegate());
        connected.push((parent, shim, dir));
    }
    (connected, adapter)
}

fn cp_config_adapter_path(
    _cp: &Arc<tunel_cp::daemon::Cp>,
    dir: &std::path::Path,
) -> std::path::PathBuf {
    // CpBuilder uses the test temp root for its adapter socket.
    dir.parent().unwrap().parent().unwrap().join("adapter.sock")
}

fn registry_records(path: &std::path::Path) -> Vec<tunel_cp::registry::ResidentRecord> {
    Registry::load_or_create(path)
        .unwrap()
        .list()
        .into_iter()
        .cloned()
        .collect()
}

fn seed_active_resident(
    registry_path: &std::path::Path,
    template: &tunel_cp::registry::ResidentRecord,
    model_id: &str,
    name: &str,
    parent_id: Option<&str>,
    origin: ResidentOrigin,
    memory_max_bytes: u64,
) {
    let mut record = template.clone();
    record.model_id = model_id.into();
    record.unit = tunel_cp::launcher::unit_for(model_id);
    record.name = name.into();
    record.parent_id = parent_id.map(str::to_owned);
    record.origin = origin;
    record.state = ResidentState::Running;
    record.state_since = proto::frame::now_ms();
    record.execution.kind = proto::payload::ExecutionKind::Independent;
    record.execution.execution_owner_id = model_id.into();
    record.execution.authority_owner_id = model_id.into();
    record.execution.memory_max_bytes = Some(memory_max_bytes);
    let mut registry = Registry::load_or_create(registry_path).unwrap();
    registry.insert(record).unwrap();
    registry
        .set_memory_max_bytes(model_id, Some(memory_max_bytes))
        .unwrap();
}

fn launch_request(
    cp: &Arc<tunel_cp::daemon::Cp>,
    shim: &UnixStream,
    parent: &str,
    request_id: &str,
    name: &str,
    dir: &std::path::Path,
) -> CpToShim {
    cp.deliver_shim_message(ShimToCp::McpRequest {
        model_id: parent.to_owned(),
        request_id: request_id.to_owned(),
        request: McpRequest::LaunchResident {
            name: name.to_owned(),
            harness: Harness::Codex,
            dir: dir.display().to_string(),
            prompt: format!("prompt for {name}"),
        },
    })
    .unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

fn set_registered_parent_policy(
    registry_path: &std::path::Path,
    parent: &str,
    policy: tunel_cp::grant::AuthorityPolicy,
) {
    let record = registry_records(registry_path)
        .into_iter()
        .find(|record| record.model_id == parent)
        .unwrap();
    let generation = record.execution.authority.launch_generation.unwrap();
    let mut registry = Registry::load_or_create(registry_path).unwrap();
    registry
        .set_launch_authority(parent, &generation, policy.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            parent,
            &generation,
            &policy.revision,
            tunel_cp::grant::ResolvedSandbox::Unrestricted,
        )
        .unwrap());
}

#[test]
fn unsupported_harness_and_parent_liveness_are_refused_before_queuing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let parent_dir = root.join("project");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .browse_root(Some(root))
        .claude_bin("/missing/claude")
        .codex_bin("/bin/true")
        .launcher(launcher.clone())
        .bind();
    let (parent, mut shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);

    for (request_id, harness) in [
        ("unsupported-harness", Harness::ClaudeCode),
        ("dead-parent", Harness::Codex),
    ] {
        if request_id == "dead-parent" {
            launcher.set_parent_liveness(Liveness::Gone);
        }
        serde_json::to_writer(
            &mut shim,
            &ShimToCp::McpRequest {
                model_id: parent.clone(),
                request_id: request_id.into(),
                request: McpRequest::LaunchResident {
                    name: format!("{request_id} child"),
                    harness,
                    dir: parent_dir.display().to_string(),
                    prompt: "must not be queued".into(),
                },
            },
        )
        .unwrap();
        shim.write_all(b"\n").unwrap();
        shim.flush().unwrap();
        let mut line = String::new();
        BufReader::new(shim.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let response = serde_json::from_str::<CpToShim>(&line).unwrap();
        assert!(
            matches!(
                response,
                CpToShim::McpResponse {
                    response: McpResponse::Unsupported { .. },
                    ..
                }
            ),
            "{request_id} must be refused before durable queue admission: {response:?}"
        );
    }
    let state_path = temp.path().join("store/control/spawn-state-v2.json");
    assert!(
        !state_path.exists(),
        "refused requests must not create a durable spawn operation"
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn mcp_spawn_admission_enforces_exact_global_resident_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    let parent_record = cp.record(&parent).unwrap();
    let resident_memory = parent_record.execution.memory_max_bytes.unwrap();

    // One authenticated parent plus these distinct-root records leaves the
    // real registry immediately below the daemon-global active limit.
    for index in 0..(tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS - 2) {
        seed_active_resident(
            &registry_path,
            &parent_record,
            &format!("global-seed-{index}"),
            &format!("Global seed {index}"),
            None,
            ResidentOrigin::Operator,
            resident_memory,
        );
    }
    assert_eq!(
        registry_records(&registry_path).len(),
        tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS - 1
    );

    let (entered, release) = launcher.gate_child_launches();
    let admitted = launch_request(
        &cp,
        &shim,
        &parent,
        "global-exact-boundary",
        "Global boundary child",
        &parent_dir,
    );
    assert!(matches!(
        admitted,
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Pending { .. }
        } if request_id == "global-exact-boundary"
    ));
    entered.recv_timeout(WAIT).unwrap();
    assert_eq!(
        registry_records(&registry_path).len(),
        tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS
    );

    let overflow = launch_request(
        &cp,
        &shim,
        &parent,
        "global-overflow",
        "Global overflow child",
        &parent_dir,
    );
    assert!(matches!(
        overflow,
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Unsupported { .. }
        } if request_id == "global-overflow"
    ));
    assert!(
        entered.try_recv().is_err(),
        "overflow request reached the launcher"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Global overflow child"));

    release.send(()).unwrap();
    assert!(wait_for_spawn_workers_idle(&cp));
    assert_eq!(
        launcher
            .specs()
            .iter()
            .filter(|spec| spec.prompt.as_deref() == Some("prompt for Global boundary child"))
            .count(),
        1
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn mcp_spawn_admission_enforces_exact_tree_resident_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    let parent_record = cp.record(&parent).unwrap();
    let seed_memory = 1024 * 1024 * 1024;
    for index in 0..(tunel_cp::daemon::MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS - 2) {
        seed_active_resident(
            &registry_path,
            &parent_record,
            &format!("tree-seed-{index}"),
            &format!("Tree seed {index}"),
            Some(&parent),
            ResidentOrigin::TunelSpawned,
            seed_memory,
        );
    }
    let initial_tree = registry_records(&registry_path)
        .into_iter()
        .filter(|record| {
            record.model_id == parent || record.parent_id.as_deref() == Some(parent.as_str())
        })
        .count();
    assert_eq!(
        initial_tree,
        tunel_cp::daemon::MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS - 1
    );

    let (entered, release) = launcher.gate_child_launches();
    assert!(matches!(
        launch_request(
            &cp,
            &shim,
            &parent,
            "tree-exact-boundary",
            "Tree boundary child",
            &parent_dir,
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    entered.recv_timeout(WAIT).unwrap();
    let current_tree = registry_records(&registry_path)
        .into_iter()
        .filter(|record| {
            record.model_id == parent || record.parent_id.as_deref() == Some(parent.as_str())
        })
        .count();
    assert_eq!(
        current_tree,
        tunel_cp::daemon::MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS
    );

    let overflow = launch_request(
        &cp,
        &shim,
        &parent,
        "tree-overflow",
        "Tree overflow child",
        &parent_dir,
    );
    assert!(matches!(
        overflow,
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Unsupported { .. }
        } if request_id == "tree-overflow"
    ));
    assert!(
        entered.try_recv().is_err(),
        "tree overflow reached the launcher"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Tree overflow child"));
    release.send(()).unwrap();
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn mcp_spawn_admission_enforces_exact_tree_memory_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    let parent_record = cp.record(&parent).unwrap();
    let parent_memory = parent_record.execution.memory_max_bytes.unwrap();
    assert_eq!(parent_memory, 8 * 1024 * 1024 * 1024);
    let prior_tree_memory =
        tunel_cp::daemon::INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET - parent_memory - parent_memory;
    seed_active_resident(
        &registry_path,
        &parent_record,
        "memory-seed",
        "Memory seed",
        Some(&parent),
        ResidentOrigin::TunelSpawned,
        prior_tree_memory,
    );

    let (entered, release) = launcher.gate_child_launches();
    assert!(matches!(
        launch_request(
            &cp,
            &shim,
            &parent,
            "memory-exact-boundary",
            "Memory boundary child",
            &parent_dir,
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    entered.recv_timeout(WAIT).unwrap();
    let registry = registry_records(&registry_path);
    let child = registry
        .iter()
        .find(|record| record.name == "Memory boundary child")
        .unwrap();
    let tree_memory: u64 = registry
        .iter()
        .filter(|record| {
            record.model_id == parent || record.parent_id.as_deref() == Some(parent.as_str())
        })
        .map(|record| record.execution.memory_max_bytes.unwrap())
        .sum();
    assert_eq!(
        tree_memory,
        tunel_cp::daemon::INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET
    );
    assert_eq!(child.execution.memory_max_bytes, Some(parent_memory));

    let overflow = launch_request(
        &cp,
        &shim,
        &parent,
        "memory-overflow",
        "Memory overflow child",
        &parent_dir,
    );
    assert!(matches!(
        overflow,
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Unsupported { .. }
        } if request_id == "memory-overflow"
    ));
    assert!(
        entered.try_recv().is_err(),
        "memory overflow reached the launcher"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Memory overflow child"));
    release.send(()).unwrap();
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn mcp_spawn_admission_enforces_exact_delegation_depth_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let root_dir = root.join("project");
    let (root_parent, _root_shim, adapter) = authenticated_parent(&cp, &launcher, &root_dir);
    let template = cp.record(&root_parent).unwrap();
    let registry_path = temp.path().join("registry.json");
    let mut previous = root_parent.clone();
    let mut deepest_parent = String::new();
    for depth in 1..=tunel_cp::daemon::MAX_INDEPENDENT_DELEGATION_DEPTH {
        let model_id = format!("depth-{depth}");
        seed_active_resident(
            &registry_path,
            &template,
            &model_id,
            &format!("Depth {depth}"),
            Some(&previous),
            ResidentOrigin::TunelSpawned,
            1024 * 1024 * 1024,
        );
        previous = model_id.clone();
        if depth == tunel_cp::daemon::MAX_INDEPENDENT_DELEGATION_DEPTH - 1 {
            deepest_parent = model_id;
        }
    }
    let allowed_shim = registered_test_shim(&cp, &deepest_parent, &root_dir, "depth-three");
    let refused_shim = registered_test_shim(&cp, &previous, &root_dir, "depth-four");
    let (entered, release) = launcher.gate_child_launches();

    assert!(matches!(
        launch_request(
            &cp,
            &allowed_shim,
            &deepest_parent,
            "depth-exact-boundary",
            "Depth boundary child",
            &root_dir,
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    entered.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        launch_request(
            &cp,
            &refused_shim,
            &previous,
            "depth-overflow",
            "Depth overflow child",
            &root_dir,
        ),
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Unsupported { .. }
        } if request_id == "depth-overflow"
    ));
    assert!(
        entered.try_recv().is_err(),
        "depth overflow reached the launcher"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Depth overflow child"));

    release.send(()).unwrap();
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn spawn_scheduler_bounds_global_workers_and_keeps_fifth_request_pending() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let (parents, adapter) = authenticated_parents(&cp, &launcher, &root, 5);
    let (entered, release) = launcher.gate_child_launches();

    for (index, (parent, shim, dir)) in parents.iter().enumerate().take(4) {
        assert!(matches!(
            launch_request(
                &cp,
                shim,
                parent,
                &format!("worker-slot-{index}"),
                &format!("Worker child {index}"),
                dir,
            ),
            CpToShim::McpResponse {
                response: McpResponse::Pending { .. },
                ..
            }
        ));
    }
    for _ in 0..tunel_cp::daemon::MAX_SPAWN_WORKERS {
        entered.recv_timeout(WAIT).unwrap_or_else(|error| {
            panic!(
                "worker entry timeout {error}; specs={:?}; rows={:?}",
                launcher.specs(),
                registry_records(&temp.path().join("registry.json"))
                    .iter()
                    .map(|row| (&row.model_id, &row.name, row.state))
                    .collect::<Vec<_>>()
            )
        });
    }
    let (fifth_parent, fifth_shim, fifth_dir) = &parents[4];
    assert!(matches!(
        launch_request(
            &cp,
            fifth_shim,
            fifth_parent,
            "worker-slot-fifth",
            "Worker child fifth",
            fifth_dir,
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    assert!(
        entered.try_recv().is_err(),
        "fifth operation exceeded the worker bound"
    );

    release.send(()).unwrap();
    entered.recv_timeout(WAIT).unwrap();
    for _ in 0..tunel_cp::daemon::MAX_SPAWN_WORKERS {
        release.send(()).unwrap();
    }
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn spawn_scheduler_serializes_each_parent_without_blocking_other_parents() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let (parents, adapter) = authenticated_parents(&cp, &launcher, &root, 3);
    let (parent, shim, dir) = &parents[0];
    let (entered, release) = launcher.gate_child_launches();

    assert!(matches!(
        launch_request(
            &cp,
            shim,
            parent,
            "same-parent-first",
            "Same parent first",
            dir
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    entered.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        launch_request(
            &cp,
            shim,
            parent,
            "same-parent-second",
            "Same parent second",
            dir
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    for (index, (other_parent, other_shim, other_dir)) in parents.iter().enumerate().take(3).skip(1)
    {
        assert!(matches!(
            launch_request(
                &cp,
                other_shim,
                other_parent,
                &format!("other-parent-{index}"),
                &format!("Other parent {index}"),
                other_dir,
            ),
            CpToShim::McpResponse {
                response: McpResponse::Pending { .. },
                ..
            }
        ));
    }
    entered.recv_timeout(WAIT).unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert!(
        entered.try_recv().is_err(),
        "same-parent operation entered concurrently"
    );

    release.send(()).unwrap();
    entered.recv_timeout(WAIT).unwrap();
    for _ in 0..4 {
        release.send(()).unwrap();
    }
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn spawn_revalidates_authority_after_reservation_before_launcher_entry() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let (entered, release) = tunel_cp::testing::gate_next_spawn_after_reservation(&cp);

    let response = launch_request(
        &cp,
        &shim,
        &parent,
        "prelaunch-authority-fence",
        "Prelaunch authority fence",
        &parent_dir,
    );
    let operation_id = match response {
        CpToShim::McpResponse {
            response: McpResponse::Pending { operation_id },
            ..
        } => operation_id,
        other => panic!("expected pending operation, received {other:?}"),
    };
    entered.recv_timeout(WAIT).unwrap();
    let before = cp.record(&parent).unwrap();
    let generation = (before.state, before.state_since);
    let mut changed_policy = before.execution.authority.effective.unwrap();
    changed_policy.revision = "prelaunch-authority-revision-change".into();
    set_registered_parent_policy(&temp.path().join("registry.json"), &parent, changed_policy);
    let after = cp.record(&parent).unwrap();
    assert_eq!((after.state, after.state_since), generation);

    release.send(()).unwrap();
    assert!(wait_for_spawn_workers_idle(&cp));
    let state = spawn_operation(&temp, &operation_id);
    assert_eq!(state["state"]["result"]["kind"], "cancelled");
    assert!(!registry_records(&temp.path().join("registry.json"))
        .iter()
        .any(|record| record.name == "Prelaunch authority fence"));
    assert!(!launcher
        .specs()
        .iter()
        .any(|spec| { spec.prompt.as_deref() == Some("prompt for Prelaunch authority fence") }));
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn reserved_spawn_recovery_cancels_after_parent_authority_revision_changes() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, parent_shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let launch_count_before_recovery = launcher.specs().len();
    let (operation_id, child_id) =
        tunel_cp::testing::seed_reserved_spawn_crash_state(&cp, &parent, "Reserved recovery child");
    let before = cp.record(&parent).unwrap();
    let lifecycle = (before.state, before.state_since);
    let mut changed_policy = before.execution.authority.effective.unwrap();
    changed_policy.revision = "reserved-recovery-authority-change".into();
    set_registered_parent_policy(&temp.path().join("registry.json"), &parent, changed_policy);
    assert_eq!(
        (
            cp.record(&parent).unwrap().state,
            cp.record(&parent).unwrap().state_since
        ),
        lifecycle
    );

    drop(parent_shim);
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
    drop(cp);
    let restarted = rebind(
        CpBuilder::new(temp.path())
            .browse_root(Some(root))
            .codex_bin("/bin/true")
            .launcher(launcher.clone()),
    );
    let _resumed_shim = registered_test_shim(&restarted, &parent, &parent_dir, "revision-recovery");
    tunel_cp::testing::recover_spawn_operations(&restarted);
    assert!(wait_for_spawn_workers_idle(&restarted));
    let operation = spawn_operation(&temp, &operation_id);
    assert_eq!(operation["state"]["result"]["kind"], "cancelled");
    assert!(restarted.record(&child_id).is_none());
    assert_eq!(launcher.specs().len(), launch_count_before_recovery);
    tunel_cp::testing::shutdown(&restarted);
}

#[test]
fn may_have_started_recovery_resolves_alive_gone_and_unknown_without_relaunch() {
    for (label, liveness, expected_state, expected_result, expected_child_state) in [
        (
            "alive",
            Liveness::Alive,
            "terminal",
            "launched",
            ResidentState::Starting,
        ),
        (
            "gone",
            Liveness::Gone,
            "terminal",
            "failed",
            ResidentState::Stopped,
        ),
        (
            "unknown",
            Liveness::Unknown("fixture uncertainty".into()),
            "executing",
            "",
            ResidentState::Starting,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (cp, launcher, root) = daemon(&temp);
        launcher.set_parent_liveness(liveness);
        let parent_dir = root.join("project");
        let (parent, parent_shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
        let (operation_id, child_id) = tunel_cp::testing::seed_may_have_started_spawn_crash_state(
            &cp,
            &parent,
            &format!("May have started {label}"),
        );
        let launch_count_before_recovery = launcher.specs().len();
        drop(parent_shim);
        tunel_cp::testing::shutdown(&cp);
        adapter.join().unwrap().unwrap();
        drop(cp);
        let restarted = rebind(
            CpBuilder::new(temp.path())
                .codex_bin("/bin/true")
                .launcher(launcher.clone()),
        );
        tunel_cp::testing::recover_spawn_operations(&restarted);
        assert!(wait_for_spawn_workers_idle(&restarted));
        let operation = spawn_operation(&temp, &operation_id);
        assert_eq!(operation["state"]["kind"], expected_state, "{label}");
        if !expected_result.is_empty() {
            assert_eq!(
                operation["state"]["result"]["kind"], expected_result,
                "{label}"
            );
        }
        if label == "alive" {
            assert_eq!(operation["state"]["result"]["child_id"], child_id);
        } else if label == "gone" {
            assert_eq!(operation["state"]["result"]["child_id"], child_id);
            assert!(operation["state"]["result"]["reason"]
                .as_str()
                .unwrap()
                .contains("confirmed gone"));
        }
        let child = restarted
            .record(&child_id)
            .expect("MayHaveStarted retains its child target");
        assert_eq!(child.state, expected_child_state, "{label}");
        assert_eq!(
            launcher.specs().len(),
            launch_count_before_recovery,
            "{label} relaunched the child"
        );
        tunel_cp::testing::shutdown(&restarted);
    }
}

#[test]
fn production_launcher_failure_is_terminal_with_child_target_trace_and_notice() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    launcher.fail_child_launch("recorded fixture launch failure");

    let operation_id = match launch_request(
        &cp,
        &shim,
        &parent,
        "launcher-failure-operation",
        "Launcher failure child",
        &parent_dir,
    ) {
        CpToShim::McpResponse {
            response: McpResponse::Pending { operation_id },
            ..
        } => operation_id,
        other => panic!("expected pending response before launch, got {other:?}"),
    };
    let mut notice_line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut notice_line)
        .unwrap();
    let notice: CpToShim = serde_json::from_str(&notice_line).unwrap();
    let (child_id, reason) = match notice {
        CpToShim::SpawnOutcomeNotice {
            operation_id: notice_id,
            result:
                tunel_cp::spawn::SpawnResult::Failed {
                    child_id: result_child,
                    reason,
                },
        } if notice_id == operation_id => (result_child, reason),
        other => panic!("expected truthful failed-child notice, received {other:?}"),
    };
    assert!(reason.contains("recorded fixture launch failure"));
    let store_path = temp.path().join("store/control/spawn-state-v2.json");
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store_path).unwrap()).unwrap();
    assert!(state["operations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|operation| {
            operation["operation_id"] == operation_id
                && operation["state"]["kind"] == "terminal"
                && operation["state"]["result"]["kind"] == "failed"
                && operation["state"]["result"]["child_id"] == child_id
        }));
    let child = cp
        .record(&child_id)
        .expect("failed launch remains a stop target");
    assert_eq!(child.state, ResidentState::Stopped);
    let failed_result = &state["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation_id"] == operation_id)
        .unwrap()["state"]["result"];
    assert_eq!(failed_result["child_id"], child_id);
    assert_eq!(failed_result["reason"], reason);
    let trace_path = temp
        .path()
        .join("store")
        .join(format!("trace%2F{parent}.jsonl"));
    assert!(std::fs::read_to_string(trace_path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|record| {
            record["body"]["event_id"] == operation_id
                && record["body"]["subtype"] == "spawn_outcome"
        }));
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn descendant_and_policy_exclusions_are_checked_before_launch() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let descendant = parent_dir.join("descendant");
    let excluded = parent_dir.join("excluded");
    let pinned = parent_dir.join("pinned");
    std::fs::create_dir_all(&descendant).unwrap();
    std::fs::create_dir_all(&excluded).unwrap();
    std::fs::create_dir_all(&pinned).unwrap();
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    tunel_cp::testing::pause_spawn_workers(&cp);

    for (request_id, name, dir) in [
        ("same-root", "Same root child", parent_dir.as_path()),
        ("descendant", "Descendant child", descendant.as_path()),
    ] {
        assert!(matches!(
            launch_request(&cp, &shim, &parent, request_id, name, dir),
            CpToShim::McpResponse {
                response: McpResponse::Pending { .. },
                ..
            }
        ));
    }

    let mut policy = cp
        .record(&parent)
        .unwrap()
        .execution
        .authority
        .effective
        .unwrap();
    let baseline_policy = policy.clone();
    policy.revision = "with-permanent-exclusion".into();
    policy
        .permanent_exclusions
        .push(excluded.canonicalize().unwrap());
    set_registered_parent_policy(&registry_path, &parent, policy.clone());
    assert!(matches!(
        launch_request(&cp, &shim, &parent, "excluded", "Excluded child", &excluded),
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { .. },
            ..
        }
    ));

    policy.revision = "with-readonly-pin".into();
    policy.readonly_pins.push(pinned.canonicalize().unwrap());
    set_registered_parent_policy(&registry_path, &parent, policy.clone());
    assert!(matches!(
        launch_request(&cp, &shim, &parent, "pinned", "Pinned child", &pinned),
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { .. },
            ..
        }
    ));

    // A desired launch policy without current shim registration is not
    // effective authority and cannot enqueue an operation.
    let record = cp.record(&parent).unwrap();
    let generation = record.execution.authority.effective_generation.unwrap();
    policy.revision = "desired-but-unregistered".into();
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    registry
        .set_launch_authority(&parent, &generation, policy.clone())
        .unwrap();
    drop(registry);
    assert!(matches!(
        launch_request(
            &cp,
            &shim,
            &parent,
            "unregistered",
            "Unregistered child",
            &descendant
        ),
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { .. },
            ..
        }
    ));

    // Register a wider unrelated root. A same-root child remains valid, but
    // its compiled launch roots must not inherit that unrelated parent grant.
    policy = baseline_policy;
    policy.revision = "with-unrelated-root".into();
    let unrelated = root.join("unrelated");
    std::fs::create_dir_all(&unrelated).unwrap();
    policy
        .writable_roots
        .push(unrelated.canonicalize().unwrap());
    set_registered_parent_policy(&registry_path, &parent, policy);
    assert!(matches!(
        launch_request(
            &cp,
            &shim,
            &parent,
            "no-inheritance",
            "No inherited grant",
            &descendant
        ),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    tunel_cp::testing::resume_spawn_workers(&cp);
    assert!(wait_for_spawn_workers_idle(&cp));
    let child_spec = launcher
        .specs()
        .into_iter()
        .find(|spec| spec.prompt.as_deref() == Some("prompt for No inherited grant"));
    let child_spec = child_spec.expect("narrow child launches under current registered policy");
    let roots = &child_spec.authority_policy.unwrap().writable_roots;
    assert!(!roots.contains(&unrelated.canonicalize().unwrap()));
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn concurrent_same_name_spawns_reserve_one_child() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    tunel_cp::testing::pause_spawn_workers(&cp);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut workers = Vec::new();
    for (request_id, prompt) in [
        ("same-name-a", "first request"),
        ("same-name-b", "second request"),
    ] {
        let cp = Arc::clone(&cp);
        let barrier = Arc::clone(&barrier);
        let parent = parent.clone();
        let dir = parent_dir.display().to_string();
        let request_id = request_id.to_owned();
        let prompt = prompt.to_owned();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            cp.deliver_shim_message(ShimToCp::McpRequest {
                model_id: parent,
                request_id,
                request: McpRequest::LaunchResident {
                    name: "One globally named child".into(),
                    harness: Harness::Codex,
                    dir,
                    prompt,
                },
            })
            .unwrap();
        }));
    }
    barrier.wait();
    for worker in workers {
        worker.join().unwrap();
    }
    let reader = BufReader::new(shim.try_clone().unwrap());
    let mut responses = Vec::new();
    let mut reader = reader;
    for _ in 0..2 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        responses.push(serde_json::from_str::<CpToShim>(&line).unwrap());
    }
    assert_eq!(
        responses
            .iter()
            .filter(|response| matches!(
                response,
                CpToShim::McpResponse {
                    response: McpResponse::Pending { .. },
                    ..
                }
            ))
            .count(),
        1,
        "only one concurrent same-name request may be admitted: {responses:?}"
    );
    tunel_cp::testing::resume_spawn_workers(&cp);
    assert!(wait_for_spawn_workers_idle(&cp));
    assert!(
        registry_records(&temp.path().join("registry.json"))
            .iter()
            .any(|record| record.name == "One globally named child"),
        "one admitted same-name operation must reserve a child"
    );
    let launches = launcher
        .specs()
        .iter()
        .filter(|spec| {
            spec.prompt
                .as_deref()
                .is_some_and(|prompt| prompt.ends_with("request"))
        })
        .count();
    assert_eq!(
        launches, 1,
        "only one same-name operation may reach launcher"
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn stopping_parent_leaves_started_child_running() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    cp.deliver_shim_message(ShimToCp::McpRequest {
        model_id: parent.clone(),
        request_id: "parent-stop-child-live".into(),
        request: McpRequest::LaunchResident {
            name: "Independent survivor".into(),
            harness: Harness::Codex,
            dir: parent_dir.display().to_string(),
            prompt: "remain independent".into(),
        },
    })
    .unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<CpToShim>(&line).unwrap(),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    assert!(wait_for_spawn_workers_idle(&cp));
    let child = registry_records(&temp.path().join("registry.json"))
        .into_iter()
        .find(|record| record.name == "Independent survivor");
    let child = child.expect("child reservation should exist before parent stop");
    cp.stop_resident(&parent, tunel_cp::daemon::StopMode::Stop)
        .unwrap();
    let survivor = cp
        .record(&child.model_id)
        .expect("child row survives parent stop");
    assert_eq!(survivor.parent_id.as_deref(), Some(parent.as_str()));
    assert!(!matches!(
        survivor.state,
        ResidentState::Stopped | ResidentState::HandedOff
    ));
    assert_eq!(launcher.liveness(&survivor.unit), Liveness::Alive);
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn spawn_queue_bound_refuses_the_first_operation_beyond_the_limit() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    tunel_cp::testing::pause_spawn_workers(&cp);
    for index in 0..33 {
        cp.deliver_shim_message(ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: format!("queued-bound-{index}"),
            request: McpRequest::LaunchResident {
                name: format!("Queued child {index}"),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: format!("bounded request {index}"),
            },
        })
        .unwrap();
    }
    let mut reader = BufReader::new(shim.try_clone().unwrap());
    let mut pending = 0;
    let mut refused = 0;
    for _ in 0..33 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        match serde_json::from_str::<CpToShim>(&line).unwrap() {
            CpToShim::McpResponse {
                response: McpResponse::Pending { .. },
                ..
            } => pending += 1,
            CpToShim::McpResponse {
                response: McpResponse::Unsupported { .. },
                ..
            } => refused += 1,
            other => panic!("unexpected queue admission response: {other:?}"),
        }
    }
    assert_eq!(pending, 32);
    assert_eq!(refused, 1);
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn launch_resident_returns_pending_and_creates_an_independent_child_without_a_card() {
    launch_without_card(Harness::Codex);
}

#[test]
fn failed_resource_safety_refuses_delegation_before_reservation_or_process_creation() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    tunel_cp::testing::refuse_resident_safety(&cp);
    let response = launch_request(&cp, &shim, &parent, "refused-safety", "child", &parent_dir);
    match response {
        CpToShim::McpResponse { response: McpResponse::Unsupported { detail }, .. } => assert_eq!(detail, "Tunel could not establish the shared resident safety boundary. No resident was started."),
        other => panic!("unexpected response: {other:?}"),
    }
    assert_eq!(
        launcher.specs().len(),
        1,
        "only the existing parent was launched"
    );
    assert_eq!(
        Registry::load_or_create(&temp.path().join("registry.json"))
            .unwrap()
            .list()
            .len(),
        1,
        "refusal must not reserve a child"
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn disk_emergency_refuses_delegation_before_reservation_or_process_creation() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    tunel_cp::testing::set_disk_admission(&cp, tunel_cp::resident_slice::DiskDecision::Emergency);
    let response = launch_request(&cp, &shim, &parent, "disk-refused", "child", &parent_dir);
    match response {
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { detail },
            ..
        } => assert_eq!(detail, tunel_cp::resident_slice::DISK_EMERGENCY_REASON),
        other => panic!("unexpected response: {other:?}"),
    }
    tunel_cp::testing::set_disk_admission(&cp, tunel_cp::resident_slice::DiskDecision::Allowed);
    tunel_cp::testing::refuse_disk_proof_writes(&cp, true);
    assert!(tunel_cp::testing::try_set_disk_admission(
        &cp,
        tunel_cp::resident_slice::DiskDecision::Emergency
    )
    .is_err());
    let response = launch_request(
        &cp,
        &shim,
        &parent,
        "latched-disk-refused",
        "child",
        &parent_dir,
    );
    match response {
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { detail },
            ..
        } => assert_eq!(detail, tunel_cp::resident_slice::DISK_UNAVAILABLE_REASON),
        other => panic!("unexpected response: {other:?}"),
    }
    assert_eq!(launcher.specs().len(), 1);
    assert_eq!(
        Registry::load_or_create(&temp.path().join("registry.json"))
            .unwrap()
            .list()
            .len(),
        1
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn measured_claude_launches_an_independent_child_without_a_card() {
    launch_without_card(Harness::ClaudeCode);
}

fn launch_without_card(harness: Harness) {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = if harness == Harness::ClaudeCode {
        use std::os::unix::fs::PermissionsExt;
        let bin = temp.path().join("claude-version");
        std::fs::write(
            &bin,
            "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\nprintf '2.1.296 (Claude Code)\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("project")).unwrap();
        let launcher = Arc::new(RecordingLauncher::default());
        let cp = tunel_cp::testing::CpBuilder::new(temp.path())
            .browse_root(Some(root.clone()))
            .claude_bin(bin.to_string_lossy())
            .codex_bin("/bin/true")
            .launcher(launcher.clone())
            .bind();
        // This exercises mechanics, not a model-selected compatibility claim.
        tunel_cp::testing::set_mcp_launch_resident_enabled_for_test(&cp, true);
        (cp, launcher, root)
    } else {
        daemon(&temp)
    };
    let parent_dir = root.join("project");
    let (parent, mut shim, adapter) = authenticated_parent_as(&cp, &launcher, &parent_dir, harness);
    let registry_path = temp.path().join("registry.json");

    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "spawn-request-1".into(),
            request: McpRequest::LaunchResident {
                name: "Independent child".into(),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: "Review the boundary checks".into(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    let reader = shim.try_clone().unwrap();
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line).unwrap();
    let reply: CpToShim = serde_json::from_str(&line).unwrap();
    let operation_id = match reply {
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::Pending { operation_id },
        } => {
            assert_eq!(request_id, "spawn-request-1");
            operation_id
        }
        other => panic!("a launch must return a correlated pending response, got {other:?}"),
    };
    assert!(
        tunel_cp::testing::pending_approval_counts(&cp).is_empty(),
        "a same-or-narrower spawn must not create a tunel approval"
    );

    assert!(wait_for_spawn_workers_idle(&cp));
    let child = registry_records(&registry_path)
        .into_iter()
        .find(|record| record.name == "Independent child");
    let child = child.expect("the queued operation eventually reserves its child");
    assert_ne!(child.model_id, parent);
    assert_eq!(child.parent_id.as_deref(), Some(parent.as_str()));
    assert_eq!(child.origin, ResidentOrigin::TunelSpawned);
    assert_eq!(child.state, ResidentState::Starting);
    assert!(
        !child.capabilities.coordinator,
        "independent children do not inherit coordinator authority"
    );
    let launched = launcher.specs().iter().any(|spec| {
        spec.model_id == child.model_id
            && spec.dir == parent_dir
            && spec.prompt.as_deref() == Some("Review the boundary checks")
    });
    assert!(
        launched,
        "child was reserved but not launched; specs={:?}; spawn_state={}",
        launcher.specs(),
        std::fs::read_to_string(temp.path().join("store/control/spawn-state-v2.json")).unwrap()
    );
    line.clear();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let notice: CpToShim = serde_json::from_str(&line).unwrap();
    assert!(matches!(
        notice,
        CpToShim::SpawnOutcomeNotice {
            operation_id: notice_id,
            result: tunel_cp::spawn::SpawnResult::Launched { child_id: notice_child },
        } if notice_id == operation_id && notice_child == child.model_id
    ));
    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "spawn-status-1".into(),
            request: McpRequest::OperationStatus {
                operation_id: operation_id.clone(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    line.clear();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let status: CpToShim = serde_json::from_str(&line).unwrap();
    assert!(matches!(
        status,
        CpToShim::McpResponse {
            request_id,
            response: McpResponse::OperationStatus {
                operation_id: status_id,
                state,
            },
        } if request_id == "spawn-status-1"
            && status_id == operation_id
            && state["kind"] == "terminal"
    ));
    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "spawn-request-duplicate-name".into(),
            request: McpRequest::LaunchResident {
                name: "Independent child".into(),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: "A different request cannot reuse this name".into(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    line.clear();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let duplicate: CpToShim = serde_json::from_str(&line).unwrap();
    assert!(matches!(
        duplicate,
        CpToShim::McpResponse {
            response: McpResponse::Unsupported { .. },
            ..
        }
    ));
    assert_eq!(
        launcher.specs().len(),
        2,
        "a duplicate name must not launch a second unit"
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn same_directory_top_level_residents_persist_distinct_authenticated_shim_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .browse_root(Some(root))
        .codex_bin("/bin/true")
        .launcher(launcher.clone())
        .bind();
    let first = cp
        .start_resident_as(&project, &project.join("mandate.md"), None, Harness::Codex)
        .unwrap();
    let second = cp
        .start_resident_as(&project, &project.join("mandate.md"), None, Harness::Codex)
        .unwrap();
    assert_ne!(first, second);
    let specs = launcher.specs();
    let first_spec = specs.iter().find(|spec| spec.model_id == first).unwrap();
    let second_spec = specs.iter().find(|spec| spec.model_id == second).unwrap();
    let cp_for_adapter = Arc::clone(&cp);
    let adapter = std::thread::spawn(move || tunel_cp::testing::serve_adapter(cp_for_adapter));
    let mut first_shim = UnixStream::connect(temp.path().join("adapter.sock")).unwrap();
    let mut second_shim = UnixStream::connect(temp.path().join("adapter.sock")).unwrap();
    for (shim, model_id, spec, session_id) in [
        (
            &mut first_shim,
            first.as_str(),
            first_spec,
            "authenticated-session-one",
        ),
        (
            &mut second_shim,
            second.as_str(),
            second_spec,
            "authenticated-session-two",
        ),
    ] {
        serde_json::to_writer(
            &mut *shim,
            &ShimToCp::SessionStarted {
                model_id: model_id.into(),
                session_id: session_id.into(),
                authority_generation: spec.authority_generation.clone(),
                authority_revision: spec
                    .authority_policy
                    .as_ref()
                    .map(|policy| policy.revision.clone()),
                resolved_sandbox: Some(tunel_cp::grant::ResolvedSandbox::Unrestricted),
            },
        )
        .unwrap();
        shim.write_all(b"\n").unwrap();
        shim.flush().unwrap();
    }
    let sessions = wait("both shims' sessions to be recorded", || {
        let first_session = cp.record(&first).and_then(|record| record.session_id);
        let second_session = cp.record(&second).and_then(|record| record.session_id);
        Ok((first_session.is_some() && second_session.is_some())
            .then_some((first_session, second_session)))
    });
    assert_eq!(sessions.0.as_deref(), Some("authenticated-session-one"));
    assert_eq!(sessions.1.as_deref(), Some("authenticated-session-two"));
    assert_ne!(sessions.0, sessions.1);
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn child_paths_that_escape_lexically_or_through_a_symlink_are_refused() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, parent_dir.join("escape-link")).unwrap();
    let (parent, mut shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);

    for (request_id, name, dir) in [
        ("lexical-escape", "Lexical escape", "../outside"),
        ("symlink-escape", "Symlink escape", "escape-link"),
    ] {
        serde_json::to_writer(
            &mut shim,
            &ShimToCp::McpRequest {
                model_id: parent.clone(),
                request_id: request_id.into(),
                request: McpRequest::LaunchResident {
                    name: name.into(),
                    harness: Harness::Codex,
                    dir: dir.into(),
                    prompt: "This must not leave the workspace".into(),
                },
            },
        )
        .unwrap();
        shim.write_all(b"\n").unwrap();
        shim.flush().unwrap();
        let mut line = String::new();
        BufReader::new(shim.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let response: CpToShim = serde_json::from_str(&line).unwrap();
        assert!(matches!(
            response,
            CpToShim::McpResponse {
                response: McpResponse::Unsupported { .. },
                ..
            }
        ));
    }
    assert_eq!(
        launcher.specs().len(),
        1,
        "neither escaping path may reach the launcher"
    );
    assert!(tunel_cp::testing::pending_approval_counts(&cp).is_empty());
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn queued_spawn_is_cancelled_when_parent_authority_revision_changes() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, mut shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    tunel_cp::testing::pause_spawn_workers(&cp);

    let request_started = Instant::now();
    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "authority-revision-1".into(),
            request: McpRequest::LaunchResident {
                name: "Revision fenced child".into(),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: "Do not cross an authority revision".into(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(
        request_started.elapsed() < Duration::from_secs(1),
        "queue admission must answer before the MCP relay deadline"
    );
    assert!(matches!(
        serde_json::from_str::<CpToShim>(&line).unwrap(),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));

    let record = cp.record(&parent).unwrap();
    let lifecycle = (record.state, record.state_since);
    let generation = record
        .execution
        .authority
        .effective_generation
        .clone()
        .unwrap();
    let mut revised = record.execution.authority.launch_policy.clone().unwrap();
    revised.revision = "authority-revision-changed".into();
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    registry
        .set_launch_authority(&parent, &generation, revised.clone())
        .unwrap();
    assert!(registry
        .register_authority(
            &parent,
            &generation,
            &revised.revision,
            tunel_cp::grant::ResolvedSandbox::Unrestricted,
        )
        .unwrap());
    drop(registry);
    let still_same_lifecycle = cp.record(&parent).unwrap();
    assert_eq!(
        (still_same_lifecycle.state, still_same_lifecycle.state_since),
        lifecycle
    );

    tunel_cp::testing::resume_spawn_workers(&cp);
    assert!(wait_for_spawn_workers_idle(&cp));
    let state = spawn_state(&temp);
    assert_eq!(
        state["operations"][0]["state"]["result"]["kind"],
        "cancelled"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Revision fenced child"));
    assert!(!launcher
        .specs()
        .iter()
        .any(|spec| { spec.prompt.as_deref() == Some("Do not cross an authority revision") }));
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn queued_spawn_cancels_on_parent_generation_change() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, mut shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    tunel_cp::testing::pause_spawn_workers(&cp);

    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "generation-change-1".into(),
            request: McpRequest::LaunchResident {
                name: "Generation fenced child".into(),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: "Do not cross a lifecycle generation".into(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<CpToShim>(&line).unwrap(),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));

    let before = cp.record(&parent).unwrap();
    let mut registry = Registry::load_or_create(&registry_path).unwrap();
    registry
        .apply(&parent, &tunel_cp::lifecycle::Event::RestartDeclared)
        .unwrap();
    drop(registry);
    let after = cp.record(&parent).unwrap();
    assert_ne!(after.state_since, before.state_since);
    tunel_cp::testing::resume_spawn_workers(&cp);
    assert!(wait_for_spawn_workers_idle(&cp));
    let state = spawn_state(&temp);
    assert_eq!(
        state["operations"][0]["state"]["result"]["kind"],
        "cancelled"
    );
    assert!(!registry_records(&registry_path)
        .iter()
        .any(|record| record.name == "Generation fenced child"));
    assert!(!launcher
        .specs()
        .iter()
        .any(|spec| { spec.prompt.as_deref() == Some("Do not cross a lifecycle generation") }));
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}

#[test]
fn disconnected_terminal_notice_replays_after_control_plane_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let parent_dir = root.join("project");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .browse_root(Some(root.clone()))
        .codex_bin("/bin/true")
        .launcher(launcher.clone())
        .bind();
    tunel_cp::testing::set_mcp_launch_resident_enabled_for_test(&cp, true);
    let (parent, mut shim, first_adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let (entered, release) = launcher.gate_child_launches();

    serde_json::to_writer(
        &mut shim,
        &ShimToCp::McpRequest {
            model_id: parent.clone(),
            request_id: "spawn-offline-1".into(),
            request: McpRequest::LaunchResident {
                name: "Offline child".into(),
                harness: Harness::Codex,
                dir: parent_dir.display().to_string(),
                prompt: "Review the restart path".into(),
            },
        },
    )
    .unwrap();
    shim.write_all(b"\n").unwrap();
    shim.flush().unwrap();
    let mut line = String::new();
    BufReader::new(shim.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<CpToShim>(&line).unwrap(),
        CpToShim::McpResponse {
            response: McpResponse::Pending { .. },
            ..
        }
    ));
    entered.recv_timeout(WAIT).unwrap();
    drop(shim);
    wait("the parent's shim to disconnect", || {
        Ok((!tunel_cp::testing::shim_is_connected(&cp, &parent)).then_some(()))
    });
    release.send(()).unwrap();
    assert!(wait_for_spawn_workers_idle(&cp));
    let state = spawn_state(&temp);
    assert_eq!(
        state["operations"][0]["outcome_notice_delivery"], "owed",
        "offline notice did not remain owed: {state}"
    );

    // Crash boundary: the control plane has persisted the dispatch claim and
    // written the notice, but the receiver acknowledgement has not arrived.
    let mut interrupted = UnixStream::connect(temp.path().join("adapter.sock")).unwrap();
    serde_json::to_writer(
        &mut interrupted,
        &ShimToCp::Hello {
            model_id: parent.clone(),
        },
    )
    .unwrap();
    interrupted.write_all(b"\n").unwrap();
    interrupted.flush().unwrap();
    let mut interrupted_line = String::new();
    BufReader::new(interrupted.try_clone().unwrap())
        .read_line(&mut interrupted_line)
        .unwrap();
    let first_notice = match serde_json::from_str::<CpToShim>(&interrupted_line).unwrap() {
        CpToShim::SpawnOutcomeNotice { operation_id, .. } => operation_id,
        other => panic!("expected pre-crash notice dispatch, got {other:?}"),
    };
    drop(interrupted);
    wait("the notice claim to be durable", || {
        let state = spawn_state(&temp);
        Ok((state["operations"][0]["outcome_notice_delivery"] == "dispatching").then_some(()))
    });

    tunel_cp::testing::shutdown(&cp);
    first_adapter.join().unwrap().unwrap();
    drop(cp);
    let restarted = rebind(
        CpBuilder::new(temp.path())
            .browse_root(Some(root))
            .codex_bin("/bin/true")
            .launcher(launcher),
    );
    tunel_cp::testing::recover_spawn_operations(&restarted);
    let cp_for_adapter = Arc::clone(&restarted);
    let adapter = std::thread::spawn(move || tunel_cp::testing::serve_adapter(cp_for_adapter));
    let mut resumed = UnixStream::connect(temp.path().join("adapter.sock")).unwrap();
    serde_json::to_writer(
        &mut resumed,
        &ShimToCp::Hello {
            model_id: parent.clone(),
        },
    )
    .unwrap();
    resumed.write_all(b"\n").unwrap();
    resumed.flush().unwrap();
    line.clear();
    BufReader::new(resumed.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let operation_id = match serde_json::from_str::<CpToShim>(&line).unwrap() {
        CpToShim::SpawnOutcomeNotice {
            operation_id,
            result: tunel_cp::spawn::SpawnResult::Launched { .. },
        } => operation_id,
        other => panic!("expected terminal outcome notice, got {other:?}"),
    };
    assert_eq!(operation_id, first_notice);
    serde_json::to_writer(
        &mut resumed,
        &ShimToCp::SpawnOutcomeAck {
            model_id: parent.clone(),
            operation_id,
        },
    )
    .unwrap();
    resumed.write_all(b"\n").unwrap();
    resumed.flush().unwrap();

    wait("the delivery ack to be durable", || {
        let state = spawn_state(&temp);
        Ok((state["operations"][0]["outcome_notice_delivery"] == "delivered").then_some(()))
    });
    serde_json::to_writer(
        &mut resumed,
        &ShimToCp::Hello {
            model_id: parent.clone(),
        },
    )
    .unwrap();
    resumed.write_all(b"\n").unwrap();
    resumed.flush().unwrap();
    resumed
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut duplicate = String::new();
    let duplicate_read = BufReader::new(resumed.try_clone().unwrap()).read_line(&mut duplicate);
    assert!(
        matches!(duplicate_read, Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock || error.kind() == std::io::ErrorKind::TimedOut),
        "a durable delivery ack must prevent replay, received {duplicate:?}"
    );
    tunel_cp::testing::shutdown(&restarted);
    adapter.join().unwrap().unwrap();
}

#[test]
fn terminal_cleanup_pending_at_crash_is_reconciled_on_restart_without_launch() {
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .launcher(launcher.clone())
        .bind();
    let parent_dir = temp.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let parent = cp
        .start_resident_as(&parent_dir, &parent_dir.join("m.md"), None, Harness::Codex)
        .unwrap();
    let launch_count_before_recovery = launcher.specs().len();
    let (operation_id, child_id) =
        tunel_cp::testing::seed_terminal_cleanup_crash_state(&cp, &parent, "cleanup child");

    tunel_cp::testing::shutdown(&cp);
    drop(cp);

    let restarted = rebind(CpBuilder::new(temp.path()).launcher(launcher.clone()));
    tunel_cp::testing::recover_spawn_operations(&restarted);

    assert!(restarted.record(&child_id).is_none());
    assert_eq!(launcher.specs().len(), launch_count_before_recovery);
    tunel_cp::testing::shutdown(&restarted);
    drop(restarted);
    let store = tunel_cp::spawn::SpawnStore::open(&temp.path().join("store")).unwrap();
    let terminal = store.get(&operation_id).unwrap();
    assert!(matches!(
        terminal.state,
        tunel_cp::spawn::SpawnState::Terminal { .. }
    ));
    assert_eq!(terminal.cleanup_child_id, None);
}

#[test]
fn terminal_trace_receipt_prevents_projection_resurrection_after_eviction_restart() {
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let build = || {
        tunel_cp::testing::CpBuilder::new(temp.path())
            .trace_cap_bytes(256)
            .launcher(launcher.clone())
    };
    let cp = build().bind();
    let parent_dir = temp.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let parent = cp
        .start_resident_as(&parent_dir, &parent_dir.join("m.md"), None, Harness::Codex)
        .unwrap();
    let (operation_id, _) =
        tunel_cp::testing::seed_terminal_cleanup_crash_state(&cp, &parent, "projection child");
    tunel_cp::testing::recover_spawn_operations(&cp);
    let channel = format!("trace/{parent}");
    let trace_path = temp
        .path()
        .join("store")
        .join(format!("trace%2F{parent}.jsonl"));
    let contains_operation = || {
        std::fs::read_to_string(&trace_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .any(|record| record["body"]["event_id"] == operation_id)
    };
    assert!(
        contains_operation(),
        "terminal event was not initially projected"
    );
    for _ in 0..4 {
        tunel_cp::testing::record_marker(
            &cp,
            &parent,
            serde_json::json!({"type":"tunel","subtype":"eviction-fixture","padding":"x".repeat(512)}),
        )
        .unwrap();
    }
    // Eviction runs on its own thread, a moment after the append that asked.
    wait(
        &format!("the terminal marker to be evicted from {channel}"),
        || Ok((!contains_operation()).then_some(())),
    );
    tunel_cp::testing::shutdown(&cp);
    drop(cp);

    let restarted = rebind(build());
    tunel_cp::testing::recover_spawn_operations(&restarted);
    assert!(
        !contains_operation(),
        "durable projection receipt resurrected an evicted marker"
    );
    tunel_cp::testing::shutdown(&restarted);
}

#[test]
fn bound_refusal_append_before_ack_is_deduplicated_and_acked_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .launcher(launcher.clone())
        .bind();
    let parent_dir = temp.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let parent = cp
        .start_resident_as(&parent_dir, &parent_dir.join("m.md"), None, Harness::Codex)
        .unwrap();
    let event_id = tunel_cp::testing::seed_bound_refusal_append_before_ack(&cp, &parent);
    let trace_path = temp
        .path()
        .join("store")
        .join(format!("trace%2F{parent}.jsonl"));
    tunel_cp::testing::shutdown(&cp);
    drop(cp);

    let restarted = rebind(CpBuilder::new(temp.path()).launcher(launcher));
    tunel_cp::testing::recover_spawn_operations(&restarted);
    tunel_cp::testing::shutdown(&restarted);
    drop(restarted);

    let store = tunel_cp::spawn::SpawnStore::open(&temp.path().join("store")).unwrap();
    assert!(store.pending_bound_refusal_events().is_empty());
    let projected = std::fs::read_to_string(trace_path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|frame| frame["body"]["event_id"] == event_id)
        .count();
    assert_eq!(projected, 1, "recovery duplicated the pre-crash marker");
}

#[test]
fn terminal_projection_ack_failure_releases_claim_for_in_process_retry() {
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .launcher(launcher)
        .bind();
    let parent_dir = temp.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let parent = cp
        .start_resident_as(&parent_dir, &parent_dir.join("m.md"), None, Harness::Codex)
        .unwrap();
    let (operation_id, _) =
        tunel_cp::testing::seed_terminal_cleanup_crash_state(&cp, &parent, "projection ack child");
    tunel_cp::testing::fail_next_terminal_projection_ack(&cp, &operation_id);

    tunel_cp::testing::recover_spawn_operations(&cp);
    tunel_cp::testing::recover_spawn_operations(&cp);
    let trace_path = temp
        .path()
        .join("store")
        .join(format!("trace%2F{parent}.jsonl"));
    let projected = std::fs::read_to_string(trace_path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|frame| frame["body"]["event_id"] == operation_id)
        .count();
    assert_eq!(projected, 1);
    tunel_cp::testing::shutdown(&cp);
    drop(cp);
    let store = tunel_cp::spawn::SpawnStore::open(&temp.path().join("store")).unwrap();
    let operation = store.get(&operation_id).unwrap();
    assert!(operation.terminal_trace_projected);
    assert!(!operation.terminal_trace_projection_claimed);
}

#[test]
fn bound_refusal_ack_failure_releases_claim_for_in_process_retry() {
    let temp = tempfile::tempdir().unwrap();
    let launcher = Arc::new(RecordingLauncher::default());
    let cp = tunel_cp::testing::CpBuilder::new(temp.path())
        .launcher(launcher)
        .bind();
    let parent_dir = temp.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let parent = cp
        .start_resident_as(&parent_dir, &parent_dir.join("m.md"), None, Harness::Codex)
        .unwrap();
    let event_id = tunel_cp::testing::seed_bound_refusal_append_before_ack(&cp, &parent);
    tunel_cp::testing::release_bound_refusal_claim(&cp, &event_id);
    tunel_cp::testing::fail_next_bound_refusal_ack(&cp, &event_id);

    tunel_cp::testing::recover_spawn_operations(&cp);
    tunel_cp::testing::recover_spawn_operations(&cp);
    tunel_cp::testing::shutdown(&cp);
    drop(cp);
    let store = tunel_cp::spawn::SpawnStore::open(&temp.path().join("store")).unwrap();
    assert!(store.pending_bound_refusal_events().is_empty());
    let trace_path = temp
        .path()
        .join("store")
        .join(format!("trace%2F{parent}.jsonl"));
    let projected = std::fs::read_to_string(trace_path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|frame| frame["body"]["event_id"] == event_id)
        .count();
    assert_eq!(projected, 1);
}

/// A native logical row as the owner shim records it: its outer state is
/// `Running` for its whole life and its real lifecycle is `native_state`.
fn seed_native_row(
    registry_path: &std::path::Path,
    template: &tunel_cp::registry::ResidentRecord,
    model_id: &str,
    owner_id: &str,
    native_state: proto::payload::NativeState,
) {
    let mut record = template.clone();
    record.model_id = model_id.into();
    record.unit = String::new();
    record.name = format!("native {model_id}");
    record.parent_id = Some(owner_id.into());
    record.origin = ResidentOrigin::Native;
    record.state = ResidentState::Running;
    record.execution.kind = proto::payload::ExecutionKind::Native;
    record.execution.execution_owner_id = owner_id.into();
    record.execution.authority_owner_id = owner_id.into();
    record.execution.native_state = Some(native_state);
    record.execution.memory_max_bytes = None;
    let mut registry = Registry::load_or_create(registry_path).unwrap();
    registry.insert(record).unwrap();
}

#[test]
fn operator_launch_is_not_refused_by_any_resident_count() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, _launcher, root) = daemon(&temp);
    let dir = root.join("project");
    let first = cp
        .start_resident_as(&dir, &dir.join("agents/mandate.md"), None, Harness::Codex)
        .unwrap();
    let registry_path = temp.path().join("registry.json");
    let template = cp.record(&first).unwrap();
    let memory = template.execution.memory_max_bytes.unwrap();
    for index in 0..tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS {
        seed_active_resident(
            &registry_path,
            &template,
            &format!("live-{index}"),
            &format!("Live {index}"),
            None,
            ResidentOrigin::Operator,
            memory,
        );
    }
    for (index, state) in [
        proto::payload::NativeState::Detached,
        proto::payload::NativeState::Unknown,
    ]
    .into_iter()
    .cycle()
    .take(tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS)
    .enumerate()
    {
        seed_native_row(
            &registry_path,
            &template,
            &format!("native-{index:040x}"),
            &first,
            state,
        );
    }

    let launched = cp.start_resident_as(&dir, &dir.join("agents/mandate.md"), None, Harness::Codex);
    assert!(
        launched.is_ok(),
        "an operator launch must not be refused by a resident count: {launched:?}"
    );
    tunel_cp::testing::shutdown(&cp);
}

#[test]
fn mcp_spawn_admission_never_counts_native_rows_as_independent_residents() {
    let temp = tempfile::tempdir().unwrap();
    let (cp, launcher, root) = daemon(&temp);
    let parent_dir = root.join("project");
    let (parent, shim, adapter) = authenticated_parent(&cp, &launcher, &parent_dir);
    let registry_path = temp.path().join("registry.json");
    let parent_record = cp.record(&parent).unwrap();
    // Far more native rows than either independent bound, all reading the
    // outer `Running` a native row keeps for its whole life.
    for (index, state) in [
        proto::payload::NativeState::Detached,
        proto::payload::NativeState::Unknown,
        proto::payload::NativeState::Running,
    ]
    .into_iter()
    .cycle()
    .take(2 * tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS)
    .enumerate()
    {
        seed_native_row(
            &registry_path,
            &parent_record,
            &format!("native-{index:040x}"),
            &parent,
            state,
        );
    }

    let admitted = launch_request(
        &cp,
        &shim,
        &parent,
        "native-rows-do-not-count",
        "Child beside natives",
        &parent_dir,
    );
    assert!(
        matches!(
            &admitted,
            CpToShim::McpResponse {
                request_id,
                response: McpResponse::Pending { .. }
            } if request_id == "native-rows-do-not-count"
        ),
        "native rows consumed the independent quota: {admitted:?}"
    );
    tunel_cp::testing::shutdown(&cp);
    adapter.join().unwrap().unwrap();
}
