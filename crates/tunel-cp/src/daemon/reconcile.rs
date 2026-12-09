//! The reconciliation sweep, the heartbeat and the loops that run them.

use super::{
    found, frame, Cp, OwnerHardStopIntentResolution, OOM_LOOKBACK_MS, RECONCILE_INTERVAL,
    REGISTRY_WATCH_SLICE, SETTLE_DEADLINE_MS, SETTLING_NOTE, STARTUP_DEADLINE_MS,
};
use crate::launcher::Liveness;
use crate::lifecycle;
use crate::registry::ResidentState;
use proto::frame::now_ms;
use proto::payload::{Heartbeat, ServerPayload as _, HEARTBEAT};
use std::time::{Duration, Instant};

impl Cp {
    /// Runs one reconciliation pass now, for a caller that cannot wait for the
    /// loop's next tick. A control plane's own restart ends every resident it
    /// started, so the records it inherits describe processes this process
    /// never observed.
    pub fn reconcile(&self) {
        self.reconcile_records();
    }

    /// Reconciles every record against what the launcher can see.
    ///
    /// `reconcile_loop` calls it on its own thread, once at startup and every
    /// `RECONCILE_INTERVAL` after. Without it, a resident that ends without any
    /// observed event (an unconfirmed kill that did succeed, a harness that
    /// outlived its shim) would keep a row showing it running until the
    /// control plane next restarts.
    ///
    /// Records are aged by `state_since` rather than by the resident's last
    /// output. A working resident refreshes the latter, so a state written and
    /// then abandoned would look recent for as long as the resident stayed
    /// busy.
    ///
    /// The probe runs outside the registry lock, so the write reads the
    /// record again and requires the same `(state, state_since)` pair. A write
    /// made during the probe has stronger evidence and takes precedence.
    pub(crate) fn reconcile_records(&self) {
        if let Err(error) = self.reconcile_owner_hard_stop_intents() {
            tracing::warn!(error = %error, "could not reconcile owner hard Stop intents");
        }
        #[cfg(feature = "testing")]
        self.test_hooks.owner_intent_recovery();
        if let Err(error) = self.reconcile_native_owner_lifecycle_debts() {
            tracing::warn!(error = %error, "could not reconcile native owner lifecycle effects");
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(error = %error, "could not reconcile native cancellation settlements");
        }
        if let Err(error) = self.reconcile_retirements() {
            tracing::warn!(error = %error, "could not reconcile resident retirements");
        }
        if let Err(error) = self.reconcile_coordinator_messages() {
            tracing::warn!(error = %error, "could not reconcile coordinator messages");
        }
        // This transaction blocks, unlike the heartbeat's registry work. It is
        // not on the thread that carries the phone's kill-switch signal, so
        // waiting for another writer delays nothing the phone watches. Not
        // waiting would skip a whole interval, including the startup pass that
        // reconciles inherited intents, whereas the heartbeat loses only one
        // tick.
        let candidates = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|r| {
                    if r.execution.kind != proto::payload::ExecutionKind::Independent {
                        return false;
                    }
                    // A launch in progress needs the long window: a one-shot
                    // `tunel-cp start` in another process registers `Starting`
                    // before it launches, so a pass with no window would
                    // reconcile a resident whose unit does not exist yet. Every
                    // other state is written by an operation that finishes in
                    // seconds. It still needs a window, because a kill between
                    // its declaration and confirmation must not be read as a
                    // failed handoff, but a short one, or an inherited row
                    // keeps showing a resident running for a minute after the
                    // process that wrote it died.
                    let window = if r.state == ResidentState::Starting {
                        STARTUP_DEADLINE_MS
                    } else {
                        SETTLE_DEADLINE_MS
                    };
                    now_ms().saturating_sub(r.state_since) > window
                })
                .map(|r| {
                    (
                        r.model_id.clone(),
                        r.unit.clone(),
                        r.state,
                        r.state_since,
                        r.reason.is_some(),
                    )
                })
                .collect::<Vec<_>>())
        });
        let candidates = match candidates {
            Ok(candidates) => candidates,
            Err(err) => {
                tracing::warn!(error = %err, "the registry could not be read for reconciliation");
                return;
            }
        };
        for (model_id, unit, state, state_since, explained) in candidates {
            // A connected shim is stronger evidence than any launcher probe,
            // and the lifecycle receives it as a harness that produced output.
            // The check is never nested inside a registry transaction (see
            // `lock_order.rs` for the connection table's place in the order).
            //
            // This branch deliberately skips the generation re-read the probe
            // branch below makes. Nothing was waited on, so no other writer
            // could have written in between, and the evidence does not go
            // stale as a probe's does: a shim connected now takes precedence
            // over whatever a concurrent writer decided from a record.
            if self.shims.is_connected(&model_id) {
                // `HandingOff` is the one state in which a connection is not
                // treated as a harness producing output. The lifecycle refuses
                // that promotion because a harness active during a declared
                // kill is the process the kill targets. But this pass reaches
                // only records whose state is unchanged past the settle
                // deadline, so the kill is no longer running: it was declared
                // by a process that then died. A shim still connected is the
                // sweep's own evidence that the resident is alive, which is
                // exactly the `Swept` event the probe below would produce if a
                // probe could observe a connection.
                let observed = if state == ResidentState::HandingOff {
                    lifecycle::Event::Swept {
                        liveness: Liveness::Alive,
                    }
                } else {
                    lifecycle::Event::HarnessSpoke
                };
                let gate = self.lifecycle.gate(&model_id);
                let local = gate.lock();
                let claim = match local.flock(&self.cfg.store_dir) {
                    Ok(claim) => claim,
                    Err(err) => {
                        tracing::warn!(model_id, error = %err, "could not claim lifecycle during reconciliation");
                        continue;
                    }
                };
                match self.reconcile_owner_hard_stop_intent_locked(&claim) {
                    Ok(OwnerHardStopIntentResolution::NoIntent) => {}
                    Ok(
                        OwnerHardStopIntentResolution::Handled
                        | OwnerHardStopIntentResolution::GoneCommitted,
                    ) => continue,
                    Err(err) => {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "a hard Stop intent could not be resolved before shim promotion"
                        );
                        continue;
                    }
                }
                if !self.shims.is_connected(&model_id) {
                    continue;
                }
                let wrote = self.registry.with(|registry| {
                    let unchanged = registry
                        .get(&model_id)
                        .is_some_and(|r| r.state == state && r.state_since == state_since);
                    if !unchanged {
                        return Ok(None);
                    }
                    registry.apply(&model_id, &observed)
                });
                if let Err(err) = wrote {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a record contradicted by a connected shim could not be corrected"
                    );
                }
                continue;
            }
            let liveness = self.launcher.liveness(&unit);
            let gate = self.lifecycle.gate(&model_id);
            let local = gate.lock();
            let claim = match local.flock(&self.cfg.store_dir) {
                Ok(claim) => claim,
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "could not claim lifecycle during reconciliation");
                    continue;
                }
            };
            match self.reconcile_owner_hard_stop_intent_locked(&claim) {
                Ok(OwnerHardStopIntentResolution::NoIntent) => {}
                Ok(
                    OwnerHardStopIntentResolution::Handled
                    | OwnerHardStopIntentResolution::GoneCommitted,
                ) => continue,
                Err(err) => {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a hard Stop intent could not be resolved before sweep interpretation"
                    );
                    continue;
                }
            }
            // The same generation is required after the unlocked probe. Any
            // lifecycle writer in this process or in a one-shot CLI either
            // finished before this claim or waits until this decision is
            // durable.
            let unchanged = self.registry.with(|registry| {
                Ok(registry
                    .get(&model_id)
                    .is_some_and(|r| r.state == state && r.state_since == state_since))
            });
            if !matches!(unchanged, Ok(true)) || self.shims.is_connected(&model_id) {
                continue;
            }
            // A unit still stopping this long after its state was written
            // still has processes running, so the row gets the stop-delay note
            // rather than a label that does not change.
            if liveness != Liveness::Gone && self.launcher.is_deactivating(&unit) {
                self.trace.note_settling(&model_id, SETTLING_NOTE);
            } else {
                self.trace.clear_settling(&model_id);
            }
            let owner_outcome = if liveness != Liveness::Gone {
                None
            } else if matches!(state, ResidentState::HandingOff | ResidentState::HandedOff) {
                Some(crate::native::NativeOwnerLifecycleOutcome::HandedOff)
            } else {
                Some(crate::native::NativeOwnerLifecycleOutcome::Failed)
            };
            let observed = if liveness == Liveness::Gone
                && !explained
                && self
                    .launcher
                    .oom_killed(&unit, state_since.saturating_sub(OOM_LOOKBACK_MS))
            {
                lifecycle::Event::KilledAtLimit
            } else if state == ResidentState::Starting {
                lifecycle::Event::StartupDeadlinePassed { liveness }
            } else {
                lifecycle::Event::Swept { liveness }
            };
            let wrote = match owner_outcome {
                Some(outcome) => self.apply_confirmed_owner_outcome(&claim, &observed, outcome),
                None => self
                    .registry
                    .with(|registry| registry.apply(&model_id, &observed)),
            };
            match wrote {
                Ok(Some(now)) => {
                    // A pass that writes `Stopped` has the same evidence as a
                    // confirmed kill: the launcher reports the unit gone. No
                    // request the resident made is still awaited, and dropping
                    // them here stops the expiry sweep from writing an `expired`
                    // outcome for a request no harness will read, including one
                    // carried across a restart whose resident did not return.
                    // The drop writes no trace record, like every other drop
                    // for a resident confirmed stopped and unlike the expiry
                    // sweep's: that record exists to withdraw the phone's Allow
                    // and Decline, and a stopped record has already withdrawn
                    // them. See `drop_pending_approvals`.
                    //
                    // `Unreachable` drops nothing: missing evidence is not
                    // proof the resident ended, and a harness that is still
                    // running can still be answered.
                    if now == ResidentState::Stopped {
                        self.drop_pending_approvals(&model_id);
                    }
                    tracing::info!(
                        model_id,
                        unit = %unit,
                        was = state.as_wire(),
                        now = now.as_wire(),
                        "a record was reconciled against what the launcher can see"
                    )
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "a record could not be reconciled")
                }
            }
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(error = %error, "native cancellation settlement remains owed after lifecycle reconciliation");
        }
    }

    /// Runs one reconciliation pass over the registry as the running daemon
    /// would, for a test that runs the pass instead of waiting for its loop.
    ///
    /// Unlike `reconcile_loop`'s pass, it deliberately does *not* drain the
    /// marks the pass may queue. Its many callers build their control plane
    /// with `Cp::open` to test `reconcile_records`'s sweep without the trace,
    /// and `drain_owed` returns early on an unbound `Cp` in any case.
    /// `drain_marks_once` is the entry point for the drain itself.
    #[cfg(feature = "testing")]
    pub(crate) fn reconcile_once(&self) {
        // Activity is saved first, as the heartbeat does on its own thread.
        // Trace activity is held in memory while records arrive, so without
        // this a record would show its state before the resident's latest
        // output.
        let trace = &self.trace;
        let _ = self.registry.with(|registry| trace.fold_activity(registry));
        // Launcher probes must stay outside the registry transaction.
        self.reconcile_records();
    }

    /// Runs the drain part of `reconcile_loop`'s pass separately rather than
    /// inside `reconcile_once` (whose doc comment explains why). It is for a
    /// test of the drain itself, on a `Cp` built with `Cp::new` or `.bind()`,
    /// the only configuration in which the drain runs.
    ///
    /// Despite its name, it performs every pending write a record carries,
    /// including the held period a one-shot pick-up recorded, because the
    /// pass it replaces is `drain_all_owed`, and a test of a daemon that
    /// starts later needs all of it.
    #[cfg(feature = "testing")]
    pub(crate) fn drain_marks_once(&self) {
        self.drain_all_owed();
    }

    /// The per-model drain (marks and any pending held period), for a test
    /// that needs one model's pending writes performed rather than a whole
    /// pass.
    #[cfg(feature = "testing")]
    pub(crate) fn drain_marks_for(&self, model_id: &str) {
        self.drain_owed(model_id);
    }

    /// Publishes the heartbeat, the liveness signal of the watch and stop
    /// path, until daemon shutdown, across replacements of the tunnel link.
    ///
    /// **Nothing on this thread parses anything, deliberately.** Both bodies
    /// published here are *built* from their declared types, [`Heartbeat`] and
    /// [`Activity`], and neither is validated against one afterwards. That
    /// matters: a construction cannot fail, and a check can. The frame's
    /// arrival, not its content, proves the kill switch is available, so a
    /// validation that could reject a heartbeat on this thread would also
    /// suppress the phone's "kill switch may be down" warning, and nothing
    /// would show the failure.
    ///
    /// The map comes typed from `Registry::models_body`, is annotated, still
    /// typed, by `Trace::with_pending_approval_counts`, and is serialized once
    /// when published. `Trace::publish_models_now`, the other publisher, on
    /// another thread, builds it the same way, so there is one shape and no
    /// path that builds part of it untyped.
    pub(super) fn beat(&self) {
        while !self.shutdown.stopping() {
            if let Err(err) = self.publish(frame(
                "control",
                None,
                HEARTBEAT,
                Heartbeat { t: now_ms() }.to_body(),
            )) {
                tracing::warn!(error = %err, "failed to publish a heartbeat");
            }
            // Trace activity is saved before the current map is published.
            let trace = &self.trace;
            let map = self.registry.try_with(|registry| {
                if let Err(err) = trace.fold_activity(registry) {
                    tracing::warn!(error = %err, "could not record trace activity");
                }
                Ok(registry.models_body())
            });
            match map {
                Ok(Some(map)) => {
                    let counts = self.approvals.pending_approval_counts();
                    let map = self.trace.with_pending_approval_counts(map, &counts);
                    if let Err(err) = self.publish_models_if_changed(map) {
                        tracing::warn!(error = %err, "failed to publish the activity map");
                    }
                }
                Ok(None) => {
                    tracing::debug!("the registry was busy; the activity map waits a tick")
                }
                Err(err) => tracing::warn!(error = %err, "could not read the registry"),
            }
            // A park that returns on shutdown, so the heartbeat interval does
            // not delay joining this thread.
            self.shutdown
                .park(Duration::from_millis(self.cfg.heartbeat_ms));
        }
    }

    /// Reconciles on its own cadence, on its own thread, until shutdown.
    ///
    /// It never runs on the heartbeat's thread. A pass probes the launcher
    /// once per record it examines, each probe limited by the launcher's own
    /// deadline rather than by anything here, and writes its result through a
    /// blocking registry transaction. Run on the heartbeat's thread, a few
    /// unresponsive units would delay the heartbeat until the phone reports
    /// that the kill switch may be down, and a slow user manager is exactly
    /// when that is the wrong message for an operator about to use it.
    ///
    /// The first pass runs immediately, which reconciles the intents left by
    /// whatever ran before this process.
    ///
    /// The approval expiry sweep runs here, not on the heartbeat, for the same
    /// reason: expiring a request writes the trace store and a shim socket per
    /// request, and a resident that has stopped reading its stdin would
    /// otherwise consume the heartbeat's time. Its window is
    /// `APPROVAL_EXPIRY`, so this thread's cadence is precise enough.
    ///
    /// **The park between passes is sliced, and each slice checks the
    /// registry file.** A one-shot CLI process records a transition's pending
    /// mark *after* its kill, which is after the daemon's own socket-close
    /// drain has already run and found nothing. Without the check the mark
    /// waits a whole interval, and the trace explains a row change half a
    /// minute after it happened. A changed file triggers `drain_all_owed` and
    /// nothing else: `reconcile_records` costs a launcher probe per record and
    /// keeps `RECONCILE_INTERVAL`, which is why it runs on this thread rather
    /// than the heartbeat's. The lock order is unchanged, because this is the
    /// same drain, from the same thread, that ends every pass.
    pub(super) fn reconcile_loop(&self) {
        // A debug build may also scan for found Claude Code processes between
        // passes. A release build scans once per pass only.
        let found_every = found::found_scan_every(
            cfg!(debug_assertions),
            std::env::var(found::TEST_ONLY_FOUND_SCAN_MS_ENV)
                .ok()
                .as_deref(),
        );
        while !self.shutdown.stopping() {
            // Read before the pass, not after it. A write another process
            // makes while the pass runs, after the final drain has read the
            // records, would otherwise be counted as already seen, and its
            // mark would wait a whole interval. The pass's own writes change
            // the file too, which costs one more drain that finds nothing.
            let mut seen = self.registry_stamp();
            self.reconcile_records();
            // After the sweep, so a resident the sweep just found stopped shows
            // no found rows in the same pass.
            self.refresh_found_processes();
            self.retry_write_grant_work();
            self.sweep_expired_approvals();
            self.sweep_expired_compacts();
            self.sweep_expired_harness_models();
            // Last in the pass, so a mark this pass's own sweep just queued is
            // written in the same pass rather than an interval later. The first
            // pass runs immediately, so it performs every pending write a
            // one-shot CLI left, and every one a previous daemon had not
            // performed when it stopped.
            self.drain_all_owed();
            #[cfg(feature = "testing")]
            self.test_hooks.reconcile_after_final_drain();
            self.apps.tick();
            // A monotonic deadline rather than a count of slices: `park` is a
            // condvar wait, so each spurious wake would otherwise shorten the
            // interval, and the sweep's cadence is the one thing this loop must
            // not change.
            let until = Instant::now() + RECONCILE_INTERVAL;
            let mut found_due = found_every.map(|every| Instant::now() + every);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() || self.shutdown.stopping() {
                    break;
                }
                let mut slice = REGISTRY_WATCH_SLICE.min(left);
                if let Some(due) = found_due {
                    slice = slice.min(due.saturating_duration_since(Instant::now()));
                }
                self.shutdown.park(slice);
                if self.shutdown.stopping() {
                    break;
                }
                // An app whose opener has been gone past the grace period stops
                // within one slice of it, not one pass.
                self.apps.tick();
                if let (Some(due), Some(every)) = (found_due, found_every) {
                    if Instant::now() >= due {
                        self.refresh_found_processes();
                        found_due = Some(Instant::now() + every);
                    }
                }
                let now = self.registry_stamp();
                if now == seen {
                    continue;
                }
                // Recorded before the drain, not after it. The drain removes
                // what it wrote from the records, which changes the file again,
                // and reading the stamp afterwards would hide any write a third
                // process made while the drain ran. Recording it first costs
                // one more check that finds nothing pending, after which the
                // stamp stays unchanged.
                seen = now;
                self.drain_all_owed();
            }
        }
    }
}
