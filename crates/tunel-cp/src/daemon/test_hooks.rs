//! The test-only hooks of the control plane. The module holds nothing else.
//!
//! Every field here exists so a test can pause, fail or observe a production
//! path at a named point. The whole module is compiled only with the `testing`
//! feature, and every firing site in production code is behind the same
//! feature, so a release build contains none of it. A test sets a hook
//! through `src/testing.rs`, and the production path that names the hook
//! fires it. Each firing method clones or removes the hook from its lock
//! before calling it, so a hook may itself set or fire another hook without
//! deadlocking.

use super::coordinator::CoordinatorFault;
use super::disk_guard::DiskInputs;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};

/// A hook called with the name of the grant point that fires it.
pub(crate) type GrantGateHook = Arc<dyn Fn(&'static str) + Send + Sync>;
/// A hook called with the model id of the resident it fires for.
pub(crate) type StringHook = Arc<dyn Fn(&str) + Send + Sync>;
type PlainHook = Arc<dyn Fn() + Send + Sync>;
/// The slot holding the lifecycle flock's contention hook. Every gate the
/// lifecycle component creates shares this slot, so the flock reads the
/// current hook each time it is taken.
pub(super) type ContentionSlot = Arc<Mutex<Option<StringHook>>>;
type BarrierPair = (Arc<Barrier>, Arc<Barrier>);

#[derive(Default)]
pub(crate) struct TestHooks {
    grant_gate: Mutex<Option<GrantGateHook>>,
    resource_admission: Mutex<Option<PlainHook>>,
    coordinator_faults: Mutex<HashSet<CoordinatorFault>>,
    coordinator_projection_barrier: Mutex<Option<BarrierPair>>,
    coordinator_retirement_preflight_barrier: Mutex<Option<BarrierPair>>,
    retirement_admission: Mutex<Option<StringHook>>,
    lifecycle_flock_contention: ContentionSlot,
    hard_stop_after_launcher_confirmed: Mutex<Option<StringHook>>,
    hard_stop_after_intent_persisted: Mutex<Option<StringHook>>,
    owner_intent_recovery: Mutex<Option<StringHook>>,
    lost_resident_after_probe: Mutex<Option<StringHook>>,
    lost_resident_complete: Mutex<Option<StringHook>>,
    finished_children_after_snapshot: Mutex<Option<PlainHook>>,
    reconcile_after_final_drain: Mutex<Option<PlainHook>>,
    cancel_settlement_fail_after_append: AtomicBool,
    /// An opt-in, per `TestHooks` instance, for deterministic
    /// future-compatibility tests. Production builds do not contain it.
    mcp_launch_resident_override: AtomicBool,
    disk_inputs: Mutex<Option<DiskInputs>>,
    /// The clock a usage check reads its deadline and cache age from, when a
    /// test has injected one.
    usage_clock: Mutex<Option<Arc<dyn Fn() -> i64 + Send + Sync>>>,
    /// When set, the next usage thread panics, so a test can check the state
    /// a panicked usage thread leaves.
    usage_panic_next: AtomicBool,
}

fn fire_string(slot: &Mutex<Option<StringHook>>, what: &str, model_id: &str) {
    let hook = slot.lock().expect(what).clone();
    if let Some(hook) = hook {
        hook(model_id);
    }
}

/// Removes a hook from its slot before it is called, so it fires once.
fn take_hook<H>(slot: &Mutex<Option<H>>, what: &str) -> Option<H> {
    slot.lock().expect(what).take()
}

/// Removes the barrier pair from its slot and waits on both barriers, so the
/// pair fires once.
fn wait_pair(slot: &Mutex<Option<BarrierPair>>, what: &str) {
    if let Some((selected, release)) = slot.lock().expect(what).take() {
        selected.wait();
        release.wait();
    }
}

impl TestHooks {
    pub(crate) fn set_grant_gate(&self, hook: GrantGateHook) {
        *self.grant_gate.lock().expect("grant gate test hook") = Some(hook);
    }

    pub(super) fn grant_gate(&self, point: &'static str) {
        let hook = self
            .grant_gate
            .lock()
            .expect("grant gate test hook")
            .clone();
        if let Some(hook) = hook {
            hook(point);
        }
    }

    pub(crate) fn set_resource_admission(&self, hook: Option<PlainHook>) {
        *self
            .resource_admission
            .lock()
            .expect("resource admission hook") = hook;
    }

    pub(super) fn resource_admission(&self) {
        let hook = self
            .resource_admission
            .lock()
            .expect("resource admission hook")
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn inject_coordinator_fault(&self, fault: CoordinatorFault) {
        self.coordinator_faults
            .lock()
            .expect("coordinator fault set")
            .insert(fault);
    }

    pub(super) fn take_coordinator_fault(&self, fault: CoordinatorFault) -> bool {
        self.coordinator_faults
            .lock()
            .expect("coordinator fault set")
            .remove(&fault)
    }

    pub(crate) fn set_coordinator_projection_barrier(
        &self,
        selected: Arc<Barrier>,
        release: Arc<Barrier>,
    ) {
        *self
            .coordinator_projection_barrier
            .lock()
            .expect("coordinator projection barrier") = Some((selected, release));
    }

    pub(super) fn wait_on_coordinator_projection_barrier(&self) {
        wait_pair(
            &self.coordinator_projection_barrier,
            "coordinator projection barrier",
        );
    }

    pub(crate) fn set_coordinator_retirement_preflight_barrier(
        &self,
        selected: Arc<Barrier>,
        release: Arc<Barrier>,
    ) {
        *self
            .coordinator_retirement_preflight_barrier
            .lock()
            .expect("coordinator retirement preflight barrier") = Some((selected, release));
    }

    pub(super) fn wait_after_retirement_capacity_preflight(&self) {
        wait_pair(
            &self.coordinator_retirement_preflight_barrier,
            "coordinator retirement preflight barrier",
        );
    }

    pub(crate) fn set_retirement_admission(&self, hook: StringHook) {
        *self
            .retirement_admission
            .lock()
            .expect("retirement admission hook") = Some(hook);
    }

    pub(super) fn pause_before_retirement_admission(&self, model_id: &str) {
        if let Some(hook) = take_hook(&self.retirement_admission, "retirement admission hook") {
            hook(model_id);
        }
    }

    pub(crate) fn set_lifecycle_flock_contention(&self, hook: StringHook) {
        *self
            .lifecycle_flock_contention
            .lock()
            .expect("lifecycle flock contention hook") = Some(hook);
    }

    /// Returns the shared slot holding the contention hook. The lifecycle
    /// flock code probes the flock itself and calls the hook only when the
    /// kernel reports contention.
    pub(super) fn lifecycle_flock_contention_slot(&self) -> ContentionSlot {
        Arc::clone(&self.lifecycle_flock_contention)
    }

    pub(crate) fn set_hard_stop_after_launcher_confirmed(&self, hook: StringHook) {
        *self
            .hard_stop_after_launcher_confirmed
            .lock()
            .expect("hard stop launcher hook") = Some(hook);
    }

    pub(super) fn hard_stop_after_launcher_confirmed(&self, model_id: &str) {
        fire_string(
            &self.hard_stop_after_launcher_confirmed,
            "hard stop launcher hook",
            model_id,
        );
    }

    pub(crate) fn set_hard_stop_after_intent_persisted(&self, hook: StringHook) {
        *self
            .hard_stop_after_intent_persisted
            .lock()
            .expect("hard stop intent hook") = Some(hook);
    }

    pub(super) fn hard_stop_after_intent_persisted(&self, model_id: &str) {
        fire_string(
            &self.hard_stop_after_intent_persisted,
            "hard stop intent hook",
            model_id,
        );
    }

    pub(crate) fn set_owner_intent_recovery(&self, hook: StringHook) {
        *self
            .owner_intent_recovery
            .lock()
            .expect("owner intent recovery hook") = Some(hook);
    }

    pub(super) fn owner_intent_recovery(&self) {
        fire_string(
            &self.owner_intent_recovery,
            "owner intent recovery hook",
            "",
        );
    }

    pub(crate) fn set_lost_resident_after_probe(&self, hook: StringHook) {
        *self
            .lost_resident_after_probe
            .lock()
            .expect("lost resident probe hook") = Some(hook);
    }

    pub(super) fn lost_resident_after_probe(&self, model_id: &str) {
        fire_string(
            &self.lost_resident_after_probe,
            "lost resident probe hook",
            model_id,
        );
    }

    pub(crate) fn set_lost_resident_complete(&self, hook: StringHook) {
        *self
            .lost_resident_complete
            .lock()
            .expect("lost resident completion hook") = Some(hook);
    }

    pub(super) fn lost_resident_complete(&self, model_id: &str) {
        fire_string(
            &self.lost_resident_complete,
            "lost resident completion hook",
            model_id,
        );
    }

    pub(crate) fn set_reconcile_after_final_drain(&self, hook: PlainHook) {
        *self
            .reconcile_after_final_drain
            .lock()
            .expect("reconcile final drain hook") = Some(hook);
    }

    pub(super) fn reconcile_after_final_drain(&self) {
        if let Some(hook) = take_hook(
            &self.reconcile_after_final_drain,
            "reconcile final drain hook",
        ) {
            hook();
        }
    }

    pub(crate) fn set_finished_children_after_snapshot(&self, hook: PlainHook) {
        *self
            .finished_children_after_snapshot
            .lock()
            .expect("finished children snapshot hook") = Some(hook);
    }

    pub(super) fn finished_children_after_snapshot(&self) {
        if let Some(hook) = take_hook(
            &self.finished_children_after_snapshot,
            "finished children snapshot hook",
        ) {
            hook();
        }
    }

    pub(crate) fn fail_cancel_settlement_after_append(&self) {
        self.cancel_settlement_fail_after_append
            .store(true, Ordering::SeqCst);
    }

    pub(super) fn take_cancel_settlement_failure(&self) -> bool {
        self.cancel_settlement_fail_after_append
            .swap(false, Ordering::SeqCst)
    }

    pub(crate) fn set_mcp_launch_resident_override(&self, enabled: bool) {
        self.mcp_launch_resident_override
            .store(enabled, Ordering::SeqCst);
    }

    pub(super) fn mcp_launch_resident_override(&self) -> bool {
        self.mcp_launch_resident_override.load(Ordering::SeqCst)
    }

    pub(crate) fn set_disk_inputs(&self, inputs: DiskInputs) {
        *self.disk_inputs.lock().expect("disk inputs") = Some(inputs);
    }

    /// Removes and returns the injected inputs, so only the first disk loop
    /// to start receives them.
    pub(super) fn take_disk_inputs(&self) -> Option<DiskInputs> {
        self.disk_inputs.lock().expect("disk inputs").take()
    }

    pub(crate) fn set_usage_clock(&self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.usage_clock.lock().expect("usage clock") = Some(clock);
    }

    pub(super) fn usage_clock(&self) -> Option<Arc<dyn Fn() -> i64 + Send + Sync>> {
        self.usage_clock.lock().expect("usage clock").clone()
    }

    pub(crate) fn set_usage_panic_next(&self) {
        self.usage_panic_next.store(true, Ordering::SeqCst);
    }

    pub(crate) fn usage_panic_pending(&self) -> bool {
        self.usage_panic_next.load(Ordering::SeqCst)
    }

    pub(super) fn take_usage_panic(&self) -> bool {
        self.usage_panic_next.swap(false, Ordering::SeqCst)
    }
}
