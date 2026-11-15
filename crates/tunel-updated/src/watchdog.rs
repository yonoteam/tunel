//! The deploy watchdog: a phone-approved install that no device confirms is
//! put back by itself.
//!
//! ## What is on disk, and what each file means
//!
//! - **`previous/`** in the store is a copy of the live managed files — the
//!   three binaries and the whole managed PWA directory, less the names in
//!   [`crate::install::PWA_PRESERVE`] — taken immediately before an install
//!   writes anything. That copy *is* the previous build, whoever installed
//!   it, desk or phone. Nothing searches earlier bundles.
//! - **`watchdog.json`** ([`crate::store::WatchdogState`]) is the single
//!   authority on whether an install is still guarded. It is written after
//!   the copy and before the first managed file changes, in phase
//!   `installing`; after both restarts return it moves to `awaiting` with a
//!   deadline [`COMMIT_WINDOW`] from that moment, written down so a restart
//!   of this daemon neither forgets nor extends it. It is removed only after
//!   the install's final line is in `log.jsonl` — `Installed` (a device
//!   committed), `RolledBack`, or `RollbackFailed`.
//! - **`rollback-failed.json`** ([`crate::store::RollbackFailedFlag`]) names
//!   the deploy whose rollback failed. It is written *before* the
//!   `RollbackFailed` line, and at startup it is reconciled from the log
//!   ([`Watchdog::recover_at_startup`]), so a crash between the two cannot
//!   lose the failure. Only a later confirmed install removes it. While it
//!   exists, every card and result this daemon publishes carries it.
//!
//! ## Who moves it
//!
//! Every transition — an install, a device's commit, the deadline passing,
//! and the recovery at startup — runs holding the one install gate that
//! `card.sock` and `stage.sock` already share, and re-reads `watchdog.json`
//! under it. So a commit and a timeout or restore never interleave: a commit
//! that arrives while a restore holds the gate finds the state file gone, or
//! its deadline passed, and is ignored.
//!
//! The deadline is enforced by [`Watchdog::run_supervisor`], a thread
//! `main` starts. It depends on no card connection, so it rolls back when
//! nothing is connected at all.
//!
//! ## Restarts
//!
//! Each restart runs under [`RESTART_TIME_LIMIT`]. A restart that fails or
//! overruns counts as a failed install and leads straight to the rollback,
//! whose own `systemctl restart` replaces a start that hung (measured
//! on 8 November 2026). No systemd job is
//! cancelled: killing the `systemctl` client cancels nothing, and a hung
//! *stop* is ended only by the unit's own stop timeout, which the rollback's
//! restart then waits behind.
//!
//! ## A failed rollback
//!
//! Is never retried by this daemon. The flag is written, the failure logged,
//! the state file removed, and deploys stay open so a fix can be staged.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use proto::update::{DeployOutcome, DeployResult};

use crate::bundle::PREFIX_PWA;
use crate::install::{
    self, InstallPlan, InstallTargets, Operation, Operator, RunMode, PWA_PRESERVE,
};
use crate::store::{
    LogEntry, LogEvent, RetainedBundle, RollbackFailedFlag, Store, WatchdogPhase, WatchdogState,
};
use crate::verify::VerifiedDeploy;

/// The reason word for a rollback because no device confirmed the new build
/// in time. The app maps it to its own sentence (`pwa/src/views/deploy.ts`).
pub const NO_DEVICE_REACHED: &str = "no_device_reached";
/// The reason word for a rollback because the install itself failed — a
/// file that could not be written, or a restart that failed or overran.
pub const INSTALL_FAILED: &str = "install_failed";

/// How long after both restarts return a device has to confirm the new
/// build. The spec's five minutes; the operator ruled the times unchanged.
pub const COMMIT_WINDOW: Duration = Duration::from_secs(5 * 60);

/// The bound on one `systemctl restart` client. Longer than systemd's
/// default 90-second stop timeout, which neither `tunel-cp.service` nor
/// `tunneld.service` overrides: a restart that is merely slow to stop is
/// then never misread as a failure (and rolled back, healthy), while a
/// client still waiting past this is waiting on something systemd itself
/// has not resolved within its own stop timeout. Both units are
/// `Type=simple`, so an ordinary restart returns in well under a second.
pub const RESTART_TIME_LIMIT: Duration = Duration::from_secs(120);

/// How long recovery at startup waits for the operator's user manager to
/// answer before restarting `tunel-cp` anyway. Lingering starts that
/// manager at boot, but nothing orders this system unit after it (the
/// operator's uid is not fixed, so no `After=user@<uid>.service` can name
/// it). Two minutes covers a slow boot without leaving a rolled-back
/// machine waiting indefinitely; past it the restart is tried regardless,
/// and its own failure is reported.
pub const BOOT_WAIT: Duration = Duration::from_secs(120);
/// The pause between two asks of the user manager during [`BOOT_WAIT`].
pub const BOOT_POLL: Duration = Duration::from_secs(2);
/// The bound on one ask of the user manager.
const MANAGER_PROBE_LIMIT: Duration = Duration::from_secs(5);
/// How often [`Watchdog::run_supervisor`] checks the deadline. The deadline
/// is minutes; a second's lateness is invisible.
pub const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(1);
/// How often [`run_bounded`] checks whether its child has exited.
const RESTART_POLL: Duration = Duration::from_millis(50);

/// The three binaries the copy holds, by their name under `bin_dir`.
const MANAGED_BINARIES: &[&str] = &["tunneld", "tunel-cp", "tunel-resident"];

/// Where the build id sits in a served `sw.js`: `tunel-shell-` and 12
/// lowercase hex characters (`pwa/src/build-id.mjs`).
const BUILD_ID_PREFIX: &str = "tunel-shell-";
const BUILD_ID_HEX_LEN: usize = 12;
/// `sw.js` is a few kilobytes; nothing larger is read looking for its id.
const SW_JS_READ_CAP: u64 = 4 * 1024 * 1024;

/// The request id a failure is recorded under when the state file that
/// would have named it cannot be read.
pub const UNKNOWN_REQUEST: &str = "unknown";

/// Where an in-progress copy is built before it replaces `previous/`.
const PREVIOUS_NEW_DIR: &str = "previous.new";

// ------------------------------------------------------------------ seams

/// The wall clock and the pause, injected so a test can move time.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
    fn pause(&self, d: Duration);
}

/// The real clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        proto::frame::now_ms()
    }
    fn pause(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// What restarts the two daemons, injected so no test touches a real unit.
pub trait Restarter: Send + Sync {
    /// Runs `command` (one of the plan's restart commands), failing if it
    /// exits non-zero or has not exited within `limit`.
    fn restart(&self, label: &str, command: &[String], limit: Duration) -> anyhow::Result<()>;
    /// Whether the operator's user manager answers right now.
    fn manager_answers(&self) -> bool;
}

/// The real restarter: runs `systemctl`, each call bounded.
pub struct SystemctlRestarter {
    pub operator: Operator,
}

impl Restarter for SystemctlRestarter {
    fn restart(&self, _label: &str, command: &[String], limit: Duration) -> anyhow::Result<()> {
        run_bounded(command, limit)
    }
    fn manager_answers(&self) -> bool {
        let command = install::manager_probe(&self.operator);
        run_bounded(&command, MANAGER_PROBE_LIMIT).is_ok()
    }
}

/// Runs `command`, failing if it cannot start, exits non-zero, or is still
/// running after `limit`. On overrun the client is killed and reaped; per
/// the measurement in this module's doc, that cancels nothing in systemd.
pub fn run_bounded(command: &[String], limit: Duration) -> anyhow::Result<()> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("empty command"))?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("running {command:?}: {e}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| anyhow::anyhow!("waiting for {command:?}: {e}"))?
        {
            if status.success() {
                return Ok(());
            }
            anyhow::bail!("{command:?} exited with {status}");
        }
        if started.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "{command:?} did not finish within {} seconds",
                limit.as_secs()
            );
        }
        std::thread::sleep(RESTART_POLL);
    }
}

// --------------------------------------------------------------- details

/// The `detail` a `RolledBack`/`RollbackFailed` line carries: the reason
/// word, then the sentence a device is shown. Kept in one string so the
/// log's shape does not change; [`decode_detail`] is the inverse.
pub fn encode_detail(reason: &str, message: &str) -> String {
    format!("{reason}: {message}")
}

/// Splits a `detail` written by [`encode_detail`] into its reason word and
/// message. Anything else is all message, with no reason.
pub fn decode_detail(detail: &str) -> (Option<String>, String) {
    if let Some((head, rest)) = detail.split_once(": ") {
        if head == NO_DEVICE_REACHED || head == INSTALL_FAILED {
            return (Some(head.to_string()), rest.to_string());
        }
    }
    (None, detail.to_string())
}

/// Whether a guarded install's wait for a commit is over at `now_ms`. A state
/// with no deadline counts as over: one is written only with the `awaiting`
/// phase, so its absence means the wait was never armed.
pub fn is_past_deadline(state: &WatchdogState, now_ms: u64) -> bool {
    state.deadline_ms.is_none_or(|deadline| now_ms >= deadline)
}

/// The `awaiting_commit` result for `state` — what a device is shown while
/// the watchdog waits, and what a redialling `tunneld` is sent first.
pub fn awaiting_result(store: &Store, state: &WatchdogState) -> DeployResult {
    DeployResult {
        request_id: state.request_id.clone(),
        serial: state.serial,
        outcome: DeployOutcome::AwaitingCommit,
        message: "checking the new build".to_string(),
        candidate_build: state.candidate_build.clone(),
        reason: None,
        outstanding_rollback_failure: rollback_failure_outstanding(store),
    }
}

/// Whether a failed rollback's warning is still owed to every device.
pub fn rollback_failure_outstanding(store: &Store) -> bool {
    match store.rollback_failed_flag() {
        Ok(flag) => flag.is_some(),
        Err(err) => {
            // Cannot tell: show the warning rather than hide it.
            tracing::error!(error = %err, "watchdog: rollback-failed.json could not be read");
            true
        }
    }
}

/// What [`Watchdog::commit`] did with a device's commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// Accepted: `Installed` is on record and this is the result to publish.
    Accepted(DeployResult),
    /// The same request was already confirmed; nothing changed.
    Repeat,
    /// Ignored and logged: another request, not yet awaiting, past the
    /// deadline, or nothing guarded at all.
    Ignored,
}

// --------------------------------------------------------------- watchdog

/// Everything a guarded install, a commit, the deadline and the startup
/// recovery need. Cheap to build: `crate::card` builds one per server, and
/// `main` one for the supervisor, over the same store and gate.
pub struct Watchdog {
    store: Arc<Store>,
    gate: Arc<Mutex<()>>,
    bin_dir: PathBuf,
    pwa_dir: PathBuf,
    clock: Arc<dyn Clock>,
    restarter: Arc<dyn Restarter>,
    /// The account whose user manager runs `tunel-cp`.
    operator: Operator,
    /// The `(request_id, serial)` of every install this value has already
    /// run a rollback for. A rollback whose bookkeeping failed (the state
    /// file could not be removed, and the log line could not be appended)
    /// would otherwise look unsettled on the next tick and be restored and
    /// restarted again, every second; this is the last line against that.
    rolled_back: Mutex<Vec<(String, u64)>>,
}

/// What the store already says about a state file, before anything acts on
/// it. See [`Watchdog::settle_if_decided`].
enum Settled {
    /// Nothing says how it ended: it may be acted on.
    Open,
    /// It ended (a final log line exists, or the flag names it, or this
    /// process already rolled it back); only its state file is left.
    Decided,
}

impl Watchdog {
    pub fn new(
        store: Arc<Store>,
        gate: Arc<Mutex<()>>,
        bin_dir: PathBuf,
        pwa_dir: PathBuf,
        clock: Arc<dyn Clock>,
        restarter: Arc<dyn Restarter>,
        operator: Operator,
    ) -> Self {
        Self {
            store,
            gate,
            bin_dir,
            pwa_dir,
            clock,
            restarter,
            operator,
            rolled_back: Mutex::new(Vec::new()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Takes the install gate, recovering from poison the way every other
    /// holder of it does.
    pub fn lock_gate(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---------------------------------------------------------- install

    /// Installs an approved, already-consumed bundle under the watchdog.
    /// **The caller holds the install gate** (`crate::card::run_response`
    /// holds it from verification on). Every outcome is handed to `publish`
    /// exactly once: `refused` when nothing was changed, `awaiting_commit`
    /// after both restarts, or the rollback's result.
    pub fn install_holding_gate(
        &self,
        verified: &VerifiedDeploy,
        retained: RetainedBundle,
        publish: &mut dyn FnMut(DeployResult),
    ) {
        let serial = retained.serial();
        let bundle_path = retained.path().to_path_buf();
        let targets = InstallTargets::new(
            retained,
            self.bin_dir.clone(),
            self.pwa_dir.clone(),
            self.operator.clone(),
        );
        let plan = install::plan_install(verified, &targets);
        let carries_pwa = verified.targets.iter().any(|t| t.name == PREFIX_PWA);
        let candidate_build = candidate_build(&bundle_path, carries_pwa, &self.pwa_dir);

        let refused = |message: &str| DeployResult {
            request_id: verified.request_id.clone(),
            serial,
            outcome: DeployOutcome::Refused,
            message: message.to_string(),
            candidate_build: None,
            reason: None,
            outstanding_rollback_failure: rollback_failure_outstanding(&self.store),
        };

        if let Err(err) = self.snapshot() {
            tracing::error!(error = %err, request_id = %verified.request_id,
                "watchdog: could not copy the live build aside; nothing installed");
            publish(refused(
                "The running build could not be copied. Nothing was installed.",
            ));
            return;
        }

        let mut state = WatchdogState {
            request_id: verified.request_id.clone(),
            serial,
            sha256: verified.bundle_sha256.clone(),
            candidate_build,
            phase: WatchdogPhase::Installing,
            deadline_ms: None,
        };
        if let Err(err) = self.store.write_watchdog_state(&state) {
            tracing::error!(error = %err, request_id = %verified.request_id,
                "watchdog: could not write watchdog.json; nothing installed");
            publish(refused("The updater could not save its install record."));
            return;
        }

        let (restarts, files): (Vec<Operation>, Vec<Operation>) = plan
            .operations
            .into_iter()
            .partition(|op| matches!(op, Operation::RestartUnit { .. }));
        let writes: Vec<bool> = files
            .iter()
            .map(|op| {
                matches!(
                    op,
                    Operation::InstallBinary { .. } | Operation::SyncPwa { .. }
                )
            })
            .collect();
        if let Err(fail) = install::execute_install(
            &InstallPlan { operations: files },
            RunMode::Live {
                store: &self.store,
                restarter: self.restarter.as_ref(),
            },
        ) {
            // `report` names every operation attempted, the failing one
            // last. If none of them writes a managed file — the bundle could
            // not be read back, or the intent line could not be logged —
            // nothing live changed: refuse, and restore and restart nothing.
            let attempted = fail.report.len().min(writes.len());
            if !writes[..attempted].iter().any(|w| *w) {
                tracing::error!(error = %fail.error, report = ?fail.report,
                    request_id = %state.request_id,
                    "watchdog: install failed before any managed write; nothing to restore");
                self.remove_state();
                publish(refused(
                    "The approved build could not be unpacked. Nothing was installed.",
                ));
                return;
            }
            tracing::error!(error = %fail.error, report = ?fail.report,
                request_id = %state.request_id, "watchdog: install failed partway; rolling back");
            self.roll_back(
                &state,
                INSTALL_FAILED,
                "Some files of the new build could not be written.",
                false,
                publish,
            );
            return;
        }

        for op in &restarts {
            let Operation::RestartUnit { label, command } = op else {
                continue;
            };
            if let Err(err) = self.restarter.restart(label, command, RESTART_TIME_LIMIT) {
                tracing::error!(error = %err, unit = %label, request_id = %state.request_id,
                    "watchdog: restart failed or overran; rolling back");
                self.roll_back(
                    &state,
                    INSTALL_FAILED,
                    &restart_failed_sentence(label),
                    false,
                    publish,
                );
                return;
            }
        }

        state.phase = WatchdogPhase::Awaiting;
        state.deadline_ms = Some(
            self.clock
                .now_ms()
                .saturating_add(COMMIT_WINDOW.as_millis() as u64),
        );
        if let Err(err) = self.store.write_watchdog_state(&state) {
            tracing::error!(error = %err, request_id = %state.request_id,
                "watchdog: could not record the awaiting phase; rolling back");
            self.roll_back(
                &state,
                INSTALL_FAILED,
                "The updater could not save its install record.",
                false,
                publish,
            );
            return;
        }
        tracing::info!(request_id = %state.request_id, serial = state.serial,
            candidate_build = ?state.candidate_build, "watchdog: awaiting a device's commit");
        publish(awaiting_result(&self.store, &state));
    }

    // ----------------------------------------------------------- commit

    /// A device's `deploy_commit`. Takes the gate itself.
    pub fn commit(&self, device_id: &str, request_id: &str) -> CommitOutcome {
        let _gate = self.lock_gate();
        let state = match self.store.watchdog_state() {
            Ok(state) => state,
            Err(err) => {
                tracing::error!(error = %err, "watchdog: commit ignored; watchdog.json unreadable");
                return CommitOutcome::Ignored;
            }
        };
        let Some(state) = state else {
            let already = self.store.log_entries().is_ok_and(|entries| {
                entries
                    .iter()
                    .any(|e| e.event == LogEvent::Installed && e.request_id == request_id)
            });
            if already {
                tracing::info!(
                    device_id,
                    request_id,
                    "watchdog: repeat commit; already installed"
                );
                return CommitOutcome::Repeat;
            }
            tracing::info!(
                device_id,
                request_id,
                "watchdog: commit ignored; nothing is awaiting"
            );
            return CommitOutcome::Ignored;
        };
        if state.request_id != request_id {
            tracing::info!(device_id, request_id, awaiting = %state.request_id,
                "watchdog: commit ignored; it names another request");
            return CommitOutcome::Ignored;
        }
        if state.phase != WatchdogPhase::Awaiting {
            tracing::info!(
                device_id,
                request_id,
                "watchdog: commit ignored; the install has not finished restarting"
            );
            return CommitOutcome::Ignored;
        }
        let now = self.clock.now_ms();
        if state.deadline_ms.is_none_or(|deadline| now >= deadline) {
            tracing::info!(device_id, request_id, now, deadline = ?state.deadline_ms,
                "watchdog: commit ignored; it arrived after the deadline");
            return CommitOutcome::Ignored;
        }

        if let Err(err) = self.append(
            LogEvent::Installed,
            &state,
            Some(format!("confirmed by device {device_id}")),
        ) {
            tracing::error!(error = %err, request_id,
                "watchdog: could not record the confirmed install; commit not taken");
            return CommitOutcome::Ignored;
        }
        if let Err(err) = self.store.remove_rollback_failed_flag() {
            tracing::error!(error = %err, "watchdog: could not clear rollback-failed.json");
        }
        if let Err(err) = self.store.remove_watchdog_state() {
            tracing::error!(error = %err, "watchdog: could not remove watchdog.json");
        }
        tracing::info!(
            device_id,
            request_id,
            serial = state.serial,
            "watchdog: install confirmed"
        );
        CommitOutcome::Accepted(DeployResult {
            request_id: state.request_id.clone(),
            serial: state.serial,
            outcome: DeployOutcome::Installed,
            message: "installed".to_string(),
            candidate_build: state.candidate_build.clone(),
            reason: None,
            outstanding_rollback_failure: rollback_failure_outstanding(&self.store),
        })
    }

    // ------------------------------------------------------------- time

    /// Rolls back an `awaiting` install whose deadline has passed, and an
    /// `installing` one: while this daemon runs, only an install holding
    /// the gate can be `installing`, so seeing one here — holding the gate —
    /// means that installer is gone (a panic the blocking pool absorbed).
    /// Takes the gate itself. Nothing is restored for a state the store
    /// already settled ([`Self::settle_if_decided`]).
    pub fn tick(&self) {
        let _gate = self.lock_gate();
        let state = match self.store.watchdog_state() {
            Ok(Some(state)) => state,
            Ok(None) => return,
            Err(err) => {
                tracing::error!(error = %err, "watchdog: watchdog.json unreadable");
                return;
            }
        };
        if let Settled::Decided = self.settle_if_decided(&state) {
            return;
        }
        match state.phase {
            WatchdogPhase::Installing => {
                tracing::warn!(request_id = %state.request_id,
                    "watchdog: an install stopped without finishing; rolling back");
                self.roll_back(
                    &state,
                    INSTALL_FAILED,
                    "The install stopped before it finished.",
                    false,
                    &mut |_| {},
                );
            }
            WatchdogPhase::Awaiting if self.past_deadline(&state) => {
                self.roll_back(
                    &state,
                    NO_DEVICE_REACHED,
                    &no_device_sentence(),
                    false,
                    &mut |_| {},
                );
            }
            WatchdogPhase::Awaiting => {}
        }
    }

    /// Whether the store already says how `state`'s install ended; if so,
    /// finishes the bookkeeping (best effort) and answers `Decided`, and the
    /// caller must not restore. Applied before *any* restore, at startup and
    /// on every tick:
    ///
    /// - the failure flag names this deploy: its rollback already failed.
    ///   The missing `RollbackFailed` line is appended if absent;
    /// - a final line for it is already in the log (`Installed`,
    ///   `RolledBack`, `RollbackFailed`);
    /// - this process already ran its rollback.
    ///
    /// In each case the state file is removed. A removal that fails is
    /// logged and tried again next time — never a reason to restore.
    fn settle_if_decided(&self, state: &WatchdogState) -> Settled {
        let entries = self.store.log_entries().unwrap_or_else(|err| {
            tracing::error!(error = %err, "watchdog: log.jsonl unreadable");
            Vec::new()
        });
        let names_state =
            |e: &&LogEntry| e.request_id == state.request_id && e.serial == Some(state.serial);

        let flag = self.store.rollback_failed_flag().ok().flatten();
        if let Some(flag) = flag
            .as_ref()
            .filter(|f| f.request_id == state.request_id && f.serial == state.serial)
        {
            let logged = entries
                .iter()
                .filter(names_state)
                .any(|e| e.event == LogEvent::RollbackFailed);
            if !logged {
                if let Err(err) = self.append(LogEvent::RollbackFailed, state, flag.detail.clone())
                {
                    // The flag already carries the failure; the state file
                    // goes regardless, so nothing restores it again.
                    tracing::error!(error = %err, "watchdog: could not append RollbackFailed");
                }
            }
            tracing::warn!(request_id = %state.request_id,
                "watchdog: this deploy's rollback already failed; not restoring again");
            self.remove_state();
            return Settled::Decided;
        }

        let finished = entries.iter().filter(names_state).any(|e| {
            matches!(
                e.event,
                LogEvent::Installed | LogEvent::RolledBack | LogEvent::RollbackFailed
            )
        });
        let already = self
            .rolled_back
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(id, serial)| *id == state.request_id && *serial == state.serial);
        if finished || already {
            tracing::info!(request_id = %state.request_id,
                "watchdog: this install is already settled; removing its state file");
            self.remove_state();
            return Settled::Decided;
        }
        Settled::Open
    }

    fn past_deadline(&self, state: &WatchdogState) -> bool {
        is_past_deadline(state, self.clock.now_ms())
    }

    /// Recovery when this daemon starts. Takes the gate itself.
    ///
    /// First the failed-rollback flag is reconciled from the log, before any
    /// state cleanup. Then `watchdog.json`, if any, is settled:
    ///
    /// - one the store already settled ([`Self::settle_if_decided`]) is
    ///   only cleaned up. **No second restore.**
    /// - one that cannot be read is set aside as a failed rollback of an
    ///   unknown deploy ([`Self::set_aside_unreadable_state`]);
    /// - `installing` rolls back at once, `awaiting` past its deadline rolls
    ///   back, and `awaiting` before it keeps waiting for [`Self::tick`].
    pub fn recover_at_startup(&self) {
        let _gate = self.lock_gate();
        self.reconcile_flag();

        let state = match self.store.watchdog_state() {
            Ok(Some(state)) => state,
            Ok(None) => return,
            Err(err) => {
                self.set_aside_unreadable_state(&err);
                return;
            }
        };
        if let Settled::Decided = self.settle_if_decided(&state) {
            return;
        }

        match state.phase {
            WatchdogPhase::Installing => {
                tracing::warn!(request_id = %state.request_id,
                    "watchdog: startup found an install that never finished; rolling back");
                self.roll_back(
                    &state,
                    INSTALL_FAILED,
                    "The updater stopped before the install finished.",
                    true,
                    &mut |_| {},
                );
            }
            WatchdogPhase::Awaiting if self.past_deadline(&state) => {
                tracing::warn!(request_id = %state.request_id,
                    "watchdog: startup found an unconfirmed install past its deadline; rolling back");
                self.roll_back(
                    &state,
                    NO_DEVICE_REACHED,
                    &no_device_sentence(),
                    true,
                    &mut |_| {},
                );
            }
            WatchdogPhase::Awaiting => {
                tracing::info!(request_id = %state.request_id, deadline = ?state.deadline_ms,
                    "watchdog: still awaiting a commit; the original deadline stands");
            }
        }
    }

    /// A `watchdog.json` that exists but cannot be read names no deploy, so
    /// nothing can be restored on its behalf, and left in place it would
    /// refuse every later stage and approval. It is treated as a failed
    /// rollback of an unknown deploy: the flag first (so the warning shows),
    /// then the `RollbackFailed` line (so a later confirmed install clears
    /// it), then the file is renamed aside inside the store, under a name
    /// the one-at-a-time check does not look at. Nothing is deleted and
    /// nothing is restored.
    fn set_aside_unreadable_state(&self, err: &anyhow::Error) {
        tracing::error!(error = %err,
            "watchdog: watchdog.json unreadable at startup; setting it aside as a failed rollback");
        let unknown = WatchdogState {
            request_id: UNKNOWN_REQUEST.to_string(),
            serial: 0,
            sha256: String::new(),
            candidate_build: None,
            phase: WatchdogPhase::Installing,
            deadline_ms: None,
        };
        let detail = encode_detail(
            INSTALL_FAILED,
            "The updater could not read its install record. The previous build was not restored.",
        );
        if let Err(err) = self.store.write_rollback_failed_flag(&RollbackFailedFlag {
            request_id: UNKNOWN_REQUEST.to_string(),
            serial: 0,
            detail: Some(detail.clone()),
        }) {
            tracing::error!(error = %err, "watchdog: could not write rollback-failed.json");
        }
        if let Err(err) = self.append(LogEvent::RollbackFailed, &unknown, Some(detail)) {
            tracing::error!(error = %err, "watchdog: could not record the unreadable state");
        }
        let root = self.store.root();
        let aside = root.join(format!("watchdog.unreadable-{}.json", self.clock.now_ms()));
        match fs::rename(root.join(crate::store::WATCHDOG_FILE), &aside) {
            Ok(()) => {
                if let Ok(dir) = fs::File::open(root) {
                    let _ = dir.sync_all();
                }
                tracing::warn!(aside = %aside.display(), "watchdog: unreadable state set aside");
            }
            Err(err) => {
                tracing::error!(error = %err, "watchdog: could not set the unreadable state aside")
            }
        }
    }

    /// Makes `rollback-failed.json` agree with the log. A terminal
    /// `RollbackFailed` with no later `Installed` means the flag exists; an
    /// `Installed` after the flag's own `RollbackFailed` means it is cleared.
    /// A flag whose `RollbackFailed` line is not yet in the log is newer
    /// than the log — a crash between the two writes — and is kept.
    fn reconcile_flag(&self) {
        let entries = match self.store.log_entries() {
            Ok(entries) => entries,
            Err(err) => {
                tracing::error!(error = %err, "watchdog: log.jsonl unreadable; flag left as is");
                return;
            }
        };
        let mut flag = match self.store.rollback_failed_flag() {
            Ok(flag) => flag,
            Err(err) => {
                tracing::error!(error = %err, "watchdog: rollback-failed.json unreadable");
                return;
            }
        };
        let installed_after = |i: usize| {
            entries[i + 1..]
                .iter()
                .any(|e| e.event == LogEvent::Installed)
        };

        if let Some(current) = &flag {
            let position = entries.iter().rposition(|e| {
                e.event == LogEvent::RollbackFailed
                    && e.request_id == current.request_id
                    && e.serial == Some(current.serial)
            });
            match position {
                None => return, // newer than the log; the state handling finishes it
                Some(i) if installed_after(i) => {
                    tracing::info!(request_id = %current.request_id,
                        "watchdog: a confirmed install followed the failed rollback; clearing it");
                    if let Err(err) = self.store.remove_rollback_failed_flag() {
                        tracing::error!(error = %err, "watchdog: could not clear the flag");
                        return;
                    }
                    flag = None;
                }
                Some(_) => {}
            }
        }

        let Some(last) = entries
            .iter()
            .rposition(|e| e.event == LogEvent::RollbackFailed)
        else {
            return;
        };
        if installed_after(last) {
            return;
        }
        let entry = &entries[last];
        let names_last = flag
            .as_ref()
            .is_some_and(|f| f.request_id == entry.request_id && Some(f.serial) == entry.serial);
        if !names_last {
            let rebuilt = RollbackFailedFlag {
                request_id: entry.request_id.clone(),
                serial: entry.serial.unwrap_or(0),
                detail: entry.detail.clone(),
            };
            tracing::warn!(request_id = %rebuilt.request_id,
                "watchdog: restoring the failed-rollback flag from the log");
            if let Err(err) = self.store.write_rollback_failed_flag(&rebuilt) {
                tracing::error!(error = %err, "watchdog: could not write the flag");
            }
        }
    }

    /// Runs the startup recovery, then checks the deadline every `interval`
    /// for the life of the process. Started on a thread of its own by
    /// `main`.
    pub fn run_supervisor(self: Arc<Self>, interval: Duration) {
        self.recover_at_startup();
        self.watch_deadline(interval);
    }

    /// Checks the deadline every `interval`, for ever. The half of
    /// [`Self::run_supervisor`] after recovery, separate so a test can drive
    /// it alone.
    pub fn watch_deadline(&self, interval: Duration) {
        loop {
            std::thread::sleep(interval);
            self.tick();
        }
    }

    // --------------------------------------------------------- rollback

    /// Puts the copy back and restarts both daemons, then records how that
    /// went. The caller holds the gate. `cause` says why, in the words a
    /// device is shown; `at_boot` makes the restart wait for the user
    /// manager first ([`BOOT_WAIT`]).
    fn roll_back(
        &self,
        state: &WatchdogState,
        reason: &str,
        cause: &str,
        at_boot: bool,
        publish: &mut dyn FnMut(DeployResult),
    ) {
        self.rolled_back
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((state.request_id.clone(), state.serial));
        match self.restore(at_boot) {
            Ok(()) => {
                let message = cause.to_string();
                if let Err(err) = self.append(
                    LogEvent::RolledBack,
                    state,
                    Some(encode_detail(reason, &message)),
                ) {
                    tracing::error!(error = %err, "watchdog: could not record the rollback");
                }
                self.remove_state();
                tracing::warn!(request_id = %state.request_id, reason, "watchdog: rolled back");
                publish(DeployResult {
                    request_id: state.request_id.clone(),
                    serial: state.serial,
                    outcome: DeployOutcome::RolledBack,
                    message,
                    candidate_build: state.candidate_build.clone(),
                    reason: Some(reason.to_string()),
                    outstanding_rollback_failure: rollback_failure_outstanding(&self.store),
                });
            }
            Err(step) => {
                let message = format!("{cause} During the rollback, {step}");
                let detail = encode_detail(reason, &message);
                // The flag first: it is what keeps the warning up, and what
                // tells a restart after a crash here not to restore again.
                if let Err(err) = self.store.write_rollback_failed_flag(&RollbackFailedFlag {
                    request_id: state.request_id.clone(),
                    serial: state.serial,
                    detail: Some(detail.clone()),
                }) {
                    tracing::error!(error = %err, "watchdog: could not write rollback-failed.json");
                }
                if let Err(err) = self.append(LogEvent::RollbackFailed, state, Some(detail)) {
                    tracing::error!(error = %err, "watchdog: could not record the failed rollback");
                }
                self.remove_state();
                tracing::error!(request_id = %state.request_id, reason, step,
                    "watchdog: rollback failed; not retrying");
                publish(DeployResult {
                    request_id: state.request_id.clone(),
                    serial: state.serial,
                    outcome: DeployOutcome::RollbackFailed,
                    message,
                    candidate_build: state.candidate_build.clone(),
                    reason: Some(reason.to_string()),
                    outstanding_rollback_failure: true,
                });
            }
        }
    }

    /// The restore itself. `Err` carries the device-facing words for the
    /// step that failed; the cause, which may name paths, is logged here.
    fn restore(&self, at_boot: bool) -> Result<(), String> {
        if let Err(err) = self.restore_files() {
            tracing::error!(error = %err, "watchdog: restoring the previous build's files failed");
            return Err("the previous build's files could not be written back.".to_string());
        }
        if at_boot {
            self.wait_for_user_manager();
        }
        let restarts: [(&str, Vec<String>); 2] = [
            ("tunel-cp", install::restart_tunel_cp(&self.operator)),
            (
                "tunneld",
                install::RESTART_TUNNELD
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
        ];
        for (label, command) in restarts {
            if let Err(err) = self.restarter.restart(label, &command, RESTART_TIME_LIMIT) {
                tracing::error!(error = %err, unit = label,
                    "watchdog: restart during rollback failed or overran");
                return Err(format!(
                    "restarting {label} failed or took longer than {} seconds.",
                    RESTART_TIME_LIMIT.as_secs()
                ));
            }
        }
        Ok(())
    }

    /// Writes `previous/` back over the live files: each binary the copy
    /// holds, and the managed PWA directory replaced wholesale.
    fn restore_files(&self) -> anyhow::Result<()> {
        let previous = self.store.previous_dir();
        if !previous.is_dir() {
            anyhow::bail!("{} does not exist", previous.display());
        }
        for name in MANAGED_BINARIES {
            let copy = previous.join("bin").join(name);
            if copy.is_file() {
                install::install_file_atomic(&copy, &self.bin_dir.join(name), 0o755)?;
            }
        }
        let pwa_copy = previous.join("pwa");
        if pwa_copy.is_dir() {
            install::replace_pwa_dir(&pwa_copy, &self.pwa_dir, &preserve_list())?;
        }
        Ok(())
    }

    /// Waits up to [`BOOT_WAIT`] for the operator's user manager to answer.
    /// Returns whether it did; the caller restarts either way.
    fn wait_for_user_manager(&self) -> bool {
        let started = self.clock.now_ms();
        loop {
            if self.restarter.manager_answers() {
                return true;
            }
            if self.clock.now_ms().saturating_sub(started) >= BOOT_WAIT.as_millis() as u64 {
                tracing::warn!(
                    "watchdog: the user manager did not answer within the boot wait; \
                     restarting anyway"
                );
                return false;
            }
            self.clock.pause(BOOT_POLL);
        }
    }

    // --------------------------------------------------------- snapshot

    /// Copies the live managed files into `previous/`, replacing any older
    /// copy only once the new one is complete. Runs before `watchdog.json`
    /// is written, so a crash here leaves no state file and every live file
    /// untouched.
    fn snapshot(&self) -> anyhow::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        let root = self.store.root();
        let fresh = root.join(PREVIOUS_NEW_DIR);
        if fs::symlink_metadata(&fresh).is_ok() {
            fs::remove_dir_all(&fresh)?;
        }
        fs::DirBuilder::new().mode(0o700).create(&fresh)?;
        for name in MANAGED_BINARIES {
            let live = self.bin_dir.join(name);
            if live.is_file() {
                install::install_file_atomic(&live, &fresh.join("bin").join(name), 0o755)?;
            }
        }
        if self.pwa_dir.is_dir() {
            install::sync_pwa_dir(&self.pwa_dir, &fresh.join("pwa"), &preserve_list())?;
        }
        let previous = self.store.previous_dir();
        if fs::symlink_metadata(&previous).is_ok() {
            fs::remove_dir_all(&previous)?;
        }
        fs::rename(&fresh, &previous)?;
        if let Ok(dir) = fs::File::open(root) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    // ---------------------------------------------------------- helpers

    fn append(
        &self,
        event: LogEvent,
        state: &WatchdogState,
        detail: Option<String>,
    ) -> anyhow::Result<()> {
        self.store.append_log(LogEntry {
            ts: self.clock.now_ms(),
            event,
            request_id: state.request_id.clone(),
            sha256: state.sha256.clone(),
            serial: Some(state.serial),
            sig: None,
            detail,
        })
    }

    fn remove_state(&self) {
        if let Err(err) = self.store.remove_watchdog_state() {
            tracing::error!(error = %err, "watchdog: could not remove watchdog.json");
        }
    }
}

fn preserve_list() -> Vec<String> {
    PWA_PRESERVE.iter().map(|s| s.to_string()).collect()
}

fn no_device_sentence() -> String {
    format!(
        "No device confirmed the new build within {} minutes.",
        COMMIT_WINDOW.as_secs() / 60
    )
}

fn restart_failed_sentence(label: &str) -> String {
    format!(
        "Restarting {label} failed or took longer than {} seconds.",
        RESTART_TIME_LIMIT.as_secs()
    )
}

// ------------------------------------------------------------ build id

/// The build id the install will serve. A bundle carrying `pwa/` replaces
/// the managed app, so its id can come only from the bundle's own
/// `pwa/sw.js`; with none there (or none readable in it) the answer is
/// `None`, never the live build, which the install is about to take away. A
/// bundle with no `pwa/` leaves the live app served, so its id is the live
/// `sw.js`'s. `None` means no device can commit, and the install rolls back
/// at its deadline.
pub fn candidate_build(bundle: &Path, carries_pwa: bool, live_pwa_dir: &Path) -> Option<String> {
    if carries_pwa {
        return sw_js_in_bundle(bundle).and_then(|text| find_build_id(&text));
    }
    let file = fs::File::open(live_pwa_dir.join("sw.js")).ok()?;
    let mut text = String::new();
    file.take(SW_JS_READ_CAP).read_to_string(&mut text).ok()?;
    find_build_id(&text)
}

fn sw_js_in_bundle(bundle: &Path) -> Option<String> {
    let file = fs::File::open(bundle).ok()?;
    let mut archive = tar::Archive::new(file);
    for entry in archive.entries().ok()? {
        let entry = entry.ok()?;
        let is_sw = entry
            .path()
            .ok()
            .is_some_and(|p| p == Path::new("pwa/sw.js"));
        if is_sw {
            let mut text = String::new();
            entry.take(SW_JS_READ_CAP).read_to_string(&mut text).ok()?;
            return Some(text);
        }
    }
    None
}

/// The first `tunel-shell-<12 lowercase hex>` in `text`.
pub fn find_build_id(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(at) = rest.find(BUILD_ID_PREFIX) {
        let after = &rest[at + BUILD_ID_PREFIX.len()..];
        let hex: String = after
            .chars()
            .take_while(|c| c.is_ascii_digit() || ('a'..='f').contains(c))
            .collect();
        if hex.len() >= BUILD_ID_HEX_LEN {
            return Some(format!("{BUILD_ID_PREFIX}{}", &hex[..BUILD_ID_HEX_LEN]));
        }
        rest = after;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle_with(dir: &Path, entries: &[(&str, &str)]) -> std::path::PathBuf {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, path, content.as_bytes())
                .unwrap();
        }
        let path = dir.join("bundle.tar");
        fs::write(&path, builder.into_inner().unwrap()).unwrap();
        path
    }

    /// Property: a bundle that carries `pwa/` but no `pwa/sw.js` has no
    /// candidate build: the install replaces the app, so the live id would
    /// name a build no device will be served. A bundle with no `pwa/` reads
    /// the live one, and one with its own `sw.js` reads that.
    ///
    /// Mutation: fall through to the live `sw.js` when the bundle carries
    /// `pwa/` but no `sw.js` (the code before this fix). Run: the first
    /// assertion reads the live id and fails.
    #[test]
    fn a_pwa_bundle_without_sw_js_has_no_candidate_build() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("sw.js"), "const C = 'tunel-shell-111111111111';").unwrap();

        let no_sw = bundle_with(dir.path(), &[("bin/tunneld", "x"), ("pwa/app.js", "y")]);
        assert_eq!(candidate_build(&no_sw, true, &live), None);
        assert_eq!(
            candidate_build(&no_sw, false, &live).as_deref(),
            Some("tunel-shell-111111111111")
        );

        let with_sw = bundle_with(
            dir.path(),
            &[("pwa/sw.js", "const C = 'tunel-shell-222222222222';")],
        );
        assert_eq!(
            candidate_build(&with_sw, true, &live).as_deref(),
            Some("tunel-shell-222222222222")
        );
    }

    #[test]
    fn find_build_id_reads_the_served_shape() {
        let sw = "const CACHE = 'tunel-shell-9bd2341b0607';\nself.addEventListener(...)";
        assert_eq!(
            find_build_id(sw).as_deref(),
            Some("tunel-shell-9bd2341b0607")
        );
        assert_eq!(find_build_id("tunel-shell-abc"), None);
        assert_eq!(find_build_id("nothing here"), None);
    }

    #[test]
    fn detail_round_trips_and_leaves_other_text_alone() {
        let d = encode_detail(NO_DEVICE_REACHED, "x: y");
        assert_eq!(
            decode_detail(&d),
            (Some(NO_DEVICE_REACHED.to_string()), "x: y".to_string())
        );
        assert_eq!(
            decode_detail("restarting: failed"),
            (None, "restarting: failed".to_string())
        );
    }

    /// Property: a detail stored by an earlier updater, in the old wording
    /// with semicolons, still splits into its reason and its text.
    ///
    /// Mutation: have `decode_detail` return `(None, detail)` always. Run:
    /// the reason is lost.
    #[test]
    fn a_detail_stored_in_the_old_wording_still_splits() {
        let old = "install_failed: the install stopped before it finished; the previous build was restored";
        assert_eq!(
            decode_detail(old),
            (
                Some(INSTALL_FAILED.to_string()),
                "the install stopped before it finished; the previous build was restored"
                    .to_string()
            )
        );
    }

    /// Property: a restart command that overruns its limit is reported as a
    /// failure promptly, not waited out.
    ///
    /// Mutation: in `run_bounded`, never check the limit. Run: the call
    /// waits out the 30-second command, returns `Ok`, and `unwrap_err`
    /// panics.
    #[test]
    fn run_bounded_fails_an_overrunning_command_at_its_limit() {
        let started = Instant::now();
        let cmd: Vec<String> = ["sh", "-c", "exec sleep 30"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let err = run_bounded(&cmd, Duration::from_millis(200)).unwrap_err();
        assert!(err.to_string().contains("did not finish"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the bound must end the wait, took {:?}",
            started.elapsed()
        );
        let ok: Vec<String> = vec!["true".to_string()];
        run_bounded(&ok, Duration::from_secs(10)).unwrap();
        let fails: Vec<String> = vec!["false".to_string()];
        assert!(run_bounded(&fails, Duration::from_secs(10)).is_err());
    }
}
