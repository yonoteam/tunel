//! The JSON-RPC client `codex app-server` needs, rather than the one the
//! protocol's shape suggests.
//!
//! Three properties of the real server decide everything in this file, and all
//! three were measured against the installed build rather than read off its
//! own generated types:
//!
//! - **The next line is not your reply.** Unsolicited notifications arrive
//!   before anything has been asked for, so a reply is found by its `id` and
//!   never by its position in the stream.
//! - **A malformed line draws no reply at all.** The server answers a bad
//!   request with silence, so nothing in the protocol will ever end a wait.
//!   Every request this side sends therefore carries its own deadline, and
//!   `expired` is what turns a wait that will never end into something the
//!   resident's trace can say out loud.
//! - **The server sends fields its own generated TypeScript does not list.**
//!   Nothing here refuses a message for carrying more than it was expected to:
//!   a line is read as `serde_json::Value` and only the fields that decide what
//!   it *is* are looked at. There is deliberately no `deny_unknown_fields` in
//!   this module, and adding one would break this client against the very
//!   build it was written for.
//!
//! `RequestId` on this protocol is `string | number`, so an id is carried as a
//! `serde_json::Value` and never narrowed to a `String` — narrowing loses
//! replies, and a lost reply is a turn that never finishes.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// How long a request waits for its reply before this client stops expecting
/// one.
///
/// Generous, because every request here is answered by a local process and the
/// slow ones touch git and sqlite before they answer; bounded, because the
/// alternative to a bound is a resident parked forever with nothing in its
/// trace saying why. A call that is genuinely long-running gets its own
/// deadline through `request_within` rather than moving this number.
/// Reached only by this file's tests today: every caller in `session` names
/// its own deadline, because none of the calls it makes has this one's shape.
/// Marked at the item rather than by an allow over the whole module, so the
/// day something does use it the marker is the thing that has to go.
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60);

/// One outstanding request and what to do with its reply.
///
/// The method is kept because it is the only thing that can be said about a
/// request that timed out: by then the params are gone and the id means
/// nothing to anybody reading a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub method: String,
    pub deadline: Instant,
}

/// The writing half of a conversation with app-server, and the record of what
/// it is still waiting to hear back about.
pub struct Rpc<W: Write> {
    out: W,
    next_id: u64,
    /// Ordered, so a sweep reports timed-out requests in the order they were
    /// sent — the order the trace should read in.
    outstanding: BTreeMap<u64, Pending>,
    history: Arc<Mutex<Option<HistoryIdentity>>>,
}

/// The raw reader needs only this identity, never the session or stdin lock.
/// This mutex is held only while copying/replacing these few scalar fields.
#[derive(Clone, Copy)]
pub struct HistoryIdentity {
    pub id: u64,
    pub can_shrink: bool,
    pub deadline: Instant,
}

impl<W: Write> Rpc<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            // Ids start at one rather than zero. Zero is a legal request id and
            // an equally legal "unset", and the two are impossible to tell
            // apart in a log at the moment it matters.
            next_id: 1,
            outstanding: BTreeMap::new(),
            history: Arc::default(),
        }
    }

    /// Send a request with the default deadline, and report the id its reply
    /// will carry.
    ///
    /// Reached only by this file's tests today; see [`DEFAULT_DEADLINE`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request(&mut self, method: &str, params: Value) -> anyhow::Result<u64> {
        self.request_within(method, params, DEFAULT_DEADLINE)
    }

    /// The same, for a call whose honest deadline is not the default one.
    pub fn request_within(
        &mut self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> anyhow::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = serde_json::Map::new();
        message.insert("id".into(), json!(id));
        message.insert("method".into(), json!(method));
        insert_params(&mut message, params);
        if matches!(method, "thread/turns/list" | "thread/items/list") {
            // Publish before the write: a fast server may answer before the
            // sending thread returns. A failed write revokes this identity.
            *self.history.lock().unwrap() = Some(HistoryIdentity {
                id,
                can_shrink: message["params"]["limit"].as_u64().is_some_and(|n| n > 1),
                deadline: Instant::now() + within,
            });
        }
        // Recorded only once the transport accepts the complete request. In
        // production that is the bounded input queue; asynchronous pipe
        // failure terminates the source visibly. An enqueue refusal is not
        // left outstanding to produce a second, misleading timeout later.
        if let Err(error) = self.write_line(&Value::Object(message)) {
            self.clear_history(id);
            return Err(error);
        }
        self.outstanding.insert(
            id,
            Pending {
                method: method.to_string(),
                deadline: Instant::now() + within,
            },
        );
        Ok(id)
    }

    /// Send a notification: no id, and so nothing to wait for.
    pub fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        let mut message = serde_json::Map::new();
        message.insert("method".into(), json!(method));
        insert_params(&mut message, params);
        self.write_line(&Value::Object(message))
    }

    /// Answer a request the server made of us.
    ///
    /// The id is handed back exactly as it arrived, whatever JSON type it was.
    pub fn reply(&mut self, id: &Value, result: Value) -> anyhow::Result<()> {
        self.write_line(&json!({ "id": id, "result": result }))
    }

    /// Refuse a request the server made of us, in the shape it expects.
    pub fn reply_error(&mut self, id: &Value, code: i64, message: &str) -> anyhow::Result<()> {
        self.write_line(&json!({ "id": id, "error": { "code": code, "message": message } }))
    }

    /// Take the outstanding request a reply belongs to, if it is still one.
    ///
    /// `None` means nothing here is waiting on that id — a reply that arrived
    /// after its deadline had already been swept, or one to a request this
    /// client never sent. Either way it is news, not something to act on
    /// silently.
    pub fn resolve(&mut self, id: &Value) -> Option<Pending> {
        let id = our_id(id)?;
        self.clear_history(id);
        self.outstanding.remove(&id)
    }

    /// Requests whose deadline has passed, removed from the outstanding map.
    ///
    /// Removed rather than left, because the caller writes the trace record
    /// that accounts for each one and a request accounted for twice reads as
    /// two failures.
    pub fn expired(&mut self, now: Instant) -> Vec<(u64, Pending)> {
        let due: Vec<u64> = self
            .outstanding
            .iter()
            .filter(|(_, pending)| pending.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        due.into_iter()
            .filter_map(|id| {
                self.clear_history(id);
                self.outstanding.remove(&id).map(|pending| (id, pending))
            })
            .collect()
    }

    /// How many requests are still waiting for a reply.
    ///
    /// Reached only by this file's tests today, which is where the outstanding
    /// map is checked against what was sent.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn outstanding(&self) -> usize {
        self.outstanding.len()
    }

    pub fn history_identity(&self) -> Arc<Mutex<Option<HistoryIdentity>>> {
        Arc::clone(&self.history)
    }

    fn clear_history(&self, id: u64) {
        let mut history = self.history.lock().unwrap();
        if history.is_some_and(|h| h.id == id) {
            *history = None;
        }
    }

    pub fn has_pending(&self, method: &str) -> bool {
        self.outstanding.values().any(|p| p.method == method)
    }

    /// One message, one line, flushed.
    ///
    /// `jsonrpc` is deliberately absent: this server omits it and its own
    /// documentation says to.
    fn write_line(&mut self, message: &Value) -> anyhow::Result<()> {
        writeln!(self.out, "{message}")?;
        self.out.flush()?;
        Ok(())
    }
}

/// `params` goes in unless there is nothing to say.
///
/// Several methods on this protocol declare their params as `undefined`, which
/// on the wire is an absent key and not a null one; a null where a struct is
/// expected is a type error, and this server refuses those loudly.
fn insert_params(message: &mut serde_json::Map<String, Value>, params: Value) {
    if !params.is_null() {
        message.insert("params".into(), params);
    }
}

/// The id of one of *our* requests, as it comes back.
///
/// A number is what this client sends and what the server has been measured to
/// echo. A string that spells the same number is accepted too: `RequestId` is
/// `string | number` on this protocol, and refusing that form would silently
/// drop every reply from a build that chose it — the loudest possible failure
/// turned into the quietest one.
fn our_id(id: &Value) -> Option<u64> {
    match id {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// One line of app-server stdout, classified.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Reply {
        id: Value,
        result: Value,
    },
    Failure {
        id: Value,
        code: i64,
        message: String,
    },
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    /// A line this client could make nothing of. Kept whole: it is the only
    /// evidence of a protocol that has moved, and dropping it leaves a silence
    /// nobody can diagnose.
    Unreadable {
        raw: String,
    },
}

/// What one line of app-server output is.
///
/// **The order of these tests is the whole of this function.** A line carrying
/// `method` *and* `id` is a request the server is blocked on; `method` alone is
/// a notification. Read the other way round, a server request is dropped as
/// news and the turn behind it waits forever — which is exactly what an
/// approval request is.
pub fn classify(line: &str) -> Incoming {
    let unreadable = || Incoming::Unreadable {
        raw: line.to_string(),
    };
    let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line) else {
        return unreadable();
    };
    // An explicitly null id is not an id: JSON-RPC spells "nothing to answer"
    // that way, and replying to it would address a request that does not exist.
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        let method = method.to_string();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        return match id {
            Some(id) => Incoming::ServerRequest { id, method, params },
            None => Incoming::Notification { method, params },
        };
    }
    if let Some(error) = message.get("error") {
        return Incoming::Failure {
            id: id.unwrap_or(Value::Null),
            // Zero is not a code this protocol uses; it is what stands in when
            // the server gave none, and it is better than refusing to report a
            // failure that plainly happened.
            code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                // Better the whole error than the word "error": whatever shape
                // it took, it is what somebody will have to read.
                .unwrap_or_else(|| error.to_string()),
        };
    }
    if let Some(result) = message.get("result") {
        return Incoming::Reply {
            id: id.unwrap_or(Value::Null),
            result: result.clone(),
        };
    }
    unreadable()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything a client wrote, as lines.
    fn lines_written(bytes: &[u8]) -> Vec<Value> {
        std::str::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("each write is one JSON line"))
            .collect()
    }

    #[test]
    fn a_notification_is_not_mistaken_for_a_reply() {
        // Measured: configWarning and remoteControl/status/changed arrive
        // before anything is asked for. A reader that treats the next line as
        // its reply is wrong from the first exchange onward.
        let line = r#"{"method":"configWarning","params":{"summary":"x"},"emittedAtMs":1}"#;
        match classify(line) {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "configWarning");
                assert_eq!(params["summary"], "x");
            }
            other => panic!("expected a notification, got {other:?}"),
        }
    }

    #[test]
    fn an_error_reply_is_matched_to_its_request_by_id() {
        // Measured: the id is serialized after `error`, which is how a first
        // reading of the probe concluded it was absent.
        let line = r#"{"error":{"code":-32600,"message":"Invalid request"},"id":8}"#;
        match classify(line) {
            Incoming::Failure { id, code, message } => {
                assert_eq!(id, json!(8));
                assert_eq!(code, -32600);
                assert_eq!(message, "Invalid request");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn a_string_id_survives_being_carried() {
        // RequestId is `string | number`. Narrowing it to String loses replies;
        // narrowing it to a number loses them the other way.
        let line = r#"{"id":"req-a","result":{}}"#;
        match classify(line) {
            Incoming::Reply { id, .. } => assert_eq!(id, json!("req-a")),
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[test]
    fn a_server_request_is_told_apart_from_a_notification_by_having_an_id() {
        // The one that costs a turn if it is read the other way round: an
        // approval request classified as news is never answered, and the
        // harness waits on it forever.
        let line =
            r#"{"id":3,"method":"item/fileChange/requestApproval","params":{"threadId":"t"}}"#;
        match classify(line) {
            Incoming::ServerRequest { id, method, params } => {
                assert_eq!(id, json!(3));
                assert_eq!(method, "item/fileChange/requestApproval");
                assert_eq!(params["threadId"], "t");
            }
            other => panic!("expected a server request, got {other:?}"),
        }
    }

    #[test]
    fn a_reply_carrying_fields_this_build_has_never_heard_of_is_still_a_reply() {
        // Measured: the server sends `extra`, `historyMode` and
        // `canAcceptDirectInput`, none of which are in its own generated
        // TypeScript.
        let line = r#"{"id":2,"result":{"thread":{"id":"t"},"extra":null,"historyMode":"legacy"}}"#;
        match classify(line) {
            Incoming::Reply { id, result } => {
                assert_eq!(id, json!(2));
                assert_eq!(result["thread"]["id"], "t");
                assert_eq!(result["historyMode"], "legacy");
            }
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[test]
    fn a_request_nobody_answers_expires_instead_of_waiting_forever() {
        // Measured: a malformed line draws no reply at all. Without a deadline
        // the resident parks with nothing in the trace saying why.
        let mut rpc = Rpc::new(std::io::sink());
        let id = rpc.request("thread/start", json!({})).expect("sent");
        let expired = rpc.expired(Instant::now() + Duration::from_secs(120));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, id);
        // The method, because it is the only thing left that can be said about
        // a request that timed out.
        assert_eq!(expired[0].1.method, "thread/start");
    }

    #[test]
    fn a_line_that_is_not_json_is_surfaced_rather_than_dropped() {
        assert!(matches!(
            classify("not json at all"),
            Incoming::Unreadable { .. }
        ));
    }

    #[test]
    fn json_that_is_not_a_message_is_unreadable_rather_than_half_understood() {
        // A bare value and an object with none of the four deciding keys are
        // both things this protocol never sends; treating either as a reply
        // would resolve a request with nothing in it.
        for line in [r#"42"#, r#"["a"]"#, r#"{}"#, r#"{"emittedAtMs":1}"#, ""] {
            assert!(
                matches!(classify(line), Incoming::Unreadable { .. }),
                "{line:?} was read as a message"
            );
        }
    }

    #[test]
    fn an_unreadable_line_is_carried_whole() {
        // It is the only evidence that the protocol moved; a marker without the
        // text is a silence with a timestamp.
        match classify("<html>502 Bad Gateway</html>") {
            Incoming::Unreadable { raw } => assert_eq!(raw, "<html>502 Bad Gateway</html>"),
            other => panic!("expected an unreadable line, got {other:?}"),
        }
    }

    #[test]
    fn a_null_id_beside_a_method_is_news_and_not_something_to_answer() {
        // Replying to it would address a request that does not exist, and this
        // server has been measured to answer a bad line with silence — so the
        // mistake would cost a deadline rather than an error.
        match classify(r#"{"id":null,"method":"configWarning","params":{}}"#) {
            Incoming::Notification { method, .. } => assert_eq!(method, "configWarning"),
            other => panic!("expected a notification, got {other:?}"),
        }
    }

    #[test]
    fn a_notification_that_carries_no_params_is_still_a_notification() {
        match classify(r#"{"method":"remoteControl/status/changed"}"#) {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "remoteControl/status/changed");
                assert_eq!(params, Value::Null);
            }
            other => panic!("expected a notification, got {other:?}"),
        }
    }

    #[test]
    fn a_failure_with_no_message_still_says_what_the_server_sent() {
        // The shape is not guaranteed by anything this side controls, and a
        // failure reported as the empty string is a failure nobody can act on.
        match classify(r#"{"error":{"detail":"gone"},"id":4}"#) {
            Incoming::Failure { message, code, .. } => {
                assert_eq!(code, 0);
                assert!(message.contains("gone"), "{message}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn a_request_is_one_line_naming_its_method_and_its_id() {
        let mut buf = Vec::new();
        let mut rpc = Rpc::new(&mut buf);
        let id = rpc
            .request("thread/start", json!({"cwd": "/srv/p"}))
            .expect("sent");
        let written = lines_written(&buf);
        assert_eq!(written.len(), 1, "{written:?}");
        assert_eq!(written[0]["id"], json!(id));
        assert_eq!(written[0]["method"], "thread/start");
        assert_eq!(written[0]["params"]["cwd"], "/srv/p");
        // Omitted, because this server omits it and its own documentation says
        // to.
        assert!(written[0].get("jsonrpc").is_none(), "{written:?}");
    }

    #[test]
    fn every_request_gets_an_id_of_its_own() {
        // Two requests sharing an id is one reply resolving the wrong wait, and
        // the other one timing out for no reason anybody can see.
        let mut rpc = Rpc::new(std::io::sink());
        let first = rpc.request("thread/start", json!({})).expect("sent");
        let second = rpc.request("turn/start", json!({})).expect("sent");
        assert_ne!(first, second);
        assert_eq!(rpc.outstanding(), 2);
    }

    #[test]
    fn a_notification_this_side_sends_carries_no_id_and_waits_for_nothing() {
        // An id would make the server answer it, and nothing here would ever
        // take that answer off the outstanding map.
        let mut buf = Vec::new();
        let mut rpc = Rpc::new(&mut buf);
        rpc.notify("initialized", json!({})).expect("sent");
        assert_eq!(rpc.outstanding(), 0);
        drop(rpc);
        let written = lines_written(&buf);
        assert_eq!(written[0]["method"], "initialized");
        assert!(written[0].get("id").is_none(), "{written:?}");
    }

    #[test]
    fn a_call_that_takes_no_params_sends_no_params_key() {
        // `undefined` on this protocol is an absent key, not a null one, and a
        // null where a struct is expected is refused.
        let mut buf = Vec::new();
        let mut rpc = Rpc::new(&mut buf);
        rpc.request("account/logout", Value::Null).expect("sent");
        let written = lines_written(&buf);
        assert!(written[0].get("params").is_none(), "{written:?}");
    }

    #[test]
    fn an_answer_to_the_server_carries_the_id_exactly_as_it_arrived() {
        // The id came from the server, so its JSON type is the server's to
        // choose. Sending a number back for a string is a request nobody
        // answered.
        let mut buf = Vec::new();
        let mut rpc = Rpc::new(&mut buf);
        rpc.reply(&json!("req-a"), json!({"decision": "approved"}))
            .expect("sent");
        rpc.reply_error(&json!(7), -32601, "unsupported")
            .expect("sent");
        let written = lines_written(&buf);
        assert_eq!(written[0]["id"], json!("req-a"));
        assert_eq!(written[0]["result"]["decision"], "approved");
        assert_eq!(written[1]["id"], json!(7));
        assert_eq!(written[1]["error"]["code"], -32601);
        assert_eq!(written[1]["error"]["message"], "unsupported");
    }

    #[test]
    fn a_request_that_was_answered_is_not_reported_as_a_timeout() {
        // The failure this guards: every answered request also expiring a
        // minute later, so the trace fills with timeouts for work that
        // completed.
        let mut rpc = Rpc::new(std::io::sink());
        let id = rpc.request("thread/start", json!({})).expect("sent");
        let resolved = rpc
            .resolve(&json!(id))
            .expect("the reply matched its request");
        assert_eq!(resolved.method, "thread/start");
        assert!(rpc
            .expired(Instant::now() + Duration::from_secs(120))
            .is_empty());
    }

    #[test]
    fn a_reply_to_a_request_this_client_never_sent_resolves_nothing() {
        let mut rpc = Rpc::new(std::io::sink());
        rpc.request("thread/start", json!({})).expect("sent");
        assert!(rpc.resolve(&json!(9999)).is_none());
        assert!(rpc.resolve(&json!("t-1")).is_none());
        assert_eq!(rpc.outstanding(), 1);
    }

    #[test]
    fn an_id_that_came_back_as_a_string_still_finds_its_request() {
        // `RequestId` is `string | number`, and a build that echoed ids as
        // strings would otherwise lose every reply — the quietest failure
        // available here.
        let mut rpc = Rpc::new(std::io::sink());
        let id = rpc.request("thread/start", json!({})).expect("sent");
        assert!(rpc.resolve(&json!(id.to_string())).is_some());
    }

    #[test]
    fn a_request_still_inside_its_deadline_is_left_alone() {
        // The other half of the timeout rule: a sweep that took everything
        // would abandon requests the server is about to answer.
        let mut rpc = Rpc::new(std::io::sink());
        rpc.request("thread/start", json!({})).expect("sent");
        assert!(rpc.expired(Instant::now()).is_empty());
        assert_eq!(rpc.outstanding(), 1);
    }

    #[test]
    fn a_request_reports_its_timeout_once() {
        // Removed by the sweep, because the caller writes a trace record for
        // each one and a request accounted for twice reads as two failures.
        let mut rpc = Rpc::new(std::io::sink());
        rpc.request("thread/start", json!({})).expect("sent");
        let late = Instant::now() + Duration::from_secs(120);
        assert_eq!(rpc.expired(late).len(), 1);
        assert!(rpc.expired(late).is_empty());
        assert_eq!(rpc.outstanding(), 0);
    }

    #[test]
    fn a_call_may_name_a_deadline_of_its_own() {
        // Not every call is answered on the same timescale, and the answer to
        // one that is not must not be moving the number every other call uses.
        let mut rpc = Rpc::new(std::io::sink());
        let patient = rpc
            .request_within("turn/start", json!({}), Duration::from_secs(3600))
            .expect("sent");
        let brisk = rpc
            .request_within("thread/start", json!({}), Duration::from_millis(1))
            .expect("sent");
        let expired = rpc.expired(Instant::now() + Duration::from_secs(60));
        assert_eq!(expired.len(), 1, "{expired:?}");
        assert_eq!(expired[0].0, brisk);
        assert_eq!(rpc.outstanding(), 1, "the patient request was swept early");
        assert!(rpc.resolve(&json!(patient)).is_some());
    }

    #[test]
    fn timed_out_requests_are_reported_in_the_order_they_were_sent() {
        // They become trace records, and a transcript that reports the second
        // failure before the first is a transcript nobody can follow.
        let mut rpc = Rpc::new(std::io::sink());
        let first = rpc.request("initialize", json!({})).expect("sent");
        let second = rpc.request("thread/start", json!({})).expect("sent");
        let third = rpc.request("turn/start", json!({})).expect("sent");
        let expired = rpc.expired(Instant::now() + Duration::from_secs(120));
        assert_eq!(
            expired.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![first, second, third]
        );
    }

    #[test]
    fn a_request_that_could_not_be_written_is_not_waited_on() {
        // Nothing was sent, so nothing will answer. Held outstanding it would
        // surface a minute later as a timeout — a second account of a failure
        // the caller was already handed.
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut rpc = Rpc::new(Broken);
        assert!(rpc.request("thread/start", json!({})).is_err());
        assert_eq!(rpc.outstanding(), 0);
        assert!(rpc
            .expired(Instant::now() + Duration::from_secs(120))
            .is_empty());
    }
}
