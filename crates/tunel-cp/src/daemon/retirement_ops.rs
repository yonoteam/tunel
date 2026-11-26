use std::collections::BTreeSet;
use std::path::Path;

use proto::harness::Harness;

use super::lifecycle_claims::LifecycleClaim;
use super::messaging::{AdmissionGuard, MessageProjectionGuard};
use super::natives::NativeProjectionGuard;
use super::{coordinator, session_in_use, Cp, HolderRule};
use crate::lifecycle;

impl Cp {
    /// Admits the members of one signed bulk request that are native, in a
    /// terminal state and currently have no children, then persists each
    /// durable phase for all of them as one snapshot. The resulting records
    /// are the same records the per-resident phase runner resumes after an
    /// interruption at any phase boundary.
    pub(crate) fn prepare_native_retirement_batch(
        &self,
        model_ids: &[String],
    ) -> anyhow::Result<BTreeSet<String>> {
        let Ok(daemon) = self.daemon() else {
            return Ok(BTreeSet::new());
        };
        let (natives, retirements) = (daemon.natives(), daemon.retirement());
        let ids = model_ids.iter().cloned().collect::<BTreeSet<_>>();
        let gates = self
            .lifecycle
            .gates(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        let stopping = gates.lock_all();
        let claims = stopping
            .iter()
            .map(|local| local.flock(&self.cfg.store_dir))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let admission = daemon.messaging().admit();
        let native_projection = natives.project();
        let rows = self
            .registry
            .with(|registry| Ok(registry.list().into_iter().cloned().collect::<Vec<_>>()))?;
        let mut prepared = Vec::new();
        for model_id in ids {
            let Some(record) = rows.iter().find(|row| row.model_id == model_id) else {
                continue;
            };
            if record.execution.kind != proto::payload::ExecutionKind::Native
                || !matches!(
                    record.execution.native_state,
                    Some(proto::payload::NativeState::Completed)
                        | Some(proto::payload::NativeState::Cancelled)
                        | Some(proto::payload::NativeState::Failed)
                        | Some(proto::payload::NativeState::Detached)
                )
                || rows
                    .iter()
                    .any(|row| row.parent_id.as_deref() == Some(model_id.as_str()))
            {
                continue;
            }
            if retirements
                .lock()
                .expect("retirement store")
                .get(&model_id)?
                .is_some()
            {
                continue;
            }
            let Some(binding) = record.execution.native_binding.as_ref() else {
                continue;
            };
            let key = crate::native::NativeKey {
                execution_owner_id: record.execution.execution_owner_id.clone(),
                harness_session_id: binding.harness_session_id.clone(),
                native_agent_id: binding.native_agent_id.clone(),
            };
            let (outcome, stored) = natives.lock().expect("native store").lookup(&key);
            let Some(stored) = stored else { continue };
            if outcome != crate::native::NativeStoreOutcome::Allowed
                || stored.model_id != model_id
                || stored.generation != record.execution.native_generation
                || Some(stored.state) != record.execution.native_state
                || Some(stored.scope) != record.execution.scope
                || Some(stored.capabilities) != record.execution.native_capabilities
            {
                continue;
            }
            prepared.push((model_id, key, stored.generation));
        }
        let prepared_ids = prepared
            .iter()
            .map(|(model_id, _, _)| model_id.clone())
            .collect::<Vec<_>>();
        daemon
            .messaging()
            .lock_journal()
            .expect("message journal")
            .ensure_retirement_capacity_many(&prepared_ids, proto::frame::now_ms())?;
        daemon
            .messaging()
            .lock_exchange()
            .expect("exchange registry")
            .ensure_forget_capacity_many(&prepared_ids)?;
        retirements
            .lock()
            .expect("retirement store")
            .begin_retirements(&prepared_ids, proto::frame::now_ms())?;
        let bindings = prepared
            .iter()
            .map(|(_, key, generation)| (key.clone(), *generation))
            .collect::<Vec<_>>();
        natives.lock().expect("native store").retire_many(
            &native_projection,
            &bindings,
            proto::frame::now_ms(),
        )?;
        self.complete_native_retirement_batch_locked(
            &claims,
            &admission,
            &native_projection,
            &prepared_ids,
        )?;
        Ok(prepared_ids.into_iter().collect())
    }

    /// Retires `model_ids`, the prepared subset of the residents whose
    /// lifecycle `claims` the caller holds, under the admission and native
    /// projection gates it also holds. Message projection is taken here,
    /// after the durable retirement work.
    fn complete_native_retirement_batch_locked(
        &self,
        claims: &[LifecycleClaim<'_>],
        admission: &AdmissionGuard<'_>,
        _native_projection: &NativeProjectionGuard<'_>,
        model_ids: &[String],
    ) -> anyhow::Result<()> {
        debug_assert!(model_ids
            .iter()
            .all(|id| claims.iter().any(|claim| claim.model_id() == id)));
        if model_ids.is_empty() {
            return Ok(());
        }
        for model_id in model_ids {
            self.drop_pending_approvals(model_id);
        }
        let daemon = self
            .daemon()
            .map_err(|not| not.saying("message journal unavailable"))?;
        let now = proto::frame::now_ms();
        daemon
            .messaging()
            .lock_journal()
            .expect("message journal")
            .retire_participants(admission, model_ids, now)?;
        daemon
            .messaging()
            .lock_exchange()
            .expect("exchange registry")
            .forget_participants(admission, model_ids)?;
        daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .advance_many(
                model_ids,
                crate::retirement::RetirementPhase::ControlRetired,
                now,
            )?;
        #[cfg(feature = "testing")]
        for model_id in model_ids {
            if self.test_hooks.take_coordinator_fault(
                coordinator::CoordinatorFault::AfterRetirementControlRetired,
            ) {
                anyhow::bail!("injected failure after durable control retirement for {model_id}");
            }
        }
        let projection = daemon.messaging().project();
        for model_id in model_ids {
            coordinator::project_retired_survivors_gated(self, &projection, model_id)?;
        }
        let evidence = {
            let journal = daemon.messaging().lock_journal().expect("message journal");
            model_ids
                .iter()
                .map(|model_id| {
                    journal
                        .trace_deletion_ready(model_id)?
                        .map(|proof| (model_id.clone(), proof))
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "surviving coordinator-message projections are not durable"
                            )
                        })
                })
                .collect::<anyhow::Result<Vec<_>>>()?
        };
        for model_id in model_ids {
            self.store.remove_channel(&format!("trace/{model_id}"))?;
        }
        #[cfg(feature = "testing")]
        for model_id in model_ids {
            if self
                .test_hooks
                .take_coordinator_fault(coordinator::CoordinatorFault::AfterRetirementTraceDeletion)
            {
                anyhow::bail!("injected failure after trace deletion for {model_id}");
            }
        }
        daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .advance_trace_deleted_many(&evidence, proto::frame::now_ms())?;
        self.registry
            .with(|registry| registry.remove_many(model_ids).map(|_| ()))?;
        daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .advance_many(
                model_ids,
                crate::retirement::RetirementPhase::RegistryRemoved,
                proto::frame::now_ms(),
            )?;
        for model_id in model_ids {
            self.trace.forget_context_usage(model_id);
            self.trace.forget_harness_model(model_id);
            self.trace.clear_settling(model_id);
        }
        daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .advance_many(
                model_ids,
                crate::retirement::RetirementPhase::Forgotten,
                proto::frame::now_ms(),
            )?;
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn native_store_save_count_for_test(&self) -> usize {
        self.daemon()
            .ok()
            .map(super::DaemonParts::natives)
            .map_or(0, |store| store.lock().expect("native store").save_count())
    }

    /// Completes every unfinished durable retirement before ordinary
    /// projection recovery reads the registry rows. Each record takes its
    /// locks in the same order as live message routing: the resident's
    /// lifecycle gate and flock, coordinator admission, native projection,
    /// then message projection.
    pub(crate) fn reconcile_retirements(&self) -> anyhow::Result<()> {
        let Ok(daemon) = self.daemon() else {
            return Ok(());
        };
        let pending = daemon
            .retirement()
            .lock()
            .expect("retirement store")
            .records()
            .into_iter()
            .filter(|record| record.phase != crate::retirement::RetirementPhase::Forgotten)
            .collect::<Vec<_>>();
        for record in pending {
            let gate = self.lifecycle.gate(&record.model_id);
            let stopping = gate.lock();
            let claim = stopping.flock(&self.cfg.store_dir)?;
            let admission = daemon.messaging().admit();
            let _native = daemon.natives().project();
            let projection = daemon.messaging().project();
            self.complete_retirement_locked(&claim, &admission, &projection)?;
        }
        Ok(())
    }

    /// Completes the retirement of a resident whose registry record is
    /// missing, for `stop_resident_locked`, the sole caller. The caller must
    /// hold this resident's lifecycle gate and cross-process flock, and both
    /// callers of `stop_resident_locked` (`stop_resident` and `handoff`) take
    /// them. This path adds coordinator admission, then message projection,
    /// without the native projection gate. That is why
    /// `complete_retirement_locked` takes no native projection guard and
    /// retires the binding through `NativesLocked::retire`, which needs no
    /// gate.
    pub(super) fn complete_retirement_after_missing_stop_record_with_stop_claims_held(
        &self,
        claim: &LifecycleClaim<'_>,
    ) -> anyhow::Result<()> {
        // The only caller reaches this point after finding a retirement
        // tombstone, and only the daemon holds the retirement store, so this
        // `daemon()` call succeeds.
        let messaging = self
            .daemon()
            .map_err(|not| not.saying("retirement store unavailable"))?
            .messaging();
        let admission = messaging.admit();
        let projection = messaging.project();
        self.complete_retirement_locked(claim, &admission, &projection)
    }

    /// Runs the idempotent durable retirement phases, for this module's
    /// operations only. Each caller holds the resident's lifecycle gate and
    /// flock. Recovery and forget then take coordinator admission, native
    /// projection and message projection, in that order. The Stop path for a
    /// missing record takes admission, then message projection, without
    /// native projection.
    fn complete_retirement_locked(
        &self,
        claim: &LifecycleClaim<'_>,
        admission: &AdmissionGuard<'_>,
        projection: &MessageProjectionGuard<'_>,
    ) -> anyhow::Result<()> {
        let model_id = claim.model_id();
        self.drop_pending_approvals(model_id);
        let daemon = self
            .daemon()
            .map_err(|not| not.saying("retirement store unavailable"))?;
        loop {
            let phase = daemon
                .retirement()
                .lock()
                .expect("retirement store")
                .get(model_id)?
                .ok_or_else(|| anyhow::anyhow!("resident {model_id} has no retirement tombstone"))?
                .phase;
            match phase {
                crate::retirement::RetirementPhase::Retiring => {
                    let native_binding =
                        self.registry
                            .with(|registry| match registry.get(model_id) {
                                Some(record)
                                    if record.execution.kind
                                        == proto::payload::ExecutionKind::Native =>
                                {
                                    let binding =
                                        record.execution.native_binding.as_ref().ok_or_else(
                                            || {
                                                anyhow::anyhow!(
                                                    "native binding missing during retirement"
                                                )
                                            },
                                        )?;
                                    Ok(Some((
                                        crate::native::NativeKey {
                                            execution_owner_id: record
                                                .execution
                                                .execution_owner_id
                                                .clone(),
                                            harness_session_id: binding.harness_session_id.clone(),
                                            native_agent_id: binding.native_agent_id.clone(),
                                        },
                                        record.execution.native_generation,
                                    )))
                                }
                                _ => Ok(None),
                            })?;
                    if let Some((key, generation)) = native_binding {
                        // No native projection gate is taken: the Stop path
                        // for a missing record reaches this point without it,
                        // and no registry projection follows this write.
                        daemon.natives().lock().expect("native store").retire(
                            &key,
                            generation,
                            proto::frame::now_ms(),
                        )?;
                    }
                    daemon
                        .messaging()
                        .lock_journal()
                        .expect("message journal")
                        .retire_participant(admission, model_id, proto::frame::now_ms())?;
                    daemon
                        .messaging()
                        .lock_exchange()
                        .expect("exchange registry")
                        .forget_participant(admission, model_id)?;
                    daemon
                        .retirement()
                        .lock()
                        .expect("retirement store")
                        .advance(
                            model_id,
                            crate::retirement::RetirementPhase::ControlRetired,
                            proto::frame::now_ms(),
                        )?;
                    #[cfg(feature = "testing")]
                    if self.test_hooks.take_coordinator_fault(
                        coordinator::CoordinatorFault::AfterRetirementControlRetired,
                    ) {
                        anyhow::bail!("injected failure after durable control retirement");
                    }
                }
                crate::retirement::RetirementPhase::ControlRetired => {
                    coordinator::project_retired_survivors_gated(self, projection, model_id)?;
                    let evidence = daemon
                        .messaging()
                        .lock_journal()
                        .expect("message journal")
                        .trace_deletion_ready(model_id)?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "surviving coordinator-message projections are not durable"
                            )
                        })?;
                    self.store.remove_channel(&format!("trace/{model_id}"))?;
                    #[cfg(feature = "testing")]
                    if self.test_hooks.take_coordinator_fault(
                        coordinator::CoordinatorFault::AfterRetirementTraceDeletion,
                    ) {
                        anyhow::bail!("injected failure after trace deletion");
                    }
                    daemon
                        .retirement()
                        .lock()
                        .expect("retirement store")
                        .advance_trace_deleted(model_id, &evidence, proto::frame::now_ms())?;
                }
                crate::retirement::RetirementPhase::TraceDeleted => {
                    self.registry.with(|registry| registry.remove(model_id))?;
                    daemon
                        .retirement()
                        .lock()
                        .expect("retirement store")
                        .advance(
                            model_id,
                            crate::retirement::RetirementPhase::RegistryRemoved,
                            proto::frame::now_ms(),
                        )?;
                }
                crate::retirement::RetirementPhase::RegistryRemoved => {
                    self.trace.forget_context_usage(model_id);
                    self.trace.forget_harness_model(model_id);
                    self.trace.clear_settling(model_id);
                    daemon
                        .retirement()
                        .lock()
                        .expect("retirement store")
                        .advance(
                            model_id,
                            crate::retirement::RetirementPhase::Forgotten,
                            proto::frame::now_ms(),
                        )?;
                }
                crate::retirement::RetirementPhase::Forgotten => return Ok(()),
            }
        }
    }

    /// Removes a stopped resident's trace and registry record, never its
    /// working directory. The recorded state decides whether a `HandedOff` or
    /// `Stopped` record needs a process check before removal, and the check
    /// runs only when the record carries a session id. Without one there is
    /// no transcript a terminal could hold, so removal proceeds without the
    /// check. A connected shim refuses removal whatever the record says. A
    /// live writer found by either check refuses the deletion, because it
    /// cannot be undone.
    pub(crate) fn forget_resident(&self, model_id: &str) -> anyhow::Result<&'static str> {
        let answer = self.forget_resident_record(model_id)?;
        // A forgotten resident is never launched again, and forget is
        // allowed only for a stopped one, so the launch directories its
        // launches left in the store are removed with it.
        if answer == "forgotten" {
            crate::sandbox_policy::remove_unit_launch_dirs_in(
                self.launcher.private_tmp_base(),
                &self.cfg.store_dir,
                &crate::launcher::unit_for(model_id),
                None,
            );
        }
        Ok(answer)
    }

    fn forget_resident_record(&self, model_id: &str) -> anyhow::Result<&'static str> {
        // Serialises forget's read-delete-write sequence with other lifecycle
        // operations on this resident.
        let gate = self.lifecycle.gate(model_id);
        let forgetting = gate.lock();
        let claim = forgetting.flock(&self.cfg.store_dir)?;

        let rec = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?;
        if rec.is_none() {
            if let Ok(daemon) = self.daemon() {
                let pending = daemon
                    .retirement()
                    .lock()
                    .expect("retirement store")
                    .get(model_id)?
                    .is_some();
                if pending {
                    let admission = daemon.messaging().admit();
                    let _native = daemon.natives().project();
                    let projection = daemon.messaging().project();
                    self.complete_retirement_locked(&claim, &admission, &projection)?;
                    return Ok("forgotten");
                }
            }
            return Ok("not-found");
        }
        let rec = rec.expect("record checked above");
        let native = rec.execution.kind == proto::payload::ExecutionKind::Native;
        // Once a durable tombstone exists, the removal is decided and later
        // checks cannot reverse it. The phase runner resumes here, before the
        // ordinary lifecycle checks below could refuse and leave a record
        // partially retired.
        let retirement_already_started = match self.daemon() {
            Ok(daemon)
                if daemon
                    .retirement()
                    .lock()
                    .expect("retirement store")
                    .get(model_id)?
                    .is_some() =>
            {
                Some(daemon)
            }
            _ => None,
        };
        if let Some(daemon) = retirement_already_started {
            let admission = daemon.messaging().admit();
            let _native = daemon.natives().project();
            let projection = daemon.messaging().project();
            self.complete_retirement_locked(&claim, &admission, &projection)?;
            return Ok("forgotten");
        }
        if native {
            if self.daemon().is_err() {
                // A one-shot CLI handle from `Cp::open` cannot safely open the
                // daemon's exclusive retirement journals.
                return Ok("native");
            }
            match rec.execution.native_state {
                Some(proto::payload::NativeState::Completed)
                | Some(proto::payload::NativeState::Cancelled)
                | Some(proto::payload::NativeState::Failed)
                | Some(proto::payload::NativeState::Detached) => {}
                Some(proto::payload::NativeState::Discovered) => return Ok("discovered"),
                Some(proto::payload::NativeState::Running) => return Ok("running"),
                Some(proto::payload::NativeState::Cancelling) => return Ok("cancelling"),
                Some(proto::payload::NativeState::Unknown) | None => return Ok("unknown"),
            }
        }
        // The recorded state decides whether a process check is needed. It is
        // never a substitute for the check, so a `NeedsFreeSession` verdict
        // cannot return before the check runs.
        if !native {
            match lifecycle::verdict(rec.state, lifecycle::Action::Remove) {
                lifecycle::Verdict::Refused(word) => return Ok(word),
                lifecycle::Verdict::Allowed => {}
                lifecycle::Verdict::NeedsFreeSession => {
                    // A transcript with a live harness attached is one the
                    // operator is working in, and this deletion cannot be undone.
                    // Unlike `resume_resident`, a missing session id is not a
                    // reason to refuse here. Resume needs one to pass to
                    // `claude --resume`, but forget only asks whether a terminal
                    // could hold the transcript, and with no session id recorded
                    // there is no transcript to hold, so removal proceeds without
                    // a check.
                    //
                    // The check is deliberately wider than the pick-up's scan, so
                    // its errors are refusals rather than deletions. A Codex
                    // keyboard session normally reaches `codex resume` through
                    // the picker or with `--last`, so it names no thread in argv,
                    // and the narrow rule cannot detect it. The wide rule also
                    // counts an untargeted `codex resume` running in the
                    // resident's own directory as a holder. That can be wrong
                    // (the picker may be open on nothing, or on another thread).
                    // A wrong refusal costs the operator a retry after closing a
                    // terminal they can see, while a wrong "free" deletes a trace
                    // that cannot be restored. The wide rule narrows the window
                    // for an irreversible deletion, and does not close it.
                    //
                    // **There are two scans, and their order determines the
                    // answer.** The narrow rule runs first, and a match means a
                    // terminal named *this* transcript. The answer is `in-use`,
                    // the same definite word a pick-up returns, with the same
                    // sentence on the phone. Only a resident whose narrow scan
                    // found no holder and whose wide scan found one gets
                    // `maybe-in-use`, the hedged word that the wide rule
                    // justifies: an untargeted resume in this directory may be
                    // holding this transcript, another one, or none. Neither scan
                    // reports a holder that does not exist. The second reports a
                    // weaker fact than the first, under a weaker word.
                    //
                    // **The wide scan runs for Codex only, and that condition is
                    // required.** The untargeted-resume clause applies only to
                    // Codex, so for a Claude resident the two rules are the same
                    // rule. A wide match after a narrow miss could then only be a
                    // process that started between the two scans, and the hedged
                    // word would show a sentence about a Codex session on a
                    // Claude one. Skipping the second scan is the whole of the
                    // condition, and it also saves every Claude forget a second
                    // walk of `/proc`.
                    if let Some(session_id) = rec.session_id.as_deref() {
                        let harness_bin = Path::new(self.harness_bin(rec.harness));
                        if session_in_use(session_id, harness_bin, HolderRule::IdNamed) {
                            return Ok("in-use");
                        }
                        if rec.harness == Harness::Codex
                            && session_in_use(
                                session_id,
                                harness_bin,
                                HolderRule::IdNamedOrUntargetedResume {
                                    harness: rec.harness,
                                    dir: &rec.dir,
                                },
                            )
                        {
                            return Ok("maybe-in-use");
                        }
                    }
                }
            }
        }
        // The shim table is read after the registry is released
        // (`lock_order.rs` gives the connection table's place in the order). A
        // connected shim is a live writer whatever the record says.
        if !native && self.shims.is_connected(model_id) {
            tracing::warn!(
                model_id,
                state = ?rec.state,
                "a forget was refused for a resident whose shim is still connected; its record is stale"
            );
            // This refusal has its own word, not the `running` word that the
            // lifecycle table returns for a record in that state. Only a
            // `NeedsFreeSession` verdict reaches this line, so the record says
            // `stopped` or `handed-off`. Answering `running` would show a
            // refusal that contradicts the label beside it and send the
            // operator to a Stop they have already used. The actual state is a
            // process still attached to a session the record marks as ended,
            // and the only remedy is to wait for it to detach.
            return Ok("attached");
        }

        #[cfg(feature = "testing")]
        self.test_hooks.pause_before_retirement_admission(model_id);

        let admitted = self
            .daemon()
            .ok()
            .map(|daemon| (daemon, daemon.messaging().admit()));
        let _native = admitted
            .as_ref()
            .map(|(daemon, _)| daemon.natives().project());
        if native {
            let current = self
                .registry
                .with(|registry| Ok(registry.get(model_id).cloned()))?;
            let Some(current) = current else {
                return Ok("not-found");
            };
            if current.execution.native_generation != rec.execution.native_generation {
                return Ok("stale");
            }
            let Some(binding) = current.execution.native_binding.as_ref() else {
                return Ok("unknown");
            };
            let key = crate::native::NativeKey {
                execution_owner_id: current.execution.execution_owner_id.clone(),
                harness_session_id: binding.harness_session_id.clone(),
                native_agent_id: binding.native_agent_id.clone(),
            };
            let (admission, stored) = self
                .daemon()
                .map_err(|not| not.saying("native store unavailable during retirement"))?
                .natives()
                .lock()
                .expect("native store")
                .lookup(&key);
            let Some(stored) = stored else {
                return Ok("unknown");
            };
            if admission != crate::native::NativeStoreOutcome::Allowed
                || stored.model_id != model_id
                || stored.generation != current.execution.native_generation
                || current.execution.native_state != Some(stored.state)
                || current.execution.scope != Some(stored.scope)
                || current.execution.native_capabilities != Some(stored.capabilities)
            {
                return Ok("unknown");
            }
            match stored.state {
                proto::payload::NativeState::Completed
                | proto::payload::NativeState::Cancelled
                | proto::payload::NativeState::Failed
                | proto::payload::NativeState::Detached => {}
                proto::payload::NativeState::Discovered => return Ok("discovered"),
                proto::payload::NativeState::Running => return Ok("running"),
                proto::payload::NativeState::Cancelling => return Ok("cancelling"),
                proto::payload::NativeState::Unknown => return Ok("unknown"),
            }
        }
        let has_children = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .any(|record| record.parent_id.as_deref() == Some(model_id)))
        })?;
        if has_children {
            return Ok("has-children");
        }

        // Both branches drop the resident's pending approval requests before
        // deleting its trace channel, not after. A request left in the pending
        // set would eventually expire, and the expiry's trace record would
        // recreate the channel file the removal deletes. No new request can
        // arrive, because a connected shim refused this removal above.
        if let Some((daemon, admission)) = &admitted {
            // Writing the durable tombstone is the point of no return. Every
            // liveness, session-holder and connected-shim check runs before it.
            daemon
                .messaging()
                .lock_journal()
                .expect("message journal")
                .ensure_retirement_capacity(model_id, proto::frame::now_ms())?;
            #[cfg(feature = "testing")]
            self.test_hooks.wait_after_retirement_capacity_preflight();
            daemon
                .messaging()
                .lock_exchange()
                .expect("exchange registry")
                .ensure_forget_capacity(model_id)?;
            daemon
                .retirement()
                .lock()
                .expect("retirement store")
                .begin_retirement(model_id, proto::frame::now_ms())?;
            let projection = daemon.messaging().project();
            self.complete_retirement_locked(&claim, admission, &projection)?;
        } else {
            // A one-shot handle from `Cp::open` deliberately holds none of the
            // daemon's coordinator stores. Production forget frames take the
            // daemon branch above.
            self.drop_pending_approvals(model_id);
            self.store.remove_channel(&format!("trace/{model_id}"))?;
            self.registry.with(|registry| registry.remove(model_id))?;
            self.trace.forget_context_usage(model_id);
            self.trace.forget_harness_model(model_id);
            self.trace.clear_settling(model_id);
        }
        // The next activity-map fold clears any observation for the removed
        // record.
        Ok("forgotten")
    }
}
