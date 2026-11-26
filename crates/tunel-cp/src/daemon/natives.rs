//! Native-child identity: the durable bindings and cancellation phases of the
//! sub-agents a resident's harness runs. Only the singleton daemon opens the
//! store (see `daemon_parts.rs`).
//!
//! One gate, native projection, serialises every binding change with the
//! registry projection that follows it. It is taken only through
//! [`Natives::project`], and the store operations that change a binding take
//! its guard as a parameter, so none can be called without it. Reads need no
//! gate, including the lookups made inside a registry transaction that adopts
//! a child. Two binding changes deliberately skip the gate, and each states
//! its reason where it is defined: retiring one binding, and the test seams.

use super::daemon_parts::lock_as;
#[cfg(debug_assertions)]
use super::lock_order::{Held, Rank};
use crate::native::{
    NativeBindingRecord, NativeCancelSettlementReceipt, NativeKey, NativeLifecycleEvent,
    NativeStore, NativeStoreOutcome,
};
use proto::payload::NativeState;
#[cfg(feature = "testing")]
use proto::payload::{NativeCapabilities, NativeExecutionScope};
use std::sync::{LockResult, Mutex, MutexGuard};

pub(super) struct Natives {
    store: Mutex<NativeStore>,
    /// Serialises native binding changes with the registry projections that
    /// follow them. The singleton daemon is the only writer.
    projection: Mutex<()>,
}

/// The held native projection gate. The only way to obtain one is
/// [`Natives::project`]. Binding changes, and the functions that change
/// bindings while the caller owns this gate, take it as a parameter.
pub(super) struct NativeProjectionGuard<'a> {
    #[cfg(debug_assertions)]
    _order: Held,
    _held: MutexGuard<'a, ()>,
}

/// A guard over the locked native store. It exposes only the operations the
/// daemon performs on native identity.
pub(super) struct NativesLocked<'a> {
    store: MutexGuard<'a, NativeStore>,
    #[cfg(debug_assertions)]
    _order: Held,
}

impl Natives {
    pub(super) fn new(store: NativeStore) -> Self {
        Self {
            store: Mutex::new(store),
            projection: Mutex::new(()),
        }
    }

    pub(super) fn project(&self) -> NativeProjectionGuard<'_> {
        NativeProjectionGuard {
            #[cfg(debug_assertions)]
            _order: Held::enter(Rank::NativeProjection, &self.projection, None),
            _held: self.projection.lock().expect("native projection gate"),
        }
    }

    pub(super) fn lock(&self) -> LockResult<NativesLocked<'_>> {
        #[cfg(debug_assertions)]
        let order = Held::enter(Rank::NativeStore, &self.store, None);
        lock_as(&self.store, |store| NativesLocked {
            store,
            #[cfg(debug_assertions)]
            _order: order,
        })
    }
}

impl NativesLocked<'_> {
    pub(super) fn lookup(
        &self,
        key: &NativeKey,
    ) -> (NativeStoreOutcome, Option<NativeBindingRecord>) {
        self.store.lookup(key)
    }

    pub(super) fn get(&self, key: &NativeKey) -> Option<NativeBindingRecord> {
        self.store.get(key)
    }

    pub(super) fn records(&self) -> Vec<NativeBindingRecord> {
        self.store.records()
    }

    pub(super) fn apply(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: &NativeKey,
        generation: u64,
        event: NativeLifecycleEvent,
        now_ms: u64,
    ) -> anyhow::Result<Option<NativeState>> {
        self.store.apply(key, generation, event, now_ms)
    }

    /// Retires one binding without the projection gate. Retirement's own
    /// durable phases order this write, and no registry projection follows
    /// it, because a later phase removes the row. The Stop path that finds a
    /// retirement tombstone with no registry record completes the phases
    /// without the native projection gate, so this function cannot require
    /// the gate.
    pub(super) fn retire(
        &self,
        key: &NativeKey,
        generation: u64,
        now_ms: u64,
    ) -> anyhow::Result<Option<NativeState>> {
        self.store
            .apply(key, generation, NativeLifecycleEvent::Retire, now_ms)
    }

    /// Test seam with no production caller. It applies a lifecycle event to a
    /// binding, as a harness event would, without the projection gate.
    #[cfg(feature = "testing")]
    pub(super) fn apply_for_test(
        &self,
        key: &NativeKey,
        generation: u64,
        event: NativeLifecycleEvent,
        now_ms: u64,
    ) -> anyhow::Result<Option<NativeState>> {
        self.store.apply(key, generation, event, now_ms)
    }

    pub(super) fn bind_child(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: NativeKey,
        parent_thread_id: &str,
        display_name_hint: Option<String>,
        native_task_label: Option<String>,
        now_ms: u64,
    ) -> anyhow::Result<NativeBindingRecord> {
        self.store.bind_child(
            key,
            parent_thread_id,
            display_name_hint,
            native_task_label,
            now_ms,
        )
    }

    /// Test seam with no production caller. It rebinds a generation directly,
    /// without the projection gate.
    #[cfg(feature = "testing")]
    pub(super) fn bind(
        &self,
        key: NativeKey,
        generation: u64,
        scope: NativeExecutionScope,
        state: NativeState,
        capabilities: NativeCapabilities,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        self.store
            .bind(key, generation, scope, state, capabilities, now_ms)
    }

    pub(super) fn retire_many(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        bindings: &[(NativeKey, u64)],
        now_ms: u64,
    ) -> anyhow::Result<()> {
        self.store.retire_many(bindings, now_ms)
    }

    pub(super) fn prepare_cancellation(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        self.store
            .prepare_cancellation(key, generation, nonce, owner_epoch, now_ms)
    }

    pub(super) fn mark_cancellation_write_entered(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        self.store
            .mark_cancellation_write_entered(key, generation, nonce, owner_epoch, now_ms)
    }

    pub(super) fn mark_cancellation_sent(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: &NativeKey,
        generation: u64,
        nonce: &str,
        owner_epoch: u64,
        now_ms: u64,
    ) -> anyhow::Result<bool> {
        self.store
            .mark_cancellation_sent(key, generation, nonce, owner_epoch, now_ms)
    }

    pub(super) fn acknowledge_cancel_settlement(
        &self,
        _projection: &NativeProjectionGuard<'_>,
        key: &NativeKey,
        expected: &NativeCancelSettlementReceipt,
    ) -> anyhow::Result<bool> {
        self.store.acknowledge_cancel_settlement(key, expected)
    }

    #[cfg(feature = "testing")]
    pub(super) fn save_count(&self) -> usize {
        self.store.save_count()
    }
}
