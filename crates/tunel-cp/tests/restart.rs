//! What a restart does to a trace channel that is over its ceiling.
//!
//! Two halves of one guarantee, and neither alone is it: a channel already
//! over the cap when the daemon starts is brought down without waiting for an
//! append that may never come, and an eviction still queued when the daemon is
//! asked to stop is finished rather than dropped. A deploy is both of those at
//! once — one process is signalled and another starts — so a file left over
//! the ceiling by either route is the same defect from the operator's side.

use proto::frame::{Frame, PROTO_V};
use proto::testing::{wait, wait_past, window, PROCESS_START};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::ChildLauncher;

/// The config every control plane in this file is built from. A copy of
/// `tests/stop.rs`'s, for the same reason that one is a copy: a builder in the
/// library would put the shipped defaults out of reach of a test that means to
/// drive one of them.
fn setup(dir: &Path) -> CpConfig {
    CpConfig {
        registry_path: dir.join("registry.json"),
        store_dir: dir.join("store"),
        adapter_socket: dir.join("adapter.sock"),
        // Deliberately a path nothing has bound: the dial loop backs off and
        // retries for as long as the daemon lives, which is all these tests
        // need of it.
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

/// One line of a `control` channel file, as the store writes them.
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

/// Writes a `control` channel of about `bytes` bytes into a store directory
/// that need not exist yet.
///
/// **The size is the fixture's own, never the store's.** What is under test is
/// a ceiling, so a fixture that grew until something stopped it would be
/// measuring the feature with itself and would fill the disk on the build that
/// has the defect. This writes a fixed number of bytes and stops.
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

/// The sequence of the newest record in a channel file. An eviction never
/// drops the newest record, so this is what an append — and only an append —
/// moves.
fn last_seq(path: &Path) -> u64 {
    let text = std::fs::read_to_string(path).expect("a channel file");
    let last = text.lines().last().expect("a record");
    serde_json::from_str::<Frame>(last)
        .expect("a record parses")
        .seq
}

/// The control plane binary under test: killed and reaped however the test
/// ends, so a daemon that never exits fails the test rather than outliving it,
/// and its log printed if the test failed.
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

/// Lowering `trace_cap_bytes` and restarting is what this is for. Until it,
/// a channel came down only when it was next appended to — which for a
/// resident the same restart left stopped is never, so the operator's own
/// setting reached every trace but the ones already over it.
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

    // Eviction runs on its own thread, a moment after the start queued it.
    wait("the oversized channel to come down to its floor", || {
        Ok((size_of(&control) <= 10_000).then_some(()))
    });
    assert!(
        size_of(&control) > 0,
        "the channel was emptied rather than evicted to its floor"
    );

    // Nothing was appended. The daemon's loops are not running here, and that
    // is the point: what brought the file down was the start itself, not a
    // record arriving — which is the only thing that could before.
    assert_eq!(
        last_seq(&control),
        seeded_last,
        "a record was appended, so this says nothing about what a start does"
    );
    drop(cp);
}

/// The other half of the same rule, and the reason the prune is not in
/// `TraceStore::open`: every one-shot `tunel-cp start/handoff/resume/stop/tail`
/// opens a store too, in a process of its own. The per-channel lock that makes
/// a rewrite safe against a live writer is an in-process `Mutex`, so a rewrite
/// from a one-shot would race the running daemon's appends with nothing
/// between them — an append that had already opened the old inode would be
/// lost with no error anywhere.
#[test]
fn a_one_shot_command_prunes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let control = seed_control(&store_dir, 40_000);
    let seeded = size_of(&control);

    let mut cfg = setup(dir.path());
    cfg.trace_cap_bytes = 20_000;
    let cp = Cp::open(cfg, Arc::new(ChildLauncher::default())).unwrap();

    // Long enough that a prune would have finished: the same rewrite takes
    // milliseconds in the test above.
    window(Duration::from_millis(1_000), "a prune would have finished");
    assert_eq!(
        size_of(&control),
        seeded,
        "a one-shot command rewrote a channel file a running daemon may be appending to"
    );
    drop(cp);
}

/// The daemon's own drain, driven through the real binary and a real signal.
///
/// Nothing smaller can answer this. The queue, the eviction thread and the
/// signal disposition are all process-level state, so a test holding a `Cp` in
/// its own process is testing a `close()` call it made itself — not what
/// happens when systemd stops the unit, which is the only way this is ever
/// reached in production.
///
/// The append that overshoots the ceiling is the daemon's **own** heartbeat on
/// `control`: an append driven from outside would be this test's eviction to
/// wait for, and the queue that has to survive is the daemon's.
#[test]
fn a_queued_eviction_is_finished_when_the_daemon_is_asked_to_stop() {
    // A cap large enough that the rewrite it triggers takes long enough to be
    // interrupted, and a seed that stops just short of it so the daemon's own
    // first heartbeats are what cross the line. Both numbers are the
    // fixture's: nothing here grows until something stops it.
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

    // The instant the channel is over its ceiling, an eviction is queued and
    // the rewrite has begun. This is the window a restart lands in.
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
