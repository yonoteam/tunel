//! Assigns Claude's sub-agent records to the child that wrote them, as each
//! record arrives.
//!
//! Claude Code reports every child on ordinary `stream-json` stdout:
//! `system/task_started` names it (`task_id`, `tool_use_id`, `description`,
//! `spawn_depth`), `system/task_updated` reports its final state, and with
//! `--forward-subagent-text` each line the child writes carries its `agent_id`
//! and `parent_tool_use_id`. Measured on 2.1.296
//! (17 October 2026): a child's
//! `task_started` always precedes its lines, and a grandchild's `Agent` call is
//! always on its parent's forwarded line before the grandchild starts.
//!
//! So no record waits for a later one, and nothing is read from disk. A record
//! that names no child known to this shim, or names two that disagree, goes to
//! the owner's unidentified channel, never to the owner's own conversation and
//! never to a guessed child.

use proto::payload::NativeState;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use tunel_cp::adapter::ShimToCp;
use tunel_cp::native::{NativeEventEnvelope, NativeEventKind, NativeKey, UNIDENTIFIED_AGENT};

/// The maximum number of ids kept per map. At the ceiling the oldest finished
/// entry makes room. When every entry is still running a new id is not kept,
/// so a later record naming it goes to the unidentified channel rather than
/// to a wrong child.
const MAX_TRACKED: usize = 4096;

/// A map of attributions bounded by `MAX_TRACKED`, remembering the order its
/// keys arrived in and which entries are finished.
///
/// A finished entry is a tool call whose result has been read, or a task in a
/// final state. Records naming one arrive soon after it finishes (a task's
/// closing notification), not thousands of entries later, which is when the
/// oldest finished entry is evicted; that is an assumption, not a measurement.
/// A backgrounded `Agent` call's result arrives while its child still runs,
/// and the child's lines are keyed through `agent_of_call`, which finishes only
/// when the child settles. An entry still running is never evicted.
struct Tracked<V> {
    entries: HashMap<String, (V, bool)>,
    order: VecDeque<String>,
}

impl<V> Default for Tracked<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<V> Tracked<V> {
    fn get(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|(value, _)| value)
    }

    fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Keeps `value` for `key` as running. A known key keeps its place in
    /// the order and is running again, as a restarted child is.
    fn remember(&mut self, key: &str, value: V) {
        if let Some(entry) = self.entries.get_mut(key) {
            *entry = (value, false);
            return;
        }
        if self.entries.len() >= MAX_TRACKED {
            let finished = self
                .order
                .iter()
                .position(|key| self.entries.get(key).is_some_and(|(_, done)| *done));
            let Some(oldest) = finished.and_then(|at| self.order.remove(at)) else {
                return;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.to_owned());
        self.entries.insert(key.to_owned(), (value, false));
    }

    /// Marks `key` finished, which makes it a candidate for eviction.
    fn finish(&mut self, key: &str) {
        if let Some((_, done)) = self.entries.get_mut(key) {
            *done = true;
        }
    }

    fn finish_where(&mut self, matches: impl Fn(&V) -> bool) {
        for (value, done) in self.entries.values_mut() {
            if matches(value) {
                *done = true;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Children {
    /// The owner's harness session, from `system/init`.
    pub session: String,
    /// Agent tasks whose start this shim has read, with their parent agent
    /// (`None` is the owner).
    agents: Tracked<Option<String>>,
    /// Which agent wrote each tool call (`None` is the owner).
    tool_owner: Tracked<Option<String>>,
    /// The agent each `Agent` call started.
    agent_of_call: Tracked<String>,
    /// Non-agent tasks (a background shell), with the agent that started them.
    other_tasks: Tracked<Option<String>>,
    /// The owner's own `Agent` calls, whose result is a delegation link.
    owner_calls: Tracked<()>,
    cursor: u64,
}

impl Children {
    /// Routes `record` for the children. `None` means it is the owner's record
    /// and takes the ordinary path. `Some` replaces it entirely.
    pub fn route(&mut self, owner: &str, record: &Value) -> Option<Vec<ShimToCp>> {
        if record["type"] == "system" {
            if let Some(routed) = self.system(owner, record) {
                return Some(routed);
            }
        }
        self.note_results(record);
        // A record written by a child carries `agent_id` or
        // `parent_tool_use_id`, whatever its type: a forwarded message, its
        // tool results, the `result` ending its turn.
        let agent = nonempty(&record["agent_id"]);
        let call = nonempty(&record["parent_tool_use_id"]);
        if agent.is_none() && call.is_none() {
            if matches!(record["type"].as_str(), Some("assistant" | "user")) {
                self.note_calls(record, None);
            }
            return None;
        }
        // Precedence: a stated `agent_id` decides alone, and one naming no
        // child known to this shim, or disagreeing with the call, is
        // unidentified. Next, the agent the call started. Next, the agent that
        // made the call: a heartbeat (`tool_progress`) names the call it
        // reports on, and one for the owner's own call is the owner's record.
        let by_call = call.and_then(|call| self.agent_of_call.get(call).cloned());
        let who = match (agent, by_call) {
            (Some(agent), Some(by_call)) if agent != by_call => None,
            (Some(agent), _) => Some(agent.to_owned()),
            (None, Some(by_call)) => Some(by_call),
            (None, None) => match call.and_then(|call| self.tool_owner.get(call)) {
                Some(Some(by)) => Some(by.clone()),
                Some(None) => return None,
                None => None,
            },
        };
        match who.filter(|who| self.agents.contains_key(who)) {
            Some(who) => {
                self.note_calls(record, Some(&who));
                Some(vec![self.record(owner, &who, record)])
            }
            None => Some(vec![self.record(owner, UNIDENTIFIED_AGENT, record)]),
        }
    }

    fn system(&mut self, owner: &str, record: &Value) -> Option<Vec<ShimToCp>> {
        let task = nonempty(&record["task_id"]);
        match (record["subtype"].as_str(), task) {
            (Some("task_started"), Some(task)) => {
                let call = nonempty(&record["tool_use_id"]);
                let agent_task = record["task_type"] == "local_agent"
                    || (record["task_type"].is_null() && !record["subagent_type"].is_null());
                if !agent_task {
                    // A non-agent task, such as a background shell, is assigned
                    // to the agent that ran it.
                    let by = call
                        .and_then(|call| self.tool_owner.get(call).cloned())
                        .flatten();
                    self.other_tasks.remember(task, by.clone());
                    return by.map(|by| vec![self.record(owner, &by, record)]);
                }
                if let Some(call) = call {
                    self.agent_of_call.remember(call, task.to_owned());
                }
                let parent = match self.agents.get(task) {
                    // A repeated start of a known child keeps the parent it had.
                    Some(parent) => parent.clone(),
                    None => {
                        let depth = record["spawn_depth"].as_u64().unwrap_or(1);
                        match call.and_then(|call| self.tool_owner.get(call)) {
                            Some(parent) => parent.clone(),
                            None if depth <= 1 => None,
                            None => {
                                return Some(vec![self.record(owner, UNIDENTIFIED_AGENT, record)])
                            }
                        }
                    }
                };
                self.agents.remember(task, parent.clone());
                let description = record["description"].as_str();
                let label = description
                    .filter(|d| proto::payload::valid_native_task_label(d))
                    .map(str::to_owned);
                let name = description.map(|d| {
                    d.chars()
                        .take(proto::action::MAX_RESIDENT_NAME_CHARS)
                        .collect::<String>()
                });
                Some(vec![
                    self.child(owner, task, parent, label, name, NativeState::Running),
                    self.record(owner, task, record),
                ])
            }
            (Some("task_updated"), Some(task)) if self.agents.contains_key(task) => {
                let Some(state) = final_state(record["patch"]["status"].as_str()) else {
                    return Some(Vec::new());
                };
                self.agents.finish(task);
                self.agent_of_call.finish_where(|started| started == task);
                let parent = self.agents.get(task).cloned().flatten();
                Some(vec![self.child(owner, task, parent, None, None, state)])
            }
            (Some("task_updated" | "task_notification" | "task_progress"), Some(task)) => {
                if self.agents.contains_key(task) {
                    return Some(vec![self.record(owner, task, record)]);
                }
                let status = record["patch"]["status"]
                    .as_str()
                    .or(record["status"].as_str());
                if final_state(status).is_some() {
                    self.other_tasks.finish(task);
                }
                match self.other_tasks.get(task) {
                    Some(Some(by)) => {
                        let by = by.clone();
                        Some(vec![self.record(owner, &by, record)])
                    }
                    Some(None) => None,
                    None => Some(vec![self.record(owner, UNIDENTIFIED_AGENT, record)]),
                }
            }
            _ => None,
        }
    }

    fn note_calls(&mut self, record: &Value, by: Option<&str>) {
        let Some(blocks) = record["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            if block["type"] == "tool_use" {
                if let Some(id) = nonempty(&block["id"]) {
                    self.tool_owner.remember(id, by.map(str::to_owned));
                }
            }
        }
    }

    fn note_results(&mut self, record: &Value) {
        let Some(blocks) = record["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            if block["type"] == "tool_result" {
                if let Some(id) = nonempty(&block["tool_use_id"]) {
                    self.tool_owner.finish(id);
                }
            }
        }
    }

    /// Removes the owner's own `Agent` calls and their results from `record`
    /// and returns them as compact links to the child. Other blocks stay in
    /// place.
    pub fn delegation(&mut self, owner: &str, record: &mut Value) -> Vec<ShimToCp> {
        let mut out = Vec::new();
        let Some(blocks) = record["message"]["content"].as_array().cloned() else {
            return out;
        };
        let mut retained = Vec::new();
        for block in blocks {
            let call = block["type"] == "tool_use" && block["name"] == "Agent";
            if call {
                if let Some(id) = nonempty(&block["id"]) {
                    self.owner_calls.remember(id, ());
                }
            }
            let result = block["type"] == "tool_result"
                && nonempty(&block["tool_use_id"])
                    .is_some_and(|id| self.owner_calls.contains_key(id));
            if !call && !result {
                retained.push(block);
                continue;
            }
            let id =
                nonempty(&block[if call { "id" } else { "tool_use_id" }]).unwrap_or("unattributed");
            if result {
                self.owner_calls.finish(id);
            }
            let agent = nonempty(&record["tool_use_result"]["agentId"])
                .map(str::to_owned)
                .or_else(|| self.agent_of_call.get(id).cloned());
            let child_ids: Vec<_> = agent
                .iter()
                .map(|agent| self.model_id(owner, agent))
                .collect();
            out.push(ShimToCp::Trace {
                model_id: owner.into(),
                record: json!({"type":"tunel","subtype":"native_delegation","item_id":id,
                    "thread_ids":agent.into_iter().collect::<Vec<_>>(),"child_ids":child_ids,"raw":block}),
            });
        }
        record["message"]["content"] = json!(retained);
        out
    }

    fn model_id(&self, owner: &str, agent: &str) -> String {
        NativeKey {
            execution_owner_id: owner.into(),
            harness_session_id: self.session.clone(),
            native_agent_id: agent.into(),
        }
        .stable_id()
    }

    fn child(
        &mut self,
        owner: &str,
        agent: &str,
        parent: Option<String>,
        label: Option<String>,
        name: Option<String>,
        state: NativeState,
    ) -> ShimToCp {
        self.envelope(
            owner,
            agent,
            NativeEventKind::Child {
                parent,
                label,
                name,
                state,
            },
        )
    }

    fn record(&mut self, owner: &str, agent: &str, record: &Value) -> ShimToCp {
        self.envelope(
            owner,
            agent,
            NativeEventKind::Record {
                record: record.clone(),
            },
        )
    }

    fn envelope(&mut self, owner: &str, agent: &str, event: NativeEventKind) -> ShimToCp {
        self.cursor += 1;
        ShimToCp::NativeEvent {
            model_id: owner.into(),
            envelope: NativeEventEnvelope {
                harness_session_id: self.session.clone(),
                native_agent_id: agent.into(),
                native_generation: None,
                source_cursor: self.cursor,
                event,
            },
        }
    }
}

/// The final state a task status names. `None` for `running`, `pending`, or a
/// status not yet measured: the task still exists and has not ended.
fn final_state(status: Option<&str>) -> Option<NativeState> {
    match status? {
        "completed" => Some(NativeState::Completed),
        "failed" => Some(NativeState::Failed),
        "killed" | "stopped" | "cancelled" => Some(NativeState::Cancelled),
        _ => None,
    }
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(task: &str, call: &str, depth: u64, kind: &str) -> Value {
        json!({"type":"system","subtype":"task_started","task_id":task,"tool_use_id":call,
            "description":"seq-a","subagent_type":"general-purpose","is_backgrounded":true,
            "spawn_depth":depth,"task_type":kind,"prompt":"Reply","session_id":"S"})
    }
    fn forwarded(agent: Option<&str>, call: &str, blocks: Value) -> Value {
        let mut r = json!({"type":"assistant","parent_tool_use_id":call,"session_id":"S",
            "message":{"role":"assistant","content":blocks}});
        if let Some(agent) = agent {
            r["agent_id"] = json!(agent);
        }
        r
    }
    fn root(blocks: Value) -> Value {
        json!({"type":"assistant","parent_tool_use_id":null,"session_id":"S",
            "message":{"role":"assistant","content":blocks}})
    }
    fn events(out: &[ShimToCp]) -> Vec<(String, String)> {
        out.iter()
            .map(|m| match m {
                ShimToCp::NativeEvent { envelope, .. } => (
                    envelope.native_agent_id.clone(),
                    match &envelope.event {
                        NativeEventKind::Child { parent, state, .. } => {
                            format!(
                                "child {state:?} under {}",
                                parent.as_deref().unwrap_or("owner")
                            )
                        }
                        NativeEventKind::Record { record } => format!(
                            "record {}",
                            record["subtype"]
                                .as_str()
                                .or(record["type"].as_str())
                                .unwrap_or("?")
                        ),
                    },
                ),
                other => ("-".into(), format!("{other:?}")),
            })
            .collect()
    }
    fn children() -> Children {
        Children {
            session: "S".into(),
            ..Children::default()
        }
    }

    #[test]
    fn a_child_is_started_fed_and_settled_from_its_own_records() {
        let mut c = children();
        assert!(c
            .route(
                "o",
                &root(json!([{"type":"tool_use","id":"tu1","name":"Agent"}]))
            )
            .is_none());
        let out = c
            .route("o", &started("a1", "tu1", 1, "local_agent"))
            .unwrap();
        assert_eq!(
            events(&out),
            [
                ("a1".into(), "child Running under owner".into()),
                ("a1".into(), "record task_started".into())
            ]
        );
        let out = c
            .route(
                "o",
                &forwarded(
                    Some("a1"),
                    "tu1",
                    json!([{"type":"text","text":"child done"}]),
                ),
            )
            .unwrap();
        assert_eq!(events(&out), [("a1".into(), "record assistant".into())]);
        let done = json!({"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"completed"}});
        assert_eq!(
            events(&c.route("o", &done).unwrap()),
            [("a1".into(), "child Completed under owner".into())]
        );
        let pending = json!({"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"pending"}});
        assert!(
            c.route("o", &pending).unwrap().is_empty(),
            "an unsettling status moves nothing"
        );
        let note = json!({"type":"system","subtype":"task_notification","task_id":"a1","status":"completed","summary":"child done"});
        assert_eq!(
            events(&c.route("o", &note).unwrap()),
            [("a1".into(), "record task_notification".into())]
        );
    }

    #[test]
    fn a_follow_up_restarts_the_same_child_under_the_same_parent() {
        let mut c = children();
        c.route("o", &started("a1", "tu1", 1, "local_agent"));
        let again = c
            .route("o", &started("a1", "tu9", 1, "local_agent"))
            .unwrap();
        assert_eq!(
            events(&again)[0],
            ("a1".into(), "child Running under owner".into())
        );
    }

    #[test]
    fn a_grandchild_hangs_from_the_agent_whose_line_made_the_call() {
        let mut c = children();
        c.route("o", &started("outer", "tu1", 1, "local_agent"));
        c.route(
            "o",
            &forwarded(
                Some("outer"),
                "tu1",
                json!([{"type":"tool_use","id":"tu2","name":"Agent"}]),
            ),
        );
        let out = c
            .route("o", &started("inner", "tu2", 2, "local_agent"))
            .unwrap();
        assert_eq!(
            events(&out)[0],
            ("inner".into(), "child Running under outer".into())
        );
    }

    #[test]
    fn a_deep_task_whose_call_was_never_seen_is_unidentified_not_guessed() {
        let mut c = children();
        let out = c
            .route("o", &started("inner", "tu-unseen", 2, "local_agent"))
            .unwrap();
        assert_eq!(
            events(&out),
            [(UNIDENTIFIED_AGENT.into(), "record task_started".into())]
        );
    }

    #[test]
    fn a_line_naming_an_unknown_or_contradicting_agent_is_unidentified() {
        let mut c = children();
        c.route("o", &started("a1", "tu1", 1, "local_agent"));
        c.route("o", &started("a2", "tu2", 1, "local_agent"));
        let unknown = c
            .route("o", &forwarded(Some("ghost"), "tu-x", json!([])))
            .unwrap();
        assert_eq!(events(&unknown)[0].0, UNIDENTIFIED_AGENT);
        let contradicting = c
            .route("o", &forwarded(Some("a1"), "tu2", json!([])))
            .unwrap();
        assert_eq!(events(&contradicting)[0].0, UNIDENTIFIED_AGENT);
        let by_call_only = c.route("o", &forwarded(None, "tu2", json!([]))).unwrap();
        assert_eq!(events(&by_call_only)[0].0, "a2");
    }

    #[test]
    fn a_root_line_with_a_null_agent_id_is_the_owners() {
        let mut c = children();
        let mut r = root(json!([{"type":"text","text":"hello"}]));
        r["agent_id"] = Value::Null;
        assert!(c.route("o", &r).is_none());
    }

    #[test]
    fn a_shell_task_belongs_to_whoever_ran_it() {
        let mut c = children();
        c.route("o", &started("a1", "tu1", 1, "local_agent"));
        c.route(
            "o",
            &forwarded(
                Some("a1"),
                "tu1",
                json!([{"type":"tool_use","id":"tub","name":"Bash"}]),
            ),
        );
        let bash = c
            .route("o", &started("b1", "tub", 1, "local_bash"))
            .unwrap();
        assert_eq!(events(&bash), [("a1".into(), "record task_started".into())]);
        let killed = json!({"type":"system","subtype":"task_updated","task_id":"b1","patch":{"status":"killed"}});
        assert_eq!(
            events(&c.route("o", &killed).unwrap()),
            [("a1".into(), "record task_updated".into())]
        );
        c.route(
            "o",
            &root(json!([{"type":"tool_use","id":"tuo","name":"Bash"}])),
        );
        assert!(
            c.route("o", &started("b2", "tuo", 1, "local_bash"))
                .is_none(),
            "the owner's own shell stays the owner's"
        );
    }

    fn owner_result(call: &str) -> Value {
        json!({"type":"user","parent_tool_use_id":null,"session_id":"S",
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":call}]}})
    }
    fn heartbeat(call: &str) -> Value {
        json!({"type":"tool_progress","tool_use_id":format!("{call}-hb"),"tool_name":"Bash",
            "parent_tool_use_id":call,"heartbeat":true,"session_id":"S"})
    }
    fn finished_owner_calls(c: &mut Children, n: usize) {
        for i in 0..n {
            let call = format!("done-{i}");
            c.route(
                "o",
                &root(json!([{"type":"tool_use","id":call,"name":"Bash"}])),
            );
            c.route("o", &owner_result(&call));
        }
    }

    #[test]
    fn a_long_lived_shim_keeps_attributing_calls_past_the_ceiling() {
        let mut c = children();
        finished_owner_calls(&mut c, MAX_TRACKED + 10);
        c.route(
            "o",
            &root(json!([{"type":"tool_use","id":"tu-new","name":"Bash"}])),
        );
        assert!(
            c.route("o", &heartbeat("tu-new")).is_none(),
            "a heartbeat for the owner's newest call left the owner's conversation"
        );
    }

    #[test]
    fn a_call_still_running_is_not_evicted_by_finished_ones() {
        let mut c = children();
        c.route(
            "o",
            &root(json!([{"type":"tool_use","id":"tu-long","name":"Bash"}])),
        );
        finished_owner_calls(&mut c, MAX_TRACKED + 10);
        assert!(
            c.route("o", &heartbeat("tu-long")).is_none(),
            "the running call's attribution was evicted"
        );
    }

    #[test]
    fn a_new_child_is_attributed_after_many_finished_ones() {
        let mut c = children();
        c.route("o", &started("long", "tu-long", 1, "local_agent"));
        for i in 0..MAX_TRACKED + 10 {
            let (task, call) = (format!("a{i}"), format!("tu{i}"));
            c.route("o", &started(&task, &call, 1, "local_agent"));
            let done = json!({"type":"system","subtype":"task_updated","task_id":task,
                "patch":{"status":"completed"}});
            c.route("o", &done);
        }
        c.route("o", &started("a-new", "tu-new", 1, "local_agent"));
        for (agent, call) in [("a-new", "tu-new"), ("long", "tu-long")] {
            let line = c
                .route(
                    "o",
                    &forwarded(None, call, json!([{"type":"text","text":"hi"}])),
                )
                .unwrap();
            assert_eq!(events(&line), [(agent.into(), "record assistant".into())]);
        }
    }

    #[test]
    fn a_childs_shell_task_is_attributed_after_many_finished_ones() {
        let mut c = children();
        c.route("o", &started("a1", "tu1", 1, "local_agent"));
        for i in 0..MAX_TRACKED + 10 {
            let call = if i == MAX_TRACKED + 9 {
                "tub-new".to_string()
            } else {
                format!("tub{i}")
            };
            c.route(
                "o",
                &forwarded(
                    Some("a1"),
                    "tu1",
                    json!([{"type":"tool_use","id":call,"name":"Bash"}]),
                ),
            );
            let task = if call == "tub-new" {
                "b-new".to_string()
            } else {
                format!("b{i}")
            };
            c.route("o", &started(&task, &call, 1, "local_bash"));
            let mut result = forwarded(
                Some("a1"),
                "tu1",
                json!([{"type":"tool_result","tool_use_id":call}]),
            );
            result["type"] = json!("user");
            c.route("o", &result);
            if call != "tub-new" {
                let killed = json!({"type":"system","subtype":"task_updated","task_id":task,
                    "patch":{"status":"killed"}});
                c.route("o", &killed);
            }
        }
        let progress = json!({"type":"system","subtype":"task_progress","task_id":"b-new"});
        assert_eq!(
            events(&c.route("o", &progress).unwrap()),
            [("a1".into(), "record task_progress".into())]
        );
    }

    #[test]
    fn the_owners_agent_results_stay_links_past_the_ceiling() {
        let mut c = children();
        for i in 0..MAX_TRACKED + 10 {
            let call = format!("tu{i}");
            c.delegation(
                "o",
                &mut root(json!([{"type":"tool_use","id":call,"name":"Agent"}])),
            );
            c.delegation(
                "o",
                &mut json!({"type":"user","message":{"content":[
                    {"type":"tool_result","tool_use_id":call}]}}),
            );
        }
        c.delegation(
            "o",
            &mut root(json!([{"type":"tool_use","id":"tu-new","name":"Agent"}])),
        );
        let mut result = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"tu-new"}]}});
        assert_eq!(c.delegation("o", &mut result).len(), 1);
        assert_eq!(result["message"]["content"], json!([]));
    }

    #[test]
    fn the_owners_agent_call_becomes_a_link_to_the_child() {
        let mut c = children();
        let mut call = root(
            json!([{"type":"text","text":"launching"},{"type":"tool_use","id":"tu1","name":"Agent"}]),
        );
        let links = c.delegation("o", &mut call);
        assert_eq!(links.len(), 1);
        assert_eq!(
            call["message"]["content"].as_array().unwrap().len(),
            1,
            "the owner's text stays"
        );
        let mut result = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1"}]},
            "tool_use_result":{"agentId":"a1"}});
        let links = c.delegation("o", &mut result);
        let ShimToCp::Trace { record, .. } = &links[0] else {
            panic!()
        };
        assert_eq!(record["child_ids"][0], c.model_id("o", "a1"));
    }
}
