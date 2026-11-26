//! Durability assertions reopen the store after dropping the writer. Reading
//! through the original handle could pass with only in-memory state. Drop
//! each handle before opening the same path again: the blocking `flock` would
//! otherwise deadlock the test against itself.
//!
//! Crash-recovery fixtures construct partial on-disk state directly. A test
//! cannot portably interrupt a real syscall at the required point.

use std::fs;
use std::io::Write as _;

use ed25519_dalek::SigningKey;
use proto::update::DeployTarget;
use tunel_updated::store::{
    LogEntry, LogEvent, StagedMeta, Store, WatchdogPhase, WatchdogState, WATCHDOG_FILE,
};

/// Promotion rejects small-order ed25519 points, so promotion tests need a
/// valid key. Tests that only submit candidates can use arbitrary strings
/// because submission does not parse key material.
fn real_signer_key_hex() -> String {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    hex::encode(key.verifying_key().as_bytes())
}

fn staged_meta(request_id: &str) -> StagedMeta {
    StagedMeta {
        request_id: request_id.to_string(),
        sha256: "a".repeat(64),
        targets: vec![DeployTarget {
            name: "bin/tunneld".to_string(),
            bytes: 1234,
        }],
        staged_at: 1_000,
        expires_at: 1_000 + 15 * 60 * 1000,
        provenance: "tunel-resident@example".to_string(),
        claimed_commit: Some("deadbeef".to_string()),
        claimed_summary: Some("a test build".to_string()),
    }
}

fn write_temp_bundle(dir: &std::path::Path, contents: &[u8]) -> std::path::PathBuf {
    let path = dir.join("incoming.bundle");
    let mut f = fs::File::create(&path).unwrap();
    f.write_all(contents).unwrap();
    path
}

#[test]
fn append_log_survives_reopen_and_preserves_order() {
    let dir = tempfile::tempdir().unwrap();

    {
        let store = Store::open(dir.path()).unwrap();
        store
            .append_log(LogEntry {
                ts: 1,
                event: LogEvent::Staged,
                request_id: "req-one".to_string(),
                sha256: "a".repeat(64),
                serial: None,
                sig: None,
                detail: None,
            })
            .unwrap();
        store
            .append_log(LogEntry {
                ts: 2,
                event: LogEvent::Approved,
                request_id: "req-one".to_string(),
                sha256: "a".repeat(64),
                serial: Some(1),
                sig: Some("sig-bytes".to_string()),
                detail: None,
            })
            .unwrap();
    }

    let reopened = Store::open(dir.path()).unwrap();
    let entries = reopened.log_entries().unwrap();
    assert_eq!(entries.len(), 2, "both entries must survive a reopen");
    assert_eq!(entries[0].event, LogEvent::Staged);
    assert_eq!(entries[0].ts, 1);
    assert_eq!(entries[1].event, LogEvent::Approved);
    assert_eq!(entries[1].ts, 2);
    assert_eq!(entries[1].serial, Some(1));
}
// Observed mutation: replacing `append_log`'s `OpenOptions::append(true)`
// with `truncate(true)` left only the last entry after reopen, so the
// `entries.len()` assertion received 1 instead of 2.

/// The test exercises `append_log` directly, without the verifier's log gate.
/// Writing the JSON and newline separately can interleave concurrent entries into
/// unparseable lines, which `log_entries` silently skips. The split-write
/// mutation was observed to fail all eight runs with sixteen threads,
/// returning between two and eight parsed entries per run. The scheduling
/// race is not guaranteed to occur on every run.
#[test]
fn concurrent_append_log_calls_do_not_corrupt_each_other() {
    const THREADS: usize = 16;
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));

    let handles: Vec<_> = (0..THREADS)
        .map(|i| {
            let store = std::sync::Arc::clone(&store);
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                store
                    .append_log(LogEntry {
                        ts: i as u64,
                        event: LogEvent::Staged,
                        request_id: format!("req-{i}"),
                        sha256: "a".repeat(64),
                        serial: None,
                        sig: None,
                        detail: None,
                    })
                    .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        THREADS,
        "every concurrent append must survive as its own parseable line: {entries:?}"
    );
    let mut seen: Vec<u64> = entries.iter().map(|e| e.ts).collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        (0..THREADS as u64).collect::<Vec<_>>(),
        "every thread's own entry must be present exactly once, none merged or dropped"
    );
}

#[test]
fn next_serial_is_monotonic_across_reopen() {
    let dir = tempfile::tempdir().unwrap();

    let first = {
        let store = Store::open(dir.path()).unwrap();
        store.next_serial().unwrap()
    };
    assert_eq!(first, 1, "the first serial a store ever mints is 1");

    let second = {
        let store = Store::open(dir.path()).unwrap();
        store.next_serial().unwrap()
    };
    assert_eq!(
        second, 2,
        "reopening the store must not reset or repeat the counter"
    );

    let third = {
        let store = Store::open(dir.path()).unwrap();
        store.next_serial().unwrap()
    };
    assert_eq!(third, 3);
}
// Observed mutation: making `next_serial` start from 0 instead of reading the
// persisted counter returned 1 again after reopen, failing the expected 2.

#[test]
fn record_stage_refuses_a_second_pending_stage() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();

    {
        let store = Store::open(dir.path()).unwrap();

        let bytes_path = write_temp_bundle(scratch.path(), b"first-bundle-bytes");
        store
            .record_stage(staged_meta("req-first"), &bytes_path)
            .unwrap();

        let second_bytes = write_temp_bundle(scratch.path(), b"second-bundle-bytes");
        let result = store.record_stage(staged_meta("req-second"), &second_bytes);
        assert!(
            result.is_err(),
            "a second stage must be refused while one is pending"
        );
    }

    let reopened = Store::open(dir.path()).unwrap();
    let third_bytes = write_temp_bundle(scratch.path(), b"third-bundle-bytes");
    let result = reopened.record_stage(staged_meta("req-third"), &third_bytes);
    assert!(result.is_err(), "occupancy must survive a reopen too");

    reopened.clear_pending().unwrap();
    let fourth_bytes = write_temp_bundle(scratch.path(), b"fourth-bundle-bytes");
    reopened
        .record_stage(staged_meta("req-fourth"), &fourth_bytes)
        .unwrap();
    assert_eq!(reopened.pending().unwrap().request_id, "req-fourth");
}
// Observed mutation: removing `record_stage`'s `any_pending_meta_exists`
// guard returned `Ok(())` for the second stage, failing the first
// `result.is_err()` assertion. Its different id places a second bundle
// and metadata file beside the first, rather than overwriting them.

#[test]
fn pending_reads_back_the_staged_meta_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();

    {
        let store = Store::open(dir.path()).unwrap();
        let bytes_path = write_temp_bundle(scratch.path(), b"bundle-bytes-here");
        store
            .record_stage(staged_meta("req-durable"), &bytes_path)
            .unwrap();
    }

    let reopened = Store::open(dir.path()).unwrap();
    let meta = reopened.pending().expect("a stage was recorded");
    assert_eq!(meta.request_id, "req-durable");
    assert_eq!(meta.claimed_commit.as_deref(), Some("deadbeef"));
    assert_eq!(meta.targets.len(), 1);

    assert!(!scratch.path().join("incoming.bundle").exists());
    assert!(dir
        .path()
        .join("staged")
        .join("req-durable.bundle")
        .exists());
}
// Observed mutation: skipping `record_stage`'s `write_atomic` of metadata
// left the bundle without a `.meta` file. After reopen, `pending()` returned
// `None` and the expectation panicked.

#[test]
fn trust_candidate_then_promote_moves_into_pinned_signers() {
    let dir = tempfile::tempdir().unwrap();
    let key_hex = real_signer_key_hex();
    let fingerprint = {
        let store = Store::open(dir.path()).unwrap();

        assert!(store.pinned_signers().is_empty());

        let fp = store.trust_candidate(&key_hex).unwrap();
        assert!(store.pinned_signers().is_empty());

        store.promote_candidate(&fp).unwrap();
        fp
    };

    let reopened = Store::open(dir.path()).unwrap();
    let signers = reopened.pinned_signers();
    assert_eq!(signers.len(), 1);
    assert_eq!(signers[0].fingerprint, fingerprint);
    assert_eq!(signers[0].public_key, key_hex);
}
// Observed mutation: replacing `promote_candidate`'s `place_file` call with
// `Ok(())` left the reopened pinned set empty, failing the length assertion.

#[test]
fn promote_candidate_without_a_submission_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let result = store.promote_candidate("neverSubmitted");
    assert!(result.is_err());
}
// Observed mutation: returning `Ok(())` from `promote_candidate`'s
// `!from.is_file()` branch accepted a fingerprint with no candidate file and
// failed the refusal assertion.

// Derive the fingerprint from the key so a caller cannot replace an
// operator-compared candidate by submitting a different key under its
// fingerprint. Observed mutation: hashing a fixed value in `fingerprint_of`
// failed at the second submission. The collision guard refused the different
// key before the fingerprint assertion.
#[test]
fn trust_candidate_derives_the_fingerprint_and_two_keys_never_collide() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let operator_key = real_signer_key_hex();
    let attacker_key = real_signer_key_hex();

    let operator_fp = store.trust_candidate(&operator_key).unwrap();
    let attacker_fp = store.trust_candidate(&attacker_key).unwrap();
    assert_ne!(
        operator_fp, attacker_fp,
        "two different keys must not collapse onto the same fingerprint"
    );

    let operator_fp_again = store.trust_candidate(&operator_key).unwrap();
    assert_eq!(operator_fp, operator_fp_again);

    store.promote_candidate(&operator_fp).unwrap();
    let signers = store.pinned_signers();
    assert_eq!(signers.len(), 1);
    assert_eq!(signers[0].public_key, operator_key);
}

/// An identity-point public key (`01` followed by 31 zero bytes) accepts the
/// constant signature `01` followed by 63 zero bytes for any message under
/// non-strict verification. No secret key is needed. Its fingerprint appears
/// ordinary, so the operator's visual comparison cannot detect the weak
/// point. Reject it at promotion independently of strict signature
/// verification.
#[test]
fn promote_candidate_refuses_a_small_order_point() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let weak_key_hex = format!("01{}", "00".repeat(31));
    let fp = store.trust_candidate(&weak_key_hex).unwrap();
    // Candidate submission does not parse key material. The key must be
    // rejected when it would enter the pinned set.
    assert!(store.pinned_signers().is_empty());

    let result = store.promote_candidate(&fp);
    assert!(
        result.is_err(),
        "a small-order point must be refused at the moment it would be pinned, \
         not merely at the moment it is later checked against a signature"
    );
    assert!(
        store.pinned_signers().is_empty(),
        "a refused promotion must not leave the weak key sitting in signers/ anyway"
    );
}
// Observed mutation: removing `reject_weak_signer_key`'s `key.is_weak()`
// refusal let promotion pin the identity point, failing `result.is_err()`.

#[test]
fn unsafe_path_components_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    assert!(store.promote_candidate("../escape").is_err());
    assert!(store.promote_candidate("has/slash").is_err());

    let bytes_path = write_temp_bundle(scratch.path(), b"bytes");
    let mut meta = staged_meta("ok");
    // Use a one-level escape: the store root already exists and is writable.
    // Removing the path guard then lets `record_stage` place the bundle
    // outside `staged/`. A two-level escape may fail with `ENOENT` or
    // `EACCES` even without the guard, so it cannot reliably test the guard.
    meta.request_id = "../escaped-out".to_string();
    assert!(store.record_stage(meta, &bytes_path).is_err());
}
// The promotion assertions alone do not establish path validation: with no
// candidate file at the escaped path, removing `promote_candidate`'s
// `require_safe_component` was observed to leave this test passing.
// Removing that check in `record_stage`, however, was observed to accept
// `../escaped-out` and fail the refusal assertion.
// An earlier fixture using `../../etc/passwd` still returned `Err` with
// `record_stage`'s guard removed: the destination failed with `ENOENT` or
// `EACCES`, so that passing test did not establish path validation.

/// Even an unparseable `watchdog.json` reserves the install slot. Refusing
/// the next stage must preserve its incoming bytes and leave `staged/` empty.
/// Removing the state file permits that same stage.
/// Observed mutation: removing `record_stage`'s `watchdog_state_exists`
/// refusal accepted the first stage and failed the error assertion.
#[test]
fn record_stage_is_refused_while_a_watchdog_state_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .write_watchdog_state(&WatchdogState {
            request_id: "guarded".to_string(),
            serial: 3,
            sha256: "a".repeat(64),
            candidate_build: None,
            phase: WatchdogPhase::Awaiting,
            deadline_ms: Some(1),
        })
        .unwrap();

    let bytes = write_temp_bundle(scratch.path(), b"next-build");
    let err = store
        .record_stage(staged_meta("req-next"), &bytes)
        .unwrap_err();
    assert!(
        err.to_string().contains("still waiting"),
        "the refusal must say why: {err}"
    );
    assert!(bytes.exists(), "a refused stage must not consume the bytes");
    assert!(store.pending().is_none());

    fs::write(dir.path().join(WATCHDOG_FILE), b"{not json").unwrap();
    assert!(store.record_stage(staged_meta("req-next"), &bytes).is_err());

    store.remove_watchdog_state().unwrap();
    store.record_stage(staged_meta("req-next"), &bytes).unwrap();
    assert_eq!(store.pending().unwrap().request_id, "req-next");
}

// The test `retain_refuses_to_overwrite_an_existing_serial` is in
// `src/store.rs`'s `mod tests`: `Store::retain` is private, so an integration
// test cannot call it.

#[test]
fn consume_pending_frees_the_slot_atomically_with_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let bytes_path = write_temp_bundle(scratch.path(), b"the-approved-bundle-bytes");
    store
        .record_stage(staged_meta("req-approved"), &bytes_path)
        .unwrap();
    assert!(store.pending().is_some());

    let serial = store.next_serial().unwrap();
    let (meta, retained) = store.consume_pending(serial).unwrap();
    assert_eq!(meta.request_id, "req-approved");
    assert_eq!(retained.serial(), serial);
    assert_eq!(
        retained.path(),
        dir.path()
            .join("installed")
            .join(format!("{serial}.bundle"))
    );
    assert!(
        retained.path().exists(),
        "the bundle must already sit at its installed location"
    );

    // Consumption must remove the metadata before returning. A separate clear
    // step would permit replay or leave a pending stage after a crash.
    assert!(store.pending().is_none());

    assert!(store.consume_pending(serial + 1).is_err());
}
// Observed mutation: skipping metadata removal in `consume_pending` left
// `pending()` returning `Some` after the bundle moved to `installed/`,
// failing the empty-slot assertion.

#[test]
fn log_entries_skips_a_torn_trailing_line_instead_of_failing_the_whole_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    store
        .append_log(LogEntry {
            ts: 1,
            event: LogEvent::Staged,
            request_id: "a".to_string(),
            sha256: "a".repeat(64),
            serial: None,
            sig: None,
            detail: None,
        })
        .unwrap();
    store
        .append_log(LogEntry {
            ts: 2,
            event: LogEvent::Approved,
            request_id: "a".to_string(),
            sha256: "a".repeat(64),
            serial: Some(1),
            sig: Some("sig".to_string()),
            detail: None,
        })
        .unwrap();

    // Construct a partial JSON write directly. The store writes each entry
    // and its newline in one `write_all`, but an interrupted write can still
    // leave a truncated trailing object.
    let log_path = dir.path().join("log.jsonl");
    let mut raw = std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .unwrap();
    raw.write_all(br#"{"ts":3,"event":"installed","request_"#)
        .unwrap();
    drop(raw);

    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the two complete entries must still be readable despite the torn third"
    );
    assert_eq!(entries[0].ts, 1);
    assert_eq!(entries[1].ts, 2);
}
// Observed mutation: replacing `log_entries`' parse-error-skipping
// `filter_map` with a fallible `collect` returned a JSON parse error for the
// torn line. The read's `unwrap()` panicked instead of yielding both entries.

#[test]
fn clear_pending_removes_a_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let staged_dir = dir.path().join("staged");
    let ghost = staged_dir.join("ghost.meta");
    std::os::unix::fs::symlink("this-target-does-not-exist", &ghost).unwrap();

    // The occupancy check matches the `.meta` extension without resolving
    // symlinks. A dangling link must therefore block staging until cleared.
    let bytes_path = write_temp_bundle(scratch.path(), b"bytes");
    assert!(store
        .record_stage(staged_meta("blocked"), &bytes_path)
        .is_err());

    store.clear_pending().unwrap();
    assert!(
        fs::symlink_metadata(&ghost).is_err(),
        "the dangling symlink itself must be gone, not just unreadable through it"
    );

    store
        .record_stage(staged_meta("after-clear"), &bytes_path)
        .unwrap();
}
// Observed mutation: checking `path.is_file()` instead of
// `symlink_metadata` before unlinking skipped the dangling link and failed
// the removal assertion despite a successful clear, leaving staging blocked.

#[test]
fn pending_refuses_to_pick_when_two_meta_files_coexist() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // Construct ambiguous metadata directly because `record_stage` refuses to
    // create a second pending stage. A corrupted or manually repaired store
    // can still contain both files.
    for id in ["one", "two"] {
        let meta = staged_meta(id);
        fs::write(
            staged_dir.join(format!("{id}.meta")),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
    }

    assert_eq!(
        store.pending(),
        None,
        "two pending meta files is an ambiguous, corrupted state, not a choice to make silently"
    );

    let result = store.consume_pending(1);
    assert!(
        result.is_err(),
        "consuming must refuse the same ambiguity, not silently pick one"
    );
}
// Observed mutation: replacing `pending`'s exactly-one-path check with a
// first-match loop returned whichever metadata file `read_dir` listed first,
// failing the expected `None`.

#[test]
fn next_serial_reports_a_garbage_counter_file_instead_of_panicking() {
    let dir = tempfile::tempdir().unwrap();
    // Write a corrupt counter directly. Normal store writes cannot produce
    // this content, but disk corruption or manual edits can.
    fs::write(dir.path().join("serial"), "not-a-number").unwrap();

    let store = Store::open(dir.path()).unwrap();
    let result = store.next_serial();
    assert!(
        result.is_err(),
        "a corrupt serial file must be reported, never silently reset to 0 and never fatal to the process"
    );
}
// Changing `next_serial`'s return type to `u64` was observed to break
// compilation of other tests that use its `Result`, so it does not isolate
// this case. The targeted mutation retained the signature but replaced the
// counter parse's error return with `expect`. Observed result: the call
// panicked with `ParseIntError { kind: InvalidDigit }` instead of returning
// `Err`. The parse now runs in `read_serial_counter`, called by `next_serial`.

#[test]
fn consume_pending_refuses_when_the_bundle_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // Construct the state after consumption moved the bundle but before it
    // removed the metadata. Interrupting a real call at that point is not
    // portable.
    let meta = staged_meta("torn");
    fs::write(
        staged_dir.join("torn.meta"),
        serde_json::to_string(&meta).unwrap(),
    )
    .unwrap();

    let result = store.consume_pending(1);
    assert!(
        result.is_err(),
        "a missing bundle must be a loud refusal, never a silent no-op success"
    );
    assert!(
        staged_dir.join("torn.meta").exists(),
        "the meta must survive a failed consume, as the breadcrumb a desk cleanup needs"
    );
    assert!(
        !dir.path().join("installed").join("1.bundle").exists(),
        "nothing should appear at the destination when the source never moved"
    );
}
// Observed mutation: ignoring `consume_pending`'s `retain` error and using
// the intended destination anyway returned `Ok` and deleted the metadata,
// failing the refusal assertion. Metadata must remain when its bundle is
// missing so `clear_pending` can abandon the request explicitly.

#[test]
fn record_stage_cleans_up_after_a_real_cross_device_copy_failure() {
    // Use separate filesystems to exercise `record_stage`'s real `EXDEV` copy
    // path. A destination symlink to `/dev/full` produces `ENOSPC` without
    // exhausting disk space. A process-wide `RLIMIT_FSIZE` would also affect
    // unrelated writes in concurrent tests.
    //
    // Device ids measured with `stat -c %d` placed `tempfile::tempdir()` and
    // `/tmp` on one device, and `/dev/shm` on another. Two temporary
    // directories alone therefore did not exercise `place_file`'s `EXDEV`
    // fallback in that environment. No mount or root access is needed. The
    // test skips when `/dev/shm` or `/dev/full` is unavailable, since POSIX
    // guarantees neither. Calling the public staging method also checks
    // cleanup beyond the copy helper.
    let shm_dir = std::path::Path::new("/dev/shm");
    let full_dev = std::path::Path::new("/dev/full");
    if !shm_dir.is_dir() || !full_dev.exists() {
        eprintln!(
            "skipping record_stage_cleans_up_after_a_real_cross_device_copy_failure: \
             /dev/shm or /dev/full is not available in this environment"
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    // Placing scratch on tmpfs forces `place_file`'s rename to return `EXDEV`
    // when the store is on a different device.
    let scratch = tempfile::tempdir_in(shm_dir)
        .expect("a writable scratch directory under /dev/shm, required for this test's premise");
    let bytes_path = scratch.path().join("incoming.bundle");
    fs::write(&bytes_path, b"bytes nobody will ever finish writing").unwrap();

    // Rename replaces a destination symlink without following it. Only the
    // cross-device fallback opens the destination for writing and follows the
    // link to `/dev/full`, so the write failure exercises that fallback's
    // cleanup.
    let request_id = "crossdevice";
    let staged_dir = dir.path().join("staged");
    let dest_path = staged_dir.join(format!("{request_id}.bundle"));
    std::os::unix::fs::symlink("/dev/full", &dest_path).unwrap();

    let result = store.record_stage(staged_meta(request_id), &bytes_path);

    assert!(
        result.is_err(),
        "a write that fails with ENOSPC partway through the cross-device copy must fail record_stage"
    );
    assert!(
        fs::symlink_metadata(&dest_path).is_err(),
        "the defect this test guards against: the orphaned bundle (here, the symlink standing in \
         for it) must be removed by place_file's own cleanup on failure, not left for nothing to \
         ever sweep"
    );
    assert!(
        !staged_dir.join(format!("{request_id}.meta")).exists(),
        "record_stage must not have gotten as far as writing a meta file either"
    );
}
// Observed mutation: removing `place_file`'s cleanup after
// `copy_across_devices` still returned the write error but left the
// destination symlink, failing the unlink assertion. A failed copy could
// otherwise leave a partial bundle.

#[test]
fn sweep_orphaned_bundles_removes_a_stale_bundle_with_no_meta() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // A crash during `copy_across_devices` can leave bundle bytes without
    // metadata because no error cleanup runs after power loss or forced
    // termination.
    fs::write(staged_dir.join("orphan.bundle"), b"leftover bytes").unwrap();

    // A pending stage with matching metadata must survive the sweep
    // regardless of age.
    fs::write(staged_dir.join("live.bundle"), b"pending bytes").unwrap();
    fs::write(
        staged_dir.join("live.meta"),
        serde_json::to_string(&staged_meta("live")).unwrap(),
    )
    .unwrap();

    // A zero age threshold makes the orphan immediately eligible without
    // sleeping or changing its mtime.
    let removed = store.sweep_orphaned_bundles(std::time::Duration::ZERO);

    assert_eq!(
        removed, 1,
        "exactly the one true orphan must be counted as removed"
    );
    assert!(
        !staged_dir.join("orphan.bundle").exists(),
        "the orphan itself must be gone"
    );
    assert!(
        staged_dir.join("live.bundle").exists() && staged_dir.join("live.meta").exists(),
        "a bundle with a live meta must never be touched by this sweep"
    );
}
// Observed mutation: removing `sweep_orphaned_bundles`' metadata check deleted
// the live bundle too. The recorded run returned `removed == 2` instead of
// `1`, and `staged_dir.join("live.bundle").exists()` was `false`. Age alone
// does not establish that a stage is abandoned.

#[test]
fn sweep_orphaned_bundles_leaves_a_fresh_orphan_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    fs::write(staged_dir.join("too-fresh.bundle"), b"just written").unwrap();

    // An hour keeps this newly written bundle below the age threshold for the
    // test. The delay protects bytes moved by a `record_stage` call that has
    // not written its metadata yet.
    let removed = store.sweep_orphaned_bundles(std::time::Duration::from_secs(3600));

    assert_eq!(removed, 0);
    assert!(
        staged_dir.join("too-fresh.bundle").exists(),
        "an orphan younger than stale_after must survive — a sweep racing a \
         record_stage call still in progress must not delete bytes just moved into place"
    );
}
// Mutation: in `Store::sweep_orphaned_bundles`, delete the
// `if !is_stale { continue; }` check (remove everything the extension and
// meta checks let through, regardless of age). Run: `cargo test -p
// tunel-updated --test store sweep_orphaned_bundles_leaves_a_fresh_orphan_
// alone`. Observed: `removed` came back `1` instead of `0`, and the
// `too-fresh.bundle` assertion failed — the age gate no longer protected a
// bundle that could, in production, still belong to a `record_stage` call
// in flight. Reverted afterward.
