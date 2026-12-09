//! A one-shot handoff queues its trace mark after confirming the kill. The daemon can process
//! shim closure before that registry write, so its close-handler drain finds nothing. Watch
//! registry changes to append the handoff mark promptly instead of waiting a full
//! `RECONCILE_INTERVAL`. Without the watch, the operator observed delays of up to thirty
//! seconds. Exercise a serving daemon and a separate `Cp::open` handle, and measure delay from
//! ordering the handoff to receiving the mark.

use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::testing::{wait, window};

use tunel_cp::daemon::Cp;
use tunel_cp::launcher::{LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::testing::CpBuilder;

/// Return `StopOutcome::Stopped` and `Liveness::Gone` so handoff applies `KillConfirmed` and
/// queues the handoff mark. `NotFound` would exercise a different stop branch.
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

/// The promptness limit is independent of the registry-watch slice so lengthening that slice
/// can fail the test.
/// A handoff mark must arrive within one second of ordering the handoff.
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
    // Supply a session id because handoff refuses a record without one, and this fixture runs
    // no harness to report it.
    tunel_cp::testing::set_session(&daemon, &model_id, "sess-handoff").unwrap();

    tunel_cp::testing::spawn_daemon_loops(&daemon);
    // Allow the initial reconciliation pass to finish before handoff. Otherwise that
    // already-running drain could append the mark without reacting to the registry change. The
    // fresh `Starting` record remains within its startup deadline and initially queues no
    // marks.
    window(
        Duration::from_millis(500),
        "the reconciliation loop's first pass parks",
    );
    assert!(
        link.records("handed_off").is_empty(),
        "the trace already carried a handoff mark before the handoff was ordered"
    );

    // Use `Cp::open`, the CLI constructor, which owns no singleton or adapter listener and
    // must leave trace writes to the daemon through `marks_owed`. Its separate eviction thread
    // is irrelevant because this test never approaches the cap.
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

    // Verify persistence as well as delivery so reconnecting phones can load the mark from
    // history. Use `channel_path` rather than duplicating filename encoding. An uncapped store
    // handle starts no eviction thread.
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

/// A one-shot write that lands after a pass's final drain, before the pass
/// ends, is still drained within the watch slice. The registry stamp the watch
/// compares against must be the one read before the pass, or that write is
/// counted as already seen and its mark waits a whole `RECONCILE_INTERVAL`.
#[test]
fn a_handoff_written_at_the_end_of_a_pass_is_still_marked_promptly() {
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
    tunel_cp::testing::set_session(&daemon, &model_id, "sess-handoff").unwrap();

    // The first pass stops after its final drain until the handoff is written.
    let (at_gap_tx, at_gap_rx) = std::sync::mpsc::channel();
    let (written_tx, written_rx) = std::sync::mpsc::channel::<()>();
    let written_rx = std::sync::Mutex::new(written_rx);
    tunel_cp::testing::after_reconcile_final_drain(
        &daemon,
        Arc::new(move || {
            at_gap_tx.send(()).unwrap();
            let _ = written_rx.lock().unwrap().recv();
        }),
    );
    tunel_cp::testing::spawn_daemon_loops(&daemon);
    wait("the first pass to reach the end of its final drain", || {
        Ok(at_gap_rx.try_recv().ok())
    });

    let one_shot = Cp::open(cfg.clone(), Arc::new(ConfirmingLauncher)).unwrap();
    one_shot
        .handoff(&model_id)
        .expect("the handoff was refused");
    drop(one_shot);
    assert!(
        link.records("handed_off").is_empty(),
        "the mark was written before the pass resumed"
    );
    let resumed = Instant::now();
    written_tx.send(()).unwrap();

    let seen = wait("the handed-off mark to reach the conversation", || {
        Ok((!link.records("handed_off").is_empty()).then(|| resumed.elapsed()))
    });
    tunel_cp::testing::shutdown(&daemon);
    assert!(
        seen <= PROMPTLY,
        "the handed-off mark took {seen:?}, past {PROMPTLY:?}"
    );
}
