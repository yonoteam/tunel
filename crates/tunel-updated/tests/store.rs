//! Tests for the updater's durable state store: what a fresh `Store::open`
//! reads back after the object that wrote it is gone, never what the same
//! in-memory handle still remembers — and what a `Store::open` finds when the directory it opens was
//! left in a state only a crash between two writes can produce, hand-built
//! here rather than induced, since inducing a real crash mid-syscall is not
//! something a test can do portably.
//!
//! Every test that cares about durability drops its `Store` (releasing the
//! lock) and calls a fresh `Store::open` before asserting anything —
//! asserting through the same object that wrote the data is exactly the
//! shape of test this module's own brief warns passes with no persistence at
//! all. Two early drafts held the first `Store` in scope while opening a
//! second on the same path in the same process; `flock`'s blocking mode then
//! deadlocks a test against itself, so every such test below scopes the
//! first `Store` inside a block that ends before the reopen.

use std::fs;
use std::io::Write as _;

use ed25519_dalek::SigningKey;
use proto::update::DeployTarget;
use tunel_updated::store::{
    LogEntry, LogEvent, StagedMeta, Store, WatchdogPhase, WatchdogState, WATCHDOG_FILE,
};

/// A fresh, real, non-weak ed25519 public key, hex-encoded — what
/// `Store::promote_candidate` now requires, since it refuses a small-order
/// point (see that method's own doc comment). Tests
/// exercising `promote_candidate` need a key that can actually pass this
/// check; tests that only call `trust_candidate` (which still does not parse
/// key material at all) are unaffected and keep using arbitrary strings.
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

// --------------------------------------------------------- required tests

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
        // Dropped here: the lock releases, and nothing about the two writes
        // above lives anywhere but the file on disk.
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
// Mutation (named in the brief): in `Store::append_log`, change the
// `OpenOptions` from `.create(true).append(true)` to
// `.create(true).truncate(true)`. Run: `cargo test -p tunel-updated --test
// store append_log_survives_reopen_and_preserves_order`. Observed: the
// second call's write starts from byte 0 of the file, so only the *last*
// line written before drop remains once the file is reopened — this test's
// `assert_eq!(entries.len(), 2, ...)` fails with `left: 1`. Reverted
// afterward; the committed code uses `.append(true)`.

/// Concurrent `append_log` calls on one `Arc<Store>` no
/// longer interleave into an unparseable line. Before the fix,
/// `append_log` wrote an entry's JSON and its trailing newline as two
/// separate `write_all` calls; a review reproduced two threads
/// racing `append_log` on the same open `Store` and found their writes
/// interleaved into one unparseable physical line in 3 of 40 rounds — and
/// because `log_entries` silently skips whatever it cannot parse (see that
/// method's own doc comment), the entry that landed in the torn half of the
/// interleave was gone, not merely reordered. This test does not involve
/// `verify.rs`'s log gate at all — it drives `Store::append_log` directly,
/// so it measures `append_log`'s own atomicity, independent of anything a
/// caller does to serialize its callers.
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
// Mutation (performed and reverted; see the task report): in
// `Store::append_log`, revert to the pre-fix shape: build `line` without the
// trailing newline, then call `file.write_all(line.as_bytes())?;
// file.write_all(b"\n")?;` as two separate calls instead of one. Run: `cargo
// test -p tunel-updated --test store
// concurrent_append_log_calls_do_not_corrupt_each_other`. Observed, run 8
// times in a row (this depends on a genuine scheduling race, so it is not
// guaranteed to fail on every single run the way a deterministic mutation
// is — but at 16 threads it failed all 8 times tried, more reliably than the
// review's own 3-of-40 at a lower thread count): `entries.len()` came back
// between 2 and 8 out of 16 across those runs — most of the sixteen
// concurrent appends corrupted into unparseable lines and were silently
// dropped by `log_entries`, the same failure mode the review reported.
// Reverted after confirming the failure.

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
// Mutation: in `Store::next_serial`, change `Err(e) if e.kind() ==
// io::ErrorKind::NotFound => 0` so it always reads `0` instead of parsing the
// file's actual contents (equivalent to deleting the `fs::read_to_string`
// branch's `Ok(text) => ...` arm and always starting from 0). Run: `cargo
// test -p tunel-updated --test store next_serial_is_monotonic_across_reopen`.
// Observed: `second` came back `1` again instead of `2`, since every reopen
// re-minted starting from a counter that was never actually read off disk —
// this test's `assert_eq!(second, 2, ...)` failed with `left: 1`. Reverted
// afterward.

// -------------------------------------------------------- staging/pending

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
        // Dropped here, releasing the lock, before the next `Store::open` —
        // two `Store`s over the same root in one process would otherwise
        // deadlock each other on the same advisory lock.
    }

    // Reopening changes nothing about the occupancy: it is read off disk.
    let reopened = Store::open(dir.path()).unwrap();
    let third_bytes = write_temp_bundle(scratch.path(), b"third-bundle-bytes");
    let result = reopened.record_stage(staged_meta("req-third"), &third_bytes);
    assert!(result.is_err(), "occupancy must survive a reopen too");

    // Clearing frees the slot for a genuinely new stage.
    reopened.clear_pending().unwrap();
    let fourth_bytes = write_temp_bundle(scratch.path(), b"fourth-bundle-bytes");
    reopened
        .record_stage(staged_meta("req-fourth"), &fourth_bytes)
        .unwrap();
    assert_eq!(reopened.pending().unwrap().request_id, "req-fourth");
}
// Mutation: in `Store::record_stage`, delete the
// `if self.any_pending_meta_exists()? { anyhow::bail!(...) }` check. Run:
// `cargo test -p tunel-updated --test store
// record_stage_refuses_a_second_pending_stage`. Observed: the second
// `record_stage` call (for "req-second") returned `Ok(())` instead of `Err`,
// silently overwriting the first stage's bundle and meta files —
// `assert!(result.is_err(), ...)` failed on the first of the three checks.
// Reverted afterward.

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

    // The bundle bytes themselves were moved into quarantine, not left at
    // the caller's original path.
    assert!(!scratch.path().join("incoming.bundle").exists());
    assert!(dir
        .path()
        .join("staged")
        .join("req-durable.bundle")
        .exists());
}
// Mutation: in `Store::record_stage`, remove the call that writes the meta
// file (`write_atomic(&meta_dest, &json)?;`), leaving the bundle moved but no
// `.meta` describing it. Run: `cargo test -p tunel-updated --test store
// pending_reads_back_the_staged_meta_after_reopen`. Observed: `reopened.
// pending()` returned `None` — `.expect("a stage was recorded")` panicked,
// since nothing durable said the bundle was staged at all. Reverted
// afterward.

// ------------------------------------------------------------- signers

#[test]
fn trust_candidate_then_promote_moves_into_pinned_signers() {
    let dir = tempfile::tempdir().unwrap();
    let key_hex = real_signer_key_hex();
    let fingerprint = {
        let store = Store::open(dir.path()).unwrap();

        assert!(store.pinned_signers().is_empty());

        let fp = store.trust_candidate(&key_hex).unwrap();
        // A candidate is not yet trusted.
        assert!(store.pinned_signers().is_empty());

        store.promote_candidate(&fp).unwrap();
        fp
        // Dropped here, releasing the lock before the reopen below.
    };

    let reopened = Store::open(dir.path()).unwrap();
    let signers = reopened.pinned_signers();
    assert_eq!(signers.len(), 1);
    assert_eq!(signers[0].fingerprint, fingerprint);
    assert_eq!(signers[0].public_key, key_hex);
}
// Mutation: in `Store::promote_candidate`, replace the call to `place_file`
// with `Ok(())` (pretend to move the file without doing it). Run: `cargo
// test -p tunel-updated --test store
// trust_candidate_then_promote_moves_into_pinned_signers`. Observed:
// `reopened.pinned_signers()` came back empty — `assert_eq!(signers.len(),
// 1)` failed with `left: 0`, because the candidate file was never actually
// relocated into `signers/`. Reverted afterward.

#[test]
fn promote_candidate_without_a_submission_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let result = store.promote_candidate("neverSubmitted");
    assert!(result.is_err());
}
// Mutation: in `Store::promote_candidate`, invert the existence guard from
// `if !from.is_file() { anyhow::bail!(...) }` to
// `if !from.is_file() { return Ok(()); }` — treating "nothing was submitted"
// as a silent, harmless no-op success rather than a refusal. Run: `cargo
// test -p tunel-updated --test store
// promote_candidate_without_a_submission_is_refused`. Observed:
// `result.is_err()` failed, since `promote_candidate` now returned `Ok(())`
// for a fingerprint nothing ever submitted — exactly what a caller relying on
// this refusal to mean "that fingerprint is real" would be fooled by.
// Reverted afterward.

// The fingerprint is derived from the key, not accepted as
// an independent argument. Verified as a genuine exploit before the fix:
// `trust_candidate("f00d", "operator-saw-this-key")` followed by
// `trust_candidate("f00d", "attacker-key")` silently overwrote the first
// submission, and a later `promote_candidate("f00d")` pinned the attacker's
// key — the operator's desk-side fingerprint comparison would have matched
// "f00d" on the phone against "f00d" in the terminal and approved the wrong
// key. That two-argument signature no longer exists.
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

    // Resubmitting the identical key is a harmless no-op, not an error.
    let operator_fp_again = store.trust_candidate(&operator_key).unwrap();
    assert_eq!(operator_fp, operator_fp_again);

    store.promote_candidate(&operator_fp).unwrap();
    let signers = store.pinned_signers();
    assert_eq!(signers.len(), 1);
    assert_eq!(signers[0].public_key, operator_key);
}
// Mutation: in `fingerprint_of`, ignore the input and always hash a fixed
// constant string instead of `public_key` (e.g. `Sha256::digest(b"fixed")`).
// Run: `cargo test -p tunel-updated --test store
// trust_candidate_derives_the_fingerprint_and_two_keys_never_collide`.
// Observed, corrected from a guess: the test still fails, but at the second
// `trust_candidate("attacker-key")` call's own `.unwrap()`, not at the later
// `assert_ne!` — `trust_candidate`'s own collision guard (added alongside
// this test, see its doc comment: a second, *different* key landing on an
// already-occupied fingerprint is refused rather than silently overwritten)
// catches the forced collision first and returns `Err("fingerprint ...
// already names a different candidate key; refusing to overwrite it")`,
// which `.unwrap()` then panics on. Either way the test fails under this
// mutation, which is what matters; the exact panic site just isn't the one
// originally guessed before running it.

/// `promote_candidate` refuses a small-order ("weak")
/// ed25519 point. Verified as a genuine exploit before the fix: pinning the
/// identity point (`01` followed by 31 zero bytes) through exactly this
/// `trust_candidate` -> `promote_candidate` path, then presenting a fixed
/// 64-byte constant (`01` followed by 63 zero bytes, base64-decoded) as
/// `deploy_sig`, verified successfully against `key.verify(...)` for *any*
/// message under the non-strict check `verify.rs` used at the time — no
/// secret involved, no signature actually computed. The desk ceremony's own
/// visual fingerprint comparison cannot catch this (a SHA-256 of a weak key
/// looks entirely ordinary), so the refusal has to be mechanical, here.
#[test]
fn promote_candidate_refuses_a_small_order_point() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    // The identity point: `01` followed by 31 zero bytes:
    let weak_key_hex = format!("01{}", "00".repeat(31));
    let fp = store.trust_candidate(&weak_key_hex).unwrap();
    // Submitting a weak key as a *candidate* is not itself refused --
    // `trust_candidate` still does not parse key material at all (see the
    // module doc), and a candidate is not yet trusted by anything.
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
// Mutation (performed and reverted; see the task report): in
// `reject_weak_signer_key`, delete the `if key.is_weak() { anyhow::bail!(...)
// }` block. Run: `cargo test -p tunel-updated --test store
// promote_candidate_refuses_a_small_order_point`. Observed: `store.
// promote_candidate(&fp)` returned `Ok(())`, so `result.is_err()` failed, and
// the weak key ended up sitting in `signers/` exactly as it did before this
// fix. Reverted after confirming the failure.

#[test]
fn unsafe_path_components_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    assert!(store.promote_candidate("../escape").is_err());
    assert!(store.promote_candidate("has/slash").is_err());

    let bytes_path = write_temp_bundle(scratch.path(), b"bytes");
    let mut meta = staged_meta("ok");
    // A single `..` — not `../../etc/passwd` — deliberately: `staged/` sits
    // one level under the store's own root, and the root is guaranteed to
    // exist (`Store::open` creates it), so this is the shortest escape that
    // can be *proven* to land somewhere real rather than merely assumed to.
    // A two-level escape into a real system path was tried first and
    // dropped: whether it resolves anywhere writable depends on what
    // happens to sit two directories above a `tempfile::tempdir()`, which
    // this test cannot control or predict — see the mutation note below for
    // what running it actually showed.
    meta.request_id = "../escaped-out".to_string();
    assert!(store.record_stage(meta, &bytes_path).is_err());
}
// Mutation: in `Store::promote_candidate`, remove the
// `require_safe_component(fingerprint)?;` call. Run: `cargo test -p
// tunel-updated --test store unsafe_path_components_are_refused`. Observed:
// no change — `store.promote_candidate("../escape")` still returns `Err`,
// because with no candidate ever submitted under that literal fingerprint,
// `from.is_file()` (checking `candidates/../escape.pub`, i.e. `<root>/
// escape.pub`) is false regardless of whether the guard ran, and the
// existing `if !from.is_file() { bail!(...) }` check catches it first. This
// fixture does not, by itself, distinguish "the guard caught it" from "the
// existence check happened to fail anyway" for `promote_candidate` — stated
// honestly rather than left implied.
//
// Mutation that does flip this test: in `Store::record_stage`, remove the
// `require_safe_component(&meta.request_id)?;` call. Verified experimentally
// (not assumed): with the guard removed, `bundle_name("../escaped-out")` =
// `"../escaped-out.bundle"`, so `bundle_dest` = `staged/../escaped-out.
// bundle`, which the OS resolves to `<root>/escaped-out.bundle` — one level
// above `staged/`, but still inside the store's own root, which `Store::
// open` already created. `place_file`'s rename to that path then succeeds
// (real bytes exist at `bytes_path`, and the destination's parent — the
// root itself — is real), so `record_stage` returns `Ok(())` instead of
// `Err`, and this test's `assert!(... .is_err())` fails. Confirmed by
// running the mutation, not reasoned from the code alone — an earlier draft
// of this comment guessed a *two*-level escape (`../../etc/passwd`) would
// behave the same way and was wrong: that fixture kept returning `Err` even
// with the guard removed, because two levels above a `tempfile::tempdir()`
// is almost never a directory the test process can write into (`ENOENT` or
// `EACCES`, not the guard) — an incidental failure that would have made a
// passing test look like it was covering something it was not. Reverted
// after confirming the failure.

// ---------------------------------------------------------- installed

/// Property: while `watchdog.json` exists, a stage is refused in
/// `record_stage` itself — whatever reaches it — and nothing is moved: the
/// stager's bytes stay where they were and `staged/` stays empty. Once the
/// guarded install settles (the file is gone) the same stage is accepted.
/// A `watchdog.json` that does not parse still occupies the slot.
///
/// Mutation: delete the `if self.watchdog_state_exists() { bail!(..) }`
/// check from `Store::record_stage`. Run: the first `record_stage` returns
/// `Ok` and the `is_err` assertion fails.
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

    // Unparseable still occupies.
    fs::write(dir.path().join(WATCHDOG_FILE), b"{not json").unwrap();
    assert!(store.record_stage(staged_meta("req-next"), &bytes).is_err());

    store.remove_watchdog_state().unwrap();
    store.record_stage(staged_meta("req-next"), &bytes).unwrap();
    assert_eq!(store.pending().unwrap().request_id, "req-next");
}

// `retain_installed_refuses_to_overwrite_an_existing_serial` used to live
// here too. It moved into an in-module `mod tests` block at the end of
// `src/store.rs`, because the method it exercised (`Store::retain`) is now
// private — the public `retain_installed` was removed entirely; see
// that module's doc comments for why. An integration test in this file can
// only reach `pub` items, so a test of a private helper has to live inside
// the crate.

// -------------------------------------------------- consume_pending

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

    // The slot is free the instant `consume_pending` returns — there is no
    // separate "now clear it" step left to skip, race, or crash before.
    assert!(store.pending().is_none());

    // A second consume finds nothing pending: the same approval cannot be
    // walked into a second install by calling this again.
    assert!(store.consume_pending(serial + 1).is_err());
}
// Mutation (this test's own regression check): in `Store::consume_pending`, delete
// the `fs::remove_file(&meta_path)?;` line — move the bundle but leave the
// `.meta` in place. Run: `cargo test -p tunel-updated --test store
// consume_pending_frees_the_slot_atomically_with_the_move`. Observed:
// `store.pending().is_none()` failed — `pending()` still returned
// `Some(StagedMeta { request_id: "req-approved", .. })` even though the
// bundle had already been moved to `installed/1.bundle`, reproducing exactly
// the replayable window the Critical finding described. Reverted afterward.

// ---------------------------------- crash-shaped state, built by hand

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

    // Simulates a crash between `append_log`'s two separate `write_all`
    // calls: the JSON for a third entry, with no trailing newline and cut
    // off mid-object, appended directly rather than through the store.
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
// Mutation: in `Store::log_entries`, replace the
// `filter_map(|l| serde_json::from_str::<LogEntry>(l).ok())` line with the
// original `.map(|l| serde_json::from_str::<LogEntry>(l).map_err(anyhow::
// Error::from)).collect::<Result<Vec<_>, _>>()`-shaped code (fails the whole
// read on the first bad line) — concretely, wrap each line in
// `serde_json::from_str::<LogEntry>(l)?` inside a closure returning
// `anyhow::Result<Vec<LogEntry>>` via `collect()`. Run: `cargo test -p
// tunel-updated --test store
// log_entries_skips_a_torn_trailing_line_instead_of_failing_the_whole_read`.
// Observed: `store.log_entries()` returned `Err(...)` (a JSON parse error on
// the torn line) instead of `Ok(vec![..2 entries])` — `.unwrap()` on the
// call panicked. Reverted afterward.

#[test]
fn clear_pending_removes_a_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let staged_dir = dir.path().join("staged");
    let ghost = staged_dir.join("ghost.meta");
    std::os::unix::fs::symlink("this-target-does-not-exist", &ghost).unwrap();

    // The dangling entry still occupies the slot as far as the at-most-one
    // check is concerned — the extension match that decides occupancy never
    // asks whether the entry resolves to anything.
    let bytes_path = write_temp_bundle(scratch.path(), b"bytes");
    assert!(store
        .record_stage(staged_meta("blocked"), &bytes_path)
        .is_err());

    store.clear_pending().unwrap();
    assert!(
        fs::symlink_metadata(&ghost).is_err(),
        "the dangling symlink itself must be gone, not just unreadable through it"
    );

    // The slot is now genuinely free.
    store
        .record_stage(staged_meta("after-clear"), &bytes_path)
        .unwrap();
}
// Mutation: in `Store::clear_pending`, replace the
// `fs::symlink_metadata(&path)?` + `is_dir()` check with the original
// `if path.is_file() { fs::remove_file(&path)?; }` (skip anything `is_file`
// does not affirm, which is `false` for a dangling symlink). Run: `cargo
// test -p tunel-updated --test store clear_pending_removes_a_dangling_symlink`.
// Observed: `clear_pending()` still returned `Ok(())`, but
// `fs::symlink_metadata(&ghost).is_err()` failed — the dangling link was
// still there, silently un-removed, which is the exact bug: a store that
// looks cleared while still permanently refusing every future stage.
// Reverted afterward.

#[test]
fn pending_refuses_to_pick_when_two_meta_files_coexist() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // Simulates two independent stages having landed without the
    // at-most-one check running between them — the shape a bug elsewhere, or
    // a hand-repaired store, could produce; this store's own `record_stage`
    // cannot be talked into it, so the fixture is built directly.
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
// Mutation: in `Store::pending`, replace the
// `let [only] = paths.as_slice() else { return None; };` line with the
// original first-match loop (`for entry in ... { if ... == Some("meta") {
// ... return Some(meta) } }` reading whichever `.meta` `read_dir` yields
// first). Run: `cargo test -p tunel-updated --test store
// pending_refuses_to_pick_when_two_meta_files_coexist`. Observed:
// `store.pending()` came back `Some(StagedMeta { request_id: "one" | "two",
// .. })` (whichever the OS listed first) instead of `None` —
// `assert_eq!(store.pending(), None, ...)` failed. Reverted afterward.

#[test]
fn next_serial_reports_a_garbage_counter_file_instead_of_panicking() {
    let dir = tempfile::tempdir().unwrap();
    // Written directly, bypassing `Store` entirely — simulating disk
    // corruption or a hand-edited file, since nothing this store writes
    // itself could ever produce non-numeric contents here.
    fs::write(dir.path().join("serial"), "not-a-number").unwrap();

    let store = Store::open(dir.path()).unwrap();
    let result = store.next_serial();
    assert!(
        result.is_err(),
        "a corrupt serial file must be reported, never silently reset to 0 and never fatal to the process"
    );
}
// Mutation, corrected after running it once: reverting
// `next_serial`'s whole signature to the earlier `-> u64` shape (with a
// private `try_next_serial` doing the real work) fails every other test in
// this file to *compile* at all, since they all call `.unwrap()`/`.is_err()`
// on its `Result` — a real signal, but not one isolated to this test. The
// mutation that actually targets only the property this test names: in
// `Store::next_serial`, change the `Ok(text) => text.trim().parse().
// map_err(|e| anyhow::anyhow!(...))?` arm to
// `Ok(text) => text.trim().parse().expect("serial file does not hold a
// number")` — same `Result<u64>` signature, but a parse failure panics
// instead of becoming an `Err`. Run: `cargo test -p tunel-updated --test
// store next_serial_reports_a_garbage_counter_file_instead_of_panicking`.
// Observed: the test process panicked
// (`ParseIntError { kind: InvalidDigit }`) rather than `next_serial()`
// returning `Err` for `result.is_err()` to observe — reported as a failed
// test either way, but by aborting the call rather than by the assertion
// this test names, which is exactly I3's point: a caller cannot recover from
// a panic the way it can from a `Result`. Reverted afterward.

#[test]
fn consume_pending_refuses_when_the_bundle_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // Simulates a crash inside a *previous* `consume_pending` call, after it
    // moved the bundle into `installed/` but before it removed the `.meta` —
    // built by hand since inducing a real crash between those two operations
    // is not something a test can do portably.
    let meta = staged_meta("torn");
    fs::write(
        staged_dir.join("torn.meta"),
        serde_json::to_string(&meta).unwrap(),
    )
    .unwrap();
    // Deliberately no "torn.bundle" alongside it.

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
// Mutation: in `Store::consume_pending`, stop propagating the `retain`
// call's error — replace
// `let dest = self.retain(serial, &bundle_path).map_err(...)?;` with
// `let dest = self.retain(serial, &bundle_path).unwrap_or_else(|_| self.root
// .join("installed").join(format!("{serial}.bundle")));` (pretend the move
// succeeded and continue to remove the meta regardless). Run: `cargo test -p
// tunel-updated --test store consume_pending_refuses_when_the_bundle_is_
// missing`. Observed: `result.is_err()` failed — `consume_pending` returned
// `Ok(..)` and deleted `torn.meta`, silently discarding the only durable
// record of a stage whose bytes were never found. Reverted afterward.

// ------------------------------- addendum: the orphaned-bundle defect

#[test]
fn record_stage_cleans_up_after_a_real_cross_device_copy_failure() {
    // This is the one test in this file that needs two genuinely different
    // filesystems and a device that always fails a write — none of which a
    // bare `tempfile::tempdir()` provides. Every other test here builds
    // both its store root and its scratch bytes under the system temp
    // directory, which is one filesystem in this environment (confirmed:
    // `tempfile::tempdir()` and `/tmp` share a device), so `place_file`'s
    // `EXDEV` fallback has never actually run for real anywhere in this
    // crate's test suite before this test.
    //
    // `/dev/shm` (tmpfs) and wherever `tempfile::tempdir()` resolves to
    // (ext4 in this environment) are two real, separate devices, confirmed
    // by `stat -c %d` before writing this test — no root, no mount needed.
    // `/dev/full` is a standard Linux character device that succeeds on
    // `open` and fails every `write` with `ENOSPC`, so a real write failure
    // can be produced without exhausting real disk space or touching any
    // process-wide state (an `RLIMIT_FSIZE` approach was considered and
    // rejected: `cargo test` runs many tests as threads in one process, and
    // an `rlimit` is process-wide, so lowering it for this test could break
    // an unrelated test's writes running concurrently in another thread).
    //
    // This deliberately does **not** call `copy_across_devices` or
    // `place_file` directly — that would test the fallback in isolation and
    // leave the real path, the one `record_stage` and a real stager
    // actually take, unproven. Everything below goes through
    // `Store::record_stage`, the public entry point.
    //
    // Skips (rather than fails) if either prerequisite is missing, since
    // neither is guaranteed by POSIX — both are standard on every Linux
    // distribution this Linux-only project targets, and were present and
    // verified working when this test was written.
    let shm_dir = std::path::Path::new("/dev/shm");
    let full_dev = std::path::Path::new("/dev/full");
    if !shm_dir.is_dir() || !full_dev.exists() {
        eprintln!(
            "skipping record_stage_cleans_up_after_a_real_cross_device_copy_failure: \
             /dev/shm or /dev/full is not available in this environment"
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap(); // the store root
    let store = Store::open(dir.path()).unwrap();

    // The scratch bytes live on tmpfs — a genuinely different device from
    // the store root — so `fs::rename` inside `place_file` will hit a real
    // `EXDEV`, not a simulated one.
    let scratch = tempfile::tempdir_in(shm_dir)
        .expect("a writable scratch directory under /dev/shm, required for this test's premise");
    let bytes_path = scratch.path().join("incoming.bundle");
    fs::write(&bytes_path, b"bytes nobody will ever finish writing").unwrap();

    // Pre-place, at the exact path `record_stage` will compute as this
    // request's bundle destination, a symlink to `/dev/full`. `fs::rename`
    // never follows a symlink at its *destination* — it replaces the
    // directory entry outright — so this only starts to matter once `EXDEV`
    // has already been hit and the fallback opens `dest` for writing, which
    // *does* follow a symlink through to the real device it names.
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
// Mutation: in `Store::place_file`, remove the cleanup wrapping around
// `copy_across_devices` — replace
// `if let Err(e) = copy_across_devices(src, dest) { let _ =
// fs::remove_file(dest); return Err(e); } Ok(())` with a bare
// `copy_across_devices(src, dest)` (propagate the error with no cleanup at
// all, the pre-fix shape). Run: `cargo test -p tunel-updated --test store
// record_stage_cleans_up_after_a_real_cross_device_copy_failure`. Observed:
// `record_stage` still returned `Err` (the write to `/dev/full` still fails
// the same way), but `fs::symlink_metadata(&dest_path).is_err()` failed —
// the symlink was still there, exactly the orphan the defect report
// described, just standing in for a real partial bundle. Reverted
// afterward.

// ------------------------------------ addendum: sweep_orphaned_bundles

#[test]
fn sweep_orphaned_bundles_removes_a_stale_bundle_with_no_meta() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    // An orphan: a `.bundle` with no matching `.meta`, exactly the shape
    // the fixed `place_file` no longer produces on its own but a genuine
    // crash (kill -9, power loss) still could, mid-`copy_across_devices`,
    // where no Rust code ever runs to clean up after itself.
    fs::write(staged_dir.join("orphan.bundle"), b"leftover bytes").unwrap();

    // Not an orphan: a real pending stage, with both files present, must
    // survive the sweep untouched regardless of age.
    fs::write(staged_dir.join("live.bundle"), b"pending bytes").unwrap();
    fs::write(
        staged_dir.join("live.meta"),
        serde_json::to_string(&staged_meta("live")).unwrap(),
    )
    .unwrap();

    // `Duration::ZERO` makes every orphan "stale enough" immediately,
    // deterministically — no sleeping, no forging an mtime.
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
// Mutation: in `Store::sweep_orphaned_bundles`, delete the
// `if staged.join(meta_name(stem)).is_file() { continue; }` check (stop
// distinguishing an orphan from a live pending stage). Run: `cargo test -p
// tunel-updated --test store sweep_orphaned_bundles_removes_a_stale_bundle_
// with_no_meta`. Observed: `removed` came back `2` instead of `1`, and
// `staged_dir.join("live.bundle").exists()` was `false` — the sweep had
// deleted the *pending stage's own bundle* out from under it, which is
// exactly what the age gate and the meta check together exist to prevent.
// Reverted afterward.

#[test]
fn sweep_orphaned_bundles_leaves_a_fresh_orphan_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let staged_dir = dir.path().join("staged");

    fs::write(staged_dir.join("too-fresh.bundle"), b"just written").unwrap();

    // An hour is far longer than this test can possibly take to run, so
    // nothing here is old enough yet.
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
