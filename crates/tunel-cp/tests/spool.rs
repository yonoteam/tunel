use tunel_cp::spool::Spool;

/// The spool creates no file when every record was delivered directly.
#[test]
fn a_spool_that_was_never_needed_creates_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    let mut spool = Spool::new(path.clone(), 4096);

    spool.discard();

    assert!(
        !path.exists(),
        "nothing was spooled, so nothing should exist"
    );
}

/// Delete a drained spool explicitly so launchers without private tmp
/// do not leave an empty file after every run.
#[test]
fn a_spool_drained_to_empty_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    let mut spool = Spool::new(path.clone(), 4096);
    spool.push("{\"a\":1}");
    assert!(
        path.exists(),
        "the spool should exist while it holds a record"
    );

    spool.keep("").unwrap();
    spool.discard();

    assert!(!path.exists(), "an empty spool should not outlive the shim");
}

/// The spool retains undelivered records so delivery failures remain
/// inspectable.
#[test]
fn a_spool_still_holding_records_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    let mut spool = Spool::new(path.clone(), 4096);
    spool.push("{\"a\":1}");

    spool.discard();

    assert!(
        path.exists(),
        "undelivered records must not be quietly deleted"
    );
    let held = std::fs::read_to_string(&path).unwrap();
    assert!(
        held.contains("{\"a\":1}"),
        "and they must still be readable: {held:?}"
    );
}

/// Dropped records increment an in-memory count even when no bytes fit.
/// Preserve that count so the shim can report the loss even without a spool file.
#[test]
fn a_spool_that_lost_records_is_kept_even_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    // Use a cap smaller than one record to force the loss counter.
    let mut spool = Spool::new(path.clone(), 4);
    spool.push("{\"a\":1}");
    spool.push("{\"b\":2}");

    spool.discard();

    assert!(
        spool.holding(),
        "a spool that dropped records is still holding something"
    );
}

/// Close before unlinking so reuse writes to a newly created visible file
/// instead of an unlinked inode.
#[test]
fn a_discarded_spool_can_be_used_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    let mut spool = Spool::new(path.clone(), 4096);
    spool.push("{\"a\":1}");
    spool.keep("").unwrap();
    spool.discard();

    spool.push("{\"b\":2}");

    assert!(path.exists(), "a reused spool must recreate its file");
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("{\"b\":2}"));
}

/// The child launcher has no private tmp. Pass an explicit spool path
/// under its state directory so no-systemd launches do not accumulate files
/// in the host's `/tmp`. Systemd launches use their private tmp instead.
#[test]
fn the_child_launcher_keeps_the_spool_out_of_the_host_tmp() {
    let dir = tempfile::tempdir().unwrap();
    let spec = tunel_cp::launcher::LaunchSpec {
        model_id: "m1".into(),
        unit: "resident-m1.service".into(),
        dir: dir.path().to_path_buf(),
        resident_bin: "/usr/local/bin/tunel-resident".into(),
        harness_bin: "claude".into(),
        harness: proto::harness::Harness::ClaudeCode,
        adapter_socket: dir.path().join("adapter.sock"),
        tunnel_socket: dir.path().join("cp.sock"),
        registry_path: dir.path().join("registry.json"),
        store_dir: dir.path().join("traces"),
        user: "tester".into(),
        home: "/home/tester".into(),
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_policy: None,
        limits: Default::default(),
        sandbox_bin: tunel_cp::sandbox_policy::DEFAULT_SANDBOX_BIN.into(),
    };

    let argv = tunel_cp::launcher::child_argv(&spec);
    let at = argv
        .iter()
        .position(|a| a == "--spool")
        .expect("a spool path must be named");
    let path = std::path::Path::new(&argv[at + 1]);

    assert!(
        path.starts_with(dir.path()),
        "the spool must live under the deployment's own state, not the host tmp: {path:?}"
    );
}
