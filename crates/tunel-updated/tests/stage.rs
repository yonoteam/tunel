//! Socket-level tests cover cooperative and hostile clients, with a separate
//! server and on-disk `Store` per test. A client sends a JSON header line and
//! an optional raw bundle stream, and receives one JSON response line. See
//! `crates/tunel-updated/src/stage.rs`'s module doc for the wire shape. Custom
//! `StageConfig` values shorten expiry and connection deadlines.
//!
//! Read staged files directly while the server runs. Opening a second `Store`
//! on the same directory would block on the live store's `flock`.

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

fn tar_entry(builder: &mut tar::Builder<Vec<u8>>, path: &str, content: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, path, content).unwrap();
}

/// Changing `seed` varies the bundle content and hash without changing its
/// layout. Request ids are generated independently of the bundle hash.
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

// Construct the inconsistent declared sizes directly because `tar::Builder`
// refuses to write them.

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

/// The POSIX record length in `"<len> key=value\n"` includes its own decimal
/// digits.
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

/// The ustar header declares zero bytes, and the preceding PAX record
/// overrides it with five. The supplied content may be longer, but `tar`
/// bounds the entry reader to five bytes and treats the remainder as padding.
/// The socket test checks that staging reports that bounded size.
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
    // The configurable entry point without a gate is crate-private to prevent
    // production callers from bypassing cross-socket serialization. These
    // tests do not connect to `card.sock`, so the public entry point can use
    // a separate gate for each test server.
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

    /// Read metadata directly to avoid blocking on the live server's store
    /// lock.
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

    fn staged_bundle_bytes(&self, request_id: &str) -> Option<Vec<u8>> {
        fs::read(self.staged_dir().join(format!("{request_id}.bundle"))).ok()
    }

    fn staged_bundle_mode(&self, request_id: &str) -> Option<u32> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(self.staged_dir().join(format!("{request_id}.bundle")))
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    }
}

/// Mirror the private `StageAck` fields and serde defaults without making the
/// production response type public.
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

    // Hashing and quarantine happen in one pass. Check the stored bytes as
    // well as the response to detect divergence between them.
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
// Observed mutation: replacing `StageAck::staged`'s reported hash with a fixed
// string failed the independent hash assertion. With the real implementation,
// the stored-byte and mode assertions passed with 5120 bytes sent and
// quarantined byte for byte at mode `0600`.

#[tokio::test]
async fn second_stage_while_pending_is_refused_and_first_request_id_is_unchanged() {
    let server = start_server().await;

    let first = stage(&server.socket, &valid_bundle_bytes("first")).await;
    assert!(first.ok, "first stage should succeed: {first:?}");
    let first_id = first.request_id.expect("request_id on success");

    let second = stage(&server.socket, &valid_bundle_bytes("second")).await;

    // Check disk state before the response status so an incorrect response
    // cannot prevent the independent occupancy and identity checks from
    // running.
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
// Observed mutation: removing `any_pending_meta_exists` in
// `Store::record_stage` left two metadata files, failing the count assertion
// independently of the response. Each upload gets a random id, so the second
// file does not overwrite the first.

#[tokio::test]
async fn reconnecting_and_restaging_identical_bytes_is_still_refused_while_pending() {
    let server = start_server().await;
    let bytes = valid_bundle_bytes("replay-me");

    let first = stage(&server.socket, &bytes).await;
    assert!(first.ok, "first stage should succeed: {first:?}");
    let first_id = first.request_id.expect("request_id on success");

    // Re-upload the identical stream over a fresh connection to test request
    // replay rather than reuse of a captured response.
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
// Observed mutation: removing `Store::record_stage`'s
// `any_pending_meta_exists` guard accepted the replay and wrote a second
// metadata file. The recorded run reported `replay.ok == true` and a failed
// `metas.len() == 1` assertion.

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
// Observed mutation: removing `shared.gate.lock()` around `record_stage` in
// `do_stage` let both callers read an empty slot and write separate metadata
// files, with two `ok:true` responses. Two metadata files make
// `Store::pending()` return `None` because the stage is ambiguous.
//
// The race depends on OS-thread scheduling. The mutation failed all five
// isolated runs with four workers, and the guarded version passed all five.
// Those runs do not guarantee that every future run will expose the race.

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
// Observed mutation: skipping `handle_cancel`'s `clear_pending` call while
// returning `StageAck::cancelled(true)` failed the disk-state assertion. The
// recorded run also reported that the following stage was refused, failing
// `assert!(second.ok, ...)`. The acknowledgement alone cannot establish that
// cancellation freed the slot.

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
// With no pending stage, there is no request identity to protect. An absent
// `request_id` must not cause a refusal in this case.
// Observed mutation: moving `handle_cancel`'s `None` request-id refusal ahead
// of its no-pending return made `cancelled.ok` false, failing the assertion.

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
// Cancellation must match the pending id so an unrelated caller cannot clear
// a card already displayed to the operator.
// Observed mutation: dropping `id == meta.request_id` in `handle_cancel`
// treated any `Some(_)` as a match and made `wrong.ok` true.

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
// Observed mutation: treating `None` as a match in `handle_cancel` cleared
// the pending stage and returned `ok:true` and `cleared:true`. The recorded
// run reported that the final assertions failed. An id-less caller could
// clear a displayed card.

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
// The header accepts `request_id` for cancellation, but `do_stage` does not
// receive the header. Observed mutation: passing the header through and
// accepting its id made this test's `assert_ne!` fail with the supplied id.
// Keeping the header out of `do_stage` prevents that input from influencing
// id generation.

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
// Reject unknown fields rather than silently accepting a field that a future
// schema might interpret. Observed mutation: removing `deny_unknown_fields`
// accepted this header and its valid bundle, failing the refusal assertion.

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
// The refusal prefix distinguishes a bundle validation error from other
// refusals. This test does not detect leaked scratch files: omitting scratch
// cleanup still lets the next stage succeed because each scratch name is
// random and a scratch file does not occupy the pending slot.
// Observed mutations: removing the prefix failed the reason assertion, while
// `bad.ok` remained `false`. Skipping scratch cleanup in `do_stage`'s
// `Err(err)` arm of `parsed` left `good.ok` passing.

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
        // Cut inside an entry, rather than at a 512-byte boundary. The `tar`
        // reader accepts an archive missing its end marker when the stream
        // ends between complete entries. A direct validation probe accepted
        // that shape in all ten runs. A mid-entry cut must fail as truncated
        // content.
        stream
            .write_all(&full[..1300])
            .await
            .expect("write partial body");
    }

    // Validation failure never calls `record_stage`, so there is no
    // occupied-then-cleared transition to await. Allow the asynchronous close
    // and blocking-task teardown to finish before checking disk state.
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
// The error path has no `BundleManifest` to pass to `record_stage`. Its
// constructor is private to bundle validation. In `do_stage`'s `Err(err)`
// arm of `parsed`, a mutation that tried to call `Store::record_stage` with a
// placeholder manifest after validation failure failed compilation.

#[tokio::test]
async fn a_bundle_that_understates_its_own_declared_size_is_measured_by_its_true_bounded_size() {
    // The `tar` entry reader uses the PAX size, five bytes, rather than the
    // ustar size, zero. The extra physical bytes are padding, or cause
    // parsing to fail if misaligned. This test checks that staging reports
    // the validated entry's bounded size. It cannot test reading beyond that
    // format boundary.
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
// Staging reports `BundleManifest::targets()` rather than reparsing raw PAX
// or ustar sizes. A mutation that supplies independent target sizes would
// require changing bundle validation or its private manifest constructor
// (predicted, not run).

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
// Observed mutation: returning no pid or uid from `read_peer_identity` failed
// the second and fourth assertions. The provenance became "unknown (no peer
// pid reported); peer uid unknown; best-effort, unauthenticated". This
// exercises `SO_PEERCRED` in the socket accept path, beyond the cgroup
// string-classification unit tests.

#[tokio::test]
async fn an_unterminated_header_line_is_refused_rather_than_hanging_forever() {
    let server = start_server().await;
    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    // Keep the write half open without a newline. The read cap must refuse
    // the header without waiting for EOF. Root headers may contain an
    // argument list up to `MAX_ROOT_HEADER_BYTES`. Stage and cancel headers
    // also have the smaller `MAX_HEADER_BYTES` limit after parsing.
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
// The header reader has a `take(MAX_ROOT_HEADER_BYTES + 1)` bound, a length
// check, and a connection deadline. Observed mutation: widening the read cap
// to `u64::MAX` and removing the length check caused this test's outer `WAIT`
// timeout to return `Err(Elapsed)`, and `.expect(...)` panicked. The remaining
// production deadline still bounds the read, so that mutation does not
// demonstrate an infinite hang.

#[tokio::test]
async fn a_non_ascii_header_line_is_refused_as_invalid_utf8_not_mangled_into_invalid_json() {
    let server = start_server().await;
    let mut stream = UnixStream::connect(&server.socket).await.expect("connect");
    // A lone continuation byte is invalid UTF-8. Widening it as Latin-1 to a
    // `char` before JSON parsing would misreport the failure as invalid JSON.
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
// Observed mutation: widening each byte to a `char` in `read_header` instead
// of validating UTF-8 reported invalid JSON and failed the UTF-8 diagnostic
// assertion.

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

    assert!(!sweep_expired_stage(&store, 2_000).unwrap());
}
// Observed mutation: changing `sweep_expired_stage`'s inclusive comparison to
// `<` returned `false` instead of `true` at `now = 2_000`, exactly the expiry.
// The recorded run also reported that `store.pending().is_none()` failed
// because the stage had not been cleared. This utility is separate from the
// live daemon's `sweep_due`, which uses a monotonic deadline.

#[tokio::test]
async fn the_real_background_sweep_task_clears_an_expired_stage_through_the_live_socket() {
    // Exercise the spawned sweep loop through the socket. Direct calls to
    // `sweep_expired_stage` or `sweep_due` do not establish that the
    // background task runs. Short expiry and sweep intervals keep this test
    // bounded.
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
// Observed mutation: removing the spawned `sweep_due` loop made the wait for
// metadata removal expire.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bounded_pool_of_silent_connections_does_not_wedge_the_daemon() {
    // Silent connections can exhaust the blocking pool and prevent an
    // unrelated cancel from receiving a response. This scenario produced no
    // cancel response within five seconds without per-connection bounds.
    // Short test timeouts check that the server reclaims the permits.
    let config = StageConfig {
        io_timeout: Duration::from_millis(150),
        connection_deadline: Duration::from_millis(300),
        max_concurrent_connections: 2,
        ..StageConfig::default()
    };
    let server = start_server_with_config(config).await;

    // Keep both client sockets open after the server's connection deadlines
    // to ensure the server releases permits without client cooperation.
    let mut silent = Vec::new();
    for _ in 0..2 {
        silent.push(UnixStream::connect(&server.socket).await.expect("connect"));
    }
    // Allow the server to acquire both permits before the cancel competes for
    // one.
    window_async(Duration::from_millis(50), "the server takes both permits").await;

    // The cancel must complete while the silent clients remain connected.
    // Without connection bounds, the exhausted pool cannot serve it.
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
// Observed mutation: removing socket I/O timeouts and the header deadline
// caused the cancel to exceed `WAIT`. A silent client never reaches the body
// reader's separate deadline, so that guard cannot release its permit.

#[tokio::test]
async fn a_stale_scratch_file_is_swept_at_startup_and_a_fresh_one_is_left_alone() {
    let scratch_dir = std::env::temp_dir();
    let stale = scratch_dir.join("tunel-updated-stage-0000000000000000000000000000stale.incoming");
    let fresh = scratch_dir.join("tunel-updated-stage-0000000000000000000000000000fresh.incoming");
    fs::write(&stale, b"leftover from a previous run").unwrap();
    fs::write(&fresh, b"not actually stale").unwrap();
    // Backdate only the stale file beyond `SCRATCH_STALE_AGE`. A fresh file
    // may belong to another active upload sharing the temporary directory.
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
// Observed mutation: removing `sweep_stale_scratch_files`' age check deleted
// the fresh file too, failing its existence assertion. A matching scratch
// name alone does not establish that an upload has been abandoned.

#[tokio::test]
async fn an_early_refusal_still_delivers_its_ack_instead_of_a_connection_reset() {
    // Refuse the first entry while the client is still uploading. Closing a
    // socket with unread input can send a reset and discard the just-written
    // acknowledgement. This reproduces the refusal-delivery failure observed
    // with a real oversized binary, using a disallowed path to trigger
    // refusal before reading entry content.
    let server = start_server().await;

    let bad_first_entry = tar_header("etc/passwd", 0, b'0').to_vec();
    // Eight MiB exceeds the local AF_UNIX socket buffer. Completing the write
    // requires the server to keep reading after refusal.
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
        // A broken pipe is expected if the server stops draining before the
        // upload finishes. The response read, rather than this write,
        // determines whether the refusal was delivered.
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
// Observed mutation: removing write-half shutdown and draining after
// `write_ack` produced `ConnectionReset` or an empty or truncated response.
// The `read.is_ok()` or nonempty-response assertion failed before JSON parsing.

#[tokio::test]
async fn a_second_stage_is_refused_by_the_pending_precheck_before_reading_any_body() {
    let server = start_server().await;
    let first = stage(&server.socket, &valid_bundle_bytes("precheck-first")).await;
    assert!(first.ok);

    // Send no body so the reason identifies the refusal path. The occupancy
    // precheck reports a pending stage. Without that precheck, bundle
    // validation reports an empty archive instead.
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
// Observed mutation: removing `do_stage`'s pending precheck reached bundle
// validation with no body. The resulting archive refusal lacked `pending`,
// failing the reason assertion.

#[test]
fn default_config_caps_concurrent_connections_at_two() {
    // Four simultaneous uploads were measured using up to 2 GiB of tmpfs
    // scratch. One upload is the expected workload. A second slot lets a
    // cancel reach the daemon while an upload is in progress.
    assert_eq!(
        StageConfig::default().max_concurrent_connections,
        2,
        "MAX_CONCURRENT_CONNECTIONS changed; update this pin deliberately if that was intended, \
         and re-check the tmpfs-scratch reasoning in stage.rs's own doc comment on the constant"
    );
}
