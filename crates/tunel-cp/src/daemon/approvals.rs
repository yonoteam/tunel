//! Requests a resident is blocked on, kept apart from the rest of `Cp`.
//!
//! `pending` is never held across a registry call, a socket write, a publish,
//! or the mirror's own file lock: [`Cp::save_pending`] takes that lock first
//! and `pending` only long enough to copy. That is a discipline every caller
//! used to have to remember on its own. Keeping `pending` private to this
//! module is what turns it into a boundary instead of a comment: no caller
//! outside this file can hold it across anything, because no caller outside
//! this file can reach it at all.
//!
//! Unlike `Shims` and `Trace`, this owner's own methods are not the primary
//! interface — the functions that actually hold, answer and expire a request
//! dispatch across the registry, the shims, the store, the outbox and the
//! trace, the same collaborators `shims.rs`'s `serve_shim` and
//! `announce_lost_resident` cross. They are written as `Cp` methods, kept
//! here rather than in `mod.rs`, so that they are the only code able to
//! combine holding `pending` with any of those other calls — which is
//! exactly the property this module exists to enforce.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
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

/// Requests a resident is blocked on, keyed by model and request id, and the
/// mirror rule that survives a control-plane restart.
///
/// The authority for what can still be answered, and mirrored to disk after
/// every change so a control-plane restart does not orphan a blocked harness
/// — see `crates/tunel-cp/src/pending.rs`. `pending` is never held across a
/// registry call, a socket write, a publish, or the mirror's own file lock:
/// `Cp::save_pending` takes that lock first and this one only long enough to
/// copy.
pub(crate) struct Approvals {
    pending: Mutex<HashMap<(String, String), PendingApproval>>,
    /// Orders local threads before the pending mirror's cross-process file
    /// lock, as `RegistryGate`'s own mutex does for the registry.
    pending_lock: Mutex<()>,
    /// Whether this process owns the mirror. Only the daemon does.
    ///
    /// Every process reads the mirror at build — a one-shot CLI included —
    /// but only the daemon takes new requests, so only the daemon's copy
    /// tracks what is really held. A CLI's copy is a snapshot that starts
    /// going stale the moment it is taken, and writing it back would erase
    /// every request the daemon has accepted since. The reverse loss does not
    /// happen: what a CLI kills, it records in the registry, and the daemon's
    /// own reload filter reads that.
    persist: bool,
}

impl Approvals {
    pub(crate) fn new(cfg: &CpConfig, persist: bool) -> Self {
        Self {
            pending: Mutex::new(reload_pending(cfg)),
            pending_lock: Mutex::new(()),
            persist,
        }
    }

    /// Counts how many requests each resident is blocked on, for the activity
    /// map. Locked only long enough to count: the read this feeds and the
    /// publish it feeds must never see this lock held alongside either — see
    /// the constraint on `pending` at its declaration.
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

/// One question a resident is blocked on, with the clock reading it arrived at.
///
/// Aged in wall-clock milliseconds, as every other timed record this daemon
/// keeps is, rather than by a monotonic instant: a stamp can then be moved into
/// the past without depending on how long the machine has been up, which is
/// what lets an expiry be exercised on a freshly booted host.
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

/// What one device said about a request, beyond which request it is.
///
/// A struct rather than four more arguments, and not only for the argument
/// count: `word`, `reply` and `note` are all strings, and two of them swapped
/// would be answered `invalid` with the card still pending and nothing said
/// about why.
pub(super) struct DeviceAnswer {
    /// The decision word as the device sent it, deliberately not narrowed to a
    /// closed set on the way here.
    pub(super) word: String,
    /// An absent reply arrives as an empty one: both are an answer with no
    /// words in it, and neither has anything to carry to the model.
    pub(super) reply: String,
    /// The operator's words about the whole card, on a card that asked more
    /// than one question. Apart from `reply` because `reply` is one joined
    /// string that the harness adapters take apart at `", "` to decide which
    /// tapped label answered which question.
    pub(super) note: Option<String>,
    /// The harness's own "don't ask again" offer, carried back unread.
    pub(super) offered: Option<serde_json::Value>,
}

impl Cp {
    #[cfg(feature = "testing")]
    pub(crate) fn seed_grant_operation_for_test(
        &self,
        operation: crate::grant::GrantOperation,
    ) -> anyhow::Result<()> {
        self.grant_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("grant store unavailable"))?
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
        self.grant_store
            .as_ref()?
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
        self.grant_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("grant store unavailable"))?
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
        let acknowledged = self.grant_store.as_ref().and_then(|store| {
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
        let claimed = self.grant_store.as_ref().and_then(|store| {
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
                if let Some(store) = &self.grant_store {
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
            .grant_store
            .as_ref()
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

    pub(crate) fn settle_write_grants_after_stop(&self, model_id: &str) {
        // A one-shot `Cp::open` has no durable GrantStore and cannot safely
        // write the daemon-owned trace channel. It performs no projection.
        let Some(grant_store) = self.grant_store.as_ref() else {
            return;
        };
        let operations = self
            .grant_store
            .as_ref()
            .map(|store| {
                store
                    .lock()
                    .expect("grant store")
                    .operations()
                    .filter(|operation| {
                        operation.owner_id == model_id
                            && !matches!(
                                operation.phase,
                                crate::grant::GrantPhase::Effective
                                    | crate::grant::GrantPhase::Failed
                            )
                    })
                    .map(|operation| (operation.id.clone(), operation.phase))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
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
            .grant_store
            .as_ref()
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
        let inserted = cp
            .grant_workers
            .lock()
            .expect("grant workers")
            .insert(operation_id.to_owned());
        if !inserted {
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
                let phase = cp
                    .grant_store
                    .as_ref()
                    .and_then(|store| store.lock().ok()?.get(&id).map(|operation| operation.phase));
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
        let operations = self
            .grant_store
            .as_ref()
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
            let result = self
                .grant_store
                .as_ref()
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
                    let _ = self
                        .grant_store
                        .as_ref()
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
        let rollback_ids = self
            .grant_store
            .as_ref()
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
            let result = self
                .grant_store
                .as_ref()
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

    /// Advances only durable grant phases. The per-owner gate serializes this
    /// with Stop/resume. Registry/grant transactions release before launcher
    /// calls; the process-admission lease spans the final launch decision.
    pub(crate) fn run_write_grant(&self, operation_id: &str) {
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(operation_id, %error, "write-grant replacement refused by shared-slice admission");
                return;
            }
        };
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-start");
        let Some(initial) = self
            .grant_store
            .as_ref()
            .and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-before-gate");
        let gate = self.stop_gate(&initial.owner_id);
        let _owner_gate = gate.lock().expect("resident stop gate");
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-gate-acquired");
        let Some(mut operation) = self
            .grant_store
            .as_ref()
            .and_then(|store| store.lock().ok()?.get(operation_id).cloned())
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
            let effect = self
                .grant_store
                .as_ref()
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
            self.record_grant_phase(&operation.owner_id, operation_id, "stopping-old", None);
            operation.phase = crate::grant::GrantPhase::StoppingOld;
        }
        if operation.phase == crate::grant::GrantPhase::StoppingOld {
            // The phase CAS and this Registry effect are separate durable
            // files. Reapply the effect after a crash between them; the
            // lifecycle event is idempotent while already reconfiguring.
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
            if self
                .grant_store
                .as_ref()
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
            self.record_grant_phase(&operation.owner_id, operation_id, "starting-new", None);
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
        // boundary. A crash after that write but before the phase CAS leaves
        // StartingNew with no effective marker, but the exact replacement
        // reservation is durable and safe to reuse; anything else is stale.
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
        // This durable phase is written before entering systemd. If the daemon
        // dies on either side of launch, recovery will wait for registration
        // rather than start a second transcript writer.
        if self
            .grant_store
            .as_ref()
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
        self.record_grant_phase(
            &operation.owner_id,
            operation_id,
            "awaiting-registration",
            None,
        );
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
            // The phase stays what it is: the launch's outcome is still not
            // known as far as the grant is concerned. Only the reason is new,
            // so the phone can say what the operator can do about it, and it
            // is written only while the store still holds that phase.
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&error)
                && self.grant_phase_is(operation_id, crate::grant::GrantPhase::AwaitingRegistration)
            {
                self.record_grant_phase(
                    &operation.owner_id,
                    operation_id,
                    "awaiting-registration",
                    Some(super::launch_refusal::SANDBOX),
                );
            }
        }
    }

    /// Whether the grant store holds `operation_id` at `phase` right now.
    fn grant_phase_is(&self, operation_id: &str, phase: crate::grant::GrantPhase) -> bool {
        self.grant_store
            .as_ref()
            .and_then(|store| Some(store.lock().ok()?.get(operation_id)?.phase == phase))
            .unwrap_or(false)
    }

    fn record_grant_phase(
        &self,
        owner_id: &str,
        operation_id: &str,
        phase: &str,
        reason: Option<&str>,
    ) {
        let mut record = serde_json::json!({
            "type":"tunel", "subtype":"write-grant-phase",
            "operation_id":operation_id, "phase":phase
        });
        if let Some(reason) = reason {
            record["reason"] = reason.into();
        }
        if let Err(error) = self.record_trace(owner_id, record) {
            tracing::warn!(owner_id, operation_id, phase, %error,
                "write-grant phase could not be projected to the owner trace");
        }
    }

    fn schedule_grant_rollback(&self, operation_id: &str) {
        self.schedule_grant_worker(operation_id);
    }

    fn clone_for_worker(&self) -> Option<std::sync::Arc<Self>> {
        // `Cp` is always shared through Arc while its inbound handlers run.
        // This hook is supplied by the weak self-reference installed at build.
        self.self_ref.lock().ok()?.upgrade()
    }

    fn run_grant_rollback(&self, operation_id: &str) {
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(operation_id, %error, "write-grant rollback launch refused by shared-slice admission");
                return;
            }
        };
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-start");
        let Some(operation) = self
            .grant_store
            .as_ref()
            .and_then(|store| store.lock().ok()?.get(operation_id).cloned())
        else {
            return;
        };
        if operation.phase != crate::grant::GrantPhase::RollingBack {
            return;
        }
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-before-gate");
        let gate = self.stop_gate(&operation.owner_id);
        let _owner_gate = gate.lock().expect("resident stop gate");
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("grant-worker-gate-acquired");
        let Some(operation) = self
            .grant_store
            .as_ref()
            .and_then(|store| store.lock().ok()?.get(operation_id).cloned())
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
                if let Ok(crate::grant::GrantTransitionEffect::ConfirmedStopped) = self
                    .grant_store
                    .as_ref()
                    .expect("daemon grant store")
                    .lock()
                    .expect("grant store")
                    .compare_and_set(
                        operation_id,
                        crate::grant::GrantPhase::RollingBack,
                        crate::grant::GrantPhase::Failed,
                        crate::grant::GrantTransitionEvidence::NoProcessesRemain,
                    )
                {
                    let _ = self.registry.with(|registry| {
                        registry
                            .apply(
                                &operation.owner_id,
                                &crate::lifecycle::Event::ReconfigurationGone,
                            )
                            .map(|_| ())
                    });
                    // The phone's last record for this grant may say it is
                    // still rolling back; it is told the grant failed. No
                    // launch happened on this pass, so there is no cause to
                    // give.
                    self.record_grant_phase(&operation.owner_id, operation_id, "failed", None);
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
            if self
                .grant_store
                .as_ref()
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
        if self
            .grant_store
            .as_ref()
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
                if let Ok(crate::grant::GrantTransitionEffect::ConfirmedStopped) = self
                    .grant_store
                    .as_ref()
                    .expect("daemon grant store")
                    .lock()
                    .expect("grant store")
                    .compare_and_set(
                        operation_id,
                        crate::grant::GrantPhase::RollingBack,
                        crate::grant::GrantPhase::Failed,
                        crate::grant::GrantTransitionEvidence::NoProcessesRemain,
                    )
                {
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
            // A sandbox the server cannot use is said on the phone, on the
            // phase the store now holds: `failed` when the transition above
            // was made, `rolling-back` when the grant is still there. A grant
            // that has moved on gets nothing, never a phase it no longer has.
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&error) {
                let phase = if failed {
                    Some("failed")
                } else if self.grant_phase_is(operation_id, crate::grant::GrantPhase::RollingBack) {
                    Some("rolling-back")
                } else {
                    None
                };
                if let Some(phase) = phase {
                    self.record_grant_phase(
                        &operation.owner_id,
                        operation_id,
                        phase,
                        Some(super::launch_refusal::SANDBOX),
                    );
                }
            }
        }
    }

    /// Converts a signed allow into durable authority only after the stored
    /// subtype/card and every live authority binding have been revalidated.
    /// It deliberately performs no launcher or shim I/O on the link reader.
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
        self.grant_gate_hook_for_test("write-grant-approval-before-gate");
        let owner_gate = self.stop_gate(model_id);
        let _owner_gate = owner_gate.lock().expect("resident stop gate");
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
        let operation = match self.revalidate_write_grant(
            model_id,
            &current_request,
            &current_binding,
        ) {
            Ok(operation) => operation,
            Err(reason) => {
                tracing::info!(model_id, operation_id, reason = %reason, "write-grant approval became stale");
                if self
                    .approvals
                    .remove_write_grant_request(model_id, request_id, operation_id)
                {
                    self.save_pending();
                }
                return "stale";
            }
        };
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("write-grant-approval-after-revalidation");
        let Some(store) = &self.grant_store else {
            return "busy";
        };
        if store
            .lock()
            .expect("grant store")
            .request(operation)
            .is_err()
        {
            return "stale";
        }
        #[cfg(feature = "testing")]
        self.grant_gate_hook_for_test("write-grant-approval-operation-inserted");
        // The GrantStore's `ApprovedDesired` is written first. A crash before
        // this mirror removal leaves an idempotently replayable signed tap,
        // never an approved-looking pending card with no authority record.
        if self
            .approvals
            .remove_write_grant_request(model_id, request_id, operation_id)
        {
            self.save_pending();
        }
        drop(_owner_gate);
        "pending"
    }

    fn revalidate_write_grant(
        &self,
        model_id: &str,
        request: &ApprovalRequest,
        binding: &crate::pending::PendingWriteGrant,
    ) -> anyhow::Result<crate::grant::GrantOperation> {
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
        let row = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?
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
        let workspaces = self.registry.with(|registry| {
            Ok(crate::grant::classification_workspaces(
                model_id,
                registry
                    .list()
                    .into_iter()
                    .map(|record| crate::grant::RegisteredWorkspace {
                        resident_id: record.model_id.clone(),
                        root: record.dir.clone(),
                    }),
            ))
        })?;
        let classification = current.classify_grant_root(&path, &self.home, &workspaces)?;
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
        Ok(operation)
    }

    /// Counts how many requests each resident is blocked on. Read-only and
    /// touches only the in-memory map — never `pending_lock`, never the
    /// mirror's file lock — which is what makes it useful as a probe for
    /// whether something else is holding `pending` for longer than it
    /// should: see `tests/approval.rs`'s deadlock-shaped regression test for
    /// the invariant this owner's own doc comment states.
    #[cfg(feature = "testing")]
    pub(crate) fn pending_approval_counts(&self) -> HashMap<String, usize> {
        self.approvals.pending_approval_counts()
    }

    /// Moves every pending request's stamp into the past, so an expiry can be
    /// exercised without waiting one out.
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
    /// leave a blocked harness with nothing that can ever answer it.
    ///
    /// The file lock is taken *before* the map is read, and the map is released
    /// before anything is written: that ordering is what makes two savers
    /// agree — the second one to reach the lock takes its copy after the first
    /// has published, so the file ends up holding the later state — and it
    /// keeps the map's own lock off every path that does file work while
    /// holding it.
    ///
    /// Best effort by design. A request that is held in memory but not on disk
    /// still answers the phone and still expires; failing the operation that
    /// produced it would turn a mirror that could not be written into a
    /// resident that cannot be answered at all.
    pub(super) fn save_pending(&self) {
        let _ = self.save_pending_checked();
    }

    pub(super) fn save_pending_checked(&self) -> anyhow::Result<()> {
        if !self.approvals.persist {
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
                // A map has no order, and an unordered file would differ from
                // itself on every save — which makes any diff of it unreadable
                // and any comparison of two saves meaningless.
                records.sort_by(|a, b| {
                    (&a.model_id, &a.request_id).cmp(&(&b.model_id, &b.request_id))
                });
                records
            };
            store.replace(snapshot)
        })();
        saved
    }

    /// Holds a question a resident is blocked on, records it in the transcript,
    /// and wakes the devices that asked to hear from this session.
    ///
    /// The pending entry is written before the record and taken back if the
    /// record cannot be stored, so there is no moment in which the phone has
    /// been shown a card this map has never heard of.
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
            // The harness and phone approval namespace share request ids; the
            // subtype, not the id, decides who can answer. Keep the grant card
            // intact and release only the colliding harness request as absent.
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
        // Written down before the operator is told about it, for the same
        // reason the entry precedes the record: a card the phone has been shown
        // must not be one that a restart could leave nothing able to answer.
        self.save_pending();
        // Through `record_trace`, not a publish of its own: the card belongs in
        // the transcript in the order the harness produced it, and the store is
        // what replays it to a phone that reconnects. It is also the one path
        // that treats a resident whose trace cannot be stored as one that must
        // not go on acting.
        if let Err(err) = self.record_trace(&model_id, record) {
            self.approvals
                .pending
                .lock()
                .expect("pending approvals")
                .remove(&key);
            self.save_pending();
            // A request that cannot be shown to anybody is answered rather than
            // left in the harness's stdin queue. By this point `record_trace`
            // has already tried to stop the unit — an untraced resident must
            // not go on acting — so in production this usually reaches a
            // process that is being killed, and lands only in the case where
            // that stop could not be confirmed. It is written anyway because
            // that is exactly the case where the harness is still running.
            //
            // `Expired` and not `Declined`: no answer will arrive and the
            // operator has not refused anything, which is what the expiry
            // message says and the declined one does not.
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
        self.notify(Some(&model_id), "approval_requested");
        // Immediately, not on the next heartbeat: a card the transcript
        // already has is a card the map should already be counting.
        self.publish_models_now();
        Ok(())
    }

    /// Persists and projects a phone-authorized write-grant card. Its target
    /// subtype and operation binding are saved before the phone sees it, so a
    /// legacy harness answer with the same request id cannot consume it.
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
        self.notify(Some(&model_id), "approval_requested");
        self.publish_models_now();
        Ok(true)
    }

    /// Answers a pending request, reporting whether it was answered.
    ///
    /// Removal under the lock is what makes a second tap a no-op: a slow link
    /// invites the operator to press twice, and the second press must not write
    /// a second control response into a harness that has already moved on.
    ///
    /// The decision goes to the shim *before* the outcome is recorded, and a
    /// device's decision goes back into the pending set if it did not get
    /// there. The alternative — record, then write, then log a failure — leaves
    /// a harness blocked on a control response that was dropped, with nothing
    /// left in the pending set for the sweep to expire, while the transcript
    /// says it was answered. Neither a socket that timed out nor one that is
    /// not registered is evidence that the harness is gone: the first is a slow
    /// reader, the second a shim between connections. Put back, the request can
    /// be answered again by a second tap and is expired by the sweep if it
    /// never is. The cost is that the record now lands just after the harness
    /// was unblocked rather than just before, so a very fast tool could in
    /// principle produce a record between the two.
    ///
    /// `by` decides what a failed write means; see [`Answered`]. An expiry
    /// keeps nothing back, because there is no later attempt for it to keep
    /// anything for.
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
            // Back under its original stamp, so the fifteen minutes run
            // from when the resident asked and not from this attempt.
            // `or_insert` rather than a plain insert: a request that
            // arrived under this id while the write was blocking is newer
            // than what was taken out, and must not be overwritten by it.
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
        // Recorded only once the answer has gone, so the transcript cannot
        // claim a *decision* the harness never received — the branch above
        // returns before this on every decision that did not land. An expiry
        // reaches here either way: it is a fact about the window running out,
        // which is true whether or not anything was there to be told, and a
        // card that left the pending set without a record beside it would go on
        // offering the operator controls that can no longer do anything.
        if let Err(err) = self.record_trace(model_id, record) {
            tracing::warn!(
                model_id,
                request_id,
                error = %err,
                "an answered approval could not be recorded in the trace"
            );
        }
        // Immediately, not on the next heartbeat: the row's count just
        // dropped, and a resident that is no longer blocked should stop
        // reading that way at once.
        self.publish_models_now();
        Resolution::Resolved
    }

    /// Turns one device's decision into a resolution and tells the device what
    /// became of it.
    ///
    /// Runs on a worker thread rather than the tunnel reader: the write to the
    /// harness is bounded but not instant, and a harness that has stopped
    /// reading holds it for the whole write timeout.
    ///
    /// Two arrivals are not decisions at all and share one outcome: a word this
    /// control plane cannot read, and an answer carrying no words. Both leave
    /// the request pending and are acked `invalid`. They are diagnosed apart in
    /// the log and nowhere else — a second `invalid` path would be a second
    /// place for the pending set and the ack to fall out of step.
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
        // Whitespace is not a note, and an absent one and an empty one mean the
        // same thing. Normalised once, here, because what follows asks twice
        // whether there is a note at all: the guard that decides whether this
        // is a decision, and the decision itself.
        let note = note.filter(|n| !n.trim().is_empty());
        let decision = match word.as_str() {
            "allow" => Some(Decision::Allow {
                suggestion: offered
                    .and_then(|offered| self.offered_suggestion(&model_id, &request_id, &offered)),
            }),
            "decline" => Some(Decision::Declined),
            // A note can stand on its own. On a card whose every question
            // offers something to tap there was no way to say "none of these,
            // do this instead" without tapping an option the operator did not
            // mean, so a card that came back with only a note is a decision.
            // Each side downstream measures the empty reply for itself rather
            // than being handed an answer that is not one: the deny message
            // says the questions went unanswered instead of announcing an
            // answer and stopping, and the Codex response files no entry for a
            // question nobody chose from.
            "answer" if !reply.trim().is_empty() || note.is_some() => {
                Some(Decision::Answer { reply, note })
            }
            // What is left is a card that came back with nothing in it at all,
            // and that is still refused. It would reach the model as a deny
            // message that stops after its prefix, telling it nothing. It is a
            // malfunction rather than a decision, and is refused as one: a
            // refusal the operator never made reaches the model as an
            // instruction, and a model that reads a malfunction as a refusal
            // stops doing what nothing in fact told it not to do. This is the
            // distinction the expiry already draws, from the other side.
            //
            // An absent `reply` arrives here as an empty one and is refused
            // with it: both are an answer with no words in it, and neither has
            // anything to carry to the model.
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
        // Left pending on purpose: what arrived was not a decision, and the
        // operator must still be able to make one. The ack says so, so the
        // phone does not sit on a card it believes it has answered.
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

    /// The stored offer equal to what the device returned, if the request made
    /// that offer at all.
    ///
    /// What travels back to the harness is the harness's own object, never the
    /// device's copy of it, so a "don't ask again" means exactly what the
    /// harness meant by it. A device that returns anything else gets `None` and
    /// the allow goes on without a rule: writing one the harness never offered
    /// would be the tunnel deciding policy.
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
        // The two absences are told apart on purpose. No entry at all is the
        // ordinary case — a second tap on a card already answered, or one whose
        // request has expired — and `resolve_approval` is about to report it as
        // stale; sending someone to look for a device inventing rules over that
        // is a hunt with nothing at the end of it. An entry that is here but
        // never made this offer is the one worth reading: it is a rule that did
        // not come from the harness.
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

    /// Tells the device what became of the decision it sent.
    ///
    /// The body is [`ApprovalAck`] itself rather than a literal that agrees
    /// with it: the shape crossing the link is now stated in one place both
    /// languages are written against, and a field renamed or dropped here
    /// fails to compile instead of reaching the phone as a card that will not
    /// retire.
    ///
    /// The whole `result` vocabulary, and what each word asks the operator to
    /// do next — this is the contract the app draws its card against:
    ///
    /// | `result` | means | retry? |
    /// | --- | --- | --- |
    /// | `resolved` | no longer pending, recorded in the transcript: the harness has it, or no harness was listening | nothing left to do |
    /// | `stale` | there was no such pending request — already answered, expired, or its resident is gone | no; the card is dead and should stop offering controls |
    /// | `undelivered` | the harness did not take it; still pending | yes, the same tap will try again |
    /// | `busy` | too many inbound frames at once; nothing was attempted | yes |
    /// | `invalid` | the decision word was not one this control plane knows; still pending | not by the operator — the sender is at fault |
    ///
    /// `stale` and `undelivered` are the pair worth care: both are failures
    /// and they mean opposite things. Nothing here can be answered any more,
    /// versus the harness did not take this one and a second tap will try
    /// again. `resolved` is not a receipt from the harness — see
    /// [`Resolution`] for why an absent shim resolves rather than fails.
    ///
    /// The ack names the request as well as the nonce, because a phone can be
    /// holding several cards for one session at once. A payload signed for
    /// some other action is answered with nothing at all: it is not an
    /// approval response, so there is no request for an ack to name, and the
    /// `forget` arm refuses the same shape the same way.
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
    /// resolving writes the trace store and a shim socket and neither may run
    /// while the pending map is held.
    ///
    /// Resolved as [`Answered::ByExpiry`], which releases the entry whatever
    /// the write did. There is nobody here to try again: a decision that did
    /// not land is put back for the operator's next tap, but an expiry that is
    /// put back is one every later sweep finds again, resolves again and puts
    /// back again, for as long as the daemon runs.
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
    /// A harness can abandon a question it asked: a turn ends, or is
    /// interrupted, and what it was blocked on is gone. Nothing else here
    /// resolves a request except a device's tap, the fifteen-minute sweep and
    /// the resident's death — so without this the card sits on the phone
    /// asking about work that is already over, and a tap on it reaches a
    /// request that no longer exists.
    ///
    /// Three things it deliberately does not do:
    ///
    /// - **Nothing is written back to the harness.** The withdrawal is the
    ///   harness speaking; a control response to a request it has already let
    ///   go is a second answer to a question that is gone.
    /// - **Nothing happens for a request that is not held.** The same
    ///   withdrawal can arrive twice — once for the request and once as a turn
    ///   ends — and a second record would fold a second card into the
    ///   transcript for a question asked once.
    /// - **The outcome word is its own.** `expired` would tell the operator
    ///   they missed a question when nothing was ever theirs to answer; see
    ///   [`Outcome`].
    ///
    /// The mirror is written as well as the map. Held requests are durable and
    /// restored after a restart on purpose, so an outage does not answer on
    /// the operator's behalf — and a withdrawal that cleared only memory would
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
        // Through `record_trace`, as the question itself was: the card is
        // drawn from the transcript and replayed from the store to a phone
        // that reconnects, so an empty pending set on its own is invisible to
        // the operator.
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
        // Immediately, not on the next heartbeat: the row's count just
        // dropped, and a resident that is no longer blocked should stop
        // reading that way at once.
        self.publish_models_now();
    }

    /// Forgets what a resident was waiting on, for a resident confirmed down.
    ///
    /// Nothing is written back, and that is not in tension with the expiry
    /// sweep, which does write a record for every request it releases. The
    /// record exists for one job: to stop the phone drawing Allow and Decline
    /// on a card whose request no longer exists. A sweep releases a request
    /// whose resident is still up — `canDecide` would go on offering those
    /// controls — so it owes the transcript a record. Here the resident is
    /// confirmed down, its state already withdraws the controls, and a record
    /// would be actively wrong: after a removal it recreates the very trace
    /// file the removal deleted, and on any other confirmed death it says the
    /// operator was asked about something that had already stopped being a
    /// question.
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

    /// Forgets what a resident was waiting on *before* its current state was
    /// written, for a resident that has come back as a different harness.
    ///
    /// This is what closes the relaunch: `tunel-cp stop --interrupt` runs in a
    /// one-shot CLI, declares its restart, kills, and starts a new harness that
    /// knows none of the old request ids. Nothing in the daemon sees that kill.
    /// The old connection's close may never reach `announce_lost_resident` at
    /// all — the replacement can register first, and then the close is not that
    /// resident's any more — and where it does reach it, the record reads
    /// `Starting`, which is a launch in flight as often as it is a kill.
    ///
    /// The pair `(state, state_since)` is what tells those apart, and it is
    /// read at the moment the *new* harness first speaks, which is the one
    /// event a relaunch cannot skip. A question can only have been asked
    /// against a `Running` record — `serve_shim` promotes on any harness
    /// message, before the message is handled, so the promotion always precedes
    /// the request — and the only events that write `Starting` over a record
    /// that could hold questions are a restart declaration and a relaunch out
    /// of a confirmed death. Both end the harness that asked. So a question
    /// stamped earlier than the state being left belonged to that harness, and
    /// a question stamped later was asked under the state now ending and is
    /// still its own resident's to answer — which is what keeps an ordinary
    /// shim redial, and a request restored across a control-plane restart, from
    /// being thrown away here.
    ///
    /// **Only ever called for a record leaving `Starting`,** and that
    /// restriction is the argument above rather than an extra caution on top of
    /// it: `HarnessSpoke` lifts five states to `Running`, and the reasoning
    /// holds for exactly one of them. In each of the other four the harness on
    /// the new connection may be the very one that asked:
    ///
    /// - `Unreachable` is written when a shim closed and the launcher would not
    ///   confirm the unit dead, and `announce_lost_resident` deliberately
    ///   releases nothing there because the harness may still be blocked and
    ///   reachable once it reconnects. That reconnection is this event.
    ///   Releasing here would make the reconnection those questions were kept
    ///   for the thing that destroys them.
    /// - `HandingOff` is a kill in flight and unconfirmed. A kill that fails
    ///   puts the record back to `Running` with its harness alive, still
    ///   holding its own question.
    /// - `HandedOff` and `Stopped` are confirmed down, and a confirmed death
    ///   already released what it was holding — so there is nothing here to
    ///   release, and anything that survived into them is not made safe to
    ///   throw away by a later harness speaking.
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

    /// Drops every pending request of `model_id` that `dead` accepts, mirrors
    /// the result, and answers how many went. Silent: each caller says what its
    /// own removal means.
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

/// The word every record here carries in `type`, which is what tells a record
/// this tunnel wrote from one the harness produced.
const TUNEL: &str = "tunel";

/// What the operator is being asked, as the record the phone draws the card
/// from.
///
/// Serialized from a type rather than assembled field by field, so the names
/// the app reads are declared once. Every field is a fixed type: the one place
/// this record carries something unread is `suggestions`, and that is a
/// property of the harness's offers rather than a gap here — see the field.
#[derive(Serialize)]
struct RequestRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    subtype: &'static str,
    request_id: &'a str,
    tool_name: &'a str,
    display_name: &'a str,
    /// Null rather than absent where the harness gave none, which is the shape
    /// the app has always been sent.
    description: Option<&'a str>,
    reason: Option<&'a str>,
    card: &'a crate::approval::ApprovalCard,
    /// The harness's own "don't ask again" offers, carried out and back
    /// untouched. Deliberately unread JSON: an allow is honoured only when what
    /// the device returns equals one of these whole, so any reading of them
    /// here would be a reading that comparison then has to reproduce exactly.
    /// A normalised offer is one that stops matching, and a "don't ask again"
    /// that quietly writes no rule.
    suggestions: &'a [serde_json::Value],
}

/// What became of it. The store is append-only and the view folds the two, so
/// an answer is a new record rather than an edit of the first.
///
/// The two optional fields are absent rather than null when they do not apply,
/// which is not decoration: a decline and an expiry are read by a person, and
/// an expiry carrying an empty `reply` beside a decline invites both to be read
/// as the same kind of answer. They are not — an expiry is the operator being
/// away, and a decline is the operator saying no.
#[derive(Serialize)]
struct ResolvedRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    subtype: &'static str,
    request_id: &'a str,
    outcome: Outcome,
    /// Only an answer carries words back to the model, so only an answer says
    /// what they were.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<&'a str>,
    /// Whether the harness's own offer travelled with the allow. A device that
    /// returns an offer the request never made has it dropped before it reaches
    /// here, and the transcript must show that it was not applied rather than
    /// leave the operator believing a rule was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion_applied: Option<bool>,
    /// Set only where words were given and the question they answer was marked
    /// secret. This record is persisted to the trace store and broadcast to
    /// every enrolled device, so an answer to a secret question written here is
    /// a secret in plain sight; the flag is what tells the operator that the
    /// answer they typed reached the model and is deliberately not shown back.
    /// Absent where nothing was kept back, including on a decline or an expiry
    /// of a secret question: neither carries words, and claiming a withheld
    /// answer for one would report something the operator never said.
    #[serde(skip_serializing_if = "Option::is_none")]
    answer_withheld: Option<bool>,
    /// The operator's own words about the card as a whole, where they wrote
    /// any. Written unconditionally — see `resolved_record` for why that is a
    /// choice the operator made rather than a rule this record enforces.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
}

/// The words a resolution can carry, as a closed set: the phone folds the card
/// on them, and one this app has not been taught draws as a raw line while the
/// card keeps its buttons.
///
/// `Withdrawn` is not `Expired` wearing another name. An expiry says the
/// operator was asked and the window ran out — the model is told they are away
/// — whereas a withdrawal says the harness took the question back before
/// anyone was owed an answer. Told apart because the operator reads these: one
/// of them means they missed something, and the other means nothing was ever
/// theirs to miss.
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
    // Infallible in practice and stated as such rather than handled: every
    // field is a string, a bool or a `serde_json::Value` that was itself parsed
    // from JSON, and none of those has a shape `to_value` can refuse.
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

/// Whether the operator's words answer a question the harness marked secret.
///
/// Read from the request's own input rather than from the card, and from the
/// question rather than from the answer: secrecy is a property of what was
/// asked, and nothing about the reply itself distinguishes a passphrase from
/// any other string. Any one secret question in the list is enough — the
/// answer is a single piece of text covering all of them, so there is no half
/// of it that is safe to write down.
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

/// The record an answered, allowed, declined or expired request leaves behind.
///
/// Takes the whole request and not just its id, because whether the reply may
/// be written down is decided by the question rather than by the decision, and
/// this is the only place that holds both.
fn resolved_record(request: &ApprovalRequest, decision: &Decision) -> serde_json::Value {
    // One match, so the outcome word and the fields that outcome has cannot
    // drift apart: a variant that grew a field it does not carry would not
    // compile rather than reaching a phone.
    let (outcome, reply, suggestion_applied, note) = match decision {
        Decision::Allow { suggestion } => {
            (Outcome::Allowed, None, Some(suggestion.is_some()), None)
        }
        Decision::Declined => (Outcome::Declined, None, None, None),
        // The note is always written into this record, and the operator chose
        // that with the consequence in front of them: unlike an answer, a note
        // belongs to no question, so the withholding rule below — which reads
        // the *question* — has nothing it could read to decide the note was
        // meant to be kept back. It is therefore written even on a card whose
        // answer is withheld, into a record that is appended to the store and
        // broadcast to every enrolled device. Asked which they wanted, they
        // chose to see their own note in their own trace. The card says so
        // beside the box wherever a question on it is secret, which is the
        // only moment the operator can be told before they type.
        Decision::Answer { reply, note } => (
            Outcome::Answered,
            // Only where there are words. A note may now travel with no answer
            // beside it, and an empty `reply` field is not something the
            // operator wrote — it would draw as an empty answer in their own
            // transcript, and it would make the withholding rule below report
            // an answer kept back where none was ever given.
            Some(reply.as_str()).filter(|r| !r.trim().is_empty()),
            None,
            note.as_deref(),
        ),
        Decision::Expired => (Outcome::Expired, None, None, None),
    };
    // Withheld only where there are words to withhold. The store is
    // append-only and this record is broadcast to every enrolled device, so
    // dropping the reply here is the last moment at which it can be kept out
    // of both.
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

/// The record a request the harness took back leaves behind.
///
/// Written through the same type as every other resolution, so the card folds
/// on it exactly as it does on an answer: the phone draws the card from the
/// transcript, and an empty pending set is invisible to it.
fn withdrawn_record(request_id: &str) -> serde_json::Value {
    serde_json::to_value(ResolvedRecord {
        record_type: TUNEL,
        subtype: "approval_resolved",
        request_id,
        outcome: Outcome::Withdrawn,
        // A withdrawal carries no words and applies no rule, and nothing was
        // kept back — nobody answered.
        reply: None,
        suggestion_applied: None,
        answer_withheld: None,
        note: None,
    })
    .expect("an approval withdrawal record is strings")
}

/// Brings back the requests residents were blocked on when whatever ran before
/// this process ended.
///
/// Residents outlive the control plane — they are transient units in the
/// operator's own manager, and the shim treats a closed adapter socket as
/// something to redial rather than as a reason to die — so a restart leaves
/// harnesses blocked on control responses only this map can produce. Without
/// this, the phone replays the card from the trace, the tap is answered "there
/// is nothing here to answer", and nothing is left to expire the request.
///
/// A reloaded entry is kept only where a harness could still be alive to read
/// the answer:
///
/// - `Running` and `Starting`: the shim redials, and once it does the entry can
///   be answered exactly as it could before the restart.
/// - `Unreachable`: absence of evidence is not death. A shim that is gone may
///   yet come back, and if it does not the fifteen-minute window — measured
///   from when the resident asked, on a wall clock that survives a reboot —
///   answers for it.
/// - Everything else is dropped: `Stopped` is positively confirmed down, the
///   two handoff states record a kill somebody asked for, and a record that is
///   not there at all belongs to a resident that was removed. In each of those
///   the harness that asked has ended, and keeping the entry would have the
///   sweep write an `expired` outcome into a transcript for a question nothing
///   was ever told — after a removal, recreating the very trace file the
///   removal deleted.
///
/// Failure to read the mirror leaves the map empty rather than failing the
/// build: a control plane that will not start answers nothing at all and takes
/// the kill switch with it.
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
            pending: Mutex::new(HashMap::from([(
                ("owner".into(), "grant-op-1".into()),
                pending(binding.clone(), asked_at),
            )])),
            pending_lock: Mutex::new(()),
            persist: false,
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
