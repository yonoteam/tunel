use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use tunel_cp::daemon::disk_guard::{
    thresholds, DiskGuard, DiskLevel, FsProbe, FsStats, Mount, Scope,
};

const GIB: u64 = 1024 * 1024 * 1024;

#[test]
fn emergency_admission_is_global_and_recovers_above_reserve_before_warning_clears() {
    let mut guard = DiskGuard::default();
    assert!(
        guard.launch_allowed().is_err(),
        "an unsampled guard has no decision"
    );
    let mounts = [mount("root", "/", true), mount("private", "/private", true)];
    for (free, allowed) in [(15 * GIB, true), (10 * GIB, false), (10 * GIB + 1, true)] {
        let state = guard
            .sample(
                &scope(&["/", "/private"], &[]),
                &mounts,
                &probe(&[
                    ("/", stats(100 * GIB, 90 * GIB)),
                    ("/private", stats(100 * GIB, free)),
                ]),
            )
            .unwrap();
        assert_eq!(guard.launch_allowed().is_ok(), allowed);
        assert_eq!(state.warnings().len(), 1);
        assert_eq!(state.warnings()[0].path, "/private");
    }
}

#[test]
fn disk_emergency_stops_and_explains_residents_on_other_filesystems() {
    let cp = tunel_cp::testing::CpBuilder::new_temp();
    let one = cp.register_running("on-full-volume");
    let other = cp.register_running("on-another-volume");
    let mut guard = DiskGuard::default();
    let state = guard
        .sample(
            &scope(&["/private"], &[]),
            &[mount("private", "/private", true)],
            &probe(&[("/private", stats(100 * GIB, 10 * GIB))]),
        )
        .unwrap();
    tunel_cp::testing::apply_disk_state(&cp.cp, &state);
    for id in [one, other] {
        let row = cp.cp.record(&id).unwrap();
        assert_eq!(row.state, tunel_cp::lifecycle::ResidentState::Stopped);
        assert_eq!(row.reason.as_deref(), Some("Tunel stopped this resident because a writable filesystem reached its emergency reserve."));
    }
}

#[test]
fn all_stop_intents_are_durable_before_resident_app_and_final_slice_stops() {
    use std::sync::{Arc, Mutex};
    use tunel_cp::app::launch::{AppLaunch, AppLauncher};
    use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
    struct Residents {
        registry: PathBuf,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl ResidentLauncher for Residents {
        fn launch(&self, _: &LaunchSpec) -> anyhow::Result<()> {
            panic!("emergency creates no process")
        }
        fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
            let registry = tunel_cp::registry::Registry::load_or_create(&self.registry).unwrap();
            for record in registry.list() {
                assert_eq!(
                    record.reason.as_deref(),
                    Some(tunel_cp::lifecycle::REASON_DISK_EMERGENCY)
                );
                if record.state != tunel_cp::lifecycle::ResidentState::Stopped {
                    assert!(
                        record.execution.owner_hard_stop_intent.is_some(),
                        "all intents precede the first kill"
                    );
                }
            }
            self.log.lock().unwrap().push(unit.into());
            Ok(StopOutcome::Stopped)
        }
        fn stop_resident_slice(&self) -> anyhow::Result<()> {
            self.log.lock().unwrap().push("slice".into());
            Ok(())
        }
        fn liveness(&self, _: &str) -> Liveness {
            Liveness::Alive
        }
        fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
            Ok(())
        }
    }
    struct Apps(Arc<Mutex<Vec<String>>>);
    impl AppLauncher for Apps {
        fn start(&self, _: &AppLaunch) -> anyhow::Result<()> {
            panic!("emergency creates no App")
        }
        fn stop(&self, unit: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(unit.into());
            Ok(())
        }
        fn is_running(&self, _: &str) -> bool {
            true
        }
        fn running_units(&self) -> Vec<String> {
            vec![
                "tunel-app-8601.service".into(),
                "tunel-app-8602.service".into(),
            ]
        }
    }
    for fail_proof in [false, true] {
        let log = Arc::new(Mutex::new(vec![]));
        let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| {
            let registry = b.config().registry_path;
            b.launcher(Arc::new(Residents {
                registry,
                log: log.clone(),
            }))
            .app_launcher(Arc::new(Apps(log.clone())))
        });
        cp.register_running("first");
        cp.register_running("second");
        tunel_cp::testing::refuse_disk_proof_writes(&cp.cp, fail_proof);
        let state = DiskGuard::default()
            .sample(
                &scope(&["/private"], &[]),
                &[mount("private", "/private", true)],
                &probe(&[("/private", stats(100 * GIB, 10 * GIB))]),
            )
            .unwrap();
        tunel_cp::testing::apply_disk_state(&cp.cp, &state);
        let calls = log.lock().unwrap();
        assert_eq!(calls.len(), 5);
        assert!(calls[..2].iter().all(|c| c.starts_with("resident-")));
        assert_eq!(
            &calls[2..],
            &["tunel-app-8601.service", "tunel-app-8602.service", "slice"]
        );
        let warning = &state.warnings()[0];
        assert_eq!(warning.path, "/private");
        assert_eq!(warning.available_bytes, 10 * GIB);
        assert_eq!(warning.level, proto::payload::DiskWarningLevel::Emergency);
        if fail_proof {
            assert_eq!(
                cp.cp
                    .start_resident(cp.dir.path(), &cp.dir.path().join("mandate.md"), None)
                    .unwrap_err()
                    .to_string(),
                tunel_cp::resident_slice::DISK_UNAVAILABLE_REASON
            );
        }
    }
}

struct Probe {
    stats: BTreeMap<PathBuf, FsStats>,
    denied: Vec<PathBuf>,
}

#[test]
fn slice_containment_settles_a_failed_per_unit_stop_without_losing_its_disk_reason() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
    struct Residents(AtomicBool);
    impl ResidentLauncher for Residents {
        fn launch(&self, _: &LaunchSpec) -> anyhow::Result<()> {
            panic!("no launch")
        }
        fn stop(&self, _: &str) -> anyhow::Result<StopOutcome> {
            Ok(StopOutcome::Failed("unconfirmed per-unit stop".into()))
        }
        fn stop_resident_slice(&self) -> anyhow::Result<()> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn liveness(&self, _: &str) -> Liveness {
            if self.0.load(Ordering::SeqCst) {
                Liveness::Gone
            } else {
                Liveness::Alive
            }
        }
        fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| {
        b.launcher(Arc::new(Residents(AtomicBool::new(false))))
    });
    let id = cp.register_running("slice-contained");
    let state = DiskGuard::default()
        .sample(
            &scope(&["/"], &[]),
            &[mount("root", "/", true)],
            &probe(&[("/", stats(100 * GIB, 10 * GIB))]),
        )
        .unwrap();
    tunel_cp::testing::apply_disk_state(&cp.cp, &state);
    let row = cp.cp.record(&id).unwrap();
    assert_eq!(row.state, tunel_cp::lifecycle::ResidentState::Stopped);
    assert_eq!(
        row.reason.as_deref(),
        Some(tunel_cp::lifecycle::REASON_DISK_EMERGENCY)
    );
    assert!(row.execution.owner_hard_stop_intent.is_none());
}
#[test]
fn emergency_intent_survives_failed_containment_alive_and_disk_recovery_until_gone() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
    struct Residents(Arc<AtomicBool>);
    impl ResidentLauncher for Residents {
        fn launch(&self, _: &LaunchSpec) -> anyhow::Result<()> {
            panic!("no launch")
        }
        fn stop(&self, _: &str) -> anyhow::Result<StopOutcome> {
            Ok(StopOutcome::Failed("per-unit stop failed".into()))
        }
        fn stop_resident_slice(&self) -> anyhow::Result<()> {
            anyhow::bail!("containment failed")
        }
        fn liveness(&self, _: &str) -> Liveness {
            if self.0.load(Ordering::SeqCst) {
                Liveness::Gone
            } else {
                Liveness::Alive
            }
        }
        fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let gone = Arc::new(AtomicBool::new(false));
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| {
        b.launcher(Arc::new(Residents(gone.clone())))
    });
    let id = cp.register_running("failed-containment");
    let mut guard = DiskGuard::default();
    for free in [10 * GIB, 10 * GIB + 1] {
        let state = guard
            .sample(
                &scope(&["/"], &[]),
                &[mount("root", "/", true)],
                &probe(&[("/", stats(100 * GIB, free))]),
            )
            .unwrap();
        tunel_cp::testing::apply_disk_state(&cp.cp, &state);
        tunel_cp::testing::reconcile_records(&cp.cp);
        let row = cp.cp.record(&id).unwrap();
        assert!(
            row.execution.owner_hard_stop_intent.is_some(),
            "Alive cannot erase the emergency cause, even after recovery"
        );
        assert_eq!(
            row.reason.as_deref(),
            Some(tunel_cp::lifecycle::REASON_DISK_EMERGENCY)
        );
        assert_ne!(row.state, tunel_cp::lifecycle::ResidentState::Stopped);
    }
    assert!(guard.launch_allowed().is_ok());
    gone.store(true, Ordering::SeqCst);
    tunel_cp::testing::reconcile_records(&cp.cp);
    let row = cp.cp.record(&id).unwrap();
    assert_eq!(row.state, tunel_cp::lifecycle::ResidentState::Stopped);
    assert_eq!(
        row.reason.as_deref(),
        Some(tunel_cp::lifecycle::REASON_DISK_EMERGENCY)
    );
    assert!(row.execution.owner_hard_stop_intent.is_none());
    assert_eq!(row.marks_owed.len(), 1, "one confirmed stop mark");
    let marks = serde_json::to_value(&row.marks_owed).unwrap();
    tunel_cp::testing::reconcile_records(&cp.cp);
    assert_eq!(
        serde_json::to_value(cp.cp.record(&id).unwrap().marks_owed).unwrap(),
        marks
    );
}

#[test]
fn non_disk_alive_hard_stop_intent_still_clears() {
    use std::sync::Arc;
    use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
    struct Alive;
    impl ResidentLauncher for Alive {
        fn launch(&self, _: &LaunchSpec) -> anyhow::Result<()> {
            panic!("no launch")
        }
        fn stop(&self, _: &str) -> anyhow::Result<StopOutcome> {
            panic!("no stop")
        }
        fn liveness(&self, _: &str) -> Liveness {
            Liveness::Alive
        }
        fn verify_peer(&self, _: &str, _: Peer) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let cp = tunel_cp::testing::CpBuilder::new_temp_with(|b| b.launcher(Arc::new(Alive)));
    let id = cp.register_running("ordinary-stop");
    let row = cp.cp.record(&id).unwrap();
    let mut registry = tunel_cp::registry::Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry
        .prepare_owner_hard_stop_intent(&id, row.state, row.state_since)
        .unwrap();
    drop(registry);
    tunel_cp::testing::reconcile_records(&cp.cp);
    assert!(cp
        .cp
        .record(&id)
        .unwrap()
        .execution
        .owner_hard_stop_intent
        .is_none());
}

impl FsProbe for Probe {
    fn authority_root(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        Ok((!path.ends_with("not-created")).then(|| path.into()))
    }
    fn existing_ancestor(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(if path.ends_with("not-created") {
            path.parent().unwrap()
        } else {
            path
        }
        .into())
    }
    fn stats(&self, path: &Path) -> io::Result<FsStats> {
        self.stats
            .get(path)
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected probe: {}", path.display())))
    }
    fn writable(&self, path: &Path) -> bool {
        !self.denied.contains(&path.into())
    }
}
fn mount(device: &str, path: &str, writable: bool) -> Mount {
    Mount {
        device: device.into(),
        point: path.into(),
        writable,
    }
}
fn stats(total: u64, available: u64) -> FsStats {
    FsStats {
        blocks: total,
        available,
        free: total,
        block_size: 1,
    }
}
fn probe(entries: &[(&str, FsStats)]) -> Probe {
    Probe {
        stats: entries
            .iter()
            .map(|(p, s)| (PathBuf::from(p), *s))
            .collect(),
        denied: vec![],
    }
}
fn scope(explicit: &[&str], roots: &[&str]) -> Scope {
    Scope {
        explicit: explicit.iter().map(PathBuf::from).collect(),
        authority_roots: roots.iter().map(PathBuf::from).collect(),
    }
}

#[test]
fn capacity_bounded_thresholds_and_equality_use_operator_available_blocks() {
    for (total, e, w) in [
        (4 * GIB, 2 * GIB, 3 * GIB),
        (12 * GIB, 6 * GIB, 9 * GIB),
        (100 * GIB, 10 * GIB, 20 * GIB),
        // Root capacity measured on the operator's host, 6 November 2026.
        (1_006_450_962_432, 20_129_019_248, 50_322_548_121),
        (4000 * GIB, 80 * GIB, 200 * GIB),
    ] {
        assert_eq!(thresholds(total), (e, w));
        let mut guard = DiskGuard::default();
        let mounts = [mount("8:1", "/", true)];
        for (available, level) in [
            (total, DiskLevel::Healthy),
            (w + 1, DiskLevel::Healthy),
            (w, DiskLevel::Warning),
            (e + 1, DiskLevel::Warning),
            (e, DiskLevel::Emergency),
            (0, DiskLevel::Emergency),
        ] {
            let state = guard
                .sample(
                    &scope(&["/"], &[]),
                    &mounts,
                    &probe(&[("/", stats(total, available))]),
                )
                .unwrap();
            assert_eq!(state.filesystems[0].level, level, "{total}: {available}");
            assert_eq!(
                state.emergency_filesystems().count(),
                usize::from(level == DiskLevel::Emergency)
            );
        }
        // Re-admission requires free space strictly above E. Warning persists through W.
        let state = guard
            .sample(
                &scope(&["/"], &[]),
                &mounts,
                &probe(&[("/", stats(total, e + 1))]),
            )
            .unwrap();
        assert_eq!(state.emergency_filesystems().count(), 0);
        assert_eq!(state.warnings().len(), 1);
        // f_bfree remains total in this fixture: reserved blocks must not hide pressure.
        assert_eq!(state.filesystems[0].available_bytes, e + 1);
    }
}

#[test]
fn aliases_nested_scope_tmpfs_and_zero_capacity_are_handled_without_scanning_root() {
    let mounts = [
        mount("8:1", "/", true),
        mount("8:1", "/alias", true),
        mount("8:2", "/work/data", true),
        mount("8:3", "/work/readonly", false),
        mount("8:4", "/work/denied", true),
        mount("8:5", "/boot", true),
        mount("0:2", "/run/user/portal", true),
        mount("0:3", "/dev/shm", true),
        mount("0:4", "/work/zero", true),
        mount("8:6", "/application/data", true),
    ];
    let mut p = probe(&[
        ("/", stats(100 * GIB, 15 * GIB)),
        ("/work/data", stats(100 * GIB, 15 * GIB)),
        ("/dev/shm", stats(GIB, GIB / 2)),
        ("/work/zero", stats(0, 0)),
        ("/application/data", stats(100 * GIB, 15 * GIB)),
    ]);
    p.denied.push("/work/denied".into());
    let state = DiskGuard::default()
        .sample(
            &scope(
                &["/", "/alias", "/dev/shm", "/work/not-created"],
                &["/work", "/application"],
            ),
            &mounts,
            &p,
        )
        .unwrap();
    assert_eq!(state.filesystems.len(), 4);
    assert_eq!(state.warnings().len(), 4);
    assert!(state
        .filesystems
        .iter()
        .any(|f| f.path == Path::new("/dev/shm")));
    assert!(!state
        .filesystems
        .iter()
        .any(|f| f.path == Path::new("/boot")));
}

#[test]
fn one_notice_per_resident_per_warning_episode_and_recovery_above_warning() {
    let mut guard = DiskGuard::default();
    let mounts = [mount("8:1", "/", true), mount("8:1", "/alias", true)];
    let s = scope(&["/", "/alias"], &[]);
    let low = probe(&[("/", stats(100 * GIB, 15 * GIB))]);
    let first = guard.sample(&s, &mounts, &low).unwrap();
    let notice = guard.pending_notices("resident", &first);
    assert_eq!(notice.len(), 1);
    let text = notice[0].text();
    assert!(text.contains("15.0 GiB") && text.contains("15.0%"));
    assert!(text.contains("inspect") && text.contains("avoid large writes"));
    assert!(!text.contains("you caused"));
    guard.notice_confirmed("resident", &notice[0]);
    let repeated = guard.sample(&s, &mounts, &low).unwrap();
    assert!(guard.pending_notices("resident", &repeated).is_empty());
    assert_eq!(
        guard.pending_notices("cleanup-resident", &repeated).len(),
        1
    );
    let equality = guard
        .sample(&s, &mounts, &probe(&[("/", stats(100 * GIB, 20 * GIB))]))
        .unwrap();
    assert_eq!(equality.warnings().len(), 1);
    let recovered = guard
        .sample(
            &s,
            &mounts,
            &probe(&[("/", stats(100 * GIB, 20 * GIB + 1))]),
        )
        .unwrap();
    assert!(recovered.warnings().is_empty());
    let next = guard.sample(&s, &mounts, &low).unwrap();
    assert_eq!(guard.pending_notices("resident", &next).len(), 1);
    assert!(next.filesystems[0].episode > first.filesystems[0].episode);
}

#[test]
fn activity_warnings_are_optional_and_roundtrip_without_changing_old_maps() {
    use proto::payload::{Activity, ServerPayload};
    let old: Activity = serde_json::from_value(serde_json::json!({"models":[]})).unwrap();
    assert!(old.warnings.is_empty());
    assert_eq!(old.to_body(), serde_json::json!({"models":[]}));
    let state = DiskGuard::default()
        .sample(
            &scope(&["/"], &[]),
            &[mount("8:1", "/", true)],
            &probe(&[("/", stats(100 * GIB, 15 * GIB))]),
        )
        .unwrap();
    let map = Activity {
        models: vec![],
        warnings: state.warnings(),
    };
    assert_eq!(
        serde_json::from_value::<Activity>(map.to_body()).unwrap(),
        map
    );
}

#[test]
fn a_private_nested_filesystem_notifies_its_resident_but_not_an_unrelated_resident() {
    let mounts = [mount("8:1", "/", true), mount("8:2", "/work/data", true)];
    let p = probe(&[
        ("/", stats(100 * GIB, 90 * GIB)),
        ("/work/data", stats(100 * GIB, 15 * GIB)),
    ]);
    let mut guard = DiskGuard::default();
    let state = guard
        .sample(&scope(&["/"], &["/work", "/other"]), &mounts, &p)
        .unwrap();
    assert_eq!(state.warnings().len(), 1);
    assert_eq!(
        guard
            .pending_notices_for_scope("affected", &state, &scope(&["/"], &["/work"]), &mounts, &p)
            .unwrap()
            .len(),
        1
    );
    assert!(guard
        .pending_notices_for_scope(
            "unrelated",
            &state,
            &scope(&["/"], &["/other"]),
            &mounts,
            &p
        )
        .unwrap()
        .is_empty());
}

#[test]
fn mountinfo_decodes_paths_and_both_layers_of_readonly_options() {
    use tunel_cp::daemon::disk_guard::parse_mountinfo;
    let mounts = parse_mountinfo("1 0 8:1 / / rw - ext4 /dev/sda rw\n2 1 8:2 / /work/with\\040space rw,nosuid - ext4 /dev/sdb rw\n3 1 8:3 / /read-only ro - ext4 /dev/sdc rw\n4 1 8:4 / /super-read-only rw - ext4 /dev/sdd ro\n").unwrap();
    assert_eq!(mounts[1].point, Path::new("/work/with space"));
    assert!(mounts[0].writable && mounts[1].writable);
    assert!(!mounts[2].writable && !mounts[3].writable);
    assert!(parse_mountinfo("malformed").is_err());
    assert!(parse_mountinfo("1 0 8:1 / /bad\\777 rw - ext4 /dev/sda rw").is_err());
}

#[test]
fn a_failed_probe_keeps_the_last_warning_and_does_not_start_a_new_episode() {
    let mounts = [mount("8:1", "/", true)];
    let mut guard = DiskGuard::default();
    let s = scope(&["/"], &[]);
    let first = guard
        .sample(&s, &mounts, &probe(&[("/", stats(100 * GIB, 15 * GIB))]))
        .unwrap();
    let unreadable = guard.sample(&s, &mounts, &probe(&[])).unwrap();
    assert_eq!(unreadable.warnings(), first.warnings());
    assert_eq!(
        unreadable.filesystems[0].episode,
        first.filesystems[0].episode
    );
}

#[test]
fn real_probe_resolves_missing_paths_and_symlink_aliases_without_filling_a_disk() {
    use tunel_cp::daemon::disk_guard::{FsProbe, SystemProbe};
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/t");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("disk-probe-")
        .tempdir_in(scratch)
        .unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
    assert_eq!(
        SystemProbe
            .existing_ancestor(&alias.join("missing").join("nested"))
            .unwrap(),
        dir.path().canonicalize().unwrap()
    );
    let stats = SystemProbe.stats(dir.path()).unwrap();
    assert!(stats.blocks > 0 && stats.block_size > 0);
    assert!(SystemProbe.writable(dir.path()));
}

#[test]
fn inaccessible_retained_paths_do_not_suppress_independent_observations_or_clear_their_last_warning(
) {
    struct Faults {
        inner: Probe,
        errors: BTreeMap<PathBuf, i32>,
    }
    impl FsProbe for Faults {
        fn existing_ancestor(&self, p: &Path) -> io::Result<PathBuf> {
            if let Some(errno) = self.errors.get(p) {
                return Err(io::Error::from_raw_os_error(*errno));
            }
            self.inner.existing_ancestor(p)
        }
        fn authority_root(&self, p: &Path) -> io::Result<Option<PathBuf>> {
            if let Some(errno) = self.errors.get(p) {
                return Err(io::Error::from_raw_os_error(*errno));
            }
            self.inner.authority_root(p)
        }
        fn stats(&self, p: &Path) -> io::Result<FsStats> {
            self.inner.stats(p)
        }
        fn writable(&self, p: &Path) -> bool {
            self.inner.writable(p)
        }
    }
    let mounts = [
        mount("root", "/", true),
        mount("tmp", "/tmp", true),
        mount("app", "/app", true),
        mount("denied", "/denied", true),
        mount("loop", "/loop", true),
    ];
    let s = scope(&["/", "/tmp", "/denied/retained"], &["/app", "/loop"]);
    let mut guard = DiskGuard::default();
    let first = guard
        .sample(
            &s,
            &mounts,
            &probe(&[
                ("/", stats(100 * GIB, 15 * GIB)),
                ("/tmp", stats(100 * GIB, 90 * GIB)),
                ("/app", stats(100 * GIB, 15 * GIB)),
                ("/denied", stats(100 * GIB, 15 * GIB)),
                ("/loop", stats(100 * GIB, 15 * GIB)),
            ]),
        )
        .unwrap();
    let faults = Faults {
        inner: probe(&[
            ("/", stats(100 * GIB, 90 * GIB)),
            ("/tmp", stats(100 * GIB, 15 * GIB)),
            ("/app", stats(100 * GIB, 90 * GIB)),
        ]),
        errors: BTreeMap::from([
            ("/denied/retained".into(), libc::EACCES),
            ("/loop".into(), libc::ELOOP),
        ]),
    };
    let next = guard
        .sample(&s, &mounts, &faults)
        .expect("one inaccessible retained path must not suppress the other samples");
    let by_device: BTreeMap<_, _> = next
        .filesystems
        .iter()
        .map(|f| (f.device.as_str(), f))
        .collect();
    assert_eq!(by_device["root"].level, DiskLevel::Healthy);
    assert_eq!(by_device["tmp"].level, DiskLevel::Warning);
    assert_eq!(by_device["app"].level, DiskLevel::Healthy);
    for device in ["denied", "loop"] {
        assert_eq!(by_device[device].level, DiskLevel::Warning);
        assert_eq!(
            by_device[device].episode,
            first
                .filesystems
                .iter()
                .find(|f| f.device == device)
                .unwrap()
                .episode
        );
    }
    assert_eq!(next.warnings().len(), 3);
}
