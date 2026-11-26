//! A deploy stops one daemon and starts another. Startup must prune channels
//! already over the cap, including inactive ones that may never receive another
//! append. Shutdown must finish queued evictions so stopping cannot leave a
//! channel over its cap.

use proto::frame::{Frame, PROTO_V};
use proto::testing::{wait, wait_past, window, PROCESS_START};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::ChildLauncher;

/// Set `trace_cap_bytes` to the shipped default here so startup tests exercise
/// that default unless they explicitly override it.
fn setup(dir: &Path) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        // Leave the socket unbound so the daemon's dial loop retries without
        // requiring a tunnel fixture.
        tunnel_socket: dir.join("cp.sock"),
        resident_bin: PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
        claude_bin: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into(),
        codex_bin: "codex".to_string(),
        allowed_tools: None,
        heartbeat_ms: 10_000,
        browse_root: None,
        preview_socket: None,
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

fn line(seq: u64, text: &str) -> String {
    serde_json::to_string(&Frame {
        v: PROTO_V,
        channel: "control".to_string(),
        model_id: None,
        seq,
        ts: 7,
        kind: "trace".to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({ "text": text })),
        blob_ref: None,
        part: None,
        parts: None,
    })
    .expect("a frame serializes")
}

/// The helper bounds the seed independently of the store's cap. A fixture that
/// writes until eviction occurs could fill the disk when eviction is broken.
/// The final record may extend the file slightly beyond `bytes`.
fn seed_control(store_dir: &Path, bytes: u64) -> PathBuf {
    std::fs::create_dir_all(store_dir).expect("a store directory");
    let path = store_dir.join("control.jsonl");
    let mut fh = std::fs::File::create(&path).expect("the control channel");
    let mut written = 0u64;
    let mut seq = 1u64;
    while written < bytes {
        let l = line(seq, &format!("seeded-record-{seq:08}"));
        writeln!(fh, "{l}").expect("a seeded record");
        written += l.len() as u64 + 1;
        seq += 1;
    }
    fh.flush().expect("the seed reaches disk");
    path
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Eviction preserves the newest sequence, so only an append changes this
/// value in these fixtures.
fn last_seq(path: &Path) -> u64 {
    let text = std::fs::read_to_string(path).expect("a channel file");
    let last = text.lines().last().expect("a record");
    serde_json::from_str::<Frame>(last)
        .expect("a record parses")
        .seq
}

/// Kill and reap on every exit path so a hung daemon cannot outlive the test.
/// Print its log when the test panics.
struct Daemon {
    child: std::process::Child,
    log: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            eprintln!("the control plane's log said:\n{log}");
        }
    }
}

/// Lowering `trace_cap_bytes` and restarting must reclaim existing channels
/// even when a stopped resident will never append another record.
#[test]
fn starting_the_daemon_brings_a_channel_that_is_already_over_the_cap_down() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let control = seed_control(&store_dir, 40_000);
    let seeded = size_of(&control);
    let seeded_last = last_seq(&control);
    assert!(
        seeded > 20_000,
        "the seed was not over the cap, so nothing would ever be asked for"
    );

    let mut cfg = setup(dir.path());
    cfg.trace_cap_bytes = 20_000;
    let cp = Cp::new(cfg, Arc::new(ChildLauncher::default())).unwrap();

    // Startup queues eviction on a separate thread.
    wait("the oversized channel to come down to its floor", || {
        Ok((size_of(&control) <= 10_000).then_some(()))
    });
    assert!(
        size_of(&control) > 0,
        "the channel was emptied rather than evicted to its floor"
    );

    // The daemon loops are not running, so unchanged sequence bounds show
    // that startup pruning, rather than an append, reduced the file.
    assert_eq!(
        last_seq(&control),
        seeded_last,
        "a record was appended, so this says nothing about what a start does"
    );
    drop(cp);
}

/// The store does not prune in `TraceStore::open`: one-shot commands also open
/// it, but the per-channel mutex is process-local. Their rewrites could race
/// daemon appends and silently discard writes to the replaced inode.
#[test]
fn a_one_shot_command_prunes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let control = seed_control(&store_dir, 40_000);
    let seeded = size_of(&control);

    let mut cfg = setup(dir.path());
    cfg.trace_cap_bytes = 20_000;
    let cp = Cp::open(cfg, Arc::new(ChildLauncher::default())).unwrap();

    // The same fixture's prune was observed to finish in milliseconds in
    // `starting_the_daemon_brings_a_channel_that_is_already_over_the_cap_down`.
    // Observe for a second so an incorrectly scheduled prune could finish.
    window(Duration::from_millis(1_000), "a prune would have finished");
    assert_eq!(
        size_of(&control),
        seeded,
        "a one-shot command rewrote a channel file a running daemon may be appending to"
    );
    drop(cp);
}

/// The test uses the real binary and SIGTERM to test shutdown's eviction drain.
/// An in-process `close()` call cannot verify the signal path systemd invokes.
/// The test crosses the cap with the daemon's heartbeat so its own queue,
/// rather than a test-owned store's queue, contains the eviction.
#[test]
fn a_queued_eviction_is_finished_when_the_daemon_is_asked_to_stop() {
    // Use a large, independently bounded seed just below the cap. The
    // daemon's heartbeat crosses it, and the rewrite is large enough to
    // allow SIGTERM during eviction.
    const CAP: u64 = 8 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let control = seed_control(&store_dir, CAP - 4_096);
    assert!(
        size_of(&control) < CAP,
        "the seed is already over the cap, so the daemon's own append is not what crosses it"
    );

    let cfg_path = dir.path().join("cp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "registry_path = {0:?}\nstore_dir = {1:?}\nadapter_socket = {2:?}\n\
             tunnel_socket = {3:?}\nresident_bin = {4:?}\nheartbeat_ms = 100\n\
             trace_cap_bytes = {5}\n",
            dir.path().join("registry.json"),
            store_dir,
            dir.path().join("adapter.sock"),
            dir.path().join("cp.sock"),
            PathBuf::from(env!("CARGO_BIN_EXE_tunel-resident")),
            CAP,
        ),
    )
    .unwrap();

    let log = dir.path().join("serve.log");
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_tunel-cp"))
        .arg("--config")
        .arg(&cfg_path)
        .arg("--no-systemd")
        .arg("serve")
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .expect("the control plane binary starts");
    let mut daemon = Daemon { child, log };
    let pid = daemon.child.id() as i32;

    // Observe an append over the cap, then signal shutdown during the
    // eviction window that a deploy may encounter.
    wait_past(
        PROCESS_START,
        "the daemon to append past the ceiling",
        || {
            if let Some(status) = daemon.child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!("the daemon exited first: {status}"));
            }
            Ok((size_of(&control) > CAP).then_some(()))
        },
    );
    let over = size_of(&control);
    assert!(unsafe { libc::kill(pid, libc::SIGTERM) } == 0, "SIGTERM");

    let status = wait_past(
        PROCESS_START,
        "the control plane to exit after SIGTERM",
        || daemon.child.try_wait().map_err(|e| e.to_string()),
    );

    let settled = size_of(&control);
    assert!(
        settled <= CAP / 2 + 65_536,
        "the eviction queued when the daemon was signalled never ran: the channel was {over} \
         bytes over a cap of {CAP} when SIGTERM was sent and is {settled} now (exit: {status:?})"
    );
    assert!(
        settled > 0,
        "the channel was emptied rather than evicted to its floor"
    );
}
