//! The trace-activity map, kept apart from the rest of `Cp`.
//!
//! `activity` is what a resident produced since the last heartbeat registry
//! write; `last_models` is the last activity map actually published, kept so
//! a duplicate body does not cause the phone to redraw. Both are this type's
//! alone. Like `Outbox` and `RegistryGate`, this type holds none of its
//! collaborators — the outbox, the store, the registry gate, the launcher —
//! as fields; each is a parameter on the call that needs it, so this type
//! cannot grow to reach state a later owner (the pending-approvals map,
//! owned by the approvals component) is meant to keep exclusively.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use proto::frame::now_ms;
use proto::link::CpToTun;
use proto::payload::{Activity, ServerPayload as _, MODELS};

use crate::found::FoundProcess;
use crate::registry::Registry;
use crate::store::TraceStore;

use super::outbox::Outbox;
use super::registry_gate::RegistryGate;

pub(crate) struct Trace {
    /// Activity batched between heartbeat registry writes.
    activity: Mutex<HashMap<String, (u64, u64)>>,
    /// Last published activity map, used to suppress redraw-causing duplicates.
    last_models: Mutex<Option<Activity>>,
    disk_warnings: Mutex<Vec<proto::payload::DiskWarning>>,
    /// The last thing each shim said about how full its harness's context is.
    ///
    /// Held here rather than in the registry, and in memory rather than on
    /// disk, for two separate reasons. The registry is rewritten whenever it
    /// changes and this number moves every turn — that file is what the stop
    /// path needs to be able to load, and rewriting it that often is a risk
    /// taken for a gauge. And a reading that survived a restart would be a
    /// stale number presented as current: after a restart nothing has reported
    /// yet, and "not reported" is the true answer.
    ///
    /// It lives on `Trace` specifically because
    /// [`Trace::publish_models_if_changed`] is the one funnel *both* map
    /// composition sites pass through — the heartbeat's and
    /// [`Trace::publish_models_now`]'s. Merging anywhere else would leave one
    /// path publishing rows without the reading, and since publication compares
    /// bytes, an approval landing would flip every gauge to a dash and the next
    /// tick would flip it back.
    context: Mutex<HashMap<String, ContextReading>>,
    /// The last thing each shim said about which model its harness is running
    /// and which it offers.
    ///
    /// **The reported model, which is not the chosen one.** What the operator
    /// picked is durable and lives on the resident's registry record, because
    /// it has to survive a stop and be re-applied on every relaunch. This is
    /// the harness's own account of itself, and it is held here for the reasons
    /// [`Trace::context`] is held here: it moves without the registry moving,
    /// and a value that survived a restart would be a stale name presented as
    /// current when the true answer is that nothing has reported yet. A shim
    /// re-states it after every reconnect, so the gap closes by itself.
    ///
    /// On `Trace` for the same reason again: [`Trace::publish_models_if_changed`]
    /// is the one funnel both map composition sites pass through, and a merge
    /// at either site instead would leave the other publishing rows with no
    /// model at all.
    harness_models: Mutex<HashMap<String, HarnessModelReport>>,
    /// Residents this process has ordered a kill for and not yet seen through.
    ///
    /// **Not a lifecycle state, and it must never become one.** The states are
    /// what the record on disk says, and the one thing a record must not claim
    /// is that a resident is on its way down: nothing could take that claim
    /// back if the process holding the kill died inside it, and a row stuck
    /// mid-kill is refused by every control the phone has. This is a fact
    /// about *this process* — it is written here, it is read on the way to the
    /// wire, and it disappears with the process, which is exactly the lifetime
    /// the claim is good for.
    ///
    /// On `Trace` for the reason [`Trace::context`] is: the merge happens
    /// inside [`Trace::publish_models_if_changed`], the one funnel both map
    /// composition sites pass through, so neither site can publish a row that
    /// forgot to say a kill was running.
    kills_in_flight: Mutex<HashSet<String>>,
    /// What is holding a stop up, for the residents where this side has
    /// positively seen something holding one up.
    ///
    /// Written by the sweep, which is the only thing that looks: a unit still
    /// `deactivating` long after the signal is a unit whose processes are
    /// still there. Never written from the mere fact that a stop was asked
    /// for — almost every stop is over in well under a second, and a sentence
    /// on every one of them is a sentence nobody reads.
    settling: Mutex<HashMap<String, String>>,
    /// The Claude Code processes the last scan found in each running
    /// resident's unit, by owner.
    ///
    /// In memory and nowhere else: a found process is not a resident, and the
    /// registry refuses to hold one. Rebuilt whole by every scan, so a process
    /// that exited is gone from here at the next one.
    ///
    /// On `Trace` for the reason [`Trace::context`] is: the rows are folded in
    /// inside [`Trace::publish_models_if_changed`], the one funnel both map
    /// composition sites pass through, so neither can publish a map that
    /// forgot them — an approval landing would otherwise remove every found
    /// row and the next tick put them back.
    found: Mutex<BTreeMap<String, Vec<FoundProcess>>>,
}

/// What a shim last reported about its harness's model.
///
/// The two facts arrive together and are kept together, because neither is
/// useful alone: a picker cannot draw a row per model from a value carrying
/// only the current one, and a current model with nothing to change it to is a
/// name and no choice.
///
/// `harness_model` is `None` where the harness has not named one. That stays
/// distinguishable from any name, because the screen explains it in its own
/// sentence — the same distinction a context reading with no window draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HarnessModelReport {
    pub(crate) harness_model: Option<String>,
    /// In the harness's own vocabulary, unmapped. Empty and absent mean the
    /// same thing to everything downstream — there is nothing to offer — so an
    /// empty list never reaches a row, and the control plane refuses a switch
    /// against it exactly as it refuses one against no report at all.
    pub(crate) available: Vec<String>,
}

/// What a shim last reported about its harness's context.
///
/// `window` and `pct` are optional together: a harness can say what it has used
/// without saying how large its window is, and there is then no percentage.
/// That has to stay distinguishable from a resident that never reported at all,
/// because the two are explained to the operator with different sentences.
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

    /// Records that a model is producing output, without touching the file.
    fn note_activity(&self, model_id: &str, ts: u64, disk_bytes: u64) {
        self.activity
            .lock()
            .expect("activity")
            .insert(model_id.to_string(), (ts, disk_bytes));
    }

    /// Queues a capped push notification. `Some(model_id)` targets devices
    /// opted into that session; `None` reports a server-wide failure to all.
    pub(crate) fn notify(&self, outbox: &Outbox, model_id: Option<&str>, kind: &str) {
        outbox.queue(CpToTun::Notify {
            device_id: None,
            model_id: model_id.map(|s| s.to_string()),
            kind: kind.to_string(),
        });
    }

    /// Persists one harness record. Failure enters a best-effort stop path
    /// because the resident must not continue acting without durable trace;
    /// registry lookup or stop failure can still leave it live.
    pub(crate) fn record_trace(
        &self,
        outbox: &Outbox,
        store: &TraceStore,
        model_id: &str,
        record: serde_json::Value,
        on_store_failure: impl FnOnce(),
    ) -> anyhow::Result<()> {
        let channel = format!("trace/{model_id}");
        if let Err(e) = outbox.publish(
            store,
            super::frame(&channel, Some(model_id), "trace", record),
        ) {
            // A confirmed kill is what the machine is told; it decides what the
            // record becomes. An unconfirmed one says nothing about liveness
            // and moves nothing. The store-failure alert still fires.
            //
            // The mark that kill owes the trace is left for the reconciliation
            // pass rather than drained here. This branch is reached only
            // because the store just refused a write, so writing the mark now
            // would almost certainly fail too — and by the time the pass comes
            // round, either the store is working and the mark lands, or it is
            // not and nothing was going to help.
            on_store_failure();
            // The store is shared, so failure is server-wide rather than
            // scoped to this session's notification opt-ins.
            self.notify(outbox, None, "trace_store_failed");
            return Err(e);
        }
        // Only durable trace counts as activity; failure takes the stop path above.
        self.note_activity(model_id, now_ms(), store.disk_bytes(&channel));
        Ok(())
    }

    /// Persists a control-plane-authored bookkeeping record through the same
    /// store and outbox `record_trace` uses, but without its escalation to a
    /// kill on failure.
    ///
    /// That escalation exists for the harness's own output: a resident that
    /// cannot be traced must not go on acting unwatched. A marker saying what
    /// happened to the *session* — the lifecycle marks a transition owed the
    /// trace, drained from the registry by `Cp::drain_owed` — is not that: the
    /// harness whose safety `record_trace` protects did not produce it, and
    /// nothing about how closely it is watched depends on whether this footnote
    /// about it exists. A pick-up's mark in particular is written the moment a
    /// *just-relaunched* resident's shim first speaks; killing that resident
    /// because a footnote about its own relaunch could not be written would be
    /// a strictly worse outcome than the footnote's absence.
    ///
    /// Still notifies on failure. The store is shared, so an operator
    /// watching any session deserves to know it is in trouble — the same
    /// alert `record_trace` raises, on the same condition, just without the
    /// half of its response that only makes sense for a harness's own words.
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
            self.notify(outbox, None, "trace_store_failed");
            return Err(e);
        }
        self.note_activity(model_id, now_ms(), store.disk_bytes(&channel));
        Ok(())
    }

    /// Publishes only changed activity maps. The durable last map still serves
    /// later subscribers, while duplicate frames would cause needless redraws.
    ///
    /// The comparison is on the map rather than on its bytes, which says the
    /// same thing: [`Activity`] serializes as a function of its own fields, so
    /// two equal maps write equal bytes and two different ones cannot write
    /// the same. What it no longer permits is a caller handing this a body
    /// that is not an activity map at all.
    /// Records what a shim said about how full its harness's context is.
    ///
    /// Folded and never published from here. At least one harness emits its
    /// notification several times inside a single turn, and a publish apiece
    /// would put a control frame on the wire for every model request a resident
    /// makes. The heartbeat that already publishes the map picks this up.
    pub(crate) fn note_context_usage(&self, model_id: &str, reading: ContextReading) {
        self.context
            .lock()
            .expect("context readings")
            .insert(model_id.to_string(), reading);
    }

    /// Drops a resident's reading, so an id reused after a removal cannot
    /// inherit the number the previous occupant left behind.
    pub(crate) fn forget_context_usage(&self, model_id: &str) {
        self.context
            .lock()
            .expect("context readings")
            .remove(model_id);
    }

    /// Records what a shim said about which model its harness runs, and says
    /// whether that changed anything.
    ///
    /// The answer is what decides whether the map is published. Unlike a
    /// context reading, which is folded and left for the next heartbeat, this
    /// one is on screen twice over — the session's own banner and the row in
    /// the list — so the operator would otherwise watch a switch they asked for
    /// take up to a whole heartbeat interval to appear. And unlike a context
    /// reading, it does not move every turn: one harness re-reports the same
    /// name on each of them, so the common report changes nothing and this
    /// answers `false`.
    pub(crate) fn note_harness_model(&self, model_id: &str, report: HarnessModelReport) -> bool {
        let mut held = self.harness_models.lock().expect("harness models");
        if held.get(model_id) == Some(&report) {
            return false;
        }
        held.insert(model_id.to_string(), report);
        true
    }

    /// Which models a resident said it offers, or `None` where it has said
    /// nothing.
    ///
    /// The two are a single answer here on purpose: a resident that reported an
    /// empty list is offering nothing to switch to, which is the same fact for
    /// a caller as a resident that has not reported. Both refuse, and the
    /// operator is told the session has not said which models it offers —
    /// which is true of either.
    pub(crate) fn offered_harness_models(&self, model_id: &str) -> Option<Vec<String>> {
        self.harness_models
            .lock()
            .expect("harness models")
            .get(model_id)
            .filter(|r| !r.available.is_empty())
            .map(|r| r.available.clone())
    }

    /// Drops a resident's reported model, for the reason
    /// [`Trace::forget_context_usage`] drops its reading: ids are derived from
    /// the folder, so a session started again in the same place takes the same
    /// id, and a name left behind would be the previous occupant's model shown
    /// against a conversation that has not reported one.
    pub(crate) fn forget_harness_model(&self, model_id: &str) {
        self.harness_models
            .lock()
            .expect("harness models")
            .remove(model_id);
    }

    /// Puts the reported models onto rows the registry built without them.
    ///
    /// Applied inside the publish funnel, for the reason
    /// [`Trace::with_context_readings`] is: at either composition site instead,
    /// whichever site was forgotten would publish rows naming no model, and
    /// since publication compares bytes an approval landing would empty every
    /// banner and the next tick would fill it back in.
    ///
    /// An empty offered list is left off the row rather than sent as an empty
    /// one. Absent is what the phone reads as "not reported", and a sheet drawn
    /// from an empty list is a picker with nothing in it and no sentence saying
    /// why — the same screen an old shim produces, reached by a different route
    /// and explained by the same words.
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
        }
        map
    }

    /// Notes that a kill for this resident has been ordered and not yet
    /// settled. Paired with [`Trace::kill_finished`] by a guard, so a caller
    /// cannot leave the mark behind on an early return.
    pub(crate) fn kill_started(&self, model_id: &str) {
        self.kills_in_flight
            .lock()
            .expect("kills in flight")
            .insert(model_id.to_string());
    }

    /// Strikes the mark off, whatever the kill's outcome was. Both a confirmed
    /// death and a failure end the *stop*, and the row then says what the
    /// record says: a failure that went on drawing `Stopping…` would leave the
    /// operator waiting on something that is no longer happening.
    pub(crate) fn kill_finished(&self, model_id: &str) {
        self.kills_in_flight
            .lock()
            .expect("kills in flight")
            .remove(model_id);
    }

    /// Records that this resident's unit is taking its time to die, in the
    /// words the operator is shown.
    pub(crate) fn note_settling(&self, model_id: &str, note: &str) {
        self.settling
            .lock()
            .expect("settling")
            .insert(model_id.to_string(), note.to_string());
    }

    /// Drops the note, for a unit that has finished dying or a record that is
    /// no longer there. Ids are derived from the folder, so a session started
    /// again in the same place takes the same id, and a note left behind would
    /// be the previous occupant's difficulty shown against a resident that is
    /// coming up.
    pub(crate) fn clear_settling(&self, model_id: &str) {
        self.settling.lock().expect("settling").remove(model_id);
    }

    /// Puts the stop marks onto rows the registry built without them.
    ///
    /// Applied inside the publish funnel for the reason
    /// [`Trace::with_context_readings`] is, and with one more of its own: the
    /// two composition sites are the heartbeat's and
    /// [`Trace::publish_models_now`]'s, and the second is what an approval
    /// landing goes through — so a merge at the call sites would flip every
    /// row's `Stopping…` off and on again as unrelated news arrived.
    ///
    /// A resident the sweep found settling is `stopping` too, even where this
    /// process ordered no kill. The sweep watched the unit go `deactivating`,
    /// which is first-hand evidence that something is stopping it; a note
    /// under a `Running` pill would be a sentence about a stop beside a label
    /// saying there is not one.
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

    /// Puts the readings onto rows the registry built without them.
    ///
    /// Applied inside the publish funnel rather than at either composition
    /// site, so neither can forget it — see the field's own comment.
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

    /// Replaces the found-process list with what a scan just saw, and says
    /// whether that changed anything. Owners with nothing found are not kept,
    /// so "nothing found" has one spelling.
    pub(crate) fn note_found(&self, mut owner_lists: BTreeMap<String, Vec<FoundProcess>>) -> bool {
        owner_lists.retain(|_, list| !list.is_empty());
        let mut held = self.found.lock().expect("found processes");
        if *held == owner_lists {
            return false;
        }
        *held = owner_lists;
        true
    }

    /// What the last scan read for one found process, named by its owner, pid
    /// and start time together.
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
    /// The owner filter is here and not only in the scan: the list can be a
    /// whole sweep old, and a resident stopped since must not go on showing a
    /// process its own stop killed. Applied inside the publish funnel, for the
    /// reason [`Trace::with_context_readings`] is.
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
        // Remember only successful publication so failure retries next tick.
        *self.last_models.lock().expect("last models") = Some(map);
        Ok(true)
    }

    pub(crate) fn note_disk_warnings(&self, warnings: Vec<proto::payload::DiskWarning>) {
        *self.disk_warnings.lock().expect("disk warnings") = warnings;
    }

    /// Forces the next map onto a fresh link, whose tunnel has no prior state.
    pub(crate) fn forget_published_models(&self) {
        *self.last_models.lock().expect("last models") = None;
    }

    /// Folds in how many requests each resident is blocked on, so a session
    /// waiting fifteen minutes on a person is not indistinguishable on the map
    /// from one that is only thinking. Omitted per row rather than sent as
    /// zero — the overwhelmingly common case — so an unrelated change to any
    /// other resident does not touch every other row's body and defeat
    /// `publish_models_if_changed`'s comparison.
    ///
    /// Takes the counts already tallied rather than the pending-approvals map
    /// itself: that map belongs to a different owner, and this type learning
    /// its shape is exactly what the collaborators-as-parameters discipline
    /// above is meant to prevent.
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

    /// Publishes the activity map right away rather than waiting for the next
    /// heartbeat tick, for a change the phone should not sit on for up to a
    /// whole interval: a request landing on a resident's row, or leaving it.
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

    /// Persists observed activity and clears only observations successfully
    /// saved. Takes `&mut Registry` rather than running the transaction
    /// itself: both call sites already run inside one, opened over a hoisted
    /// `let trace = &self.trace;` so the closure they pass to
    /// `RegistryGate::with`/`try_with` never has to name `self`.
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
            // A trace that landed while the save was in flight leaves a newer
            // value behind; only what was actually written is cleared.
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

    /// A record with every field an observation-folding test does not care
    /// about set to an obviously-inert value, the way `tests/registry.rs`'s
    /// own `rec` helper does for the same reason.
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

    /// Mutation coverage for `fold_activity`'s registry write. `last_trace_ts`
    /// and `disk_bytes` are what the rest of this codebase uses to tell an
    /// abandoned resident from a working one, and this fold is the only place
    /// either is ever written — `apply_activity` on `Registry` is exercised
    /// directly by `tests/registry.rs`, but nothing there goes through
    /// `Trace`, and nothing that does goes through `Trace` ever reads these
    /// two fields back. A version of this function that skips
    /// `registry.apply_activity(&seen)` still returns `Ok(())`, still clears
    /// its in-memory batch as though the save had landed, and previously left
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
    /// Both halves matter and the second is the one that has to be checked
    /// here rather than in an integration test: the field is omitted where
    /// there is nothing to say — sending a zero everywhere would make an
    /// unrelated change to any one resident rewrite every other row's bytes,
    /// and the map is published only when its bytes change. A row that grew a
    /// zero would publish a map on every tick, which on the phone is a redraw
    /// under the operator's fingers.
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
