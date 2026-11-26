//! Stopping, resuming and handing off a resident: the kill path, the
//! in-flight mark, and the terminal resume command.

use super::{
    launch_refusal, session_in_use, Cp, HolderRule, LaunchOptions, LifecycleClaim, StopMode, Trace,
    PICK_UP_STOP_FIRST,
};
use crate::launcher::{Liveness, StopOutcome};
use crate::lifecycle;
use crate::registry::ResidentState;
use proto::frame::now_ms;
use proto::harness::Harness;
use std::path::Path;

/// Holds a resident's row at *Stopping…* for the length of one kill.
///
/// It is a guard rather than a pair of calls because the kill path returns by
/// many routes, several of them through `?`. A mark left set outlasts the stop
/// that set it and only a restart clears it, so the release must run on every
/// route, including a branch someone forgets.
struct KillInFlight<'a> {
    trace: &'a Trace,
    model_id: &'a str,
}

impl<'a> KillInFlight<'a> {
    fn new(trace: &'a Trace, model_id: &'a str) -> Self {
        trace.kill_started(model_id);
        Self { trace, model_id }
    }
}

impl Drop for KillInFlight<'_> {
    fn drop(&mut self) {
        self.trace.kill_finished(self.model_id);
    }
}

impl Cp {
    /// Stops through the launcher's freeze, kill and confirm path. Success
    /// requires a confirmed end of the unit, and `interrupted` also requires a
    /// successful relaunch.
    pub fn stop_resident(&self, model_id: &str, mode: StopMode) -> anyhow::Result<&'static str> {
        let _resource_admission = (mode == StopMode::Interrupt)
            .then(|| self.acquire_resident_admission())
            .transpose()?;
        // The per-model gate below serialises each model's read-kill-write
        // sequence, so an unresponsive resident cannot block lifecycle work
        // for other models.
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop {
            self.test_hooks.grant_gate("hard-stop-before-gate");
        }
        let gate = self.lifecycle.gate(model_id);
        let stopped = {
            let stopping = gate.lock();
            let native_target = self.registry.with(|registry| {
                Ok(registry.get(model_id).is_some_and(|record| {
                    record.execution.kind == proto::payload::ExecutionKind::Native
                }))
            })?;
            let _in_flight = (!native_target).then(|| KillInFlight::new(&self.trace, model_id));
            if !native_target && self.shims.is_bound() {
                // The `Stopping…` marker is published before the cross-process
                // flock is taken, because publication is not part of the
                // lifecycle decision and must not run inside the flock.
                self.publish_models_now();
            }
            let claim = stopping.flock(&self.cfg.store_dir)?;
            #[cfg(feature = "testing")]
            if mode == StopMode::Stop {
                self.test_hooks.grant_gate("hard-stop-gate-acquired");
            }
            let stopped = self.stop_resident_locked(&claim, mode, None);
            if mode == StopMode::Stop && matches!(stopped, Ok("stopped" | "not-found")) {
                self.settle_write_grants_after_stop(&claim);
            }
            stopped
        };
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop {
            self.test_hooks.grant_gate("hard-stop-gate-released");
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(model_id, error = %error, "native cancellation settlement remains owed");
        }
        // The drain runs outside the gate the kill held, because the drain
        // takes the same gate. A stop from the phone runs in this process, so
        // its pending mark can be written now rather than up to a
        // reconciliation interval later on the screen the operator is
        // watching.
        self.drain_owed(model_id);
        stopped
    }

    /// The kill path, with the model's lifecycle claim already held.
    /// `declare` is the intent a caller writes *before* the kill, so the
    /// handler of a shim close in another process, running when the resident
    /// ends, can read why it ended. The registry file carries that intent, not
    /// a mutex: `handoff` and `stop --interrupt` run in a one-shot CLI process,
    /// and no mutex spans two processes.
    fn stop_resident_locked(
        &self,
        claim: &LifecycleClaim<'_>,
        mode: StopMode,
        declare: Option<lifecycle::Event>,
    ) -> anyhow::Result<&'static str> {
        let model_id = claim.model_id();
        if self.registry.with(|registry| {
            Ok(registry.get(model_id).is_some_and(|record| {
                record.execution.kind == proto::payload::ExecutionKind::Native
            }))
        })? {
            anyhow::bail!(
                "native resident {model_id} has no independent unit; stop its authenticated owner explicitly"
            );
        }
        // An interrupt is a restart, not a hard stop. It is refused here, before
        // the in-progress marker, the restart declaration or the launcher stop
        // could turn a lifecycle event that changes nothing into a real kill
        // and relaunch.
        if mode == StopMode::Interrupt
            && self.registry.with(|registry| {
                Ok(registry
                    .get(model_id)
                    .is_some_and(|record| record.state == ResidentState::Reconfiguring))
            })?
        {
            return Ok("reconfiguring");
        }
        // `stop_resident` sets the in-progress marker and publishes the map
        // before it takes the lifecycle flock. The one-shot `handoff` path has
        // no live adapter to publish through.
        let Some(rec) = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?
        else {
            let retirement_started = self
                .daemon()
                .ok()
                .map(|daemon| {
                    daemon
                        .retirement()
                        .lock()
                        .expect("retirement store")
                        .get(model_id)
                        .map(|record| record.is_some())
                })
                .transpose()?
                .unwrap_or(false);
            if retirement_started {
                self.complete_retirement_after_missing_stop_record_with_stop_claims_held(claim)?;
                return Ok("forgotten");
            }
            return Ok("not-found");
        };
        let declare = match (mode, declare) {
            (_, Some(ev)) => Some(ev),
            // Without a reported session, a relaunch would start new work with
            // no context, so there is no restart to declare.
            (StopMode::Interrupt, None) if rec.session_id.is_some() => {
                Some(lifecycle::Event::RestartDeclared)
            }
            _ => None,
        };
        if let Some(ev) = &declare {
            self.registry.with(|registry| {
                if registry.apply(model_id, ev)?.is_some() {
                    // The write already set the record's `state_since`.
                    return Ok(());
                }
                // A declaration that changed no state still restarts the time
                // window reconciliation measures, which the kill and any
                // relaunch then use. Without it, an interrupt of a record
                // already `starting` would begin its relaunch with a timestamp
                // already past the deadline, and the next pass would treat a
                // resident that is starting as one that never started.
                registry.touch_state(model_id, now_ms())
            })?;
        }
        let hard_stop_intent = if mode == StopMode::Stop && declare.is_none() {
            Some(self.registry.with(|registry| {
                let current = registry.get(model_id).ok_or_else(|| {
                    anyhow::anyhow!("resident {model_id} disappeared before Stop")
                })?;
                registry.prepare_owner_hard_stop_intent(
                    model_id,
                    current.state,
                    current.state_since,
                )
            })?)
        } else {
            None
        };
        #[cfg(feature = "testing")]
        if hard_stop_intent.is_some() {
            self.test_hooks.hard_stop_after_intent_persisted(model_id);
        }
        let stopped = self.stop_unit(&rec.unit);
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop
            && declare.is_none()
            && matches!(&stopped, Ok(StopOutcome::Stopped | StopOutcome::NotFound))
        {
            self.test_hooks.hard_stop_after_launcher_confirmed(model_id);
        }
        // Both confirmed outcomes end the harness that made the requests. An
        // interrupt's relaunch is a new harness, which has none of the old
        // request ids.
        if let Ok(StopOutcome::Stopped | StopOutcome::NotFound) = &stopped {
            self.drop_pending_approvals(model_id);
            // The unit is confirmed gone, so the delay the last sweep observed
            // has ended. If the sweep cleared it instead, the row would show a
            // stop-delay note under a `Stopped` label for up to a whole
            // reconciliation interval.
            self.trace.clear_settling(model_id);
        }
        let stopped = match stopped {
            Ok(stopped) => stopped,
            Err(error) => {
                if let Some(intent) = hard_stop_intent
                    .as_ref()
                    .filter(|_| rec.reason.as_deref() != Some(lifecycle::REASON_DISK_EMERGENCY))
                {
                    if let Err(clear_error) = self.registry.with(|registry| {
                        registry
                            .clear_owner_hard_stop_intent(model_id, intent)
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %clear_error,
                            "an unconfirmed hard Stop intent could not be cleared"
                        );
                    }
                }
                return Err(error);
            }
        };
        let confirmed_event = if rec.reason.as_deref() == Some(lifecycle::REASON_DISK_EMERGENCY) {
            lifecycle::Event::DiskEmergencyStopConfirmed
        } else {
            lifecycle::Event::KillConfirmed
        };
        match stopped {
            StopOutcome::NotFound => {
                self.apply_confirmed_owner_outcome(
                    claim,
                    &confirmed_event,
                    Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                )?;
                Ok("not-found")
            }
            StopOutcome::Failed(why) => {
                // An unconfirmed end cannot justify a stopped state. Only a
                // declaration has a state to revert, and the lifecycle reverts
                // it only from the state the declaration wrote, so an outcome
                // recorded while the kill was running takes precedence.
                if declare.is_some() {
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .apply(model_id, &lifecycle::Event::KillFailed)
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "a stop was not confirmed and the record could not be put back to what it was"
                        );
                    }
                }
                if let Some(intent) = hard_stop_intent
                    .as_ref()
                    .filter(|_| rec.reason.as_deref() != Some(lifecycle::REASON_DISK_EMERGENCY))
                {
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .clear_owner_hard_stop_intent(model_id, intent)
                            .map(|_| ())
                    }) {
                        tracing::warn!(model_id, error = %err, "an unconfirmed hard Stop intent could not be cleared");
                    }
                }
                tracing::warn!(model_id, unit = %rec.unit, reason = %why, "the stop was not confirmed");
                Ok("failed")
            }
            StopOutcome::Stopped => {
                let relaunch = match mode {
                    StopMode::Stop => None,
                    StopMode::Interrupt => {
                        if rec.session_id.is_none() {
                            tracing::info!(
                                model_id,
                                unit = %rec.unit,
                                "the resident was stopped and not brought back: it had reported no session to resume"
                            );
                        }
                        rec.session_id.clone()
                    }
                };
                let Some(session_id) = relaunch else {
                    self.apply_confirmed_owner_outcome(
                        claim,
                        &confirmed_event,
                        Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                    )?;
                    return Ok("stopped");
                };
                // No `KillConfirmed` event is applied before the relaunch, and
                // that omission is deliberate. The record has already declared
                // its restart. Moving it to a stopped state in between would put
                // a state on disk that authorizes an irreversible `forget` for a
                // session that is about to return. That `forget` would come
                // from the phone, in the daemon process, which this model's
                // gate does not cover from the one-shot CLI running the
                // interrupt, and the trace would be deleted.
                //
                // A record the declaration could not move is moved by the
                // launch instead. A record it could move is already in the
                // state the launch would write, and the lifecycle writes
                // nothing. Either way the declaration above restarted the time
                // window this relaunch uses, so nothing here restarts it.
                self.apply_confirmed_owner_outcome(
                    claim,
                    &lifecycle::Event::Launched,
                    Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                )?;
                // Resuming from the transcript restores the context except the
                // interrupted turn.
                let (authority_generation, authority_policy) =
                    if self.launcher.attests_authority_policy() {
                        self.relaunch_authority(&rec)?
                    } else {
                        self.registry
                            .with(|registry| registry.clear_launch_authority(model_id))?;
                        (None, None)
                    };
                if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy)
                {
                    self.registry.with(|registry| {
                        registry.set_launch_authority(model_id, generation, policy.clone())
                    })?;
                }
                let relaunched = self.launcher.launch(&self.launch_spec_for(
                    model_id,
                    &rec.dir,
                    rec.harness,
                    LaunchOptions {
                        prompt: None,
                        resume: Some(session_id),
                        harness_model: rec.harness_model.clone(),
                        provider: rec.provider,
                        authority_generation,
                        authority_policy,
                    },
                ));
                if let Err(err) = relaunched {
                    // A confirmed kill followed by a failed relaunch is
                    // accurately `stopped`. The sandbox sentence goes in the
                    // warning, because only the command line reaches this
                    // path and its user reads the log.
                    let sandbox = crate::sandbox_policy::SandboxUnavailable::in_chain(&err)
                        .then_some(launch_refusal::SANDBOX);
                    tracing::warn!(
                        model_id,
                        error = %err,
                        sandbox,
                        "the resident was stopped but could not be brought back"
                    );
                    // `Gone` is not a guess here: the launcher confirmed this
                    // unit gone moments ago and nothing was started in its
                    // place, which is stronger evidence than a new probe.
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .apply(
                                model_id,
                                &lifecycle::Event::StartupDeadlinePassed {
                                    liveness: Liveness::Gone,
                                },
                            )
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "the resident is down but the registry still records it as starting"
                        );
                    }
                    return Ok("stopped");
                }
                Ok("interrupted")
            }
        }
    }

    /// Relaunches a stopped session. It refuses states that could create a
    /// second transcript writer, and records with no session to resume.
    pub(crate) fn resume_resident(
        &self,
        model_id: &str,
        prompt: Option<String>,
    ) -> anyhow::Result<&'static str> {
        // Serialises resume's read-launch-write sequence with other lifecycle
        // operations on this resident.
        let gate = self.lifecycle.gate(model_id);
        let resumed = {
            let resuming = gate.lock();
            let claim = resuming.flock(&self.cfg.store_dir)?;
            self.resume_resident_locked(&claim, prompt)
        };
        // The drain runs outside the gate, because it takes the gate itself. A
        // pick-up requested from the phone runs in this process, so its
        // pending writes (the held period and the mark) can be written at once.
        // The operator's own `tunel-cp resume` runs in another process and
        // leaves both for this daemon to find.
        //
        // The drain runs after the launch here, and in every case before the
        // relaunched harness's first record. The launch only starts a unit, and
        // `serve_shim` drains on the shim's first message *before* handling it,
        // so whichever drain runs first, the keyboard's conversation is in the
        // channel before anything the new harness writes.
        self.drain_owed(model_id);
        resumed
    }

    /// The body of [`resume_resident`](Self::resume_resident), with the model's
    /// lifecycle claim already held.
    fn resume_resident_locked(
        &self,
        claim: &LifecycleClaim<'_>,
        prompt: Option<String>,
    ) -> anyhow::Result<&'static str> {
        let model_id = claim.model_id();
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => return Ok(crate::resident_slice::admission_refusal_word(&error)),
        };
        let Some(rec) = self.registry.with(|r| Ok(r.get(model_id).cloned()))? else {
            return Ok("not-found");
        };
        if rec.execution.kind == proto::payload::ExecutionKind::Native {
            return Ok("native");
        }
        // The recorded state decides whether a process check is needed. It is
        // never a substitute for the check, so a `NeedsFreeSession` verdict
        // cannot return before the check runs.
        match lifecycle::verdict(rec.state, lifecycle::Action::PickUp) {
            lifecycle::Verdict::Refused(word) => return Ok(word),
            lifecycle::Verdict::Allowed | lifecycle::Verdict::NeedsFreeSession => {}
        }
        let Some(session_id) = rec.session_id.clone() else {
            return Ok("no-session");
        };
        // A best-effort process scan catches common cases of a second writer,
        // but cannot prove that no process holds the session.
        //
        // **This check is deliberately weaker for Codex.** It uses the narrow
        // rule (a process that names the session id), which for Codex detects
        // only a thread id typed on the command line: `codex resume` through
        // its picker or with `--last` puts no id in argv. The wider rule that
        // `forget` uses would count any untargeted `codex resume` in this
        // directory as a holder, and can be wrong. A pick-up refused for a
        // reason the operator cannot see is friction on the common path,
        // whereas a refused deletion only costs a retry. So this check is a
        // convenience that catches a common mistake, not protection.
        if session_in_use(
            &session_id,
            Path::new(self.harness_bin(rec.harness)),
            HolderRule::IdNamed,
        ) {
            return Ok("in-use");
        }
        // Everything said at a keyboard while this session was down must be
        // imported into the trace from here, and **this process may not be
        // the one to write it**. `resume_resident` is the phone's pick-up
        // path, and the operator's own `tunel-cp resume` (the command
        // `handoff` prints) runs this same function in a one-shot process,
        // whose per-process sequence cache would reuse the daemon's sequence
        // numbers and whose outbox has no dial loop to deliver through. So a
        // pending import is recorded and the daemon performs it, exactly as
        // for a lifecycle mark.
        //
        // It is recorded *before* `Launched`, in the same registry
        // transaction, and that order is essential. `owe_import` takes the
        // lower bound from the state this record is about to leave, and
        // `Launched` sets a new `state_since`. A pick-up that skipped the
        // pending import would move the bound past the keyboard's conversation
        // and make it impossible to import, a silent loss where this code
        // otherwise accepts a visible duplicate. A process that dies between
        // the two saves, or after both, leaves a pending import the daemon
        // still performs. A moved bound with no pending import cannot occur.
        //
        // The write below also gives the relaunch its time window to connect,
        // because it sets the record's `state_since`, from which
        // reconciliation measures age.
        //
        // **Every pick-up records the pending import, and the two harnesses
        // complete it by different routes.** For Claude the daemon reads the
        // transcript file the harness leaves. For Codex there is no file this
        // code may read: the thread's history is returned over the harness's
        // own protocol, which only a shim speaks and only while a resident is
        // running, so the relaunched shim forwards the period and
        // `on_held_done` clears the pending import. In both cases the record
        // serves the same purpose, which is why it is recorded even for a
        // route that usually delivers without it. Without it the import
        // happens only if the shim's resume succeeds and every message
        // arrives. A shim killed after the reply, or a spool that overflowed
        // and dropped its newest records, would leave the rest missing with
        // nothing pending and no retry.
        self.registry.with(|r| {
            r.owe_import(model_id)?;
            r.apply(model_id, &lifecycle::Event::Launched).map(|_| ())
        })?;
        let (authority_generation, authority_policy) = if self.launcher.attests_authority_policy() {
            self.relaunch_authority(&rec)?
        } else {
            self.registry
                .with(|registry| registry.clear_launch_authority(model_id))?;
            (None, None)
        };
        if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy) {
            self.registry.with(|registry| {
                registry.set_launch_authority(model_id, generation, policy.clone())
            })?;
        }
        let launched = self.launcher.launch(&self.launch_spec_for(
            model_id,
            &rec.dir,
            rec.harness,
            LaunchOptions {
                prompt,
                resume: Some(session_id),
                harness_model: rec.harness_model.clone(),
                provider: rec.provider,
                authority_generation,
                authority_policy,
            },
        ));
        if let Err(err) = launched {
            tracing::warn!(model_id, error = %err, "the resident could not be brought back");
            // A separate word, so the phone can say what to do: the fix is at
            // the desk, and another pick-up would fail on the same sandbox.
            let word = if crate::sandbox_policy::SandboxUnavailable::in_chain(&err) {
                "sandbox-unavailable"
            } else {
                "failed"
            };
            // The probe runs before the transaction, because the registry lock
            // blocks every other writer, in this process and in any one-shot
            // CLI, for as long as it is held.
            let liveness = self.launcher.liveness(&rec.unit);
            let confirmed_gone = liveness == Liveness::Gone;
            let event = lifecycle::Event::StartupDeadlinePassed { liveness };
            let result = if confirmed_gone {
                // Nothing started, so the session returns to its state before
                // the pick-up: its state, label and history stay, and the trace
                // records why it did not resume. "Never started" would be true
                // of this attempt and false of the session.
                let because = if word == "sandbox-unavailable" {
                    launch_refusal::SANDBOX
                } else {
                    launch_refusal::FAILED
                };
                self.restore_refused_pick_up(claim, &rec, because)
            } else {
                self.registry
                    .with(|r| r.apply(model_id, &event).map(|_| ()))
            };
            if let Err(err) = result {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "the resident is down but the registry still records it as starting"
                );
            }
            return Ok(word);
        }
        // This path writes no trace record, neither the mark nor the
        // keyboard's messages. It can run in a one-shot CLI process
        // (`tunel-cp resume`) as well as in this daemon, and only the daemon
        // can both assign a channel's sequence numbers correctly (see
        // `TraceStore`'s per-process cache) and deliver a live frame (a
        // one-shot process runs no dial loop). The transaction above recorded
        // both pending writes under the registry lock the two processes share,
        // and the daemon performs them, on this call's own drain or on its
        // next pass.
        Ok("resumed")
    }

    /// Stops the resident and requires a confirmed end before returning the
    /// terminal resume command. Otherwise a second writer could open the same
    /// transcript.
    pub fn handoff(&self, model_id: &str) -> anyhow::Result<String> {
        // The handoff is declared before the kill, not recorded after it. The
        // registry carries the declaration across processes, and this gate
        // covers only races within this process.
        let gate = self.lifecycle.gate(model_id);
        let handing_off = gate.lock();
        let claim = handing_off.flock(&self.cfg.store_dir)?;
        let (session_id, harness, provider, harness_model, state, execution_kind) = self
            .registry
            .with(|registry| {
                Ok(registry.get(model_id).map(|r| {
                    (
                        r.session_id.clone(),
                        r.harness,
                        r.provider,
                        r.harness_model.clone(),
                        r.state,
                        r.execution.kind,
                    )
                }))
            })?
            .ok_or_else(|| {
                anyhow::anyhow!("resident {model_id} has no session id yet; nothing to hand over")
            })?;
        if execution_kind == proto::payload::ExecutionKind::Native {
            anyhow::bail!(
                "native resident {model_id} cannot be handed off as an independent process"
            );
        }
        if state == ResidentState::Reconfiguring {
            anyhow::bail!("resident {model_id} is reconfiguring; refusing handoff");
        }
        let session_id = session_id.ok_or_else(|| {
            anyhow::anyhow!("resident {model_id} has no session id yet; nothing to hand over")
        })?;
        let open_it = resume_command(harness, provider, harness_model.as_deref(), &session_id);
        match self.stop_resident_locked(
            &claim,
            StopMode::Stop,
            Some(lifecycle::Event::HandoffDeclared),
        )? {
            // No trace write here. `handoff` always runs in a one-shot CLI
            // process. Its `TraceStore` opens a new process-local sequence
            // cache that a long-running daemon appending to the same channel
            // cannot learn about, and it runs no dial loop to deliver a marker
            // live even if the sequence were safe. Most other trace writes
            // happen in the daemon, which is what makes this case easy to get
            // wrong. Instead, the confirmed kill inside `stop_resident_locked`
            // recorded this handoff's pending mark under the registry lock,
            // and the daemon writes it, even if this process dies on the next
            // line.
            "stopped" | "not-found" => Ok(open_it),
            result => {
                anyhow::bail!(
                    "resident {model_id} could not be confirmed stopped (stop result: \
                     {result}); refusing to hand over a session that may still have a live \
                     writer — retry the handoff, or check the resident directly, before \
                     opening `{open_it}`"
                )
            }
        }
    }

    /// The operator's own pick-up from the command line. It is a thin wrapper
    /// over `resume_resident`, so the CLI and the phone use the same decision
    /// rather than each keeping a copy of the rule.
    pub fn resume(&self, model_id: &str) -> anyhow::Result<()> {
        match self.resume_resident(model_id, None)? {
            "resumed" => Ok(()),
            "resource-safety-unavailable" => {
                anyhow::bail!(crate::resident_slice::UNAVAILABLE_REASON)
            }
            "disk-emergency" => anyhow::bail!(crate::resident_slice::DISK_EMERGENCY_REASON),
            "disk-safety-unavailable" => {
                anyhow::bail!(crate::resident_slice::DISK_UNAVAILABLE_REASON)
            }
            "sandbox-unavailable" => anyhow::bail!(launch_refusal::SANDBOX),
            "not-found" => anyhow::bail!("no resident {model_id}"),
            "no-session" => anyhow::bail!("resident {model_id} has no session to resume"),
            "in-use" => anyhow::bail!(
                "resident {model_id}'s session still has a live harness — close that terminal \
                 first; two processes on one session corrupt the transcript"
            ),
            // The operator-facing sentence is the outermost error, with the
            // reason beneath it for a reader of the whole chain.
            "unreachable" => Err(anyhow::anyhow!(
                "resident {model_id} could not be confirmed stopped, so resuming it now could \
                 start a second writer onto its transcript"
            )
            .context(PICK_UP_STOP_FIRST)),
            other => anyhow::bail!("resident {model_id} was not resumed: {other}"),
        }
    }
}

/// The command that opens a session at a keyboard, per harness.
///
/// `tunel-cp handoff` prints this command and its refusal names it, and the
/// operator types it. Both must come from this function, or the failure path
/// would send the operator to a harness that does not recognise the id.
///
/// **`codex resume <id>` is an assumption, not a measured fact.** The id is
/// established: `thread.id` and `thread.sessionId` are the same string on a
/// persisted thread, so the registry stores what `codex resume` takes as its
/// first positional argument. No test has yet shown that `codex resume`
/// accepts it, and this command is where a failure would first appear.
///
/// The match has no catch-all arm, so a third harness must add an arm here.
///
/// A resident on another provider includes the provider and its model in the
/// command, or the keyboard session would reopen the thread on the harness's
/// own backend and default model.
pub(crate) fn resume_command(
    harness: Harness,
    provider: Option<proto::harness::Provider>,
    harness_model: Option<&str>,
    session_id: &str,
) -> String {
    let mut line = match harness {
        Harness::ClaudeCode => format!("claude --resume {session_id}"),
        Harness::Codex => format!("codex resume {session_id}"),
    };
    if let Some(provider) = provider {
        line.push_str(&format!(" -c model_provider={}", provider.as_str()));
        if let Some(model) = harness_model {
            line.push_str(&format!(" -m {}", shell_word(model)));
        }
    }
    line
}

/// Quotes one argument for a shell: unchanged when it needs no quoting, in
/// single quotes otherwise. The operator types the line, so a model name with
/// a space or a quote must still reach the harness as one argument.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@+=".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}
