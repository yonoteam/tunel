#[path = "support/residents.rs"]
mod owned_residents;
use owned_residents::Residents;
use proto::link::CpToTun;
use proto::payload::ServerPayload as _;
use proto::testing::{wait, wait_past, window, PROCESS_START, WAIT};
use std::io::{BufRead, BufReader};
use std::sync::Arc;
use tunel_cp::daemon::{Cp, StopMode};
use tunel_cp::launcher::{
    ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::ResidentState;
use tunel_cp::testing::{register_resident_with_session as register_at, CpBuilder};

fn start_one(cp: &Arc<Cp>, dir: &std::path::Path) -> String {
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();
    cp.start_resident(&proj, &mandate, Some("x")).unwrap()
}

#[test]
fn a_resident_finishing_on_its_own_notifies_the_phone() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.clone(), builder.config().registry_path);
    let cp = builder.bind();

    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    let feeder = cp.clone();
    std::thread::spawn(move || tunel_cp::testing::run_link(&feeder));
    let id = start_one(&cp, dir.path());

    // The fake harness exits once its stdin closes, which is the "work
    // finished" case the phone should hear about with the app closed.
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    for _ in 0..200 {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Ok(CpToTun::Notify { kind, model_id, .. }) = serde_json::from_str::<CpToTun>(&line) {
            assert_eq!(kind, "resident_exited");
            assert_eq!(
                model_id.as_deref(),
                Some(id.as_str()),
                "an exit alert with no model_id would reach every subscribed \
                 device instead of just the ones who asked about this session"
            );
            wait_past(PROCESS_START, "the resident to finish naturally", || {
                Ok(matches!(
                    launcher.liveness(&tunel_cp::launcher::unit_for(&id)),
                    Liveness::Gone
                )
                .then_some(()))
            });
            return;
        }
    }
    panic!("no push notification when the resident exited");
}

#[test]
fn a_trace_that_cannot_be_stored_stops_the_resident_and_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.clone(), builder.config().registry_path);
    let store_dir = builder.config().store_dir;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    let id = start_one(&cp, dir.path());

    // Make the store unwritable so appending a new channel file fails. A
    // resident whose actions cannot be recorded must not keep acting.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    let err = tunel_cp::testing::record_trace(&cp, &id, serde_json::json!({ "type": "assistant" }));
    assert!(
        err.is_err(),
        "an unstorable trace must not be reported as stored"
    );
    assert_eq!(cp.registry_state(&id).unwrap(), ResidentState::Stopped);
    // `model_id: None`, not `Some(id)`: the store is shared by every
    // resident on the host, so a failure here is systemic (a full disk, a
    // permissions change) and must reach every subscribed device, not only
    // the ones watching the one resident whose write happened to trip it.
    assert!(
        link.notifications()
            .contains(&("trace_store_failed".to_string(), None)),
        "the user must be told the trace path failed, and not scoped to just \
         this resident's watchers — the store itself is shared"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

/// The sibling case for `record_marker`: the alert still fires (the store is
/// still shared, unwritable state), but the resident is left alone. Pins
/// `record_marker`'s whole reason for existing directly, without going
/// anywhere near shim timing — the failure is injected straight into the
/// write, the same way the escalating case above does.
#[test]
fn a_marker_that_cannot_be_stored_alerts_but_does_not_stop_the_resident() {
    let dir = tempfile::tempdir().unwrap();
    // `a_live_resident`, not the lighter `start_one` pattern the escalating
    // test above uses: it waits for the resident's own report that it is
    // `Running`, which is what makes "the state is unchanged" below an
    // assertion about something real rather than a state nothing ever left.
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    // The channel already exists (the resident's own init message created
    // it), so the directory's own write bit does not gate this append the
    // way it does the escalating test's fresh channel above — a directory
    // permission blocks *creating* an entry, not writing an already-open
    // one. The file's own permission is what has to fail here.
    let channel_file = dir.path().join("store").join(format!("trace%2F{id}.jsonl"));
    // Waited for rather than assumed: `Running` is written by the resident's
    // first message of any kind, and the first message that creates this file
    // is its first *trace* record. Under a loaded machine the two are far
    // enough apart that reading the file straight away finds nothing, which
    // failed this test for a reason that had nothing to do with what it checks.
    wait(
        "the resident's first trace record, which creates the channel file",
        || Ok(channel_file.exists().then_some(())),
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&channel_file, std::fs::Permissions::from_mode(0o400)).unwrap();
    }

    let err = tunel_cp::testing::record_marker(
        cp,
        &id,
        serde_json::json!({"type":"tunel","subtype":"handed_off"}),
    );
    assert!(
        err.is_err(),
        "an unstorable marker must not be reported as stored"
    );
    // The one property that actually distinguishes `record_marker` from
    // `record_trace`: still `Running`, not demoted to `Stopped` — a marker
    // about a resident is not the resident's own words, and losing it is not
    // grounds to end whatever is still working.
    assert_eq!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Running,
        "record_marker must not stop the resident on a failed write"
    );
    assert!(
        live.link
            .notifications()
            .contains(&("trace_store_failed".to_string(), None)),
        "the operator still deserves to know the store itself is in trouble"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&channel_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// A control plane serving its adapter socket, with one real resident
/// connected to it and reporting itself up.
///
/// The resident is killed however the test ends, including on a panic.
/// `cargo test` reads the test binary's output to EOF and a resident that
/// inherited it holds it open, so one left behind by a failing assertion does
/// not fail the run — it hangs it, which is a far worse way to find out.
struct LiveResident {
    cp: Arc<Cp>,
    /// A second control plane over the same registry, adapter socket and
    /// store, built the way the CLI builds one — `Cp::open`, which claims no
    /// singleton and never serves the adapter socket.
    ///
    /// This is not decoration. `handoff` and `stop --interrupt` are reachable
    /// from the CLI and nowhere else, and the CLI is a *different process*
    /// from the daemon whose shim thread watches the resident die. The two
    /// share no memory: the per-model stop gate is a mutex in one address
    /// space, so it cannot order them, and everything they agree on they agree
    /// on through the registry file. A test that drives both from one `Cp` is
    /// testing an arrangement that does not ship, and would pass while the
    /// deployed one announced a handoff as the session ending.
    ///
    /// The launcher is the one thing deliberately shared, because in
    /// production it is: both processes drive the same systemd, which really
    /// does see one set of units.
    cli: Arc<Cp>,
    id: String,
    link: tunel_cp::testing::CollectedLink,
    /// Sent when the daemon has finished deciding about a closed connection —
    /// everything but the drain that follows, which a test runs itself.
    closed: std::sync::mpsc::Receiver<String>,
}

impl Drop for LiveResident {
    fn drop(&mut self) {
        let _ = self.cp.stop_resident(&self.id, StopMode::Stop);
    }
}

/// Gives the session a name of this test's choosing, once the harness's own
/// `SessionStarted` has landed.
///
/// Waited for, not assumed. `a_live_resident` returns as soon as the record
/// reads `Running`, and the daemon writes that from the *first* message on the
/// connection — before it handles the `SessionStarted` that carries the id.
/// Renaming in that window is overwritten by the harness a moment later, and
/// the handoff line under test then names a session this test never chose.
fn rename_session(live: &LiveResident, session_id: &str) {
    wait("the session id the fixture emits", || {
        let sid = live.cp.record(&live.id).and_then(|rec| rec.session_id);
        Ok((sid.as_deref() == Some("idle-session-1")).then_some(()))
    });
    tunel_cp::testing::set_session(&live.cp, &live.id, session_id).unwrap();
}

/// A resident that stays up until it is killed, so a test can decide when it
/// ends. `fake-claude.sh` finishes after a couple of quiet seconds, which is
/// what makes it deterministic — and useless for a test about being stopped.
fn a_live_resident(dir: &std::path::Path) -> LiveResident {
    a_live_resident_with_launcher(dir, Arc::new(ChildLauncher::default()))
}

/// Like `a_live_resident`, but with the launcher a caller chooses instead of
/// a bare `ChildLauncher`. Exists for `SlowConfirmLauncher` below, which
/// needs the real kill `ChildLauncher` performs — the connection this file's
/// close-handling tests watch has to actually close — while controlling
/// separately how long the *confirmation* of that kill takes to land.
fn a_live_resident_with_launcher(
    dir: &std::path::Path,
    launcher: Arc<dyn ResidentLauncher>,
) -> LiveResident {
    let listener = std::os::unix::net::UnixListener::bind(dir.join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir)
        .claude_bin(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/idle-claude.sh"
        ))
        .launcher(launcher);
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    let cli = builder.open();

    let (closing, closed) = std::sync::mpsc::channel();
    tunel_cp::testing::after_lost_resident_complete(
        &cp,
        Arc::new(move |id: &str| drop(closing.send(id.to_string()))),
    );
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    let id = start_one(&cp, dir);
    let live = LiveResident {
        cp,
        cli,
        id,
        link,
        closed,
    };
    // The resident's own report that it is up, which is also what proves its
    // connection is bound — there is nothing to close otherwise, and a test
    // that killed it first would pass on the absence of a connection rather
    // than on what closing one does.
    wait_past(
        PROCESS_START,
        "the resident to report itself running",
        || Ok((live.cp.registry_state(&live.id) == Some(ResidentState::Running)).then_some(())),
    );
    live
}

/// Delays only the return of a real `ChildLauncher::stop`, not what it does:
/// the kill still lands and is still reaped, so the connection this wraps
/// genuinely closes. Standing in for how slow `stop_resident_locked`'s own
/// confirming registry write (`HandingOff` -> `HandedOff`, in the CLI
/// process that ordered the kill) can be relative to the daemon noticing the
/// close on its own thread.
struct SlowConfirmLauncher {
    inner: ChildLauncher,
    delay: std::time::Duration,
}

impl ResidentLauncher for SlowConfirmLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.inner.launch(spec)
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        let outcome = self.inner.stop(unit)?;
        window(self.delay, "the confirmation lands late");
        Ok(outcome)
    }
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }
    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

/// The property this round exists to protect, pinned rather than asserted in
/// prose: the trace says a session was handed over only once the handoff is
/// actually confirmed — `HandedOff`, not merely the in-flight `HandingOff` the
/// kill leaves behind until its confirming write lands.
///
/// Nothing here waits for a state to appear any more. The mark is *recorded by
/// the transition*, so while `SlowConfirmLauncher` is still sleeping there is
/// no obligation on the record at all and a drain — the daemon's whole pass,
/// driven here instead of waited out — has nothing to write. Once the CLI
/// process's own `KillConfirmed` lands, the obligation is on disk and the same
/// pass writes exactly one marker. A mutation that marked at declaration
/// instead of at confirmation fails the first half; one that marked twice
/// fails the second.
#[test]
fn a_handoff_is_marked_on_its_confirmation_and_not_on_its_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let delay = std::time::Duration::from_millis(600);
    let live = a_live_resident_with_launcher(
        dir.path(),
        Arc::new(SlowConfirmLauncher {
            inner: ChildLauncher::default(),
            delay,
        }),
    );
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-slow-confirm");

    let handed_off = std::thread::spawn({
        let cli = live.cli.clone();
        let id = id.clone();
        move || cli.handoff(&id)
    });

    // The connection closing is real, first-hand evidence independent of
    // anything `SlowConfirmLauncher` delays: the kill inside `stop()` already
    // ran by the time it starts sleeping.
    wait("the connection to close", || {
        Ok(tunel_cp::testing::send_to_resident(cp, &id, "ping")
            .is_err()
            .then_some(()))
    });

    // Still within the artificial delay: the CLI process's own confirming
    // write has not landed, so the registry can only read `HandingOff` and
    // owes nothing. A whole drain pass must still write nothing.
    window(delay / 3, "inside the confirmation's delay");
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandingOff),
        "the confirming write landed earlier than this test's own delay budgeted for; \
         widen `delay` rather than trust this assertion's timing"
    );
    tunel_cp::testing::drain_marks_once(cp);
    assert!(
        live.link.records("handed_off").is_empty(),
        "the trace said a session had been handed over while the handover was only declared"
    );

    // Past the delay: the CLI's own write has landed, so the obligation is on
    // disk and the daemon's pass discharges it.
    let line = handed_off.join().unwrap().unwrap();
    assert!(
        line.contains("claude --resume sess-slow-confirm"),
        "got: {line}"
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::HandedOff));
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        live.link.records("handed_off").len(),
        1,
        "records seen: {:?}",
        live.link.bodies("trace")
    );
}

/// However many passes run over a handoff, and whenever they land relative to
/// the CLI process's own confirming write, the handover is written once.
///
/// `SlowConfirmLauncher` widens the window between the kill closing the
/// connection and that write landing, and a second thread runs the whole pass
/// throughout it — repeatedly, rather than once, because a single call timed by
/// luck would prove nothing. A pass that lands just before the obligation
/// appears and one that lands just after are the two halves of the question,
/// and only hammering asks both.
///
/// What orders *concurrent* drains is the per-model gate, which this cannot
/// pin: one hammering thread never overlaps itself. See
/// `concurrent_drains_for_one_model_write_each_mark_once` below, which does.
#[test]
fn however_many_passes_run_over_a_handoff_it_is_marked_once() {
    let dir = tempfile::tempdir().unwrap();
    let delay = std::time::Duration::from_millis(400);
    let live = a_live_resident_with_launcher(
        dir.path(),
        Arc::new(SlowConfirmLauncher {
            inner: ChildLauncher::default(),
            delay,
        }),
    );
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-race-1");

    let handed_off = std::thread::spawn({
        let cli = live.cli.clone();
        let id = id.clone();
        move || cli.handoff(&id)
    });

    // Races the daemon's own drains for the whole span the kill is confirmed
    // over, not just the instant the obligation appears -- a pass that lands
    // just before it and one that lands just after are the two halves of the
    // actual race, and only hammering catches both.
    let stop_racing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let racer = std::thread::spawn({
        let cp = cp.clone();
        let stop_racing = stop_racing.clone();
        move || {
            while !stop_racing.load(std::sync::atomic::Ordering::Relaxed) {
                tunel_cp::testing::drain_marks_once(&cp);
            }
        }
    });

    let line = handed_off.join().unwrap().unwrap();
    assert!(line.contains("claude --resume sess-race-1"), "got: {line}");
    // Well past `delay`, so every drain the daemon starts on its own account
    // has definitely landed before the racer is told to stop.
    window(delay * 3, "the daemon's own drains land while racing");
    stop_racing.store(true, std::sync::atomic::Ordering::Relaxed);
    racer.join().unwrap();
    // One settling pass after the racing stops, in case a drain was mid-write
    // when its thread was told to stop.
    tunel_cp::testing::drain_marks_once(cp);

    assert_eq!(
        live.link.records("handed_off").len(),
        1,
        "two drains wrote one handover twice"
    );
}

/// `handoff` performs no lifecycle check of its own before ordering a kill,
/// so calling it on a resident that is already `Stopped` — the operator
/// running `tunel-cp handoff` twice, or on a session that had already ended
/// on its own — finds no unit to kill (`ChildLauncher::stop` answers
/// `NotFound`) and leaves the record exactly where it was. Nothing here is
/// new; what would be new, and wrong, is the trace claiming a handover: with
/// no live connection to close, "held by a terminal from here on" would be
/// permanently true of a session that was simply stopped. Nothing is written
/// because nothing moved — `HandoffDeclared` and `KillConfirmed` are both
/// `Stay` from `Stopped`, and a transition that stays owes the trace nothing.
#[test]
fn handing_off_an_already_stopped_resident_marks_no_handover_that_never_happened() {
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-already-down");

    assert_eq!(
        live.cli.stop_resident(&id, StopMode::Stop).unwrap(),
        "stopped"
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

    let line = live.cli.handoff(&id).unwrap();
    assert!(
        line.contains("claude --resume sess-already-down"),
        "got: {line}"
    );
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "handing off an already-stopped record must not manufacture a handover"
    );

    // The daemon's own pass, so this is not passing merely because nothing
    // was asked to write.
    tunel_cp::testing::drain_marks_once(cp);
    assert!(
        live.link.records("handed_off").is_empty(),
        "a handover that never happened was written into the trace"
    );
}

/// A later confirmation pass — the sweep, and the drain that ends every pass —
/// run over an end that has already been pushed. Whatever it confirms again
/// must not push a second time.
fn a_later_sweep_and_drain(cp: &tunel_cp::daemon::Cp) {
    tunel_cp::testing::reconcile_once(cp);
    tunel_cp::testing::drain_marks_once(cp);
}

/// Every `resident_exited` notification queued for the phone, with the session
/// each one is about.
fn exit_alerts(link: &tunel_cp::testing::CollectedLink) -> Vec<(String, Option<String>)> {
    link.notifications()
        .into_iter()
        .filter(|(kind, _)| kind == "resident_exited")
        .collect()
}

#[test]
fn a_resident_stopped_from_the_phone_notifies_the_devices_that_asked() {
    // The defect this exists for, end to end through the real stop: the kill
    // is a SIGKILL to everything in the unit, so the resident never gets to
    // report an exit — and `resident_exited` was published from the report
    // alone. A device that belled the session was told nothing at all when it
    // was stopped, which is the one moment it most wanted to hear about.
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());

    assert_eq!(cp.stop_resident(&id, StopMode::Stop).unwrap(), "stopped");

    // Then the pass, so a second push owed by either drain is queued too.
    wait("the exit push", || {
        Ok((!exit_alerts(&live.link).is_empty()).then_some(()))
    });
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        exit_alerts(&live.link),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a stopped session must alert exactly the devices that opted into it, \
         exactly once"
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

    a_later_sweep_and_drain(cp);
    assert_eq!(
        exit_alerts(&live.link),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a later pass pushed a Stop's end a second time"
    );
}

#[test]
fn a_resident_that_reports_its_own_exit_is_announced_once() {
    // The connection ends immediately after a clean `Exited`, so the two
    // paths that can announce a resident's end both fire on the same
    // resident within milliseconds of each other. Every ordinary finish would
    // otherwise be recorded twice and push two banners for one session.
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(ChildLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.clone(), builder.config().registry_path);
    let cp = builder.bind();
    // The collector accumulates everything ever sent rather than snapshotting
    // a queue that empties once drained, so — unlike the outbox this replaced
    // — reading it here cannot under-count by racing its own consumption.
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    // `fake-claude.sh` ends by itself after a couple of quiet seconds, which
    // is the "work finished" case: the resident is still there to report it.
    let id = start_one(&cp, dir.path());

    wait_past(PROCESS_START, "the fixture to finish and report it", || {
        Ok((cp.registry_state(&id) == Some(ResidentState::Stopped)).then_some(()))
    });
    // The push rides the `exited` mark, written by the drain that follows;
    // then time for the close that follows the exit to be handled too —
    // a close that, handled correctly, signals nothing.
    wait("the exit push", || {
        Ok((!exit_alerts(&link).is_empty()).then_some(()))
    });
    window(
        std::time::Duration::from_millis(500),
        "the close after the exit",
    );

    assert_eq!(
        exit_alerts(&link),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "one finish, one alert"
    );
    assert_eq!(
        link.bodies("resident_exited").len(),
        1,
        "one finish, one frame"
    );

    a_later_sweep_and_drain(&cp);
    assert_eq!(
        exit_alerts(&link),
        vec![("resident_exited".to_string(), Some(id.clone()))],
        "a later pass pushed a harness's own exit a second time"
    );
    wait_past(PROCESS_START, "the resident to finish naturally", || {
        Ok(matches!(
            launcher.liveness(&tunel_cp::launcher::unit_for(&id)),
            Liveness::Gone
        )
        .then_some(()))
    });
}

#[test]
fn a_handed_off_session_is_not_announced_as_ended() {
    // A handoff kills the resident on purpose so the operator can pick the
    // session up in a terminal, and the connection closes exactly as it does
    // for a stop. Announcing it would tell the user their session had ended at
    // the moment it was handed to them — and the exit's `stopped` would land
    // on the record instead of `handed-off`, which is the only thing that
    // explains on the activity map why the session is down.
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-handoff");

    // Through the second control plane, because that is the only way a handoff
    // ever happens: `tunel-cp handoff` is a one-shot process of its own, which
    // shares nothing with the daemon watching the connection except the
    // registry file.
    let line = live.cli.handoff(&id).unwrap();
    assert!(line.contains("claude --resume sess-handoff"), "got: {line}");

    // That the close was actually handled, before anything is asserted about
    // what it did *not* do — without which this test would pass just as
    // happily against a handoff that never killed anything at all.
    live.closed
        .recv_timeout(WAIT)
        .expect("the daemon never finished with the closed connection");
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        exit_alerts(&live.link),
        vec![],
        "a handoff was pushed to the phone as the session ending"
    );
    assert!(
        live.link.bodies("resident_exited").is_empty(),
        "a handoff was published as the session ending"
    );
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandedOff),
        "the record has to say why the session is down, not just that it is"
    );
}

/// A handoff and its pick-up mark the trace — through the real two-process
/// shape `handoff` and `resume` always run in, not a single `Cp` standing in
/// for both. `live.cli` is the second, `Cp::open`-built control plane
/// `a_live_resident` sets up for exactly this reason (see its own doc
/// comment): a test that drove both halves from one `Cp` would pass while the
/// deployed shape dropped the second marker on a colliding sequence, which
/// is what actually shipped in this round's first draft — a 90-second
/// walkthrough story missed it because it only ever read the trace back after
/// closing and reopening the session, never while watching it live, and a
/// unit test that used one `Cp` for both halves never gave the two
/// independent per-process sequence caches a chance to disagree.
///
/// `live.link` is what makes this a test of *live delivery* rather than of
/// what eventually lands on disk: it is fed only by frames the daemon
/// actually drains through its own dial loop, which a one-shot CLI process
/// never runs (`Cp::open` neither claims the singleton nor spawns one — see
/// `Cp::run`). A marker that reached only the store and never this link would
/// still fail here.
#[test]
fn a_handoff_and_its_pick_up_mark_the_trace_live_with_no_sequence_collision() {
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-mark-1");

    live.cli.handoff(&id).unwrap();

    // The handover's own mark. The CLI process recorded it under the registry
    // lock and exited; the daemon's pass — driven here rather than waited out,
    // since it runs every `RECONCILE_INTERVAL` in production — is what writes
    // it. Whether the daemon's own connection-close drain got there first is
    // not this test's business: either way there must be exactly one.
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        live.link.records("handed_off").len(),
        1,
        "records seen: {:?}",
        live.link.bodies("trace")
    );
    assert_eq!(
        cp.registry_state(&id),
        Some(ResidentState::HandedOff),
        "the marker arrived but the registry never actually confirmed the handoff"
    );

    // The pick-up, through the same one-shot shape: `tunel-cp resume`, not a
    // phone's signed frame handled inside this daemon.
    live.cli.resume(&id).unwrap();
    wait_past(
        PROCESS_START,
        "the relaunched resident to reconnect",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(())),
    );

    // No pass driven for this one. The obligation was on disk before the
    // relaunched harness existed, so the daemon's own drain on that harness's
    // first message is what has to write it — which is the live path, and the
    // only reason a phone sees a pick-up without waiting for a sweep.
    wait("one picked_up marker on the daemon's own link", || {
        Ok((live.link.records("picked_up").len() == 1).then_some(()))
    });

    // The property finding 1 measured broken: two processes, each opening
    // its own `TraceStore` over the same directory, must never both compute
    // the same "next" sequence for this channel. Read the same way a reader
    // downstream of the store would — `TraceStore::range`, not a raw file
    // parse — over the whole channel.
    let store = tunel_cp::store::TraceStore::open(&dir.path().join("store"), u64::MAX).unwrap();
    let frames = store.range(&format!("trace/{id}"), 0, u64::MAX).unwrap();
    let mut seqs: Vec<u64> = frames.iter().map(|f| f.seq).collect();
    let before_dedup = seqs.len();
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(
        seqs.len(),
        before_dedup,
        "two records share a sequence on trace/{id} — the exact collision this test exists to catch"
    );
}

/// The pairing case for the marker half of the test above: a session that was
/// stopped and resumed was never held by a terminal, and the trace has to say
/// so — `stopped` and `resumed`, not `handed_off` and `picked_up`. The two
/// pairs are told apart by the from-state of the transition that ordered the
/// relaunch, which is the whole reason the mark is owed by `Launched` and not
/// by the harness speaking: by then the from-state is gone and the two look
/// identical.
#[test]
fn resuming_a_plain_stop_through_the_cli_marks_a_resume_and_not_a_pick_up() {
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-plain-stop-1");

    assert_eq!(
        live.cli.stop_resident(&id, StopMode::Stop).unwrap(),
        "stopped"
    );
    assert_eq!(cp.registry_state(&id), Some(ResidentState::Stopped));

    live.cli.resume(&id).unwrap();
    wait_past(
        PROCESS_START,
        "the relaunched resident to reconnect",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(())),
    );

    // A full pass, so nothing here passes merely because nothing was asked to
    // write; marks are written once whichever drain reaches them first.
    tunel_cp::testing::drain_marks_once(cp);
    assert!(
        live.link.records("picked_up").is_empty(),
        "a resume from a plain stop was written as a session coming back from a terminal"
    );
    assert!(
        live.link.records("handed_off").is_empty(),
        "a plain stop is not a handoff either"
    );
    // What it must say instead. Both are here, in order, because the account
    // of a session is the point: it stopped, then it was resumed.
    assert_eq!(live.link.records("stopped").len(), 1);
    assert_eq!(live.link.records("resumed").len(), 1);
}

#[test]
fn an_interrupted_session_is_not_announced_as_ended() {
    // An interrupt kills the resident and brings the session straight back
    // under the same model id, so the connection of the process that was
    // killed closes while its replacement is being launched. Its close is not
    // the session ending: announcing it would push "your resident finished" for
    // a session that is still going, and writing `stopped` over the record
    // would strand the replacement, whose promotion on connect only lifts a
    // record it still finds `starting`.
    let dir = tempfile::tempdir().unwrap();
    let live = a_live_resident(dir.path());
    let (cp, id) = (&live.cp, live.id.clone());
    rename_session(&live, "sess-interrupt");

    // From the CLI's own control plane, the same as the handoff above: the
    // daemon's shim thread and the process that ordered the kill share no
    // lock, so what keeps them in step has to be in the registry.
    assert_eq!(
        live.cli.stop_resident(&id, StopMode::Interrupt).unwrap(),
        "interrupted"
    );

    // Back up under the same id: a close that wrote `stopped` over the record
    // would strand the replacement in `starting`.
    wait_past(
        PROCESS_START,
        "the interrupted session to run again",
        || Ok((cp.registry_state(&id) == Some(ResidentState::Running)).then_some(())),
    );
    tunel_cp::testing::drain_marks_once(cp);
    assert_eq!(
        exit_alerts(&live.link),
        vec![],
        "an interrupt was pushed to the phone as the session ending"
    );
    assert_ne!(
        cp.registry_state(&id),
        Some(ResidentState::Stopped),
        "the interrupted session was recorded as down while it was coming back"
    );
    // Evidence that something is really running again, not just that the
    // record says so: a stop finds a live process to kill.
    assert_eq!(
        cp.stop_resident(&id, StopMode::Stop).unwrap(),
        "stopped",
        "the interrupt acked success without leaving a resident running"
    );
}

/// Launches through `ChildLauncher` like every other test here, but its
/// `stop` always reports `Failed`, standing in for `SystemdLauncher` returning
/// `Failed` when a unit is still alive at its stop deadline: the kill was
/// delivered but never confirmed. `ChildLauncher`'s own `stop` reliably
/// confirms the kill, so it cannot exercise this path on its own.
#[derive(Default)]
struct UnconfirmedStopLauncher {
    inner: Arc<ChildLauncher>,
}

impl ResidentLauncher for UnconfirmedStopLauncher {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.inner.launch(spec)
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::Failed("unconfirmed".into()))
    }

    /// Only the stop is a stand-in; the resident really was launched as a
    /// child, so the identity of a connection is the inner launcher's to
    /// answer.
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        self.inner.verify_peer(model_id, peer)
    }

    /// Likewise: the resident is a real child, so whether it is still there is
    /// the inner launcher's to answer.
    fn liveness(&self, unit: &str) -> Liveness {
        self.inner.liveness(unit)
    }
}

#[test]
fn a_trace_that_cannot_be_stored_does_not_claim_an_unconfirmed_stop() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let launcher = Arc::new(UnconfirmedStopLauncher::default());
    let builder = CpBuilder::new(dir.path()).launcher(launcher.clone());
    let _residents = Residents::new(launcher.inner.clone(), builder.config().registry_path);
    let store_dir = builder.config().store_dir;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    let id = start_one(&cp, dir.path());

    // Make the store unwritable so appending a new channel file fails, the
    // same trigger as the confirmed-stop case above.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    let err = tunel_cp::testing::record_trace(&cp, &id, serde_json::json!({ "type": "assistant" }));
    assert!(
        err.is_err(),
        "an unstorable trace must not be reported as stored"
    );
    // The kill was delivered but the launcher could not confirm the unit is
    // gone: the registry must not claim `Stopped` on the strength of a kill
    // nobody confirmed, or the phone shows a resident that is still working
    // as stopped with a climbing `last_activity` once the store recovers.
    assert_ne!(
        cp.registry_state(&id).unwrap(),
        ResidentState::Stopped,
        "an unconfirmed stop must not be reported as stopped"
    );
    assert!(
        link.notifications()
            .contains(&("trace_store_failed".to_string(), None)),
        "the user must still be told the trace path failed, and not scoped \
         to just this resident's watchers"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

// -- The drain ------------------------------------------------------------

/// Confirms every kill it is asked for and reads every unit as gone, without
/// launching anything. For the drain tests below, which are about what a
/// transition owes the trace and want the ordinary confirmed-stop path rather
/// than `ChildLauncher`'s `NotFound` answer for a unit that never existed.
#[derive(Default)]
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

/// A stop asked for from the phone is decided in the daemon, so its mark is
/// owed *here* and must be written now — not up to a reconciliation interval
/// later, on the screen the operator is watching while they stop the session.
///
/// No resident and no shim connection, deliberately. A live resident's
/// connection closing is a second daemon-side event that also drains, and this
/// test is about the stop path's own drain: with nothing else able to write,
/// the marker on the link can only have come from the kick after
/// `stop_resident` releases the model's gate. Nothing drives a reconciliation
/// pass, and no loop is running to do it.
#[test]
fn a_stop_from_the_phone_marks_the_trace_without_waiting_for_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let registry_path = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&registry_path, "proj-aaaa", ResidentState::Running);

    assert_eq!(
        cp.stop_resident("proj-aaaa", StopMode::Stop).unwrap(),
        "stopped"
    );

    let marks = link.records("stopped");
    assert_eq!(
        marks.len(),
        1,
        "a stop handled in this process left the trace to a later pass; records seen: {:?}",
        link.bodies("trace")
    );
    let stamped = cp.record("proj-aaaa").unwrap().state_since;
    assert_eq!(
        marks[0]["state_since"].as_u64(),
        Some(stamped),
        "the mark carries a time that is not the boundary's own"
    );
}

/// The environment variable that turns the child half of
/// `a_mark_owed_by_a_process_that_has_gone_is_written_when_the_daemon_starts`
/// from an inert test into the writer it is spawned to be.
const CHILD_REGISTRY: &str = "TUNEL_TEST_DRAIN_REGISTRY";

/// The design's best property, driven literally: the process that ordered the
/// transition is **dead** before anything writes the trace, and the mark still
/// reaches the phone — carrying the time the boundary actually happened, not
/// the time somebody got round to writing it.
///
/// This is what a `tunel-cp handoff` at a keyboard does when no daemon is
/// running, and what any daemon restart with marks outstanding does. The child
/// is this same test binary re-run under a filter naming
/// `child_confirms_a_handoff_then_dies`, with the registry path in its
/// environment; that test is inert without the variable, so an ordinary run of
/// the suite passes straight through it.
///
/// The daemon is then started the way production starts it —
/// `spawn_daemon_loops`, the same call `Cp::run` makes — so what discharges the
/// obligation is the reconciliation loop's own immediate first pass, not a
/// method this test reached for.
#[test]
fn a_mark_owed_by_a_process_that_has_gone_is_written_when_the_daemon_starts() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let registry_path = builder.config().registry_path;
    register_at(&registry_path, "proj-aaaa", ResidentState::HandingOff);

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "child_confirms_a_handoff_then_dies",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD_REGISTRY, &registry_path)
        .status()
        .unwrap();
    assert!(status.success(), "the writing process failed: {status:?}");

    let stamped = {
        let registry = tunel_cp::registry::Registry::load_or_create(&registry_path).unwrap();
        let rec = registry.get("proj-aaaa").unwrap();
        assert_eq!(rec.state, ResidentState::HandedOff);
        assert_eq!(rec.marks_owed.len(), 1, "{:?}", rec.marks_owed);
        rec.state_since
    };

    // A gap the drain's own clock cannot be mistaken for. Well inside
    // reconciliation's settle window, so this record is not a sweep candidate
    // and the pass has nothing to say about it beyond what it owes.
    window(std::time::Duration::from_millis(400), "the clock moves on");

    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    tunel_cp::testing::spawn_daemon_loops(&cp);

    // The drain writes the mark and strikes it off in two registry
    // transactions, publishing in between, so the mark reaching the link is
    // not yet the obligation leaving the record. Both halves are the property,
    // and the wait is on both: reading the registry the moment the link shows
    // the mark races the strike-off on the drain's own thread.
    wait(
        "the starting daemon to write the mark a dead process owed, and strike it off \
         so the next pass does not write it again",
        || {
            if link.records("handed_off").is_empty() {
                return Ok(None);
            }
            let registry = tunel_cp::registry::Registry::load_or_create(&registry_path)
                .map_err(|err| format!("the registry could not be read: {err:#}"))?;
            let owed = registry
                .get("proj-aaaa")
                .ok_or("the record is gone")?
                .marks_owed
                .len();
            Ok((owed == 0).then_some(()))
        },
    );
    tunel_cp::testing::shutdown(&cp);
    let marks = link.records("handed_off");
    assert_eq!(marks.len(), 1);
    assert_eq!(
        marks[0]["state_since"].as_u64(),
        Some(stamped),
        "the marker was stamped when it was written rather than when the handover happened"
    );
    assert!(
        proto::frame::now_ms().saturating_sub(stamped) >= 400,
        "this test's own gap between the boundary and the drain closed up"
    );
}

/// The writer half of the test above, and inert on its own. Confirms the kill
/// a `tunel-cp handoff` ordered, then returns — ending the process, which is
/// the point.
#[test]
fn child_confirms_a_handoff_then_dies() {
    let Ok(path) = std::env::var(CHILD_REGISTRY) else {
        return;
    };
    let mut registry =
        tunel_cp::registry::Registry::load_or_create(std::path::Path::new(&path)).unwrap();
    assert_eq!(
        registry
            .apply("proj-aaaa", &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap(),
        Some(ResidentState::HandedOff)
    );
}

/// The trade this design takes deliberately: a mark is written to the trace
/// **before** it is struck off the record, in two separate registry
/// transactions, because a store append and an outbox publish must not run
/// inside one. If the strike-off never lands, the next drain writes the mark
/// again — a duplicated true note about a session, which is the failure this
/// prefers to a lost one.
///
/// The strike-off is made to fail the way a crash between the two would leave
/// things: the registry's own directory is made unwritable, so the save that
/// removes the obligation cannot replace the file, while the trace store — a
/// different directory — takes the marker perfectly well.
#[test]
fn a_mark_written_and_not_struck_off_is_written_again_rather_than_lost() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let mut cfg = CpBuilder::new(dir.path()).config();
    // Its own directory, so revoking write on it does not also stop the store
    // from taking the marker this test needs written.
    let registry_dir = dir.path().join("registry");
    std::fs::create_dir_all(&registry_dir).unwrap();
    cfg.registry_path = registry_dir.join("registry.json");
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(ConfirmingLauncher)).unwrap());
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&cfg.registry_path, "proj-aaaa", ResidentState::Running);
    {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .apply("proj-aaaa", &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&registry_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    tunel_cp::testing::drain_marks_once(&cp);
    assert_eq!(
        link.records("stopped").len(),
        1,
        "the marker was not written at all, so this test never reached the window it is about"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&registry_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(
        tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .len(),
        1,
        "the strike-off landed after all; this test is no longer about anything"
    );

    tunel_cp::testing::drain_marks_once(&cp);

    assert_eq!(
        link.records("stopped").len(),
        2,
        "a mark whose strike-off never landed was dropped instead of written again"
    );
    assert!(
        tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .is_empty()
    );
}

/// A mark recorded while a drain is running survives it.
///
/// The drain removes **by identity**, never by clearing the queue, because the
/// write and the removal are two registry transactions and a one-shot CLI can
/// append between them — which is exactly what this does, from a second
/// `Registry` handle, while the drain is mid-write. A version that cleared the
/// queue passes every other test in this file and loses this record.
///
/// The interleaving is not assumed and is not raced for, either. The drain is
/// held open at its first mark by `on_mark_written` and released once the append
/// has landed, so the overlap is a fact of the test rather than something it
/// hopes for. It used to watch the trace until the drain had written *something*
/// and append then, which under load could observe the first write only after
/// the last had gone in — nothing interleaved, and a failure on the vacuity
/// guard rather than on the behaviour.
///
/// Read back from the store rather than the link: the point is what was
/// recorded, and a burst this size can outrun the outbox's cap.
///
/// Its own model id, not this file's usual `proj-aaaa`: the hook is one per
/// process and this binary's tests run as threads, so an id another test drains
/// would stop a drain that never asked to be stopped.
#[test]
fn a_mark_recorded_while_a_drain_runs_survives_it() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let _link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(
        &cfg.registry_path,
        "proj-interleaved",
        ResidentState::Stopped,
    );

    // A long queue, so the drain's write loop is wide enough to land inside
    // deliberately rather than by luck. Each round trip owes two marks: a
    // relaunch of a stopped session, and the confirmed kill that stops it
    // again.
    let rounds = 30;
    {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&cfg.registry_path).unwrap();
        for _ in 0..rounds {
            registry
                .apply("proj-interleaved", &tunel_cp::lifecycle::Event::Launched)
                .unwrap();
            registry
                .apply(
                    "proj-interleaved",
                    &tunel_cp::lifecycle::Event::KillConfirmed,
                )
                .unwrap();
        }
    }
    let owed = 2 * rounds;
    assert_eq!(
        tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get("proj-interleaved")
            .unwrap()
            .marks_owed
            .len(),
        owed,
        "the queue is capped below what this test needs; lower `rounds`"
    );

    let store = tunel_cp::store::TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    let written = || {
        store
            .range("trace/proj-interleaved", 0, u64::MAX)
            .unwrap()
            .len()
    };

    // The drain stops after its first mark and waits to be let go. Both ends are
    // taken once and then dropped, so every later drain in this test — the one
    // at the foot of it, and any the daemon runs — passes straight through.
    let (reached_first_mark, at_first_mark) = std::sync::mpsc::channel();
    let (release, wait_to_be_released) = std::sync::mpsc::channel::<()>();
    let ends = std::sync::Mutex::new(Some((reached_first_mark, wait_to_be_released)));
    tunel_cp::daemon::on_mark_written(Some(Arc::new(move |model_id: &str, written: usize| {
        if model_id != "proj-interleaved" || written != 1 {
            return;
        }
        let Some((reached, wait)) = ends
            .lock()
            .expect("the drain's end of the handshake")
            .take()
        else {
            return;
        };
        reached.send(()).expect("the test is waiting on this");
        let _ = wait.recv();
    })));

    let draining = std::thread::spawn({
        let cp = cp.clone();
        move || tunel_cp::testing::drain_marks_for(&cp, "proj-interleaved")
    });
    at_first_mark
        .recv_timeout(WAIT)
        .expect("the drain never wrote a first mark to interleave with");
    // The append a one-shot CLI would make: its own registry handle, its own
    // read-modify-write, knowing nothing about the drain in flight.
    let appended = {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .apply("proj-interleaved", &tunel_cp::lifecycle::Event::Launched)
            .unwrap();
        registry
            .get("proj-interleaved")
            .unwrap()
            .marks_owed
            .last()
            .unwrap()
            .id
            .clone()
    };
    let mid = written();
    release.send(()).expect("the drain is waiting on this");
    draining.join().unwrap();
    tunel_cp::daemon::on_mark_written(None);

    assert!(
        mid < owed,
        "the drain had already finished before this test appended anything, so nothing was \
         interleaved"
    );
    let survivors: Vec<String> = tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get("proj-interleaved")
        .unwrap()
        .marks_owed
        .iter()
        .map(|owed| owed.id.clone())
        .collect();
    assert_eq!(
        survivors,
        vec![appended],
        "the drain struck off a mark it had not written"
    );

    tunel_cp::testing::drain_marks_for(&cp, "proj-interleaved");
    assert_eq!(
        written(),
        owed + 1,
        "the mark recorded during the drain never reached the trace"
    );
}

/// Several drains for one model, running at the same moment, write each of its
/// marks exactly once.
///
/// The daemon drains from several threads — a stop it handled itself, a shim
/// closing, a shim connecting, the reconciliation pass — and a queue a one-shot
/// CLI left behind is visible to all of them at once. The per-model gate is
/// what has to make this pass: without it two threads read the same queue and
/// both write it, because `outbox.publish` serializes sequence *assignment* and
/// performs no dedup of what gets a sequence, and the transaction that strikes
/// an obligation off necessarily happens after the write rather than inside it.
///
/// A long queue, so the window each drain spends between reading and striking
/// off is wide enough that an unguarded second thread lands in it every time
/// rather than once in a while. Read back from the store rather than the link,
/// because what is under test is what was recorded and a burst this size can
/// outrun the outbox's cap.
#[test]
fn concurrent_drains_for_one_model_write_each_mark_once() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let _link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&cfg.registry_path, "proj-aaaa", ResidentState::Stopped);

    let rounds = 30;
    {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&cfg.registry_path).unwrap();
        for _ in 0..rounds {
            registry
                .apply("proj-aaaa", &tunel_cp::lifecycle::Event::Launched)
                .unwrap();
            registry
                .apply("proj-aaaa", &tunel_cp::lifecycle::Event::KillConfirmed)
                .unwrap();
        }
    }
    let owed = 2 * rounds;

    let drainers: Vec<_> = (0..4)
        .map(|_| {
            let cp = cp.clone();
            std::thread::spawn(move || tunel_cp::testing::drain_marks_for(&cp, "proj-aaaa"))
        })
        .collect();
    for drainer in drainers {
        drainer.join().unwrap();
    }

    let store = tunel_cp::store::TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    assert_eq!(
        store.range("trace/proj-aaaa", 0, u64::MAX).unwrap().len(),
        owed,
        "concurrent drains wrote this session's marks more than once each"
    );
    assert!(
        tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .is_empty()
    );
}

/// A mark the store refuses stays owed, because it is struck off only after it
/// is written and never before.
///
/// This is the other half of the trade `a_mark_written_and_not_struck_off_is_
/// written_again_rather_than_lost` states: the order is write-then-remove, so
/// the failure this design can produce is a duplicate and never a loss. Strike
/// off first and this record is gone from the account with nothing anywhere
/// having said what happened to the session.
#[test]
fn a_mark_the_store_refuses_stays_owed() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    register_at(&cfg.registry_path, "proj-aaaa", ResidentState::Running);
    {
        let mut registry =
            tunel_cp::registry::Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .apply("proj-aaaa", &tunel_cp::lifecycle::Event::KillConfirmed)
            .unwrap();
    }
    // The store refuses every append: the channel has no file yet, so a
    // directory with no write bit is enough to stop one being created.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&cfg.store_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    tunel_cp::testing::drain_marks_for(&cp, "proj-aaaa");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&cfg.store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(
        tunel_cp::registry::Registry::load_or_create(&cfg.registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .marks_owed
            .len(),
        1,
        "a mark the store never took was struck off anyway, and the account has lost it"
    );
    // And the operator hears about it, the same alert any store failure raises.
    assert!(link
        .notifications()
        .contains(&("trace_store_failed".to_string(), None)));

    // Once the store works, the mark that was held over is written.
    tunel_cp::testing::drain_marks_for(&cp, "proj-aaaa");
    assert_eq!(link.records("stopped").len(), 1);
}

/// The first body of `kind` to actually cross the link, waiting for one rather
/// than assuming it has already arrived: every frame here is published from a
/// daemon thread this test does not drive, so reading once would be a race.
fn first_body(link: &tunel_cp::testing::CollectedLink, kind: &str) -> serde_json::Value {
    wait(&format!("a {kind} frame on the link"), || {
        Ok(link.bodies(kind).into_iter().next())
    })
}

/// The keys of a body, sorted, for asserting on a whole shape rather than on
/// the fields a test happened to think of. A body that gained a field nobody
/// on the other side reads is exactly what a typed payload exists to stop.
fn keys(body: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = body
        .as_object()
        .unwrap_or_else(|| panic!("a body that is not an object: {body}"))
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

/// The heartbeat is the whole of the phone's evidence that the kill switch is
/// still there: the app raises "the kill switch may be down" from the *absence*
/// of one and from nothing else, and a heartbeat its reader cannot parse is
/// indistinguishable from a heartbeat that never came. Nothing goes red; the
/// warning simply stops being available at the moment it is wanted.
///
/// So the shape is pinned whole — the one millisecond stamp the reader was
/// written against, and no second field for it to have to decide about.
#[test]
fn the_heartbeat_the_kill_switch_alarm_watches_is_one_millisecond_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let cp = CpBuilder::new(dir.path())
        .launcher(Arc::new(ConfirmingLauncher))
        .bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    // Read before the beat and after the body is in hand, so the stamp is
    // bracketed by real readings of the same clock rather than compared
    // against a constant that would pass for any number at all.
    let before = proto::frame::now_ms();
    tunel_cp::testing::spawn_daemon_loops(&cp);

    let body = first_body(&link, proto::payload::HEARTBEAT);
    let after = proto::frame::now_ms();
    assert_eq!(
        keys(&body),
        vec!["t".to_string()],
        "the heartbeat is not the shape its reader parses: {body}"
    );
    let beat = proto::payload::Heartbeat::from_body(&body)
        .unwrap_or_else(|err| panic!("the heartbeat did not read back as its own type: {err}"));
    assert_eq!(
        beat.to_body(),
        body,
        "the heartbeat's declared type does not write out what the daemon sent"
    );
    let t = beat.t;
    assert!(
        (before..=after).contains(&t),
        "the heartbeat's stamp is not a reading of this clock: {t} is outside {before}..={after}"
    );
    tunel_cp::testing::shutdown(&cp);
}

/// The activity map is the screen the operator reads to decide whether a stop
/// worked, and every word on it is a wire word the app matches on directly.
/// `handed-off` is the one that bites: the lifecycle states are kebab-case on
/// the wire while the `tunel` record subtypes beside them are snake_case, and a
/// row whose state the app does not recognise is a session it cannot offer the
/// right action for.
///
/// The row is asserted whole, including the fields it must *not* carry: a
/// `reason` is omitted rather than sent as null, deliberately, and a row that
/// started carrying an explicit null would make every reader handle a field
/// that is absent from almost every row.
///
/// This map is *built* from `proto::payload::Activity`, like the heartbeat and
/// the exit beside it: `Registry::models_body` returns one and
/// `Trace::with_pending_approval_counts` annotates the same value, so the
/// declaration and the construction are one thing rather than two that agree.
/// What this test still adds is the half a type cannot state — that the map
/// reaching the wire is the one the registry composed, in the words the phone
/// matches on, having crossed the publisher and the outbox unaltered.
#[test]
fn the_activity_map_carries_each_row_in_the_words_the_phone_matches_on() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    // A short interval, because a tick can legitimately publish no map at all:
    // the registry is taken with a *non-blocking* attempt, and the
    // reconciliation pass that starts on its own thread at the same moment
    // holds it. On the default ten-second interval that race costs this test
    // ten seconds; here it costs a tick.
    let builder = CpBuilder::new(dir.path())
        .heartbeat_ms(100)
        .launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    // Registered before the loops start, so the first map the daemon publishes
    // already has this row in it.
    register_at(&cfg.registry_path, "proj-mapped", ResidentState::HandedOff);
    tunel_cp::testing::spawn_daemon_loops(&cp);

    let body = first_body(&link, proto::payload::MODELS);
    assert_eq!(
        keys(&body),
        vec!["models".to_string()],
        "the activity map is not the shape its reader parses: {body}"
    );
    let map = proto::payload::Activity::from_body(&body)
        .unwrap_or_else(|err| panic!("the activity map did not read back as its own type: {err}"));
    assert_eq!(
        map.to_body(),
        body,
        "the map's declared type does not write out what the daemon sent"
    );
    let rows = body["models"]
        .as_array()
        .unwrap_or_else(|| panic!("the map's rows are not a list: {body}"));
    let row = rows
        .iter()
        .find(|row| row["id"] == "proj-mapped")
        .unwrap_or_else(|| panic!("the registered resident is not on the map: {body}"));
    assert_eq!(
        keys(row),
        vec![
            "authority_owner_id".to_string(),
            "capabilities".to_string(),
            "created_at".to_string(),
            "dir".to_string(),
            "execution_kind".to_string(),
            "execution_owner_id".to_string(),
            "id".to_string(),
            "last_activity".to_string(),
            "name".to_string(),
            "origin".to_string(),
            "state".to_string(),
            "workspace_id".to_string(),
            "workspace_label".to_string(),
        ],
        "the map's row is not the shape its reader parses: {row}"
    );
    assert_eq!(
        row["authority_owner_id"], "proj-mapped",
        "the row does not carry its independent authority owner: {row}"
    );
    assert_eq!(
        row["capabilities"],
        serde_json::json!({"coordinator": false, "can_spawn": false}),
        "the compatibility-only spawn field is not false: {row}"
    );
    assert_eq!(
        row["execution_kind"], "independent",
        "the row's execution kind is not the independent wire value: {row}"
    );
    assert_eq!(
        row["execution_owner_id"], "proj-mapped",
        "the row does not identify its execution owner: {row}"
    );
    assert_eq!(row["name"], "proj-mapped");
    assert_eq!(row["origin"], "operator");
    assert_eq!(row["workspace_label"], "proj-mapped");
    assert_eq!(
        row["state"], "handed-off",
        "the map's state is not the kebab-case wire word the app matches on: {row}"
    );
    assert_eq!(
        row["dir"], "/nonexistent/proj-mapped",
        "a row that leads with an id tells the operator nothing they recognise: {row}"
    );
    assert!(
        row["created_at"].is_u64() && row["last_activity"].is_u64(),
        "the map's timestamps are not whole milliseconds: {row}"
    );
    tunel_cp::testing::shutdown(&cp);
}

/// A control plane with its adapter served, a collecting link, and one record
/// already registered in `state` — the shape all three exit tests below share.
struct AnExitingResident {
    cp: Arc<Cp>,
    link: tunel_cp::testing::CollectedLink,
    adapter: std::path::PathBuf,
    id: String,
}

fn a_registered_resident(
    dir: &std::path::Path,
    model_id: &str,
    state: ResidentState,
) -> AnExitingResident {
    let listener = std::os::unix::net::UnixListener::bind(dir.join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir).launcher(Arc::new(ConfirmingLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    let runner = cp.clone();
    std::thread::spawn(move || {
        let _ = tunel_cp::testing::serve_adapter(runner);
    });
    register_at(&cfg.registry_path, model_id, state);
    AnExitingResident {
        cp,
        link,
        adapter: cfg.adapter_socket,
        id: model_id.to_string(),
    }
}

/// A harness that reports its own exit reports a code with it, and the code the
/// harness gave is the code that crosses the link. Anything else would be the
/// server inventing an account of how a session ended.
#[test]
fn a_harness_reporting_its_own_exit_puts_that_code_on_the_wire() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let live = a_registered_resident(dir.path(), "proj-coded", ResidentState::Running);

    let mut shim = std::os::unix::net::UnixStream::connect(&live.adapter).unwrap();
    writeln!(
        shim,
        "{}",
        serde_json::json!({ "op": "exited", "model_id": live.id, "code": 42 })
    )
    .unwrap();
    shim.flush().unwrap();

    let body = first_body(&live.link, proto::payload::RESIDENT_EXITED);
    assert_eq!(
        body,
        serde_json::json!({ "model_id": "proj-coded", "code": 42 }),
        "a reported exit did not reach the phone as the code the harness reported"
    );
    let exit = proto::payload::ResidentExited::from_body(&body)
        .unwrap_or_else(|err| panic!("the exit did not read back as its own type: {err}"));
    assert_eq!(exit.code, Some(42));
    // The harness saying it ended is the end confirmed, so it is pushed — once.
    // The per-model drain enters the stop gate even after its debt is cleared,
    // waiting for the adapter's drain to enqueue the push before it returns.
    tunel_cp::testing::drain_marks_for(&live.cp, &live.id);
    assert_eq!(
        live.link.notifications(),
        vec![(
            proto::payload::RESIDENT_EXITED.to_string(),
            Some("proj-coded".to_string())
        )],
        "a harness reporting its own exit must push exactly one notification"
    );
    tunel_cp::testing::shutdown(&live.cp);
}

/// A resident killed in its cgroup never gets to report anything, so its end is
/// read from the socket closing and there is no code to send. That absence is
/// sent as an explicit null and must stay one: a `code` narrowed to a plain
/// integer would have to invent a value here, and `0` is the one number that
/// already means the opposite — a session that finished cleanly.
#[test]
fn an_exit_no_harness_reported_carries_a_null_code_rather_than_a_zero() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let live = a_registered_resident(dir.path(), "proj-vanished", ResidentState::Running);

    let mut shim = std::os::unix::net::UnixStream::connect(&live.adapter).unwrap();
    writeln!(
        shim,
        "{}",
        serde_json::json!({
            "op": "trace",
            "model_id": live.id,
            "record": { "type": "assistant" },
        })
    )
    .unwrap();
    shim.flush().unwrap();
    // The close is only the end of a connection once there is one to end. A
    // stream dropped before its first message was handled binds nothing, and
    // the close path returns without ever reaching the announcement.
    wait(
        "the shim to register, without which dropping it tests nothing",
        || Ok(tunel_cp::testing::shim_is_connected(&live.cp, &live.id).then_some(())),
    );
    drop(shim);

    let body = first_body(&live.link, proto::payload::RESIDENT_EXITED);
    assert_eq!(
        body,
        serde_json::json!({ "model_id": "proj-vanished", "code": serde_json::Value::Null }),
        "an end nobody reported a code for did not say so"
    );
    let exit = proto::payload::ResidentExited::from_body(&body)
        .unwrap_or_else(|err| panic!("the exit did not read back as its own type: {err}"));
    assert_eq!(
        exit.code, None,
        "the absent code read back as a number, which is a code the harness never gave"
    );
    assert_eq!(
        exit.to_body(),
        body,
        "the null is the shape, not an omission: a type that dropped it would \
         leave the reader unable to tell a missing field from a missing code"
    );
    tunel_cp::testing::shutdown(&live.cp);
}
