use std::collections::BTreeSet;
use std::path::Path;

use proto::harness::Harness;

use super::{coordinator, session_in_use, Cp, HolderRule};
use crate::lifecycle;

impl Cp {
    /// Admits the currently leaf-most terminal native members of one signed
    /// bulk request, then persists each durable phase as one snapshot. The
    /// resulting records are the same records the ordinary per-resident phase
    /// machine can resume after any interrupted boundary.
    pub(crate) fn prepare_native_retirement_batch(
        &self,
        model_ids: &[String],
    ) -> anyhow::Result<BTreeSet<String>> {
        let (Some(native_store), Some(retirement_store)) =
            (&self.native_store, &self.retirement_store)
        else {
            return Ok(BTreeSet::new());
        };
        let ids = model_ids.iter().cloned().collect::<BTreeSet<_>>();
        let gates = ids.iter().map(|id| self.stop_gate(id)).collect::<Vec<_>>();
        let _stopping = gates
            .iter()
            .map(|gate| gate.lock().expect("resident stop gate"))
            .collect::<Vec<_>>();
        let _lifecycle = ids
            .iter()
            .map(|id| self.resident_lifecycle_lock(id))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let _admission = self
            .coordinator_admission_gate
            .lock()
            .expect("coordinator admission gate");
        let _native = self
            .native_projection_gate
            .lock()
            .expect("native projection gate");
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
            if retirement_store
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
            let (outcome, stored) = native_store.lock().expect("native store").lookup(&key);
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
        self.message_journal
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("message journal unavailable"))?
            .lock()
            .expect("message journal")
            .ensure_retirement_capacity_many(&prepared_ids, proto::frame::now_ms())?;
        self.exchange_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("exchange registry unavailable"))?
            .lock()
            .expect("exchange registry")
            .ensure_forget_capacity_many(&prepared_ids)?;
        retirement_store
            .lock()
            .expect("retirement store")
            .begin_retirements(&prepared_ids, proto::frame::now_ms())?;
        let bindings = prepared
            .iter()
            .map(|(_, key, generation)| (key.clone(), *generation))
            .collect::<Vec<_>>();
        native_store
            .lock()
            .expect("native store")
            .retire_many(&bindings, proto::frame::now_ms())?;
        self.complete_native_retirement_batch_locked(&prepared_ids)?;
        Ok(prepared_ids.into_iter().collect())
    }

    fn complete_native_retirement_batch_locked(&self, model_ids: &[String]) -> anyhow::Result<()> {
        if model_ids.is_empty() {
            return Ok(());
        }
        for model_id in model_ids {
            self.drop_pending_approvals(model_id);
        }
        let now = proto::frame::now_ms();
        self.message_journal
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("message journal unavailable"))?
            .lock()
            .expect("message journal")
            .retire_participants(model_ids, now)?;
        self.exchange_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("exchange registry unavailable"))?
            .lock()
            .expect("exchange registry")
            .forget_participants(model_ids)?;
        self.retirement_store
            .as_ref()
            .expect("retirement store")
            .lock()
            .expect("retirement store")
            .advance_many(
                model_ids,
                crate::retirement::RetirementPhase::ControlRetired,
                now,
            )?;
        #[cfg(feature = "testing")]
        for model_id in model_ids {
            if self.take_coordinator_fault(
                coordinator::CoordinatorFault::AfterRetirementControlRetired,
            ) {
                anyhow::bail!("injected failure after durable control retirement for {model_id}");
            }
        }
        let _projection = self
            .message_projection_gate
            .lock()
            .expect("message projection gate");
        for model_id in model_ids {
            coordinator::project_retired_survivors_gated(self, model_id)?;
        }
        let evidence = {
            let journal = self
                .message_journal
                .as_ref()
                .expect("message journal")
                .lock()
                .expect("message journal");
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
                .take_coordinator_fault(coordinator::CoordinatorFault::AfterRetirementTraceDeletion)
            {
                anyhow::bail!("injected failure after trace deletion for {model_id}");
            }
        }
        self.retirement_store
            .as_ref()
            .expect("retirement store")
            .lock()
            .expect("retirement store")
            .advance_trace_deleted_many(&evidence, proto::frame::now_ms())?;
        self.registry
            .with(|registry| registry.remove_many(model_ids).map(|_| ()))?;
        self.retirement_store
            .as_ref()
            .expect("retirement store")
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
        self.retirement_store
            .as_ref()
            .expect("retirement store")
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
        self.native_store
            .as_ref()
            .map_or(0, |store| store.lock().expect("native store").save_count())
    }

    /// Continues every durable retirement before ordinary projection recovery
    /// can observe its registry rows. Each record is serialized in the same
    /// order as live message routing: resident stop, coordinator admission,
    /// native projection, then message projection gates.
    pub(crate) fn reconcile_retirements(&self) -> anyhow::Result<()> {
        let Some(retirements) = &self.retirement_store else {
            return Ok(());
        };
        let pending = retirements
            .lock()
            .expect("retirement store")
            .records()
            .into_iter()
            .filter(|record| record.phase != crate::retirement::RetirementPhase::Forgotten)
            .collect::<Vec<_>>();
        for record in pending {
            let gate = self.stop_gate(&record.model_id);
            let _stopping = gate.lock().expect("resident stop gate");
            let _lifecycle = self.resident_lifecycle_lock(&record.model_id)?;
            let _admission = self
                .coordinator_admission_gate
                .lock()
                .expect("coordinator admission gate");
            let _native = self
                .native_projection_gate
                .lock()
                .expect("native projection gate");
            let _projection = self
                .message_projection_gate
                .lock()
                .expect("message projection gate");
            self.complete_retirement_locked(&record.model_id)?;
        }
        Ok(())
    }

    /// Completes missing-record retirement cleanup for `stop_resident_locked`,
    /// the sole caller. The caller must hold this resident's stop gate and
    /// cross-process lifecycle claim; both callers of `stop_resident_locked`
    /// (`stop_resident` and `handoff`) establish those claims. This exception
    /// adds admission then message projection, with no native-projection gate.
    pub(super) fn complete_retirement_after_missing_stop_record_with_stop_claims_held(
        &self,
        model_id: &str,
    ) -> anyhow::Result<()> {
        let _admission = self
            .coordinator_admission_gate
            .lock()
            .expect("coordinator admission gate");
        let _projection = self
            .message_projection_gate
            .lock()
            .expect("message projection gate");
        self.complete_retirement_locked(model_id)
    }

    /// Runs the idempotent durable phases only for this module's operations,
    /// with the claims and gate choreography recorded in retirement-call-map.md:
    /// recovery takes stop, lifecycle, admission, native, then message; forget
    /// retains stop/lifecycle while acquiring admission, native, then message;
    /// missing-record Stop cleanup retains stop/lifecycle and adds admission then
    /// message, without native projection.
    fn complete_retirement_locked(&self, model_id: &str) -> anyhow::Result<()> {
        self.drop_pending_approvals(model_id);
        loop {
            let phase = self
                .retirement_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("retirement store unavailable"))?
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
                        self.native_store
                            .as_ref()
                            .ok_or_else(|| {
                                anyhow::anyhow!("native store unavailable during retirement")
                            })?
                            .lock()
                            .expect("native store")
                            .apply(
                                &key,
                                generation,
                                crate::native::NativeLifecycleEvent::Retire,
                                proto::frame::now_ms(),
                            )?;
                    }
                    self.message_journal
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("message journal unavailable"))?
                        .lock()
                        .expect("message journal")
                        .retire_participant(model_id, proto::frame::now_ms())?;
                    self.exchange_store
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("exchange registry unavailable"))?
                        .lock()
                        .expect("exchange registry")
                        .forget_participant(model_id)?;
                    self.retirement_store
                        .as_ref()
                        .expect("retirement store")
                        .lock()
                        .expect("retirement store")
                        .advance(
                            model_id,
                            crate::retirement::RetirementPhase::ControlRetired,
                            proto::frame::now_ms(),
                        )?;
                    #[cfg(feature = "testing")]
                    if self.take_coordinator_fault(
                        coordinator::CoordinatorFault::AfterRetirementControlRetired,
                    ) {
                        anyhow::bail!("injected failure after durable control retirement");
                    }
                }
                crate::retirement::RetirementPhase::ControlRetired => {
                    coordinator::project_retired_survivors_gated(self, model_id)?;
                    let evidence = self
                        .message_journal
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("message journal unavailable"))?
                        .lock()
                        .expect("message journal")
                        .trace_deletion_ready(model_id)?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "surviving coordinator-message projections are not durable"
                            )
                        })?;
                    self.store.remove_channel(&format!("trace/{model_id}"))?;
                    #[cfg(feature = "testing")]
                    if self.take_coordinator_fault(
                        coordinator::CoordinatorFault::AfterRetirementTraceDeletion,
                    ) {
                        anyhow::bail!("injected failure after trace deletion");
                    }
                    self.retirement_store
                        .as_ref()
                        .expect("retirement store")
                        .lock()
                        .expect("retirement store")
                        .advance_trace_deleted(model_id, &evidence, proto::frame::now_ms())?;
                }
                crate::retirement::RetirementPhase::TraceDeleted => {
                    self.registry.with(|registry| registry.remove(model_id))?;
                    self.retirement_store
                        .as_ref()
                        .expect("retirement store")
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
                    self.retirement_store
                        .as_ref()
                        .expect("retirement store")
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

    /// Removes a down resident's trace and registry record, never its working
    /// directory. Recorded state decides whether a `HandedOff` or `Stopped`
    /// record needs a process check before it can be removed — and only when
    /// it carries a session id: with none, there is no transcript for a
    /// terminal to hold, so removal proceeds unchecked. A connected shim
    /// refuses regardless of what the record says. Any live writer found by
    /// either check refuses the deletion, since it cannot be undone.
    pub(crate) fn forget_resident(&self, model_id: &str) -> anyhow::Result<&'static str> {
        let answer = self.forget_resident_record(model_id)?;
        // A forgotten resident is never launched again, and forget is
        // allowed only for one that is down, so whatever its launches left
        // in the store goes with it.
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
        // Serialize forget's read-delete-write sequence with lifecycle work.
        let gate = self.stop_gate(model_id);
        let _forgetting = gate.lock().expect("forget gate");
        let _lifecycle = self.resident_lifecycle_lock(model_id)?;

        let rec = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?;
        if rec.is_none() {
            if let Some(retirements) = &self.retirement_store {
                let pending = retirements
                    .lock()
                    .expect("retirement store")
                    .get(model_id)?
                    .is_some();
                if pending {
                    let _admission = self
                        .coordinator_admission_gate
                        .lock()
                        .expect("coordinator admission gate");
                    let _native = self
                        .native_projection_gate
                        .lock()
                        .expect("native projection gate");
                    let _projection = self
                        .message_projection_gate
                        .lock()
                        .expect("message projection gate");
                    self.complete_retirement_locked(model_id)?;
                    return Ok("forgotten");
                }
            }
            return Ok("not-found");
        }
        let rec = rec.expect("record checked above");
        let native = rec.execution.kind == proto::payload::ExecutionKind::Native;
        // Once a durable tombstone exists, later evidence cannot undo the
        // irreversible decision. Resume its phase machine before ordinary
        // lifecycle checks can strand a partially retired record.
        let retirement_already_started = if let Some(retirements) = &self.retirement_store {
            retirements
                .lock()
                .expect("retirement store")
                .get(model_id)?
                .is_some()
        } else {
            false
        };
        if retirement_already_started {
            let _admission = self
                .coordinator_admission_gate
                .lock()
                .expect("coordinator admission gate");
            let _native = self
                .native_projection_gate
                .lock()
                .expect("native projection gate");
            let _projection = self
                .message_projection_gate
                .lock()
                .expect("message projection gate");
            self.complete_retirement_locked(model_id)?;
            return Ok("forgotten");
        }
        if native {
            if self.retirement_store.is_none() {
                // `Cp::open` is a one-shot CLI handle and cannot safely open
                // the daemon's exclusive retirement journals.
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
        // Durable state says whether evidence is needed; it never stands in for
        // the evidence, so this cannot return before the check it was handed.
        if !native {
            match lifecycle::verdict(rec.state, lifecycle::Action::Remove) {
                lifecycle::Verdict::Refused(word) => return Ok(word),
                lifecycle::Verdict::Allowed => {}
                lifecycle::Verdict::NeedsFreeSession => {
                    // A transcript with a live harness on it is one the operator is
                    // working in, and this deletion cannot be undone. Unlike
                    // `resume_resident`, a missing session id is not itself a
                    // reason to refuse here: resume needs one to know what to pass
                    // `claude --resume`, but forget only asks whether a terminal
                    // could be holding one — with none recorded, there is no
                    // transcript for a terminal to hold, so there is nothing to
                    // check and removal proceeds.
                    //
                    // Wider than the pick-up's scan, and wrong in the cheap
                    // direction on purpose. A Codex keyboard holder normally
                    // reaches `codex resume` through its picker or with `--last`
                    // and so names no thread in argv, which the narrow rule cannot
                    // see at all; the wider rule also reads an untargeted `codex
                    // resume` running in the resident's own directory as a holder.
                    // That can be wrong — the picker may be open on nothing, or on
                    // another thread — and a wrong refusal here costs the operator
                    // a retry after closing a terminal they can see, where a wrong
                    // "free" costs a trace nothing can put back. It narrows the
                    // window on an irreversible deletion; it does not close it.
                    //
                    // **Two scans, and the order is what the answer means.** The
                    // narrow rule is asked first, and a match on it is a terminal
                    // that named *this* transcript: `in-use`, the same definite
                    // word a pick-up answers with, and the same exact sentence on
                    // the phone. Only a resident whose narrow scan came back free
                    // and whose wide scan did not gets `maybe-in-use`, which is
                    // the hedge the wider clause actually earns — an untargeted
                    // resume in this directory may be holding this transcript,
                    // another one, or nothing at all. Neither scan invents a
                    // holder; the second only reports a weaker fact than the
                    // first, under a weaker word.
                    //
                    // **The wide scan runs for Codex only, and that guard is
                    // load-bearing.** The untargeted-resume clause is additive and
                    // never active for Claude, so for a Claude resident the two
                    // rules are the same rule — a wide hit after a narrow miss
                    // could then only be a process that appeared between the two
                    // scans, and the hedged word would put a sentence about a
                    // Codex session on a Claude one. Not running the second scan
                    // is the whole of the guard, and it also spares every Claude
                    // forget a second walk of `/proc`.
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
        // Acquire shims after releasing the registry to preserve lock order. A
        // connected shim is a live writer whatever the record says.
        if !native && self.shims.is_connected(model_id) {
            tracing::warn!(
                model_id,
                state = ?rec.state,
                "a forget was refused for a resident whose shim is still connected; its record is stale"
            );
            // A word of its own, and not the one the lifecycle table answers
            // with for a record that says `running`. Only `NeedsFreeSession`
            // reaches this line, so the record here says `stopped` or
            // `handed-off` — and answering `running` puts a refusal on the
            // screen that contradicts the label beside it and sends the
            // operator to a Stop they have already used. What is actually here
            // is a process still attached to a session the record has written
            // off, and the only thing to do about it is wait.
            return Ok("attached");
        }

        #[cfg(feature = "testing")]
        self.pause_before_retirement_admission_for_test(model_id);

        let _admission = self.retirement_store.as_ref().map(|_| {
            self.coordinator_admission_gate
                .lock()
                .expect("coordinator admission gate")
        });
        let _native = self.retirement_store.as_ref().map(|_| {
            self.native_projection_gate
                .lock()
                .expect("native projection gate")
        });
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
                .native_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("native store unavailable during retirement"))?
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

        // Before the deletion, and not after it: a request left in the set
        // would be swept eventually, and the expiry's own record would recreate
        // the very channel file the removal is about to delete. Nothing can
        // arrive to replace it — a connected shim refused this removal above.
        if let Some(retirements) = &self.retirement_store {
            // This durable tombstone is the point of no return. Every liveness,
            // session-holder, and connected-shim check above precedes it.
            self.message_journal
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("message journal unavailable"))?
                .lock()
                .expect("message journal")
                .ensure_retirement_capacity(model_id, proto::frame::now_ms())?;
            #[cfg(feature = "testing")]
            self.wait_after_retirement_capacity_preflight_for_test();
            self.exchange_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("exchange registry unavailable"))?
                .lock()
                .expect("exchange registry")
                .ensure_forget_capacity(model_id)?;
            retirements
                .lock()
                .expect("retirement store")
                .begin_retirement(model_id, proto::frame::now_ms())?;
            let _projection = self
                .message_projection_gate
                .lock()
                .expect("message projection gate");
            self.complete_retirement_locked(model_id)?;
        } else {
            // `Cp::open` is the one-shot, non-daemon handle and deliberately
            // holds none of the daemon-owned coordinator stores. Production
            // forget frames run through the bound daemon above.
            self.drop_pending_approvals(model_id);
            self.store.remove_channel(&format!("trace/{model_id}"))?;
            self.registry.with(|registry| registry.remove(model_id))?;
            self.trace.forget_context_usage(model_id);
            self.trace.forget_harness_model(model_id);
            self.trace.clear_settling(model_id);
        }
        // The next activity fold clears any observation for the missing record.
        Ok("forgotten")
    }
}
