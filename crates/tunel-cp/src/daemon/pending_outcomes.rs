//! Pending compact and harness-model outcomes.
//!
//! The map owns only correlation state. Every operation drops its lock before
//! returning, so shim writes, registry calls, publications, and model-history
//! writes cannot happen while the pending-outcome lock is held.

use super::shims::ShimWrite;
use super::{commands, Cp, COMMAND_NOT_CONNECTED};
use crate::adapter::CpToShim;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

pub(crate) struct Pending<T> {
    pub(crate) model_id: String,
    /// Milliseconds since the epoch, aged rather than timed — this daemon has
    /// no injectable clock and its deadlines are swept, not scheduled.
    pub(crate) asked_at: u64,
    pub(crate) value: T,
}

pub(crate) struct PendingOutcomes<T> {
    deadline: Duration,
    entries: Mutex<HashMap<String, Pending<T>>>,
}

impl<T> PendingOutcomes<T> {
    pub(crate) fn new(deadline: Duration) -> Self {
        Self {
            deadline,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn insert(&self, nonce: &str, model_id: &str, value: T, now: u64) {
        self.entries.lock().expect("pending outcomes").insert(
            nonce.to_string(),
            Pending {
                model_id: model_id.to_string(),
                asked_at: now,
                value,
            },
        );
    }

    pub(crate) fn take(&self, nonce: &str) -> Option<Pending<T>> {
        self.entries.lock().expect("pending outcomes").remove(nonce)
    }

    pub(crate) fn take_expired(&self, now: u64) -> Vec<(String, Pending<T>)> {
        let cutoff = self.deadline.as_millis() as u64;
        let mut pending = self.entries.lock().expect("pending outcomes");
        let done: Vec<String> = pending
            .iter()
            .filter(|(_, p)| now.saturating_sub(p.asked_at) >= cutoff)
            .map(|(nonce, _)| nonce.clone())
            .collect();
        done.into_iter()
            .filter_map(|nonce| pending.remove(&nonce).map(|entry| (nonce, entry)))
            .collect()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn age(&self, by: Duration) {
        let mut pending = self.entries.lock().expect("pending outcomes");
        for entry in pending.values_mut() {
            entry.asked_at = entry.asked_at.saturating_sub(by.as_millis() as u64);
        }
    }
}

impl Cp {
    /// Delivers Noise-authenticated chat over the live shim.
    /// Tells the operator that nothing answered, for every compact whose
    /// deadline has passed.
    ///
    /// The word is `Unanswered` and never `Failed`: nothing was attempted. The
    /// likeliest cause is a resident whose shim predates the instruction and
    /// drops it silently, which is why the sentence the phone shows for this is
    /// about stopping and starting the session rather than about a compaction
    /// that went wrong.
    pub(crate) fn sweep_expired_compacts(&self) {
        let expired = self.pending_compacts.take_expired(proto::frame::now_ms());
        for (nonce, pending) in expired {
            if let Err(err) = self.publish(commands::frame_for_compact_ack(
                &pending.model_id,
                &nonce,
                proto::payload::CompactResult::Unanswered,
                None,
            )) {
                tracing::warn!(error = %err, "an unanswered compact could not be acked");
            }
        }
    }

    /// Moves every pending compact's stamp into the past, so the deadline can be
    /// exercised without waiting one out. Mirrors `age_pending_approvals`, which
    /// exists for the same reason: there is no injectable clock here.
    #[cfg(feature = "testing")]
    pub(crate) fn age_pending_compacts(&self, by: Duration) {
        self.pending_compacts.age(by);
    }

    /// Notes a compact as awaiting its answer, and hands it to the shim.
    ///
    /// The shim is the only process that can say `busy`: the registry records
    /// when a turn *ended* and nothing anywhere records that one began.
    pub(crate) fn send_compact_to_resident(
        &self,
        model_id: &str,
        nonce: &str,
    ) -> anyhow::Result<()> {
        let msg = CpToShim::Compact {
            nonce: nonce.to_string(),
        };
        self.send_holding_pending(&self.pending_compacts, model_id, nonce, (), &msg)
    }

    /// Tells the operator that nothing answered, for every model switch whose
    /// deadline has passed.
    ///
    /// `Unanswered` and never `Failed`, for the reason the compact sweep says
    /// it: nothing was attempted as far as anything here can tell. The likeliest
    /// cause is a resident whose shim predates the instruction and dropped it in
    /// silence, which is why the sentence the phone shows for this is about
    /// stopping and starting the session.
    ///
    /// **Nothing is stored on the record here.** The choice is written only
    /// when a harness says it took the switch, so a switch that expired leaves
    /// the resident on the model it was already running — and the next relaunch
    /// carries that one, not a model nothing ever confirmed.
    pub(crate) fn sweep_expired_harness_models(&self) {
        let expired = self
            .pending_harness_models
            .take_expired(proto::frame::now_ms());
        for (nonce, pending) in expired {
            if let Err(err) = self.publish(commands::frame_for_harness_model_ack(
                &pending.model_id,
                &nonce,
                proto::payload::HarnessModelResult::Unanswered,
                None,
            )) {
                tracing::warn!(error = %err, "an unanswered model switch could not be acked");
            }
        }
    }

    /// Moves every pending switch's stamp into the past, so the deadline can be
    /// exercised without waiting one out. Mirrors `age_pending_compacts`, which
    /// exists for the same reason: there is no injectable clock here.
    #[cfg(feature = "testing")]
    pub(crate) fn age_pending_harness_models(&self, by: Duration) {
        self.pending_harness_models.age(by);
    }

    /// Notes a model switch as awaiting its answer, and hands it to the shim.
    ///
    /// The model is remembered with the nonce because the outcome quotes only
    /// the nonce, and the choice is stored on the record from what is held
    /// here once a harness says it took it.
    ///
    /// Whether a switch can happen at all right now is the shim's answer and
    /// not this one's: on one harness the instruction is a line on the same
    /// stdin a turn is using, and whether a turn is running is state that
    /// exists nowhere but the shim.
    pub(crate) fn send_harness_model_to_resident(
        &self,
        model_id: &str,
        harness_model: &str,
        nonce: &str,
    ) -> anyhow::Result<()> {
        let msg = CpToShim::SetHarnessModel {
            harness_model: harness_model.to_string(),
            nonce: nonce.to_string(),
        };
        self.send_holding_pending(
            &self.pending_harness_models,
            model_id,
            nonce,
            harness_model.to_string(),
            &msg,
        )
    }

    fn send_holding_pending<T>(
        &self,
        store: &PendingOutcomes<T>,
        model_id: &str,
        nonce: &str,
        value: T,
        msg: &CpToShim,
    ) -> anyhow::Result<()> {
        store.insert(nonce, model_id, value, proto::frame::now_ms());
        match self.shims.send(model_id, msg) {
            ShimWrite::Sent => Ok(()),
            ShimWrite::NotConnected => {
                store.take(nonce);
                Err(anyhow::anyhow!(COMMAND_NOT_CONNECTED))
            }
            ShimWrite::Failed(err) => {
                store.take(nonce);
                Err(err)
            }
        }
    }

    // Correlated against the pending compact that quoted this nonce.
    // An outcome for a nonce nobody is holding acks nothing: it is
    // either a duplicate of one already answered or an answer to a
    // compact this daemon never sent, and a second ack would land on
    // the phone as a fresh outcome for a sheet already closed.
    pub(super) fn on_compact_outcome(
        &self,
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    ) {
        let known = self.pending_compacts.take(&nonce);
        if known.is_some() {
            let result = if ok {
                proto::payload::CompactResult::Compacted
            } else if busy {
                proto::payload::CompactResult::Busy
            } else {
                proto::payload::CompactResult::Failed
            };
            if let Err(err) = self.publish(commands::frame_for_compact_ack(
                &model_id,
                &nonce,
                result,
                detail.as_deref(),
            )) {
                tracing::warn!(model_id, error = %err, "a compact outcome could not be acked");
            }
        }
    }

    // Correlated against the pending switch that quoted this nonce, for
    // the reason the compact arm above gives: an outcome nobody is
    // holding is either a duplicate of one already answered or an
    // answer to a switch this daemon never sent, and a second ack lands
    // on the phone as a fresh outcome for a sheet already closed.
    //
    // **The choice is stored here and nowhere earlier.** A model
    // written to the record when the switch was sent would be
    // re-applied on every later relaunch of a session that refused it,
    // so a tap the harness threw away would quietly become the terms of
    // every turn after the next stop.
    pub(super) fn on_harness_model_outcome(
        &self,
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    ) {
        let known = self.pending_harness_models.take(&nonce);
        if let Some(pending) = known {
            let result = if ok {
                proto::payload::HarnessModelResult::Accepted
            } else if busy {
                proto::payload::HarnessModelResult::Busy
            } else {
                proto::payload::HarnessModelResult::Failed
            };
            let mut row = None;
            if ok {
                let stored = self.registry.with(|registry| {
                    registry.set_harness_model(&model_id, &pending.value)?;
                    Ok(registry
                        .get(&model_id)
                        .map(|r| crate::launch_models::LaunchRow {
                            harness: r.harness,
                            provider: r.provider,
                        }))
                });
                match stored {
                    Ok(found) => row = found,
                    Err(err) => {
                        // The switch happened; only the record of it did
                        // not. Said out loud rather than turned into a
                        // failure the operator would read as the harness
                        // refusing, because what they asked for was done —
                        // it is the next relaunch that will not carry it.
                        tracing::warn!(
                            model_id,
                            harness_model = %pending.value,
                            error = %err,
                            "a resident took a model switch but the choice could not be stored; a relaunch will not carry it"
                        );
                    }
                }
            }
            if let Err(err) = self.publish(commands::frame_for_harness_model_ack(
                &model_id,
                &nonce,
                result,
                detail.as_deref(),
            )) {
                tracing::warn!(model_id, error = %err, "a model switch outcome could not be acked");
            }
            // A model the harness took is one the operator used, so
            // the launch wheel offers it first next time. After the
            // ack, so the file write never delays the sheet's answer.
            if let Some(row) = row {
                self.launch_models().record(row, &pending.value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PendingOutcomes;
    use std::time::Duration;

    #[test]
    fn take_returns_an_entry_once() {
        let pending = PendingOutcomes::new(Duration::from_millis(100));
        pending.insert("n1", "m", 7, 0);

        let entry = pending.take("n1").expect("the entry is present");
        assert_eq!(entry.model_id, "m");
        assert_eq!(entry.asked_at, 0);
        assert_eq!(entry.value, 7);
        assert!(pending.take("n1").is_none());
    }

    #[test]
    fn a_second_insert_of_one_nonce_replaces_the_first() {
        let pending = PendingOutcomes::new(Duration::from_millis(100));
        pending.insert("n1", "m", 1, 0);
        pending.insert("n1", "m", 2, 1);

        assert_eq!(pending.take("n1").expect("the replacement").value, 2);
    }

    #[test]
    fn take_expired_takes_exactly_the_entries_at_or_past_the_deadline() {
        let pending = PendingOutcomes::new(Duration::from_millis(100));
        pending.insert("a", "m", (), 0);
        pending.insert("b", "m", (), 1);
        pending.insert("c", "m", (), 50);
        pending.insert("d", "m", (), 500);

        let at_deadline = pending.take_expired(100);
        assert_eq!(at_deadline.len(), 1);
        assert_eq!(at_deadline[0].0, "a");

        let just_after = pending.take_expired(101);
        assert_eq!(just_after.len(), 1);
        assert_eq!(just_after[0].0, "b");

        assert!(pending.take("c").is_some());
        assert!(pending.take("d").is_some());
    }

    #[cfg(feature = "testing")]
    #[test]
    fn age_moves_every_entry_into_the_past() {
        let pending = PendingOutcomes::new(Duration::from_millis(100));
        pending.insert("n1", "m", (), 1_000);

        pending.age(Duration::from_millis(200));

        let expired = pending.take_expired(1_000);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, "n1");
    }
}
