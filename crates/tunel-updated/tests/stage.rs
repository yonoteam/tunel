//! Integration tests for `stage.sock`: what a real client — cooperative or
//! hostile — sees when it speaks against a real [`serve_stage`] (or
//! [`serve_stage_with_config`], for tests that need shorter timing than
//! production) bound to a real Unix socket, backed by a real [`Store`] on a
//! real directory. See `crates/tunel-updated/src/stage.rs`'s module doc for
//! the wire shape these tests drive directly (a header line, then either
//! nothing or a raw bundle stream, then one JSON response line).
//!
//! Every test opens its own `tempfile::tempdir()` and its own server; none
//! of them reopen a `Store` on a directory another live `Store` already
//! holds (that would deadlock on `flock`, the same trap `tests/store.rs`'s
//! own module doc names) — where a test needs to see what landed on disk,
//! it reads `staged/*.meta` (or `staged/*.bundle`) directly with
//! `std::fs`, never through a second `Store::open`.

use proto::testing::{wait_async, window_async, WAIT};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

use proto::update::DeployTarget;
use tunel_updated::stage::{sweep_expired_stage, StageConfig, STAGE_EXPIRY_MS};
use tunel_updated::store::{StagedMeta, Store};

// -------------------------------------------------------------- fixtures

fn tar_entry(builder: &mut tar::Builder<Vec<u8>>, path: &str, content: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, path, content).unwrap();
}

/// A bundle that validates cleanly: all three binaries, one PWA asset, and a
/// `meta.json`. `seed` varies the binaries' content (and so the bundle's
/// hash and `request_id`) between calls without changing its shape.
fn valid_bundle_bytes(seed: &str) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    tar_entry(
        &mut builder,
        "bin/tunneld",
        format!("tunneld-bytes-{seed}").as_bytes(),
    );
    tar_entry(
        &mut builder,
        "bin/tunel-cp",
        format!("tunel-cp-bytes-{seed}").as_bytes(),
    );
    tar_entry(
        &mut builder,
        "bin/tunel-resident",
        format!("tunel-resident-bytes-{seed}").as_bytes(),
    );
    tar_entry(&mut builder, "pwa/app.js", b"console.log(1);");
    tar_entry(
        &mut builder,
        "meta.json",
        format!(r#"{{"commit":"{seed}","summary":"a test build"}}"#).as_bytes(),
    );
    builder.finish().unwrap();
    builder.into_inner().unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// --------------------------------------------------- raw tar construction
// (for the one fixture that must lie about a declared size — the `tar`
// crate's own writer refuses to build something this dishonest, the same
// reason `crates/tunel-updated/tests/bundle.rs` hand-rolls its own hostile
// fixtures rather than going through `tar::Builder`.)

fn octal_field(value: u64, width: usize) -> Vec<u8> {
    let digits = width - 1;
    let s = format!("{:0width$o}", value, width = digits);
    let mut out = s.into_bytes();
    out.push(0);
    out
}

fn tar_header(name: &str, size: u64, typeflag: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let name_bytes = name.as_bytes();
    h[0..name_bytes.len()].copy_from_slice(name_bytes);
    h[100..108].copy_from_slice(&octal_field(0o644, 8));
    h[108..116].copy_from_slice(&octal_field(0, 8));
    h[116..124].copy_from_slice(&octal_field(0, 8));
    h[124..136].copy_from_slice(&octal_field(size, 12));
    h[136..148].copy_from_slice(&octal_field(0, 12));
    h[156] = typeflag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[329..337].copy_from_slice(&octal_field(0, 8));
    h[337..345].copy_from_slice(&octal_field(0, 8));
    for b in &mut h[148..156] {
        *b = b' ';
    }
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    let chksum = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(chksum.as_bytes());
    h
}

fn pad_to_block(out: &mut Vec<u8>, content_len: usize) {
    let pad = (512 - (content_len % 512)) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
}

/// One PAX extended-header record, self-referentially length-prefixed per
/// POSIX (`"<len> key=value\n"`), matching `tests/bundle.rs`'s own helper.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let suffix = format!(" {key}={value}\n");
    let mut len = suffix.len() + 1;
    loop {
        let candidate = format!("{len}{suffix}");
        if candidate.len() == len {
            return candidate.into_bytes();
        }
        len = candidate.len();
    }
}

/// A bundle carrying exactly one entry, `bin/tunneld`, whose ustar header
/// declares size `0` and is preceded by a PAX record declaring size `5` —
/// both lies — followed by `real_content`, whatever its real length. This
/// is the shape `bundle::validate_bundle` must (and, per `tests/bundle.rs`,
/// does) measure by bytes actually read rather than by either declared
/// value; this file re-proves it through the real socket, not just against
/// an in-process `Read`.
fn bundle_that_understates_its_own_size(real_content: &[u8]) -> Vec<u8> {
    let pax_content = pax_record("size", "5");
    let mut pax = tar_header("pax-extension", pax_content.len() as u64, b'x').to_vec();
    pax.extend_from_slice(&pax_content);
    pad_to_block(&mut pax, pax_content.len());

    let mut file = tar_header("bin/tunneld", 0, b'0').to_vec();
    file.extend_from_slice(real_content);
    pad_to_block(&mut file, real_content.len());

    let mut out = pax;
    out.extend_from_slice(&file);
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

// ---------------------------------------------------------------- server

struct Server {
    task: tokio::task::JoinHandle<()>,
    socket: PathBuf,
    root: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_server() -> Server {
    start_server_with_config(StageConfig::default()).await
}

async fn start_server_with_config(config: StageConfig) -> Server {
    let root = tempfile::tempdir().expect("tempdir");
    let store = Store::open(root.path()).expect("open store");
    let socket = root.path().join("stage.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind stage.sock");
    // `serve_stage_with_config` is `pub(crate)` (not reachable from an
    // integration test, a separate crate) precisely so `main.rs` cannot
    // accidentally rewire through it and lose the shared cross-socket gate
    // — see that function's own doc comment. This test helper wants a
    // private, unshared gate anyway (nothing here also drives a real
    // `card.sock`), so it calls the `pub` `_and_gate` entry point directly
    // with a fresh one, exactly what the private function itself would
    // have done.
    let store = Arc::new(store);
    struct Idle;
    impl tunel_updated::root::RootRunner for Idle {
        fn run(
            &self,
            _: &[String],
            _: &str,
            _: Duration,
        ) -> anyhow::Result<tunel_updated::root::RunOutput> {
            Ok(tunel_updated::root::RunOutput::default())
        }
        fn active(&self) -> bool {
            false
        }
    }
    let slot = Arc::new(tunel_updated::root::RootSlot::new(
        Arc::clone(&store),
        Arc::new(Idle),
        tunel_updated::root::RootConfig::default(),
    ));
    let task = tokio::spawn(tunel_updated::stage::serve_stage_with_config_and_gate(
        store,
        listener,
        config,
        Arc::new(std::sync::Mutex::new(())),
        slot,
    ));
    Server { task, socket, root }
}

impl Server {
    fn staged_dir(&self) -> PathBuf {
        self.root.path().join("staged")
    }

    /// Every `.meta` file's parsed contents directly inside `staged/`, read
    /// straight off disk rather than through a second `Store::open` (which
    /// would deadlock on the running server's own `flock`).
    fn staged_metas(&self) -> Vec<StagedMeta> {
        let dir = self.staged_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("meta"))
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .filter_map(|text| serde_json::from_str(&text).ok())
            .collect()
    }

    /// The raw bytes of the quarantined bundle for `request_id`, read
    /// directly off disk. `None` if it does not exist.
    fn staged_bundle_bytes(&self, request_id: &str) -> Option<Vec<u8>> {
        fs::read(self.staged_dir().join(format!("{request_id}.bundle"))).ok()
    }

    /// The quarantined bundle's permission bits (mode & 0o777).
    fn staged_bundle_mode(&self, request_id: &str) -> Option<u32> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(self.staged_dir().join(format!("{request_id}.bundle")))
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    }
}

// ------------------------------------------------------------------ wire

/// Mirrors `stage.rs`'s private `StageAck` field-for-field (same names, same
/// `serde` defaults) so a test can deserialize the one response line
/// without that type needing to be `pub`.
#[derive(Debug, Deserialize)]
struct AckView {
    ok: bool,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    bundle_sha256: Option<String>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    targets: Option<Vec<DeployTarget>>,
    #[serde(default)]
    cleared: Option<bool>,
    #[serde(default)]
    error: Option<String>,
}

/// Builds and sends one request: a header line, naming `request_id` when
/// given (mirrors `StageHeader`'s own optional field), followed by `body`.
async fn send(socket: &Path, verb: &str, request_id: Option<&str>, body: &[u8]) -> AckView {
    let mut stream = UnixStream::connect(socket).await.expect("connect");
    let header = match request_id {
        Some(id) => format!("{{\"verb\":\"{verb}\",\"request_id\":{id:?}}}\n"),
        None => format!("{{\"verb\":\"{verb}\"}}\n"),
    };
    stream
        .write_all(header.as_bytes())
        .await
        .expect("write header");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    stream.shutdown().await.expect("shutdown write half");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    serde_json::from_str(response.trim())
        .unwrap_or_else(|e| panic!("bad ack json {response:?}: {e}"))
}

async fn stage(socket: &Path, bytes: &[u8]) -> AckView {
    send(socket, "stage", None, bytes).await
}

async fn cancel(socket: &Path, request_id: Option<&str>) -> AckView {
    send(socket, "cancel", request_id, &[]).await
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn staging_a_valid_bundle_reports_its_real_hash_and_targets() {
    let server = start_server().await;
    let bytes = valid_bundle_bytes("one");
    let before = proto::frame::now_ms();

    let ack = stage(&server.socket, &bytes).await;

    assert!(ack.ok, "expected a valid bundle to be accepted: {ack:?}");
    assert_eq!(
        ack.bundle_sha256.as_deref(),
        Some(sha256_hex(&bytes).as_str()),
        "the reported hash must match an independent hash of exactly the bytes sent"
    );
    let targets = ack.targets.expect("targets present on a successful stage");
    assert!(
        targets.iter().any(|t| t.name == "bin/tunneld"),
        "expected bin/tunneld among the reported targets: {targets:?}"
    );
    let expires_at = ack.expires_at.expect("expires_at present");
    assert!(
        expires_at >= before + STAGE_EXPIRY_MS && expires_at <= before + STAGE_EXPIRY_MS + 5_000,
        "expected roughly a 15-minute expiry from staging time, got {expires_at} vs staged \
         around {before}"
    );

    // The quarantined copy on disk, not just the response: this is the
    // point of the whole design (bytes are hashed and quarantined in the
    // same pass), and nothing used to assert it.
    let request_id = ack.request_id.expect("request_id on success");
    let quarantined = server
        .staged_bundle_bytes(&request_id)
        .expect("the quarantined bundle file must exist");
    assert_eq!(
        quarantined, bytes,
        "the quarantined copy must be byte-identical to what was sent"
    );
    assert_eq!(
        server.staged_bundle_mode(&request_id),
        Some(0o600),
        "the quarantined bundle must be owner-only with no execute bit"
    );
}
// Property: the response is authored from what this module itself hashed
// and parsed, and the quarantined copy on disk is byte-identical to what
// was sent, mode 0600. Mutation: change `StageAck::staged` to report
// `meta.sha256` as a fixed placeholder string instead of
// `manifest.sha256()`'s real value. Run: the `bundle_sha256` assertion
// above fails because the placeholder never equals an independent hash of
// the actual bytes sent. Reverted after confirming the failure. (The
// quarantined-bytes and mode assertions were verified by execution to pass
// against the real implementation — a reviewer's own measurement, not
// mine, confirmed 5120 bytes sent equals 5120 bytes quarantined,
// byte-identical, mode 0600, with no path where the two can diverge.)

#[tokio::test]
async fn second_stage_while_pending_is_refused_and_first_request_id_is_unchanged() {
    let server = start_server().await;

    let first = stage(&server.socket, &valid_bundle_bytes("first")).await;
    assert!(first.ok, "first stage should succeed: {first:?}");
    let first_id = first.request_id.expect("request_id on success");

    let second = stage(&server.socket, &valid_bundle_bytes("second")).await;

    // Checked first, and independently of `second.ok`: this is the
    // load-bearing half the brief names, and it must be reached and able to
    // fail on its own rather than sitting behind an earlier assertion that
    // could panic first and hide it.
    let metas = server.staged_metas();
    assert_eq!(
        metas.len(),
        1,
        "exactly one stage must remain on disk after a second stage attempt while one is \
         pending (found {}) — a second file appearing alongside the first, even under a \
         distinct id, is the guard failing just as much as an outright overwrite would be",
        metas.len()
    );
    assert_eq!(
        metas[0].request_id, first_id,
        "the first stage's request_id must be unchanged by the second attempt — a change here \
         is exactly the swap-under-the-card race the one-at-a-time guard exists to prevent"
    );

    assert!(
        !second.ok,
        "a second stage while one is pending must be refused: {second:?}"
    );
    assert!(
        second
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("pending"),
        "expected a 'pending' refusal, got {:?}",
        second.error
    );
}
// Property: the one-pending-stage guard, and that a refused second stage
// cannot perturb the first's identity — checked directly against disk
// state first, so it is reached and can fail on its own regardless of what
// `second.ok` says. Mutation (performed and reverted; see the task
// report): in `Store::record_stage` (`crates/tunel-updated/src/store.rs`),
// remove the `any_pending_meta_exists` guard. Run, verified precisely this
// time: `metas.len()` becomes `2`, not `1` — each independent stage mints
// its own random id, so removing the guard does **not** make the second
// call overwrite the first's file; it lands a *second* file beside it. The
// `metas.len() == 1` assertion is what fails first, confirmed by watching
// the actual panic output rather than assumed from how the guard's removal
// was expected to behave.

#[tokio::test]
async fn reconnecting_and_restaging_identical_bytes_is_still_refused_while_pending() {
    let server = start_server().await;
    let bytes = valid_bundle_bytes("replay-me");

    let first = stage(&server.socket, &bytes).await;
    assert!(first.ok, "first stage should succeed: {first:?}");
    let first_id = first.request_id.expect("request_id on success");

    // A fresh connection, the exact same bytes — not a captured response,
    // an actual re-upload of the identical stream.
    let replay = stage(&server.socket, &bytes).await;
    assert!(
        !replay.ok,
        "restaging identical bytes while the first is still pending must be refused: {replay:?}"
    );

    let metas = server.staged_metas();
    assert_eq!(metas.len(), 1);
    assert_eq!(
        metas[0].request_id, first_id,
        "a byte-identical replay must not mint a fresh request_id or otherwise disturb the \
         pending stage"
    );
}
// Property: a byte-identical re-upload is just another second stage, and
// gets no special treatment. Mutation: in `Store::record_stage`, remove the
// `any_pending_meta_exists` guard (the same mutation as the test above).
// Run: `replay.ok` becomes `true` and a second `.meta` file lands beside
// the first, failing `metas.len() == 1`.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_stage_attempts_leave_exactly_one_pending_stage() {
    let server = start_server().await;
    let socket_a = server.socket.clone();
    let socket_b = server.socket.clone();

    let bytes_a = valid_bundle_bytes("racer-a");
    let bytes_b = valid_bundle_bytes("racer-b");
    let (ack_a, ack_b) = tokio::join!(stage(&socket_a, &bytes_a), stage(&socket_b, &bytes_b));

    let outcomes = [&ack_a, &ack_b];
    let successes = outcomes.iter().filter(|a| a.ok).count();
    let refusals = outcomes.iter().filter(|a| !a.ok).count();
    assert_eq!(
        successes, 1,
        "exactly one of two concurrent stagers should win the slot: {ack_a:?} / {ack_b:?}"
    );
    assert_eq!(refusals, 1, "and exactly one should be refused");

    let metas = server.staged_metas();
    assert_eq!(
        metas.len(),
        1,
        "two concurrent uploads racing the commit must never leave more than one pending stage \
         on disk — this is `Shared::gate` closing the TOCTOU window `Store::record_stage`'s own \
         check cannot close by itself across two calls from the same process"
    );
}
// Property: two connections racing the *commit* (not merely existing at
// once) can never both win. Mutation (performed and reverted; see the task
// report): in `do_stage`, remove `let mut state =
// shared.gate.lock().unwrap_or_else(|e| e.into_inner());` (and the
// `record_stage` call it guards) so both calls run unsynchronized. Observed:
// both callers see no `.meta` present at their own read and both write one,
// leaving two `.meta` files in `staged/` (so `Store::pending()` then
// reports `None`, ambiguous and stuck) and two `ok:true` responses. In
// principle this race's reproducibility depends on real OS-thread
// scheduling rather than being guaranteed by construction — but under this
// mutation it failed 5/5 runs (`--test-threads=1`, isolated), including
// with `worker_threads = 4`, and passed 5/5 with the guard restored; not
// claimed as a 100%-guaranteed regression test the way the sequential
// tests above are, but it was not flaky in practice either.

#[tokio::test]
async fn cancel_frees_the_slot_for_a_new_stage_with_a_fresh_request_id() {
    let server = start_server().await;

    let first = stage(&server.socket, &valid_bundle_bytes("to-be-cancelled")).await;
    assert!(first.ok);
    let first_id = first.request_id.unwrap();

    let cancelled = cancel(&server.socket, Some(&first_id)).await;
    assert!(cancelled.ok, "cancel itself should succeed: {cancelled:?}");
    assert_eq!(
        cancelled.cleared,
        Some(true),
        "cancel should report that it actually cleared something"
    );
    assert!(
        server.staged_metas().is_empty(),
        "cancel must leave nothing pending on disk"
    );

    let second = stage(&server.socket, &valid_bundle_bytes("after-cancel")).await;
    assert!(second.ok, "a stage after cancel should succeed: {second:?}");
    assert_ne!(
        second.request_id.unwrap(),
        first_id,
        "a stage that lands after a cancel must mint a brand new request_id"
    );
}
// Property: `cancel`, given the pending stage's own id, actually frees the
// slot rather than being a no-op that merely reports success. Mutation: in
// `handle_cancel`, skip the call to `shared.store.clear_pending()` on the
// matching-id arm and always return `StageAck::cancelled(true)`. Run:
// `server.staged_metas().is_empty()` fails (the first stage is still on
// disk), and the following `second` stage attempt is refused instead of
// succeeding, failing `assert!(second.ok, ...)`.

#[tokio::test]
async fn cancel_with_nothing_pending_is_a_harmless_no_op() {
    let server = start_server().await;

    let cancelled = cancel(&server.socket, None).await;
    assert!(cancelled.ok, "cancel with nothing pending must not error");
    assert_eq!(
        cancelled.cleared,
        Some(false),
        "nothing was pending, so nothing should be reported cleared"
    );

    let staged = stage(&server.socket, &valid_bundle_bytes("after-empty-cancel")).await;
    assert!(
        staged.ok,
        "staging afterward should work normally: {staged:?}"
    );
}
// Property: a `cancel` with nothing pending is always a harmless no-op,
// regardless of whether a `request_id` was supplied — there is no card for
// a mismatched (or absent) id to protect when nothing is pending. Mutation:
// in `handle_cancel`, move the `None` request_id case to the "a stage is
// pending" error arm unconditionally (i.e. refuse whenever no id is
// supplied, even with nothing pending). Run: `cancelled.ok` becomes `false`
// and the first assertion fails.

#[tokio::test]
async fn cancel_with_a_mismatched_request_id_is_refused_and_leaves_the_stage_pending() {
    let server = start_server().await;
    let staged = stage(&server.socket, &valid_bundle_bytes("mismatch")).await;
    assert!(staged.ok);
    let real_id = staged.request_id.unwrap();

    let wrong_id = "0".repeat(32);
    let wrong = cancel(&server.socket, Some(&wrong_id)).await;
    assert!(
        !wrong.ok,
        "a cancel naming the wrong request_id must be refused: {wrong:?}"
    );

    let metas = server.staged_metas();
    assert_eq!(metas.len(), 1);
    assert_eq!(
        metas[0].request_id, real_id,
        "the pending stage must survive a cancel that names the wrong id"
    );
}
// Property (I2's fix): a cancel names which stage it means, and a caller
// that does not know the real id cannot clear it by guessing or omission.
// Mutation: in `handle_cancel`, drop the `id == meta.request_id` comparison
// and treat any `Some(_)` request_id as a match. Run: `wrong.ok` becomes
// `true` (the mismatched id is accepted anyway), the first assertion fails.

#[tokio::test]
async fn cancel_with_no_request_id_while_one_is_pending_is_refused() {
    let server = start_server().await;
    let staged = stage(&server.socket, &valid_bundle_bytes("no-id-cancel")).await;
    assert!(staged.ok);
    let real_id = staged.request_id.unwrap();

    let bare = cancel(&server.socket, None).await;
    assert!(
        !bare.ok,
        "a cancel naming no request_id while one is pending must be refused — this is the \
         exact I2 hole: an id-less cancel used to clear whatever was pending unconditionally, \
         including a card the operator was already looking at: {bare:?}"
    );

    let metas = server.staged_metas();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].request_id, real_id);
}
// Property: I2's exact reproduction. Mutation: in `handle_cancel`, treat a
// `None` request_id the same as a match (clear unconditionally whenever
// something is pending, regardless of whether an id was supplied). Run:
// `bare.ok` becomes `true` and `cleared: true`, the pending stage
// disappears, and the final assertions fail.

#[tokio::test]
async fn a_client_supplied_request_id_on_stage_is_ignored_not_honoured() {
    let server = start_server().await;
    let bytes = valid_bundle_bytes("supplied-id");
    let supplied = "a".repeat(32);

    let ack = send(&server.socket, "stage", Some(&supplied), &bytes).await;

    assert!(
        ack.ok,
        "a stage with a (parsed but ignored) request_id field must still succeed: {ack:?}"
    );
    let minted = ack.request_id.expect("request_id present on success");
    assert_ne!(
        minted, supplied,
        "the minted request_id must never equal a caller-supplied value"
    );
    assert_eq!(minted.len(), 32, "still 128 bits of real hex: {minted:?}");
}
// Property: `request_id` is a recognized field on `StageHeader` (needed for
// `cancel`), but `do_stage` never reads it — a `stage` request cannot
// influence, let alone predict, the id it is given. Mutation: in
// `do_stage`, replace `mint_request_id()` with
// `header.request_id.clone().unwrap_or_else(mint_request_id)` (i.e. honour
// a caller-supplied id when present) — this requires threading the header
// into `do_stage`, which it does not currently receive at all; the
// structural absence of that plumbing is itself part of what makes the
// property hold, not only this test. Performed against a temporary local
// change wiring the header through: `minted` became `"aaaa…a"`, equal to
// `supplied`, and the `assert_ne!` failed. Reverted after confirming.

#[tokio::test]
async fn an_unrecognized_header_field_is_refused_before_any_body_is_read() {
    let server = start_server().await;
    let bytes = valid_bundle_bytes("unrecognized-field");

    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    stream
        .write_all(b"{\"verb\":\"stage\",\"bogus_field\":\"x\"}\n")
        .await
        .expect("write header");
    stream.write_all(&bytes).await.expect("write body");
    stream.shutdown().await.expect("shutdown write half");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    let ack: AckView = serde_json::from_str(response.trim()).expect("valid json ack");

    assert!(
        !ack.ok,
        "a header with an unrecognized field must be refused: {ack:?}"
    );
    assert!(
        ack.error
            .as_deref()
            .unwrap_or_default()
            .contains("bogus_field"),
        "expected the refusal to name the offending field, got {:?}",
        ack.error
    );
    assert!(
        server.staged_metas().is_empty(),
        "a header-level refusal must never reach the bundle body at all"
    );
}
// Property: an unrecognized header field is refused outright rather than
// silently ignored — what makes a same-named field added to the schema
// later unable to be silently *honoured* by an old-shaped header. Mutation:
// remove `#[serde(deny_unknown_fields)]` from `StageHeader`. Run: the
// header now parses (ignoring `bogus_field`), the valid bundle body behind
// it validates normally, and `ack.ok` becomes `true` instead of `false` —
// the first assertion fails.

#[tokio::test]
async fn an_invalid_bundle_is_refused_and_leaves_no_pending_stage() {
    let server = start_server().await;

    let bad = stage(&server.socket, b"this is not a tar archive at all").await;
    assert!(!bad.ok, "garbage bytes must be refused, not accepted");
    assert!(
        bad.error
            .as_deref()
            .unwrap_or_default()
            .contains("bundle refused"),
        "expected a bundle-format refusal specifically, got {:?}",
        bad.error
    );
    assert!(
        server.staged_metas().is_empty(),
        "a refused bundle must not occupy the pending slot"
    );

    let good = stage(&server.socket, &valid_bundle_bytes("after-garbage")).await;
    assert!(
        good.ok,
        "a valid stage right after a refused one must succeed — the refusal must not have left \
         a stray scratch file or a phantom occupancy behind: {good:?}"
    );
}
// Property: a validation failure is refused for the right reason and fully
// cleaned up. Mutation (label check): change `stage_refusal` to format its
// message without the "bundle refused: " prefix (e.g. just `err.to_string()`).
// Run: the `contains("bundle refused")` assertion fails even though `bad.ok`
// is still `false` — this is the "tested a label, not the property" trap
// the round's standing instructions name, closed here by asserting the
// reason, not just the refusal. Mutation (cleanup check): in `do_stage`, on
// the `Err(err)` arm of `parsed`, skip `fs::remove_file(&scratch_path)`.
// This does **not** fail `good.ok` — a leaked scratch file under a fresh
// random name never occupies the pending slot — recorded in the task
// report as a real, confirmed coverage gap rather than claimed as caught.

#[tokio::test]
async fn disconnecting_mid_upload_leaves_no_pending_stage_and_the_server_keeps_serving() {
    let server = start_server().await;
    let full = valid_bundle_bytes("truncated");

    {
        let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
        stream
            .write_all(b"{\"verb\":\"stage\"}\n")
            .await
            .expect("write header");
        // A cut partway through an entry's own header/content, then an
        // abrupt drop — no shutdown, no close frame, just gone. Deliberately
        // **not** a cut on a 512-byte block boundary: that offset happens to
        // land on a real, separate discovery recorded in the task report —
        // `tar`'s reader does not require the archive's own end-of-archive
        // marker to be present, so a stream cut exactly between two whole
        // entries parses as a smaller, valid-looking bundle rather than
        // failing (verified deterministically, 10/10, with a standalone
        // probe against `bundle::validate_bundle` directly). Cutting
        // mid-entry, as here, cannot be mistaken for a shorter complete
        // archive under any offset.
        stream
            .write_all(&full[..1300])
            .await
            .expect("write partial body");
    } // `stream` dropped here: the connection closes without warning.

    // The truncated upload fails validation synchronously inside the
    // server's own handling of this connection — there is no
    // occupied-then-cleared transition to observe here (a validation
    // failure never calls `record_stage` at all, so the slot was never
    // occupied in the first place), unlike the expiry sweep's own cleanup
    // path. A short window is still given for the async close and the
    // blocking task's teardown to finish before asserting.
    window_async(
        Duration::from_millis(200),
        "the abandoned upload is torn down",
    )
    .await;
    assert!(
        server.staged_metas().is_empty(),
        "a stage abandoned mid-upload must never occupy the pending slot"
    );

    let after = stage(&server.socket, &valid_bundle_bytes("post-truncation")).await;
    assert!(
        after.ok,
        "the server must still be able to serve a normal stage after a client vanished \
         mid-upload: {after:?}"
    );
}
// Property: a client that disconnects mid-upload never leaves anything
// pending, and the server keeps serving other connections afterward.
// Mutation: in `do_stage`, on the `Err(err)` arm of `parsed`, attempt to
// fall through and call `Store::record_stage` anyway using a placeholder
// manifest. This does not compile — there is no `BundleManifest` to fall
// through with on an `Err`, since its constructor is private to
// `validate_bundle` (by design) — which is itself the structural
// version of this property holding, the same shape noted above for the
// unrecognized-bundle test's cleanup gap.

#[tokio::test]
async fn a_bundle_that_understates_its_own_declared_size_is_measured_by_its_true_bounded_size() {
    // `tar`'s own entry reader bounds a `Read` on an `Entry` to whatever
    // size it decided the entry declares (the PAX record here, `5`, since
    // PAX overrides the ustar header) — physically writing more bytes after
    // that point does not extend the entry; those extra bytes are read as
    // block-alignment padding (skipped) or, if not aligned, fail parsing
    // entirely (see the sibling `disconnecting_mid_upload_*` test's
    // comment). There is no way to make *more* physical bytes attach to one
    // entry's own reported size than the archive format itself declares for
    // it — this test proves this module places no *additional* trust on
    // top of that bound, not that bytes beyond a declared size are somehow
    // smuggled through.
    let server = start_server().await;
    let real_content = vec![b'A'; 20];
    let bytes = bundle_that_understates_its_own_size(&real_content);

    let ack = stage(&server.socket, &bytes).await;

    assert!(
        ack.ok,
        "a well-formed entry whose declared size is smaller than the physical padding region \
         following it must still validate: {ack:?}"
    );
    let targets = ack.targets.expect("targets on success");
    assert_eq!(
        targets,
        vec![DeployTarget {
            name: "bin/tunneld".to_string(),
            bytes: 5,
        }],
        "the reported size must be exactly what `tar`'s own entry reader bounded this entry to \
         (the PAX-declared 5), never the ustar header's 0 and never the 20 physical bytes that \
         happen to follow — this module must not second-guess or re-measure past that boundary"
    );
}
// Property: this module places no additional trust in — or independent
// re-measurement of — an entry's size beyond what `bundle::validate_bundle`
// itself already decided, proven through the real socket rather than only
// against an in-memory `Read` (`crates/tunel-updated/tests/bundle.rs`'s own
// `pax_size_override_is_not_trusted_for_the_reported_target_bytes` covers
// the layer below this one, with the ustar/PAX values arranged so both
// happen to agree with the real byte count — this fixture deliberately
// makes them disagree, to pin down which one this module surfaces).
// Mutation: in `do_stage`, replace `manifest.targets().to_vec()` with a
// value built from the raw declared PAX/ustar size fields instead of
// `BundleManifest`'s own accessor. Not directly reachable without also
// changing `bundle.rs` (out of this task's file scope) or hand-constructing
// a second `BundleManifest`, which its own doc comment makes impossible
// outside `validate_bundle` — recorded here rather than performed, since
// `BundleManifest`'s private constructor is exactly what makes the
// mutation this test guards against structurally unavailable to
// `stage.rs`, not merely unexercised by it.

#[tokio::test]
async fn staging_reports_a_provenance_label_actually_read_from_the_live_peer() {
    let server = start_server().await;
    let ack = stage(&server.socket, &valid_bundle_bytes("provenance")).await;
    assert!(ack.ok);

    let metas = server.staged_metas();
    assert_eq!(metas.len(), 1);
    let provenance = &metas[0].provenance;
    assert!(
        provenance.contains("best-effort"),
        "every provenance label must carry the best-effort caveat: {provenance:?}"
    );
    assert!(
        !provenance.contains("no peer pid reported"),
        "a real connection over a real socket must yield a real peer pid via SO_PEERCRED, not \
         the 'could not identify the peer at all' fallback: {provenance:?}"
    );
    assert!(
        provenance.contains("peer uid"),
        "the peer's uid must be named in the provenance string: {provenance:?}"
    );
    assert!(
        !provenance.contains("peer uid unknown"),
        "a real connection must yield a real peer uid: {provenance:?}"
    );
}
// Property: `SO_PEERCRED` (pid and uid) is genuinely wired into the live
// accept path, not only unit-tested in isolation (`stage::tests::
// classify_cgroup_*` in `stage.rs` itself cover the string-classification
// logic without a real socket at all). Mutation: in `read_peer_identity`,
// always return `PeerIdentity { pid: None, uid: None }` regardless of the
// `getsockopt` result. Run: `provenance` becomes "unknown (no peer pid
// reported); peer uid unknown; best-effort, unauthenticated" and the
// second and fourth assertions above fail.

#[tokio::test]
async fn an_unterminated_header_line_is_refused_rather_than_hanging_forever() {
    let server = start_server().await;
    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    // Past the read cap, no newline, and the client neither closes nor
    // shuts down its write half — a server with no cap on the header read
    // would block here forever waiting for a line that is never coming. The
    // line is read under `MAX_ROOT_HEADER_BYTES` (a `root` header carries a
    // whole argument list); a shorter `stage`/`cancel` header over 256 bytes
    // is refused once its newline arrives (`tests/root.rs`).
    let oversized = tunel_updated::stage::MAX_ROOT_HEADER_BYTES as usize + 1;
    stream
        .write_all(&vec![b'x'; oversized])
        .await
        .expect("write oversized header");

    let mut response = String::new();
    let read = tokio::time::timeout(WAIT, stream.read_to_string(&mut response))
        .await
        .expect("the server did not respond; the header-line cap did not bound the read")
        .expect("read");
    assert!(read > 0, "expected a refusal response, got nothing");
    let ack: AckView = serde_json::from_str(response.trim()).expect("valid json ack");
    assert!(
        !ack.ok,
        "an oversized, unterminated header line must be refused"
    );
    assert!(
        ack.error.as_deref().unwrap_or_default().contains("exceeds"),
        "expected the length-cap refusal specifically, got {:?}",
        ack.error
    );
}
// Property: the header line is bounded independently of the client ever
// sending a newline or closing. `read_header` now has three independent
// guards against this — the `reader.take(MAX_HEADER_BYTES + 1)` wrapper,
// the `line.len() as u64 > MAX_HEADER_BYTES` check inside the loop, and (added later) the `Instant::now() >= deadline` check using
// `StageConfig::connection_deadline` (30s in production). Mutation
// (performed and reverted): widen the `take` cap to `u64::MAX` and drop the
// length check, leaving only the deadline guard. This does not hang
// forever — the third guard is real — but it does not respond within this
// test's own `WAIT` patience either, since the remaining guard's default is
// 30s: the outer `tokio::time::timeout`'s `Err(Elapsed)` fires and the
// `.expect(...)` panics. Recorded precisely rather than claiming a true
// infinite hang, since with three real guards in the current code a true
// hang requires removing all three, which was not separately re-verified
// after adding the deadline check (removing the first two already
// demonstrates the two "fast" guards are both load-bearing on their own,
// which is what this test exists to pin).

#[tokio::test]
async fn a_non_ascii_header_line_is_refused_as_invalid_utf8_not_mangled_into_invalid_json() {
    let server = start_server().await;
    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    // A lone continuation byte: not valid UTF-8 on its own, and not
    // representable at all if it were widened as Latin-1 into a `char` and
    // re-encoded — the earlier, buggy version of this function did exactly
    // that and reported "not valid JSON", which is not what actually went
    // wrong.
    let mut line = b"{\"verb\":\"stage\"".to_vec();
    line.push(0x80);
    line.push(b'\n');
    stream.write_all(&line).await.expect("write header");
    stream.shutdown().await.expect("shutdown write half");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    let ack: AckView = serde_json::from_str(response.trim()).expect("valid json ack");
    assert!(!ack.ok, "a non-UTF-8 header line must be refused");
    assert!(
        ack.error
            .as_deref()
            .unwrap_or_default()
            .contains("not valid UTF-8"),
        "expected the refusal to name the real problem (invalid UTF-8), not a downstream JSON \
         parse failure caused by mangling the bytes first: {:?}",
        ack.error
    );
}
// Property: a non-UTF-8 header byte is reported for what it is. Mutation:
// revert `read_header` to push each byte via `line.push(byte[0] as char)`
// into a `String` (Latin-1 widening) instead of collecting a `Vec<u8>` and
// validating it as UTF-8 once at the end. Run: the malformed byte is
// silently widened into a (wrong) `char`, `serde_json::from_str` then fails
// for an unrelated reason, and the refusal message says "not valid JSON"
// instead of "not valid UTF-8" — the `contains("not valid UTF-8")`
// assertion fails.

#[tokio::test]
async fn sweep_expired_stage_clears_only_a_stage_whose_expiry_has_actually_passed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    let bytes_path = dir.path().join("incoming.bundle");
    fs::write(&bytes_path, b"bundle-bytes").expect("write scratch bytes");
    store
        .record_stage(
            StagedMeta {
                request_id: "expiry-test".to_string(),
                sha256: "a".repeat(64),
                targets: vec![],
                staged_at: 1_000,
                expires_at: 2_000,
                provenance: String::new(),
                claimed_commit: None,
                claimed_summary: None,
            },
            &bytes_path,
        )
        .expect("record_stage");

    assert!(
        !sweep_expired_stage(&store, 1_999).unwrap(),
        "a stage not yet at its expiry must not be cleared"
    );
    assert!(
        store.pending().is_some(),
        "a still-live stage must still be pending after a sweep that found nothing expired"
    );

    assert!(
        sweep_expired_stage(&store, 2_000).unwrap(),
        "a stage exactly at its expiry (expires_at <= now) must be cleared"
    );
    assert!(
        store.pending().is_none(),
        "an expired stage must be gone after the sweep clears it"
    );

    // Idempotent: sweeping again with nothing pending reports `false`,
    // never an error.
    assert!(!sweep_expired_stage(&store, 2_000).unwrap());
}
// Property: the expiry boundary is inclusive (`expires_at <= now`), and the
// sweep never clears a stage still inside its window. Mutation: in
// `sweep_expired_stage`, change `meta.expires_at <= now_ms` to
// `meta.expires_at < now_ms` (strict). Run: the second assertion block
// above (`now = 2_000`, exactly `expires_at`) finds `sweep_expired_stage`
// returning `false` instead of `true`, and `store.pending().is_none()`
// fails because the stage was never cleared. Reverted after confirming the
// failure. Note: this pure function is *not* what the live daemon's
// background sweep task actually runs any more (that is `sweep_due`,
// tracking a monotonic deadline — see `stage.rs`'s module doc and its
// in-module `sweep_due_*` tests); this test still covers
// `sweep_expired_stage` as an independently useful, stateless utility.

#[tokio::test]
async fn the_real_background_sweep_task_clears_an_expired_stage_through_the_live_socket() {
    // Distinct from `sweep_expired_stage_clears_only_a_stage_whose_expiry_has_actually_passed`
    // above (a pure function, called directly, no server involved) and from
    // `stage.rs`'s own in-module `sweep_due_*` tests (call `sweep_due`
    // directly against a hand-built `Shared`): this test reaches the actual
    // `tokio::spawn`ed sweep loop inside `serve_stage_with_config`, through
    // a real `stage.sock` connection, with nothing hand-constructed or
    // called directly. Short `sweep_interval` and `stage_expiry_ms` (not
    // production's 30s/15min) are what make this affordable in a test.
    let config = StageConfig {
        sweep_interval: Duration::from_millis(50),
        stage_expiry_ms: 100,
        ..StageConfig::default()
    };
    let server = start_server_with_config(config).await;

    let ack = stage(&server.socket, &valid_bundle_bytes("expires-fast")).await;
    assert!(ack.ok, "stage should succeed: {ack:?}");
    assert!(
        !server.staged_metas().is_empty(),
        "the stage must be pending immediately after it lands"
    );

    let server = &server;
    wait_async(
        "the spawned sweep to clear the expired stage",
        || async move { Ok(server.staged_metas().is_empty().then_some(())) },
    )
    .await;
}
// Property: `serve_stage_with_config`'s spawned background task is
// actually running and actually reaches a real pending stage's expiry.
// Mutation: in `serve_stage_with_config`, delete the whole `tokio::spawn(
// async move { ... sweep_due ... })` block. Run: `staged_metas()` never
// becomes empty and this test's wait expires.
// This is the coverage the round's review named as entirely missing: no
// prior test in this file reached the spawned task, `SWEEP_INTERVAL`, or
// the gate-held wrapper at all.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bounded_pool_of_silent_connections_does_not_wedge_the_daemon() {
    // Reproduces the exact shape a review measured against the pre-fix
    // code: connections that connect and send nothing, exhausting a small
    // blocking-thread pool, after which an ordinary `cancel` got no answer
    // within 5s. `io_timeout`/`connection_deadline` are shortened so this
    // test does not need to wait production-scale durations to prove the
    // pool's slots are reclaimed rather than held forever.
    let config = StageConfig {
        io_timeout: Duration::from_millis(150),
        connection_deadline: Duration::from_millis(300),
        max_concurrent_connections: 2,
        ..StageConfig::default()
    };
    let server = start_server_with_config(config).await;

    // Two silent connections: connect, send nothing, hold the socket open
    // from the client's side far longer than the server's own deadline.
    let mut silent = Vec::new();
    for _ in 0..2 {
        silent.push(UnixStream::connect(&server.socket).await.expect("connect"));
    }
    // Let the server actually accept and start handling both before the
    // third connection below competes for a permit.
    window_async(Duration::from_millis(50), "the server takes both permits").await;

    // An honest cancel, issued while both silent connections are still
    // open. Before this fix, with the pool exhausted and no per-connection
    // deadline, this would hang forever; the server's own timeouts must
    // reclaim the silent connections' pool slots regardless of what their
    // client side does.
    let ack = tokio::time::timeout(WAIT, cancel(&server.socket, None))
        .await
        .expect(
            "an honest cancel must complete promptly once the pool's slots are reclaimed \
             — this is exactly the wedge a stalled connection used to cause: this call used to have no bound at all",
        );

    assert!(ack.ok, "cancel with nothing pending must succeed: {ack:?}");
    assert_eq!(ack.cleared, Some(false));

    drop(silent);
}
// Property: a bounded number of silent connections cannot wedge the daemon
// indefinitely — every connection's pool slot is reclaimed within
// `connection_deadline` regardless of what its client does. This is the
// direct regression test for that wedge. Mutation (performed and reverted): remove
// `stream.set_read_timeout(...)` / `set_write_timeout(...)` in
// `handle_connection_blocking`, and the `Instant::now() >= deadline` check
// inside `read_header`'s loop (the only one of the three read-path guards
// a silent, header-less connection ever reaches — `TeeToFile::read`'s own
// deadline check is never exercised by this specific fixture, since a
// silent connection never gets past the header). Run: this test's own
// inner `WAIT` bound around the honest `cancel` elapses —
// `Elapsed(())` — and the `.expect(...)` panics, reproducing the exact
// wedge described above (an ordinary `cancel`, unrelated to the two silent
// connections, getting no answer). Reverted after confirming the failure.

#[tokio::test]
async fn a_stale_scratch_file_is_swept_at_startup_and_a_fresh_one_is_left_alone() {
    let scratch_dir = std::env::temp_dir();
    let stale = scratch_dir.join("tunel-updated-stage-0000000000000000000000000000stale.incoming");
    let fresh = scratch_dir.join("tunel-updated-stage-0000000000000000000000000000fresh.incoming");
    fs::write(&stale, b"leftover from a previous run").unwrap();
    fs::write(&fresh, b"not actually stale").unwrap();
    // Backdate the "stale" file well past `SCRATCH_STALE_AGE` (5 minutes);
    // leave "fresh" at its real just-now mtime.
    let old = std::time::SystemTime::now() - Duration::from_secs(600);
    fs::File::open(&stale).unwrap().set_modified(old).unwrap();

    tunel_updated::stage::sweep_stale_scratch_files();

    assert!(
        !stale.exists(),
        "a scratch file older than the stale-age threshold must be removed at startup"
    );
    assert!(
        fresh.exists(),
        "a scratch file younger than the threshold must be left alone — sweeping it could \
         delete a connection this (or another concurrently running, in this shared-tempdir \
         test process) server is still actively serving"
    );
    let _ = fs::remove_file(&fresh);
}
// Property: only scratch files old enough to be certainly orphaned are
// removed; a fresh one (which could belong to an in-flight upload,
// including one in a sibling test sharing this same system temp
// directory) is left alone. Mutation: in `sweep_stale_scratch_files`,
// remove the `is_stale` age check and delete every matching file
// unconditionally. Run: the `fresh.exists()` assertion fails.

#[tokio::test]
async fn an_early_refusal_still_delivers_its_ack_instead_of_a_connection_reset() {
    // Reproduces the exact shape measured against a real daemon and a real
    // oversized `bin/tunneld`: `bundle::validate_bundle` refuses as soon as
    // it sees the first entry's own header -- here, a path outside the
    // allowlist, refused even faster than an oversized entry since there is
    // no content to drain at all -- while the caller is still sending many
    // more megabytes it will never need to. Before this fix, the server
    // wrote its ack and immediately dropped the connection with that
    // trailing data still unread; Linux answers a `close` with unread input
    // still queued by sending `RST`, which discards the server's own
    // just-written, not-yet-delivered ack along with it -- the caller saw a
    // bare connection reset, never the reason inside it.
    let server = start_server().await;

    let bad_first_entry = tar_header("etc/passwd", 0, b'0').to_vec();
    // 8 MiB: comfortably larger than any local AF_UNIX socket buffer, so
    // this write cannot complete until *something* keeps reading it --
    // which, pre-fix, nothing ever does again once the server refuses.
    let filler = vec![0xABu8; 8 * 1024 * 1024];

    let stream = UnixStream::connect(&server.socket).await.expect("connect");
    let (mut read_half, mut write_half) = stream.into_split();

    let writer = tokio::spawn(async move {
        write_half
            .write_all(b"{\"verb\":\"stage\"}\n")
            .await
            .expect("write header");
        write_half
            .write_all(&bad_first_entry)
            .await
            .expect("write the one bad entry's header");
        // Best-effort: the server refuses long before this finishes, so a
        // broken pipe here (post-fix, once the server's own drain has
        // absorbed what it will and moved on) is an expected outcome, not
        // a test failure -- what this test actually checks is the read
        // side, below.
        let _ = write_half.write_all(&filler).await;
    });

    let mut response = String::new();
    let read = tokio::time::timeout(WAIT, read_half.read_to_string(&mut response))
        .await
        .expect("must not hang");
    assert!(
        read.is_ok(),
        "expected the ack to be delivered cleanly (a shutdown-then-EOF), not a connection \
         reset: {read:?}"
    );
    assert!(
        !response.trim().is_empty(),
        "expected a non-empty ack line, got {response:?}"
    );
    let ack: AckView = serde_json::from_str(response.trim())
        .unwrap_or_else(|e| panic!("expected a complete, parseable ack, got {response:?}: {e}"));
    assert!(!ack.ok, "the disallowed path must be refused");
    assert!(
        ack.error
            .as_deref()
            .unwrap_or_default()
            .contains("outside the allowed layout"),
        "expected the real refusal reason to survive, not just an empty or truncated ack: {:?}",
        ack.error
    );

    let _ = tokio::time::timeout(WAIT, writer).await;
}
// Property: a refusal decided before the caller has finished sending still
// delivers a complete, readable ack rather than racing a `close` against
// the caller's own still-queued input. Mutation (performed and reverted;
// see the task report): in `handle_connection_blocking`, remove the
// `writer.shutdown(...)` / `drain_to_deadline(...)` pair after `write_ack`,
// restoring the old "write, then just return" behaviour. Run: the read
// above either errors outright (`ConnectionReset`) or returns an empty /
// truncated response, so `read.is_ok()` or the non-empty-response
// assertion fails before the JSON is ever parsed.

#[tokio::test]
async fn a_second_stage_is_refused_by_the_pending_precheck_before_reading_any_body() {
    let server = start_server().await;
    let first = stage(&server.socket, &valid_bundle_bytes("precheck-first")).await;
    assert!(first.ok);

    // Only the header, then close the write half immediately -- no bundle
    // body at all. If the refusal comes from the occupancy pre-check
    // (before this connection ever reads a byte of body), the response is
    // "already pending" regardless of the body being empty. If the
    // pre-check were removed, the code would fall through to
    // `bundle::validate_bundle` against zero bytes, which fails for an
    // entirely different reason (an empty archive), not "pending" -- so the
    // wording pins which path actually ran, not just whether one did.
    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    stream
        .write_all(b"{\"verb\":\"stage\"}\n")
        .await
        .expect("write header");
    stream.shutdown().await.expect("shutdown write half");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    let ack: AckView = serde_json::from_str(response.trim()).expect("valid json ack");

    assert!(
        !ack.ok,
        "a second stage while one is pending must be refused: {ack:?}"
    );
    assert!(
        ack.error.as_deref().unwrap_or_default().contains("pending"),
        "expected the occupancy pre-check's refusal specifically, not a bundle-parse failure \
         against an empty body: {:?}",
        ack.error
    );

    let metas = server.staged_metas();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].request_id, first.request_id.unwrap());
}
// Property: a caller that cannot possibly win the pending slot is refused
// before it streams anything at all, not only after. Mutation (performed
// and reverted; see the task report): in `do_stage`, remove the
// `if shared.store.pending().is_some() { anyhow::bail!(...) }` pre-check at
// the top. Run: with no body sent at all, `bundle::validate_bundle` is
// reached against zero bytes and refuses as an empty/invalid archive
// instead -- the error no longer contains "pending", and the second
// assertion fails.

#[test]
fn default_config_caps_concurrent_connections_at_two() {
    // A plain regression pin, not a socket test: the round that measured
    // four concurrent stagers holding up to 2 GiB of tmpfs scratch chose
    // two as the replacement (the honest workload is one stager; a second
    // slot is enough for a `cancel` to reach the daemon without waiting
    // behind a whole upload) -- this exists so a later change back toward
    // four does not slip through unnoticed.
    assert_eq!(
        StageConfig::default().max_concurrent_connections,
        2,
        "MAX_CONCURRENT_CONNECTIONS changed; update this pin deliberately if that was intended, \
         and re-check the tmpfs-scratch reasoning in stage.rs's own doc comment on the constant"
    );
}
