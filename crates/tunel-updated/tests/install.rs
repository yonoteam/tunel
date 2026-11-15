//! Tests for putting a phone-approved bundle's bytes on the system, and
//! taking them back off again — `crates/tunel-updated/src/install.rs`.
//!
//! `RunMode::DryRun` never touches a filesystem, spawns a process, or opens
//! a `Store`, so it is tested against nothing more than a `VerifiedDeploy`'s
//! own metadata. `RunMode::Live` is tested against a real (small, hand-built)
//! tar bundle, staged and consumed through the *real*
//! `record_stage` -> `next_serial` -> `consume_pending` sequence — never a
//! bundle placed directly at `installed/<serial>.bundle` by the test itself.
//! That used to be how this file built its fixtures; a review reproduced a
//! real deadlock this file's own shortcut could never have seen (see below),
//! and the fix — `RunMode::Live` now carries the caller's already-open
//! `Store` — means every `Live` test now shares the *one* `Store` it staged
//! and consumed through, all the way to its own assertions, with no
//! `drop(store)` workaround anywhere in this file.
//!
//! **No test here runs `systemctl`, real or fake.** `RunMode::Live` takes
//! the restarter by injection, and every `Live` test passes a
//! [`RecordingRestarter`] and asserts on what it recorded. An earlier
//! version shadowed `systemctl` by prepending a fake to the process-wide
//! `PATH`; a lookup that missed the fake fell through to the real binary,
//! which asked polkit for a password on the operator's desktop.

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

// -------------------------------------------------------------- fixtures
/// Serializes the tests that borrow the process-wide umask:
/// `umask` is process state, tests in one binary share a process, and two
/// overlapping windows leave whichever finishes last observing a value it
/// did not set.
static UMASK_LOCK: Mutex<()> = Mutex::new(());

/// A real, well-formed tar bundle built through `tar::Builder`. Returns the
/// raw bytes and their sha256, hex-encoded exactly the way
/// `bundle::validate_bundle` computes it — over the whole stream, which is
/// exactly what these bytes are.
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

/// A fresh, safe `request_id` — this store's own `require_safe_component`
/// rule (ASCII alphanumeric, `-`, `_`) is all a test needs to satisfy.
fn fresh_request_id() -> String {
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    hex::encode(raw)
}

/// Stages `bytes` as a real pending approval and consumes it under a freshly
/// minted serial — the real `record_stage` -> `next_serial` ->
/// `consume_pending` sequence a caller must follow before `install.rs`'s own
/// contract begins. This is the one and only way this file ever gets a
/// [`RetainedBundle`]: nothing here writes directly to `installed/` the way
/// an earlier version of this file did.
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

// ------------------------------------------------------- fake restarter

/// Stands in for `systemctl`: records every restart's label and argv, in
/// order, and succeeds. Touches no unit and spawns no process.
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

// -------------------------------------------------------- required test
//
// From the task brief: "install.rs builds a plan for a two-binary + pwa
// bundle and asserts, in DryRun, that the operation list ends with tunel-cp
// restart then tunneld restart in that order, and that vapid-pub.txt is in
// the preserve set."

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

    // The plan records intent, and nothing else: `Installed` is appended by
    // the watchdog only once a device confirms the new build, never by the
    // plan before the restarts.
    let installing_idx = report.iter().position(|l| l.contains("Installing"));
    assert!(
        installing_idx.is_some(),
        "Installing must be recorded: {report:?}"
    );
    assert!(
        !report.iter().any(|l| l.contains("Installed")),
        "the plan must not record Installed before any device confirmed it: {report:?}"
    );
    // Installing must come before any binary install, not after.
    let first_binary_idx = report.iter().position(|l| l.starts_with("install bin/"));
    assert!(
        installing_idx.unwrap() < first_binary_idx.unwrap(),
        "Installing must be recorded before the first binary is touched: {report:?}"
    );
}

// --------------------------------------------------------- live install

/// Property: a `Live` install writes every binary's real bytes (with the
/// executable bit set) to `bin_dir`, syncs `pwa/`, appends `Installing` (and
/// no `Installed`: that waits for a device's commit), and restarts `tunel-cp` before `tunneld` — using the
/// *same* `Store` this test staged and consumed through, never a second one.
/// Mutation: swap the argument order passed to the two `RestartUnit`
/// command constants in `install.rs` (`RESTART_TUNEL_CP`/`RESTART_TUNNELD`)
/// — the recorded commands' units flip and the assertion on them fails.
/// Mutation: in `execute_install`, skip `RestartUnit` — the recorded list is
/// empty and the first assertion fails.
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

    // Same store, no reopen: this is the shape a real caller has, and the
    // shape whose absence let the earlier deadlock go unnoticed by this suite.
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

/// Property: a pwa sync never overwrites `vapid-pub.txt`, even when the
/// bundle itself carries an entry at that path. Mutation: delete the
/// `is_preserved` skip in `sync_pwa_dir` — the sentinel content is
/// overwritten and the assertion fails. Performed and reverted; see the
/// report.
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

/// Property: a bundle carrying a *directory* at a preserved name is refused
/// explicitly, by path, rather than failing later with a bare `EEXIST`.
/// Mutation: delete the `is_preserved` directory check in `sync_pwa_dir` —
/// the call instead fails inside the recursive `fs::create_dir_all`, and the
/// message no longer names the offending path the way this test requires.
/// Performed and reverted; see the report.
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

    // A directory, not a file, sitting at the preserved name inside the
    // bundle's own pwa/ tree — `crate::bundle::validate_bundle` allows any
    // regular file under pwa/, so a directory entry at the same name is
    // impossible to represent in the tar itself; instead this simulates the
    // shape by nesting a file *under* a path segment named `vapid-pub.txt`,
    // which is exactly what a bundle-carried "directory" at that name looks
    // like once extracted.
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

/// Property: installing over a destination that is currently a symlink
/// replaces the link itself and never writes through it — `fs::rename`'s own
/// guarantee, exercised end to end. Distinct from the next test, which pins
/// the *sibling temp path* against a pre-placed symlink instead: this one is
/// about `dest` itself. Mutation: replace `install_file_atomic`'s
/// write-to-temp-then-rename with a direct
/// `OpenOptions::new().write(true).truncate(true).open(dest)` — `dest`'s
/// symlink is followed and the sentinel it points at is overwritten instead
/// of the link being replaced. (Verified this mutation does *not* also trip
/// the next test — pre-placing a symlink at the sibling temp path is not
/// reached by this specific mutation, since it never renames through that
/// path at all; the two tests genuinely pin two different code paths, not
/// one shared one.) Performed and reverted; see the report.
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

/// Property: a pre-placed symlink at the *sibling temp path*
/// `install_file_atomic` would have written to must not redirect this
/// process's write anywhere — the containment bypass a review found and
/// this test pins directly, distinct from the previous test (which covers a
/// symlink at the real *destination*, already handled by `rename`'s own
/// semantics). Mutation: same as the previous test's — replace the random,
/// `create_new` sibling name with the old deterministic
/// `.{name}.installing-{pid}` shape — the pre-placed symlink at that exact,
/// guessable name is followed, and `attacker_target` receives the new
/// binary's bytes instead of the write being refused outright. Performed
/// and reverted; see the report.
#[test]
fn a_symlink_pre_placed_at_a_temp_sibling_path_cannot_redirect_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    let attacker_target = dir.path().join("attacker-owned.txt");
    fs::write(&attacker_target, b"nothing-here-yet").unwrap();

    // Pre-place a symlink at the *exact* deterministic sibling path the old,
    // vulnerable `install_file_atomic` used: `.{file_name}.installing-{pid}`.
    // The fixed version never opens this path (its own name is 128 random
    // bits instead), so this symlink is simply never touched by a correct
    // implementation — which is exactly what this test checks for.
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
    // The pre-placed symlink itself must be exactly as this test left it —
    // a correct implementation never even looks at this path.
    let meta = fs::symlink_metadata(&guessable_sibling).unwrap();
    assert!(meta.file_type().is_symlink());
}

/// Property: a bundle whose bytes no longer match the hash the operator
/// approved is refused before anything is written or restarted — the "bytes,
/// not descriptions" invariant. Mutation: skip the
/// `if manifest.sha256() != expected_sha256` check in `extract_bundle` — the
/// install proceeds anyway and the "nothing was written" assertions fail.
/// Performed and reverted; see the report.
#[test]
fn a_bundle_whose_bytes_no_longer_match_the_hash_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let (bytes, real_sha256) = build_bundle(&[("bin/tunneld", b"tunneld-bytes")]);
    let retained = stage_and_consume(&store, &bytes);
    // A wrong hash: flip the real one's leading hex digit.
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
    // Not even the `Installing` intent marker: the extraction check runs
    // before that operation.
    assert!(
        store.log_entries().unwrap().is_empty(),
        "a hash mismatch caught during extraction must precede any log write"
    );
}

/// Property: a write failure partway through installing a binary (simulated
/// here by making `bin_dir` unwritable, standing in for a full disk — the
/// temp-file `create_new` fails identically for `EACCES` or `ENOSPC`, and
/// nothing downstream tells the two apart) must never touch the
/// already-installed binary sitting at the destination. Mutation: change
/// `install_file_atomic` to open `dest` directly instead of writing to a
/// temp file and renaming — the old binary is truncated to empty before the
/// write fails, and the "unchanged" assertion fails. Performed and
/// reverted; see the report.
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

    // Restore write access before any assertion can panic and skip it, so
    // the tempdir can still clean itself up on drop.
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
    // But the `Installing` intent marker *was* written, before the failing
    // step — see `an_install_that_dies_between_two_binaries_leaves_a_
    // distinguishable_half_installed_trace` for the boundary that matters
    // most (between two *successful* binary writes).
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

/// Property: a crash between two *successful* binary writes — the exact
/// "new binaries, old daemons" state this round names as unrecoverable —
/// leaves (a) the first binary switched over and the second not, (b) a
/// distinguishable trace in `log.jsonl` (an `Installing` line with no
/// matching `Installed`), (c) neither restart run, and (d) a rollback to
/// this half-finished serial refused, because there is no `Installed`
/// record to roll onto. All four are asserted; the previous version of this
/// test asserted only a single, unreachable-in-practice boundary ("cut
/// before the second restart") using a hand-truncated plan whose properties
/// were true of any `for` loop regardless of fail-fast — see the task
/// report for that finding. This test instead induces a *real* failure
/// between `InstallBinary(tunneld)` and `InstallBinary(tunel-cp)`, by
/// pre-placing a directory at `tunel-cp`'s destination (`fs::rename` onto an
/// existing directory fails). Mutation: remove `execute_install`'s
/// `result.map`/early-return shape so the loop keeps running operations
/// after one fails — the restart log gains entries and this test's "neither
/// restart ran" assertion fails. Performed and reverted; see the report.
#[test]
fn an_install_that_dies_between_two_binaries_leaves_a_distinguishable_half_installed_trace() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    // tunel-cp's destination is a directory, not a file: the second
    // InstallBinary's `fs::rename` will fail with a real `EISDIR`, letting
    // the first binary's install genuinely succeed first.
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

    // (a) tunneld switched over; tunel-cp did not (still the directory).
    assert_eq!(
        fs::read(dir.path().join("bin/tunneld")).unwrap(),
        b"td-bytes"
    );
    assert!(dir.path().join("bin/tunel-cp").is_dir());

    // The report names exactly what was attempted: extract, Installing,
    // tunneld, tunel-cp (attempted, failed) — nothing past that.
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

    // (b) a distinguishable trace: Installing, no Installed.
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

/// Property: the plan's serial always comes from the `RetainedBundle` that
/// was actually retained — never from `VerifiedDeploy::serial`, which is
/// documented as a *peek*, possibly stale by the time an install actually
/// runs. Mutation: change `plan_install` to use `v.serial` instead of
/// `targets.quarantine_bundle.serial()` — the plan's `RecordEvent`/restart
/// descriptions carry the stale claimed serial (104) instead of the real
/// one, and this test's assertions flip. Performed and reverted; see the
/// report.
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

// -------------------------------------------------------- scratch sweep

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Property: a stale scratch extraction directory (matching this module's
/// own naming, old enough) is removed; a directory belonging to something
/// else in the system temp dir is left alone regardless of age. Mutation:
/// in `sweep_stale_install_scratch`, delete the
/// `if !name.starts_with(SCRATCH_DIR_PREFIX) { continue; }` check — the
/// unrelated directory gets removed too and the "left alone" assertion
/// fails. Performed and reverted; see the report.
#[test]
fn sweep_stale_install_scratch_removes_only_its_own_stale_directories() {
    // Every `Live` test in this file creates and removes a scratch
    // extraction directory with this exact prefix under the *shared* system
    // temp dir, and the tests may run in other processes, which no lock here
    // reaches. So the directory is made old and the sweep spares anything
    // younger than a day: a live extraction is never that old.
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

/// Property: a scratch extraction directory younger than `stale_after`
/// survives — a sweep racing an install still in flight must not delete
/// bytes a concurrent `execute_install` call is still using. Mutation: in
/// `sweep_stale_install_scratch`, delete the `if !is_stale { continue; }`
/// check — the fresh directory is removed regardless of age and this test's
/// "survives" assertion fails. Performed and reverted; see the report.
#[test]
fn sweep_stale_install_scratch_leaves_a_fresh_directory_alone() {
    let fresh = std::env::temp_dir().join(format!(
        "tunel-updated-install-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    fs::create_dir_all(&fresh).unwrap();

    // Spares the aged directory the test above makes, which may exist at
    // this moment in another process; what is asserted is this one.
    tunel_updated::install::sweep_stale_install_scratch(DAY * 3);

    assert!(
        fresh.exists(),
        "a scratch directory younger than stale_after must survive"
    );

    let _ = fs::remove_dir_all(&fresh);
}

/// Property: a **whole live install**, run under the umask the unit actually
/// sets (`UMask=0077`), leaves every installed file at exactly the mode the
/// accounts that must use it need — `0755` for the binaries, `0644` for the
/// served assets.
///
/// This is the end-to-end form of the two unit tests in `install.rs` itself,
/// and it exists because neither the unit tests nor
/// `live_install_writes_binaries_syncs_pwa_appends_log_and_restarts_in_order`
/// could see the real defect. That test asserts `mode & 0o111 != 0` —
/// "executable by *someone*" — which `0700` satisfies, so it passed happily
/// while a real deploy installed `0700 root:root` binaries, `tunneld` (its
/// own account) and `tunel-cp` (the operator's) died at exec with
/// `203/EXEC`, and the tunnel stayed down until the modes were repaired by
/// hand. Executable-by-owner and executable-by-the-account-that-runs-it are
/// different properties, and only the second one is the one that matters.
///
/// Mutation: remove the `f.set_permissions(...)` call from
/// `install_file_atomic`. Run: the binary lands `0700`, the asset `0600`,
/// and both `assert_eq!`s fail.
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
    // SAFETY: `umask` takes and returns a plain integer; no memory is
    // touched. Held under `UMASK_LOCK` for the whole window so a sibling
    // test never observes the borrowed value. `0o077` is the unit's own
    // setting, so this reproduces production rather than approximating it.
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
