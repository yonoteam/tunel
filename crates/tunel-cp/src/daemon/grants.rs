//! The durable store of write-grant operations and their phases, and the set
//! of operation ids a grant worker has claimed. Only the singleton daemon opens
//! the store (see `daemon_parts.rs`).

use super::daemon_parts::lock_as;
use crate::grant::{
    GrantOperation, GrantPhase, GrantRequestResult, GrantStore, GrantStoreError,
    GrantTransitionEffect, GrantTransitionEvidence,
};
use std::collections::HashSet;
use std::sync::{LockResult, Mutex, MutexGuard};

pub(super) struct Grants {
    store: Mutex<GrantStore>,
    /// Operation ids that a running grant worker has claimed. The set is not a
    /// queue. A grant is retried from its durable phase in the store, never
    /// from this set.
    workers: Mutex<HashSet<String>>,
}

/// It exposes only the operations the
/// daemon performs on write grants.
pub(super) struct GrantsLocked<'a>(MutexGuard<'a, GrantStore>);

impl Grants {
    pub(super) fn new(store: GrantStore) -> Self {
        Self {
            store: Mutex::new(store),
            workers: Mutex::new(HashSet::new()),
        }
    }

    pub(super) fn lock(&self) -> LockResult<GrantsLocked<'_>> {
        lock_as(&self.store, GrantsLocked)
    }

    pub(super) fn claim_worker(&self, operation_id: &str) -> bool {
        self.workers
            .lock()
            .expect("grant workers")
            .insert(operation_id.to_owned())
    }

    pub(super) fn release_worker(&self, operation_id: &str) {
        self.workers
            .lock()
            .expect("grant workers")
            .remove(operation_id);
    }

    #[cfg(feature = "testing")]
    pub(super) fn worker_claims(&self) -> usize {
        self.workers.lock().expect("grant workers").len()
    }
}

impl GrantsLocked<'_> {
    pub(super) fn get(&self, id: &str) -> Option<&GrantOperation> {
        self.0.get(id)
    }

    pub(super) fn operations(&self) -> impl Iterator<Item = &GrantOperation> {
        self.0.operations()
    }

    pub(super) fn pending_outcome_notices(&self, owner_id: &str) -> Vec<GrantOperation> {
        self.0.pending_outcome_notices(owner_id)
    }

    pub(super) fn begin_outcome_notice_dispatch(&mut self, id: &str) -> anyhow::Result<bool> {
        self.0.begin_outcome_notice_dispatch(id)
    }

    pub(super) fn release_outcome_notice(&mut self, id: &str) -> anyhow::Result<bool> {
        self.0.release_outcome_notice(id)
    }

    pub(super) fn acknowledge_outcome_notice(&mut self, id: &str) -> anyhow::Result<bool> {
        self.0.acknowledge_outcome_notice(id)
    }

    pub(super) fn request_revalidated(
        &mut self,
        proof: super::approvals::RevalidatedGrant<'_>,
    ) -> anyhow::Result<GrantRequestResult> {
        self.0.request_revalidated(proof)
    }

    #[cfg(feature = "testing")]
    pub(super) fn request(
        &mut self,
        operation: GrantOperation,
    ) -> anyhow::Result<GrantRequestResult> {
        self.0.request(operation)
    }

    pub(super) fn compare_and_set(
        &mut self,
        id: &str,
        expected: GrantPhase,
        next: GrantPhase,
        evidence: GrantTransitionEvidence,
    ) -> Result<GrantTransitionEffect, GrantStoreError> {
        self.0.compare_and_set(id, expected, next, evidence)
    }
}
