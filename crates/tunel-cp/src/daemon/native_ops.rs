//! Native command dispatch, cancellation, validation, and owner outcomes.
//!
//! Each transaction in this module stays whole in one function, and no other
//! path assembles it from parts. In particular, cancellation takes the owner's
//! lifecycle claims and the projection gate, writes the durable delivery
//! phases, performs the final socket authorization and the write, and
//! interprets the settlement, all in one path.

use super::lifecycle_claims::LifecycleClaim;
use super::{
    commands, lifecycle, CancelNativeHooks, Cp, Liveness, NativeDispatchRequest,
    OwnerHardStopIntentResolution, ResidentRecord, ResidentState, ShimWrite, StopMode,
};
use super::{
    natives::{NativeProjectionGuard, Natives},
    DaemonParts, NotInOneShot,
};
use proto::frame::now_ms;
use std::io::Write;
use std::os::unix::net::UnixStream;

/// The reason a chat ack carries when the message names a native generation
/// the session has since replaced. The app maps it to its own words, so its
/// text is pinned by a generated file the app's tests read.
pub(crate) const NATIVE_INPUT_STALE: &str = "native input generation is stale";

fn native_capability_allows(
    capabilities: proto::payload::NativeCapabilities,
    command: &crate::adapter::NativeCommand,
) -> bool {
    match command {
        crate::adapter::NativeCommand::Input { .. } => capabilities.direct_input,
        crate::adapter::NativeCommand::SelectModel { .. } => capabilities.model_selection,
        crate::adapter::NativeCommand::Compact { .. } => capabilities.compaction,
        crate::adapter::NativeCommand::Cancel { .. } => capabilities.cooperative_cancel,
    }
}

/// The state check that dispatch and cancellation share. Cancellation differs
/// from input controls in one deliberate way: a `Discovered` task can be
/// cancelled when the current measured harness contract grants that
/// capability.
fn native_dispatch_state_active(
    state: proto::payload::NativeState,
    command: &crate::adapter::NativeCommand,
) -> bool {
    match command {
        crate::adapter::NativeCommand::Cancel { .. } => {
            matches!(
                state,
                proto::payload::NativeState::Discovered
                    | proto::payload::NativeState::Running
                    | proto::payload::NativeState::Cancelling
            )
        }
        crate::adapter::NativeCommand::Input { .. }
        | crate::adapter::NativeCommand::SelectModel { .. }
        | crate::adapter::NativeCommand::Compact { .. } => {
            matches!(state, proto::payload::NativeState::Running)
        }
    }
}

fn validate_native_dispatch(
    record: &ResidentRecord,
    owner: &ResidentRecord,
    model_id: &str,
    command: &crate::adapter::NativeCommand,
    requested_generation: Option<u64>,
    admission: crate::native::NativeStoreOutcome,
    stored: Option<crate::native::NativeBindingRecord>,
) -> anyhow::Result<(crate::native::NativeKey, u64, String)> {
    use proto::payload::{ExecutionKind, NativeState, ResidentOrigin};

    if record.execution.kind != ExecutionKind::Native || record.origin != ResidentOrigin::Native {
        anyhow::bail!("resident is not native");
    }
    let binding = record
        .execution
        .native_binding
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
    let key = crate::native::NativeKey {
        execution_owner_id: record.execution.execution_owner_id.clone(),
        harness_session_id: binding.harness_session_id.clone(),
        native_agent_id: binding.native_agent_id.clone(),
    };
    let owner_id = key.execution_owner_id.clone();
    if key.stable_id() != model_id
        || record.parent_id.as_deref() != Some(owner_id.as_str())
        || record.execution.authority_owner_id != owner_id
    {
        anyhow::bail!("native record ownership changed");
    }

    if owner.execution.kind != ExecutionKind::Independent
        || owner.execution.execution_owner_id != owner.model_id
        || owner.execution.authority_owner_id != owner.model_id
        || owner.session_id.as_deref() != Some(key.harness_session_id.as_str())
    {
        anyhow::bail!("native execution owner identity changed");
    }
    if !matches!(
        owner.state,
        ResidentState::Starting | ResidentState::Running
    ) {
        anyhow::bail!("native execution owner is not live");
    }

    let generation = record.execution.native_generation;
    if matches!(command, crate::adapter::NativeCommand::Input { .. })
        && requested_generation.is_none()
    {
        anyhow::bail!("native input requires its requested generation");
    }
    if requested_generation.is_some_and(|requested| requested != generation) {
        anyhow::bail!(NATIVE_INPUT_STALE);
    }
    let registry_state = record
        .execution
        .native_state
        .ok_or_else(|| anyhow::anyhow!("native lifecycle state is unavailable"))?;
    let registry_capabilities = record
        .execution
        .native_capabilities
        .ok_or_else(|| anyhow::anyhow!("native capabilities are unavailable"))?;
    if admission != crate::native::NativeStoreOutcome::Allowed {
        anyhow::bail!("native identity is stale or unavailable");
    }
    let stored = stored.ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
    let prepared_cancel = matches!(command, crate::adapter::NativeCommand::Cancel { .. })
        && stored.cancel_operation.as_ref().is_some_and(|operation| {
            operation.generation == generation
                && operation.phase == crate::native::NativeCancelPhase::Prepared
        });
    let registry_state_matches = stored.state == registry_state
        || (prepared_cancel
            && matches!(
                stored.state,
                NativeState::Discovered | NativeState::Running | NativeState::Cancelling
            )
            && matches!(
                registry_state,
                NativeState::Discovered | NativeState::Running | NativeState::Cancelling
            ));
    if stored.key != key
        || stored.model_id != model_id
        || stored.generation != generation
        || record.execution.scope != Some(stored.scope)
        || !registry_state_matches
        || stored.capabilities != registry_capabilities
    {
        anyhow::bail!("native durable projections disagree");
    }
    if !native_dispatch_state_active(registry_state, command)
        || !native_dispatch_state_active(stored.state, command)
    {
        anyhow::bail!("native task is not in an active dispatch state");
    }
    if matches!(command, crate::adapter::NativeCommand::Cancel { .. })
        && (stored.state == NativeState::Cancelling || registry_state == NativeState::Cancelling)
        && !prepared_cancel
    {
        anyhow::bail!("native cancellation delivery is not safely prepared");
    }
    if !native_capability_allows(registry_capabilities, command) {
        anyhow::bail!("unsupported: native command capability is not measured");
    }
    Ok((key, generation, owner_id))
}

fn snapshot_native_dispatch_records(
    registry: &crate::registry::Registry,
    model_id: &str,
) -> anyhow::Result<(ResidentRecord, ResidentRecord)> {
    let record = registry
        .get(model_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("native resident is not registered"))?;
    let owner_id = record.execution.execution_owner_id.clone();
    let owner = registry
        .get(&owner_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("native execution owner is no longer registered"))?;
    Ok((record, owner))
}

impl Cp {
    /// Applies to the native store, which only the daemon opens, every owner
    /// outcome recorded in the shared registry and not yet applied there. A
    /// recorded outcome is removed only in the same registry write that
    /// projects the native store's resulting state, so a crash on either side
    /// of that write leaves a state that is safe to apply again.
    pub(super) fn reconcile_native_owner_lifecycle_debts(&self) -> anyhow::Result<()> {
        if self.daemon().is_err() {
            return Ok(());
        }
        let owners = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter_map(|record| {
                    record
                        .execution
                        .owner_native_lifecycle_debt
                        .as_ref()
                        .map(|debt| debt.owner_id.clone())
                })
                .collect::<std::collections::BTreeSet<_>>())
        })?;
        for owner_id in owners {
            let gate = self.lifecycle.gate(&owner_id);
            let local = gate.lock();
            let claim = local.flock(&self.cfg.store_dir)?;
            self.drain_native_owner_lifecycle_debts_locked(&claim)?;
        }
        Ok(())
    }

    /// Resolves one persisted hard Stop intent while the caller holds the
    /// resident's local lifecycle gate and then its cross-process lifecycle
    /// flock. Registry reads and writes are deliberately short, and the fresh
    /// liveness probe runs between them, outside the registry, native and
    /// shim locks. Any result other than `NoIntent` tells the caller not to
    /// apply the event it observed earlier, including when an `Alive` probe
    /// or a stale intent only clears the intent. A disk-emergency intent of
    /// the current generation stays recorded through an `Alive` probe until
    /// the unit is confirmed gone, even if disk admission has recovered.
    pub(super) fn reconcile_owner_hard_stop_intent_locked(
        &self,
        claim: &LifecycleClaim<'_>,
    ) -> anyhow::Result<OwnerHardStopIntentResolution> {
        let owner_id = claim.model_id();
        let current = self.registry.with(|registry| {
            Ok(registry.get(owner_id).and_then(|record| {
                record
                    .execution
                    .owner_hard_stop_intent
                    .as_ref()
                    .map(|intent| (record.clone(), intent.clone()))
            }))
        })?;
        let Some((current, intent)) = current else {
            return Ok(OwnerHardStopIntentResolution::NoIntent);
        };

        if current.state != intent.state || current.state_since != intent.state_since {
            // The record has moved to a later lifecycle generation, so this
            // intent is stale. Only that exact intent is removed, and the
            // caller's older observation is not applied to the newer row.
            self.registry.with(|registry| {
                registry
                    .clear_owner_hard_stop_intent(owner_id, &intent)
                    .map(|_| ())
            })?;
            return Ok(OwnerHardStopIntentResolution::Handled);
        }

        match self.launcher.liveness(&current.unit) {
            Liveness::Unknown(_) => {
                // An unknown liveness neither confirms the operator's stop, so
                // the intent stays, nor allows writing an ordinary failed or
                // lost state.
                Ok(OwnerHardStopIntentResolution::Handled)
            }
            Liveness::Alive => {
                if current.reason.as_deref() == Some(lifecycle::REASON_DISK_EMERGENCY) {
                    return Ok(OwnerHardStopIntentResolution::Handled);
                }
                self.registry.with(|registry| {
                    registry
                        .clear_owner_hard_stop_intent(owner_id, &intent)
                        .map(|_| ())
                })?;
                Ok(OwnerHardStopIntentResolution::Handled)
            }
            Liveness::Gone => {
                let event = if current.reason.as_deref() == Some(lifecycle::REASON_DISK_EMERGENCY) {
                    lifecycle::Event::DiskEmergencyStopConfirmed
                } else {
                    lifecycle::Event::KillConfirmed
                };
                self.registry.with(|registry| {
                    registry
                        .apply_with_native_owner_outcome_for_intent(
                            owner_id,
                            &event,
                            crate::native::NativeOwnerLifecycleOutcome::OperatorHardStop,
                            Some(&intent),
                        )
                        .map(|_| ())
                })?;
                // The singleton daemon owns the pending approval map, and a
                // one-shot Stop holds only its own in-memory copy. So the
                // pending questions are dropped here, after the owner's
                // outcome is committed and outside the registry transaction,
                // while the caller still holds the lifecycle claims.
                self.drop_pending_approvals(owner_id);
                if self.daemon().is_ok() {
                    if let Err(error) = self.drain_native_owner_lifecycle_debts_locked(claim) {
                        tracing::warn!(owner_id, error = %error, "a confirmed owner hard Stop remains owed to native children");
                    }
                }
                Ok(OwnerHardStopIntentResolution::GoneCommitted)
            }
        }
    }

    /// Resolves every persisted hard Stop intent, each under the same
    /// lifecycle claims that Stop and the passive lifecycle writers take.
    pub(super) fn reconcile_owner_hard_stop_intents(&self) -> anyhow::Result<()> {
        let owners = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|record| record.execution.owner_hard_stop_intent.is_some())
                .map(|record| record.model_id.clone())
                .collect::<Vec<_>>())
        })?;
        for owner_id in owners {
            let gate = self.lifecycle.gate(&owner_id);
            let local = gate.lock();
            let claim = local.flock(&self.cfg.store_dir)?;
            self.reconcile_owner_hard_stop_intent_locked(&claim)?;
        }
        Ok(())
    }

    /// The caller holds the owner's local lifecycle gate and cross-process
    /// flock. The native projection gate is taken after those claims, and
    /// registry transactions are short and never span launcher or socket
    /// I/O.
    fn drain_native_owner_lifecycle_debts_locked(
        &self,
        claim: &LifecycleClaim<'_>,
    ) -> anyhow::Result<usize> {
        let owner_id = claim.model_id();
        let Some(natives) = self.daemon().ok().map(DaemonParts::natives) else {
            return Ok(0);
        };
        let debts = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter_map(|record| {
                    let debt = record
                        .execution
                        .owner_native_lifecycle_debt
                        .as_ref()?
                        .clone();
                    (debt.owner_id == owner_id).then_some((record.model_id.clone(), debt))
                })
                .collect::<Vec<_>>())
        })?;
        if debts.is_empty() {
            return Ok(0);
        }

        let projection = natives.project();
        let mut settled = 0;
        for (child_id, debt) in debts {
            let current = self
                .registry
                .with(|registry| Ok(registry.get(&child_id).cloned()))?;
            let Some(current) = current else {
                continue;
            };
            if current.execution.owner_native_lifecycle_debt.as_ref() != Some(&debt) {
                continue;
            }
            if current.execution.kind != proto::payload::ExecutionKind::Native
                || current.execution.execution_owner_id != owner_id
            {
                anyhow::bail!("native lifecycle debt has changed ancestry");
            }
            if current.execution.native_generation != debt.native_generation {
                if self.registry.with(|registry| {
                    registry.finish_native_owner_lifecycle_debt(&child_id, &debt, None)
                })? {
                    settled += 1;
                }
                continue;
            }
            let Some(binding) = current.execution.native_binding.as_ref() else {
                anyhow::bail!("native lifecycle debt has no binding");
            };
            let key = crate::native::NativeKey {
                execution_owner_id: owner_id.to_owned(),
                harness_session_id: binding.harness_session_id.clone(),
                native_agent_id: binding.native_agent_id.clone(),
            };

            let projection_state = {
                let store = natives
                    .lock()
                    .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?;
                let (admission, stored) = store.lookup(&key);
                if admission == crate::native::NativeStoreOutcome::Tombstoned {
                    None
                } else {
                    let Some(stored) = stored else {
                        anyhow::bail!("native lifecycle debt has no durable binding");
                    };
                    if admission != crate::native::NativeStoreOutcome::Allowed
                        || stored.model_id != child_id
                        || stored.generation != debt.native_generation
                        || current.execution.scope != Some(stored.scope)
                        || current.execution.native_capabilities != Some(stored.capabilities)
                    {
                        anyhow::bail!("native lifecycle debt disagrees with NativeStore");
                    }
                    store.apply(
                        &projection,
                        &key,
                        debt.native_generation,
                        debt.outcome.event(),
                        now_ms(),
                    )?;
                    let (after_admission, after) = store.lookup(&key);
                    if after_admission == crate::native::NativeStoreOutcome::Tombstoned {
                        None
                    } else if after_admission == crate::native::NativeStoreOutcome::Allowed {
                        let after = after.ok_or_else(|| {
                            anyhow::anyhow!("native binding disappeared after owner projection")
                        })?;
                        if after.model_id != child_id
                            || after.generation != debt.native_generation
                            || after.key != key
                        {
                            anyhow::bail!("native binding changed during owner projection");
                        }
                        Some(after.state)
                    } else {
                        anyhow::bail!("native admission became unknown during owner projection");
                    }
                }
            };
            if self.registry.with(|registry| {
                registry.finish_native_owner_lifecycle_debt(&child_id, &debt, projection_state)
            })? {
                settled += 1;
            }
        }
        Ok(settled)
    }

    /// Appends every durable native cancellation settlement as the control ack
    /// correlated with its command, then clears only the receipt whose append
    /// succeeded. A crash between the append and the clear may cause the same
    /// ack to be appended again, but cannot lose it or authorize a dispatch to
    /// a newer generation.
    pub(super) fn reconcile_native_cancel_settlements(&self) -> anyhow::Result<()> {
        let Some(natives) = self.daemon().ok().map(DaemonParts::natives) else {
            return Ok(());
        };
        let projection = natives.project();
        self.reconcile_native_cancel_settlements_locked(&projection, natives)
    }

    fn reconcile_native_cancel_settlements_locked(
        &self,
        projection: &NativeProjectionGuard<'_>,
        natives: &Natives,
    ) -> anyhow::Result<()> {
        let records = natives
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .records();
        for record in records {
            let Some(receipt) = record.cancel_settlement else {
                continue;
            };
            self.publish(commands::frame_for_cancel_native_ack(
                &record.model_id,
                receipt.generation,
                &receipt.nonce,
                receipt.result.as_wire(),
            ))?;
            #[cfg(feature = "testing")]
            if self.test_hooks.take_cancel_settlement_failure() {
                anyhow::bail!("injected crash boundary after durable cancellation ack append");
            }
            natives
                .lock()
                .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
                .acknowledge_cancel_settlement(projection, &record.key, &receipt)?;
        }
        Ok(())
    }

    /// Publishes a direct cancellation outcome unless the durable lifecycle
    /// projection has already recorded a stronger settlement for the same
    /// command. In that case the settlement receipt is published and cleared
    /// under the same projection gate, so a terminal result that arrives
    /// quickly does not produce a second, ordinary ack.
    pub(super) fn ack_native_cancel_command(
        &self,
        model_id: &str,
        generation: u64,
        nonce: &str,
        result: &str,
    ) -> anyhow::Result<()> {
        let Some(natives) = self.daemon().ok().map(DaemonParts::natives) else {
            return self.publish(commands::frame_for_cancel_native_ack(
                model_id, generation, nonce, result,
            ));
        };
        let projection = natives.project();
        let has_receipt = natives
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .records()
            .iter()
            .any(|record| {
                record.model_id == model_id
                    && record.cancel_settlement.as_ref().is_some_and(|receipt| {
                        receipt.generation == generation && receipt.nonce == nonce
                    })
            });
        if has_receipt {
            self.reconcile_native_cancel_settlements_locked(&projection, natives)
        } else {
            self.publish(commands::frame_for_cancel_native_ack(
                model_id, generation, nonce, result,
            ))
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn reconcile_native_owner_effects_for_test(&self) -> anyhow::Result<()> {
        self.reconcile_native_owner_lifecycle_debts()?;
        self.reconcile_native_cancel_settlements()
    }

    /// Persists the confirmed owner event together with its typed effect on
    /// each active child, bound to the child's generation. A one-shot
    /// `Cp::open` also records this outcome in the registry, but only the
    /// singleton daemon opens the native store and applies the outcome to
    /// it.
    pub(super) fn apply_confirmed_owner_outcome(
        &self,
        claim: &LifecycleClaim<'_>,
        event: &lifecycle::Event,
        outcome: crate::native::NativeOwnerLifecycleOutcome,
    ) -> anyhow::Result<Option<ResidentState>> {
        let owner_id = claim.model_id();
        if outcome != crate::native::NativeOwnerLifecycleOutcome::OperatorHardStop
            && self.reconcile_owner_hard_stop_intent_locked(claim)?
                != OwnerHardStopIntentResolution::NoIntent
        {
            // The fresh decision on the intent takes precedence over the
            // generic `Failed` or `HandedOff` event the caller computed
            // earlier. In particular, after an `Alive` or stale intent is
            // cleared, or an intent is kept on `Unknown`, this call must not
            // go on to apply the caller's event.
            return Ok(None);
        }
        let written = self
            .registry
            .with(|registry| registry.apply_with_native_owner_outcome(owner_id, event, outcome))?;
        if self.daemon().is_ok() {
            if let Err(error) = self.drain_native_owner_lifecycle_debts_locked(claim) {
                tracing::warn!(owner_id, error = %error, "a confirmed owner outcome remains owed to native children");
            }
        }
        Ok(written)
    }

    /// Restores a refused pick-up whose unit is confirmed gone. In one
    /// registry transaction the record returns to what `snapshot` held, with
    /// a stopped mark carrying `reason` and the owner's `Failed` outcome for
    /// its native children. A hard Stop intent takes precedence over it, as
    /// it does over
    /// [`apply_confirmed_owner_outcome`](Self::apply_confirmed_owner_outcome).
    pub(super) fn restore_refused_pick_up(
        &self,
        claim: &LifecycleClaim<'_>,
        snapshot: &crate::registry::ResidentRecord,
        reason: &str,
    ) -> anyhow::Result<()> {
        let owner_id = claim.model_id();
        if self.reconcile_owner_hard_stop_intent_locked(claim)?
            != OwnerHardStopIntentResolution::NoIntent
        {
            return Ok(());
        }
        self.registry.with(|registry| {
            registry.restore_refused_pick_up(
                owner_id,
                snapshot,
                reason,
                crate::native::NativeOwnerLifecycleOutcome::Failed,
            )
        })?;
        if self.daemon().is_ok() {
            if let Err(error) = self.drain_native_owner_lifecycle_debts_locked(claim) {
                tracing::warn!(owner_id, error = %error, "a confirmed owner outcome remains owed to native children");
            }
        }
        Ok(())
    }

    pub(super) fn confirmed_stop_native_outcome(
        mode: StopMode,
        declared: Option<&lifecycle::Event>,
    ) -> crate::native::NativeOwnerLifecycleOutcome {
        if matches!(declared, Some(lifecycle::Event::HandoffDeclared)) {
            crate::native::NativeOwnerLifecycleOutcome::HandedOff
        } else if mode == StopMode::Stop {
            crate::native::NativeOwnerLifecycleOutcome::OperatorHardStop
        } else {
            // An interrupt confirms that the old owner generation ended, and
            // starts a replacement session writer. It is not the owner's hard
            // Stop.
            crate::native::NativeOwnerLifecycleOutcome::Failed
        }
    }

    /// Checks native ancestry before the ordinary first-message promotion and
    /// again at dispatch. The independent owner's authenticated identity is
    /// the only peer identity. A child identity is never accepted as a shim
    /// id.
    pub(super) fn validate_native_ancestry(
        &self,
        owner_id: &str,
        envelope: &crate::native::NativeEventEnvelope,
    ) -> anyhow::Result<()> {
        use crate::native::{NativeKey, NativeStoreOutcome};
        use proto::payload::ExecutionKind;

        if envelope.harness_session_id.is_empty() || envelope.native_agent_id.is_empty() {
            anyhow::bail!("native event identity is incomplete");
        }
        let owner_matches = self.registry.with(|registry| {
            let owner = registry
                .get(owner_id)
                .ok_or_else(|| anyhow::anyhow!("native event owner is not registered"))?;
            if owner.execution.kind != ExecutionKind::Independent
                || owner.execution.execution_owner_id != owner_id
                || owner.execution.authority_owner_id != owner_id
            {
                anyhow::bail!("native events require an independent authenticated owner");
            }
            if owner.session_id.as_deref() != Some(envelope.harness_session_id.as_str()) {
                anyhow::bail!("native event session is outside the authenticated owner session");
            }
            Ok(())
        });
        owner_matches?;

        let key = NativeKey {
            execution_owner_id: owner_id.to_string(),
            harness_session_id: envelope.harness_session_id.clone(),
            native_agent_id: envelope.native_agent_id.clone(),
        };
        let record_only = matches!(
            &envelope.event,
            crate::native::NativeEventKind::Record { .. }
        );
        if let Some(retirements) = self
            .daemon()
            .ok()
            .map(DaemonParts::retirement)
            .filter(|_| !record_only)
        {
            if retirements
                .lock()
                .expect("retirement store")
                .get(&key.stable_id())?
                .is_some()
            {
                anyhow::bail!("native conversation is durably retired");
            }
        }
        let store = self
            .daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives();
        let (admission, record) = store
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .lookup(&key);
        match &envelope.event {
            // A record names a child but proves nothing about it. Routing
            // decides whether it is appended to the child's channel or to the
            // unidentified channel.
            crate::native::NativeEventKind::Record { .. } => Ok(()),
            crate::native::NativeEventKind::Child { .. } => match (admission, record) {
                (NativeStoreOutcome::Tombstoned, _) => anyhow::bail!("native key is tombstoned"),
                (NativeStoreOutcome::Unknown, _) => {
                    anyhow::bail!("native key admission is unknown")
                }
                (NativeStoreOutcome::Allowed, Some(record)) => {
                    let repair = self
                        .registry
                        .with(|registry| Ok(registry.get(&record.model_id).is_none()))?;
                    if repair {
                        return Ok(());
                    }
                    self.validate_native_registry_binding(&key, &record.model_id, record.generation)
                }
                (NativeStoreOutcome::Allowed, None) => {
                    let collision = self
                        .registry
                        .with(|registry| Ok(registry.get(&key.stable_id()).is_some()))?;
                    if collision {
                        anyhow::bail!("native registry binding has no durable native-store record");
                    }
                    Ok(())
                }
            },
        }
    }

    fn validate_native_registry_binding(
        &self,
        key: &crate::native::NativeKey,
        model_id: &str,
        generation: u64,
    ) -> anyhow::Result<()> {
        let matched = self.registry.with(|registry| {
            let child = registry
                .get(model_id)
                .ok_or_else(|| anyhow::anyhow!("native registry binding is missing"))?;
            let binding = child.execution.native_binding.as_ref();
            if child.execution.kind != proto::payload::ExecutionKind::Native
                || child.execution.execution_owner_id != key.execution_owner_id
                || child.execution.native_generation != generation
                || binding.is_none_or(|binding| {
                    binding.harness_session_id != key.harness_session_id
                        || binding.native_agent_id != key.native_agent_id
                })
            {
                anyhow::bail!("native registry binding or generation disagrees with native store");
            }
            if child.execution.owner_native_lifecycle_debt.is_some() {
                anyhow::bail!("native owner lifecycle outcome is pending");
            }
            Ok(())
        });
        matched
    }

    pub(super) fn validate_native_envelope(
        &self,
        owner_id: &str,
        envelope: &crate::native::NativeEventEnvelope,
        epoch: Option<u64>,
    ) -> anyhow::Result<()> {
        self.validate_native_ancestry(owner_id, envelope)?;
        let epoch = epoch.ok_or_else(|| anyhow::anyhow!("native event has no shim epoch"))?;
        if self.shims.registered_at(owner_id, epoch).is_none() {
            anyhow::bail!("native event came from a superseded shim connection");
        }
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn validate_current_native_envelope_for_test(
        &self,
        owner_id: &str,
        envelope: &crate::native::NativeEventEnvelope,
    ) -> anyhow::Result<()> {
        let epoch = self
            .shims
            .current_epoch(owner_id)
            .ok_or_else(|| anyhow::anyhow!("owner has no authenticated adapter connection"))?;
        self.validate_native_envelope(owner_id, envelope, Some(epoch))
    }

    /// Routes chat for a native row only when its durable key, measured
    /// capability, generation, and authenticated owner connection still match
    /// at the point of the adapter write. There is deliberately no fallback
    /// to `UserMessage` on the owner id, because that would send text meant
    /// for the child into the parent's conversation.
    pub(super) fn send_to_native_resident(
        &self,
        model_id: &str,
        text: &str,
        requested_generation: u64,
    ) -> anyhow::Result<()> {
        self.send_to_native_command(
            model_id,
            NativeDispatchRequest {
                requested_generation: Some(requested_generation),
                command: crate::adapter::NativeCommand::Input {
                    text: text.to_string(),
                },
            },
        )
    }

    pub(super) fn send_native_control_command(
        &self,
        model_id: &str,
        command: crate::adapter::NativeCommand,
    ) -> anyhow::Result<()> {
        self.send_to_native_command_after(model_id, command, || {})
    }

    fn send_native_control_command_after_authorized(
        &self,
        model_id: &str,
        command: crate::adapter::NativeCommand,
        before_final_check: impl FnOnce(),
        after_authorized: impl FnOnce(u64) -> anyhow::Result<()>,
        before_write: impl FnOnce(u64) -> anyhow::Result<()>,
        write: impl FnOnce(&mut UnixStream, &[u8]) -> std::io::Result<()>,
    ) -> anyhow::Result<()> {
        self.send_to_native_command_with_authorization_hook(
            model_id,
            NativeDispatchRequest {
                command,
                requested_generation: None,
            },
            before_final_check,
            after_authorized,
            before_write,
            write,
        )
    }

    /// Requests one cooperative cancel against the identity and generation
    /// currently stored for a native conversation. The durable delivery phase,
    /// not `NativeState::Cancelling` alone, prevents a duplicate command.
    /// `Prepared` can be retried safely because no write was started, while
    /// `WriteMayHaveStarted` and `Sent` return the existing pending result
    /// without sending another command. The owner's lifecycle claims are taken
    /// before the native projection gate, so a confirmed stop cannot run
    /// concurrently with the final authorization or the write.
    pub(super) fn cancel_native(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
    ) -> anyhow::Result<&'static str> {
        self.cancel_native_before_final_check(model_id, requested_generation, nonce, || {})
    }

    fn cancel_native_before_final_check(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
        before_final_check: impl FnOnce(),
    ) -> anyhow::Result<&'static str> {
        self.cancel_native_with_hooks(
            model_id,
            requested_generation,
            nonce,
            CancelNativeHooks {
                before_final_check,
                after_preparation: || Ok(()),
                after_write_entry: || Ok(()),
                write: |writer: &mut UnixStream, line: &[u8]| {
                    writer.write_all(line).and_then(|()| writer.flush())
                },
            },
        )
    }

    fn cancel_native_with_hooks(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
        hooks: CancelNativeHooks<
            impl FnOnce(),
            impl FnOnce() -> anyhow::Result<()>,
            impl FnOnce() -> anyhow::Result<()>,
            impl FnOnce(&mut UnixStream, &[u8]) -> std::io::Result<()>,
        >,
    ) -> anyhow::Result<&'static str> {
        use proto::payload::{ExecutionKind, NativeState};

        let CancelNativeHooks {
            before_final_check,
            after_preparation,
            after_write_entry,
            write,
        } = hooks;

        // The child is read only far enough to find its lifecycle owner. The
        // durable authorization is read again after the owner's local gate and
        // cross-process flock are held, so a stale first read cannot authorize
        // a write to a replacement binding.
        let initial = self.registry.with(|registry| {
            Ok(registry.get(model_id).map(|record| {
                (
                    record.execution.kind,
                    record.execution.execution_owner_id.clone(),
                )
            }))
        })?;
        let Some((kind, owner_id)) = initial else {
            return Ok("not-found");
        };
        if kind != ExecutionKind::Native {
            return Ok("not-native");
        }
        if owner_id.is_empty() {
            return Ok("not-native");
        }
        let owner_gate = self.lifecycle.gate(&owner_id);
        let owner_local = owner_gate.lock();
        let owner_claim = owner_local.flock(&self.cfg.store_dir)?;

        // An outcome written by a separate one-shot process may not yet be
        // applied to the native store, which only this daemon opens. It is
        // applied before cancellation evaluates the child, so the child cannot
        // be set back to active.
        self.drain_native_owner_lifecycle_debts_locked(&owner_claim)?;
        // The gate belongs to the native store. A one-shot process has
        // neither, so it takes no gate here, and fails below at the point
        // where the store is required.
        let projected = self.daemon().ok().map(|daemon| {
            let natives = daemon.natives();
            (natives, natives.project())
        });
        let record = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?;
        let Some(record) = record else {
            return Ok("not-found");
        };
        if record.execution.kind != ExecutionKind::Native {
            return Ok("not-native");
        }
        if record.execution.execution_owner_id != owner_id {
            return Ok("stale");
        }
        let owner = self.registry.with(|registry| {
            Ok(registry.get(&owner_id).map(|owner| {
                owner.execution.kind == ExecutionKind::Independent
                    && owner.execution.execution_owner_id == owner_id
                    && owner.execution.authority_owner_id == owner_id
                    && owner.session_id.as_deref()
                        == record
                            .execution
                            .native_binding
                            .as_ref()
                            .map(|binding| binding.harness_session_id.as_str())
                    && matches!(
                        owner.state,
                        ResidentState::Starting | ResidentState::Running
                    )
            }))
        })?;
        if owner != Some(true) {
            return Ok("owner-not-live");
        }
        if record.execution.native_generation != requested_generation {
            return Ok("stale");
        }
        let Some(binding) = record.execution.native_binding.as_ref() else {
            return Ok("unknown");
        };
        let key = crate::native::NativeKey {
            execution_owner_id: record.execution.execution_owner_id.clone(),
            harness_session_id: binding.harness_session_id.clone(),
            native_agent_id: binding.native_agent_id.clone(),
        };
        let Some((native, projection)) = projected else {
            return Err(NotInOneShot::new()
                .saying("native store is unavailable")
                .into());
        };
        // The gate is released once the write-entry phase is durable, before
        // the socket write, so an owner that has stopped reading delays only
        // its own lifecycle, which this call holds, and not another owner's
        // native projection. The phase written under the gate is what keeps a
        // concurrent request from sending a second command.
        let projection = std::cell::RefCell::new(Some(projection));
        let gate_held = || {
            std::cell::Ref::map(projection.borrow(), |held| {
                held.as_ref()
                    .expect("the native projection gate is held until the socket write")
            })
        };
        let (admission, stored) = native
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .lookup(&key);
        if admission == crate::native::NativeStoreOutcome::Tombstoned {
            return Ok("retired");
        }
        let Some(stored) = stored else {
            return Ok("unknown");
        };
        if admission != crate::native::NativeStoreOutcome::Allowed
            || stored.model_id != model_id
            || stored.generation != requested_generation
            || record.execution.scope != Some(stored.scope)
            || Some(stored.capabilities) != record.execution.native_capabilities
        {
            return Ok("stale");
        }
        let registry_state = record.execution.native_state.unwrap_or(stored.state);
        let prepared = match stored.cancel_operation.as_ref() {
            Some(operation) if operation.generation != requested_generation => {
                return Ok("stale");
            }
            Some(operation) if operation.phase == crate::native::NativeCancelPhase::Prepared => {
                true
            }
            Some(operation)
                if matches!(
                    operation.phase,
                    crate::native::NativeCancelPhase::WriteMayHaveStarted
                        | crate::native::NativeCancelPhase::Sent
                ) =>
            {
                return Ok(match stored.state {
                    NativeState::Completed => "completed",
                    NativeState::Cancelled => "cancelled",
                    NativeState::Failed => "failed",
                    NativeState::Unknown => "unknown",
                    NativeState::Detached => "detached",
                    _ => "pending",
                });
            }
            Some(_) => return Ok("unknown"),
            None => false,
        };
        let prepared_projection_repair = prepared
            && matches!(
                stored.state,
                NativeState::Discovered | NativeState::Running | NativeState::Cancelling
            )
            && matches!(
                registry_state,
                NativeState::Discovered | NativeState::Running | NativeState::Cancelling
            );
        if stored.state != registry_state && !prepared_projection_repair {
            return Ok("unknown");
        }
        match stored.state {
            NativeState::Cancelling if prepared => {}
            NativeState::Cancelling => return Ok("unknown"),
            NativeState::Running | NativeState::Discovered => {}
            NativeState::Completed => return Ok("completed"),
            NativeState::Cancelled => return Ok("cancelled"),
            NativeState::Failed => return Ok("failed"),
            NativeState::Unknown => return Ok("unknown"),
            NativeState::Detached => return Ok("detached"),
        }
        if !stored.capabilities.cooperative_cancel {
            return Ok("unsupported");
        }

        // Preparation and the registry projection can both be recovered while
        // the operation is still `Prepared`. The durable `WriteMayHaveStarted`
        // phase is written just before the socket write. After it, even a
        // partial or failed write is treated as pending and is never retried
        // without evidence.
        let admitted_epoch = std::cell::Cell::new(None);
        let operation_key = key.clone();
        let result = self.send_native_control_command_after_authorized(
            model_id,
            crate::adapter::NativeCommand::Cancel {
                nonce: nonce.to_string(),
            },
            before_final_check,
            |owner_epoch| {
                admitted_epoch.set(Some(owner_epoch));
                native
                    .lock()
                    .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
                    .prepare_cancellation(
                        &gate_held(),
                        &operation_key,
                        requested_generation,
                        nonce,
                        owner_epoch,
                        now_ms(),
                    )?;
                self.adopt_native_projection_with_hook(
                    &operation_key,
                    NativeState::Cancelling,
                    stored.scope,
                    stored.capabilities,
                    after_preparation,
                )
            },
            |owner_epoch| {
                native
                    .lock()
                    .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
                    .mark_cancellation_write_entered(
                        &gate_held(),
                        &operation_key,
                        requested_generation,
                        nonce,
                        owner_epoch,
                        now_ms(),
                    )?;
                drop(projection.borrow_mut().take());
                after_write_entry()
            },
            write,
        );
        // The gate is taken again for the phase written after the write.
        // `mark_cancellation_sent` revalidates the operation it finds, so a
        // terminal outcome or retirement applied during the write is kept.
        let projection = match projection.into_inner() {
            Some(held) => held,
            None => native.project(),
        };
        match result {
            Ok(()) => {
                if let Some(owner_epoch) = admitted_epoch.get() {
                    match native.lock() {
                        Ok(store) => {
                            if let Err(error) = store.mark_cancellation_sent(
                                &projection,
                                &key,
                                requested_generation,
                                nonce,
                                owner_epoch,
                                now_ms(),
                            ) {
                                // The write succeeded. The durable phase stays
                                // `WriteMayHaveStarted` and the answer is pending,
                                // because a failed phase write must never authorize
                                // a retry.
                                tracing::warn!(model_id, error = %error, "native cancellation was sent but its sent phase could not be persisted");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(model_id, error = %error, "native cancellation was sent but its store lock was poisoned");
                        }
                    }
                }
                let current_state = match native.lock() {
                    Ok(store) => store.lookup(&key).1.map(|record| record.state),
                    Err(error) => {
                        tracing::warn!(model_id, error = %error, "native cancellation was sent but its outcome could not be read");
                        return Ok("pending");
                    }
                };
                Ok(match current_state {
                    Some(NativeState::Completed) => "completed",
                    Some(NativeState::Cancelled) => "cancelled",
                    Some(NativeState::Failed) => "failed",
                    Some(NativeState::Unknown) => "unknown",
                    Some(NativeState::Detached) => "detached",
                    _ => "pending",
                })
            }
            Err(error) => {
                let after = match native.lock() {
                    Ok(store) => store.lookup(&key).1,
                    Err(lock_error) => {
                        tracing::warn!(model_id, error = %lock_error, "native cancellation outcome is unavailable after dispatch failure");
                        return Ok("unknown");
                    }
                };
                if let Some(current) = after {
                    if current.generation != requested_generation {
                        return Ok("stale");
                    }
                    match current.state {
                        NativeState::Cancelling => {
                            return Ok(
                                match current.cancel_operation.as_ref().map(|op| op.phase) {
                                    Some(crate::native::NativeCancelPhase::WriteMayHaveStarted)
                                    | Some(crate::native::NativeCancelPhase::Sent) => "pending",
                                    Some(crate::native::NativeCancelPhase::Prepared) | None => {
                                        "unknown"
                                    }
                                },
                            );
                        }
                        NativeState::Discovered if !current.capabilities.cooperative_cancel => {
                            return Ok("unsupported");
                        }
                        NativeState::Discovered => {}
                        NativeState::Completed => return Ok("completed"),
                        NativeState::Cancelled => return Ok("cancelled"),
                        NativeState::Failed => return Ok("failed"),
                        NativeState::Unknown => return Ok("unknown"),
                        NativeState::Detached => return Ok("detached"),
                        NativeState::Running if !current.capabilities.cooperative_cancel => {
                            return Ok("unsupported");
                        }
                        NativeState::Running => {}
                    }
                    if matches!(
                        current
                            .cancel_operation
                            .as_ref()
                            .map(|operation| operation.phase),
                        Some(crate::native::NativeCancelPhase::Prepared)
                    ) {
                        tracing::warn!(model_id, error = %error, "native cancellation remained prepared before any socket write");
                        return Ok("unreachable");
                    }
                }
                if error.to_string().starts_with("unsupported:") {
                    return Ok("unsupported");
                }
                if error.to_string().starts_with("settlement-pending:") {
                    return Ok("settlement-pending");
                }
                tracing::warn!(model_id, error = %error, "native cancellation could not be dispatched");
                Ok("unreachable")
            }
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn cancel_native_before_final_check_for_test(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
        before_final_check: impl FnOnce(),
    ) -> anyhow::Result<&'static str> {
        self.cancel_native_before_final_check(
            model_id,
            requested_generation,
            nonce,
            before_final_check,
        )
    }

    /// Runs native cancellation with `during_write` called inside the socket
    /// write, before any byte is written, so a test can hold the write open.
    #[cfg(feature = "testing")]
    pub(crate) fn cancel_native_with_write_held_for_test(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
        during_write: impl FnOnce(),
    ) -> anyhow::Result<&'static str> {
        self.cancel_native_with_hooks(
            model_id,
            requested_generation,
            nonce,
            CancelNativeHooks {
                before_final_check: || {},
                after_preparation: || Ok(()),
                after_write_entry: || Ok(()),
                write: move |writer: &mut UnixStream, line: &[u8]| {
                    during_write();
                    writer.write_all(line).and_then(|()| writer.flush())
                },
            },
        )
    }

    #[cfg(feature = "testing")]
    pub(crate) fn cancel_native_with_fault_for_test(
        &self,
        model_id: &str,
        requested_generation: u64,
        nonce: &str,
        fault: crate::testing::CancelNativeTestFault,
    ) -> anyhow::Result<&'static str> {
        use crate::testing::CancelNativeTestFault;
        use proto::payload::NativeState;

        let write = move |writer: &mut UnixStream, line: &[u8]| match fault {
            CancelNativeTestFault::PartialWrite => {
                let prefix = line.len().min(12);
                writer.write_all(&line[..prefix])?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "injected partial cancellation write",
                ))
            }
            _ => {
                writer.write_all(line)?;
                writer.flush()?;
                if fault == CancelNativeTestFault::CancelledImmediately {
                    self.mark_native_terminal_for_test(model_id, NativeState::Cancelled)
                        .map_err(|error| std::io::Error::other(error.to_string()))?;
                }
                Ok(())
            }
        };
        self.cancel_native_with_hooks(
            model_id,
            requested_generation,
            nonce,
            CancelNativeHooks {
                before_final_check: || {},
                after_preparation: move || {
                    if fault == CancelNativeTestFault::RegistryProjection {
                        anyhow::bail!("injected registry projection failure after preparation");
                    }
                    Ok(())
                },
                after_write_entry: move || {
                    if fault == CancelNativeTestFault::AfterWriteEntered {
                        anyhow::bail!("injected failure after durable write-entry marker");
                    }
                    Ok(())
                },
                write,
            },
        )
    }

    #[cfg(feature = "testing")]
    pub(crate) fn mark_native_terminal_for_test(
        &self,
        model_id: &str,
        state: proto::payload::NativeState,
    ) -> anyhow::Result<()> {
        use proto::payload::NativeState;

        let event = match state {
            NativeState::Completed => crate::native::NativeLifecycleEvent::Completed,
            NativeState::Cancelled => crate::native::NativeLifecycleEvent::Cancelled,
            NativeState::Failed => crate::native::NativeLifecycleEvent::Failed,
            _ => anyhow::bail!("test terminal state is not terminal"),
        };
        let record = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?
            .ok_or_else(|| anyhow::anyhow!("native test record is missing"))?;
        let binding = record
            .execution
            .native_binding
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("native test binding is missing"))?;
        let key = crate::native::NativeKey {
            execution_owner_id: record.execution.execution_owner_id.clone(),
            harness_session_id: binding.harness_session_id.clone(),
            native_agent_id: binding.native_agent_id.clone(),
        };
        self.daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives()
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .apply_for_test(&key, record.execution.native_generation, event, now_ms())?;
        self.adopt_native_projection_with_hook(
            &key,
            state,
            record
                .execution
                .scope
                .ok_or_else(|| anyhow::anyhow!("native test scope is missing"))?,
            record
                .execution
                .native_capabilities
                .ok_or_else(|| anyhow::anyhow!("native test capabilities are missing"))?,
            || Ok(()),
        )
    }

    fn adopt_native_projection_with_hook(
        &self,
        key: &crate::native::NativeKey,
        state: proto::payload::NativeState,
        scope: proto::payload::NativeExecutionScope,
        capabilities: proto::payload::NativeCapabilities,
        before_projection: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let store = self
            .daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives();
        // The store is only read here, inside the registry transaction that
        // adopts the child, so no projection gate is taken. Cancellation, which
        // changes the binding before this call, holds the gate across it.
        self.registry.with(|registry| {
            before_projection()?;
            let parent = store
                .lock()
                .map_err(|_| anyhow::anyhow!("native store poisoned"))?
                .get(key)
                .and_then(|r| r.parent_thread_id)
                .unwrap_or_else(|| key.harness_session_id.clone());
            registry.adopt_native_below(
                key.clone(),
                crate::registry::NativeObservation {
                    scope,
                    state,
                    capabilities,
                    display_name_hint: None,
                    reported_cwd: None,
                    new_activation: false,
                },
                &parent,
                |candidate| {
                    let Ok(store) = store.lock() else {
                        return crate::registry::NativeAdmission::Unknown;
                    };
                    match store.lookup(candidate).0 {
                        crate::native::NativeStoreOutcome::Allowed => {
                            crate::registry::NativeAdmission::Allowed
                        }
                        crate::native::NativeStoreOutcome::Tombstoned => {
                            crate::registry::NativeAdmission::Tombstoned
                        }
                        crate::native::NativeStoreOutcome::Unknown => {
                            crate::registry::NativeAdmission::Unknown
                        }
                    }
                },
            )?;
            Ok(())
        })
    }

    fn send_to_native_command(
        &self,
        model_id: &str,
        request: NativeDispatchRequest,
    ) -> anyhow::Result<()> {
        self.send_to_native_command_after_with_expected_generation(model_id, request, || {})
    }

    fn send_to_native_command_after(
        &self,
        model_id: &str,
        native_command: crate::adapter::NativeCommand,
        before_final_check: impl FnOnce(),
    ) -> anyhow::Result<()> {
        self.send_to_native_command_after_with_expected_generation(
            model_id,
            NativeDispatchRequest {
                command: native_command,
                requested_generation: None,
            },
            before_final_check,
        )
    }

    fn send_to_native_command_after_with_expected_generation(
        &self,
        model_id: &str,
        request: NativeDispatchRequest,
        before_final_check: impl FnOnce(),
    ) -> anyhow::Result<()> {
        self.send_to_native_command_with_hooks(model_id, request, before_final_check, || {})
    }

    #[cfg(feature = "testing")]
    pub(crate) fn send_to_native_resident_with_write_held_for_test(
        &self,
        model_id: &str,
        text: &str,
        before_write: impl FnOnce(),
    ) -> anyhow::Result<()> {
        let requested_generation = self.registry.with(|registry| {
            registry
                .get(model_id)
                .map(|record| record.execution.native_generation)
                .ok_or_else(|| anyhow::anyhow!("native resident is not registered"))
        })?;
        self.send_to_native_command_with_hooks(
            model_id,
            NativeDispatchRequest {
                command: crate::adapter::NativeCommand::Input {
                    text: text.to_string(),
                },
                requested_generation: Some(requested_generation),
            },
            || {},
            before_write,
        )
    }

    fn send_to_native_command_with_hooks(
        &self,
        model_id: &str,
        request: NativeDispatchRequest,
        before_final_check: impl FnOnce(),
        before_write: impl FnOnce(),
    ) -> anyhow::Result<()> {
        self.send_to_native_command_with_authorization_hook(
            model_id,
            request,
            before_final_check,
            |_| Ok(()),
            |_| {
                before_write();
                Ok(())
            },
            |writer, line| writer.write_all(line).and_then(|()| writer.flush()),
        )
    }

    fn send_to_native_command_with_authorization_hook(
        &self,
        model_id: &str,
        request: NativeDispatchRequest,
        before_final_check: impl FnOnce(),
        after_authorized: impl FnOnce(u64) -> anyhow::Result<()>,
        before_write: impl FnOnce(u64) -> anyhow::Result<()>,
        write: impl FnOnce(&mut UnixStream, &[u8]) -> std::io::Result<()>,
    ) -> anyhow::Result<()> {
        let NativeDispatchRequest {
            command: native_command,
            requested_generation,
        } = request;
        let (record, owner) = self
            .registry
            .with(|registry| snapshot_native_dispatch_records(registry, model_id))?;
        let key = record
            .execution
            .native_binding
            .as_ref()
            .map(|binding| crate::native::NativeKey {
                execution_owner_id: record.execution.execution_owner_id.clone(),
                harness_session_id: binding.harness_session_id.clone(),
                native_agent_id: binding.native_agent_id.clone(),
            })
            .ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
        let store = self
            .daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives();
        let (admission, stored) = store
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .lookup(&key);
        let (key, generation, owner_id) = validate_native_dispatch(
            &record,
            &owner,
            model_id,
            &native_command,
            requested_generation,
            admission,
            stored,
        )?;
        let epoch = self
            .shims
            .current_epoch(&owner_id)
            .ok_or_else(|| anyhow::anyhow!("native execution owner is disconnected"))?;

        let command = crate::adapter::CpToShim::NativeCommand {
            target_model_id: model_id.to_string(),
            key: key.clone(),
            generation,
            command: native_command.clone(),
        };
        before_final_check();
        let lease = self
            .shims
            .lease_if_epoch(&owner_id, epoch)
            .ok_or_else(|| anyhow::anyhow!("native execution owner disconnected or changed"))?;
        match lease.send_authorized_with_hooks_and_writer(
            &command,
            || {
                let (record, owner) = self
                    .registry
                    .with(|registry| snapshot_native_dispatch_records(registry, model_id))?;
                let store = self
                    .daemon()
                    .map_err(|not| not.saying("native store is unavailable"))?
                    .natives();
                let (admission, stored) = store
                    .lock()
                    .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
                    .lookup(&key);
                let current = validate_native_dispatch(
                    &record,
                    &owner,
                    model_id,
                    &native_command,
                    requested_generation,
                    admission,
                    stored,
                )?;
                if current.0 != key || current.1 != generation || current.2 != owner_id {
                    anyhow::bail!("native identity or generation changed before dispatch");
                }
                if !lease.is_active() {
                    anyhow::bail!("native execution owner disconnected or changed");
                }
                after_authorized(epoch)
            },
            || before_write(epoch),
            write,
        ) {
            ShimWrite::Sent => Ok(()),
            ShimWrite::NotConnected => {
                anyhow::bail!("native execution owner disconnected or changed")
            }
            ShimWrite::Failed(err) => Err(err),
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn send_to_native_resident_before_final_check_for_test(
        &self,
        model_id: &str,
        text: &str,
        before_final_check: impl FnOnce(),
    ) -> anyhow::Result<()> {
        let requested_generation = self.registry.with(|registry| {
            registry
                .get(model_id)
                .map(|record| record.execution.native_generation)
                .ok_or_else(|| anyhow::anyhow!("native resident is not registered"))
        })?;
        self.send_to_native_command_after_with_expected_generation(
            model_id,
            NativeDispatchRequest {
                command: crate::adapter::NativeCommand::Input {
                    text: text.to_string(),
                },
                requested_generation: Some(requested_generation),
            },
            before_final_check,
        )
    }

    #[cfg(feature = "testing")]
    pub(crate) fn advance_native_store_generation_for_test(
        &self,
        model_id: &str,
    ) -> anyhow::Result<()> {
        let (key, generation) = self.registry.with(|registry| {
            let record = registry
                .get(model_id)
                .ok_or_else(|| anyhow::anyhow!("native resident is not registered"))?;
            let binding = record
                .execution
                .native_binding
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
            Ok((
                crate::native::NativeKey {
                    execution_owner_id: record.execution.execution_owner_id.clone(),
                    harness_session_id: binding.harness_session_id.clone(),
                    native_agent_id: binding.native_agent_id.clone(),
                },
                record.execution.native_generation,
            ))
        })?;
        let store = self
            .daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives();
        let store = store
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?;
        let current = store
            .get(&key)
            .ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
        store.bind(
            key.clone(),
            generation,
            current.scope,
            proto::payload::NativeState::Completed,
            current.capabilities,
            proto::frame::now_ms(),
        )?;
        store.bind(
            key,
            generation + 1,
            current.scope,
            proto::payload::NativeState::Running,
            current.capabilities,
            proto::frame::now_ms(),
        )?;
        Ok(())
    }

    pub(super) fn is_native_resident(&self, model_id: &str) -> anyhow::Result<bool> {
        self.registry.with(|registry| {
            Ok(registry.get(model_id).is_some_and(|record| {
                record.execution.kind == proto::payload::ExecutionKind::Native
            }))
        })
    }
}
