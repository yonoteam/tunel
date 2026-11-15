//! A handoff ordered from a terminal is announced in the conversation at once.
//!
//! `tunel-cp handoff` is a one-shot process. It kills the resident, waits for
//! it to be positively gone, and only then records — under the registry lock —
//! that the handover owes the trace a mark. The daemon sees the shim's socket
//! close the instant the kill lands, which is *before* that record exists, so
//! the drain it runs there finds nothing to pay. Nothing else in the daemon
//! reads the registry for what it owes except the reconciliation loop, and
//! before the registry watch existed that loop was parked for a whole
//! `RECONCILE_INTERVAL` — so the operator watched the row change and waited up
//! to thirty seconds for the line in the conversation saying why.
//!
//! This drives that exact shape in one process: a daemon built the way
//! production builds one, and a second `Cp::open` — the one-shot's own
//! constructor, binding nothing — calling the same `Cp::handoff` the binary
//! calls. What is asserted is the *promptness*, so the deadline is the whole
//! test: a mark that arrives eventually is what this file exists to
//! distinguish from a mark that arrives while the operator is still looking.

use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::testing::{wait, window};

use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::testing::CpBuilder;

/// Launches nothing and confirms every kill — the shape
/// `tests/stale_connection.rs`'s `a_served_resident_stopping_with` uses for the
/// arm that reaches a completed stop. `Stopped` plus `Gone` is what carries
/// `handoff` past its own confirmation check and into the `KillConfirmed` that
/// owes the mark; a `NotFound` would get there too, but by the arm that never
/// had a resident to lose.
struct ConfirmingLauncher;

impl ResidentLauncher for ConfirmingLauncher {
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

/// The window the operator would call "at once". Deliberately not tuned to the
/// watch's own slice: if the slice is ever lengthened past this, the failure
/// belongs here rather than in a constant nobody reads.
const PROMPTLY: Duration = Duration::from_secs(1);

#[test]
fn a_handoff_ordered_by_a_one_shot_is_marked_in_the_trace_within_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let daemon = builder.bind();
    let link = tunel_cp::testing::collect(daemon.clone(), listener);

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    let model_id = daemon.start_resident(&proj, &mandate, Some("x")).unwrap();
    // `handoff` refuses a record with no session to hand over, and there is no
    // real `claude --resume` line here to parse one out of.
    tunel_cp::testing::set_session(&daemon, &model_id, "sess-handoff").unwrap();

    tunel_cp::testing::spawn_daemon_loops(&daemon);
    // The reconciliation loop's first pass runs immediately and drains what it
    // finds. Let it finish and park before the obligation exists, or the mark
    // could be paid by a pass that was already on its way rather than by
    // anything reacting to the handoff. The record is `starting` and
    // `STARTUP_DEADLINE_MS` is a minute away, so a pass here has nothing to say
    // about it beyond what it owes — which is nothing yet.
    window(
        Duration::from_millis(500),
        "the reconciliation loop's first pass parks",
    );
    assert!(
        link.records("handed_off").is_empty(),
        "the trace already carried a handoff mark before the handoff was ordered"
    );

    // The one-shot, in the constructor the CLI uses: `Cp::open` claims no
    // singleton and binds no adapter listener, so it cannot write the trace
    // itself — the whole reason the mark is an obligation left in the registry.
    // Its own trace store spawns an eviction thread of its own; nothing here
    // comes near `trace_cap_bytes`, and nothing in this test may depend on that
    // thread doing anything.
    let one_shot = Cp::open(cfg.clone(), Arc::new(ConfirmingLauncher)).unwrap();
    let ordered = Instant::now();
    one_shot
        .handoff(&model_id)
        .expect("the handoff was refused");
    drop(one_shot);

    let seen = wait("the handed-off mark to reach the conversation", || {
        Ok((!link.records("handed_off").is_empty()).then(|| ordered.elapsed()))
    });
    tunel_cp::testing::shutdown(&daemon);
    assert!(
        seen <= PROMPTLY,
        "the handed-off mark took {seen:?}, past {PROMPTLY:?}; \
         the daemon is not noticing that another process wrote the registry"
    );

    // And it is in the store, not only on the wire: `publish` appends before it
    // delivers, so a phone that reconnects and asks for history gets the same
    // line. Read through an uncapped `TraceStore` (`u64::MAX` evicts nothing and
    // starts no thread) rather than by spelling the channel's filename here a
    // second time.
    let store = tunel_cp::store::TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    let on_disk =
        std::fs::read_to_string(store.channel_path(&format!("trace/{model_id}"))).unwrap();
    assert!(
        on_disk.contains("\"handed_off\""),
        "the mark reached the phone but not the trace store, so history would lose it: \
         {on_disk}"
    );

    eprintln!("the handed-off mark reached the conversation {seen:?} after the handoff");
}
