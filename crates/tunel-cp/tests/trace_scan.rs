//! No lifecycle path reads a resident's trace while holding that resident's
//! stop gate.
//!
//! The gate serialises everything that can change one resident's state: a
//! stop, a resume, a handoff, a forget, a clean exit, a lost shim, and the
//! drain that pays what a transition owed the trace. A remote stop is the one
//! thing in this product that has to work when a harness is wedged, so
//! whatever a stop queues behind is part of how long it takes to arrive.
//!
//! `TraceStore::range` reads a channel's whole file. A trace channel has no
//! size limit and is never pruned, so a single call is unbounded work whose
//! cost is the length of the conversation — and a scan of it under the gate
//! made the stop path slower the longer the operator had been talking to the
//! model, which is precisely backwards.
//!
//! There was such a scan and it is gone. That, on its own, is a fact about
//! today's code rather than a property the tree keeps: a test asserting "no
//! unbounded read happens" would pass on an empty channel, on a channel it
//! never seeded, and on a tree where the reading function had simply been
//! deleted — so it would say nothing at all about the version of this
//! codebase where somebody adds one back. These tests seed a conversation of
//! several thousand records first and then count, through the store's own
//! `range_reads`, how many whole-channel reads each gate-holding path
//! performed. The answer must be none.
//!
//! What the counter cannot see, and is not asked to: the history and tail
//! replies in `daemon::commands` do read ranges, deliberately — that is what
//! a phone asking for scrollback is for. They are served from the tunnel
//! dispatch path and take no stop gate, which is why these tests can assert
//! an absolute zero rather than a delta around one.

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

/// Long enough that reading it is unmistakably the cost of the whole
/// conversation rather than a rounding error, and short enough to seed in a
/// second. The number is load bearing in one direction only: these tests
/// measure reads, not milliseconds, so a smaller channel would still catch a
/// reintroduced scan — but it would stop demonstrating *why* one matters, and
/// the next person shortening it would have nothing telling them what they
/// were removing.
const SEEDED_RECORDS: usize = 3_000;

/// The on-disk path a channel maps to under the store's own naming — read
/// through `TraceStore` rather than joined by hand, since a channel like
/// `trace/m1` is percent-encoded and not treated as a path separator.
fn channel_file(store_dir: &Path, channel: &str) -> PathBuf {
    TraceStore::open(store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// Fills a resident's channel with a conversation, through the same
/// `record_trace` a harness's own words arrive on, so what is on disk is what
/// production would hold rather than a file written beside the store.
///
/// Going through the daemon's own store also keeps it the only writer of that
/// channel: `TraceStore` caches the next sequence per process, so a second
/// handle appending to the same file would hand out sequences the daemon has
/// already spent.
///
/// Returns nothing, and the caller checks the file afterwards. The seeding is
/// the part of these tests that can silently stop happening — a channel that
/// was never written makes every assertion below true for the wrong reason —
/// so it is verified from the filesystem, not assumed from this function
/// having been called.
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
                        // Padded so the channel is a real file rather than a
                        // few kilobytes: a scan's cost is bytes read, and a
                        // test whose whole conversation fits in one block
                        // would be measuring nothing anybody would notice.
                        "text": format!("record {i}: {}", "conversation ".repeat(16)),
                    }],
                },
            }),
        )
        .unwrap();
    }
}

/// Asserts the seeded channel is really on disk and really long, so a
/// regression in the seeding cannot quietly turn the assertions below into
/// claims about an empty file.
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

/// The headline property, against a real resident and a real kill.
///
/// `stop_resident` is the whole of what a `stop` frame from the phone runs in
/// this process: the gate, the declaration, the launcher's freeze/kill/confirm,
/// the registry write, and the drain that writes the `stopped` mark into the
/// trace. All of it is inside the measured span.
#[test]
fn a_stop_reads_none_of_the_trace_however_long_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    // Bound but never dialled: nothing here asks what crossed the link, and a
    // listener with no reader would only give the drain thread a socket to
    // fill. The path has to exist for the config to be well formed.
    let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path())
        // Stays up until it is killed, so the stop below has something to
        // confirm dead rather than a harness that had already exited.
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
    // The resident's own report that it is up. Stopping something that had
    // not started would exercise the `not-found` arm and never reach the kill.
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

    // The stop's kill closes the resident's shim, and the close is handled on
    // the adapter thread — `announce_lost_resident` takes the same gate, and
    // the drain beside it takes it again. That work is not inside the call
    // above, so it is waited for rather than assumed finished: the property is
    // about every holder of the gate, not only the one the test called.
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

/// Launches and kills nothing, and says so.
///
/// The remaining gate holders — handoff, pick-up, forget — are about what the
/// registry and the trace do, not about processes, and driving them against
/// real ones would make the test's answer depend on how fast a shim happens to
/// close. `liveness` answers `Gone` because nothing this double launched is
/// ever alive.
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

/// The other four holders of the gate, in the order a session actually meets
/// them: hand a session to a terminal, pay what that transition owed the
/// trace, pick it back up, stop it, and remove it.
///
/// Driven against a launcher double rather than real units, so each step's
/// count is read at a point the test chose rather than whenever a process
/// happened to die. The count is checked after every one of them: a single
/// check at the end would say the total was wrong without saying which path
/// spent it, and the next person would be back to bisecting by hand.
#[test]
fn no_lifecycle_path_reads_the_trace_it_holds_the_gate_for() {
    let dir = tempfile::tempdir().unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(PretendsLauncher));
    let cfg = builder.config();
    // `bind`, not `open`: the drain declines to run on an unbound control
    // plane, because an unbound one is a one-shot CLI process and must not
    // write the trace. An `open` here would make the drain step below a no-op
    // that passes for the wrong reason.
    let cp = builder.bind();

    let model_id = "tunel-scan";
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: dir.path().join("proj"),
            mandate_path: dir.path().join("proj/agents/mandate.md"),
            // A handoff has nothing to hand over without one, and a pick-up
            // has nothing to resume.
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

    // What the handoff owed the trace, written now. The drain takes the same
    // gate every path above does, and the record it writes says where the
    // boundary was — which is exactly the question the deleted scan used to
    // answer by reading the channel back.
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

    // Last, because it deletes the channel everything above was measured
    // against — and because removing a trace is the one thing here that
    // cannot be undone, which is why it holds the gate at all.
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
