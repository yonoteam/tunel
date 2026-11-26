//! The forget tombstones: for each resident being removed, a durable record
//! that the removal has begun and the last phase it completed. Only the
//! singleton daemon opens the store (see `daemon_parts.rs`).

use super::daemon_parts::lock_as;
use crate::message_journal::TraceDeletionReady;
use crate::retirement::{RetirementPhase, RetirementRecord, RetirementStore};
use std::sync::{LockResult, Mutex, MutexGuard};

pub(super) struct Retirement {
    store: Mutex<RetirementStore>,
}

/// A guard over the locked retirement store. It exposes only the operations
/// the daemon performs on retirements.
pub(super) struct RetirementLocked<'a>(MutexGuard<'a, RetirementStore>);

impl Retirement {
    pub(super) fn new(store: RetirementStore) -> Self {
        Self {
            store: Mutex::new(store),
        }
    }

    pub(super) fn lock(&self) -> LockResult<RetirementLocked<'_>> {
        lock_as(&self.store, RetirementLocked)
    }
}

impl RetirementLocked<'_> {
    pub(super) fn begin_retirement(
        &mut self,
        model_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        self.0.begin_retirement(model_id, at_ms)
    }

    pub(super) fn begin_retirements(
        &mut self,
        model_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0.begin_retirements(model_ids, at_ms)
    }

    pub(super) fn get(&self, model_id: &str) -> anyhow::Result<Option<RetirementRecord>> {
        self.0.get(model_id)
    }

    pub(super) fn records(&self) -> Vec<RetirementRecord> {
        self.0.records()
    }

    pub(super) fn advance(
        &mut self,
        model_id: &str,
        completed_phase: RetirementPhase,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        self.0.advance(model_id, completed_phase, at_ms)
    }

    pub(super) fn advance_many(
        &mut self,
        model_ids: &[String],
        completed_phase: RetirementPhase,
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0.advance_many(model_ids, completed_phase, at_ms)
    }

    pub(super) fn advance_trace_deleted(
        &mut self,
        model_id: &str,
        evidence: &TraceDeletionReady,
        at_ms: u64,
    ) -> anyhow::Result<RetirementRecord> {
        self.0.advance_trace_deleted(model_id, evidence, at_ms)
    }

    pub(super) fn advance_trace_deleted_many(
        &mut self,
        evidence: &[(String, TraceDeletionReady)],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0.advance_trace_deleted_many(evidence, at_ms)
    }

    pub(super) fn permits_state_recreation(&self, model_id: &str) -> anyhow::Result<bool> {
        self.0.permits_state_recreation(model_id)
    }
}
