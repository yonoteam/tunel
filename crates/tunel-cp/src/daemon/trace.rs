//! The trace-activity map, kept apart from the rest of `Cp`.
//!
//! `activity` holds each resident's output since the last heartbeat registry
//! write. `last_models` is the last activity map actually published, kept so
//! that an identical body is not published again and the phone does not
//! redraw. Only this type accesses either. Like `Outbox` and `RegistryGate`,
//! this type holds none of its collaborators (the outbox, the store, the
//! registry gate, the launcher) as fields. Each is a parameter of the call
//! that needs it, so this type cannot be extended to reach state that another
//! component owns exclusively, such as the pending-approvals map of the
//! approvals component.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use proto::frame::now_ms;
use proto::link::CpToTun;
use proto::payload::{Activity, ServerPayload as _, MODELS};
use proto::push::PushKind;

use crate::found::FoundProcess;
use crate::registry::Registry;
use crate::store::TraceStore;

use super::outbox::Outbox;
use super::registry_gate::RegistryGate;

pub(crate) struct Trace {
    /// Each resident's latest trace time and disk bytes, collected between
    /// heartbeat registry writes.
    activity: Mutex<HashMap<String, (u64, u64)>>,
    /// The last published activity map, compared against so an identical map
    /// is not published again and does not cause a redraw.
    last_models: Mutex<Option<Activity>>,
    disk_warnings: Mutex<Vec<proto::payload::DiskWarning>>,
    /// Each shim's latest report of how full its harness's context is.
    ///
    /// It is held here rather than in the registry, and in memory rather than
    /// on disk, for two separate reasons. The registry file is rewritten on
    /// every change, and this number changes every turn. The stop path must
    /// be able to load that file, and rewriting it that often is a risk to
    /// take for a gauge. And a reading kept across a restart would be a stale
    /// number shown as current: after a restart no shim has reported yet, and
    /// "not reported" is the true answer.
    ///
    /// It is on `Trace` because [`Trace::publish_models_if_changed`] is the
    /// one function that *both* places composing the map call: the heartbeat
    /// and [`Trace::publish_models_now`]. Merging the reading anywhere else
    /// would leave one path publishing rows without it, and because
    /// publication compares maps, each approval arriving would switch every
    /// gauge to a dash and the next tick would switch it back.
    context: Mutex<HashMap<String, ContextReading>>,
    /// Each shim's latest report of the model its harness is running and the
    /// models it offers.
    ///
    /// **This is the reported model, not the chosen one.** The operator's
    /// choice is durable and stored on the resident's registry record, because
    /// it must persist across a stop and be applied again on every relaunch.
    /// This is the harness's own report, held here for the same reasons as
    /// [`Trace::context`]: it changes without the registry changing, and a
    /// value kept across a restart would be a stale name shown as current
    /// when the true answer is that no shim has reported yet. A shim reports
    /// again after every reconnect, so the value is restored without action.
    ///
    /// It is on `Trace` for the same reason as [`Trace::context`]:
    /// [`Trace::publish_models_if_changed`] is the one function both places
    /// composing the map call, and a merge at either place instead would
    /// leave the other publishing rows with no model.
    harness_models: Mutex<HashMap<String, HarnessModelReport>>,
    /// Residents for which this process has ordered a kill that has not yet
    /// finished.
    ///
    /// **This is not a lifecycle state, and it must never become one.** The
    /// states are what the record on disk says, and a record must never claim
    /// that a resident is being stopped: if the process running the kill died
    /// during it, nothing would clear that claim, and every control on the
    /// phone refuses a row stuck in the middle of a kill. This set describes
    /// *this process*. It is written here, read when the map is published,
    /// and lost when the process exits, which is exactly how long the claim
    /// is true.
    ///
    /// It is on `Trace` for the same reason as [`Trace::context`]: the merge
    /// happens inside [`Trace::publish_models_if_changed`], the one function
    /// both places composing the map call, so neither can publish a row that
    /// omits a running kill.
    kills_in_flight: Mutex<HashSet<String>>,
    /// The operator-facing reason a stop is delayed, for residents where the
    /// sweep has observed a delay.
    ///
    /// Only the sweep writes it, because only the sweep checks: a unit still
    /// `deactivating` long after the signal still has processes running. It
    /// is never written merely because a stop was requested. Almost every
    /// stop finishes in well under a second, and a sentence on every one of
    /// them would be ignored.
    settling: Mutex<HashMap<String, String>>,
    /// The Claude Code processes the last scan found in each running
    /// resident's unit, by owner.
    ///
    /// It is held only in memory, because a found process is not a resident
    /// and the registry refuses to hold one. Every scan rebuilds it whole, so
    /// a process that exited is removed at the next scan.
    ///
    /// It is on `Trace` for the same reason as [`Trace::context`]: the rows
    /// are added inside [`Trace::publish_models_if_changed`], the one function
    /// both places composing the map call, so neither can publish a map
    /// without them. Otherwise each approval arriving would remove every found
    /// row and the next tick would add them back.
    found: Mutex<BTreeMap<String, Vec<FoundProcess>>>,
}

/// A shim's latest report about its harness's model.
///
/// The fields arrive together and are kept together, because neither the
/// model nor the list is useful alone. A picker cannot draw a row per model from the current model
/// alone, and a current model with no alternatives offers no choice.
///
/// `harness_model` is `None` when the harness has not named a model. That
/// stays distinct from every name, because the screen explains it with its
/// own sentence, as it does for a context reading with no window size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HarnessModelReport {
    pub(crate) harness_model: Option<String>,
    /// Model names in the harness's own vocabulary, not translated. Every
    /// consumer treats an empty list as absent (nothing to offer), so an empty
    /// list never reaches a row, and the control plane refuses a switch
    /// against it exactly as it refuses one with no report.
    pub(crate) available: Vec<String>,
    /// The same models with their names. Empty from a shim that sends no
    /// names, and then omitted from the row, so the phone shows the ids.
    pub(crate) entries: Vec<proto::payload::HarnessModelEntry>,
}

/// A shim's latest report about its harness's context.
///
/// `window` and `pct` are independent: either can be absent without the
/// other. A harness can report
/// what it has used without reporting its window size, and then there is no
/// percentage. That case must stay distinct from a resident that never
/// reported, because the operator is shown a different sentence for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextReading {
    pub(crate) used: u64,
    pub(crate) window: Option<u64>,
    pub(crate) pct: Option<u16>,
    pub(crate) threshold_pct: Option<u16>,
}

impl Trace {
    pub(crate) fn new() -> Self {
        Self {
            activity: Mutex::new(HashMap::new()),
            last_models: Mutex::new(None),
            disk_warnings: Mutex::new(Vec::new()),
            context: Mutex::new(HashMap::new()),
            harness_models: Mutex::new(HashMap::new()),
            kills_in_flight: Mutex::new(HashSet::new()),
            settling: Mutex::new(HashMap::new()),
            found: Mutex::new(BTreeMap::new()),
        }
    }

    /// Records that a resident produced output, without writing the registry
    /// file. `fold_activity` writes it later.
    fn note_activity(&self, model_id: &str, ts: u64, disk_bytes: u64) {
        self.activity
            .lock()
            .expect("activity")
            .insert(model_id.to_string(), (ts, disk_bytes));
    }

    /// Queues a push notification in the capped outbox, where a push is a
    /// must-keep message.
    /// `Some(model_id)` targets the devices opted into that session, and
    /// `None` reports a server-wide failure to every device.
    pub(crate) fn notify(
        &self,
        outbox: &Outbox,
        model_id: Option<&str>,
        name: Option<&str>,
        kind: PushKind,
    ) {
        outbox.queue(CpToTun::Notify {
            device_id: None,
            model_id: model_id.map(|s| s.to_string()),
            kind: kind.into(),
            name: name.map(str::to_owned),
        });
    }

    /// Persists one harness record. On failure it calls `on_store_failure`,
    /// a best-effort stop, because the resident must not continue acting
    /// without a durable trace. A failed registry lookup or stop can still
    /// leave the resident running. The stop's result is returned beside the
    /// store's error, so a caller with more work to do can distinguish a
    /// confirmed stop from an unconfirmed one.
    pub(crate) fn record_trace<R>(
        &self,
        outbox: &Outbox,
        store: &TraceStore,
        model_id: &str,
        record: serde_json::Value,
        on_store_failure: impl FnOnce() -> R,
    ) -> Result<(), (anyhow::Error, R)> {
        let channel = format!("trace/{model_id}");
        if let Err(e) = outbox.publish(
            store,
            super::frame(&channel, Some(model_id), "trace", record),
        ) {
            // A confirmed kill is applied to the lifecycle and decides the
            // record's next state. An unconfirmed kill proves nothing about
            // liveness and changes no state. The store-failure notification
            // is sent either way.
            //
            // The kill's pending trace mark is left for the reconciliation pass
            // rather than drained here. This branch runs only because the
            // store just refused a write, so writing the mark now would almost
            // certainly fail too. By the time the pass runs, either the store
            // works and the mark is appended, or it does not and an earlier
            // attempt would not have succeeded either.
            let stopped = on_store_failure();
            // The store is shared, so the failure is server-wide and the
            // notification goes to every device, not only those opted into
            // this session.
            self.notify(outbox, None, None, PushKind::TraceStoreFailed);
            return Err((e, stopped));
        }
        // Only a durably stored record counts as activity.
        self.note_activity(model_id, now_ms(), store.disk_bytes(&channel));
        Ok(())
    }

    /// Persists a control-plane-authored bookkeeping record through the same
    /// store and outbox `record_trace` uses, but without its escalation to a
    /// kill on failure.
    ///
    /// The kill applies to the harness's own output: a resident whose output
    /// cannot be recorded must not continue acting unobserved. A marker about
    /// the *session* (a lifecycle mark recorded by a transition and appended
    /// from the registry by `Cp::drain_owed`) is different. The harness did
    /// not produce it, and whether the harness is observed does not depend on
    /// it. A pick-up's mark in particular is written when a *just-relaunched*
    /// resident's shim sends its first message. Killing that resident because
    /// a note about its own relaunch could not be written would be strictly
    /// worse than the note's absence.
    ///
    /// It still notifies on failure. The store is shared, so an operator
    /// watching any session needs to know the store is failing. It is the
    /// same notification `record_trace` sends on the same condition, without
    /// the kill, which applies only to a harness's own output.
    pub(crate) fn record_marker(
        &self,
        outbox: &Outbox,
        store: &TraceStore,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        let channel = format!("trace/{model_id}");
        if let Err(e) = outbox.publish(
            store,
            super::frame(&channel, Some(model_id), "trace", record),
        ) {
            tracing::warn!(
                model_id,
                error = %e,
                "a handoff-boundary marker could not be recorded in the trace"
            );
            self.notify(outbox, None, None, PushKind::TraceStoreFailed);
            return Err(e);
        }
        self.note_activity(model_id, now_ms(), store.disk_bytes(&channel));
        Ok(())
    }

    /// Records a shim's report of how full its harness's context is.
    ///
    /// The reading is stored and never published from here. At least one
    /// harness sends its notification several times in a single turn, and a
    /// publish for each would send a control frame for every model request a
    /// resident makes. The next heartbeat publishes the map with the reading.
    pub(crate) fn note_context_usage(&self, model_id: &str, reading: ContextReading) {
        self.context
            .lock()
            .expect("context readings")
            .insert(model_id.to_string(), reading);
    }

    /// Drops a resident's reading, reported model and settling note, so an id
    /// reused after a removal does not show the previous resident's. Ids are
    /// derived from the folder, so a session started again in the same folder
    /// gets the same id, and a stale name would show the previous resident's
    /// model on a conversation that has not reported one.
    pub(crate) fn forget_resident_state(&self, model_id: &str) {
        self.context
            .lock()
            .expect("context readings")
            .remove(model_id);
        self.harness_models
            .lock()
            .expect("harness models")
            .remove(model_id);
        self.clear_settling(model_id);
    }

    /// Records a shim's report of the model its harness runs, and returns
    /// whether the report changed anything.
    ///
    /// The return value decides whether the map is published at once. Unlike
    /// a context reading, which waits for the next heartbeat, this report is
    /// shown in two places (the session's banner and its row in the list), so
    /// otherwise a switch the operator requested could take up to a whole
    /// heartbeat interval to appear. Also unlike a context reading, it does
    /// not change every turn: one harness reports the same name every turn,
    /// so the usual report changes nothing and this returns `false`.
    pub(crate) fn note_harness_model(&self, model_id: &str, report: HarnessModelReport) -> bool {
        let mut held = self.harness_models.lock().expect("harness models");
        if held.get(model_id) == Some(&report) {
            return false;
        }
        held.insert(model_id.to_string(), report);
        true
    }

    /// Returns the models a resident reported it offers, or `None` when it has
    /// reported none.
    ///
    /// An empty list and no report give the same `None` on purpose. A
    /// resident that reported an empty list offers nothing to switch to, which
    /// for a caller is the same fact as no report. A switch is refused in both
    /// cases, and the operator is told the session has not reported which
    /// models it offers, which is true of either.
    pub(crate) fn offered_harness_models(&self, model_id: &str) -> Option<Vec<String>> {
        self.harness_models
            .lock()
            .expect("harness models")
            .get(model_id)
            .filter(|r| !r.available.is_empty())
            .map(|r| r.available.clone())
    }

    /// Adds the reported models to rows the registry built without them.
    ///
    /// It runs inside `publish_models_if_changed`, for the same reason as
    /// [`Trace::with_context_readings`]. At the two places composing the map
    /// instead, whichever place lacked it would publish rows naming no model,
    /// and because publication compares maps, each approval arriving would
    /// empty every banner and the next tick would fill it again.
    ///
    /// An empty offered list is omitted from the row rather than sent empty.
    /// The phone reads an absent list as "not reported", while a sheet drawn
    /// from an empty list is a picker with no entries and no explanation.
    /// Omitting it gives the same screen and sentence as a shim too old to
    /// report models.
    fn with_harness_models(&self, mut map: Activity) -> Activity {
        let reported = self.harness_models.lock().expect("harness models");
        for row in &mut map.models {
            let Some(r) = reported.get(&row.id) else {
                continue;
            };
            row.harness_model = r.harness_model.clone();
            if !r.available.is_empty() {
                row.harness_models = Some(r.available.clone());
            }
            if !r.entries.is_empty() {
                row.harness_model_entries = Some(r.entries.clone());
            }
        }
        map
    }

    /// Records that a kill for this resident has been ordered and has not yet
    /// finished. A guard pairs it with [`Trace::kill_finished`], so a caller
    /// cannot leave the mark set on an early return.
    pub(crate) fn kill_started(&self, model_id: &str) {
        self.kills_in_flight
            .lock()
            .expect("kills in flight")
            .insert(model_id.to_string());
    }

    /// Clears the mark, whatever the kill's outcome. Both a confirmed end and a
    /// failure end the *stop*, and the row then shows the record's state. A
    /// failure that kept showing `Stopping…` would leave the operator waiting
    /// for something that is no longer happening.
    pub(crate) fn kill_finished(&self, model_id: &str) {
        self.kills_in_flight
            .lock()
            .expect("kills in flight")
            .remove(model_id);
    }

    /// Records that this resident's unit is slow to stop, as the sentence the
    /// operator is shown.
    pub(crate) fn note_settling(&self, model_id: &str, note: &str) {
        self.settling
            .lock()
            .expect("settling")
            .insert(model_id.to_string(), note.to_string());
    }

    /// Drops the note, for a unit that has finished stopping or a record that
    /// no longer exists. Ids are derived from the folder, so a session started
    /// again in the same folder gets the same id, and a stale note would show
    /// the previous resident's delay on a resident that is starting.
    pub(crate) fn clear_settling(&self, model_id: &str) {
        self.settling.lock().expect("settling").remove(model_id);
    }

    /// Adds the stop marks to rows the registry built without them.
    ///
    /// It runs inside `publish_models_if_changed` for the same reason as
    /// [`Trace::with_context_readings`]. The two places composing the map are
    /// the heartbeat and [`Trace::publish_models_now`], and an arriving
    /// approval goes through the second, so a merge at the call sites would
    /// switch every row's `Stopping…` off and on again on unrelated updates.
    ///
    /// A resident the sweep found slow to stop is also marked `stopping`, even
    /// when this process ordered no kill. The sweep observed the unit in
    /// `deactivating`, which directly shows that something is stopping it. A
    /// delay note under a `Running` label would describe a stop beside a label
    /// stating there is none.
    fn with_stop_marks(&self, mut map: Activity) -> Activity {
        let killing = self.kills_in_flight.lock().expect("kills in flight");
        let settling = self.settling.lock().expect("settling");
        for row in &mut map.models {
            let note = settling.get(&row.id);
            row.stopping = killing.contains(&row.id) || note.is_some();
            row.stopping_note = note.cloned();
        }
        map
    }

    /// Adds the context readings to rows the registry built without them.
    ///
    /// It runs inside `publish_models_if_changed` rather than at either place
    /// composing the map, so neither can omit it (see the `context` field's
    /// doc comment).
    fn with_context_readings(&self, mut map: Activity) -> Activity {
        let readings = self.context.lock().expect("context readings");
        for row in &mut map.models {
            if let Some(r) = readings.get(&row.id) {
                row.context_used = Some(r.used);
                row.context_window = r.window;
                row.context_pct = r.pct;
                row.context_threshold_pct = r.threshold_pct;
            }
        }
        map
    }

    /// Owners with no found process are not
    /// kept, so "nothing found" has one representation.
    pub(crate) fn note_found(&self, mut owner_lists: BTreeMap<String, Vec<FoundProcess>>) -> bool {
        owner_lists.retain(|_, list| !list.is_empty());
        let mut held = self.found.lock().expect("found processes");
        if *held == owner_lists {
            return false;
        }
        *held = owner_lists;
        true
    }

    /// Returns what the last scan read for one found process, identified by
    /// its owner, pid and start time together.
    pub(crate) fn found_entry(
        &self,
        owner: &str,
        pid: i32,
        start_time: u64,
    ) -> Option<FoundProcess> {
        self.found
            .lock()
            .expect("found processes")
            .get(owner)?
            .iter()
            .find(|p| p.pid == pid && p.start_time == start_time)
            .cloned()
    }

    /// Adds a row for each found process, under its owner's row, for owners
    /// whose row says `running`.
    ///
    /// The owner filter is applied here as well as in the scan, because the
    /// list can be a whole sweep interval old, and a resident stopped since
    /// must not keep showing a process its own stop killed. It runs inside
    /// `publish_models_if_changed`, for the same reason as
    /// [`Trace::with_context_readings`].
    fn with_found_processes(&self, mut map: Activity) -> Activity {
        let found = self.found.lock().expect("found processes");
        let mut rows = Vec::new();
        for owner in &map.models {
            let independent = owner
                .execution_kind
                .is_none_or(|k| k == proto::payload::ExecutionKind::Independent);
            if owner.state != "running" || !independent {
                continue;
            }
            for p in found.get(&owner.id).into_iter().flatten() {
                rows.push(super::found::found_row(owner, p));
            }
        }
        map.models.extend(rows);
        map
    }

    // Publishes the map only when it differs from the last published one.
    // The last map stays in the store for later subscribers, and an identical
    // frame would only cause a redraw. The comparison is on the `Activity`
    // value rather than its bytes, which is equivalent because `Activity`
    // serializes as a function of its fields alone.
    pub(crate) fn publish_models_if_changed(
        &self,
        outbox: &Outbox,
        store: &TraceStore,
        map: Activity,
    ) -> anyhow::Result<bool> {
        let mut map = self.with_found_processes(
            self.with_stop_marks(self.with_harness_models(self.with_context_readings(map))),
        );
        map.warnings = self.disk_warnings.lock().expect("disk warnings").clone();
        if self.last_models.lock().expect("last models").as_ref() == Some(&map) {
            return Ok(false);
        }
        outbox.publish(store, super::frame("control", None, MODELS, map.to_body()))?;
        // Only a successful publication is remembered, so a failed one is
        // retried on the next tick.
        *self.last_models.lock().expect("last models") = Some(map);
        Ok(true)
    }

    pub(crate) fn note_disk_warnings(&self, warnings: Vec<proto::payload::DiskWarning>) {
        *self.disk_warnings.lock().expect("disk warnings") = warnings;
    }

    /// Makes the next map publish even if unchanged, for a new link whose
    /// `tunneld` holds no earlier map.
    pub(crate) fn forget_published_models(&self) {
        *self.last_models.lock().expect("last models") = None;
    }

    /// Adds the number of requests each resident is blocked on, so the map
    /// distinguishes a session waiting a long time for the operator from one
    /// that is working. The field is omitted on a row with no requests rather
    /// than sent as zero, which is by far the most common case, so a change to
    /// one resident does not change every other row and defeat
    /// `publish_models_if_changed`'s comparison.
    ///
    /// It takes the counts already computed rather than the pending-approvals
    /// map itself, because that map belongs to another component, and this
    /// type depending on its structure is what passing collaborators as
    /// parameters (see the module doc) is meant to prevent.
    pub(crate) fn with_pending_approval_counts(
        &self,
        mut map: Activity,
        counts: &HashMap<String, usize>,
    ) -> Activity {
        for row in &mut map.models {
            let Some(count) = counts.get(&row.id).copied() else {
                continue;
            };
            row.pending_approvals = Some(count as u64);
        }
        map
    }

    /// Publishes the activity map at once rather than at the next heartbeat
    /// tick, for a change the phone should not wait up to a whole interval
    /// for: a request added to or removed from a resident's row.
    pub(crate) fn publish_models_now(
        &self,
        outbox: &Outbox,
        store: &TraceStore,
        registry: &RegistryGate,
        counts: &HashMap<String, usize>,
    ) {
        let map = match registry.with(|registry| Ok(registry.models_body())) {
            Ok(map) => map,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "could not read the registry to publish the activity map"
                );
                return;
            }
        };
        let map = self.with_pending_approval_counts(map, counts);
        if let Err(err) = self.publish_models_if_changed(outbox, store, map) {
            tracing::warn!(error = %err, "failed to publish the activity map");
        }
    }

    /// Persists the collected activity and clears only the entries that were
    /// saved. It takes `&mut Registry` rather than opening the transaction,
    /// because both callers already run inside one, opened after binding
    /// `let trace = &self.trace;` so the closure they pass to
    /// `RegistryGate::with` or `try_with` never names `self`.
    pub(crate) fn fold_activity(&self, registry: &mut Registry) -> anyhow::Result<()> {
        let seen: Vec<(String, u64, u64)> = {
            let map = self.activity.lock().expect("activity");
            map.iter()
                .map(|(id, (ts, b))| (id.clone(), *ts, *b))
                .collect()
        };
        if seen.is_empty() {
            return Ok(());
        }
        registry.apply_activity(&seen)?;
        let mut map = self.activity.lock().expect("activity");
        for (id, ts, bytes) in seen {
            // A record stored during the save leaves a newer value in the map.
            if map.get(&id) == Some(&(ts, bytes)) {
                map.remove(&id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ResidentRecord, ResidentState};

    /// A record with every field the activity-folding tests do not check set
    /// to an inert value, as the `rec` helper in `tests/registry.rs` does.
    fn rec(model_id: &str) -> ResidentRecord {
        ResidentRecord {
            model_id: model_id.to_string(),
            unit: format!("resident-{model_id}.service"),
            dir: std::path::PathBuf::from("/nonexistent/proj"),
            mandate_path: std::path::PathBuf::from("/nonexistent/proj/agents/mandate.md"),
            session_id: None,
            state: ResidentState::Starting,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: 1,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        }
    }

    /// Checks `fold_activity`'s registry write. The rest of the code uses
    /// `last_trace_ts` and `disk_bytes` to tell an abandoned resident from a
    /// working one, and this fold is the only writer of either.
    /// `tests/registry.rs` calls `Registry::apply_activity` directly but never
    /// goes through `Trace`, and no test that goes through `Trace` reads these
    /// two fields back. A version of this function that skips
    /// `registry.apply_activity(&seen)` still returns `Ok(())`, still clears
    /// its in-memory batch as though the save had succeeded, and previously left
    /// every test in this crate green.
    #[test]
    fn fold_activity_writes_last_trace_ts_and_disk_bytes_to_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
        registry.insert(rec("m1")).unwrap();

        let trace = Trace::new();
        trace.note_activity("m1", 4242, 158);
        trace.fold_activity(&mut registry).unwrap();

        let stored = registry.get("m1").expect("the record is still there");
        assert_eq!(
            stored.last_trace_ts, 4242,
            "last_trace_ts never reached the registry"
        );
        assert_eq!(
            stored.disk_bytes, 158,
            "disk_bytes never reached the registry"
        );
    }

    /// The count is folded into the map's own type, on the row it belongs to,
    /// and onto no other row.
    ///
    /// Both halves matter, and the second must be checked here rather than in
    /// an integration test. The field is omitted on rows with no requests,
    /// because sending a zero everywhere would make a change to one resident
    /// change every other row, and the map is published only when it changes.
    /// Rows that carried a zero would cause a publish on every tick, which on
    /// the phone is a redraw while the operator is touching the screen.
    #[test]
    fn a_pending_request_is_counted_onto_its_own_row_and_no_other() {
        use proto::payload::{Activity, ModelRow, ServerPayload as _};

        let row = |id: &str| ModelRow {
            id: id.to_string(),
            state: "running".into(),
            last_activity: 1,
            dir: "/nonexistent/proj".into(),
            created_at: 1,
            name: None,
            workspace_id: None,
            workspace_label: None,
            parent_id: None,
            origin: None,
            capabilities: None,
            execution_kind: None,
            execution_owner_id: None,
            authority_owner_id: None,
            execution_scope: None,
            native_state: None,
            native_task_label: None,
            native_generation: None,
            native_capabilities: None,
            reason: None,
            pending_approvals: None,
            harness: proto::harness::Harness::ClaudeCode,
            context_pct: None,
            context_used: None,
            context_window: None,
            context_threshold_pct: None,
            harness_model: None,
            harness_models: None,
            harness_model_entries: None,
            provider: None,
            stopping: false,
            stopping_note: None,
            finished_children: 0,
            failed_children: 0,
            finished_generation: None,
        };
        let map = Activity {
            warnings: vec![],
            models: vec![row("m1"), row("m2")],
        };
        let counts = HashMap::from([("m1".to_string(), 2usize)]);

        let annotated = Trace::new().with_pending_approval_counts(map, &counts);
        assert_eq!(annotated.models[0].pending_approvals, Some(2));
        assert_eq!(annotated.models[1].pending_approvals, None);

        let body = annotated.to_body();
        assert_eq!(body["models"][0]["pending_approvals"], 2);
        assert!(
            body["models"][1].get("pending_approvals").is_none(),
            "a resident blocked on nothing carried a count anyway: {body}"
        );
    }
}
