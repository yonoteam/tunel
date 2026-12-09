//! Pending compact and harness-model outcomes.
//!
//! The map holds only the state that matches an outcome to its request by
//! nonce. Every operation releases its lock before returning, so shim writes,
//! registry calls, publications and model-history writes never happen while
//! the pending-outcome lock is held.

use super::shims::ShimWrite;
use super::{commands, Cp, COMMAND_NOT_CONNECTED};
use crate::adapter::CpToShim;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

pub(crate) struct Pending<T> {
    pub(crate) model_id: String,
    /// Milliseconds since the epoch. A periodic sweep compares it with the
    /// current time, because this daemon has no injectable clock and its
    /// deadlines are swept, not scheduled. Tests move it into the past.
    pub(crate) asked_at: u64,
    pub(crate) value: T,
}

pub(crate) struct PendingOutcomes<T> {
    deadline: Duration,
    entries: Mutex<HashMap<String, Pending<T>>>,
    /// Requests past the deadline whose outcome is still accepted, as
    /// resident id to nonce. A compaction can outlast its deadline, and the
    /// phone keeps showing it in progress after `Unanswered`. One per
    /// resident, replaced by that resident's next request, so the map is
    /// bounded by the residents that have had one.
    late: Mutex<HashMap<String, String>>,
}

impl<T> PendingOutcomes<T> {
    pub(crate) fn new(deadline: Duration) -> Self {
        Self {
            deadline,
            entries: Mutex::new(HashMap::new()),
            late: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn insert(&self, nonce: &str, model_id: &str, value: T, now: u64) {
        self.late.lock().expect("late outcomes").remove(model_id);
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

    /// [`Self::take_expired`], remembering each expired request as late so
    /// [`Self::take_late`] still accepts its outcome.
    pub(crate) fn take_expired_keeping_late(&self, now: u64) -> Vec<(String, Pending<T>)> {
        let expired = self.take_expired(now);
        let mut late = self.late.lock().expect("late outcomes");
        for (nonce, pending) in &expired {
            late.insert(pending.model_id.clone(), nonce.clone());
        }
        expired
    }

    /// Whether `nonce` is the resident's late request, forgetting it if so:
    /// a late outcome is accepted once.
    pub(crate) fn take_late(&self, model_id: &str, nonce: &str) -> bool {
        let mut late = self.late.lock().expect("late outcomes");
        if late.get(model_id).map(String::as_str) != Some(nonce) {
            return false;
        }
        late.remove(model_id);
        true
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
    /// The result is `Unanswered`, never `Failed`: as far as this daemon can
    /// tell, nothing has failed. A long compaction can still be running, so
    /// the request is kept as late and its outcome, when the harness sends
    /// one, is still published. The phone keeps the request in progress
    /// until then, or until the resident stops.
    pub(crate) fn sweep_expired_compacts(&self) {
        let expired = self
            .pending_compacts
            .take_expired_keeping_late(proto::frame::now_ms());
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

    /// Moves every pending compact's timestamp into the past, so a test can
    /// reach the deadline without waiting for it. `age_pending_approvals`
    /// exists for the same reason: this daemon has no injectable clock.
    #[cfg(feature = "testing")]
    pub(crate) fn age_pending_compacts(&self, by: Duration) {
        self.pending_compacts.age(by);
    }

    /// Only the shim can answer `busy`, because the registry records when a
    /// turn *ended* and no state outside the shim records that one began.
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

    /// The result is `Unanswered`, never `Failed`, for the reason given on
    /// `sweep_expired_compacts`: as far as this daemon can tell, no switch was
    /// attempted. The likeliest cause is a resident whose shim predates the
    /// instruction and dropped it without a reply, so the sentence the phone
    /// shows tells the operator to stop and start the session.
    ///
    /// **Nothing is stored on the record here.** The model choice is written
    /// only when a harness reports that it accepted the switch. An expired
    /// switch leaves the record on the model the resident was already
    /// running, and the next relaunch uses that model, not one no harness
    /// confirmed.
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

    /// Moves every pending switch's timestamp into the past, so a test can
    /// reach the deadline without waiting for it. `age_pending_compacts`
    /// exists for the same reason: this daemon has no injectable clock.
    #[cfg(feature = "testing")]
    pub(crate) fn age_pending_harness_models(&self, by: Duration) {
        self.pending_harness_models.age(by);
    }

    /// The model is stored with the nonce because the outcome carries only the
    /// nonce. Once a harness reports that it accepted the switch, the record's
    /// model is written from the value stored here.
    ///
    /// Only the shim can decide whether a switch can happen now. On one
    /// harness the instruction is a line on the same stdin a turn is using,
    /// and whether a turn is running is state that exists only in the shim.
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

    // The outcome is matched to the pending compact by its nonce, or to the
    // resident's late one, which the deadline acked `Unanswered` while the
    // harness went on compacting. Any other outcome publishes nothing. It is
    // either a duplicate of an outcome already published or an answer to a
    // compact this daemon never sent, and a second ack would reach the phone
    // as a new outcome for a sheet that is already closed.
    pub(super) fn on_compact_outcome(
        &self,
        model_id: String,
        nonce: String,
        ok: bool,
        busy: bool,
        detail: Option<String>,
    ) {
        let known = self.pending_compacts.take(&nonce).is_some()
            || self.pending_compacts.take_late(&model_id, &nonce);
        if known {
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

    // The outcome is matched to the pending switch by its nonce, for the
    // reason given on `on_compact_outcome`. An outcome whose nonce is not
    // pending is either a duplicate of one already published or an answer to
    // a switch this daemon never sent, and a second ack would reach the phone
    // as a new outcome for a sheet that is already closed.
    //
    // **The model choice is stored here and nowhere earlier.** A model
    // written to the record when the switch was sent would be applied again
    // on every later relaunch of a session that refused it, so a switch the
    // harness rejected would silently set the model of every turn after the
    // next stop.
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
                        // The harness switched models, and only the registry
                        // write failed. The failure is logged and the ack
                        // still reports acceptance, because a `Failed` result
                        // would tell the operator the harness refused. The
                        // switch took effect, and only the next relaunch
                        // will not use the new model.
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
            // A model the harness accepted is one the operator used, so the
            // launch wheel lists it first next time. The write happens after
            // the ack, so the file write never delays the sheet's outcome.
            if let Some(row) = row {
                self.usage.launch_models().record(row, &pending.value);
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
