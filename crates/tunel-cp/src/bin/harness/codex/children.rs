//! Codex's own account of its sub-agents, keyed as it arrives.
//!
//! The app-server streams every child thread's events on the parent's
//! connection, each tagged with the child's `threadId`, and announces each
//! child with a `subAgentActivity` item on the thread that spawned it:
//! `agentThreadId` names the child, `agentPath` its task name, `kind` what
//! happened (`started`, `completed`, `interrupted`, `interacted`). Measured on
//! 0.162.1 (17 October 2026): the
//! announcement always precedes the child's own events, except one
//! `thread/status/changed`, which carries nothing.
//!
//! An event for a thread nobody announced goes to the owner's unidentified
//! channel: never to the owner's own conversation, and never to a guess.

use proto::payload::NativeState;
use serde_json::Value;
use std::collections::HashMap;
use tunel_cp::adapter::ShimToCp;
use tunel_cp::native::{NativeEventEnvelope, NativeEventKind, UNIDENTIFIED_AGENT};

/// Threads remembered. Past it a new child is not remembered, so its events
/// are unidentified rather than wrongly keyed.
const MAX_TRACKED: usize = 4096;

#[derive(Default)]
pub(super) struct Children {
    /// Announced child threads, with the thread that spawned each.
    known: HashMap<String, String>,
    /// Each announced child's task path (`/root/<name>`), the only name an
    /// inter-agent message gives its author and recipient.
    paths: HashMap<String, String>,
    cursor: u64,
}

impl Children {
    /// A `subAgentActivity` item seen on `thread` (the owner's or a child's):
    /// the child it names, created or moved.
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
            Some("started" | "interacted") => NativeState::Running,
            Some("completed") => NativeState::Completed,
            Some("interrupted") => NativeState::Cancelled,
            // A kind not yet measured says the child exists and nothing more.
            _ => NativeState::Running,
        };
        // A spawner the shim has not seen announced cannot be a parent.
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

    /// Children the server lists for a resumed owner, as `thread/list` returns
    /// them: each with its own parent, nickname and task path.
    pub fn listed(&mut self, model_id: &str, owner: &str, threads: &[Value]) -> Vec<ShimToCp> {
        let mut pending: Vec<&Value> = threads.iter().collect();
        let mut out = Vec::new();
        // Parent-first, whatever order the page came in.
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
                    // Not running now, and nothing here says how it ended.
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

    /// An event for a thread other than the owner's: the child's record, or
    /// the unidentified channel's. `None` drops it as carrying nothing, or
    /// nothing the child's other records do not.
    pub fn foreign(
        &mut self,
        model_id: &str,
        owner: &str,
        thread: Option<&str>,
        method: &str,
        params: &Value,
    ) -> Option<ShimToCp> {
        // A sub-agent's aggregated turn diff restates, whole, every per-file
        // change of its turn so far, and Codex resends it unchanged after
        // each patch, command and message. The per-file `fileChange` items
        // stay, and replaying them reproduces what the aggregate describes
        // (measured on 0.163.0, 14 November 2026).
        // Dropped before either arm, so a thread not yet announced does not
        // carry it to the unidentified channel instead. The owner's own turn
        // diff never comes through here.
        if method == "turn/diff/updated" {
            return None;
        }
        let known = thread.filter(|thread| self.known.contains_key(*thread));
        let record = match known {
            Some(_) => child_record(method, params)?,
            None if method == "thread/status/changed" => return None,
            None => serde_json::json!({ "method": method, "params": params }),
        };
        let agent = known.unwrap_or(UNIDENTIFIED_AGENT).to_owned();
        Some(self.envelope(model_id, owner, &agent, NativeEventKind::Record { record }))
    }

    /// An inter-agent message on the owner's own thread: the child at the
    /// other end of it by task path, or the unidentified channel's when the
    /// path names no announced child. Either way not the owner's words.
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

/// The thread an event belongs to when it is not the owner's: its own
/// `threadId`, or `"unattributed"` when it names none and is not one of the
/// connection-wide notifications.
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
        // These installed-protocol notifications describe the connection or
        // configuration, not a conversation. Unknown methods fail closed.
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

/// What the owner's own trace would keep of the same event, so a child's
/// conversation reads the way the owner's does.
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
        assert!(c
            .foreign("m", "own", Some("k1"), "turn/completed", &json!({}))
            .is_none());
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
            ["k1 Running under owner label seq_a"]
        );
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
