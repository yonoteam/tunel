//! The JSON-RPC client for `codex app-server`, shaped by the server's measured
//! behaviour rather than by the protocol's declared shape.
//!
//! Three properties of the real server determine this file. All three were
//! measured against the installed build, not read from its generated types:
//!
//! - **The next line is not necessarily the reply.** Unsolicited notifications
//!   arrive before any request, so a reply is matched by its `id` and never by
//!   its position in the stream.
//! - **A malformed line gets no reply at all.** The server does not answer a
//!   bad request, so nothing in the protocol ends the wait. Every request this
//!   client sends therefore carries its own deadline, and `expired` turns a
//!   wait that would never end into a timeout the resident's trace records.
//! - **The server sends fields its own generated TypeScript does not list.**
//!   Nothing here refuses a message for carrying unexpected fields. A line is
//!   read as `serde_json::Value`, and only the fields that classify it are
//!   read. There is deliberately no `deny_unknown_fields` in this module:
//!   adding one would break this client against the build it was written for.
//!
//! The type `RequestId` on this protocol is `string | number`, so an id is carried as a
//! `serde_json::Value` and never narrowed to a `String`. Narrowing loses
//! replies, and a lost reply leaves a turn that never finishes.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// How long a request waits for its reply before this client stops expecting
/// one.
///
/// Long, because a local process answers every request and the slow ones run
/// git and sqlite first. Bounded, because without a bound a resident can wait
/// indefinitely with no trace record giving the reason. A long-running call
/// sets its own deadline through `request_within` rather than changing this
/// value. Only this file's tests use it: every caller in `session` sets its
/// own deadline. The `dead_code` allow is on this item rather than on the
/// module, so the first non-test use requires removing it.
#[cfg_attr(not(test), allow(dead_code))]
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60);

/// One outstanding request and what to do with its reply.
///
/// The method is kept because it is the only useful description of a request
/// that timed out: the params are no longer held, and the id means nothing to
/// a reader of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub method: String,
    pub deadline: Instant,
}

/// The writing half of a connection to app-server, with the requests still
/// awaiting a reply.
pub struct Rpc<W: Write> {
    out: W,
    next_id: u64,
    /// Ordered by id, so a sweep reports timed-out requests in the order they
    /// were sent, which is the order the trace records them in.
    outstanding: BTreeMap<u64, Pending>,
    history: Arc<Mutex<Option<HistoryIdentity>>>,
}

/// The identity of the outstanding history-page request. The raw stdout
/// reader reads only this, never the session or stdin lock, and the mutex
/// around it is held only while these scalar fields are copied or replaced.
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
            // Ids start at one. Zero is a legal request id and also a common
            // "unset" value, and a log cannot distinguish the two.
            next_id: 1,
            outstanding: BTreeMap::new(),
            history: Arc::default(),
        }
    }

    /// Sends a request with the default deadline and returns the id its reply
    /// will carry.
    ///
    /// Only this file's tests call it, as [`DEFAULT_DEADLINE`] explains.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request(&mut self, method: &str, params: Value) -> anyhow::Result<u64> {
        self.request_within(method, params, DEFAULT_DEADLINE)
    }

    /// Sends a request with the deadline `within` and returns the id its reply
    /// will carry.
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
            // Published before the write, because a fast server may answer
            // before the sending thread returns. A failed write clears it.
            *self.history.lock().unwrap() = Some(HistoryIdentity {
                id,
                can_shrink: message["params"]["limit"].as_u64().is_some_and(|n| n > 1),
                deadline: Instant::now() + within,
            });
        }
        // The request is recorded as outstanding only after the transport
        // accepts all of it. In production the transport is the bounded input
        // queue, and a later pipe failure ends the harness source with a
        // reported error. A refused enqueue is not recorded, so it cannot
        // produce a second, misleading timeout later.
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

    /// Sends a notification, which has no id and gets no reply.
    pub fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        let mut message = serde_json::Map::new();
        message.insert("method".into(), json!(method));
        insert_params(&mut message, params);
        self.write_line(&Value::Object(message))
    }

    /// Answers a request the server made.
    ///
    /// The id is sent back exactly as it arrived, whatever its JSON type.
    pub fn reply(&mut self, id: &Value, result: Value) -> anyhow::Result<()> {
        self.write_line(&json!({ "id": id, "result": result }))
    }

    /// Refuses a request the server made, with a JSON-RPC error object.
    pub fn reply_error(&mut self, id: &Value, code: i64, message: &str) -> anyhow::Result<()> {
        self.write_line(&json!({ "id": id, "error": { "code": code, "message": message } }))
    }

    /// Removes and returns the outstanding request a reply belongs to.
    ///
    /// A `None` result means no request is waiting on that id: the reply arrived after
    /// its request had been swept as expired, or it answers a request this
    /// client never sent. The caller reports either case rather than acting
    /// on the reply silently.
    pub fn resolve(&mut self, id: &Value) -> Option<Pending> {
        let id = our_id(id)?;
        self.clear_history(id);
        self.outstanding.remove(&id)
    }

    /// Removes and returns the requests whose deadline has passed.
    ///
    /// They are removed because the caller writes one trace record for each,
    /// and a request reported twice reads as two failures.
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

    /// The number of requests still waiting for a reply. Only this file's
    /// tests call it, to check the outstanding map against what was sent.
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

    /// Writes one message as one line and flushes it.
    ///
    /// The `jsonrpc` key is deliberately absent: this server omits it, and its
    /// own documentation says to omit it.
    fn write_line(&mut self, message: &Value) -> anyhow::Result<()> {
        writeln!(self.out, "{message}")?;
        self.out.flush()?;
        Ok(())
    }
}

/// Inserts `params` unless it is null.
///
/// Several methods on this protocol declare their params as `undefined`, which
/// on the wire is an absent key, not a null one. The server refuses a null
/// where it expects a struct with a type error.
fn insert_params(message: &mut serde_json::Map<String, Value>, params: Value) {
    if !params.is_null() {
        message.insert("params".into(), params);
    }
}

/// Parses the id of a reply to one of this client's requests.
///
/// This client sends numbers, and the server was measured to echo them as
/// numbers. A string spelling the same number is accepted too: `RequestId` is
/// `string | number` on this protocol, and refusing the string form would drop
/// every reply from a build that uses it, with no error reported.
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
    /// A line this client could not classify. It is kept whole because it is
    /// the only evidence that the protocol changed, and dropping it leaves a
    /// failure with nothing to diagnose it from.
    Unreadable {
        raw: String,
    },
}

/// Classifies one line of app-server output.
///
/// **The order of the checks is what matters in this function.** A line with
/// both `method` and `id` is a request the server is blocked on, and `method`
/// alone is a notification. With the checks reversed, a server request is
/// handled as a notification and never answered, and the turn waiting on it
/// waits indefinitely. Approval requests have exactly this shape.
pub fn classify(line: &str) -> Incoming {
    let unreadable = || Incoming::Unreadable {
        raw: line.to_string(),
    };
    let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line) else {
        return unreadable();
    };
    // An explicitly null id is not an id. JSON-RPC uses it to mean "no reply
    // expected", and replying to it would address a request that does not
    // exist.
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
            // Zero is not a code this protocol uses. It stands in when the
            // server sent none, so the failure is still reported.
            code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                // Without a `message`, the whole error object is reported, so a
                // reader sees whatever the server sent.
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
        // before any request. A reader that treats the next line as its reply
        // misreads the first exchange.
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
        // The type `RequestId` is `string | number`. Narrowing it to a string loses
        // numeric replies, and narrowing it to a number loses string ones.
        let line = r#"{"id":"req-a","result":{}}"#;
        match classify(line) {
            Incoming::Reply { id, .. } => assert_eq!(id, json!("req-a")),
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    #[test]
    fn a_server_request_is_told_apart_from_a_notification_by_having_an_id() {
        // An approval request classified as a notification is never answered,
        // and the harness waits on it indefinitely.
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
        // Measured: a malformed line gets no reply at all. Without a deadline
        // the resident waits indefinitely with no trace record giving the
        // reason.
        let mut rpc = Rpc::new(std::io::sink());
        let id = rpc.request("thread/start", json!({})).expect("sent");
        let expired = rpc.expired(Instant::now() + Duration::from_secs(120));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, id);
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
        // This protocol never sends a bare value or an object with none of
        // the four classifying keys. Treating either as a reply would resolve
        // a request with an empty result.
        for line in [r#"42"#, r#"["a"]"#, r#"{}"#, r#"{"emittedAtMs":1}"#, ""] {
            assert!(
                matches!(classify(line), Incoming::Unreadable { .. }),
                "{line:?} was read as a message"
            );
        }
    }

    #[test]
    fn an_unreadable_line_is_carried_whole() {
        // The line is the only evidence that the protocol changed, and a
        // marker without its text gives nothing to diagnose from.
        match classify("<html>502 Bad Gateway</html>") {
            Incoming::Unreadable { raw } => assert_eq!(raw, "<html>502 Bad Gateway</html>"),
            other => panic!("expected an unreadable line, got {other:?}"),
        }
    }

    #[test]
    fn a_null_id_beside_a_method_is_news_and_not_something_to_answer() {
        // Replying to it would address a request that does not exist, and this
        // server was measured to send no reply to a bad line, so the mistake
        // would surface as a timeout rather than an error.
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
        // This client does not control the error's shape, and a failure
        // reported as an empty string gives the operator nothing to act on.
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
        // The server omits `jsonrpc`, and its own documentation says to omit it.
        assert!(written[0].get("jsonrpc").is_none(), "{written:?}");
    }

    #[test]
    fn every_request_gets_an_id_of_its_own() {
        // With a shared id, one reply resolves the wrong request and the other
        // request times out with no visible cause.
        let mut rpc = Rpc::new(std::io::sink());
        let first = rpc.request("thread/start", json!({})).expect("sent");
        let second = rpc.request("turn/start", json!({})).expect("sent");
        assert_ne!(first, second);
        assert_eq!(rpc.outstanding(), 2);
    }

    #[test]
    fn a_notification_this_side_sends_carries_no_id_and_waits_for_nothing() {
        // With an id the server would answer it, and no outstanding entry
        // would exist for that answer to resolve.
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
        // The type `undefined` on this protocol is an absent key, not a null one, and
        // the server refuses a null where it expects a struct.
        let mut buf = Vec::new();
        let mut rpc = Rpc::new(&mut buf);
        rpc.request("account/logout", Value::Null).expect("sent");
        let written = lines_written(&buf);
        assert!(written[0].get("params").is_none(), "{written:?}");
    }

    #[test]
    fn an_answer_to_the_server_carries_the_id_exactly_as_it_arrived() {
        // The server chose the id's JSON type. Answering a string id with a
        // number leaves the server's request unanswered.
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
        // Guards against every answered request also expiring a minute later,
        // which fills the trace with timeouts for work that completed.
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
        // The type `RequestId` is `string | number`. Without this, a build that echoed
        // ids as strings would lose every reply with no error reported.
        let mut rpc = Rpc::new(std::io::sink());
        let id = rpc.request("thread/start", json!({})).expect("sent");
        assert!(rpc.resolve(&json!(id.to_string())).is_some());
    }

    #[test]
    fn a_request_still_inside_its_deadline_is_left_alone() {
        // A sweep that removed every request would abandon requests the
        // server has not answered yet.
        let mut rpc = Rpc::new(std::io::sink());
        rpc.request("thread/start", json!({})).expect("sent");
        assert!(rpc.expired(Instant::now()).is_empty());
        assert_eq!(rpc.outstanding(), 1);
    }

    #[test]
    fn a_request_reports_its_timeout_once() {
        // The sweep removes each expired request, because the caller writes a
        // trace record for each and a request reported twice reads as two
        // failures.
        let mut rpc = Rpc::new(std::io::sink());
        rpc.request("thread/start", json!({})).expect("sent");
        let late = Instant::now() + Duration::from_secs(120);
        assert_eq!(rpc.expired(late).len(), 1);
        assert!(rpc.expired(late).is_empty());
        assert_eq!(rpc.outstanding(), 0);
    }

    #[test]
    fn a_call_may_name_a_deadline_of_its_own() {
        // Calls are answered on different timescales. A slow call sets its own
        // deadline instead of changing the default every other call uses.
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
        // Each expired request becomes a trace record, and a transcript that
        // reports the second failure before the first is hard to follow.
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
        // Nothing was sent, so no reply will come. Held as outstanding, it
        // would appear a minute later as a timeout, a second report of a
        // failure the caller already received.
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
