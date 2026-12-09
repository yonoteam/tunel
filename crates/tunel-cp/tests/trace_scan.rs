//! Lifecycle operations must not scan a resident's trace while holding its
//! stop gate. Stops, resumes, handoffs, forgets, exits, shim loss and pending
//! mark drains share that gate, so work inside it delays remote Stop.
//!
//! A read of the store parses a whole channel whenever the channel has no
//! current offset index, as after a restart or an eviction. Even with channel
//! eviction, such a scan under the gate makes stop latency depend on retained
//! trace size. Seed and verify a substantial channel, then count store reads
//! with `range_reads` across each gate-holding operation. Require zero.
//! History and tail requests intentionally read ranges outside this gate
//! and are not exercised in these measurements.

use proto::testing::{wait, wait_past, PROCESS_START};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tunel_cp::daemon::{Cp, StopMode};
use tunel_cp::launcher::{
    unit_for, ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{self, CpBuilder};

/// Seed enough records to represent a substantial conversation. Assertions
/// count reads rather than elapsed time, so smaller fixtures would still
/// detect scans but would not demonstrate their whole-channel work.
const SEEDED_RECORDS: usize = 3_000;

/// The helper uses the store's percent-encoded filename mapping rather than
/// treating the slash in a channel name as a path separator.
fn channel_file(store_dir: &Path, channel: &str) -> PathBuf {
    TraceStore::open(store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// Append through the daemon's store so it remains the only sequence writer.
/// A second store handle could reuse cached sequences. Verify the seeded file
/// separately so an empty fixture cannot make the no-read assertions pass.
fn seed_conversation(cp: &Cp, model_id: &str) {
    for i in 0..SEEDED_RECORDS {
        testing::record_trace(
            cp,
            model_id,
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "text",
                        // Pad records so a whole-channel scan reads more than a few blocks.
                        "text": format!("record {i}: {}", "conversation ".repeat(16)),
                    }],
                },
            }),
        )
        .unwrap();
    }
}

/// Verify fixture size independently so missing seed writes cannot make
/// no-scan assertions pass over an empty channel.
fn assert_seeded(store_dir: &Path, model_id: &str) {
    let path = channel_file(store_dir, &format!("trace/{model_id}"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "the seeded channel {} could not be read: {e}",
            path.display()
        )
    });
    let lines = text.lines().count();
    assert!(
        lines >= SEEDED_RECORDS,
        "the conversation these tests measure against was not seeded: {} holds {lines} records, \
         wanted at least {SEEDED_RECORDS}",
        path.display(),
    );
    assert!(
        text.len() > 512 * 1024,
        "the seeded conversation is only {} bytes; a scan of it would cost nothing and this \
         test would no longer stand for anything",
        text.len(),
    );
}

fn start_one(cp: &Cp, dir: &Path) -> String {
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    cp.start_resident(&proj, &mandate, Some("x")).unwrap()
}

/// The test measures the complete `stop_resident` call, including the gate,
/// restart or stop declaration, launcher termination and confirmation, registry
/// write and stopped-mark drain. The test uses a real child resident for the
/// kill path.
#[test]
fn a_stop_reads_none_of_the_trace_however_long_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    // Bind the configured path without dialing it. No delivery assertions
    // need a collector, and an unread connected socket could fill and block.
    let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path())
        // Keep the harness live until Stop so the test reaches the kill path
        // instead of only confirming prior absence.
        .claude_bin(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/idle-claude.sh"
        ))
        .launcher(Arc::new(ChildLauncher::default()));
    let store_dir = builder.config().store_dir;
    let cp = builder.bind();

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = testing::serve_adapter(runner);
    });
    let id = start_one(&cp, dir.path());
    // Wait for the harness report so Stop cannot take the not-found path
    // before the resident starts.
    wait_past(
        PROCESS_START,
        "the resident to report itself running",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(())),
    );

    seed_conversation(&cp, &id);
    assert_seeded(&store_dir, &id);

    let before = testing::trace_range_reads(&cp);
    assert_eq!(
        before, 0,
        "nothing on the launch or trace-append path should have read a channel back"
    );

    assert_eq!(cp.stop_resident(&id, StopMode::Stop).unwrap(), "stopped");
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    assert_eq!(
        testing::trace_range_reads(&cp),
        before,
        "a stop read the resident's trace while holding its gate; a remote stop must not \
         queue behind the whole conversation, which is unbounded and grows"
    );

    // Shim-close processing takes the same gate on the adapter thread
    // after Stop returns. Wait for it before asserting that this additional
    // gate holder also performed no range reads.
    wait("the resident's shim to close after the kill", || {
        Ok((!testing::shim_is_connected(&cp, &id)).then_some(()))
    });
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "something on the shim-close path read the resident's trace under its gate"
    );

    testing::shutdown(&cp);
}

/// The tests use a launcher double for registry and trace operations so their
/// measurement boundaries do not depend on asynchronous process exits. The
/// double reports gone because this double starts no real units.
#[derive(Default)]
struct PretendsLauncher;

impl ResidentLauncher for PretendsLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// Check range-read counts after handoff, mark drain, pick-up, stop and
/// forget separately so a failure identifies the operation that scanned.
/// A launcher double keeps those boundaries independent of shim exit timing.
#[test]
fn no_lifecycle_path_reads_the_trace_it_holds_the_gate_for() {
    let dir = tempfile::tempdir().unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(PretendsLauncher));
    let cfg = builder.config();
    // Bind a daemon fixture because one-shot `open` refuses mark drains.
    // Otherwise a drain that did nothing would incorrectly satisfy this test.
    let cp = builder.bind();

    let model_id = "tunel-scan";
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: dir.path().join("proj"),
            mandate_path: dir.path().join("proj/agents/mandate.md"),
            // Provide a resumable session so handoff and pick-up can execute.
            session_id: Some("sess-scan".to_string()),
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: 0,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
    drop(registry);

    seed_conversation(&cp, model_id);
    assert_seeded(&cfg.store_dir, model_id);
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "nothing on the trace-append path should have read a channel back"
    );

    let resume_line = cp.handoff(model_id).unwrap();
    assert_eq!(resume_line, "claude --resume sess-scan");
    assert_eq!(
        cp.registry_state(model_id).unwrap(),
        ResidentState::HandedOff
    );
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "a handoff read the trace under the gate"
    );

    // Drain the pending handoff mark under the lifecycle gate. Its
    // transition boundary must be available without scanning the trace.
    testing::drain_marks_for(&cp, model_id);
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "the mark drain read the trace under the gate"
    );

    assert_eq!(
        testing::resume_resident(&cp, model_id, None).unwrap(),
        "resumed"
    );
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "a pick-up read the trace under the gate"
    );

    assert_eq!(
        cp.stop_resident(model_id, StopMode::Stop).unwrap(),
        "stopped"
    );
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "a stop read the trace under the gate"
    );

    // Forget last because it irreversibly deletes the channel used by
    // the preceding measurements. Its gate prevents concurrent lifecycle changes.
    assert_eq!(
        testing::forget_resident(&cp, model_id).unwrap(),
        "forgotten"
    );
    assert!(
        !channel_file(&cfg.store_dir, &format!("trace/{model_id}")).exists(),
        "the forget did not remove the channel it was measured against"
    );
    assert_eq!(
        testing::trace_range_reads(&cp),
        0,
        "a forget read the trace under the gate before deleting it"
    );

    testing::shutdown(&cp);
}
