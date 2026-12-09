//! Coordinator messaging: the exchange registry (which principal may reply to
//! which) and the message journal (every coordinator message, its outcome and
//! its projection receipts). Only the singleton daemon opens these stores (see
//! `daemon_parts.rs`).
//!
//! Two gates serialise the writes. Coordinator admission serialises the
//! capacity decision, which reads both files, with every message append,
//! outcome transition and exchange reservation. Message projection serialises
//! the projection existence checks, trace appends and receipts. Each is taken
//! only through a method returning its guard, and the store operations that
//! need a gate take that guard as a parameter, so none can be called without
//! it. Reads need neither.

use super::daemon_parts::lock_as;
#[cfg(debug_assertions)]
use super::lock_order::{Held, Rank};
use crate::exchange::{
    CoordinatorPrincipal, ExchangeMetadata, ExchangeRegistry, ExchangeReservation, ReplyPrincipal,
};
use crate::message_journal::{
    MessageDraft, MessageJournal, MessageOutcome, MessageProjection, MessageRecord,
    OutcomeReconciliation, OutcomeTransitionResult, TraceDeletionReady,
};
use std::sync::{LockResult, Mutex, MutexGuard};

pub(super) struct Messaging {
    exchange: Mutex<ExchangeRegistry>,
    journal: Mutex<MessageJournal>,
    /// Serialises the capacity decision, which reads both files, with the
    /// message append that follows it.
    admission: Mutex<()>,
    /// Serialises projection existence checks, trace appends and receipts.
    projection: Mutex<()>,
}

/// The only way to obtain one is
/// [`Messaging::admit`]. Journal appends and outcome transitions, and
/// exchange reservations, commits and participant removal, take it as a
/// parameter.
pub(super) struct AdmissionGuard<'a> {
    #[cfg(debug_assertions)]
    _order: Held,
    _held: MutexGuard<'a, ()>,
}

/// The only way to obtain one is
/// [`Messaging::project`]. Projection receipts and the functions that project
/// while the caller owns this gate take it as a parameter.
pub(super) struct MessageProjectionGuard<'a> {
    #[cfg(debug_assertions)]
    _order: Held,
    _held: MutexGuard<'a, ()>,
}

/// It exposes only the operations
/// the daemon performs on exchanges.
pub(super) struct ExchangeLocked<'a>(MutexGuard<'a, ExchangeRegistry>);

/// It exposes only the operations
/// the daemon performs on coordinator messages.
pub(super) struct JournalLocked<'a>(MutexGuard<'a, MessageJournal>);

impl Messaging {
    pub(super) fn new(exchange: ExchangeRegistry, journal: MessageJournal) -> Self {
        Self {
            exchange: Mutex::new(exchange),
            journal: Mutex::new(journal),
            admission: Mutex::new(()),
            projection: Mutex::new(()),
        }
    }

    pub(super) fn admit(&self) -> AdmissionGuard<'_> {
        AdmissionGuard {
            #[cfg(debug_assertions)]
            _order: Held::enter(Rank::CoordinatorAdmission, &self.admission, None),
            _held: self.admission.lock().expect("coordinator admission gate"),
        }
    }

    pub(super) fn project(&self) -> MessageProjectionGuard<'_> {
        MessageProjectionGuard {
            #[cfg(debug_assertions)]
            _order: Held::enter(Rank::MessageProjection, &self.projection, None),
            _held: self.projection.lock().expect("message projection gate"),
        }
    }

    pub(super) fn lock_exchange(&self) -> LockResult<ExchangeLocked<'_>> {
        lock_as(&self.exchange, ExchangeLocked)
    }

    pub(super) fn lock_journal(&self) -> LockResult<JournalLocked<'_>> {
        lock_as(&self.journal, JournalLocked)
    }
}

impl ExchangeLocked<'_> {
    pub(super) fn reserve_coordinator_exchange(
        &self,
        _admission: &AdmissionGuard<'_>,
        coordinator: &CoordinatorPrincipal,
        recipient_id: &str,
        reply_principal: ReplyPrincipal,
    ) -> anyhow::Result<ExchangeReservation> {
        self.0
            .reserve_coordinator_exchange(coordinator, recipient_id, reply_principal)
    }

    pub(super) fn commit_coordinator_exchange(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        reservation: ExchangeReservation,
        message_id: &str,
    ) -> anyhow::Result<ExchangeMetadata> {
        self.0.commit_coordinator_exchange(reservation, message_id)
    }

    pub(super) fn authorize_reply(
        &self,
        exchange_id: &str,
        caller: &ReplyPrincipal,
    ) -> anyhow::Result<ExchangeMetadata> {
        self.0.authorize_reply(exchange_id, caller)
    }

    pub(super) fn forget_participant(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        model_id: &str,
    ) -> anyhow::Result<usize> {
        self.0.forget_participant(model_id)
    }

    pub(super) fn forget_participants(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        model_ids: &[String],
    ) -> anyhow::Result<()> {
        self.0.forget_participants(model_ids)
    }

    pub(super) fn ensure_forget_capacity(&self, model_id: &str) -> anyhow::Result<()> {
        self.0.ensure_forget_capacity(model_id)
    }

    pub(super) fn ensure_forget_capacity_many(&self, model_ids: &[String]) -> anyhow::Result<()> {
        self.0.ensure_forget_capacity_many(model_ids)
    }
}

impl JournalLocked<'_> {
    pub(super) fn append_pending(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        draft: MessageDraft,
    ) -> anyhow::Result<MessageRecord> {
        self.0.append_pending(draft)
    }

    pub(super) fn get(&self, message_id: &str) -> anyhow::Result<Option<MessageRecord>> {
        self.0.get(message_id)
    }

    pub(super) fn participant_is_retired(&self, participant_id: &str) -> anyhow::Result<bool> {
        self.0.participant_is_retired(participant_id)
    }

    pub(super) fn mark_dispatch_started(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        message_id: &str,
    ) -> anyhow::Result<()> {
        self.0.mark_dispatch_started(message_id)
    }

    pub(super) fn transition_outcome(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        message_id: &str,
        next: MessageOutcome,
        at_ms: u64,
    ) -> anyhow::Result<OutcomeTransitionResult> {
        self.0.transition_outcome(message_id, next, at_ms)
    }

    pub(super) fn reconciliation_work(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        now_ms: u64,
    ) -> anyhow::Result<Vec<OutcomeReconciliation>> {
        self.0.reconciliation_work(now_ms)
    }

    pub(super) fn projection_work(&self) -> anyhow::Result<Vec<MessageProjection>> {
        self.0.projection_work()
    }

    pub(super) fn record_projection_receipt(
        &mut self,
        _projection: &MessageProjectionGuard<'_>,
        message_id: &str,
        participant_id: &str,
        outcome: MessageOutcome,
        version: u16,
    ) -> anyhow::Result<bool> {
        self.0
            .record_projection_receipt(message_id, participant_id, outcome, version)
    }

    pub(super) fn retire_participant(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        participant_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<Vec<String>> {
        self.0.retire_participant(participant_id, at_ms)
    }

    pub(super) fn retire_participants(
        &mut self,
        _admission: &AdmissionGuard<'_>,
        participant_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0.retire_participants(participant_ids, at_ms)
    }

    pub(super) fn ensure_retirement_capacity(
        &self,
        participant_id: &str,
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0.ensure_retirement_capacity(participant_id, at_ms)
    }

    pub(super) fn ensure_retirement_capacity_many(
        &self,
        participant_ids: &[String],
        at_ms: u64,
    ) -> anyhow::Result<()> {
        self.0
            .ensure_retirement_capacity_many(participant_ids, at_ms)
    }

    pub(super) fn trace_deletion_ready(
        &self,
        participant_id: &str,
    ) -> anyhow::Result<Option<TraceDeletionReady>> {
        self.0.trace_deletion_ready(participant_id)
    }
}
