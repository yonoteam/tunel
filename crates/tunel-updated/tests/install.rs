//! Tests for `crates/tunel-updated/src/install.rs`.
//!
//! `RunMode::DryRun` touches no filesystem, spawns no process and opens no
//! `Store`, so its tests need only a `VerifiedDeploy`'s metadata.
//! `RunMode::Live` is tested against a small tar bundle staged and consumed
//! through the real `record_stage` -> `next_serial` -> `consume_pending`
//! sequence, never one the test writes directly to
//! `installed/<serial>.bundle`. Every `Live` test passes the same open
//! `Store` it staged through to `execute_install` and to its assertions,
//! because that is how a real caller holds it. A deadlock between the
//! caller's `Store` and a second one opened inside the install went
//! undetected while the fixtures bypassed the store and reopened it.
//!
//! **No test here runs `systemctl`, real or fake.** `RunMode::Live` takes
//! the restarter by injection, and every `Live` test passes a
//! [`RecordingRestarter`] and asserts on what it recorded. Shadowing
//! `systemctl` with a fake on the process-wide `PATH` is unsafe: a lookup
//! that misses the fake runs the real binary, which asked polkit for a
//! password on the operator's desktop.

use std::fs;
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};

use proto::update::DeployTarget;
use tunel_updated::bundle::{PREFIX_PWA, PREFIX_TUNEL_CP, PREFIX_TUNEL_RESIDENT, PREFIX_TUNNELD};
use tunel_updated::install::{execute_install, plan_install, InstallTargets, Operator, RunMode};
use tunel_updated::store::{RetainedBundle, StagedMeta, Store};
use tunel_updated::verify::VerifiedDeploy;
use tunel_updated::watchdog::Restarter;

/// Serializes the tests that change the process-wide umask. Tests in one
/// binary share a process, so two overlapping changes leave one test
/// running under a umask it did not set.
static UMASK_LOCK: Mutex<()> = Mutex::new(());

/// Returns a tar bundle's bytes and their hex sha256, computed over the
/// whole stream as `bundle::validate_bundle` computes it.
fn build_bundle(entries: &[(&str, &[u8])]) -> (Vec<u8>, String) {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, *content).unwrap();
    }
    let bytes = builder.into_inner().unwrap();
    let sha256 = hex::encode(Sha256::digest(&bytes));
    (bytes, sha256)
}

/// Hex output satisfies the store's `require_safe_component` rule (ASCII
/// alphanumeric, `-`, `_`).
fn fresh_request_id() -> String {
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    hex::encode(raw)
}

/// Stages `bytes` as a pending approval and consumes it under a new serial,
/// through the `record_stage` -> `next_serial` -> `consume_pending` sequence
/// a caller follows before calling `install.rs`. Every [`RetainedBundle`] in
/// this file comes from here. No test writes to `installed/` directly.
fn stage_and_consume(store: &Store, bytes: &[u8]) -> RetainedBundle {
    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = scratch.path().join("incoming.bundle");
    fs::write(&bundle_path, bytes).unwrap();
    let sha256 = hex::encode(Sha256::digest(bytes));
    store
        .record_stage(
            StagedMeta {
                request_id: fresh_request_id(),
                sha256,
                targets: vec![],
                staged_at: 0,
                expires_at: u64::MAX,
                provenance: "test".to_string(),
                claimed_commit: None,
                claimed_summary: None,
            },
            &bundle_path,
        )
        .unwrap();
    let serial = store.next_serial().unwrap();
    let (_meta, retained) = store.consume_pending(serial).unwrap();
    retained
}

fn verified(serial: u64, bundle_sha256: &str, targets: Vec<DeployTarget>) -> VerifiedDeploy {
    VerifiedDeploy {
        request_id: fresh_request_id(),
        bundle_sha256: bundle_sha256.to_string(),
        serial,
        targets,
    }
}

fn target(name: &str, bytes: &[u8]) -> DeployTarget {
    DeployTarget {
        name: name.to_string(),
        bytes: bytes.len() as u64,
    }
}

/// Replaces `systemctl`: records every restart's label and argv in order and
/// returns success. It touches no unit and spawns no process.
#[derive(Default)]
struct RecordingRestarter {
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl RecordingRestarter {
    fn labels(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(label, _)| label.clone())
            .collect()
    }
    fn commands(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, command)| command.clone())
            .collect()
    }
}

impl Restarter for RecordingRestarter {
    fn restart(&self, label: &str, command: &[String], _limit: Duration) -> anyhow::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push((label.to_string(), command.to_vec()));
        Ok(())
    }
    fn manager_answers(&self) -> bool {
        true
    }
}

fn alice() -> Operator {
    Operator::parse("alice").unwrap()
}

#[test]
fn dry_run_ends_with_tunel_cp_then_tunneld_restart_and_preserves_vapid_pub() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, sha256) = build_bundle(&[
        ("bin/tunneld", b"tunneld-bytes"),
        ("bin/tunel-cp", b"tunel-cp-bytes"),
        ("pwa/app.js", b"console.log('hi')"),
    ]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(
        retained.serial(),
        &sha256,
        vec![
            target(PREFIX_TUNNELD, b"tunneld-bytes"),
            target(PREFIX_TUNEL_CP, b"tunel-cp-bytes"),
            target(PREFIX_PWA, b""),
        ],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );

    let plan = plan_install(&v, &targets);
    let outcome = execute_install(&plan, RunMode::DryRun).unwrap();

    assert!(!outcome.performed, "DryRun must not perform anything");
    assert!(
        !dir.path().join("bin").exists(),
        "DryRun must not create the bin dir"
    );

    let report = outcome.report;
    assert!(report.len() >= 2, "report: {report:?}");
    let last = &report[report.len() - 1];
    let second_last = &report[report.len() - 2];
    assert!(
        second_last.contains("tunel-cp") && second_last.contains("restart"),
        "second-to-last operation must restart tunel-cp: {report:?}"
    );
    assert!(
        last.contains("tunneld") && last.contains("restart"),
        "last operation must restart tunneld: {report:?}"
    );

    let sync_line = report
        .iter()
        .find(|l| l.contains("sync pwa/"))
        .unwrap_or_else(|| panic!("no pwa sync operation in {report:?}"));
    assert!(
        sync_line.contains("vapid-pub.txt"),
        "vapid-pub.txt must be in the preserve set: {sync_line}"
    );

    // The plan appends only `Installing`. The watchdog appends `Installed`
    // after a device confirms the new build.
    let installing_idx = report.iter().position(|l| l.contains("Installing"));
    assert!(
        installing_idx.is_some(),
        "Installing must be recorded: {report:?}"
    );
    assert!(
        !report.iter().any(|l| l.contains("Installed")),
        "the plan must not record Installed before any device confirmed it: {report:?}"
    );
    let first_binary_idx = report.iter().position(|l| l.starts_with("install bin/"));
    assert!(
        installing_idx.unwrap() < first_binary_idx.unwrap(),
        "Installing must be recorded before the first binary is touched: {report:?}"
    );
}

/// A `Live` install writes every binary's bytes with the executable bit to
/// `bin_dir`, syncs `pwa/`, appends `Installing` and no `Installed` (that
/// waits for a device's commit), and restarts `tunel-cp` before `tunneld`,
/// all through the one `Store` the test staged with.
///
/// Mutation: in `plan_install`, swap the commands of the two `RestartUnit`
/// operations (`restart_tunel_cp` and `RESTART_TUNNELD`). The recorded units
/// are reversed and the assertion on them fails. Mutation: make
/// `execute_install` skip `RestartUnit`. The recorded list is empty and the
/// label assertion fails.
#[test]
fn live_install_writes_binaries_syncs_pwa_appends_log_and_restarts_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, sha256) = build_bundle(&[
        ("bin/tunneld", b"tunneld-v2"),
        ("bin/tunel-cp", b"tunel-cp-v2"),
        ("bin/tunel-resident", b"tunel-resident-v2"),
        ("pwa/app.js", b"console.log('v2')"),
    ]);
    let retained = stage_and_consume(&store, &bytes);
    let serial = retained.serial();
    let v = verified(
        serial,
        &sha256,
        vec![
            target(PREFIX_TUNNELD, b"tunneld-v2"),
            target(PREFIX_TUNEL_CP, b"tunel-cp-v2"),
            target(PREFIX_TUNEL_RESIDENT, b"tunel-resident-v2"),
            target(PREFIX_PWA, b""),
        ],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    let outcome = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap();

    assert!(outcome.performed);
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"tunneld-v2"
    );
    assert_eq!(
        fs::read(dir.path().join("bin/tunel-cp")).unwrap(),
        b"tunel-cp-v2"
    );
    assert_eq!(
        fs::read(dir.path().join("bin/tunel-resident")).unwrap(),
        b"tunel-resident-v2"
    );
    assert_eq!(
        fs::read(dir.path().join("pwa/app.js")).unwrap(),
        b"console.log('v2')"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.path().join("bin/tunneld"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "installed binary must be executable");
    }

    // The store is read without reopening it, as a real caller holds it.
    // Reopening it here hid a deadlock between two open stores.
    let entries = store.log_entries().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e.event == tunel_updated::store::LogEvent::Installing
                && e.serial == Some(serial)),
        "log.jsonl must record intent before writing: {entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.event == tunel_updated::store::LogEvent::Installed),
        "Installed is recorded only after a device confirms, never by the plan: {entries:?}"
    );

    assert_eq!(
        restarter.labels(),
        ["tunel-cp", "tunneld"],
        "exactly two restarts, tunel-cp first"
    );
    let commands = restarter.commands();
    let units: Vec<&str> = commands
        .iter()
        .map(|c| c.last().map(String::as_str).unwrap_or(""))
        .collect();
    assert_eq!(
        units,
        ["tunel-cp", "tunneld"],
        "each restart runs its own unit's command: {commands:?}"
    );
    assert_eq!(
        commands[0],
        [
            "systemctl",
            "--no-ask-password",
            "--user",
            "-M",
            "alice@",
            "restart",
            "tunel-cp"
        ],
        "the tunel-cp restart reaches the configured operator's manager"
    );
    assert!(
        commands
            .iter()
            .all(|c| c.iter().any(|a| a == "--no-ask-password")),
        "no restart may ever ask for a password: {commands:?}"
    );
}

/// A pwa sync never overwrites `vapid-pub.txt`, even when the bundle carries
/// an entry at that path. Mutation: delete the `is_preserved` skip in
/// `sync_pwa_dir`. The sentinel content is overwritten and the assertion
/// fails.
/// Performed and reverted.
#[test]
fn vapid_pub_is_never_overwritten_by_a_pwa_sync() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("pwa")).unwrap();
    fs::write(
        dir.path().join("pwa/vapid-pub.txt"),
        b"real-server-vapid-key",
    )
    .unwrap();

    let (bytes, sha256) = build_bundle(&[
        ("bin/tunneld", b"tunneld-v3"),
        ("pwa/app.js", b"new app"),
        ("pwa/vapid-pub.txt", b"bundle-supplied-junk"),
    ]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(
        retained.serial(),
        &sha256,
        vec![
            target(PREFIX_TUNNELD, b"tunneld-v3"),
            target(PREFIX_PWA, b""),
        ],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap();

    assert_eq!(
        fs::read(dir.path().join("pwa/vapid-pub.txt")).unwrap(),
        b"real-server-vapid-key",
        "vapid-pub.txt must never be overwritten by a sync"
    );
    assert_eq!(fs::read(dir.path().join("pwa/app.js")).unwrap(), b"new app");
}

/// A bundle carrying a directory at a preserved name is refused with an
/// error naming the path, not a bare `EEXIST` from a later step. Mutation:
/// delete the `is_preserved` directory check in `sync_pwa_dir`. The call
/// then fails inside the recursive `fs::create_dir_all`, and the message no
/// longer names the path.
/// Performed and reverted.
#[test]
fn a_directory_at_a_preserved_name_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("pwa")).unwrap();
    fs::write(
        dir.path().join("pwa/vapid-pub.txt"),
        b"real-server-vapid-key",
    )
    .unwrap();

    // `crate::bundle::validate_bundle` refuses directory entries, so the
    // bundle cannot carry a directory at the preserved name directly. A file
    // nested under a path segment named `vapid-pub.txt` extracts to a
    // directory at that name.
    let (bytes, sha256) = build_bundle(&[("pwa/vapid-pub.txt/nested.txt", b"junk")]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(retained.serial(), &sha256, vec![target(PREFIX_PWA, b"")]);
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    let err = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap_err();

    let message = err.to_string();
    assert!(
        message.contains("vapid-pub.txt") && message.contains("directory"),
        "the refusal must name the path and say it is a directory: {message}"
    );
    assert_eq!(
        fs::read(dir.path().join("pwa/vapid-pub.txt")).unwrap(),
        b"real-server-vapid-key",
        "the real file must survive the refused sync untouched"
    );
}

/// Installing over a destination that is a symlink replaces the link and
/// never writes through it, which `fs::rename` guarantees. The next test
/// covers a symlink at the sibling temp path instead of at `dest`.
///
/// Mutation: replace `install_file_atomic`'s write-to-temp-then-rename with
/// `OpenOptions::new().write(true).truncate(true).open(dest)`. The write
/// follows `dest`'s symlink and overwrites the sentinel. Verified that this
/// mutation did not also fail the next test, because it never opens the
/// sibling temp path, so the two tests cover different code paths.
/// Performed and reverted.
#[test]
fn installing_over_a_symlinked_target_replaces_the_link_not_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let sentinel = dir.path().join("do-not-touch.txt");
    fs::write(&sentinel, b"untouched").unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&sentinel, dir.path().join("bin/tunneld")).unwrap();

    let (bytes, sha256) = build_bundle(&[("bin/tunneld", b"new-binary-bytes")]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(
        retained.serial(),
        &sha256,
        vec![target(PREFIX_TUNNELD, b"new-binary-bytes")],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap();

    assert_eq!(
        fs::read(&sentinel).unwrap(),
        b"untouched",
        "the symlink's old target must never be written through"
    );
    let meta = fs::symlink_metadata(dir.path().join("bin/tunneld")).unwrap();
    assert!(
        !meta.file_type().is_symlink(),
        "the destination must now be a real file, not still a symlink"
    );
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"new-binary-bytes"
    );
}

/// A symlink placed in advance at a predictable sibling temp path of
/// `install_file_atomic` cannot redirect the write. The previous test covers
/// a symlink at the destination itself, which `rename` already replaces.
///
/// Mutation: replace the random `create_new` sibling name with the
/// predictable `.{name}.installing-{pid}`. The write follows the symlink at
/// that name and `attacker_target` receives the new binary's bytes instead
/// of the write being refused outright.
/// Performed and reverted.
#[test]
fn a_symlink_pre_placed_at_a_temp_sibling_path_cannot_redirect_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    let attacker_target = dir.path().join("attacker-owned.txt");
    fs::write(&attacker_target, b"nothing-here-yet").unwrap();

    // The symlink sits at the predictable name `.{file_name}.installing-{pid}`.
    // `install_file_atomic` names its sibling with 128 random bits, so it
    // never opens this path.
    let guessable_sibling = dir
        .path()
        .join("bin")
        .join(format!(".tunneld.installing-{}", std::process::id()));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&attacker_target, &guessable_sibling).unwrap();

    let (bytes, sha256) = build_bundle(&[("bin/tunneld", b"new-binary-bytes")]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(
        retained.serial(),
        &sha256,
        vec![target(PREFIX_TUNNELD, b"new-binary-bytes")],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap();

    assert_eq!(
        fs::read(&attacker_target).unwrap(),
        b"nothing-here-yet",
        "the pre-placed symlink's target must never receive the new binary's bytes"
    );
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"new-binary-bytes",
        "the real destination must still receive the new bytes, through some other temp path"
    );
    // The symlink is still in place: the install neither removed nor replaced it.
    let meta = fs::symlink_metadata(&guessable_sibling).unwrap();
    assert!(meta.file_type().is_symlink());
}

/// A bundle whose bytes do not match the hash the operator approved is
/// refused before anything is written or restarted: the approval covers the
/// bytes, not a description of them. Mutation: skip the
/// `if manifest.sha256() != expected_sha256` check in `extract_bundle`. The
/// install proceeds and the "nothing was written" assertions fail.
/// Performed and reverted.
#[test]
fn a_bundle_whose_bytes_no_longer_match_the_hash_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, real_sha256) = build_bundle(&[("bin/tunneld", b"tunneld-bytes")]);
    let retained = stage_and_consume(&store, &bytes);
    let mut wrong = real_sha256.clone();
    wrong.replace_range(0..1, if wrong.starts_with('0') { "1" } else { "0" });
    let v = verified(
        retained.serial(),
        &wrong,
        vec![target(PREFIX_TUNNELD, b"tunneld-bytes")],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    let result = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    );

    let failure = result.expect_err("a hash mismatch must refuse the install");
    assert!(
        failure.to_string().contains("hashes to"),
        "the refusal should say why: {failure}"
    );
    assert!(
        !dir.path().join("bin").exists(),
        "no binary may be written when the hash does not match"
    );
    assert!(
        restarter.labels().is_empty(),
        "nothing may be restarted when the hash does not match"
    );
    // The extraction check runs before the `Installing` record is appended.
    assert!(
        store.log_entries().unwrap().is_empty(),
        "a hash mismatch caught during extraction must precede any log write"
    );
}

/// A write failure while installing a binary leaves the binary already at
/// the destination unchanged. An unwritable `bin_dir` stands in for a full
/// disk: the temp file's `create_new` fails for `EACCES` as for `ENOSPC`,
/// and nothing after it distinguishes the two. Mutation: make
/// `install_file_atomic` open `dest` directly instead of writing a temp file
/// and renaming it. The old binary is truncated to empty before the write
/// fails, and the "unchanged" assertion fails.
/// Performed and reverted.
#[test]
fn a_write_failure_mid_install_leaves_the_previous_binary_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    fs::write(dir.path().join("bin/tunneld"), b"old-good-binary").unwrap();

    let (bytes, sha256) = build_bundle(&[("bin/tunneld", b"new-binary-that-never-lands")]);
    let retained = stage_and_consume(&store, &bytes);
    let v = verified(
        retained.serial(),
        &sha256,
        vec![target(PREFIX_TUNNELD, b"new-binary-that-never-lands")],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path().join("bin"), fs::Permissions::from_mode(0o555)).unwrap();
    }

    let plan = plan_install(&v, &targets);
    let result = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    );

    // Write access is restored before any assertion can panic, so the
    // tempdir can remove itself on drop.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path().join("bin"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    assert!(result.is_err(), "a write failure must fail the install");
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"old-good-binary",
        "the previous binary must be left exactly as it was"
    );
    assert!(
        restarter.labels().is_empty(),
        "nothing may be restarted after a failed binary install"
    );
    // The `Installing` record is appended before the failing step. The test
    // `an_install_that_dies_between_two_binaries_leaves_a_distinguishable_half_installed_trace`
    // covers a failure after one binary was written successfully.
    let entries = store.log_entries().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e.event == tunel_updated::store::LogEvent::Installing),
        "intent must still be recorded even though the install went on to fail: {entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.event == tunel_updated::store::LogEvent::Installed),
        "a failed install must never be recorded as Installed: {entries:?}"
    );
}

/// A failure after one binary was written and before the next leaves new
/// binaries on disk under old daemons. The test asserts that (a) the first
/// binary is replaced and the second is not, (b) `log.jsonl` has an
/// `Installing` line with no matching `Installed`, and (c) neither restart
/// ran.
///
/// The failure is real, not a truncated plan: a directory at `tunel-cp`'s
/// destination makes the second `InstallBinary`'s `fs::rename` fail after
/// `InstallBinary(tunneld)` succeeded. A hand-truncated plan would pass
/// whether or not `execute_install` stops at the first failure. Mutation:
/// make the operation loop in `execute_install` continue after a failed
/// operation by removing `execute_install`'s `result.map`/early-return shape.
/// The restarter records restarts and the "neither restart" assertion fails.
/// Performed and reverted.
#[test]
fn an_install_that_dies_between_two_binaries_leaves_a_distinguishable_half_installed_trace() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    // The second `InstallBinary`'s `fs::rename` onto this directory fails
    // with `EISDIR` after the first binary is installed.
    fs::create_dir_all(dir.path().join("bin/tunel-cp")).unwrap();

    let (bytes, sha256) =
        build_bundle(&[("bin/tunneld", b"td-bytes"), ("bin/tunel-cp", b"cp-bytes")]);
    let retained = stage_and_consume(&store, &bytes);
    let serial = retained.serial();
    let v = verified(
        serial,
        &sha256,
        vec![
            target(PREFIX_TUNNELD, b"td-bytes"),
            target(PREFIX_TUNEL_CP, b"cp-bytes"),
        ],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    let failure = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    )
    .unwrap_err();

    // (a) tunneld is replaced and tunel-cp is not.
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"td-bytes"
    );
    assert!(dir.path().join("bin/tunel-cp").is_dir());

    // The report lists the operations attempted, up to and including the
    // failed `tunel-cp` install, and none after it.
    assert!(failure.report.iter().any(|l| l.contains("Installing")));
    assert!(failure
        .report
        .iter()
        .any(|l| l.contains("install bin/tunneld")));
    assert!(failure
        .report
        .iter()
        .any(|l| l.contains("install bin/tunel-cp")));
    assert!(
        !failure.report.iter().any(|l| l.contains("sync pwa")),
        "pwa sync was never reached: {:?}",
        failure.report
    );
    assert!(
        !failure.report.iter().any(|l| l.contains("Installed")),
        "the completion record was never reached: {:?}",
        failure.report
    );

    // (b) Installing is logged without a matching Installed.
    let entries = store.log_entries().unwrap();
    assert!(entries.iter().any(|e| {
        e.event == tunel_updated::store::LogEvent::Installing && e.serial == Some(serial)
    }));
    assert!(!entries.iter().any(|e| {
        e.event == tunel_updated::store::LogEvent::Installed && e.serial == Some(serial)
    }));

    // (c) neither restart ran.
    assert!(
        restarter.labels().is_empty(),
        "neither restart may run after a mid-install failure"
    );
}

/// The plan's serial comes from the `RetainedBundle`, never from
/// `VerifiedDeploy::serial`, which is read before the serial is consumed and
/// can be stale when the install runs. Mutation: make `plan_install` use
/// `v.serial` instead of `targets.quarantine_bundle.serial()`. The plan's
/// descriptions carry the stale claimed serial (104) and both assertions fail.
/// Performed and reverted.
#[test]
fn plan_install_uses_the_retained_bundles_serial_not_the_verified_deploys_stale_claim() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, sha256) = build_bundle(&[("bin/tunneld", b"td")]);
    let retained = stage_and_consume(&store, &bytes);
    let real_serial = retained.serial();
    let stale_claimed_serial = real_serial + 100;
    let v = verified(
        stale_claimed_serial,
        &sha256,
        vec![target(PREFIX_TUNNELD, b"td")],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );

    let plan = plan_install(&v, &targets);
    let descriptions: Vec<String> = plan.operations.iter().map(|o| o.describe()).collect();

    assert!(
        descriptions
            .iter()
            .any(|d| d.contains(&format!("serial {real_serial})"))),
        "the plan must record the bundle's real retained serial: {descriptions:?}"
    );
    assert!(
        !descriptions
            .iter()
            .any(|d| d.contains(&format!("serial {stale_claimed_serial})"))),
        "the plan must never use VerifiedDeploy's stale claimed serial: {descriptions:?}"
    );
}

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The sweep removes a stale scratch extraction directory with the module's
/// prefix and leaves any other directory in the system temp dir, whatever
/// its age. Mutation: delete the
/// `if !name.starts_with(SCRATCH_DIR_PREFIX) { continue; }` check in
/// `sweep_stale_install_scratch`. The unrelated directory is removed and the
/// "never be touched" assertion fails.
/// Performed and reverted.
#[test]
fn sweep_stale_install_scratch_removes_only_its_own_stale_directories() {
    // Every `Live` test creates and removes a scratch directory with this
    // prefix in the shared system temp dir, possibly from another process
    // that no lock here reaches. The test therefore ages its own directory
    // to two days and sweeps only directories older than one day, an age no
    // extraction in progress reaches.
    let stale = std::env::temp_dir().join(format!(
        "tunel-updated-install-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    fs::create_dir_all(stale.join("bin")).unwrap();
    fs::write(stale.join("bin/tunneld"), b"leftover").unwrap();
    fs::File::open(&stale)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - DAY * 2)
        .unwrap();

    let unrelated = std::env::temp_dir().join(format!(
        "some-other-daemons-scratch-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    fs::create_dir_all(&unrelated).unwrap();

    let removed = tunel_updated::install::sweep_stale_install_scratch(DAY);

    assert!(
        !stale.exists(),
        "a stale scratch extraction directory must be removed"
    );
    assert!(
        unrelated.exists(),
        "a directory this module did not create must never be touched"
    );
    assert!(removed >= 1, "removed: {removed}");

    let _ = fs::remove_dir_all(&unrelated);
}

/// A scratch extraction directory younger than `stale_after` survives, so a
/// sweep running during an install cannot delete files a concurrent
/// `execute_install` is using. Mutation: delete the
/// `if !is_stale { continue; }` check in `sweep_stale_install_scratch`. The
/// fresh directory is removed and the "must survive" assertion fails.
/// Performed and reverted.
#[test]
fn sweep_stale_install_scratch_leaves_a_fresh_directory_alone() {
    let fresh = std::env::temp_dir().join(format!(
        "tunel-updated-install-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    fs::create_dir_all(&fresh).unwrap();

    // Three days spares the two-day-old directory the previous test creates,
    // possibly at this moment in another process.
    tunel_updated::install::sweep_stale_install_scratch(DAY * 3);

    assert!(
        fresh.exists(),
        "a scratch directory younger than stale_after must survive"
    );

    let _ = fs::remove_dir_all(&fresh);
}

/// A whole live install under the unit's umask (`UMask=0077`) leaves every
/// installed file at the mode the accounts using it need: `0755` for the
/// binaries and `0644` for the served assets.
///
/// This is the end-to-end form of the two mode tests in `install.rs`.
/// `live_install_writes_binaries_syncs_pwa_appends_log_and_restarts_in_order`
/// asserts `mode & 0o111 != 0`, which `0700` satisfies, so it passed while a
/// real deploy installed `0700 root:root` binaries. `tunneld` (its own
/// account) and `tunel-cp` (the operator's) then failed at exec with
/// `203/EXEC`, and the tunnel stayed down until the modes were repaired by
/// hand. The required property is execution by the account that runs the
/// binary, not by its owner.
///
/// Mutation: remove the `f.set_permissions(...)` call from
/// `install_file_atomic`. Run: the binary lands `0700`, the asset `0600`, and
/// both `assert_eq!`s fail.
#[test]
#[cfg(unix)]
fn a_live_install_under_the_units_own_umask_leaves_usable_modes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, sha256) = build_bundle(&[
        ("bin/tunneld", b"tunneld-v3"),
        ("bin/tunel-cp", b"tunel-cp-v3"),
        ("bin/tunel-resident", b"tunel-resident-v3"),
        ("pwa/app.js", b"console.log('v3')"),
    ]);
    let retained = stage_and_consume(&store, &bytes);
    let serial = retained.serial();
    let v = verified(
        serial,
        &sha256,
        vec![
            target(PREFIX_TUNNELD, b"tunneld-v3"),
            target(PREFIX_TUNEL_CP, b"tunel-cp-v3"),
            target(PREFIX_TUNEL_RESIDENT, b"tunel-resident-v3"),
            target(PREFIX_PWA, b""),
        ],
    );
    let targets = InstallTargets::new(
        retained,
        dir.path().join("bin"),
        dir.path().join("pwa"),
        alice(),
    );
    let restarter = RecordingRestarter::default();

    let plan = plan_install(&v, &targets);
    // SAFETY: `umask` takes and returns a plain integer and touches no
    // memory. `UMASK_LOCK` is held for the whole window so no other test in
    // the process runs under this value. `0o077` is the unit's own setting.
    let _umask_guard = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous = unsafe { libc::umask(0o077) };
    let outcome = execute_install(
        &plan,
        RunMode::Live {
            store: &store,
            restarter: &restarter,
        },
    );
    unsafe {
        libc::umask(previous);
    }
    let outcome = outcome.unwrap();
    assert!(outcome.performed);

    for bin in ["tunneld", "tunel-cp", "tunel-resident"] {
        let mode = fs::metadata(dir.path().join("bin").join(bin))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o755,
            "{bin} must be executable by the account that runs it, not only by its owner"
        );
    }

    let asset_mode = fs::metadata(dir.path().join("pwa/app.js"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        asset_mode, 0o644,
        "a served asset must be readable by the account serving it"
    );
}
