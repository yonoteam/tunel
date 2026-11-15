//! The deploy watchdog (`crates/tunel-updated/src/watchdog.rs`), driven
//! through its own API over a real `Store` in a temporary tree, with an
//! injected clock and a fake restarter. Nothing here touches a real unit,
//! `/etc/tunel` or `/usr/local/bin`.
//!
//! A "restart of the updater" is a second `Watchdog` built over the same
//! directories after the first is dropped, which is what a new process
//! finds: the store on disk and nothing else.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use proto::testing::{wait, window};
use proto::update::{DeployOutcome, DeployResult, DeployTarget, UpdaterToTun};
use sha2::{Digest, Sha256};
use tunel_updated::bundle::{PREFIX_PWA, PREFIX_TUNEL_CP, PREFIX_TUNNELD};
use tunel_updated::card::current_publishable_state;
use tunel_updated::install::Operator;
use tunel_updated::store::{
    LogEntry, LogEvent, RollbackFailedFlag, StagedMeta, Store, WatchdogPhase, WatchdogState,
};
use tunel_updated::verify::VerifiedDeploy;
use tunel_updated::watchdog::{
    Clock, CommitOutcome, Restarter, Watchdog, BOOT_POLL, BOOT_WAIT, COMMIT_WINDOW, INSTALL_FAILED,
    NO_DEVICE_REACHED,
};

const T0: u64 = 1_000_000;
const LIVE_BUILD: &str = "tunel-shell-111111111111";
const CANDIDATE_BUILD: &str = "tunel-shell-222222222222";

// --------------------------------------------------------------- fakes

/// Wall-clock milliseconds a test sets; `pause` advances it instantly.
struct FakeClock(AtomicU64);

impl FakeClock {
    fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn pause(&self, d: Duration) {
        self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
    }
}

/// Records every restart (by label) and every ask of the user manager
/// (`"manager?"`), in order. Fails the labels in `fail`, each once. The
/// user manager answers from the `manager_answers_on`-th ask on (`None`:
/// never). `block_on`, when set, makes that label's next restart announce
/// itself on `entered` and wait for `release`.
/// A label to block on, where to announce it, and what releases it.
type Blocker = (String, mpsc::Sender<()>, mpsc::Receiver<()>);

#[derive(Default)]
struct FakeRestarter {
    calls: Mutex<Vec<String>>,
    /// Every restart's `(label, argv)`, in order.
    commands: Mutex<Vec<(String, Vec<String>)>>,
    fail: Mutex<Vec<String>>,
    manager_answers_on: Mutex<Option<usize>>,
    asks: AtomicU64,
    block_on: Mutex<Option<Blocker>>,
    panic_on: Mutex<Option<String>>,
}

impl FakeRestarter {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn restarts(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c != "manager?")
            .collect()
    }
    fn fail_next(&self, labels: &[&str]) {
        *self.fail.lock().unwrap() = labels.iter().map(|s| s.to_string()).collect();
    }
}

impl Restarter for FakeRestarter {
    fn restart(&self, label: &str, command: &[String], limit: Duration) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(label.to_string());
        self.commands
            .lock()
            .unwrap()
            .push((label.to_string(), command.to_vec()));
        if self.panic_on.lock().unwrap().as_deref() == Some(label) {
            *self.panic_on.lock().unwrap() = None;
            panic!("simulated crash of the updater during the {label} restart");
        }
        let blocker = {
            let mut slot = self.block_on.lock().unwrap();
            if slot.as_ref().is_some_and(|(l, _, _)| l == label) {
                slot.take()
            } else {
                None
            }
        };
        if let Some((_, entered, release)) = blocker {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
        let mut fail = self.fail.lock().unwrap();
        if let Some(i) = fail.iter().position(|l| l == label) {
            fail.remove(i);
            anyhow::bail!("did not finish within {} seconds", limit.as_secs());
        }
        Ok(())
    }
    fn manager_answers(&self) -> bool {
        self.calls.lock().unwrap().push("manager?".to_string());
        let n = self.asks.fetch_add(1, Ordering::SeqCst) as usize + 1;
        match *self.manager_answers_on.lock().unwrap() {
            Some(on) => n >= on,
            None => false,
        }
    }
}

// ------------------------------------------------------------- harness

/// A temporary machine: a store, a live `bin/` and `pwa/`, and the fakes.
struct Machine {
    _root: tempfile::TempDir,
    store_dir: PathBuf,
    bin: PathBuf,
    pwa: PathBuf,
    clock: Arc<FakeClock>,
    restarter: Arc<FakeRestarter>,
    gate: Arc<Mutex<()>>,
    store: Arc<Store>,
}

impl Machine {
    /// A live build: three binaries, a PWA with a nested file, a served
    /// `sw.js` carrying [`LIVE_BUILD`], and a provisioned `vapid-pub.txt`.
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store_dir = root.path().join("store");
        let bin = root.path().join("bin");
        let pwa = root.path().join("pwa");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(pwa.join("assets")).unwrap();
        for name in ["tunneld", "tunel-cp", "tunel-resident"] {
            fs::write(bin.join(name), format!("{name}-live")).unwrap();
        }
        fs::write(pwa.join("app.js"), "live app").unwrap();
        fs::write(pwa.join("sw.js"), format!("const C = '{LIVE_BUILD}';")).unwrap();
        fs::write(pwa.join("assets/old.css"), "live css").unwrap();
        fs::write(pwa.join("vapid-pub.txt"), "vapid-key").unwrap();
        let store = Arc::new(Store::open(&store_dir).unwrap());
        Self {
            _root: root,
            store_dir,
            bin,
            pwa,
            clock: Arc::new(FakeClock(AtomicU64::new(T0))),
            restarter: Arc::new(FakeRestarter::default()),
            gate: Arc::new(Mutex::new(())),
            store,
        }
    }

    fn watchdog(&self) -> Watchdog {
        Watchdog::new(
            Arc::clone(&self.store),
            Arc::clone(&self.gate),
            self.bin.clone(),
            self.pwa.clone(),
            Arc::clone(&self.clock) as Arc<dyn Clock>,
            Arc::clone(&self.restarter) as Arc<dyn Restarter>,
            Operator::parse("alice").unwrap(),
        )
    }

    /// What a restarted updater sees: the same directories, a fresh store
    /// handle, and a fresh restarter record.
    fn restart_updater(&mut self) {
        // The old handle must be dropped before reopening: a second open in
        // this process would wait on the first one's lock.
        let placeholder = Arc::new(Store::open(&self._root.path().join("placeholder")).unwrap());
        let old = std::mem::replace(&mut self.store, placeholder);
        drop(old);
        self.store = Arc::new(Store::open(&self.store_dir).unwrap());
        self.restarter = Arc::new(FakeRestarter::default());
    }

    fn read(&self, path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn log(&self) -> Vec<LogEntry> {
        self.store.log_entries().unwrap()
    }

    fn count(&self, event: LogEvent) -> usize {
        self.log().iter().filter(|e| e.event == event).count()
    }

    fn published(&self) -> DeployResult {
        match current_publishable_state(&self.store, self.clock.now_ms()) {
            Some(UpdaterToTun::Result(r)) => r,
            other => panic!("expected a published result, got {other:?}"),
        }
    }
}

/// A bundle and the `VerifiedDeploy` for it, staged and consumed for real.
struct Candidate {
    verified: VerifiedDeploy,
    retained: tunel_updated::store::RetainedBundle,
}

fn candidate(store: &Store, seed: &str, with_pwa: bool) -> Candidate {
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        ("bin/tunneld".into(), format!("tunneld-{seed}").into_bytes()),
        (
            "bin/tunel-cp".into(),
            format!("tunel-cp-{seed}").into_bytes(),
        ),
    ];
    if with_pwa {
        entries.push(("pwa/app.js".into(), format!("app-{seed}").into_bytes()));
        entries.push((
            "pwa/sw.js".into(),
            format!("const C = '{CANDIDATE_BUILD}';").into_bytes(),
        ));
        entries.push(("pwa/added.js".into(), b"added by the candidate".to_vec()));
        entries.push(("pwa/newdir/deep.js".into(), b"also added".to_vec()));
    }
    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in &entries {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, path, &content[..])
            .unwrap();
    }
    let bytes = builder.into_inner().unwrap();
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("incoming.bundle");
    fs::write(&path, &bytes).unwrap();
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    let request_id = hex::encode(raw);
    store
        .record_stage(
            StagedMeta {
                request_id: request_id.clone(),
                sha256: sha256.clone(),
                targets: vec![],
                staged_at: 0,
                expires_at: u64::MAX,
                provenance: "test".into(),
                claimed_commit: None,
                claimed_summary: None,
            },
            &path,
        )
        .unwrap();
    let serial = store.next_serial().unwrap();
    let (_meta, retained) = store.consume_pending(serial).unwrap();
    let mut targets = vec![
        DeployTarget {
            name: PREFIX_TUNNELD.into(),
            bytes: 1,
        },
        DeployTarget {
            name: PREFIX_TUNEL_CP.into(),
            bytes: 1,
        },
    ];
    if with_pwa {
        targets.push(DeployTarget {
            name: PREFIX_PWA.into(),
            bytes: 1,
        });
    }
    Candidate {
        verified: VerifiedDeploy {
            request_id,
            bundle_sha256: sha256,
            serial,
            targets,
        },
        retained,
    }
}

/// Installs `c` the way `card::run_response` does: holding the gate.
fn install(m: &Machine, c: Candidate) -> (String, Vec<DeployResult>) {
    let wd = m.watchdog();
    let request_id = c.verified.request_id.clone();
    let mut published = Vec::new();
    {
        let _gate = wd.lock_gate();
        wd.install_holding_gate(&c.verified, c.retained, &mut |r| published.push(r));
    }
    (request_id, published)
}

fn install_to_awaiting(m: &Machine, seed: &str) -> String {
    let c = candidate(&m.store, seed, true);
    let (request_id, published) = install(m, c);
    assert_eq!(
        published.iter().map(|r| r.outcome).collect::<Vec<_>>(),
        vec![DeployOutcome::AwaitingCommit],
        "{published:?}"
    );
    request_id
}

/// The argv of every `tunel-cp` restart the fake recorded.
fn tunel_cp_commands(r: &FakeRestarter) -> Vec<Vec<String>> {
    r.commands
        .lock()
        .unwrap()
        .iter()
        .filter(|(label, _)| label == "tunel-cp")
        .map(|(_, command)| command.clone())
        .collect()
}

fn assert_names_alice(commands: &[Vec<String>], what: &str) {
    assert!(!commands.is_empty(), "{what}: no tunel-cp restart recorded");
    for command in commands {
        assert_eq!(
            command.get(4).map(String::as_str),
            Some("alice@"),
            "{what}: {command:?}"
        );
    }
}

fn deadline_ms() -> u64 {
    T0 + COMMIT_WINDOW.as_millis() as u64
}

// ------------------------------------------------- snapshot and restore

/// Property: the copy taken aside holds the live build as it was *before*
/// the install — every binary and the whole managed PWA directory, nested
/// files included, less the preserved key — and when the install's first
/// file write fails, that copy is what the rollback puts back.
///
/// Mutation: in `install_holding_gate`, skip `self.snapshot()` (treat it as
/// done). Run: no `previous/` exists, and reading the copied `tunneld`
/// fails. Taking the copy any later than the first write is the same
/// failure: by then there is nothing for the rollback to put back.
#[test]
fn the_copy_is_the_live_build_from_before_the_first_write() {
    let m = Machine::new();
    let c = candidate(&m.store, "first", true);
    // A directory where the candidate's tunel-cp goes: tunneld is written
    // first, then tunel-cp's rename fails.
    fs::remove_file(m.bin.join("tunel-cp")).unwrap();
    fs::create_dir(m.bin.join("tunel-cp")).unwrap();
    let (_id, published) = install(&m, c);

    let previous = m.store.previous_dir();
    assert_eq!(m.read(&previous.join("bin/tunneld")), "tunneld-live");
    assert_eq!(
        m.read(&previous.join("bin/tunel-resident")),
        "tunel-resident-live"
    );
    assert_eq!(m.read(&previous.join("pwa/app.js")), "live app");
    assert_eq!(m.read(&previous.join("pwa/assets/old.css")), "live css");
    assert!(
        !previous.join("pwa/vapid-pub.txt").exists(),
        "the preserved key is never copied: it is kept in place instead"
    );

    assert_eq!(published.len(), 1);
    assert_eq!(published[0].outcome, DeployOutcome::RolledBack);
    assert_eq!(published[0].reason.as_deref(), Some(INSTALL_FAILED));
    assert_eq!(
        m.read(&m.bin.join("tunneld")),
        "tunneld-live",
        "the binary the failed install had already replaced is put back"
    );
}

/// Property: a restore *replaces* the PWA directory — a file and a
/// directory the candidate added are gone, a file it changed is back, a
/// file it never touched is back — while `vapid-pub.txt` is left exactly as
/// it is on disk, even though it changed after the copy was taken.
///
/// Mutation: in `install::replace_pwa_dir`, drop the `prune_absent` call
/// (leaving a plain `sync_pwa_dir`). Run: `added.js` survives and the
/// assertion fails. Second mutation: remove the preserve check from
/// `prune_absent`. Run: `vapid-pub.txt` is removed.
#[test]
fn a_restore_replaces_the_pwa_directory_and_keeps_preserved_files() {
    let m = Machine::new();
    install_to_awaiting(&m, "pwa");
    assert_eq!(m.read(&m.pwa.join("app.js")), "app-pwa");
    assert!(m.pwa.join("added.js").exists());
    fs::write(m.pwa.join("vapid-pub.txt"), "vapid-key-rotated").unwrap();

    m.clock.set(deadline_ms());
    m.watchdog().tick();

    assert_eq!(m.read(&m.pwa.join("app.js")), "live app");
    assert_eq!(
        m.read(&m.pwa.join("sw.js")),
        format!("const C = '{LIVE_BUILD}';")
    );
    assert_eq!(m.read(&m.pwa.join("assets/old.css")), "live css");
    assert!(
        !m.pwa.join("added.js").exists(),
        "a file the candidate added must go"
    );
    assert!(
        !m.pwa.join("newdir").exists(),
        "a directory it added must go"
    );
    assert_eq!(m.read(&m.pwa.join("vapid-pub.txt")), "vapid-key-rotated");
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
}

// ------------------------------------------------------- the state file

/// Property: `watchdog.json` is on disk, `installing`, by the time the
/// daemons restart; so an updater killed during a restart — after every
/// file was replaced — finds it at startup and rolls back.
///
/// Mutation: in `install_holding_gate`, skip `write_watchdog_state` for the
/// `installing` phase. Run: the restarted updater finds nothing to recover,
/// the candidate's bytes stay live, and the restore assertion fails.
#[test]
fn an_updater_killed_mid_install_rolls_back_at_startup() {
    let mut m = Machine::new();
    *m.restarter.panic_on.lock().unwrap() = Some("tunel-cp".into());
    let c = candidate(&m.store, "crash", true);
    let wd = m.watchdog();
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _gate = wd.lock_gate();
        wd.install_holding_gate(&c.verified, c.retained, &mut |_| {});
    }));
    assert!(crashed.is_err(), "the fake crashed the install");
    drop(wd);
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-crash");
    let state = m.store.watchdog_state().unwrap().expect("left on disk");
    assert_eq!(state.phase, WatchdogPhase::Installing);

    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(1);
    m.watchdog().recover_at_startup();

    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert!(!m.pwa.join("added.js").exists());
    assert!(m.store.watchdog_state().unwrap().is_none());
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RolledBack);
    assert_eq!(r.reason.as_deref(), Some(INSTALL_FAILED));
}

/// Property: after both restarts the state is `awaiting`, with a deadline
/// `COMMIT_WINDOW` from then, and `awaiting_commit` is published carrying
/// the bundle's own build id. `Installed` is not in the log.
///
/// Mutation: in `candidate_build`, never read the bundle's `sw.js`. Run:
/// the state carries `LIVE_BUILD` and the assertion fails. Second mutation:
/// append `Installed` just before the phase moves to `awaiting`. Run: the
/// `Installed` count assertion fails.
#[test]
fn after_both_restarts_the_install_awaits_with_the_bundles_build() {
    let m = Machine::new();
    let request_id = install_to_awaiting(&m, "await");
    assert_eq!(m.restarter.restarts(), vec!["tunel-cp", "tunneld"]);

    let state = m.store.watchdog_state().unwrap().unwrap();
    assert_eq!(state.request_id, request_id);
    assert_eq!(state.phase, WatchdogPhase::Awaiting);
    assert_eq!(state.deadline_ms, Some(deadline_ms()));
    assert_eq!(state.candidate_build.as_deref(), Some(CANDIDATE_BUILD));

    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::AwaitingCommit);
    assert_eq!(r.candidate_build.as_deref(), Some(CANDIDATE_BUILD));
    assert_eq!(m.count(LogEvent::Installed), 0);
    assert_eq!(m.count(LogEvent::Installing), 1);
}

/// Property: once the wait is past its deadline, a fresh connection is not
/// told "checking" — the rollback is due or under way, and a device that
/// reconnects during it must not be sent to the build being taken away.
/// Before the deadline it still is.
///
/// Mutation: drop the past-deadline arm in `current_publishable_state`.
/// Run: the state at the deadline still publishes `awaiting_commit`.
#[test]
fn an_awaiting_install_past_its_deadline_is_not_announced() {
    let m = Machine::new();
    install_to_awaiting(&m, "late");
    m.clock.set(deadline_ms() - 1);
    assert_eq!(m.published().outcome, DeployOutcome::AwaitingCommit);
    m.clock.set(deadline_ms());
    assert_eq!(
        current_publishable_state(&m.store, m.clock.now_ms()),
        None,
        "the state file still says awaiting"
    );
    assert!(m.store.watchdog_state().unwrap().is_some());
}

/// Property: a bundle carrying no `pwa/` leaves the live app served, so its
/// candidate build is the live `sw.js`'s id.
///
/// Mutation: make `candidate_build` open a file other than the live
/// `sw.js`. Run: the result carries no build and the assertion fails.
#[test]
fn a_bundle_without_pwa_awaits_with_the_live_build() {
    let m = Machine::new();
    let (_id, published) = install(&m, candidate(&m.store, "binonly", false));
    assert_eq!(published[0].outcome, DeployOutcome::AwaitingCommit);
    assert_eq!(published[0].candidate_build.as_deref(), Some(LIVE_BUILD));
}

// ------------------------------------------------------------- commits

/// Property: a matching commit in `awaiting` before the deadline appends
/// `Installed`, removes the state and the failure flag, and answers
/// `installed`. A repeat changes nothing.
///
/// Mutation: in `Watchdog::commit`, skip `remove_rollback_failed_flag`.
/// Run: the flag survives and `outstanding_rollback_failure` is true.
#[test]
fn a_matching_commit_confirms_and_a_repeat_is_idempotent() {
    let m = Machine::new();
    m.store
        .write_rollback_failed_flag(&RollbackFailedFlag {
            request_id: "earlier".into(),
            serial: 99,
            detail: None,
        })
        .unwrap();
    let request_id = install_to_awaiting(&m, "commit");
    m.clock.set(deadline_ms() - 1);

    let wd = m.watchdog();
    match wd.commit("phone-1", &request_id) {
        CommitOutcome::Accepted(r) => {
            assert_eq!(r.outcome, DeployOutcome::Installed);
            assert!(!r.outstanding_rollback_failure);
        }
        other => panic!("expected the commit accepted, got {other:?}"),
    }
    assert_eq!(m.count(LogEvent::Installed), 1);
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert!(m.store.rollback_failed_flag().unwrap().is_none());
    assert_eq!(m.published().outcome, DeployOutcome::Installed);

    assert_eq!(wd.commit("ipad-2", &request_id), CommitOutcome::Repeat);
    assert_eq!(m.count(LogEvent::Installed), 1, "a repeat appends nothing");
}

/// Property: a commit for another request, one while the install is still
/// `installing`, and one at or past the deadline are each ignored, leaving
/// the state as it was and appending nothing.
///
/// Mutation: in `Watchdog::commit`, drop the deadline check. Run: the late
/// commit is accepted and `Installed` appears.
#[test]
fn a_wrong_early_or_late_commit_is_ignored() {
    let m = Machine::new();
    let request_id = install_to_awaiting(&m, "ignored");
    let wd = m.watchdog();

    assert_eq!(wd.commit("phone", "someone-else"), CommitOutcome::Ignored);

    let mut installing = m.store.watchdog_state().unwrap().unwrap();
    let awaiting = installing.clone();
    installing.phase = WatchdogPhase::Installing;
    m.store.write_watchdog_state(&installing).unwrap();
    assert_eq!(wd.commit("phone", &request_id), CommitOutcome::Ignored);
    m.store.write_watchdog_state(&awaiting).unwrap();

    m.clock.set(deadline_ms());
    assert_eq!(wd.commit("phone", &request_id), CommitOutcome::Ignored);

    assert_eq!(m.count(LogEvent::Installed), 0);
    assert_eq!(m.store.watchdog_state().unwrap(), Some(awaiting));
}

/// Property: a commit that arrives while a restore holds the install gate
/// cannot report `installed`. The commit is sent with the clock *before*
/// the deadline, so only the gate stands between it and an acceptance: it
/// waits for the restore, then finds the state file gone.
///
/// Mutation: in `Watchdog::commit`, remove `let _gate = self.lock_gate();`.
/// Run: the commit reads the still-present `awaiting` state mid-restore,
/// is accepted, and the `Ignored` assertion fails.
#[test]
fn a_commit_during_a_restore_cannot_report_installed() {
    let m = Machine::new();
    let request_id = install_to_awaiting(&m, "race");
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *m.restarter.block_on.lock().unwrap() = Some(("tunel-cp".into(), entered_tx, release_rx));

    m.clock.set(deadline_ms());
    let wd = Arc::new(m.watchdog());
    let ticking = {
        let wd = Arc::clone(&wd);
        std::thread::spawn(move || wd.tick())
    };
    entered_rx.recv().unwrap(); // the restore is under way, holding the gate

    m.clock.set(deadline_ms() - 1); // the commit is "in time" by the clock
    let committing = {
        let wd = Arc::clone(&wd);
        let id = request_id.clone();
        std::thread::spawn(move || wd.commit("phone", &id))
    };
    window(
        Duration::from_millis(200),
        "a commit that ignored the gate would finish here",
    );
    assert!(
        !committing.is_finished(),
        "the commit must wait for the restore"
    );

    release_tx.send(()).unwrap();
    ticking.join().unwrap();
    assert_eq!(committing.join().unwrap(), CommitOutcome::Ignored);
    assert_eq!(m.count(LogEvent::Installed), 0);
    assert_eq!(m.published().outcome, DeployOutcome::RolledBack);
}

// --------------------------------------------------------------- timing

/// Property: with no card connection at all, the supervisor's deadline loop
/// alone rolls an unconfirmed install back once the deadline passes, with reason
/// `no_device_reached`.
///
/// Mutation: make `Watchdog::tick` return at once. Run: the wait for the
/// state file to go expires.
#[test]
fn with_no_connection_the_deadline_rolls_back() {
    let m = Machine::new();
    install_to_awaiting(&m, "nobody");
    let wd = Arc::new(m.watchdog());
    std::thread::spawn(move || wd.watch_deadline(Duration::from_millis(5)));

    m.clock.set(deadline_ms());
    let store = Arc::clone(&m.store);
    wait("the supervisor to roll back", || {
        Ok(store
            .watchdog_state()
            .map_err(|e| e.to_string())?
            .is_none()
            .then_some(()))
    });
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RolledBack);
    assert_eq!(r.reason.as_deref(), Some(NO_DEVICE_REACHED));
    assert_eq!(
        r.message,
        "No device confirmed the new build within 5 minutes."
    );
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
}

/// Property: an updater restart keeps the deadline written at the time:
/// a restart just before it still waits, and the original deadline — not a
/// fresh five minutes from the restart — is when it rolls back.
///
/// Mutation: in `recover_at_startup`'s `Awaiting` arm, rewrite the state
/// with a deadline of now + `COMMIT_WINDOW`. Run: the tick at the original
/// deadline finds it not yet due, and the rollback assertion fails.
#[test]
fn an_updater_restart_keeps_the_original_deadline() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "keep");
    m.clock.set(deadline_ms() - 60_000);
    m.restart_updater();
    m.watchdog().recover_at_startup();
    let state = m.store.watchdog_state().unwrap().expect("still waiting");
    assert_eq!(state.deadline_ms, Some(deadline_ms()));
    assert!(m.restarter.calls().is_empty(), "nothing restored");

    m.clock.set(deadline_ms() - 1);
    m.watchdog().tick();
    assert!(m.store.watchdog_state().unwrap().is_some());

    m.clock.set(deadline_ms());
    m.watchdog().tick();
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert_eq!(m.published().outcome, DeployOutcome::RolledBack);
    assert_eq!(
        m.restarter.calls(),
        vec!["tunel-cp", "tunneld"],
        "the boot wait belongs to startup recovery only, not to a running tick"
    );
}

/// Property: at startup an `awaiting` install past its deadline rolls back
/// (reason `no_device_reached`), after asking for the user manager.
///
/// Mutation: drop the `Awaiting if self.past_deadline(..)` arm of
/// `recover_at_startup`. Run: the state survives and the assertion fails.
#[test]
fn startup_rolls_back_an_awaiting_install_past_its_deadline() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "late");
    m.clock.set(deadline_ms() + 1);
    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(1);
    m.watchdog().recover_at_startup();
    assert!(m.store.watchdog_state().unwrap().is_none());
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RolledBack);
    assert_eq!(r.reason.as_deref(), Some(NO_DEVICE_REACHED));
    assert_eq!(
        r.message,
        "No device confirmed the new build within 5 minutes."
    );
    assert_eq!(m.restarter.calls(), vec!["manager?", "tunel-cp", "tunneld"]);
}

/// Property: a state file whose final log line is already there — the
/// updater died between appending it and removing the file — is only
/// removed: no restore, no restart, the confirmed build stays live.
///
/// Mutation: make `finished` false in `settle_if_decided`. Run: the
/// `awaiting` state past its deadline is rolled back, restarts are
/// recorded, and the assertions fail.
#[test]
fn startup_only_removes_a_state_file_whose_final_line_exists() {
    let mut m = Machine::new();
    let request_id = install_to_awaiting(&m, "settled");
    let state = m.store.watchdog_state().unwrap().unwrap();
    m.store
        .append_log(LogEntry {
            ts: T0,
            event: LogEvent::Installed,
            request_id: request_id.clone(),
            sha256: state.sha256.clone(),
            serial: Some(state.serial),
            sig: None,
            detail: None,
        })
        .unwrap();
    m.clock.set(deadline_ms() + 1);
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-settled");
    assert_eq!(m.published().outcome, DeployOutcome::Installed);
}

/// Property: recovery at startup waits for the user manager before the
/// rollback restarts `tunel-cp`, and the wait is bounded: a manager that
/// never answers is asked about `BOOT_WAIT / BOOT_POLL` times, then the
/// restart is tried anyway.
///
/// Mutation: in `Watchdog::restore`, drop the `wait_for_user_manager` call.
/// Run: the first case's calls start with `tunel-cp`. Second mutation: wait
/// ten times `BOOT_WAIT`. Run: the ask count assertion fails. (Removing the
/// bound outright was not run: against a manager that never answers it
/// loops for ever, growing the fake's call record without limit.)
#[test]
fn boot_recovery_waits_a_bounded_time_for_the_user_manager() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "boot");
    m.clock.set(deadline_ms());
    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(3);
    m.watchdog().recover_at_startup();
    assert_eq!(
        m.restarter.calls(),
        vec!["manager?", "manager?", "manager?", "tunel-cp", "tunneld"]
    );

    let mut m = Machine::new();
    install_to_awaiting(&m, "boot-never");
    m.clock.set(deadline_ms());
    m.restart_updater();
    let started = m.clock.now_ms();
    m.watchdog().recover_at_startup();
    let asks = m
        .restarter
        .calls()
        .iter()
        .filter(|c| *c == "manager?")
        .count() as u64;
    let polls = BOOT_WAIT.as_millis() as u64 / BOOT_POLL.as_millis() as u64;
    assert_eq!(asks, polls + 1, "bounded by BOOT_WAIT");
    assert!(m.clock.now_ms() - started >= BOOT_WAIT.as_millis() as u64);
    assert_eq!(m.restarter.restarts(), vec!["tunel-cp", "tunneld"]);
    assert_eq!(m.published().outcome, DeployOutcome::RolledBack);
}

// ------------------------------------------------------------- restarts

/// Property: a `tunel-cp` restart that overruns its limit leads straight to
/// the rollback, whose own restarts follow at once (in production, the
/// rollback's `systemctl restart` is what replaces the hung start). The
/// `tunneld` restart of the failed install is never attempted.
///
/// Mutation: in `install_holding_gate`, ignore a restart's result. Run: the
/// calls include the install's `tunneld` restart and the outcome is
/// `awaiting_commit`.
#[test]
fn a_restart_that_overruns_leads_to_a_rollback() {
    let m = Machine::new();
    m.restarter.fail_next(&["tunel-cp"]);
    let (_id, published) = install(&m, candidate(&m.store, "hung", true));
    assert_eq!(
        m.restarter.restarts(),
        vec!["tunel-cp", "tunel-cp", "tunneld"]
    );
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].outcome, DeployOutcome::RolledBack);
    assert_eq!(published[0].reason.as_deref(), Some(INSTALL_FAILED));
    assert!(
        published[0]
            .message
            .starts_with("Restarting tunel-cp failed or took longer than ")
            && published[0].message.ends_with(" seconds."),
        "{}",
        published[0].message
    );
    assert_eq!(m.read(&m.bin.join("tunel-cp")), "tunel-cp-live");
}

// ------------------------------------------------------ a failed restore

/// Starts from an install whose rollback fails (its `tunneld` restart),
/// returning the failed deploy's request id.
fn failed_rollback(m: &Machine) -> String {
    let request_id = install_to_awaiting(m, "doomed");
    m.restarter.fail_next(&["tunneld"]);
    m.clock.set(deadline_ms());
    m.watchdog().tick();
    request_id
}

/// Property: a failed restore writes `rollback-failed.json` naming the
/// deploy, appends `RollbackFailed`, removes the state, publishes
/// `rollback_failed`, and is never retried — not by the next tick, not by
/// an updater restart.
///
/// Mutation: in `roll_back`'s failure arm, delete the
/// `write_rollback_failed_flag` call. Run: the flag assertion fails. (The order of the three writes is pinned
/// by `every_interruption_of_a_failed_rollback_keeps_the_warning_and_never_restores`.)
#[test]
fn a_failed_restore_is_flagged_logged_and_not_retried() {
    let mut m = Machine::new();
    let request_id = failed_rollback(&m);
    let serial = m.log().last().unwrap().serial.unwrap();

    let flag = m.store.rollback_failed_flag().unwrap().expect("the flag");
    assert_eq!(flag.request_id, request_id);
    assert_eq!(flag.serial, serial);
    assert_eq!(m.count(LogEvent::RollbackFailed), 1);
    assert!(m.store.watchdog_state().unwrap().is_none());
    let r = m.published();
    assert_eq!(
        r.message,
        "No device confirmed the new build within 5 minutes. During the rollback, restarting tunneld failed or took longer than 120 seconds."
    );
    assert_eq!(r.outcome, DeployOutcome::RollbackFailed);
    assert!(r.outstanding_rollback_failure);

    let before = m.restarter.calls().len();
    m.clock.set(deadline_ms() + 60_000);
    m.watchdog().tick();
    assert_eq!(
        m.restarter.calls().len(),
        before,
        "no retry on the next tick"
    );
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.restarter.calls().is_empty(), "no retry after a restart");
    assert_eq!(m.count(LogEvent::RollbackFailed), 1);
}

/// Property: a restore whose files cannot be put back is a failed rollback
/// too, and no daemon is restarted onto a half-restored set.
///
/// Mutation: in `Watchdog::restore`, ignore `restore_files`'s error. Run:
/// the restarts run and the outcome reads `rolled_back`.
#[test]
fn a_restore_that_cannot_put_files_back_fails_without_restarting() {
    let m = Machine::new();
    install_to_awaiting(&m, "nofiles");
    fs::remove_dir_all(m.store.previous_dir()).unwrap();
    let before = m.restarter.calls().len();
    m.clock.set(deadline_ms());
    m.watchdog().tick();
    assert_eq!(m.restarter.calls().len(), before);
    assert_eq!(m.published().outcome, DeployOutcome::RollbackFailed);
}

/// Hand-builds the on-disk state a crash leaves after `step` of the three
/// writes a failed rollback makes (1: flag, 2: + log line, 3: + state
/// removed), over a real install left `awaiting`.
fn interrupted_failure(m: &Machine, step: u8) -> (String, WatchdogState) {
    let request_id = install_to_awaiting(m, "interrupted");
    let state = m.store.watchdog_state().unwrap().unwrap();
    let detail = Some("no_device_reached: the copy could not be restarted".to_string());
    m.store
        .write_rollback_failed_flag(&RollbackFailedFlag {
            request_id: request_id.clone(),
            serial: state.serial,
            detail: detail.clone(),
        })
        .unwrap();
    if step >= 2 {
        m.store
            .append_log(LogEntry {
                ts: T0,
                event: LogEvent::RollbackFailed,
                request_id: request_id.clone(),
                sha256: state.sha256.clone(),
                serial: Some(state.serial),
                sig: None,
                detail,
            })
            .unwrap();
    }
    if step >= 3 {
        m.store.remove_watchdog_state().unwrap();
    }
    (request_id, state)
}

/// Property: a crash after each of a failed rollback's three writes leaves,
/// after a restart, the warning present, exactly one `RollbackFailed`, no
/// state file, and **no second restore**; and a later deploy's watchdog
/// still arms and recovers normally, the warning staying through that
/// clean rollback and through another restart.
///
/// Mutation: in `settle_if_decided` (called from `recover_at_startup`),
/// disable the branch for a flag naming the state's deploy. Run: at step 1 the state is `awaiting` past its
/// deadline, so it is restored again and the "no second restore" assertion
/// fails. Second mutation: in `reconcile_flag`, remove a flag that has no
/// log line yet. Run: the same assertion fails at step 1, because the
/// state then reads as an ordinary unconfirmed install.
#[test]
fn every_interruption_of_a_failed_rollback_keeps_the_warning_and_never_restores() {
    for step in 1..=3u8 {
        let mut m = Machine::new();
        let (request_id, _state) = interrupted_failure(&m, step);
        m.clock.set(deadline_ms() + 1);
        m.restart_updater();
        m.watchdog().recover_at_startup();

        assert!(
            m.restarter.calls().is_empty(),
            "step {step}: no second restore"
        );
        assert_eq!(
            m.read(&m.bin.join("tunneld")),
            "tunneld-interrupted",
            "step {step}: files untouched"
        );
        assert!(m.store.watchdog_state().unwrap().is_none(), "step {step}");
        assert_eq!(m.count(LogEvent::RollbackFailed), 1, "step {step}");
        assert_eq!(
            m.store
                .rollback_failed_flag()
                .unwrap()
                .map(|f| f.request_id),
            Some(request_id.clone()),
            "step {step}: the warning"
        );
        let r = m.published();
        assert_eq!(r.outcome, DeployOutcome::RollbackFailed, "step {step}");
        assert!(r.outstanding_rollback_failure, "step {step}");

        // A later deploy still arms, and rolls back cleanly at its deadline.
        m.clock.set(T0);
        install_to_awaiting(&m, "later");
        assert!(m.published().outstanding_rollback_failure);
        m.clock.set(deadline_ms());
        m.watchdog().tick();
        let r = m.published();
        assert_eq!(r.outcome, DeployOutcome::RolledBack, "step {step}");
        assert!(
            r.outstanding_rollback_failure,
            "step {step}: survives a clean rollback"
        );
        assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-interrupted");

        m.restart_updater();
        m.watchdog().recover_at_startup();
        assert!(
            m.published().outstanding_rollback_failure,
            "step {step}: survives a restart"
        );
    }
}

/// Property: the flag is reconciled from the log at startup, before any
/// state handling: a terminal `RollbackFailed` with no later `Installed`
/// brings a lost flag back, and an `Installed` after it clears a stale one.
///
/// Mutation: make `reconcile_flag` return at once. Run: the lost flag is
/// not restored and the first assertion fails.
#[test]
fn startup_reconciles_the_flag_from_the_log() {
    let mut m = Machine::new();
    let request_id = failed_rollback(&m);
    m.store.remove_rollback_failed_flag().unwrap();
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert_eq!(
        m.store
            .rollback_failed_flag()
            .unwrap()
            .map(|f| f.request_id),
        Some(request_id.clone())
    );

    // A confirmed install recorded after it, its flag removal lost.
    let flag = m.store.rollback_failed_flag().unwrap().unwrap();
    m.store
        .append_log(LogEntry {
            ts: T0,
            event: LogEvent::Installed,
            request_id: "fixed".into(),
            sha256: "b".repeat(64),
            serial: Some(flag.serial + 1),
            sig: None,
            detail: None,
        })
        .unwrap();
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.rollback_failed_flag().unwrap().is_none());
}

/// Property: a commit interrupted after `Installed` was appended — flag and
/// state not yet removed — finishes at startup without a restore: the flag
/// clears and the state goes.
///
/// Mutation: drop the `Installed` case from `reconcile_flag`'s clearing
/// rule. Run: the flag survives the restart and the assertion fails.
#[test]
fn an_interrupted_commit_finishes_at_startup() {
    let mut m = Machine::new();
    let _failed = failed_rollback(&m);
    m.clock.set(T0);
    let request_id = install_to_awaiting(&m, "fix");
    let state = m.store.watchdog_state().unwrap().unwrap();
    m.store
        .append_log(LogEntry {
            ts: T0,
            event: LogEvent::Installed,
            request_id: request_id.clone(),
            sha256: state.sha256,
            serial: Some(state.serial),
            sig: None,
            detail: None,
        })
        .unwrap();
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.rollback_failed_flag().unwrap().is_none());
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-fix");
}

/// Property: a flag naming an older deploy does not stop a newer
/// `installing` state from recovering normally — it is restored.
///
/// Mutation: in `recover_at_startup`, return whenever any flag exists.
/// Run: the newer install is not rolled back and no restart is recorded.
#[test]
fn an_older_flag_does_not_stop_a_newer_install_recovering() {
    let mut m = Machine::new();
    failed_rollback(&m);
    m.clock.set(T0);
    install_to_awaiting(&m, "newer");
    let mut state = m.store.watchdog_state().unwrap().unwrap();
    state.phase = WatchdogPhase::Installing;
    state.deadline_ms = None;
    m.store.write_watchdog_state(&state).unwrap();
    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(1);
    m.watchdog().recover_at_startup();
    assert_eq!(m.restarter.restarts(), vec!["tunel-cp", "tunneld"]);
    assert!(m.store.watchdog_state().unwrap().is_none());
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RolledBack);
    assert!(r.outstanding_rollback_failure);
}

/// Property: only a confirmed install clears the warning. A clean
/// rollback does not (above); a commit does.
///
/// Mutation: also clear the flag in `roll_back`'s success arm. Run: the
/// first assertion fails.
#[test]
fn only_a_confirmed_install_clears_the_warning() {
    let m = Machine::new();
    failed_rollback(&m);
    m.clock.set(T0);
    install_to_awaiting(&m, "clean");
    m.clock.set(deadline_ms());
    m.watchdog().tick();
    assert!(m.store.rollback_failed_flag().unwrap().is_some());

    m.clock.set(T0);
    let request_id = install_to_awaiting(&m, "confirmed");
    assert!(matches!(
        m.watchdog().commit("phone", &request_id),
        CommitOutcome::Accepted(_)
    ));
    assert!(m.store.rollback_failed_flag().unwrap().is_none());
    assert!(!m.published().outstanding_rollback_failure);
}

// ------------------------------------------------------ review follow-ups

fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes nothing and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// Sets `path`'s mode.
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Property: a rollback whose state file cannot be removed is not restored
/// again by the next tick, even from a fresh `Watchdog` (no memory of the
/// first): the `RolledBack` line already in the log settles it, and the
/// tick only tries the removal again. One restart pair, not one per tick.
///
/// Mutation: in `Watchdog::tick`, skip `settle_if_decided`. Run: the second
/// tick restores and restarts again, and the restart count assertion fails.
#[test]
fn a_state_file_that_cannot_be_removed_is_restored_only_once() {
    if running_as_root() {
        eprintln!("skipping: root can unlink inside a read-only directory");
        return;
    }
    let m = Machine::new();
    install_to_awaiting(&m, "stuck");
    m.clock.set(deadline_ms());
    // The store directory read-only: the state file reads, the log appends
    // (the file exists), but the unlink fails.
    chmod(&m.store_dir, 0o500);
    m.watchdog().tick();
    m.watchdog().tick();
    m.watchdog().tick();
    chmod(&m.store_dir, 0o700);

    assert_eq!(
        m.restarter.restarts(),
        vec!["tunel-cp", "tunneld", "tunel-cp", "tunneld"],
        "the install's pair and exactly one rollback pair"
    );
    assert!(
        m.store.watchdog_state().unwrap().is_some(),
        "the unlink did fail"
    );
    assert_eq!(m.count(LogEvent::RolledBack), 1);
    m.watchdog().tick();
    assert!(
        m.store.watchdog_state().unwrap().is_none(),
        "removed once it can be"
    );
    assert_eq!(m.restarter.restarts().len(), 4);
}

/// Property: when neither the state file can be removed nor the final line
/// appended, the same process still restores only once: the supervisor
/// remembers what it rolled back.
///
/// Mutation: drop the `already` term from `settle_if_decided`. Run: every
/// tick restores again and the count assertion fails.
#[test]
fn a_rollback_whose_bookkeeping_fails_is_not_repeated_by_the_same_process() {
    if running_as_root() {
        eprintln!("skipping: root ignores the modes this test relies on");
        return;
    }
    let m = Machine::new();
    install_to_awaiting(&m, "nolog");
    m.clock.set(deadline_ms());
    let log = m.store_dir.join("log.jsonl");
    chmod(&log, 0o400);
    chmod(&m.store_dir, 0o500);
    let wd = m.watchdog();
    wd.tick();
    wd.tick();
    wd.tick();
    chmod(&m.store_dir, 0o700);
    chmod(&log, 0o600);
    assert_eq!(
        m.restarter.restarts().len(),
        4,
        "{:?}",
        m.restarter.restarts()
    );
    assert_eq!(m.count(LogEvent::RolledBack), 0, "the append did fail");
}

/// Property: `tick` never restores a deploy the failure flag names, even
/// with its state file still `awaiting` past the deadline (a crash between
/// the flag and the state removal): it appends the missing line and
/// removes the state.
///
/// Mutation: in `settle_if_decided`, never match the flag. Run: the tick
/// restores (restarts are recorded) and the assertion fails.
#[test]
fn a_tick_never_restores_a_deploy_whose_rollback_already_failed() {
    let m = Machine::new();
    interrupted_failure(&m, 1);
    let before = m.restarter.calls().len();
    m.clock.set(deadline_ms() + 1);
    m.watchdog().tick();
    assert_eq!(m.restarter.calls().len(), before, "no second restore");
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert_eq!(m.count(LogEvent::RollbackFailed), 1);
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-interrupted");
}

/// Property: at startup, a state file the flag names is removed even when
/// the missing `RollbackFailed` line cannot be appended; the flag still
/// carries the failure, and nothing is restored.
///
/// Mutation: in `settle_if_decided`, `return Settled::Decided` right after
/// a failed append (the old early return, without the removal). Run: the
/// state file survives and the assertion fails.
#[test]
fn startup_removes_a_decided_state_even_when_the_log_cannot_be_written() {
    let mut m = Machine::new();
    interrupted_failure(&m, 1);
    let log = m.store_dir.join("log.jsonl");
    fs::rename(&log, m.store_dir.join("log.jsonl.aside")).unwrap();
    fs::create_dir(&log).unwrap(); // appends and reads now fail
    m.clock.set(deadline_ms() + 1);
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert!(m.restarter.calls().is_empty(), "no restore");
    assert!(m.store.rollback_failed_flag().unwrap().is_some());
}

/// Property: `watchdog.json` is written before the first managed write.
/// Its directory entry is made a directory, so the atomic rename fails:
/// the install answers one `refused`, and every live file is untouched,
/// and nothing restarts.
///
/// Mutation: move the `installing` write after the file steps (ignore its
/// first write's error and write it just before the restarts). Run: the
/// files are replaced before anything fails, the install ends in a
/// rollback instead of one `refused`, and the outcome assertion fails.
#[test]
fn the_state_file_is_written_before_the_first_managed_write() {
    let m = Machine::new();
    let c = candidate(&m.store, "unrecorded", true);
    fs::create_dir(m.store_dir.join("watchdog.json")).unwrap();
    let (_id, published) = install(&m, c);
    assert_eq!(
        published.iter().map(|r| r.outcome).collect::<Vec<_>>(),
        vec![DeployOutcome::Refused],
        "{published:?}"
    );
    assert_eq!(
        published[0].message,
        "The updater could not save its install record."
    );
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert_eq!(m.read(&m.pwa.join("app.js")), "live app");
    assert!(!m.pwa.join("added.js").exists());
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.count(LogEvent::Installing), 0);
}

/// Property: an unreadable `watchdog.json` at startup is treated as a
/// failed rollback of an unknown deploy: set aside inside the store (its
/// bytes kept), the flag written, `RollbackFailed` logged, nothing
/// restored; and the next deploy stages, arms and is confirmed normally,
/// which clears the warning.
///
/// Mutation: in `recover_at_startup`, log and return on an unreadable state
/// instead of setting it aside. Run: the file stays, and the "no longer
/// there" assertion fails (the next stage would be refused too).
#[test]
fn an_unreadable_state_file_at_startup_is_set_aside_as_a_failed_rollback() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "garbled");
    fs::write(m.store_dir.join("watchdog.json"), b"{not json").unwrap();
    m.clock.set(deadline_ms() + 1);
    m.restart_updater();
    m.watchdog().recover_at_startup();

    assert!(
        m.restarter.calls().is_empty(),
        "nothing can be restored for it"
    );
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-garbled");
    assert!(!m.store_dir.join("watchdog.json").exists());
    let aside: Vec<_> = fs::read_dir(&m.store_dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("watchdog.unreadable-")
        })
        .collect();
    assert_eq!(aside.len(), 1, "set aside, not deleted");
    assert_eq!(fs::read(aside[0].path()).unwrap(), b"{not json");
    let flag = m
        .store
        .rollback_failed_flag()
        .unwrap()
        .expect("the warning");
    assert_eq!(flag.request_id, tunel_updated::watchdog::UNKNOWN_REQUEST);
    assert_eq!(m.count(LogEvent::RollbackFailed), 1);
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RollbackFailed);
    assert!(r.outstanding_rollback_failure);

    m.clock.set(T0);
    let request_id = install_to_awaiting(&m, "after");
    assert!(matches!(
        m.watchdog().commit("phone", &request_id),
        CommitOutcome::Accepted(_)
    ));
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.rollback_failed_flag().unwrap().is_none());
}

/// Property: a running tick that finds `installing` — the installer is gone
/// while the gate is free — rolls it back as startup would, without the
/// boot wait.
///
/// Mutation: make `tick`'s `Installing` arm do nothing. Run: the state
/// survives and the assertion fails.
#[test]
fn a_tick_rolls_back_an_install_whose_installer_is_gone() {
    let m = Machine::new();
    install_to_awaiting(&m, "orphan");
    let mut state = m.store.watchdog_state().unwrap().unwrap();
    state.phase = WatchdogPhase::Installing;
    state.deadline_ms = None;
    m.store.write_watchdog_state(&state).unwrap();
    m.watchdog().tick();
    assert!(m.store.watchdog_state().unwrap().is_none());
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RolledBack);
    assert_eq!(r.reason.as_deref(), Some(INSTALL_FAILED));
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert_eq!(
        m.restarter.calls(),
        vec!["tunel-cp", "tunneld", "tunel-cp", "tunneld"]
    );
}

/// Property: a failure at extraction — before any managed write — answers
/// `refused`, restores and restarts nothing, and clears the state so the
/// next deploy can stage.
///
/// Mutation: drop the "no managed write attempted" branch in
/// `install_holding_gate`. Run: it rolls back, restarts are recorded, and
/// the outcome is `rolled_back`.
#[test]
fn a_bundle_that_cannot_be_extracted_is_refused_without_a_rollback() {
    let m = Machine::new();
    let c = candidate(&m.store, "torn", true);
    fs::write(c.retained.path(), b"no longer the approved bytes").unwrap();
    let (_id, published) = install(&m, c);
    assert_eq!(
        published.iter().map(|r| r.outcome).collect::<Vec<_>>(),
        vec![DeployOutcome::Refused],
        "{published:?}"
    );
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert!(m.store.watchdog_state().unwrap().is_none());
    install_to_awaiting(&m, "next");
}

/// Property: the install's own `tunel-cp` restart, a timeout rollback's, and
/// a startup recovery's all run `systemctl --user -M alice@`, the account the
/// updater was configured with.
///
/// Mutation: make the rollback's restart ignore `self.operator`. Run: the
/// rollback assertion fails on the recorded argv.
#[test]
fn install_rollback_and_recovery_name_the_configured_operator() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "op");
    assert_names_alice(&tunel_cp_commands(&m.restarter), "install");

    m.clock.set(deadline_ms());
    m.watchdog().tick();
    assert_eq!(m.published().outcome, DeployOutcome::RolledBack);
    let after_rollback = tunel_cp_commands(&m.restarter);
    assert_eq!(
        after_rollback.len(),
        2,
        "install then rollback: {after_rollback:?}"
    );
    assert_names_alice(&after_rollback, "timeout rollback");

    install_to_awaiting(&m, "op2");
    m.clock
        .set(deadline_ms() + COMMIT_WINDOW.as_millis() as u64 + 1);
    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(1);
    m.watchdog().recover_at_startup();
    assert_eq!(m.published().outcome, DeployOutcome::RolledBack);
    assert_names_alice(&tunel_cp_commands(&m.restarter), "startup recovery");
}
