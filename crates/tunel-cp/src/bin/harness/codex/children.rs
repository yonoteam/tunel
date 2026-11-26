//! Codex's sub-agents, keyed by the identifiers Codex sends as each event
//! arrives.
//!
//! The app-server streams every child thread's events on the parent's
//! connection, each tagged with the child's `threadId`, and announces each
//! child with a `subAgentActivity` item on the thread that spawned it.
//! The field `agentThreadId` names the child, `agentPath` its task name, and `kind` the
//! event (`started`, `completed`, `interrupted`, `interacted`). Measured on
//! 0.162.1 (17 October 2026): the announcement always precedes the child's own
//! events, except one `thread/status/changed` that carries no content.
//! Measured again on 0.163.0 (23 and 24 November 2026, from recorded Codex
//! runs): `interacted` starts no
//! turn, so it sets no state. The child's own `turn/started`, `turn/completed`
//! (with its `status`) and a `thread/status/changed` of `notLoaded` are the
//! events that change its state.
//!
//! An event for a thread that was never announced goes to the owner's
//! unidentified channel, never to the owner's own conversation and never to a
//! child chosen by guess.

use proto::payload::NativeState;
use serde_json::Value;
use std::collections::HashMap;
use tunel_cp::adapter::ShimToCp;
use tunel_cp::native::{NativeEventEnvelope, NativeEventKind, UNIDENTIFIED_AGENT};

/// The number of child threads tracked. Past it a new child is not tracked,
/// so its events go to the unidentified channel rather than to a wrong key.
const MAX_TRACKED: usize = 4096;

#[derive(Default)]
pub(super) struct Children {
    /// Announced child threads, each mapped to the thread that spawned it.
    known: HashMap<String, String>,
    /// Each announced child's task path (`/root/<name>`) mapped to its thread.
    /// The path is the only name an inter-agent message gives its author and
    /// recipient.
    paths: HashMap<String, String>,
    cursor: u64,
}

impl Children {
    /// Reads a `subAgentActivity` item seen on `thread` (the owner's or a
    /// child's) and emits a `Child` event that creates the named child or
    /// changes its state.
    pub fn activity(
        &mut self,
        model_id: &str,
        owner: &str,
        thread: &str,
        item: &Value,
    ) -> Vec<ShimToCp> {
        let Some(child) = item["agentThreadId"]
            .as_str()
            .filter(|id| !id.is_empty() && *id != owner)
        else {
            return Vec::new();
        };
        let state = match item["kind"].as_str() {
            Some("started") => NativeState::Running,
            Some("completed") => NativeState::Completed,
            Some("interrupted") => NativeState::Cancelled,
            // The kind `interacted` is a message to a child that may be idle, finished
            // or unloaded. It starts no work, and the child's own turn events
            // show whether a turn began. A kind not yet measured establishes
            // only that the child exists.
            _ => NativeState::Discovered,
        };
        // A spawning thread that was never announced is not accepted as a
        // parent.
        if thread != owner && !self.known.contains_key(thread) {
            return Vec::new();
        }
        let parent = self
            .known
            .get(child)
            .cloned()
            .unwrap_or_else(|| thread.to_owned());
        if self.known.len() < MAX_TRACKED || self.known.contains_key(child) {
            self.known.insert(child.to_owned(), parent.clone());
        } else {
            return Vec::new();
        }
        let path = item["agentPath"].as_str();
        if let Some(path) = path.filter(|_| self.paths.len() < MAX_TRACKED) {
            self.paths.insert(path.to_owned(), child.to_owned());
        }
        let label = path.and_then(task_label);
        vec![self.child(model_id, owner, child, &parent, (label, None), state)]
    }

    /// Emits a `Child` event for each child that `thread/list` returns for a
    /// resumed owner, with its own parent, nickname and task path.
    pub fn listed(&mut self, model_id: &str, owner: &str, threads: &[Value]) -> Vec<ShimToCp> {
        let mut pending: Vec<&Value> = threads.iter().collect();
        let mut out = Vec::new();
        // Emits parents before their children, whatever order the page used.
        // Each pass adds the threads whose parent is known, and the loop stops
        // when a pass adds none.
        loop {
            let before = pending.len();
            pending.retain(|thread| {
                let (Some(id), Some(parent)) =
                    (thread["id"].as_str(), thread["parentThreadId"].as_str())
                else {
                    return false;
                };
                if parent != owner && !self.known.contains_key(parent) {
                    return true;
                }
                if self.known.contains_key(id) || self.known.len() >= MAX_TRACKED {
                    return false;
                }
                self.known.insert(id.to_owned(), parent.to_owned());
                let state = if thread["status"]["type"] == "active" {
                    NativeState::Running
                } else {
                    // Not running now, and the listing does not say how it
                    // ended.
                    NativeState::Unknown
                };
                let label = thread["source"]["subAgent"]["thread_spawn"]["agent_path"]
                    .as_str()
                    .and_then(task_label);
                let name = thread["agentNickname"].as_str().map(str::to_owned);
                out.push(self.child(model_id, owner, id, parent, (label, name), state));
                false
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        out
    }

    /// Routes an event for a thread other than the owner's to the child's
    /// channel or to the unidentified channel. Returns `None` to drop an event
    /// with no content, or with no content the child's other records lack.
    pub fn foreign(
        &mut self,
        model_id: &str,
        owner: &str,
        thread: Option<&str>,
        method: &str,
        params: &Value,
    ) -> Option<ShimToCp> {
        // A sub-agent's aggregated turn diff repeats every per-file change of
        // its turn so far, and Codex resends it unchanged after each patch,
        // command and message. The per-file `fileChange` items are kept, and
        // replaying them reproduces the aggregate (measured on 0.163.0,
        // 14 November 2026). The diff is dropped before the known and
        // unannounced branches, so an unannounced thread's diff does not
        // reach the unidentified channel either. The owner's own turn diff
        // never reaches this function.
        if method == "turn/diff/updated" {
            return None;
        }
        let known = thread.filter(|thread| self.known.contains_key(*thread));
        if let Some(child) = known {
            if let Some(state) = Self::own_state(method, params) {
                let parent = self.known[child].clone();
                return Some(self.child(model_id, owner, child, &parent, (None, None), state));
            }
        }
        let record = match known {
            Some(_) => child_record(method, params)?,
            None if method == "thread/status/changed" => return None,
            None => serde_json::json!({ "method": method, "params": params }),
        };
        let agent = known.unwrap_or(UNIDENTIFIED_AGENT).to_owned();
        Some(self.envelope(model_id, owner, &agent, NativeEventKind::Record { record }))
    }

    /// Maps a child's own turn events to its state. They are the only
    /// evidence that it is running or how it ended. Of the loaded-state
    /// changes only `notLoaded` counts, because `idle` and `active` repeat the
    /// turn events.
    fn own_state(method: &str, params: &Value) -> Option<NativeState> {
        match method {
            "turn/started" => Some(NativeState::Running),
            "turn/completed" => Some(match params["turn"]["status"].as_str() {
                Some("completed") => NativeState::Completed,
                Some("interrupted") => NativeState::Cancelled,
                Some("failed") => NativeState::Failed,
                _ => NativeState::Unknown,
            }),
            "thread/status/changed" => {
                (params["status"]["type"] == "notLoaded").then_some(NativeState::Unknown)
            }
            _ => None,
        }
    }

    /// Routes an inter-agent message on the owner's own thread to the child
    /// at its other end, found by task path, or to the unidentified channel
    /// when the path names no announced child. It never goes to the owner's
    /// conversation, because the owner did not write it.
    pub fn inter_agent(&mut self, model_id: &str, owner: &str, params: &Value) -> ShimToCp {
        let item = &params["item"];
        let path = match item["author"].as_str() {
            Some("/root") => item["recipient"].as_str(),
            author => author,
        };
        let agent = path
            .and_then(|path| self.paths.get(path))
            .cloned()
            .unwrap_or_else(|| UNIDENTIFIED_AGENT.to_owned());
        let record = serde_json::json!({ "method": "rawResponseItem/completed", "params": params });
        self.envelope(model_id, owner, &agent, NativeEventKind::Record { record })
    }

    fn child(
        &mut self,
        model_id: &str,
        owner: &str,
        child: &str,
        parent: &str,
        (label, name): (Option<String>, Option<String>),
        state: NativeState,
    ) -> ShimToCp {
        let parent = (parent != owner).then(|| parent.to_owned());
        self.envelope(
            model_id,
            owner,
            child,
            NativeEventKind::Child {
                parent,
                label,
                name,
                state,
            },
        )
    }

    fn envelope(
        &mut self,
        model_id: &str,
        owner: &str,
        agent: &str,
        event: NativeEventKind,
    ) -> ShimToCp {
        self.cursor += 1;
        ShimToCp::NativeEvent {
            model_id: model_id.into(),
            envelope: NativeEventEnvelope {
                harness_session_id: owner.into(),
                native_agent_id: agent.into(),
                native_generation: None,
                source_cursor: self.cursor,
                event,
            },
        }
    }
}

/// Returns the thread an event belongs to when it is not the owner's: its
/// own `threadId`, or `"unattributed"` when it names none and is not a
/// connection-wide notification. Returns `None` for the owner's events and
/// for connection-wide notifications.
pub(super) fn foreign_thread(owner: Option<&str>, method: &str, params: &Value) -> Option<String> {
    let owner = owner?;
    let thread = params.get("threadId").and_then(Value::as_str).or_else(|| {
        (method == "thread/started")
            .then(|| params["thread"]["id"].as_str())
            .flatten()
    });
    match thread {
        Some(thread) if thread == owner => None,
        Some(thread) if !thread.is_empty() => Some(thread.to_owned()),
        // These notifications of the installed protocol describe the
        // connection or configuration, not a conversation. An unknown method
        // with no thread goes to the unattributed channel, never to the
        // owner.
        _ if global_notification(method) => None,
        _ => Some("unattributed".into()),
    }
}

pub(super) fn global_notification(method: &str) -> bool {
    matches!(
        method,
        "configWarning"
            | "deprecationNotice"
            | "account/updated"
            | "account/rateLimits/updated"
            | "remoteControl/status/changed"
    )
}

/// Returns the record the owner's own trace would keep for the same event,
/// so a child's conversation reads the same way as the owner's.
fn child_record(method: &str, params: &Value) -> Option<Value> {
    match method {
        "item/started" => {
            let kind = params["item"]["type"].as_str().unwrap_or_default();
            super::session::TRACED_WHILE_RUNNING
                .contains(&kind)
                .then(|| params.clone())
        }
        "item/completed" => Some(params.clone()),
        "turn/started"
        | "turn/completed"
        | "thread/tokenUsage/updated"
        | "thread/status/changed" => None,
        _ if method.starts_with(super::session::BOOKKEEPING_PREFIX) => None,
        _ => Some(serde_json::json!({ "method": method, "params": params })),
    }
}

/// The last component of an agent path, when it is a valid task label.
fn task_label(path: &str) -> Option<String> {
    path.rsplit('/')
        .next()
        .filter(|label| proto::payload::valid_native_task_label(label))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn activity(kind: &str, child: &str) -> Value {
        json!({"type":"subAgentActivity","id":"call","kind":kind,"agentThreadId":child,"agentPath":"/root/seq_a"})
    }
    fn summary(out: &[ShimToCp]) -> Vec<String> {
        out.iter()
            .map(|m| match m {
                ShimToCp::NativeEvent { envelope, .. } => match &envelope.event {
                    NativeEventKind::Child {
                        parent,
                        state,
                        label,
                        ..
                    } => format!(
                        "{} {state:?} under {} label {}",
                        envelope.native_agent_id,
                        parent.as_deref().unwrap_or("owner"),
                        label.as_deref().unwrap_or("-")
                    ),
                    NativeEventKind::Record { record } => format!(
                        "{} record {}",
                        envelope.native_agent_id,
                        record["item"]["type"]
                            .as_str()
                            .or(record["method"].as_str())
                            .unwrap_or("?")
                    ),
                },
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_child_is_announced_settled_and_fed_by_the_harness_itself() {
        let mut c = Children::default();
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("started", "k1"))),
            ["k1 Running under owner label seq_a"]
        );
        let msg = json!({"threadId":"k1","turnId":"t","item":{"type":"agentMessage","id":"x","text":"child done"}});
        assert_eq!(
            summary(&[c
                .foreign("m", "own", Some("k1"), "item/completed", &msg)
                .unwrap()]),
            ["k1 record agentMessage"]
        );
        assert_eq!(
            summary(&[c
                .foreign("m", "own", Some("k1"), "turn/completed", &json!({}))
                .unwrap()]),
            ["k1 Unknown under owner label -"],
            "a turn end that names no status says nothing about how it ended"
        );
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("completed", "k1"))),
            ["k1 Completed under owner label seq_a"]
        );
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("interrupted", "k1"))),
            ["k1 Cancelled under owner label seq_a"]
        );
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("interacted", "k1"))),
            ["k1 Discovered under owner label seq_a"]
        );
    }

    fn turn_event(c: &mut Children, child: &str, method: &str, params: Value) -> Vec<String> {
        summary(
            &c.foreign("m", "own", Some(child), method, &params)
                .into_iter()
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn interacted_after_completed_claims_no_state() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "k1"));
        c.activity("m", "own", "own", &activity("completed", "k1"));
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("interacted", "k1"))),
            ["k1 Discovered under owner label seq_a"]
        );
    }

    #[test]
    fn interacted_after_interrupted_claims_no_state() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "k1"));
        c.activity("m", "own", "own", &activity("interrupted", "k1"));
        assert_eq!(
            summary(&c.activity("m", "own", "own", &activity("interacted", "k1"))),
            ["k1 Discovered under owner label seq_a"]
        );
    }

    #[test]
    fn a_followup_turn_reports_running_then_completed() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "k1"));
        c.activity("m", "own", "own", &activity("completed", "k1"));
        c.activity("m", "own", "own", &activity("interacted", "k1"));
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "turn/started",
                json!({"threadId":"k1","turn":{"id":"t2","status":"inProgress"}})
            ),
            ["k1 Running under owner label -"]
        );
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "turn/completed",
                json!({"threadId":"k1","turn":{"id":"t2","status":"completed"}})
            ),
            ["k1 Completed under owner label -"]
        );
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "turn/completed",
                json!({"threadId":"k1","turn":{"status":"failed"}})
            ),
            ["k1 Failed under owner label -"]
        );
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "turn/completed",
                json!({"threadId":"k1","turn":{"status":"somethingNew"}})
            ),
            ["k1 Unknown under owner label -"]
        );
    }

    #[test]
    fn a_child_turn_interrupted_reports_cancelled() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "k1"));
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "turn/completed",
                json!({"threadId":"k1","turn":{"status":"interrupted"}})
            ),
            ["k1 Cancelled under owner label -"]
        );
    }

    #[test]
    fn not_loaded_reports_unknown() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "k1"));
        assert_eq!(
            turn_event(
                &mut c,
                "k1",
                "thread/status/changed",
                json!({"threadId":"k1","status":{"type":"notLoaded"}})
            ),
            ["k1 Unknown under owner label -"]
        );
        assert!(
            c.foreign(
                "m",
                "own",
                Some("k1"),
                "thread/status/changed",
                &json!({"threadId":"k1","status":{"type":"idle"}})
            )
            .is_none(),
            "idle and active say nothing the turn events do not"
        );
    }

    #[test]
    fn an_unannounced_not_loaded_is_still_dropped() {
        let mut c = Children::default();
        assert!(c
            .foreign(
                "m",
                "own",
                Some("ghost"),
                "thread/status/changed",
                &json!({"threadId":"ghost","status":{"type":"notLoaded"}})
            )
            .is_none());
    }

    #[test]
    fn a_grandchild_hangs_from_the_thread_that_announced_it() {
        let mut c = Children::default();
        c.activity("m", "own", "own", &activity("started", "outer"));
        assert_eq!(
            summary(&c.activity("m", "own", "outer", &activity("started", "inner"))),
            ["inner Running under outer label seq_a"]
        );
        assert!(
            c.activity("m", "own", "stranger", &activity("started", "x"))
                .is_empty(),
            "an unannounced spawner is no parent"
        );
    }

    #[test]
    fn an_unannounced_thread_is_unidentified_and_an_empty_status_is_dropped() {
        let mut c = Children::default();
        let ev = c
            .foreign(
                "m",
                "own",
                Some("ghost"),
                "item/completed",
                &json!({"threadId":"ghost","item":{"type":"agentMessage"}}),
            )
            .unwrap();
        assert_eq!(
            summary(&[ev]),
            [format!("{UNIDENTIFIED_AGENT} record item/completed")]
        );
        assert!(c
            .foreign(
                "m",
                "own",
                Some("ghost"),
                "thread/status/changed",
                &json!({})
            )
            .is_none());
        assert!(
            c.foreign("m", "own", None, "item/completed", &json!({}))
                .is_some(),
            "no thread at all is unidentified too"
        );
    }

    #[test]
    fn listed_children_arrive_parent_first_with_their_own_parent() {
        let mut c = Children::default();
        let threads = [
            json!({"id":"inner","parentThreadId":"outer","status":{"type":"notLoaded"},"agentNickname":"Turing",
                "source":{"subAgent":{"thread_spawn":{"agent_path":"/root/outer/inner"}}}}),
            json!({"id":"outer","parentThreadId":"own","status":{"type":"active"}}),
            json!({"id":"orphan","parentThreadId":"nobody","status":{"type":"idle"}}),
        ];
        assert_eq!(
            summary(&c.listed("m", "own", &threads)),
            [
                "outer Running under owner label -",
                "inner Unknown under outer label inner"
            ]
        );
    }
}
