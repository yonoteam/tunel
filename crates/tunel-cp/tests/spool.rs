use tunel_cp::spool::Spool;

/// A resident whose control plane never goes away never spools anything, and
/// must leave nothing behind. This is the common case, and the one that made
/// the litter easy to miss: the file only appears when delivery actually
/// failed.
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

/// Once the backlog has been handed over, the file holds nothing and says
/// nothing. Under systemd it would die with the unit's private tmpfs, which is
/// the right lifetime; outside systemd nothing cleans it up, so every run of
/// the demo and every test left one behind permanently.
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

/// A spool that still holds records is evidence: it names what never reached
/// the control plane. Removing it would destroy exactly the thing the file
/// exists to make visible.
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

/// Records dropped for want of room are counted, not stored — so a spool whose
/// file is empty but which lost records is still holding something worth
/// keeping: the count, reported from the file's continued existence.
#[test]
fn a_spool_that_lost_records_is_kept_even_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m1.spool");
    // A ceiling smaller than the record forces the loss path.
    let mut spool = Spool::new(path.clone(), 4);
    spool.push("{\"a\":1}");
    spool.push("{\"b\":2}");

    spool.discard();

    assert!(
        spool.holding(),
        "a spool that dropped records is still holding something"
    );
}

/// Discarding closes the file before unlinking it, so a spool that is used
/// again writes to a file that exists rather than to an unlinked inode nobody
/// can read.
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

/// Under systemd the spool defaults into the unit's own private tmp, which is
/// destroyed with the unit. The child launcher has no such thing, so the same
/// default lands in the host's real `/tmp` and stays there — one file per run,
/// forever, from every `--no-systemd` run and every test that uses one.
///
/// So the child launcher names the spool itself, inside the state directory it
/// was given, where it belongs to the deployment that made it.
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
