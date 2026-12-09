//! Watchdog tests use an on-disk `Store`, an injected clock, and a fake
//! restarter. They do not restart host units or write to live install paths.
//!
//! Updater restarts are simulated by dropping the old `Watchdog` and
//! reopening its store, preserving only disk state.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use proto::testing::{wait, window};
use proto::update::{deploy_reason, DeployOutcome, DeployResult, DeployTarget, UpdaterToTun};
use sha2::{Digest, Sha256};
use tunel_updated::bundle::{PREFIX_PWA, PREFIX_TUNEL_CP, PREFIX_TUNNELD};
use tunel_updated::card::current_publishable_state;
use tunel_updated::install::Operator;
use tunel_updated::store::{
    LogEntry, LogEvent, RollbackFailedFlag, StagedMeta, Store, WatchdogPhase, WatchdogState,
};
use tunel_updated::verify::VerifiedDeploy;
use tunel_updated::watchdog::{
    decode_detail, encode_detail, Clock, CommitOutcome, Restarter, Watchdog, BOOT_POLL, BOOT_WAIT,
    COMMIT_WINDOW, INSTALL_FAILED, NO_DEVICE_REACHED,
};

const T0: u64 = 1_000_000;
const LIVE_BUILD: &str = "tunel-shell-111111111111";
const CANDIDATE_BUILD: &str = "tunel-shell-222222222222";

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

/// The tuple names the restart to block, a notification sender, and the
/// receiver that releases it.
type Blocker = (String, mpsc::Sender<()>, mpsc::Receiver<()>);

#[derive(Default)]
struct FakeRestarter {
    calls: Mutex<Vec<String>>,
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

    fn restart_updater(&mut self) {
        // Drop the old handle before reopening to avoid waiting on its store
        // lock within the same process.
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

/// Create the retained bundle through real staging and consumption, rather
/// than constructing its private retained-path state.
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

/// The helper holds the install gate as `card::run_response` does in production.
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

/// Snapshot before the first managed write so rollback can restore the
/// original binaries and nested PWA files after a partial install. The
/// preserved VAPID key stays in place rather than entering the snapshot.
/// Observed mutation: skipping `self.snapshot()` in `install_holding_gate`
/// left no `previous/` directory, so reading the saved `tunneld` failed.
#[test]
fn the_copy_is_the_live_build_from_before_the_first_write() {
    let m = Machine::new();
    let c = candidate(&m.store, "first", true);
    // A destination directory makes the `tunel-cp` rename fail after the
    // install has already replaced `tunneld`.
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
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::FILES_NOT_WRITTEN)
    );
    assert_eq!(
        m.read(&m.bin.join("tunneld")),
        "tunneld-live",
        "the binary the failed install had already replaced is put back"
    );
}

/// Restore must remove candidate-added files and directories as well as
/// replace changed files. Preserve the current `vapid-pub.txt`, including key
/// rotation after the snapshot. Observed mutations: dropping `prune_absent`
/// in `install::replace_pwa_dir` left `added.js`, failing its absence
/// assertion. Dropping the preserve check in `prune_absent` deleted the key.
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

/// Persist `WatchdogPhase::Installing` before daemon restarts so startup
/// recovery can roll back even if the updater dies after replacing every
/// file.
/// Observed mutation: skipping the `Installing` call to
/// `write_watchdog_state` in `install_holding_gate` left no state to recover
/// at startup. Candidate bytes stayed live, failing the restore assertion.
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
    assert_eq!(
        r.reason.as_deref(),
        Some(deploy_reason::INSTALL_INTERRUPTED)
    );
}

/// Only after both restarts should the watchdog publish
/// `DeployOutcome::AwaitingCommit`, with a fresh `COMMIT_WINDOW` deadline and
/// the bundle's build id. The log must not contain `LogEvent::Installed` yet.
/// Observed mutations: making `candidate_build` ignore the bundle's `sw.js`
/// put `LIVE_BUILD` in the state, failing the build assertion. Appending
/// `Installed` before changing phase to `Awaiting` failed the log-count
/// assertion.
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

/// Suppress an expired `Awaiting` state on reconnect. Publishing
/// `AwaitingCommit` at the deadline could direct a device to the candidate
/// build while rollback is due or already running.
/// Observed mutation: dropping the expired-state arm in
/// `current_publishable_state` still published `AwaitingCommit` at the
/// deadline, failing the expected `None`.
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

/// Without PWA assets in the bundle, the live `sw.js` still identifies the
/// app that must confirm the deploy.
/// Observed mutation: making `candidate_build` open a file other than live
/// `sw.js` returned no build id, failing the build assertion.
#[test]
fn a_bundle_without_pwa_awaits_with_the_live_build() {
    let m = Machine::new();
    let (_id, published) = install(&m, candidate(&m.store, "binonly", false));
    assert_eq!(published[0].outcome, DeployOutcome::AwaitingCommit);
    assert_eq!(published[0].candidate_build.as_deref(), Some(LIVE_BUILD));
}

/// Only an accepted commit clears a previous rollback-failure flag. Repeated
/// commits, including from another device, must not append another
/// `LogEvent::Installed`.
/// Observed mutation: skipping `remove_rollback_failed_flag` in
/// `Watchdog::commit` retained the flag and reported an outstanding failure.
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

/// Ignored commits must leave both the state file and log unchanged,
/// including at the exact deadline.
/// Observed mutation: dropping `Watchdog::commit`'s deadline check accepted
/// the late commit and appended `Installed`, failing the ignored assertion.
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

/// Move the clock back before the deadline during restore to isolate gate
/// serialization from expiry checks. A commit must wait for restore to remove
/// the state, then return `CommitOutcome::Ignored`. Observed mutation:
/// removing `self.lock_gate()` in `Watchdog::commit` accepted the
/// still-present `Awaiting` state during restore, failing the ignored result.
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
    entered_rx.recv().unwrap(); // The restore holds the gate.

    m.clock.set(deadline_ms() - 1);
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

/// The supervisor must roll back at the deadline without any card connection
/// to trigger it, using the `NO_DEVICE_REACHED` reason.
/// Observed mutation: making `Watchdog::tick` return immediately caused the
/// wait for state-file removal to expire.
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

/// Startup recovery must retain the persisted deadline rather than granting
/// another `COMMIT_WINDOW`. A running tick does not perform the boot wait
/// before restarting daemons.
/// Observed mutation: rewriting the `Awaiting` deadline to now plus
/// `COMMIT_WINDOW` in `recover_at_startup` delayed rollback past the original
/// deadline, failing the state-removal assertion.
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

/// Startup recovery checks for the user manager before rolling back an
/// expired `Awaiting` state with reason `NO_DEVICE_REACHED`.
/// Observed mutation: dropping `recover_at_startup`'s
/// `Awaiting if self.past_deadline(..)` arm left the state file in place,
/// failing the removal assertion.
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

/// An interrupted commit may leave the state file after appending
/// `LogEvent::Installed`. Recovery must remove that state without restoring
/// or restarting, even past the deadline, to keep the confirmed build live.
/// Observed mutation: forcing `finished` false in `settle_if_decided` rolled
/// back the expired `Awaiting` state and recorded restarts, failing assertions.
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

/// At startup, wait at most `BOOT_WAIT` for the user manager before
/// attempting rollback restarts anyway. Observed mutations: skipping
/// `wait_for_user_manager` in `Watchdog::restore` made the calls start with
/// `tunel-cp`. Waiting ten times `BOOT_WAIT` failed the probe-count assertion.
/// Removing the bound entirely was not run: a manager that never answers
/// would cause an infinite loop and grow the fake's call record without limit.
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

/// After a `tunel-cp` restart timeout, restore immediately without trying the
/// candidate's `tunneld` restart. In production the rollback's `systemctl
/// restart` replaces the hung start.
/// Observed mutation: ignoring the restart result in `install_holding_gate`
/// attempted the candidate's `tunneld` restart and published `AwaitingCommit`.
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
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::RESTART_FAILED)
    );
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

fn failed_rollback(m: &Machine) -> String {
    let request_id = install_to_awaiting(m, "doomed");
    m.restarter.fail_next(&["tunneld"]);
    m.clock.set(deadline_ms());
    m.watchdog().tick();
    request_id
}

/// Persist a failed rollback and stop automatic retries, including after
/// updater restart. The failure flag must be written before the log entry and
/// state removal so interrupted bookkeeping cannot cause another restore.
/// Observed mutation: skipping `write_rollback_failed_flag` in `roll_back`'s
/// failure arm failed the flag assertion. The interruption test checks the
/// ordering of all three bookkeeping writes.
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

/// The watchdog does not restart daemons onto partially restored files if file
/// restoration fails. It publishes `DeployOutcome::RollbackFailed` instead.
/// Observed mutation: ignoring `restore_files`' error in `Watchdog::restore`
/// ran the restarts and published `RolledBack`, failing assertions.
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

/// Construct crash state after each failed-rollback write: first the flag,
/// then the log entry, then state removal.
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

/// After interruption at each bookkeeping write, recovery must preserve the
/// warning, append exactly one `LogEvent::RollbackFailed`, remove the state,
/// and never restore again. A later deploy must still install and roll back
/// normally, retaining the warning across its clean rollback and another
/// restart. Observed mutations: disabling `settle_if_decided`'s branch for a
/// flag naming the state's deploy repeated restore at step 1, failing the
/// no-restart assertion. Removing a flag with no log entry in `reconcile_flag`
/// repeated restore at step 1 too.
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

/// Reconcile failure flags from the log before processing watchdog state.
/// Restore a missing flag after `LogEvent::RollbackFailed`, and clear it if a
/// subsequent `LogEvent::Installed` confirms a deploy.
/// Observed mutation: making `reconcile_flag` return immediately failed to
/// restore the missing flag, failing the first assertion.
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

    // Simulate an interrupted commit that appended `Installed` but did not
    // remove the earlier failure flag.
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

/// A commit interrupted after `LogEvent::Installed` must finish removing the
/// flag and state at startup without restoring the confirmed build.
/// Observed mutation: dropping the `Installed` clearing case from
/// `reconcile_flag` retained the flag after restart, failing its absence
/// assertion.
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

/// A failure flag suppresses repeat restore only for its own deploy. It must
/// not prevent recovery of a newer `WatchdogPhase::Installing` state.
/// Observed mutation: returning from `recover_at_startup` whenever any flag
/// existed left the newer install in place and recorded no rollback restarts.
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

/// A clean rollback retains the failure warning. Only a confirmed install
/// clears it.
/// Observed mutation: clearing the flag in `roll_back`'s success arm failed
/// the first assertion, which requires the earlier failure flag to remain.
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

fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes nothing and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// If unlinking the state fails, a fresh `Watchdog` must use the logged
/// `RolledBack` result to avoid restoring again. Later ticks may retry
/// unlinking without repeating the daemon restarts.
/// Observed mutation: skipping `settle_if_decided` in `Watchdog::tick`
/// restored and restarted again on the second tick, failing the restart count.
#[test]
fn a_state_file_that_cannot_be_removed_is_restored_only_once() {
    if running_as_root() {
        eprintln!("skipping: root can unlink inside a read-only directory");
        return;
    }
    let m = Machine::new();
    install_to_awaiting(&m, "stuck");
    m.clock.set(deadline_ms());
    // Make the directory read-only while the existing log remains writable.
    // The state can be read and the log appended, but state unlinking must
    // fail.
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

/// If both log append and state unlink fail, the same `Watchdog` must retain
/// the completed rollback in memory to avoid repeating restore.
/// Observed mutation: dropping `settle_if_decided`'s `already` term repeated
/// restore on every tick, failing the restart count.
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

/// A flag for the pending deploy prevents another restore even when its
/// `Awaiting` state is past deadline. The tick must append the missing
/// `LogEvent::RollbackFailed` and remove the state instead.
/// Observed mutation: preventing the flag match in `settle_if_decided` ran
/// restore again, failing the no-restart assertion.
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

/// Remove a decided state even if appending its missing
/// `LogEvent::RollbackFailed` fails. The flag still records the failure and
/// must prevent another restore.
/// Observed mutation: returning `Settled::Decided` immediately after the
/// append error in `settle_if_decided` left the state file in place, failing
/// its removal assertion.
#[test]
fn startup_removes_a_decided_state_even_when_the_log_cannot_be_written() {
    let mut m = Machine::new();
    interrupted_failure(&m, 1);
    let log = m.store_dir.join("log.jsonl");
    fs::rename(&log, m.store_dir.join("log.jsonl.aside")).unwrap();
    fs::create_dir(&log).unwrap(); // Reading and appending the log must fail.
    m.clock.set(deadline_ms() + 1);
    m.restart_updater();
    m.watchdog().recover_at_startup();
    assert!(m.store.watchdog_state().unwrap().is_none());
    assert!(m.restarter.calls().is_empty(), "no restore");
    assert!(m.store.rollback_failed_flag().unwrap().is_some());
}

/// The test makes `watchdog.json` a directory to fail its atomic replacement.
/// Failure to persist `WatchdogPhase::Installing` must refuse before any live file
/// changes or daemon restarts.
/// Observed mutation: ignoring the first `Installing` state-write error and
/// writing state after the file steps replaced live files before failing.
/// The outcome was `RolledBack` instead of `Refused`, failing the assertion.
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
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::RECORD_UNSAVED)
    );
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert_eq!(m.read(&m.pwa.join("app.js")), "live app");
    assert!(!m.pwa.join("added.js").exists());
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.count(LogEvent::Installing), 0);
}

/// An unreadable watchdog state cannot identify a safe restore. Startup must
/// retain its bytes separately, flag and log an unknown failed rollback, and
/// free the state path for a later deploy. Confirming that later deploy must
/// clear the warning.
/// Observed mutation: logging and returning on an unreadable state in
/// `recover_at_startup` instead of setting it aside left `watchdog.json` in
/// place, failing its absence assertion and blocking a later stage.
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

/// A free install gate with `WatchdogPhase::Installing` means no installer
/// remains active. A running tick must roll back that install as startup
/// recovery would, without waiting for the user manager.
/// Observed mutation: making `tick`'s `Installing` arm do nothing retained the
/// state file, failing the removal assertion.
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
    assert_eq!(
        r.reason.as_deref(),
        Some(deploy_reason::INSTALL_INTERRUPTED)
    );
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert_eq!(
        m.restarter.calls(),
        vec!["tunel-cp", "tunneld", "tunel-cp", "tunneld"]
    );
}

/// Extraction failure precedes managed writes, so refuse without restoring or
/// restarting. Clear the state to permit a later stage.
/// Observed mutation: dropping the no-managed-write branch in
/// `install_holding_gate` ran rollback restarts and published `RolledBack`
/// instead of `Refused`.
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
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::NOT_UNPACKED)
    );
    assert!(m.restarter.calls().is_empty());
    assert_eq!(m.read(&m.bin.join("tunneld")), "tunneld-live");
    assert!(m.store.watchdog_state().unwrap().is_none());
    install_to_awaiting(&m, "next");
}

/// The updater uses the configured operator for `tunel-cp` restarts during
/// install, timeout rollback, and startup recovery. Each must target `alice@`
/// through `systemctl --user -M`.
/// Observed mutation: making the rollback restart ignore `self.operator`
/// failed the assertion on the recorded argv.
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

/// Mutation: pass `INSTALL_FAILED` for the file step in
/// `install_holding_gate`. Run: both assertions read `install_failed`.
#[test]
fn rollback_reason_files_not_written() {
    let m = Machine::new();
    let c = candidate(&m.store, "files", true);
    fs::remove_file(m.bin.join("tunel-cp")).unwrap();
    fs::create_dir(m.bin.join("tunel-cp")).unwrap();
    let (_id, published) = install(&m, c);
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::FILES_NOT_WRITTEN)
    );
    assert_eq!(
        m.published().reason.as_deref(),
        Some(deploy_reason::FILES_NOT_WRITTEN)
    );
}

/// Mutation: pass `INSTALL_FAILED` for the restart in
/// `install_holding_gate`. Run: both assertions read `install_failed`.
#[test]
fn rollback_reason_restart_overran_is_restart_failed() {
    let m = Machine::new();
    m.restarter.fail_next(&["tunneld"]);
    let (_id, published) = install(&m, candidate(&m.store, "overran", true));
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0].outcome, DeployOutcome::RolledBack);
    assert_eq!(
        published[0].reason.as_deref(),
        Some(deploy_reason::RESTART_FAILED)
    );
    assert_eq!(
        m.published().reason.as_deref(),
        Some(deploy_reason::RESTART_FAILED)
    );
}

/// Mutation: pass `INSTALL_FAILED` in `recover_at_startup`'s `Installing`
/// arm. Run: the startup assertion reads `install_failed`.
#[test]
fn rollback_reason_interrupted_install_is_install_interrupted() {
    let m = Machine::new();
    install_to_awaiting(&m, "ticked");
    let mut state = m.store.watchdog_state().unwrap().unwrap();
    state.phase = WatchdogPhase::Installing;
    state.deadline_ms = None;
    m.store.write_watchdog_state(&state).unwrap();
    m.watchdog().tick();
    assert_eq!(
        m.published().reason.as_deref(),
        Some(deploy_reason::INSTALL_INTERRUPTED),
        "found by a tick"
    );

    let mut m = Machine::new();
    install_to_awaiting(&m, "booted");
    let mut state = m.store.watchdog_state().unwrap().unwrap();
    state.phase = WatchdogPhase::Installing;
    state.deadline_ms = None;
    m.store.write_watchdog_state(&state).unwrap();
    m.restart_updater();
    *m.restarter.manager_answers_on.lock().unwrap() = Some(1);
    m.watchdog().recover_at_startup();
    assert_eq!(
        m.published().reason.as_deref(),
        Some(deploy_reason::INSTALL_INTERRUPTED),
        "found at startup"
    );
}

/// Mutation: pass `INSTALL_FAILED` in `set_aside_unreadable_state`. Run:
/// the reason reads `install_failed`.
#[test]
fn rollback_reason_set_aside_record_is_record_unreadable() {
    let mut m = Machine::new();
    install_to_awaiting(&m, "garbled");
    fs::write(m.store_dir.join("watchdog.json"), b"{not json").unwrap();
    m.restart_updater();
    m.watchdog().recover_at_startup();
    let r = m.published();
    assert_eq!(r.outcome, DeployOutcome::RollbackFailed);
    assert_eq!(r.reason.as_deref(), Some(deploy_reason::RECORD_UNREADABLE));
}

/// Every rollback word survives the log line it is stored in, so a replayed
/// result names the same cause as the live one. The catch-all an older
/// updater wrote is read too.
///
/// Mutation: drop `restart_failed` from what `decode_detail` recognises.
/// Run: its case decodes with no reason.
#[test]
fn rollback_reason_decode_detail_reads_every_word() {
    for word in deploy_reason::ROLLBACK {
        let detail = encode_detail(word, "Some text: with a colon.");
        assert_eq!(
            decode_detail(&detail),
            (
                Some(word.to_string()),
                "Some text: with a colon.".to_string()
            ),
            "{word}"
        );
    }
    assert!(deploy_reason::ROLLBACK.contains(&INSTALL_FAILED));
    assert_eq!(
        decode_detail("not_a_word: text"),
        (None, "not_a_word: text".to_string())
    );
}
