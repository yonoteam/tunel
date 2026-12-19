//! Requests a resident is blocked on, kept apart from the rest of `Cp`.
//!
//! `pending` is never held across a registry call, a socket write, a publish,
//! or the mirror's own file lock: [`Cp::save_pending`] takes that lock first
//! and `pending` only long enough to copy. Because `pending` is private to
//! this module, the compiler enforces that rule: no code outside this file
//! can reach the lock at all.
//!
//! Unlike `Shims` and `Trace`, the methods of `Approvals` are not the main
//! interface. The functions that hold, answer and expire a request call into
//! the registry, the shims, the store, the outbox and the trace, the same
//! components that `serve_shim` and `announce_lost_resident` in `shims.rs`
//! use. They are `Cp` methods kept here rather than in `mod.rs`, so that they
//! are the only code that can combine holding `pending` with any of those
//! calls.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use super::lifecycle_claims::{LifecycleClaim, LocalClaim};
use super::DaemonParts;
#[cfg(feature = "testing")]
use std::time::Duration;

use proto::action::ApprovalTargetKind;
use proto::frame::now_ms;
use proto::payload::{ApprovalAck, ServerPayload as _, APPROVAL_ACK};
use serde::Serialize;

use crate::adapter::CpToShim;
use crate::approval::{ApprovalRequest, Decision};
use crate::registry::{Registry, ResidentState};

use super::shims::ShimWrite;
use super::{Answered, Cp, CpConfig, LaunchOptions, Resolution};

/// Requests a resident is blocked on, keyed by model and request id.
///
/// The authoritative set of requests that can still be answered. It is
/// mirrored to disk after every change, so a control-plane restart does not
/// leave a blocked harness with no request to answer (see
/// `crates/tunel-cp/src/pending.rs`). `pending` is never held across a
/// registry call, a socket write, a publish, or the mirror's own file lock:
/// `Cp::save_pending` takes that lock first and this one only long enough to
/// copy.
pub(crate) struct Approvals {
    // Outermost, only for write offers. Serialize lookup through publication
    // without holding the pending map or mirror lock across either step.
    write_offer: Mutex<()>,
    pending: Mutex<HashMap<(String, String), PendingApproval>>,
    /// Orders local threads before the pending mirror's cross-process file
    /// lock, as `RegistryGate`'s own mutex does for the registry.
    pending_lock: Mutex<()>,
}

impl Approvals {
    pub(super) fn lock_write_offer(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write_offer.lock().expect("write offer")
    }

    #[cfg(feature = "testing")]
    pub(super) fn write_offer_is_locked(&self) -> bool {
        matches!(
            self.write_offer.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    pub(crate) fn new(cfg: &CpConfig) -> Self {
        Self {
            write_offer: Mutex::new(()),
            pending: Mutex::new(reload_pending(cfg)),
            pending_lock: Mutex::new(()),
        }
    }

    /// Counts how many requests each resident is blocked on, for the activity
    /// map. The lock is held only while counting and never across the
    /// registry read or the publish that use the counts (see the constraint
    /// on `pending` in the module documentation).
    pub(crate) fn pending_approval_counts(&self) -> HashMap<String, usize> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let pending = self.pending.lock().expect("pending approvals");
        for (model_id, _) in pending.keys() {
            *counts.entry(model_id.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// Reuses an unexpired durable write-grant card for the same owner and
    /// authority head. The caller performs path and lifecycle revalidation
    /// before consulting this narrow identity index.
    pub(crate) fn existing_write_grant(
        &self,
        model_id: &str,
        binding: &crate::pending::PendingWriteGrant,
        now_ms: u64,
    ) -> ExistingWriteGrant {
        let expiry_ms = super::APPROVAL_EXPIRY.as_millis() as u64;
        let (result, removed) = {
            let mut pending = self.pending.lock().expect("pending approvals");
            let matching = pending.iter().find_map(|(key, entry)| {
                let stored = entry.write_grant.as_ref()?;
                (key.0 == model_id
                    && entry.target_kind == ApprovalTargetKind::WriteGrant
                    && stored.requested_root == binding.requested_root
                    && stored.owner_generation == binding.owner_generation
                    && stored.effective_revision == binding.effective_revision)
                    .then(|| (key.clone(), entry.asked_at, stored.clone()))
            });
            match matching {
                Some((key, asked_at, _stored)) if now_ms.saturating_sub(asked_at) >= expiry_ms => {
                    pending.remove(&key);
                    (ExistingWriteGrant::None, true)
                }
                Some((_, _, stored)) if stored == *binding => {
                    (ExistingWriteGrant::Reuse(stored.operation_id), false)
                }
                Some(_) => (ExistingWriteGrant::BindingConflict, false),
                None => (ExistingWriteGrant::None, false),
            }
        };
        if removed {
            ExistingWriteGrant::ExpiredRemoved
        } else {
            result
        }
    }

    pub(crate) fn has_write_grant_operation(&self, model_id: &str, operation_id: &str) -> bool {
        self.pending
            .lock()
            .expect("pending approvals")
            .iter()
            .any(|((owner, _), entry)| {
                owner == model_id
                    && entry.target_kind == ApprovalTargetKind::WriteGrant
                    && entry.operation_id.as_deref() == Some(operation_id)
            })
    }

    pub(crate) fn write_grant_request(
        &self,
        model_id: &str,
        request_id: &str,
    ) -> Option<(
        ApprovalRequest,
        String,
        u64,
        crate::pending::PendingWriteGrant,
    )> {
        let pending = self.pending.lock().expect("pending approvals");
        let entry = pending.get(&(model_id.to_owned(), request_id.to_owned()))?;
        if entry.target_kind != ApprovalTargetKind::WriteGrant {
            return None;
        }
        Some((
            entry.request.clone(),
            entry.operation_id.clone()?,
            entry.asked_at,
            entry.write_grant.clone()?,
        ))
    }

    pub(crate) fn has_pending_request(&self, model_id: &str, request_id: &str) -> bool {
        self.pending
            .lock()
            .expect("pending approvals")
            .contains_key(&(model_id.to_owned(), request_id.to_owned()))
    }

    pub(crate) fn remove_write_grant_request(
        &self,
        model_id: &str,
        request_id: &str,
        operation_id: &str,
    ) -> bool {
        let key = (model_id.to_owned(), request_id.to_owned());
        let removed = {
            let mut pending = self.pending.lock().expect("pending approvals");
            pending.get(&key).is_some_and(|entry| {
                entry.target_kind == ApprovalTargetKind::WriteGrant
                    && entry.operation_id.as_deref() == Some(operation_id)
            }) && pending.remove(&key).is_some()
        };
        removed
    }
}

/// One question a resident is blocked on, with the time it arrived.
///
/// Aged in wall-clock milliseconds, like every other timed record this daemon
/// keeps, rather than by a monotonic instant. A test can then move a stamp
/// into the past regardless of the machine's uptime, so an expiry can be
/// exercised on a freshly booted host.
#[derive(Clone)]
struct PendingApproval {
    request: ApprovalRequest,
    asked_at: u64,
    target_kind: ApprovalTargetKind,
    operation_id: Option<String>,
    write_grant: Option<crate::pending::PendingWriteGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExistingWriteGrant {
    None,
    Reuse(String),
    BindingConflict,
    ExpiredRemoved,
}

#[derive(Debug)]
pub(crate) struct PendingWriteGrantCapacity;

impl fmt::Display for PendingWriteGrantCapacity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("pending write-grant capacity reached")
    }
}

impl std::error::Error for PendingWriteGrantCapacity {}

/// One device's answer to a request, apart from the request's identity.
///
/// A struct rather than four more arguments because `word`, `reply` and
/// `note` are all strings. Swapping two of them would produce an `invalid`
/// answer with the card still pending and no reason given.
pub(super) struct DeviceAnswer {
    /// The decision word as the device sent it, deliberately not parsed into a
    /// closed set before this point.
    pub(super) word: String,
    /// An absent reply arrives as an empty string. Both mean an answer with no
    /// text, and neither passes anything to the model.
    pub(super) reply: String,
    /// The operator's text about the whole card, on a card that asked more
    /// than one question. Separate from `reply` because `reply` is one joined
    /// string that the harness adapters split at `", "` to match each tapped
    /// label to its question.
    pub(super) note: Option<String>,
    /// The harness's own "don't ask again" offer, returned to it unparsed.
    pub(super) offered: Option<serde_json::Value>,
}

/// Borrow both guards' evidence so the checked operation cannot outlive
/// either its owner claim or the registry transaction.
pub(crate) struct RevalidatedGrant<'a> {
    claim: &'a LocalClaim<'a>,
    owner: &'a crate::registry::ResidentRecord,
    operation: crate::grant::GrantOperation,
}

impl<'a> RevalidatedGrant<'a> {
    pub(crate) fn into_parts(
        self,
    ) -> anyhow::Result<(
        crate::grant::GrantOperation,
        &'a crate::registry::ResidentRecord,
    )> {
        if self.claim.model_id() != self.owner.model_id {
            anyhow::bail!("write grant owner does not match lifecycle claim");
        }
        Ok((self.operation, self.owner))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GrantAdmission {
    Accepted,
    Stale,
    Busy(&'static str),
    Invalid,
}

impl GrantAdmission {
    fn revalidation_error(reason: &anyhow::Error) -> Self {
        if reason.is::<std::io::Error>() {
            Self::Busy("validation-io")
        } else {
            Self::Stale
        }
    }

    fn store_error(reason: &anyhow::Error) -> Self {
        if matches!(
            reason.downcast_ref::<crate::grant::GrantStoreError>(),
            Some(crate::grant::GrantStoreError::Persistence(_))
        ) {
            Self::Busy("store-persistence")
        } else if reason.is::<std::io::Error>() {
            Self::Busy("store-validation-io")
        } else {
            Self::Invalid
        }
    }
}

impl Cp {
    #[cfg(feature = "testing")]
    pub fn grant_registry_is_locked_for_test(&self) -> bool {
        self.registry
            .try_with(|_| Ok(()))
            .expect("registry probe")
            .is_none()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn seed_grant_operation_for_test(
        &self,
        operation: crate::grant::GrantOperation,
    ) -> anyhow::Result<()> {
        self.daemon()
            .map_err(|not| not.saying("grant store unavailable"))?
            .grants()
            .lock()
            .map_err(|_| anyhow::anyhow!("grant store lock poisoned"))?
            .request(operation)?;
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn grant_operation_for_test(
        &self,
        operation_id: &str,
    ) -> Option<crate::grant::GrantOperation> {
        self.daemon()
            .ok()?
            .grants()
            .lock()
            .ok()?
            .get(operation_id)
            .cloned()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn move_grant_phase_for_test(
        &self,
        operation_id: &str,
        from: crate::grant::GrantPhase,
        to: crate::grant::GrantPhase,
        evidence: crate::grant::GrantTransitionEvidence,
    ) -> anyhow::Result<()> {
        self.daemon()
            .map_err(|not| not.saying("grant store unavailable"))?
            .grants()
            .lock()
            .map_err(|_| anyhow::anyhow!("grant store lock poisoned"))?
            .compare_and_set(operation_id, from, to, evidence)?;
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn run_write_grant_for_test(&self, operation_id: &str) {
        self.run_write_grant(operation_id);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn run_grant_rollback_for_test(&self, operation_id: &str) {
        self.run_grant_rollback(operation_id);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn recover_write_grants_for_test(self: &std::sync::Arc<Self>) {
        self.recover_write_grants();
    }

    pub(crate) fn acknowledge_grant_outcome(&self, owner_id: &str, operation_id: &str) {
        let acknowledged = self
            .daemon()
            .ok()
            .map(DaemonParts::grants)
            .and_then(|store| {
                let mut store = store.lock().ok()?;
                let operation = store.get(operation_id)?;
                (operation.owner_id == owner_id)
                    .then(|| store.acknowledge_outcome_notice(operation_id).ok())
                    .flatten()
            });
        if acknowledged == Some(true) {
            tracing::debug!(
                owner_id,
                operation_id,
                "shim acknowledged write-grant outcome notice"
            );
        }
    }

    fn deliver_grant_outcome_notice(&self, operation: &crate::grant::GrantOperation) {
        let claimed = self
            .daemon()
            .ok()
            .map(DaemonParts::grants)
            .and_then(|store| {
                store
                    .lock()
                    .ok()?
                    .begin_outcome_notice_dispatch(&operation.id)
                    .ok()
            });
        if claimed != Some(true) {
            return;
        }
        let Some(resolution) = operation.resolution.clone() else {
            return;
        };
        let message = crate::adapter::CpToShim::GrantOutcomeNotice {
            operation_id: operation.id.clone(),
            resolution,
        };
        match self.shims.send(&operation.owner_id, &message) {
            crate::daemon::shims::ShimWrite::Sent => {}
            crate::daemon::shims::ShimWrite::NotConnected => {
                if let Some(store) = self.daemon().ok().map(DaemonParts::grants) {
                    let _ = store
                        .lock()
                        .expect("grant store")
                        .release_outcome_notice(&operation.id);
                }
            }
            crate::daemon::shims::ShimWrite::Failed(error) => tracing::warn!(
                owner_id = operation.owner_id,
                operation_id = operation.id,
                %error,
                "write-grant outcome delivery is ambiguous; it remains owed until shim ack"
            ),
        }
    }

    pub(crate) fn drain_grant_outcome_notices(&self, owner_id: &str) {
        let operations = self
            .daemon()
            .ok()
            .map(DaemonParts::grants)
            .and_then(|store| {
                store
                    .lock()
                    .ok()
                    .map(|store| store.pending_outcome_notices(owner_id))
            })
            .unwrap_or_default();
        for operation in operations {
            self.deliver_grant_outcome_notice(&operation);
        }
    }

    pub(super) fn settle_write_grants_after_stop(&self, claim: &LifecycleClaim<'_>) {
        let model_id = claim.model_id();
        // A one-shot `Cp::open` has no durable GrantStore and cannot safely
        // write the trace channel the daemon holds, so it projects nothing.
        let Some(grant_store) = self.daemon().ok().map(DaemonParts::grants) else {
            return;
        };
        let operations = grant_store
            .lock()
            .expect("grant store")
            .operations()
            .filter(|operation| operation.owner_id == model_id && !operation.phase.is_terminal())
            .map(|operation| (operation.id.clone(), operation.phase))
            .collect::<Vec<_>>();
        for (id, phase) in operations {
            let result = grant_store.lock().expect("grant store").compare_and_set(
                &id,
                phase,
                crate::grant::GrantPhase::Failed,
                crate::grant::GrantTransitionEvidence::NoProcessesRemain,
            );
            if let Ok(effect) = result {
                if let Some(event) = effect.lifecycle_event() {
                    let _ = self
                        .registry
                        .with(|registry| registry.apply(model_id, &event).map(|_| ()));
                }
                let _ = self.record_marker(
                    model_id,
                    serde_json::json!({
                        "type":"tunel", "subtype":"write-grant-outcome",
                        "operation_id":id, "outcome":"stopped"
                    }),
                );
            }
        }
    }

    pub(crate) fn recover_write_grants(self: &std::sync::Arc<Self>) {
        let operations = self
            .daemon()
            .ok()
            .map(DaemonParts::grants)
            .map(|store| {
                store
                    .lock()
                    .expect("grant store")
                    .operations()
                    .filter(|operation| {
                        matches!(
                            operation.phase,
                            crate::grant::GrantPhase::ApprovedDesired
                                | crate::grant::GrantPhase::StoppingOld
                                | crate::grant::GrantPhase::StartingNew
                                | crate::grant::GrantPhase::RollingBack
                        )
                    })
                    .map(|operation| operation.id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for operation_id in operations {
            self.schedule_grant_worker(&operation_id);
        }
    }

    pub(crate) fn retry_write_grant_work(&self) {
        if let Some(cp) = self.clone_for_worker() {
            cp.recover_write_grants();
        }
    }

    fn schedule_grant_worker(&self, operation_id: &str) {
        let Some(slot) = self.take_worker_slot() else {
            return;
        };
        let Some(cp) = self.clone_for_worker() else {
            return;
        };
        // Every id scheduled here was read from the grant store, which only
        // the daemon holds.
        let Ok(daemon) = cp.daemon() else {
            return;
        };
        if !daemon.grants().claim_worker(operation_id) {
            return;
        }
        let id = operation_id.to_owned();
        let claim = super::GrantWorkerClaim {
            cp: cp.clone(),
            operation_id: id.clone(),
        };
        if let Err(error) = std::thread::Builder::new()
            .name("write-grant-phase".into())
            .spawn(move || {
                let _slot = slot;
                let _claim = claim;
                let phase =
                    cp.daemon().ok().map(DaemonParts::grants).and_then(|store| {
                        store.lock().ok()?.get(&id).map(|operation| operation.phase)
                    });
                if phase == Some(crate::grant::GrantPhase::RollingBack) {
                    cp.run_grant_rollback(&id);
                } else {
                    cp.run_write_grant(&id);
                }
            })
        {
            tracing::warn!(operation_id, %error, "write-grant worker could not start");
        }
    }

    pub(crate) fn finish_write_grant_registration(
        &self,
        model_id: &str,
        generation: &str,
        revision: &str,
        sandbox: crate::grant::ResolvedSandbox,
    ) {
        let grants = self.daemon().ok().map(DaemonParts::grants);
        let operations = grants
            .map(|store| {
                store
                    .lock()
                    .expect("grant store")
                    .operations()
                    .filter(|operation| {
                        operation.owner_id == model_id
                            && operation.phase == crate::grant::GrantPhase::AwaitingRegistration
                            && operation.replacement_generation == generation
                            && operation.desired_revision == revision
                    })
                    .map(|operation| operation.id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for id in operations {
            let result = grants
                .expect("daemon grant store")
                .lock()
                .expect("grant store")
                .compare_and_set(
                    &id,
                    crate::grant::GrantPhase::AwaitingRegistration,
                    crate::grant::GrantPhase::Effective,
                    crate::grant::GrantTransitionEvidence::Registered {
                        generation: generation.to_owned(),
                        revision: revision.to_owned(),
                        sandbox: sandbox.clone(),
                    },
                );
            match result {
                Ok(crate::grant::GrantTransitionEffect::RegisteredRunning) => {
                    if let Err(error) = self.registry.with(|registry| {
                        registry
                            .apply(
                                model_id,
                                &crate::lifecycle::Event::ReconfigurationRegistered,
                            )
                            .map(|_| ())
                    }) {
                        tracing::error!(model_id, operation_id = id, error = %error,
                            "grant registered but registry lifecycle could not be published");
                        continue;
                    }
                    let _ = self.record_trace(
                        model_id,
                        serde_json::json!({
                            "type":"tunel", "subtype":"write-grant-outcome",
                            "operation_id":id, "outcome":"effective",
                            "generation":generation, "revision":revision
                        }),
                    );
                    self.publish_models_now();
                }
                Err(crate::grant::GrantStoreError::RegistrationMismatch) => {
                    let _ = grants
                        .expect("daemon grant store")
                        .lock()
                        .expect("grant store")
                        .compare_and_set(
                            &id,
                            crate::grant::GrantPhase::AwaitingRegistration,
                            crate::grant::GrantPhase::RollingBack,
                            crate::grant::GrantTransitionEvidence::HarnessConfigurationChanged,
                        );
                    let _ = self.record_trace(
                        model_id,
                        serde_json::json!({
                            "type":"tunel", "subtype":"write-grant-phase",
                            "operation_id":id, "phase":"rolling-back",
                            "reason":"harness-configuration-changed"
                        }),
                    );
                    self.schedule_grant_rollback(&id);
                }
                Err(error) => tracing::warn!(model_id, operation_id = id, %error,
                    "write-grant registration did not establish authority"),
                Ok(_) => {}
            }
        }
        let rollback_ids = grants
            .map(|store| {
                store
                    .lock()
                    .expect("grant store")
                    .operations()
                    .filter(|operation| {
                        operation.owner_id == model_id
                            && operation.phase == crate::grant::GrantPhase::RollingBack
                            && operation.replacement_stopped
                            && operation.rollback_may_have_started
                            && operation.rollback_generation.as_deref() == Some(generation)
                    })
                    .map(|operation| operation.id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for id in rollback_ids {
            let result = grants
                .expect("daemon grant store")
                .lock()
                .expect("grant store")
                .compare_and_set(
                    &id,
                    crate::grant::GrantPhase::RollingBack,
                    crate::grant::GrantPhase::Failed,
                    crate::grant::GrantTransitionEvidence::RollbackRegistered {
                        generation: generation.to_owned(),
                        revision: revision.to_owned(),
                        sandbox: sandbox.clone(),
                    },
                );
            if let Ok(crate::grant::GrantTransitionEffect::RegisteredRunning) = result {
                let _ = self.registry.with(|registry| {
                    registry
                        .apply(
                            model_id,
                            &crate::lifecycle::Event::ReconfigurationRegistered,
                        )
                        .map(|_| ())
                });
                let _ = self.record_trace(
                    model_id,
                    serde_json::json!({
                        "type":"tunel", "subtype":"write-grant-outcome",
                        "operation_id":id, "outcome":"rolled-back",
                        "reason":"harness-configuration-changed"
                    }),
                );
                self.publish_models_now();
            }
        }
    }

    /// Advances a grant through its durable phases only. The per-owner gate
    /// serializes this with stop and resume. Registry and grant transactions
    /// are released before each launcher call, and the process-admission lease
    /// is held through the final launch decision.
    pub(crate) fn run_write_grant(&self, operation_id: &str) {
        let grants = self.daemon().ok().map(DaemonParts::grants);
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(operation_id, %error, "write-grant replacement refused by shared-slice admission");
                return;
            }
        };
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-start");
        let Some(initial) = grants.and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-before-gate");
        let gate = self.lifecycle.gate(&initial.owner_id);
        let owner_gate: LocalClaim<'_> = gate.lock();
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-gate-acquired");
        let Some(mut operation) =
            grants.and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        if operation.phase == crate::grant::GrantPhase::ApprovedDesired {
            let live = self
                .registry
                .with(|registry| Ok(registry.get(&operation.owner_id).cloned()))
                .ok()
                .flatten();
            let Some(record) = live else { return };
            if record.state != ResidentState::Running
                || record.execution.authority.effective_generation.as_deref()
                    != Some(operation.owner_generation.as_str())
                || record.execution.authority.effective.as_ref()
                    != Some(&operation.effective_policy)
                || record.session_id.as_deref() != operation.resumable_session.as_deref()
                || record.harness != operation.owner_harness
                || crate::grant::canonical_path(&operation.requested_root).is_err()
            {
                return;
            }
        }
        if operation.phase == crate::grant::GrantPhase::ApprovedDesired {
            let effect = grants
                .expect("daemon grant store")
                .lock()
                .expect("grant store")
                .compare_and_set(
                    operation_id,
                    crate::grant::GrantPhase::ApprovedDesired,
                    crate::grant::GrantPhase::StoppingOld,
                    crate::grant::GrantTransitionEvidence::NoAdditionalEvidence,
                );
            let Ok(effect) = effect else { return };
            if let Some(event) = effect.lifecycle_event() {
                if self
                    .registry
                    .with(|registry| registry.apply(&operation.owner_id, &event).map(|_| ()))
                    .is_err()
                {
                    return;
                }
            }
            if let Err(stopped) =
                self.record_grant_phase(&owner_gate, operation_id, "stopping-old", None)
            {
                self.settle_grant_after_untraced_stop(
                    &operation.owner_id,
                    operation_id,
                    crate::grant::GrantPhase::StoppingOld,
                    stopped,
                );
                return;
            }
            operation.phase = crate::grant::GrantPhase::StoppingOld;
        }
        if operation.phase == crate::grant::GrantPhase::StoppingOld {
            // The phase compare-and-set and this registry effect are in
            // separate durable files, so the effect is applied again in case
            // of a crash between them. The lifecycle event is idempotent while
            // the resident is already reconfiguring.
            if self
                .registry
                .with(|registry| {
                    registry
                        .apply(
                            &operation.owner_id,
                            &crate::lifecycle::Event::ReconfigurationDeclared,
                        )
                        .map(|_| ())
                })
                .is_err()
            {
                return;
            }
            let record = match self
                .registry
                .with(|registry| Ok(registry.get(&operation.owner_id).cloned()))
            {
                Ok(Some(record))
                    if record.session_id.as_deref() == operation.resumable_session.as_deref()
                        && record.harness == operation.owner_harness
                        && record.execution.authority.effective_generation.as_deref()
                            == Some(operation.owner_generation.as_str()) =>
                {
                    record
                }
                _ => return,
            };
            match self.stop_unit(&record.unit) {
                Ok(
                    crate::launcher::StopOutcome::Stopped | crate::launcher::StopOutcome::NotFound,
                ) => {}
                Ok(crate::launcher::StopOutcome::Failed(_)) | Err(_) => return,
            }
            if grants
                .expect("daemon grant store")
                .lock()
                .expect("grant store")
                .compare_and_set(
                    operation_id,
                    crate::grant::GrantPhase::StoppingOld,
                    crate::grant::GrantPhase::StartingNew,
                    crate::grant::GrantTransitionEvidence::OldGenerationStopped,
                )
                .is_err()
            {
                return;
            }
            operation.phase = crate::grant::GrantPhase::StartingNew;
            if let Err(stopped) =
                self.record_grant_phase(&owner_gate, operation_id, "starting-new", None)
            {
                self.settle_grant_after_untraced_stop(
                    &operation.owner_id,
                    operation_id,
                    crate::grant::GrantPhase::StartingNew,
                    stopped,
                );
                return;
            }
        }
        if operation.phase != crate::grant::GrantPhase::StartingNew {
            return;
        }
        let record = match self
            .registry
            .with(|registry| Ok(registry.get(&operation.owner_id).cloned()))
        {
            Ok(Some(record)) => record,
            _ => return,
        };
        let Some(session_id) = record.session_id.clone().filter(|id| !id.is_empty()) else {
            return;
        };
        let still_on_old_authority = record.execution.authority.effective_generation.as_deref()
            == Some(operation.owner_generation.as_str())
            && record.execution.authority.effective.as_ref() == Some(&operation.effective_policy);
        // `set_launch_authority` is deliberately written before the launcher
        // call. A crash after that write but before the phase compare-and-set
        // leaves StartingNew with no effective marker. The exact replacement
        // reservation is durable and safe to reuse, and any other launch
        // authority is stale.
        let replacement_already_reserved = operation.phase == crate::grant::GrantPhase::StartingNew
            && record.execution.authority.launch_generation.as_deref()
                == Some(operation.replacement_generation.as_str())
            && record.execution.authority.launch_policy.as_ref() == Some(&operation.desired_policy);
        if record.harness != operation.owner_harness
            || !(still_on_old_authority || replacement_already_reserved)
            || operation.resumable_session.as_deref() != record.session_id.as_deref()
            || record.session_id.as_deref().is_none_or(str::is_empty)
        {
            return;
        }
        if self
            .registry
            .with(|registry| {
                registry.set_launch_authority(
                    &operation.owner_id,
                    &operation.replacement_generation,
                    operation.desired_policy.clone(),
                )
            })
            .is_err()
        {
            return;
        }
        // This durable phase is written before the systemd call. If the daemon
        // exits on either side of the launch, recovery waits for registration
        // rather than starting a second process writing the transcript.
        if grants
            .expect("daemon grant store")
            .lock()
            .expect("grant store")
            .compare_and_set(
                operation_id,
                crate::grant::GrantPhase::StartingNew,
                crate::grant::GrantPhase::AwaitingRegistration,
                crate::grant::GrantTransitionEvidence::ReplacementMayHaveStarted,
            )
            .is_err()
        {
            return;
        }
        // A failed append must never be followed by the launch below: the
        // trace-failure path has just stopped (or tried to stop) this owner,
        // and a replacement would run with no trace.
        if let Err(stopped) =
            self.record_grant_phase(&owner_gate, operation_id, "awaiting-registration", None)
        {
            self.settle_grant_after_untraced_stop(
                &operation.owner_id,
                operation_id,
                crate::grant::GrantPhase::AwaitingRegistration,
                stopped,
            );
            return;
        }
        let spec = self.launch_spec_for(
            &operation.owner_id,
            &record.dir,
            operation.owner_harness,
            LaunchOptions {
                prompt: None,
                resume: Some(session_id),
                harness_model: record.harness_model,
                provider: record.provider,
                authority_generation: Some(operation.replacement_generation),
                authority_policy: Some(operation.desired_policy),
            },
        );
        if let Err(error) = self.launcher.launch(&spec) {
            tracing::warn!(operation_id, error = %error, "write-grant replacement launch outcome remains unknown");
            // The phase is unchanged, because for the grant the launch outcome
            // is still unknown. Only the reason is added, so the phone can tell
            // the operator what to do, and it is written only while the store
            // still holds that phase.
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&error)
                && self.grant_phase_is(operation_id, crate::grant::GrantPhase::AwaitingRegistration)
            {
                if let Err(stopped) = self.record_grant_phase(
                    &owner_gate,
                    operation_id,
                    "awaiting-registration",
                    Some(super::launch_refusal::SANDBOX),
                ) {
                    self.settle_grant_after_untraced_stop(
                        &operation.owner_id,
                        operation_id,
                        crate::grant::GrantPhase::AwaitingRegistration,
                        stopped,
                    );
                }
            }
        }
    }

    fn grant_phase_is(&self, operation_id: &str, phase: crate::grant::GrantPhase) -> bool {
        self.daemon()
            .ok()
            .map(DaemonParts::grants)
            .and_then(|store| Some(store.lock().ok()?.get(operation_id)?.phase == phase))
            .unwrap_or(false)
    }

    /// Appends a durable grant phase to the owner's trace. The worker holds
    /// the owner's lifecycle gate (`held`), so a failed append stops the owner
    /// under that gate. The error says whether the stop was confirmed, and the
    /// worker settles the grant accordingly.
    fn record_grant_phase(
        &self,
        held: &LocalClaim<'_>,
        operation_id: &str,
        phase: &str,
        reason: Option<&str>,
    ) -> Result<(), super::UntracedStop> {
        let owner_id = held.model_id();
        let mut record = serde_json::json!({
            "type":"tunel", "subtype":"write-grant-phase",
            "operation_id":operation_id, "phase":phase
        });
        if let Some(reason) = reason {
            record["reason"] = reason.into();
        }
        self.record_trace_claimed(held, record)
            .inspect_err(|stopped| {
                tracing::warn!(
                    owner_id,
                    operation_id,
                    phase,
                    ?stopped,
                    "write-grant phase could not be projected to the owner trace"
                );
            })
    }

    /// Settles a grant after a phase append failed and the owner was stopped
    /// because of it. A confirmed stop means no process of the owner remains,
    /// so the grant moves from its phase to failed and nothing is launched. An
    /// unconfirmed stop changes nothing: the operation stays in its phase for
    /// recovery, as after a crash in that phase, because a replacement must
    /// never start beside an owner that may still be running. A grant that is
    /// no longer in phase `from` is not moved.
    fn settle_grant_after_untraced_stop(
        &self,
        owner_id: &str,
        operation_id: &str,
        from: crate::grant::GrantPhase,
        stopped: super::UntracedStop,
    ) {
        if stopped != super::UntracedStop::Confirmed {
            return;
        }
        let Some(store) = self.daemon().ok().map(DaemonParts::grants) else {
            return;
        };
        let effect = store.lock().expect("grant store").compare_and_set(
            operation_id,
            from,
            crate::grant::GrantPhase::Failed,
            crate::grant::GrantTransitionEvidence::NoProcessesRemain,
        );
        if let Some(event) = effect.ok().and_then(|effect| effect.lifecycle_event()) {
            let _ = self
                .registry
                .with(|registry| registry.apply(owner_id, &event).map(|_| ()));
        }
    }

    fn schedule_grant_rollback(&self, operation_id: &str) {
        self.schedule_grant_worker(operation_id);
    }

    fn clone_for_worker(&self) -> Option<std::sync::Arc<Self>> {
        // `Cp` is always shared through an `Arc` while its inbound handlers
        // run, and `self_ref` holds the weak reference installed at
        // construction.
        self.self_ref.lock().ok()?.upgrade()
    }

    fn run_grant_rollback(&self, operation_id: &str) {
        let grants = self.daemon().ok().map(DaemonParts::grants);
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(operation_id, %error, "write-grant rollback launch refused by shared-slice admission");
                return;
            }
        };
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-start");
        let Some(operation) =
            grants.and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        if operation.phase != crate::grant::GrantPhase::RollingBack {
            return;
        }
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-before-gate");
        let gate = self.lifecycle.gate(&operation.owner_id);
        let owner_gate: LocalClaim<'_> = gate.lock();
        #[cfg(feature = "testing")]
        self.test_hooks.grant_gate("grant-worker-gate-acquired");
        let Some(operation) =
            grants.and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        if operation.phase != crate::grant::GrantPhase::RollingBack {
            return;
        }
        let record = match self
            .registry
            .with(|registry| Ok(registry.get(&operation.owner_id).cloned()))
        {
            Ok(Some(record)) => record,
            _ => return,
        };
        if operation.rollback_may_have_started {
            if matches!(
                self.launcher.liveness(&record.unit),
                crate::launcher::Liveness::Gone
            ) {
                let stopped = grants
                    .expect("daemon grant store")
                    .lock()
                    .expect("grant store")
                    .compare_and_set(
                        operation_id,
                        crate::grant::GrantPhase::RollingBack,
                        crate::grant::GrantPhase::Failed,
                        crate::grant::GrantTransitionEvidence::NoProcessesRemain,
                    );
                if let Ok(crate::grant::GrantTransitionEffect::ConfirmedStopped) = stopped {
                    let _ = self.registry.with(|registry| {
                        registry
                            .apply(
                                &operation.owner_id,
                                &crate::lifecycle::Event::ReconfigurationGone,
                            )
                            .map(|_| ())
                    });
                    // The phone's last record for this grant may say it is
                    // still rolling back, so a `failed` record is appended. No
                    // launch happened on this pass, so no reason is given.
                    // The grant is already failed, so if this append fails
                    // the settle below is refused as stale and moves
                    // nothing.
                    if let Err(stopped) =
                        self.record_grant_phase(&owner_gate, operation_id, "failed", None)
                    {
                        self.settle_grant_after_untraced_stop(
                            &operation.owner_id,
                            operation_id,
                            crate::grant::GrantPhase::RollingBack,
                            stopped,
                        );
                    }
                }
            }
            return;
        }
        if !operation.replacement_stopped {
            match self.stop_unit(&record.unit) {
                Ok(
                    crate::launcher::StopOutcome::Stopped | crate::launcher::StopOutcome::NotFound,
                ) => {}
                _ => return,
            }
            if grants
                .expect("daemon grant store")
                .lock()
                .expect("grant store")
                .compare_and_set(
                    operation_id,
                    crate::grant::GrantPhase::RollingBack,
                    crate::grant::GrantPhase::RollingBack,
                    crate::grant::GrantTransitionEvidence::ReplacementStopped,
                )
                .is_err()
            {
                return;
            }
        }
        let Some(session_id) = record.session_id.filter(|session| !session.is_empty()) else {
            return;
        };
        let generation = operation
            .rollback_generation
            .clone()
            .unwrap_or_else(super::new_authority_generation);
        let policy = match operation
            .effective_policy
            .with_resolved_sandbox(crate::grant::ResolvedSandbox::Unknown)
        {
            Ok(policy) => policy,
            Err(_) => return,
        };
        if self
            .registry
            .with(|registry| {
                registry.set_launch_authority(&operation.owner_id, &generation, policy.clone())
            })
            .is_err()
        {
            return;
        }
        if grants
            .expect("daemon grant store")
            .lock()
            .expect("grant store")
            .compare_and_set(
                operation_id,
                crate::grant::GrantPhase::RollingBack,
                crate::grant::GrantPhase::RollingBack,
                crate::grant::GrantTransitionEvidence::RollbackMayHaveStarted {
                    generation: generation.clone(),
                },
            )
            .is_err()
        {
            return;
        }
        let spec = self.launch_spec_for(
            &operation.owner_id,
            &record.dir,
            operation.owner_harness,
            LaunchOptions {
                prompt: None,
                resume: Some(session_id),
                harness_model: record.harness_model,
                provider: record.provider,
                authority_generation: Some(generation),
                authority_policy: Some(policy),
            },
        );
        if let Err(error) = self.launcher.launch(&spec) {
            let mut failed = false;
            if matches!(
                self.launcher.liveness(&record.unit),
                crate::launcher::Liveness::Gone
            ) {
                let stopped = grants
                    .expect("daemon grant store")
                    .lock()
                    .expect("grant store")
                    .compare_and_set(
                        operation_id,
                        crate::grant::GrantPhase::RollingBack,
                        crate::grant::GrantPhase::Failed,
                        crate::grant::GrantTransitionEvidence::NoProcessesRemain,
                    );
                if let Ok(crate::grant::GrantTransitionEffect::ConfirmedStopped) = stopped {
                    failed = true;
                    let _ = self.registry.with(|registry| {
                        registry
                            .apply(
                                &operation.owner_id,
                                &crate::lifecycle::Event::ReconfigurationGone,
                            )
                            .map(|_| ())
                    });
                }
            }
            tracing::warn!(operation_id, error = %error, "previous authority rollback launch did not complete");
            // An unusable sandbox is reported to the phone with the phase the
            // store now holds: `failed` when the transition above was made,
            // `rolling-back` when the grant is still in that phase. A grant in
            // any other phase gets no record, so no record names a phase the
            // grant has left.
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&error) {
                let phase = if failed {
                    Some("failed")
                } else if self.grant_phase_is(operation_id, crate::grant::GrantPhase::RollingBack) {
                    Some("rolling-back")
                } else {
                    None
                };
                if let Some(phase) = phase {
                    if let Err(stopped) = self.record_grant_phase(
                        &owner_gate,
                        operation_id,
                        phase,
                        Some(super::launch_refusal::SANDBOX),
                    ) {
                        self.settle_grant_after_untraced_stop(
                            &operation.owner_id,
                            operation_id,
                            crate::grant::GrantPhase::RollingBack,
                            stopped,
                        );
                    }
                }
            }
        }
    }

    /// Converts a signed allow into durable authority, only after the stored
    /// card's subtype and every live authority binding have been revalidated.
    /// It deliberately performs no launcher or shim I/O on the link reader
    /// thread.
    pub(crate) fn approve_write_grant(
        &self,
        model_id: &str,
        request_id: &str,
        operation_id: &str,
        decision: &str,
    ) -> &'static str {
        self.approve_write_grant_with_clock(model_id, request_id, operation_id, decision, || {
            now_ms()
        })
    }

    #[cfg(feature = "testing")]
    pub(crate) fn approve_write_grant_at_for_test(
        &self,
        model_id: &str,
        request_id: &str,
        operation_id: &str,
        decision: &str,
        before_gate: u64,
        after_gate: u64,
    ) -> &'static str {
        let mut readings = [before_gate, after_gate].into_iter();
        self.approve_write_grant_with_clock(model_id, request_id, operation_id, decision, || {
            readings.next().unwrap_or(after_gate)
        })
    }

    fn approve_write_grant_with_clock(
        &self,
        model_id: &str,
        request_id: &str,
        operation_id: &str,
        decision: &str,
        mut clock: impl FnMut() -> u64,
    ) -> &'static str {
        let Some((request, stored_operation_id, asked_at, binding)) =
            self.approvals.write_grant_request(model_id, request_id)
        else {
            return "stale";
        };
        if stored_operation_id != operation_id || request.request_id != request_id {
            return "invalid";
        }
        let now = clock();
        if now.saturating_sub(asked_at) >= super::APPROVAL_EXPIRY.as_millis() as u64 {
            if self
                .approvals
                .remove_write_grant_request(model_id, request_id, operation_id)
            {
                self.save_pending();
            }
            return "expired";
        }
        if decision == "decline" {
            if self
                .approvals
                .remove_write_grant_request(model_id, request_id, operation_id)
            {
                self.save_pending();
            }
            return "declined";
        }
        if decision != "allow" {
            return "invalid";
        }
        #[cfg(feature = "testing")]
        self.test_hooks
            .grant_gate("write-grant-approval-before-gate");
        let owner_gate = self.lifecycle.gate(model_id);
        let _owner_gate: LocalClaim<'_> = owner_gate.lock();
        let Some((current_request, current_operation_id, current_asked_at, current_binding)) =
            self.approvals.write_grant_request(model_id, request_id)
        else {
            return "stale";
        };
        if current_operation_id != stored_operation_id
            || current_asked_at != asked_at
            || current_binding != binding
            || current_request != request
            || current_operation_id != operation_id
        {
            return "stale";
        }
        if clock().saturating_sub(current_asked_at) >= super::APPROVAL_EXPIRY.as_millis() as u64 {
            if self
                .approvals
                .remove_write_grant_request(model_id, request_id, operation_id)
            {
                self.save_pending();
            }
            return "expired";
        }
        let Some(store) = self.daemon().ok().map(DaemonParts::grants) else {
            return "busy";
        };
        let home = &self.home;
        #[cfg(feature = "testing")]
        let hooks = &self.test_hooks;
        // SessionStarted can update the registry without the lifecycle gate.
        // Hold lifecycle → registry → grant store until durable admission.
        // Only a completed registry read can establish a stale binding.
        // Keep errors from the closure separate from a failed registry load.
        let admitted = self
            .registry
            .with(|registry| {
                let proof = match Self::revalidate_write_grant(
                    &_owner_gate,
                    registry,
                    home,
                    &current_request,
                    &current_binding,
                ) {
                    Ok(proof) => proof,
                    Err(reason) => return Ok(GrantAdmission::revalidation_error(&reason)),
                };
                #[cfg(feature = "testing")]
                hooks.grant_gate("write-grant-approval-after-revalidation");
                Ok(
                    match store
                        .lock()
                        .expect("grant store")
                        .request_revalidated(proof)
                    {
                        Ok(_) => GrantAdmission::Accepted,
                        Err(reason) => GrantAdmission::store_error(&reason),
                    },
                )
            })
            .unwrap_or(GrantAdmission::Busy("registry-unavailable"));
        let refusal = match admitted {
            GrantAdmission::Accepted => None,
            GrantAdmission::Busy(cause) => Some(("busy", cause)),
            GrantAdmission::Invalid => Some(("invalid", "store-refused")),
            GrantAdmission::Stale => {
                tracing::info!(
                    model_id,
                    operation_id,
                    cause = "revalidation-failed",
                    "write-grant approval became stale"
                );
                if self
                    .approvals
                    .remove_write_grant_request(model_id, request_id, operation_id)
                {
                    self.save_pending();
                }
                return "stale";
            }
        };
        if let Some((result, cause)) = refusal {
            tracing::warn!(
                model_id,
                operation_id,
                result,
                cause,
                "write-grant admission refused"
            );
            // A decline or expiry can win while storage is busy. Never
            // reopen that offer, or remove a newer one for the same path.
            let Some((_, id, stamp, live)) =
                self.approvals.write_grant_request(model_id, request_id)
            else {
                return "stale";
            };
            if id != operation_id || stamp != current_asked_at || live != current_binding {
                return "stale";
            }
            if clock().saturating_sub(stamp) < super::APPROVAL_EXPIRY.as_millis() as u64 {
                return result;
            }
            if self
                .approvals
                .remove_write_grant_request(model_id, request_id, operation_id)
            {
                self.save_pending();
            }
            return "expired";
        }
        #[cfg(feature = "testing")]
        self.test_hooks
            .grant_gate("write-grant-approval-operation-inserted");
        // The GrantStore's `ApprovedDesired` is written first. A crash before
        // this mirror removal leaves a signed answer that can be replayed
        // idempotently, never a pending card that looks approved but has no
        // authority record.
        if self
            .approvals
            .remove_write_grant_request(model_id, request_id, operation_id)
        {
            self.save_pending();
        }
        drop(_owner_gate);
        "pending"
    }

    fn revalidate_write_grant<'a>(
        claim: &'a LocalClaim<'a>,
        registry: &'a Registry,
        home: &std::path::Path,
        request: &ApprovalRequest,
        binding: &crate::pending::PendingWriteGrant,
    ) -> anyhow::Result<RevalidatedGrant<'a>> {
        let model_id = claim.model_id();
        let crate::approval::ApprovalCard::WriteGrant {
            operation_id,
            owner_id,
            owner_generation,
            reason: _,
            requested_root,
            effective_revision,
            desired_revision,
            approved_readonly_pins,
            permanent_exclusions,
            warnings,
            harness,
            resumable_session,
            ..
        } = &request.card
        else {
            anyhow::bail!("stored approval card has the wrong subtype");
        };
        if request.request_id.is_empty()
            || binding.owner_id != model_id
            || binding.operation_id != *operation_id
            || binding.owner_id != *owner_id
            || binding.owner_generation != *owner_generation
            || binding.requested_root.to_string_lossy() != *requested_root
            || binding.effective_revision != *effective_revision
            || binding.desired_revision != *desired_revision
            || binding
                .approved_readonly_pins
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                != *approved_readonly_pins
            || binding
                .permanent_exclusions
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                != *permanent_exclusions
            || binding.warnings != *warnings
            || binding.harness != *harness
            || binding.resumable_session != *resumable_session
        {
            anyhow::bail!("stored owner or request id does not match the authenticated target");
        }
        let row = registry
            .get(model_id)
            .ok_or_else(|| anyhow::anyhow!("grant owner no longer exists"))?;
        if row.state != ResidentState::Running
            || row.execution.kind != proto::payload::ExecutionKind::Independent
            || row.execution.execution_owner_id != model_id
            || row.execution.authority_owner_id != model_id
            || row.harness != binding.harness
            || row.session_id.as_deref() != Some(binding.resumable_session.as_str())
            || row.execution.authority.effective_generation.as_deref()
                != Some(binding.owner_generation.as_str())
            || !row.execution.authority.can_delegate()
        {
            anyhow::bail!(
                "owner generation, execution, harness, authority, state, or session changed"
            );
        }
        let current = row
            .execution
            .authority
            .effective
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("effective authority is no longer known"))?;
        if current.revision != binding.effective_revision {
            anyhow::bail!("effective revision changed");
        }
        let path = crate::grant::canonical_path(&binding.requested_root)?;
        if path != binding.requested_root {
            anyhow::bail!("requested root no longer canonicalizes to the approved path");
        }
        let workspaces = crate::grant::classification_workspaces(
            model_id,
            registry
                .list()
                .into_iter()
                .map(|record| crate::grant::RegisteredWorkspace {
                    resident_id: record.model_id.clone(),
                    root: record.dir.clone(),
                }),
        );
        let classification = current.classify_grant_root(&path, home, &workspaces)?;
        if classification.already_authorized
            || classification.refusal.is_some()
            || classification
                .readonly_pins
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                != binding
                    .approved_readonly_pins
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            || classification.warnings != binding.warnings
            || current
                .permanent_exclusions
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                != binding
                    .permanent_exclusions
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
        {
            anyhow::bail!("classifier result or approved exclusions changed");
        }
        let mut operation = crate::grant::GrantOperation::new(
            model_id.to_owned(),
            binding.owner_generation.clone(),
            path,
            current.revision.clone(),
            current.clone(),
            binding.approved_readonly_pins.clone(),
            binding.harness,
            super::new_authority_generation(),
        )?;
        operation.resumable_session = Some(binding.resumable_session.clone());
        if operation.id != binding.operation_id
            || operation.desired_revision != binding.desired_revision
        {
            anyhow::bail!("the approved operation or desired revision no longer matches");
        }
        Ok(RevalidatedGrant {
            claim,
            owner: row,
            operation,
        })
    }

    /// Counts how many requests each resident is blocked on. Read-only, and
    /// takes only the in-memory map's lock, never `pending_lock` or the
    /// mirror's file lock. That makes it a probe for whether other code holds
    /// `pending` across a call it must not: the deadlock regression test in
    /// `tests/approval.rs` uses it to check the constraint stated on
    /// `Approvals`.
    #[cfg(feature = "testing")]
    pub(crate) fn pending_approval_counts(&self) -> HashMap<String, usize> {
        self.approvals.pending_approval_counts()
    }

    /// Moves every pending request's stamp into the past by `by`, so a test
    /// can exercise an expiry without waiting for it.
    #[cfg(feature = "testing")]
    pub(crate) fn age_pending_approvals(&self, by: Duration) {
        {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            for entry in pending.values_mut() {
                entry.asked_at = entry.asked_at.saturating_sub(by.as_millis() as u64);
            }
        }
        self.save_pending();
    }

    /// Mirrors the pending set to disk, so a control-plane restart does not
    /// leave a blocked harness with a request nothing can answer.
    ///
    /// The file lock is taken *before* the map is read, and the map's lock is
    /// released before anything is written. With two concurrent savers, the
    /// second to take the file lock copies the map after the first has
    /// written, so the file ends up holding the later state. The ordering also
    /// keeps the map's lock from being held during file work.
    ///
    /// Best effort by design. A request held in memory but not on disk can
    /// still be answered from the phone and still expires. Failing the
    /// operation that produced it would instead turn an unwritable mirror into
    /// a resident that cannot be answered at all.
    pub(super) fn save_pending(&self) {
        let _ = self.save_pending_checked();
    }

    pub(super) fn save_pending_checked(&self) -> anyhow::Result<()> {
        // Every process, a one-shot CLI included, reads the mirror when it is
        // constructed, but only the daemon accepts new requests, so only the
        // daemon's copy is current. A CLI's copy is a snapshot that goes out of
        // date immediately, and writing it back would erase every request the
        // daemon has accepted since. The reverse loss does not occur: a resident
        // a CLI kills is recorded in the registry, and the daemon's reload
        // filter reads that.
        if self.daemon().is_err() {
            anyhow::bail!("pending approvals are not durable outside the daemon");
        }
        let path = crate::pending::path_beside(&self.cfg.registry_path);
        let saved = (|| -> anyhow::Result<()> {
            let _guard = self.approvals.pending_lock.lock().expect("pending lock");
            let mut store = crate::pending::PendingStore::load_or_create(&path)?;
            let snapshot = {
                let pending = self.approvals.pending.lock().expect("pending approvals");
                let mut records: Vec<crate::pending::PendingRecord> = pending
                    .iter()
                    .map(
                        |((model_id, request_id), entry)| crate::pending::PendingRecord {
                            model_id: model_id.clone(),
                            request_id: request_id.clone(),
                            asked_at: entry.asked_at,
                            request: entry.request.clone(),
                            target_kind: entry.target_kind,
                            operation_id: entry.operation_id.clone(),
                            write_grant: entry.write_grant.clone(),
                        },
                    )
                    .collect();
                // A map has no order. Sorting keeps the file identical across
                // saves of the same set, so two saves can be compared and a
                // diff of the file is readable.
                records.sort_by(|a, b| {
                    (&a.model_id, &a.request_id).cmp(&(&b.model_id, &b.request_id))
                });
                records
            };
            store.replace(snapshot)
        })();
        saved
    }

    /// Stores a question a resident is blocked on, records it in the
    /// transcript, and sends a push notification to the devices subscribed to
    /// this session.
    ///
    /// The pending entry is inserted before the record and removed if the
    /// record cannot be stored, so the phone is never shown a card that is
    /// absent from this map.
    pub(crate) fn on_approval_requested(
        &self,
        model_id: String,
        request: ApprovalRequest,
    ) -> anyhow::Result<()> {
        let key = (model_id.clone(), request.request_id.clone());
        let record = request_record(&request);
        let input = request.input.clone();
        let collision = {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            if pending
                .get(&key)
                .is_some_and(|entry| entry.target_kind == ApprovalTargetKind::WriteGrant)
            {
                true
            } else {
                pending.insert(
                    key.clone(),
                    PendingApproval {
                        request,
                        asked_at: now_ms(),
                        target_kind: ApprovalTargetKind::HarnessPermission,
                        operation_id: None,
                        write_grant: None,
                    },
                );
                false
            }
        };
        if collision {
            // Harness requests and phone write-grant cards share one request id
            // namespace, and the target subtype, not the id, decides which
            // answer applies. The grant card is kept intact and only the
            // colliding harness request is answered `Expired`.
            let _ = self.shims.send(
                &model_id,
                &CpToShim::ApprovalDecided {
                    request_id: key.1,
                    decision: Decision::Expired,
                    input,
                },
            );
            return Ok(());
        }
        // Saved before the operator is notified, for the same reason the
        // entry precedes the record: after a restart, every card the phone has
        // been shown must still be answerable.
        self.save_pending();
        // Through `record_trace`, not a separate publish: the card belongs in
        // the transcript in the order the harness produced it, and the store
        // replays it to a phone that reconnects. `record_trace` is also the
        // path that stops a resident whose trace cannot be stored.
        if let Err(err) = self.record_trace(&model_id, record) {
            self.approvals
                .pending
                .lock()
                .expect("pending approvals")
                .remove(&key);
            self.save_pending();
            // A request that cannot be shown to anyone is answered rather than
            // left in the harness's stdin queue. By this point `record_trace`
            // has already tried to stop the unit, because a resident without a
            // trace must not keep running. In production this answer usually
            // goes to a process being killed and takes effect only when that
            // stop could not be confirmed, which is exactly the case where the
            // harness is still running.
            //
            // `Expired` and not `Declined`: no answer will arrive and the
            // operator has refused nothing, which the expiry message states
            // and the declined message does not.
            let answer = CpToShim::ApprovalDecided {
                request_id: key.1.clone(),
                decision: Decision::Expired,
                input,
            };
            if let ShimWrite::Failed(err) = self.shims.send(&model_id, &answer) {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "an unrecordable approval request could not be answered either; \
                     its resident may be blocked until the shim closes"
                );
            }
            return Err(err);
        }
        self.notify(Some(&model_id), proto::push::PushKind::ApprovalRequested);
        // Published now, not on the next heartbeat, so the map's pending count
        // includes a card the transcript already shows.
        self.publish_models_now();
        Ok(())
    }

    /// Persists and projects a phone-authorized write-grant card. Its target
    /// subtype and operation binding are saved before the phone is shown the
    /// card, so a harness permission answer with the same request id cannot
    /// consume it.
    pub(crate) fn on_write_grant_requested(
        &self,
        model_id: String,
        operation_id: String,
        binding: crate::pending::PendingWriteGrant,
        request: ApprovalRequest,
    ) -> anyhow::Result<bool> {
        let key = (model_id.clone(), request.request_id.clone());
        {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            if let Some(existing) = pending.get(&key) {
                if existing.target_kind != ApprovalTargetKind::WriteGrant
                    || existing.operation_id.as_deref() != Some(operation_id.as_str())
                    || existing.write_grant.as_ref() != Some(&binding)
                    || existing.request != request
                {
                    anyhow::bail!(
                        "write-grant request id collides with different pending authority"
                    );
                }
                return Ok(false);
            }
            let write_grant_count = pending
                .values()
                .filter(|entry| entry.target_kind == ApprovalTargetKind::WriteGrant)
                .count();
            if write_grant_count >= super::MAX_PENDING_WRITE_GRANTS {
                return Err(anyhow::Error::new(PendingWriteGrantCapacity));
            }
            pending.insert(
                key.clone(),
                PendingApproval {
                    request: request.clone(),
                    asked_at: now_ms(),
                    target_kind: ApprovalTargetKind::WriteGrant,
                    operation_id: Some(operation_id),
                    write_grant: Some(binding),
                },
            );
        }
        if let Err(err) = self.save_pending_checked() {
            self.approvals
                .pending
                .lock()
                .expect("pending approvals")
                .remove(&key);
            tracing::warn!(error = %err, "write-grant card could not be durably saved");
            return Err(err);
        }
        if let Err(err) = self.record_trace(&model_id, request_record(&request)) {
            self.approvals
                .pending
                .lock()
                .expect("pending approvals")
                .remove(&key);
            self.save_pending();
            return Err(err);
        }
        self.notify(Some(&model_id), proto::push::PushKind::ApprovalRequested);
        self.publish_models_now();
        Ok(true)
    }

    /// Answers a pending request, reporting whether it was answered.
    ///
    /// Removing the entry under the lock makes a second tap a no-op. On a slow
    /// link the operator may press twice, and the second press must not write
    /// a second control response to a harness that has already continued.
    ///
    /// The decision is sent to the shim *before* the outcome is recorded, and a
    /// device's decision that was not delivered goes back into the pending
    /// set. Recording first, then writing and logging a failure, would leave a
    /// harness blocked on a dropped control response, with no pending entry
    /// for the sweep to expire, while the transcript says it was answered. A
    /// socket write that timed out and a shim that is not registered are not
    /// evidence that the harness is gone: the first is a slow reader, the
    /// second a shim between connections. Once put back, the request can be
    /// answered by another tap, and the sweep expires it if none comes. The
    /// cost is that the record is appended just after the harness was
    /// unblocked rather than just before, so a very fast tool could append a
    /// record between the two.
    ///
    /// `by` decides what a failed write means (see [`Answered`]). An expiry
    /// is never put back, because no later attempt will follow it.
    pub(crate) fn resolve_approval(
        &self,
        model_id: &str,
        request_id: &str,
        decision: Decision,
        by: Answered,
    ) -> Resolution {
        let key = (model_id.to_string(), request_id.to_string());
        let pending = {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            if pending
                .get(&key)
                .is_some_and(|entry| entry.target_kind != ApprovalTargetKind::HarnessPermission)
            {
                return Resolution::NotPending;
            }
            pending.remove(&key)
        };
        let Some(pending) = pending else {
            return Resolution::NotPending;
        };
        self.save_pending();
        let record = resolved_record(&pending.request, &decision);
        let answer = CpToShim::ApprovalDecided {
            request_id: request_id.to_string(),
            decision,
            input: pending.request.input.clone(),
        };
        let delivery = self.shims.send(model_id, &answer);
        let reached = match &delivery {
            ShimWrite::Sent => true,
            ShimWrite::NotConnected | ShimWrite::Failed(_) => false,
        };
        if !reached && by == Answered::ByDevice {
            // Put back with its original stamp, so `APPROVAL_EXPIRY` counts
            // from when the resident asked, not from this attempt.
            // `or_insert` rather than a plain insert: a request that arrived
            // under this id while the write was blocking is newer than the
            // removed one and must not be overwritten by it.
            self.approvals
                .pending
                .lock()
                .expect("pending approvals")
                .entry(key)
                .or_insert(pending);
            self.save_pending();
            match delivery {
                ShimWrite::Failed(err) => tracing::warn!(
                    model_id,
                    request_id,
                    error = %err,
                    "an approval decision did not reach its resident; the request is pending \
                     again, so it can be answered once more and expires if it is not"
                ),
                _ => tracing::info!(
                    model_id,
                    request_id,
                    "an approval decision arrived while no shim was registered for its \
                     resident; the request is pending again, so it can be answered once the \
                     shim is back and expires if it never is"
                ),
            }
            return Resolution::NotDelivered;
        }
        if !reached {
            tracing::warn!(
                model_id,
                request_id,
                "an expiry could not be written to its resident; the request was released \
                 anyway, so nothing here holds it, but a harness still running is blocked"
            );
        }
        // Recorded only after the answer was sent, so the transcript never
        // records a *decision* the harness did not receive: the branch above
        // returns before this for every undelivered device decision. An expiry
        // reaches here whether or not it was delivered, because the window has
        // run out either way. A card removed from the pending set without a
        // record would keep showing the operator controls that no longer do
        // anything.
        if let Err(err) = self.record_trace(model_id, record) {
            tracing::warn!(
                model_id,
                request_id,
                error = %err,
                "an answered approval could not be recorded in the trace"
            );
        }
        // Published now, not on the next heartbeat, so the row's pending count
        // drops as soon as the resident is no longer blocked.
        self.publish_models_now();
        Resolution::Resolved
    }

    /// Runs on a worker thread rather than the tunnel reader: the write to the
    /// harness is bounded but not instant, and a harness that has stopped
    /// reading blocks it for the whole write timeout.
    ///
    /// Two inputs are not decisions and share one outcome: an unknown decision
    /// word, and an answer with no text. Both leave the request pending and are
    /// acknowledged `invalid`. Only the log distinguishes them, because a
    /// second `invalid` path would be a second place where the pending set and
    /// the acknowledgement could disagree.
    pub(super) fn decide_and_ack(
        &self,
        model_id: String,
        request_id: String,
        nonce: String,
        answer: DeviceAnswer,
    ) {
        let DeviceAnswer {
            word,
            reply,
            note,
            offered,
        } = answer;
        // A whitespace-only note counts as absent, and an absent note and an
        // empty one mean the same. Normalised once here because the code below
        // checks twice for a note: in the guard that decides whether this is a
        // decision, and in the decision itself.
        let note = note.filter(|n| !n.trim().is_empty());
        let decision = match word.as_str() {
            "allow" => Some(Decision::Allow {
                suggestion: offered
                    .and_then(|offered| self.offered_suggestion(&model_id, &request_id, &offered)),
            }),
            "decline" => Some(Decision::Declined),
            // A note alone is a decision. When every question offers options, a note must
            // allow rejecting all options and proposing an alternative without selecting
            // an unintended option. Each harness adapter checks the empty reply rather
            // than receiving a placeholder answer: the deny message says the questions
            // went unanswered, and the Codex response omits entries for questions with no
            // option chosen.
            "answer" if !reply.trim().is_empty() || note.is_some() => {
                Some(Decision::Answer { reply, note })
            }
            // The remaining case is a card answered with no reply and no note,
            // which is still refused. It would reach the model as a deny
            // message with only its prefix, giving no information. It is a
            // malfunction, not a decision: sent as a refusal the operator never
            // made, it would act as an instruction, and the model would stop
            // work nobody told it to stop. The expiry makes the same
            // distinction between no answer and a refusal.
            //
            // An absent `reply` arrives as an empty string and is refused
            // together with it, since neither carries any text to the model.
            "answer" => {
                tracing::warn!(
                    model_id,
                    request_id,
                    "a device answered a request with nothing in the answer; the request is \
                     still pending, and the resident was told nothing rather than told no"
                );
                None
            }
            other => {
                tracing::warn!(
                    model_id,
                    request_id,
                    decision = other,
                    "a device asked for a decision this control plane does not know; \
                     the request is still pending"
                );
                None
            }
        };
        // Left pending on purpose: the input was not a decision, and the
        // operator must still be able to make one. The `invalid` ack tells the
        // phone so, and the phone does not treat the card as answered.
        let Some(decision) = decision else {
            self.publish_approval_ack(&model_id, &request_id, &nonce, "invalid");
            return;
        };
        let result =
            match self.resolve_approval(&model_id, &request_id, decision, Answered::ByDevice) {
                Resolution::Resolved => "resolved",
                Resolution::NotPending => "stale",
                Resolution::NotDelivered => "undelivered",
            };
        self.publish_approval_ack(&model_id, &request_id, &nonce, result);
    }

    /// The stored offer equal to the one the device returned, if the request
    /// made that offer.
    ///
    /// The harness receives its own stored object, never the device's copy,
    /// so a "don't ask again" rule is exactly the one the harness offered. For
    /// any other value this returns `None` and the allow proceeds without a
    /// rule, because writing a rule the harness never offered would let the
    /// tunnel set permission policy.
    fn offered_suggestion(
        &self,
        model_id: &str,
        request_id: &str,
        offered: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let (held, found) = {
            let pending = self.approvals.pending.lock().expect("pending approvals");
            let entry = pending.get(&(model_id.to_string(), request_id.to_string()));
            let found = entry
                .and_then(|entry| entry.request.suggestions.iter().find(|s| *s == offered))
                .cloned();
            (entry.is_some(), found)
        };
        // The two `None` cases are logged differently on purpose. No entry is
        // the ordinary case (a second tap on an answered card, or an expired
        // request), and `resolve_approval` reports it as stale, so a warning
        // there would send someone looking for a fault that does not exist. An
        // entry that never made this offer is worth a warning: the device sent
        // a rule that did not come from the harness.
        match (held, &found) {
            (true, None) => tracing::warn!(
                model_id,
                request_id,
                "a device returned an offer this request never made; the decision carries no rule"
            ),
            (false, _) => tracing::debug!(
                model_id,
                request_id,
                "an offer arrived for a request nothing is holding; there is nothing left to \
                 decide and the decision itself is about to be refused as stale"
            ),
            (true, Some(_)) => {}
        }
        found
    }

    /// The body is built from [`ApprovalAck`] rather than a JSON literal, so
    /// the wire shape is defined in one place that both the Rust and the
    /// TypeScript code are written against. A field renamed or dropped here
    /// fails to compile instead of reaching the phone as a card that never
    /// closes.
    ///
    /// The complete `result` vocabulary and the next step for each word. The
    /// app renders its card according to this table:
    ///
    /// | `result` | means | retry? |
    /// | --- | --- | --- |
    /// | `resolved` | no longer pending, recorded in the transcript: the harness received it, or no shim was registered | nothing left to do |
    /// | `stale` | no such pending request: already answered, expired, or its resident is gone | no, the card should stop offering controls |
    /// | `undelivered` | the harness did not accept it, still pending | yes, the same tap retries |
    /// | `busy` | too many inbound frames at once, nothing was attempted | yes |
    /// | `invalid` | the decision word is unknown to this control plane, or the answer was empty, still pending | not by the operator, the sender is at fault |
    ///
    /// `stale` and `undelivered` need care: both are failures with opposite
    /// meanings. `stale` means the request can no longer be answered,
    /// `undelivered` that the harness did not accept the answer and another
    /// tap will retry. `resolved` is not a receipt from the harness (see
    /// [`Resolution`] for why an absent shim resolves rather than fails).
    ///
    /// The ack names the request as well as the nonce, because a phone can
    /// show several cards for one session at once. A payload signed for any
    /// other action gets no ack at all: it is not an approval response, so
    /// there is no request for an ack to name, and the `forget` arm refuses
    /// such a payload the same way.
    pub(super) fn publish_approval_ack(
        &self,
        model_id: &str,
        request_id: &str,
        nonce: &str,
        result: &str,
    ) {
        if let Err(err) = self.publish(super::frame(
            "control",
            Some(model_id),
            APPROVAL_ACK,
            ApprovalAck {
                model_id: model_id.to_string(),
                request_id: request_id.to_string(),
                nonce: nonce.to_string(),
                result: result.to_string(),
            }
            .to_body(),
        )) {
            tracing::warn!(
                model_id,
                request_id,
                error = %err,
                "an approval decision could not be acked"
            );
        }
    }

    /// Answers for every request older than [`super::APPROVAL_EXPIRY`].
    ///
    /// The keys are collected under the lock and resolved outside it, because
    /// resolving writes the trace store and a shim socket, and neither may
    /// happen while the pending map is locked.
    ///
    /// Resolved as [`Answered::ByExpiry`], which releases the entry whatever
    /// the write's result. No retry follows: an undelivered decision is put
    /// back for the operator's next tap, but an expiry put back would be found,
    /// resolved and put back again by every later sweep for as long as the
    /// daemon runs.
    pub(crate) fn sweep_expired_approvals(&self) {
        let expired: Vec<(String, String, ApprovalTargetKind, Option<String>)> = {
            let pending = self.approvals.pending.lock().expect("pending approvals");
            let deadline = super::APPROVAL_EXPIRY.as_millis() as u64;
            pending
                .iter()
                .filter(|(_, p)| now_ms().saturating_sub(p.asked_at) >= deadline)
                .map(|(key, pending)| {
                    (
                        key.0.clone(),
                        key.1.clone(),
                        pending.target_kind,
                        pending.operation_id.clone(),
                    )
                })
                .collect()
        };
        for (model_id, request_id, target_kind, operation_id) in expired {
            if target_kind == ApprovalTargetKind::WriteGrant {
                if let Some(operation_id) = operation_id {
                    if self.approvals.remove_write_grant_request(
                        &model_id,
                        &request_id,
                        &operation_id,
                    ) {
                        self.save_pending();
                        let _ = self.record_trace(
                            &model_id,
                            serde_json::json!({
                                "type":"tunel", "subtype":"write-grant-outcome",
                                "operation_id":operation_id, "outcome":"expired",
                                "reason":"no answer arrived; the operator has not declined"
                            }),
                        );
                    }
                }
                continue;
            }
            if self.resolve_approval(
                &model_id,
                &request_id,
                Decision::Expired,
                Answered::ByExpiry,
            ) == Resolution::Resolved
            {
                tracing::info!(
                    model_id,
                    request_id,
                    "an approval request went unanswered for its whole window; the resident was \
                     told the operator is away rather than that it was refused"
                );
            }
        }
    }

    /// Releases a request the harness itself took back.
    ///
    /// A harness can abandon a question it asked: when a turn ends or is
    /// interrupted, the request it was blocked on no longer exists. Otherwise
    /// a request is resolved only by a device's tap, the `APPROVAL_EXPIRY`
    /// sweep or the resident's death, so without this the card would stay on
    /// the phone asking about finished work, and a tap on it would address a
    /// request that no longer exists.
    ///
    /// Three things it deliberately does not do:
    ///
    /// - **Nothing is written back to the harness.** The withdrawal came from
    ///   the harness, and a control response to a request it has already
    ///   dropped would be a second answer to a question that no longer exists.
    /// - **Nothing happens for a request that is not held.** The same
    ///   withdrawal can arrive twice, once for the request and once when a turn
    ///   ends, and a second record would add a second card to the transcript
    ///   for a question asked once.
    /// - **The outcome word is `withdrawn`.** `expired` would tell the operator
    ///   they missed a question when there was nothing for them to answer (see
    ///   [`Outcome`]).
    ///
    /// The mirror is written as well as the map. Held requests are durable and
    /// restored after a restart on purpose, so an outage does not answer on
    /// the operator's behalf, and a withdrawal that cleared only memory would
    /// bring the card back on the next restart.
    pub fn withdraw_approval(&self, model_id: &str, request_id: &str) {
        let key = (model_id.to_string(), request_id.to_string());
        let removed = {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            if pending
                .get(&key)
                .is_some_and(|entry| entry.target_kind != ApprovalTargetKind::HarnessPermission)
            {
                return;
            }
            pending.remove(&key).is_some()
        };
        if !removed {
            return;
        }
        self.save_pending();
        // Through `record_trace`, like the question itself: the card is drawn
        // from the transcript and replayed from the store to a phone that
        // reconnects, so removing the pending entry alone would change nothing
        // the operator sees.
        if let Err(err) = self.record_trace(model_id, withdrawn_record(request_id)) {
            tracing::warn!(
                model_id,
                request_id,
                error = %err,
                "a withdrawn approval request could not be recorded in the trace; \
                 its card keeps its controls until the resident's state withdraws them"
            );
        }
        tracing::info!(
            model_id,
            request_id,
            "the harness took back a question it had put to the operator; the card was \
             cleared without an answer, because none was given"
        );
        // Published now, not on the next heartbeat, so the row's pending count
        // drops as soon as the resident is no longer blocked.
        self.publish_models_now();
    }

    /// Drops every pending request of a resident confirmed down.
    ///
    /// No record is written, unlike the expiry sweep, which writes one for
    /// every request it releases. That record has one purpose: to stop the
    /// phone showing Allow and Decline on a card whose request no longer
    /// exists. The sweep releases requests of a resident that is still up,
    /// where `canDecide` would keep offering those controls, so it must append
    /// a record. Here the resident is confirmed down and its state already
    /// hides the controls, and a record would be wrong: after a removal it
    /// would recreate the trace file the removal deleted, and after any other
    /// confirmed death it would say the operator was asked about something
    /// that was no longer a question.
    pub(crate) fn drop_pending_approvals(&self, model_id: &str) {
        let dropped = self.release_pending(model_id, |_| true);
        if dropped > 0 {
            tracing::info!(
                model_id,
                dropped,
                "a resident ended while it was waiting on the operator; its questions went with it"
            );
        }
    }

    /// Drops the pending requests that were asked *before* the resident's
    /// current state was written, for a resident relaunched as a new harness
    /// process.
    ///
    /// This releases the requests left by a relaunch. `tunel-cp stop
    /// --interrupt` runs in a one-shot CLI, declares its restart, kills, and
    /// starts a new harness that has none of the old request ids. The daemon
    /// does not observe that kill. The old connection's close may never reach
    /// `announce_lost_resident` (the replacement can register first, and then
    /// the close no longer belongs to that resident), and when it does, the
    /// record reads `Starting`, which is as often a launch in progress as a
    /// kill.
    ///
    /// The pair `(state, state_since)` distinguishes those cases, and it is
    /// read when the *new* harness sends its first message, an event no
    /// relaunch can skip. A question can only have been asked against a
    /// `Running` record, because `serve_shim` promotes the record on any
    /// harness message before handling it, so the promotion always precedes
    /// the request. The only events that write `Starting` over a record that
    /// could hold questions are a restart declaration and a relaunch after a
    /// confirmed death, and both end the harness that asked. So a question
    /// stamped earlier than the state being left belonged to that harness. A
    /// question stamped later was asked under the state now ending and still
    /// belongs to the current harness, which keeps an ordinary shim reconnect,
    /// and a request restored across a control-plane restart, from being
    /// dropped here.
    ///
    /// **Called only for a record leaving `Starting`**, and that restriction
    /// follows from the argument above: `HarnessSpoke` moves five states to
    /// `Running`, and the reasoning holds for exactly one of them. In each of
    /// the other four the harness on the new connection may be the one that
    /// asked:
    ///
    /// - `Unreachable` is written when a shim closed and the launcher would not
    ///   confirm the unit dead, and `announce_lost_resident` deliberately
    ///   releases nothing there, because the harness may still be blocked and
    ///   reachable once it reconnects. That reconnection is this event, so
    ///   releasing here would drop the questions at the reconnection they were
    ///   kept for.
    /// - `HandingOff` is an unconfirmed kill in progress. A kill that fails
    ///   puts the record back to `Running` with its harness alive and still
    ///   blocked on its own question.
    /// - `HandedOff` and `Stopped` are confirmed down, and the confirmed death
    ///   already released the resident's requests. Nothing is left to release,
    ///   and a later harness message does not make any remaining request safe
    ///   to drop.
    pub(super) fn drop_pending_approvals_asked_before(&self, model_id: &str, stamped: u64) {
        let dropped = self.release_pending(model_id, |entry| entry.asked_at < stamped);
        if dropped > 0 {
            tracing::info!(
                model_id,
                dropped,
                "a resident came back as a new harness; the questions the old one was blocked \
                 on went with it, and no answer was recorded for them because none was given"
            );
        }
    }

    /// Drops every pending request of `model_id` for which `dead` returns
    /// true, mirrors the result, and returns how many were dropped. Logs
    /// nothing, because each caller logs what its own removal means.
    fn release_pending(&self, model_id: &str, dead: impl Fn(&PendingApproval) -> bool) -> usize {
        let dropped = {
            let mut pending = self.approvals.pending.lock().expect("pending approvals");
            let before = pending.len();
            pending.retain(|(model, _), entry| model != model_id || !dead(entry));
            before - pending.len()
        };
        if dropped > 0 {
            self.save_pending();
        }
        dropped
    }
}

/// The `type` value of every record written here, which distinguishes a
/// record written by the tunnel from one the harness produced.
const TUNEL: &str = "tunel";

/// The question put to the operator, as the record from which the phone draws
/// the card.
///
/// Serialized from a type rather than assembled field by field, so the names
/// the app reads are declared once. Every field has a fixed type except
/// `suggestions`, which is unparsed JSON because the harness's offers must be
/// returned unchanged (see the field).
#[derive(Serialize)]
struct RequestRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    subtype: &'static str,
    request_id: &'a str,
    tool_name: &'a str,
    display_name: &'a str,
    /// Null rather than absent when the harness gave none, the shape the app
    /// expects.
    description: Option<&'a str>,
    reason: Option<&'a str>,
    card: &'a crate::approval::ApprovalCard,
    /// The harness's own "don't ask again" offers, sent to the device and
    /// returned unchanged. Deliberately unparsed JSON: an allow applies an
    /// offer only when the device returns one equal to it in full, so any
    /// parsing here would have to be reproduced exactly by that comparison. A
    /// normalised offer would no longer match, and its "don't ask again" would
    /// silently write no rule.
    suggestions: &'a [serde_json::Value],
}

/// The resolution of a request. The store is append-only and the view merges
/// the request and resolution records, so an answer is a new record rather
/// than an edit of the first.
///
/// The optional fields are absent rather than null when they do not apply.
/// Declines and expiries are read by a person, and an expiry with an empty
/// `reply` next to a decline would suggest they are the same kind of answer.
/// They are not: an expiry means the operator was away, a decline means the
/// operator said no.
#[derive(Serialize)]
struct ResolvedRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    subtype: &'static str,
    request_id: &'a str,
    outcome: Outcome,
    /// Only an answer sends text back to the model, so only an answer records
    /// that text.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<&'a str>,
    /// Whether the harness's own offer was sent with the allow. An offer the
    /// request never made is dropped before this point, and the transcript
    /// shows that it was not applied, so the operator does not assume a rule
    /// was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion_applied: Option<bool>,
    /// Set only when text was given and the question it answers was marked
    /// secret. This record is persisted to the trace store and broadcast to
    /// every enrolled device, so writing a secret answer here would expose it.
    /// The flag tells the operator that the typed answer reached the model and
    /// is deliberately not shown. Absent when nothing was withheld, including
    /// on a decline or an expiry of a secret question: neither carries text,
    /// and reporting a withheld answer for one would claim the operator typed
    /// something they did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    answer_withheld: Option<bool>,
    /// The operator's text about the card as a whole, if any. Written even on
    /// a card whose answer is withheld (see `resolved_record` for why).
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
}

/// The outcome words of a resolution, as a closed set: the phone closes the
/// card on one of them, and a word the app does not recognise is drawn as a
/// raw line while the card keeps its buttons.
///
/// `Withdrawn` is distinct from `Expired`. An expiry means the operator was
/// asked and the window ran out, and the model is told the operator is away.
/// A withdrawal means the harness took the question back before any answer
/// was due. The operator reads these, and only the first means they missed
/// something.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Allowed,
    Declined,
    Answered,
    Expired,
    Withdrawn,
}

fn request_record(request: &ApprovalRequest) -> serde_json::Value {
    // Cannot fail, so it is asserted rather than handled: every field is a
    // string, a bool or a `serde_json::Value` that was itself parsed from
    // JSON, and `to_value` cannot refuse any of those.
    serde_json::to_value(RequestRecord {
        record_type: TUNEL,
        subtype: "approval_request",
        request_id: &request.request_id,
        tool_name: &request.tool_name,
        display_name: &request.display_name,
        description: request.description.as_deref(),
        reason: request.reason.as_deref(),
        card: &request.card,
        suggestions: &request.suggestions,
    })
    .expect("an approval request record is strings and parsed JSON")
}

/// Whether the operator's reply answers a question the harness marked secret.
///
/// Read from the request's own input rather than from the card, and from the
/// question rather than from the answer: secrecy is a property of the
/// question, and nothing in the reply distinguishes a passphrase from any
/// other string. One secret question in the list is enough, because the
/// answer is a single text covering all of them, so no part of it is safe to
/// record.
fn answer_is_secret(request: &ApprovalRequest) -> bool {
    request
        .input
        .get("questions")
        .and_then(|q| q.as_array())
        .is_some_and(|questions| {
            questions
                .iter()
                .any(|q| q.get("isSecret").and_then(|s| s.as_bool()) == Some(true))
        })
}

/// Takes the whole request, not only its id, because whether the reply may be
/// recorded depends on the question rather than the decision, and this
/// function is the only place that has both.
fn resolved_record(request: &ApprovalRequest, decision: &Decision) -> serde_json::Value {
    // One match sets the outcome word together with that outcome's fields, so
    // the two cannot diverge: a variant with a field it should not carry fails
    // to compile instead of reaching a phone.
    let (outcome, reply, suggestion_applied, note) = match decision {
        Decision::Allow { suggestion } => {
            (Outcome::Allowed, None, Some(suggestion.is_some()), None)
        }
        Decision::Declined => (Outcome::Declined, None, None, None),
        // The note is always included in the trace record, which is appended to the store
        // and broadcast to every enrolled device. A note belongs to no question, so the
        // withholding rule below, which reads the question, cannot classify it for
        // withholding. The note therefore remains visible even when the card's answer is
        // withheld. When any question is secret, the card states this beside the note
        // field before text is entered.
        Decision::Answer { reply, note } => (
            Outcome::Answered,
            // Only when there is text. A note can arrive without an answer, and
            // an empty `reply` is not something the operator wrote: it would be
            // drawn as an empty answer in the transcript, and the withholding
            // rule below would report a withheld answer where none was given.
            Some(reply.as_str()).filter(|r| !r.trim().is_empty()),
            None,
            note.as_deref(),
        ),
        Decision::Expired => (Outcome::Expired, None, None, None),
    };
    // Withheld only when there is text to withhold. The store is append-only
    // and this record is broadcast to every enrolled device, so this is the
    // last point at which the reply can be kept out of both.
    let withheld = reply.is_some() && answer_is_secret(request);
    serde_json::to_value(ResolvedRecord {
        record_type: TUNEL,
        subtype: "approval_resolved",
        request_id: &request.request_id,
        outcome,
        reply: if withheld { None } else { reply },
        suggestion_applied,
        answer_withheld: withheld.then_some(true),
        note,
    })
    .expect("an approval resolution record is strings and a bool")
}

/// The resolution record for a request the harness withdrew.
///
/// Uses the same type as every other resolution, so the phone closes the card
/// on it exactly as on an answer. The phone draws the card from the
/// transcript, so removing the pending entry alone would not close it.
fn withdrawn_record(request_id: &str) -> serde_json::Value {
    serde_json::to_value(ResolvedRecord {
        record_type: TUNEL,
        subtype: "approval_resolved",
        request_id,
        outcome: Outcome::Withdrawn,
        // A withdrawal carries no text, applies no rule and withholds nothing,
        // because nobody answered.
        reply: None,
        suggestion_applied: None,
        answer_withheld: None,
        note: None,
    })
    .expect("an approval withdrawal record is strings")
}

/// Restores the requests residents were blocked on when the previous
/// control-plane process ended.
///
/// Residents outlive the control plane: they are transient units in the
/// operator's own manager, and the shim redials a closed adapter socket
/// instead of exiting. A restart therefore leaves harnesses blocked on control
/// responses that only this map can produce. Without the reload, the phone
/// replays the card from the trace, a tap on it is answered as stale, and
/// nothing remains to expire the request.
///
/// A reloaded entry is kept only when a harness could still be alive to read
/// the answer:
///
/// - `Running` and `Starting`: the shim redials, and then the entry can be
///   answered exactly as before the restart.
/// - `Unreachable`: the unit is not confirmed dead. The shim may reconnect,
///   and if it does not, the `APPROVAL_EXPIRY` window, measured from when the
///   resident asked on a wall clock that persists across a reboot, expires
///   the request.
/// - Every other entry is dropped: `Stopped` is confirmed down, the two
///   handoff states record a requested kill, and a missing record belongs to
///   a removed resident. In each case the harness that asked has ended, and
///   keeping the entry would make the sweep write an `expired` outcome into a
///   transcript for a question no harness is waiting on, and after a removal
///   recreate the trace file the removal deleted.
///
/// A failure to read the mirror leaves the map empty rather than failing
/// construction: a control plane that does not start answers nothing, and
/// the kill switch is unavailable with it.
fn reload_pending(cfg: &CpConfig) -> HashMap<(String, String), PendingApproval> {
    let path = crate::pending::path_beside(&cfg.registry_path);
    let records = match crate::pending::PendingStore::load_or_create(&path) {
        Ok(store) => store.records().to_vec(),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "the requests residents were blocked on could not be read back; \
                 any that are still held will expire rather than being answerable"
            );
            return HashMap::new();
        }
    };
    if records.is_empty() {
        return HashMap::new();
    }
    let states = match Registry::load_or_create(&cfg.registry_path) {
        Ok(registry) => registry
            .list()
            .into_iter()
            .map(|r| (r.model_id.clone(), r.state))
            .collect::<HashMap<String, ResidentState>>(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "the registry could not be read while restoring held approval requests; \
                 none were restored"
            );
            return HashMap::new();
        }
    };
    let mut kept = HashMap::new();
    let mut dropped = 0usize;
    for record in records {
        let alive = matches!(
            states.get(&record.model_id),
            Some(ResidentState::Running | ResidentState::Starting | ResidentState::Unreachable)
        );
        if !alive {
            dropped += 1;
            continue;
        }
        kept.insert(
            (record.model_id, record.request_id),
            PendingApproval {
                request: record.request,
                asked_at: record.asked_at,
                target_kind: record.target_kind,
                operation_id: record.operation_id,
                write_grant: record.write_grant,
            },
        );
    }
    if !kept.is_empty() || dropped > 0 {
        tracing::info!(
            restored = kept.len(),
            dropped,
            "questions residents were blocked on were carried across the restart"
        );
    }
    kept
}

#[cfg(test)]
mod existing_write_grant_tests {
    use super::*;

    #[test]
    fn grant_refusal_distinguishes_storage_from_invalid_requests() {
        use crate::grant::GrantStoreError;
        let io = anyhow::Error::from(std::io::Error::other("disk")).context("validation");
        let invalid = anyhow::anyhow!("changed binding");
        assert_eq!(
            GrantAdmission::revalidation_error(&io),
            GrantAdmission::Busy("validation-io")
        );
        assert_eq!(
            GrantAdmission::revalidation_error(&invalid),
            GrantAdmission::Stale
        );
        assert_eq!(
            GrantAdmission::store_error(&io),
            GrantAdmission::Busy("store-validation-io")
        );
        assert_eq!(
            GrantAdmission::store_error(&GrantStoreError::Persistence("disk".into()).into()),
            GrantAdmission::Busy("store-persistence")
        );
        assert_eq!(
            GrantAdmission::store_error(&invalid),
            GrantAdmission::Invalid
        );
    }

    fn pending(binding: crate::pending::PendingWriteGrant, asked_at: u64) -> PendingApproval {
        let request = ApprovalRequest {
            request_id: format!("grant-{}", binding.operation_id),
            tool_use_id: None,
            tool_name: "request_access".into(),
            display_name: "Write access".into(),
            description: None,
            reason: None,
            card: crate::approval::ApprovalCard::WriteGrant {
                operation_id: binding.operation_id.clone(),
                owner_id: binding.owner_id.clone(),
                owner_generation: binding.owner_generation.clone(),
                reason: "presentation only".into(),
                requested_root: binding.requested_root.to_string_lossy().into_owned(),
                effective_revision: binding.effective_revision.clone(),
                desired_revision: binding.desired_revision.clone(),
                approved_readonly_pins: binding
                    .approved_readonly_pins
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                permanent_exclusions: binding
                    .permanent_exclusions
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                warnings: binding.warnings.clone(),
                harness: binding.harness,
                resumable_session: binding.resumable_session.clone(),
                owner_scope: "presentation only".into(),
                consequence: "presentation only".into(),
            },
            suggestions: vec![],
            input: serde_json::json!({}),
        };
        PendingApproval {
            request,
            asked_at,
            target_kind: ApprovalTargetKind::WriteGrant,
            operation_id: Some(binding.operation_id.clone()),
            write_grant: Some(binding),
        }
    }

    fn binding() -> crate::pending::PendingWriteGrant {
        crate::pending::PendingWriteGrant {
            operation_id: "op-1".into(),
            owner_id: "owner".into(),
            owner_generation: "generation-1".into(),
            requested_root: "/workspace/generated".into(),
            effective_revision: "effective-1".into(),
            desired_revision: "desired-1".into(),
            approved_readonly_pins: vec![],
            permanent_exclusions: vec!["/var/lib/tunel".into()],
            warnings: vec![],
            harness: proto::harness::Harness::ClaudeCode,
            resumable_session: "session-1".into(),
        }
    }

    #[test]
    fn duplicate_card_reuse_obeys_expiry_boundary_and_complete_binding() {
        let binding = binding();
        let expiry = super::super::APPROVAL_EXPIRY.as_millis() as u64;
        let asked_at = 10_000;
        let approvals = Approvals {
            write_offer: Mutex::new(()),
            pending: Mutex::new(HashMap::from([(
                ("owner".into(), "grant-op-1".into()),
                pending(binding.clone(), asked_at),
            )])),
            pending_lock: Mutex::new(()),
        };
        assert_eq!(
            approvals.existing_write_grant("owner", &binding, asked_at + expiry - 1),
            ExistingWriteGrant::Reuse("op-1".into())
        );
        let mut changed_session = binding.clone();
        changed_session.resumable_session = "session-2".into();
        assert_eq!(
            approvals.existing_write_grant("owner", &changed_session, asked_at + expiry - 1),
            ExistingWriteGrant::BindingConflict
        );
        assert_eq!(
            approvals.existing_write_grant("owner", &binding, asked_at + expiry),
            ExistingWriteGrant::ExpiredRemoved
        );
        assert!(approvals.pending.lock().unwrap().is_empty());
    }
}
