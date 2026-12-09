//! Steering, the operator's message queue, and compaction.
//!
//! The replay matrix runs the app-server's recorded output for each
//! compaction ordering through the real `Session`. Each fixture in
//! `tests/fixtures/compaction/codex-0.163.0/` holds, in recorded order, the
//! requests a probe sent that carry text or ask for a compaction, their
//! replies, and the turn, item and error notifications, three fresh sessions
//! per scenario. The probe's own requests stand for the operator's actions:
//! each is replayed as the same action on the shim, and each recorded reply
//! answers the shim request it was sent for.

use super::*;
use std::collections::{HashMap, VecDeque};

fn compaction_fixture(name: &str) -> Vec<(bool, Value)> {
    let path = format!(
        "{}/tests/fixtures/compaction/codex-0.163.0/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .map(|l| {
            let row: Value = serde_json::from_str(l).unwrap();
            (row["direction"] == "send", row["message"].clone())
        })
        .collect()
}

/// Every text-carrying request the shim has sent, as `(id, method, text)`.
fn text_requests(s: &TestSession) -> Vec<(u64, String, String)> {
    let bytes = s.written.0.lock().expect("recorder").clone();
    String::from_utf8(bytes)
        .expect("utf-8")
        .lines()
        .filter_map(|line| {
            let m: Value = serde_json::from_str(line).ok()?;
            let method = m["method"].as_str()?;
            matches!(method, "turn/start" | "turn/steer").then(|| {
                (
                    m["id"].as_u64().expect("a request id"),
                    method.to_string(),
                    m["params"]["input"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            })
        })
        .collect()
}

struct Replayed {
    s: TestSession,
    /// The texts the probe sent, in order.
    texts: Vec<String>,
    /// How many text requests the shim had sent before the fixture's last
    /// line, the scenario turn's completion.
    sent_before_end: usize,
}

fn replay(name: &str) -> Replayed {
    let lines = compaction_fixture(name);
    let thread = lines
        .iter()
        .find(|(sent, _)| *sent)
        .and_then(|(_, m)| m["params"]["threadId"].as_str())
        .expect("the fixture names its thread")
        .to_string();
    let s = a_session_with_no_running_turn(&thread);
    // The probe's request id, mapped to the shim request that stands for it.
    // A text the shim queued is mapped when the shim sends it.
    let mut ours: HashMap<u64, u64> = HashMap::new();
    let mut unsent: VecDeque<u64> = VecDeque::new();
    let mut seen = 0;
    let mut texts = Vec::new();
    let last = lines.len() - 1;
    let mut sent_before_end = 0;
    for (at, (sent, m)) in lines.into_iter().enumerate() {
        if at == last {
            sent_before_end = text_requests(&s).len();
        }
        let theirs = m["id"].as_u64();
        if sent {
            match m["method"].as_str() {
                Some("thread/compact/start") => {
                    assert!(s.compact("nonce-1").is_none(), "{name}: compact refused");
                    let id = s.with(|inner| inner.last_id.expect("sent"));
                    ours.insert(theirs.expect("an id"), id);
                }
                _ => {
                    let text = m["params"]["input"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    texts.push(text.clone());
                    unsent.push_back(theirs.expect("an id"));
                    s.steer_or_start(&text).expect("accepted");
                }
            }
        } else if let Some(theirs) = theirs {
            if let Some(id) = ours.get(&theirs) {
                let mut reply = m.clone();
                reply["id"] = json!(id);
                s.on_line(&reply.to_string());
            }
        } else {
            s.on_line(&m.to_string());
        }
        let requests = text_requests(&s);
        for (id, _, _) in &requests[seen..] {
            if let Some(theirs) = unsent.pop_front() {
                ours.insert(theirs, *id);
            }
        }
        seen = requests.len();
    }
    Replayed {
        s,
        texts,
        sent_before_end,
    }
}

fn runs(scenario: &str) -> Vec<String> {
    (1..=3).map(|n| format!("{scenario}-{n}")).collect()
}

fn compact_outcome(sent: &[ShimToCp]) -> Option<(bool, Option<String>)> {
    sent.iter().find_map(|m| match m {
        ShimToCp::CompactOutcome {
            nonce, ok, detail, ..
        } if nonce == "nonce-1" => Some((*ok, detail.clone())),
        _ => None,
    })
}

fn completed_turns(sent: &[ShimToCp]) -> Vec<String> {
    sent.iter()
        .filter_map(|m| match m {
            ShimToCp::TurnCompleted { turn_id, .. } => Some(turn_id.clone()),
            _ => None,
        })
        .collect()
}

fn queued(s: &TestSession) -> usize {
    s.with(|inner| inner.outgoing.len())
}

/// The compaction's turn: the first to start after the compact request.
fn compaction_turn(name: &str) -> String {
    let lines = compaction_fixture(name);
    let at = lines
        .iter()
        .position(|(sent, m)| *sent && m["method"] == "thread/compact/start")
        .expect("a compact request");
    lines[at..]
        .iter()
        .find(|(_, m)| m["method"] == "turn/started")
        .and_then(|(_, m)| m["params"]["turn"]["id"].as_str())
        .expect("a compaction turn")
        .to_string()
}

#[test]
fn a_recorded_compaction_answers_the_request_and_is_not_an_ordinary_turn() {
    for name in runs("normal").into_iter().chain(runs("empty")) {
        let r = replay(&name);
        let sent = r.s.drain_messages();
        assert_eq!(
            compact_outcome(&sent),
            Some((true, None)),
            "{name}: {sent:?}"
        );
        assert!(
            !completed_turns(&sent).contains(&compaction_turn(&name)),
            "{name}: {sent:?}"
        );
        assert!(r.s.compact("nonce-2").is_none(), "{name}: still pending");
    }
}

#[test]
fn text_a_recorded_compaction_refused_is_sent_again_once_it_ends() {
    // Codex refuses operator text while a manual compaction runs, in each
    // recorded ordering: a steer after its `turn/started`, a `turn/start`
    // after it, and a `turn/start` before it. Nothing of the refused text
    // is kept, so the shim sends it again once that turn has completed.
    for name in runs("steer")
        .into_iter()
        .chain(runs("start"))
        .chain(runs("early-start"))
    {
        let r = replay(&name);
        let canary = r.texts.last().expect("a refused text").clone();
        let sent = r.s.drain_messages();
        assert_eq!(
            compact_outcome(&sent),
            Some((true, None)),
            "{name}: {sent:?}"
        );
        let attempts: Vec<_> = text_requests(&r.s)
            .into_iter()
            .filter(|(_, _, text)| *text == canary)
            .collect();
        assert_eq!(attempts.len(), 2, "{name}: {attempts:?}");
        assert_eq!(attempts[1].1, "turn/start", "{name}: {attempts:?}");
        assert_eq!(
            text_requests(&r.s).len(),
            r.sent_before_end + 1,
            "{name}: the retry went out before the compaction ended"
        );
        assert_eq!(
            text_requests(&r.s).last().map(|(_, _, t)| t.clone()),
            Some(canary),
            "{name}: the retry is the last thing sent"
        );
        assert_eq!(queued(&r.s), 1, "{name}: the retry is outstanding");
        r.s.on_reply_to_last(turn_start_reply("t-next"));
        assert_eq!(queued(&r.s), 0, "{name}");
        let traces = r.s.drain_traces();
        assert!(
            !traces
                .iter()
                .any(|t| t["subtype"] == "message_undeliverable"),
            "{name}: {traces:?}"
        );
    }
}

#[test]
fn a_recorded_start_into_a_running_turn_joins_it_without_a_second_start() {
    // Measured: a `turn/start` during an ordinary turn joins that turn and
    // no second `turn/started` follows. The reply names the turn, so the
    // second text is steered into it and nothing waits for a notification.
    for name in runs("ordinary-start") {
        let r = replay(&name);
        let requests = text_requests(&r.s);
        assert_eq!(requests.len(), r.texts.len(), "{name}: {requests:?}");
        for (text, (_, _, sent)) in r.texts.iter().zip(&requests) {
            assert_eq!(text, sent, "{name}");
        }
        assert_eq!(queued(&r.s), 0, "{name}");
        let sent = r.s.drain_messages();
        assert_eq!(completed_turns(&sent).len(), 1, "{name}: {sent:?}");
    }
}

#[test]
fn a_turn_that_compacted_by_itself_is_reported_as_an_ordinary_turn() {
    // Codex compacts inside an ordinary turn when the context fills. The
    // `contextCompaction` item there says nothing about the turn's owner,
    // and the operator's work in that turn must bound the next pick-up.
    for name in runs("auto") {
        let lines = compaction_fixture(&name);
        let turn = lines
            .iter()
            .find(|(_, m)| m["params"]["item"]["type"] == "contextCompaction")
            .and_then(|(_, m)| m["params"]["turnId"].as_str())
            .expect("a compaction item")
            .to_string();
        let r = replay(&name);
        let sent = r.s.drain_messages();
        assert!(completed_turns(&sent).contains(&turn), "{name}: {sent:?}");
        assert_eq!(compact_outcome(&sent), None, "{name}: {sent:?}");
    }
}

/// What the 0.163.0 app-server answers to `turn/start`: the turn that took
/// the text.
fn turn_start_reply(turn: &str) -> Value {
    json!({ "turn": { "id": turn, "status": "inProgress", "items": [] } })
}

fn steer_refused_by_compaction(s: &TestSession) {
    s.on_reply_error_with(
        -32600,
        "cannot steer a compact turn",
        json!({ "message": "cannot steer a compact turn",
                "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "compact" } } }),
    );
}

fn start_refused_by_compaction(s: &TestSession) {
    s.on_reply_error(
        -32603,
        "failed to submit turn input: ActiveTurnNotSteerable { turn_kind: Compact }",
    );
}

fn started(s: &TestSession, turn: &str) {
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": turn}}),
    );
}

fn completed(s: &TestSession, turn: &str) {
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": turn, "status": "completed"}}),
    );
}

fn sent_texts(s: &TestSession) -> Vec<(String, String)> {
    text_requests(s)
        .into_iter()
        .map(|(_, method, text)| (method, text))
        .collect()
}

fn req(method: &str, text: &str) -> (String, String) {
    (method.to_string(), text.to_string())
}

#[test]
fn a_refused_retry_keeps_its_place_ahead_of_later_text() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_reply_to_last(json!({}));
    started(&s, "c1");
    s.steer_or_start("a").expect("accepted");
    steer_refused_by_compaction(&s);
    s.steer_or_start("b").expect("accepted");
    completed(&s, "c1");
    // A compaction nobody here asked for refuses the retry too.
    start_refused_by_compaction(&s);
    assert_eq!(
        sent_texts(&s),
        [req("turn/steer", "a"), req("turn/start", "a")],
        "the later text overtook the refused one"
    );
    completed(&s, "c2");
    s.on_reply_to_last(turn_start_reply("t3"));
    assert_eq!(
        sent_texts(&s),
        [
            req("turn/steer", "a"),
            req("turn/start", "a"),
            req("turn/start", "a"),
            req("turn/steer", "b"),
        ]
    );
    assert_eq!(s.last_request().1["expectedTurnId"], "t3");
}

#[test]
fn a_refusal_read_after_the_compaction_ended_is_sent_again_at_once() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.steer_or_start("a").expect("accepted");
    started(&s, "c1");
    completed(&s, "c1");
    start_refused_by_compaction(&s);
    assert_eq!(
        sent_texts(&s),
        [req("turn/start", "a"), req("turn/start", "a")]
    );
}

fn age_queued_text(s: &TestSession, by: Duration) {
    s.with(|inner| {
        for m in inner.outgoing.iter_mut() {
            m.deadline = m.deadline.checked_sub(by).expect("a representable instant");
        }
    });
}

fn undeliverable(traces: &[Value]) -> Vec<String> {
    traces
        .iter()
        .filter(|t| t["subtype"] == "message_undeliverable")
        .map(|t| t["detail"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[test]
fn text_refused_past_its_deadline_is_reported_with_its_words_not_sent_again() {
    // Repeated compactions keep refusing it. The completion that would send
    // it again finds it past its deadline and reports it instead.
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.steer_or_start("remember the canary").expect("accepted");
    steer_refused_by_compaction(&s);
    s.drain_traces();
    age_queued_text(&s, UNSENT_TEXT_DEADLINE + Duration::from_secs(1));
    completed(&s, "c1");
    assert_eq!(undeliverable(&s.drain_traces()), ["remember the canary"]);
    assert_eq!(queued(&s), 0);
    assert_eq!(sent_texts(&s), [req("turn/steer", "remember the canary")]);
}

#[test]
fn text_expires_on_schedule_while_the_harness_keeps_writing() {
    // The schedule sweeps on its own cadence, so output that never pauses
    // cannot keep a refused message waiting past its deadline.
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.steer_or_start("remember the canary").expect("accepted");
    steer_refused_by_compaction(&s);
    s.drain_traces();
    let start = Instant::now();
    let mut next = start + SWEEP_INTERVAL;
    let mut reported = Vec::new();
    let mut second = 0;
    while reported.is_empty() {
        second += 1;
        assert!(
            second < 2 * UNSENT_TEXT_DEADLINE.as_secs(),
            "never reported while lines kept arriving"
        );
        let now = start + Duration::from_secs(second);
        let wait = sweep_when_due(&s, &mut next, now);
        assert!(wait <= SWEEP_INTERVAL, "{wait:?}");
        // A line arrives every second, well inside the sweep interval.
        s.on_notification(
            "item/completed",
            json!({"threadId":"t-1", "turnId":"c1", "item": {"type":"reasoning","id":"r"}}),
        );
        reported = undeliverable(&s.drain_traces());
    }
    assert_eq!(reported, ["remember the canary"]);
    assert!(
        second <= UNSENT_TEXT_DEADLINE.as_secs() + 1 + SWEEP_INTERVAL.as_secs(),
        "reported {second}s in"
    );
}

#[test]
fn the_stream_reports_unsent_text_before_it_ends_at_end_of_output() {
    use std::process::{Command, Stdio};
    // A harness that exits at once: its stdout closes with "a" unanswered
    // and "b" never sent.
    let mut child = Command::new("true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let session = Arc::new(Session::new(Box::new(std::io::sink()), "closing"));
    session.with(|inner| inner.thread = Some("t-1".to_string()));
    session.steer_or_start("a").expect("accepted");
    session.steer_or_start("b").expect("accepted");
    let mut source = Source {
        session: Arc::clone(&session),
        lines: child_group::stdout_lines(child.stdout.take().unwrap(), child.id(), |_| None),
        child,
        line_failed: false,
        next_sweep: Instant::now() + SWEEP_INTERVAL,
        closed: false,
    };
    let records: Vec<Value> = std::iter::from_fn(|| source.next_message())
        .filter_map(|m| match m {
            ShimToCp::Trace { record, .. } => Some(record),
            _ => None,
        })
        .collect();
    assert_eq!(undeliverable(&records), ["b"], "{records:?}");
    source.wait();
}

#[test]
fn the_stream_sweeps_on_schedule_while_the_harness_never_pauses() {
    use std::process::{Command, Stdio};
    // `yes` writes a notification line without pause, so a sweep that waits
    // for a quiet stdout would never run.
    let mut child = Command::new("yes")
        .arg(r#"{"method":"test/chatter","params":{}}"#)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let session = Arc::new(Session::new(Box::new(std::io::sink()), "chatty"));
    session.with(|inner| inner.thread = Some("t-1".to_string()));
    session.with(|inner| {
        inner.outgoing.push_back(Outgoing {
            text: "remember the canary".into(),
            deadline: Instant::now(),
            attempt: None,
            after_completions: Some(u64::MAX),
        })
    });
    let mut source = Source {
        session: Arc::clone(&session),
        lines: child_group::stdout_lines(child.stdout.take().unwrap(), child.id(), |_| None),
        child,
        line_failed: false,
        // Already due.
        next_sweep: Instant::now(),
        closed: false,
    };
    let reported = (0..1000)
        .map_while(|_| source.next_message())
        .find_map(|m| match m {
            ShimToCp::Trace { record, .. } if record["subtype"] == "message_undeliverable" => {
                Some(record)
            }
            _ => None,
        });
    assert_eq!(
        reported.map(|r| r["detail"].clone()),
        Some(json!("remember the canary")),
        "a thousand lines went by without a sweep"
    );
}

#[test]
fn text_never_sent_is_reported_when_the_harness_closes_its_output() {
    // "a" was sent and is unanswered, so whether it arrived is unknown and it
    // is not reported. "b" was never sent and is.
    let s = a_session_with_no_running_turn("t-1");
    s.steer_or_start("a").expect("accepted");
    s.steer_or_start("b").expect("accepted");
    s.drain_traces();
    s.output_closed();
    assert_eq!(undeliverable(&s.drain_traces()), ["b"]);
    assert_eq!(sent_texts(&s), [req("turn/start", "a")]);
}

#[test]
fn the_message_shaped_refusal_counts_only_with_its_measured_code() {
    let s = a_session_with_no_running_turn("t-1");
    s.steer_or_start("a").expect("accepted");
    s.on_reply_error(
        -32600,
        "failed to submit turn input: ActiveTurnNotSteerable { turn_kind: Compact }",
    );
    let traces = s.drain_traces();
    assert!(
        traces
            .iter()
            .any(|t| t["subtype"] == "harness_request_failed"),
        "read as a compaction refusal: {traces:?}"
    );
    assert_eq!(queued(&s), 0);
}

#[test]
fn a_start_reply_installs_its_turn_under_the_lock_that_resolves_it() {
    // A compact admitted between the start's reply and its turn being
    // recorded would take that ordinary turn as its compaction. The reply's
    // handling leaves no moment where neither is visible.
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::ResidentMessage {
        message_id: "m-1".into(),
        request_id: "r-1".into(),
        text: "from a coordinator".into(),
    })
    .expect("sent");
    let id = s.with(|inner| inner.last_id.expect("sent"));
    let seen = s.with(|inner| {
        inner
            .resolve_reply(&json!(id), &turn_start_reply("t1"))
            .expect("the start was pending");
        (
            inner.rpc.has_pending("turn/start"),
            inner.active_turn.clone(),
        )
    });
    assert_eq!(seen, (false, Some("t1".to_string())));
}

#[test]
fn text_whose_request_timed_out_is_not_sent_again() {
    // No answer means it may or may not have reached the model, so sending
    // it again could duplicate it.
    let s = a_session_with_no_running_turn("t-1");
    s.steer_or_start("a").expect("accepted");
    s.sweep(Instant::now() + TURN_DEADLINE + Duration::from_secs(1));
    s.steer_or_start("b").expect("accepted");
    assert_eq!(
        sent_texts(&s),
        [req("turn/start", "a"), req("turn/start", "b")]
    );
    let traces = s.drain_traces();
    assert!(
        traces
            .iter()
            .any(|t| t["subtype"] == "harness_request_timed_out"),
        "{traces:?}"
    );
    // Its outcome is unknown, so it is not reported as undelivered either.
    assert!(
        !traces
            .iter()
            .any(|t| t["subtype"] == "message_undeliverable"),
        "{traces:?}"
    );
}

#[test]
fn operator_text_waits_for_the_answer_to_the_text_before_it() {
    let s = a_session_with_no_running_turn("t-1");
    s.steer_or_start("a").expect("accepted");
    s.steer_or_start("b").expect("accepted");
    assert_eq!(sent_texts(&s), [req("turn/start", "a")]);
    s.on_reply_to_last(turn_start_reply("t1"));
    assert_eq!(
        sent_texts(&s),
        [req("turn/start", "a"), req("turn/steer", "b")]
    );
    assert_eq!(s.last_request().1["expectedTurnId"], "t1");
}

#[test]
fn a_coordinator_message_a_compaction_refuses_gets_codex_detail_back() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.deliver(&CpToShim::ResidentMessage {
        message_id: "m-1".into(),
        request_id: "r-1".into(),
        text: "from a coordinator".into(),
    })
    .expect("sent at once");
    steer_refused_by_compaction(&s);
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(m,
            ShimToCp::ResidentMessageOutcome {
                message_id,
                outcome: tunel_cp::adapter::ResidentMessageOutcome::Refused { detail },
                ..
            } if message_id == "m-1" && detail == "cannot steer a compact turn")),
        "{sent:?}"
    );
    completed(&s, "c1");
    assert_eq!(sent_texts(&s), [req("turn/steer", "from a coordinator")]);
    assert_eq!(queued(&s), 0);
}

#[test]
fn a_compaction_that_fails_before_its_item_still_answers_the_request() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.drain_messages();
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "failed",
            "error": {"message": "usage limit reached, try again at 14:00"}}}),
    );
    let sent = s.drain_messages();
    assert_eq!(
        compact_outcome(&sent),
        Some((
            false,
            Some("usage limit reached, try again at 14:00".into())
        )),
        "{sent:?}"
    );
    assert!(completed_turns(&sent).is_empty(), "{sent:?}");
    started(&s, "t2");
    s.steer_or_start("next").expect("accepted");
    assert_eq!(sent_texts(&s), [req("turn/steer", "next")]);
}

#[test]
fn a_compaction_whose_request_times_out_is_answered_and_holds_nothing() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.sweep(Instant::now() + TURN_DEADLINE + Duration::from_secs(1));
    let sent = s.drain_messages();
    assert_eq!(compact_outcome(&sent), Some((false, None)), "{sent:?}");
    s.steer_or_start("hello").expect("accepted");
    assert_eq!(sent_texts(&s), [req("turn/start", "hello")]);
}

#[test]
fn a_compaction_accepted_with_no_turn_is_given_up_and_holds_nothing() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_reply_to_last(json!({}));
    s.steer_or_start("hello").expect("accepted");
    assert_eq!(sent_texts(&s), [req("turn/start", "hello")]);
    s.on_reply_to_last(turn_start_reply("t1"));
    completed(&s, "t1");
    s.drain_messages();
    s.sweep(Instant::now() + TURN_DEADLINE + Duration::from_secs(1));
    let sent = s.drain_messages();
    assert_eq!(compact_outcome(&sent), Some((false, None)), "{sent:?}");
    assert!(
        s.compact("nonce-2").is_none(),
        "the old operation still pending"
    );
}

#[test]
fn an_old_compact_timeout_never_ends_a_newer_compaction() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    let first = s.with(|inner| inner.last_id.expect("sent"));
    s.sweep(Instant::now() + TURN_DEADLINE + Duration::from_secs(1));
    assert!(s.compact("nonce-2").is_none());
    s.on_incoming(Incoming::Failure {
        id: json!(first),
        code: -32600,
        message: "late".into(),
        data: Value::Null,
    });
    assert!(
        matches!(
            s.compact("nonce-3"),
            Some(ShimToCp::CompactOutcome { busy: true, .. })
        ),
        "the newer compaction was ended by the old request's answer"
    );
}

#[test]
fn a_completion_naming_another_turn_does_not_end_the_compaction() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.drain_messages();
    completed(&s, "other");
    let sent = s.drain_messages();
    assert_eq!(compact_outcome(&sent), None, "{sent:?}");
    assert_eq!(completed_turns(&sent), ["other"]);
    completed(&s, "c1");
    assert_eq!(compact_outcome(&s.drain_messages()), Some((true, None)));
}

#[test]
fn a_compact_is_busy_while_operator_text_or_a_start_is_unanswered() {
    let s = a_session_with_no_running_turn("t-1");
    s.steer_or_start("a").expect("accepted");
    let before = s.requests_sent().len();
    assert!(matches!(
        s.compact("nonce-1"),
        Some(ShimToCp::CompactOutcome { busy: true, .. })
    ));
    assert_eq!(s.requests_sent().len(), before);
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::ResidentMessage {
        message_id: "m-1".into(),
        request_id: "r-1".into(),
        text: "from a coordinator".into(),
    })
    .expect("sent");
    assert!(matches!(
        s.compact("nonce-1"),
        Some(ShimToCp::CompactOutcome { busy: true, .. })
    ));
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    assert!(matches!(
        s.compact("nonce-2"),
        Some(ShimToCp::CompactOutcome { busy: true, .. })
    ));
}

#[test]
fn a_compaction_turn_is_not_reported_as_a_completed_turn() {
    // The message `TurnCompleted` sets `last_seen_turn_id`, the turn a pick-up does not
    // re-import past. Whether a compaction turn appears in resumed history
    // has not been measured. Not reporting it means a wrong guess shows a
    // duplicate after a pick-up, where reporting it could make a pick-up
    // skip a whole conversation.
    let s = test_session_after_compact_requested();
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    s.on_notification("item/completed", compaction_item_json("c1"));
    s.drain_messages();
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    let sent = s.drain_messages();
    assert!(
        !sent
            .iter()
            .any(|m| matches!(m, ShimToCp::TurnCompleted { .. })),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: true, busy: false, .. }
                if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn an_operator_turn_is_still_reported_as_a_completed_turn() {
    let s = test_session_with_active_turn("turn-1");
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "turn-1"}}),
    );
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(m,
            ShimToCp::TurnCompleted { turn_id, .. } if turn_id == "turn-1")),
        "{sent:?}"
    );
}

#[test]
fn a_compact_while_a_turn_is_running_answers_busy_without_asking_the_server() {
    let s = test_session_with_active_turn("turn-1");
    let before = s.requests_sent().len();
    let out = s.compact("nonce-1");
    assert!(
        matches!(
            out,
            Some(ShimToCp::CompactOutcome {
                busy: true,
                ok: false,
                ..
            })
        ),
        "{out:?}"
    );
    assert_eq!(
        s.requests_sent().len(),
        before,
        "a busy compact asked the server something"
    );
}

#[test]
fn a_compact_with_no_turn_running_sends_the_request_and_answers_nothing_yet() {
    let s = a_session_with_no_running_turn("t-1");
    let out = s.compact("nonce-1");
    assert!(out.is_none(), "{out:?}");
    let sent = s.last_request();
    assert_eq!(sent.0, "thread/compact/start");
    assert_eq!(sent.1["threadId"], "t-1");
}

#[test]
fn a_compact_with_no_thread_yet_is_answered_immediately() {
    let s = a_session();
    let out = s.compact("nonce-1");
    assert!(
        matches!(
            out,
            Some(ShimToCp::CompactOutcome {
                busy: false,
                ok: false,
                ..
            })
        ),
        "{out:?}"
    );
}

#[test]
fn a_refused_compact_request_is_answered_rather_than_left_hanging() {
    // This is an error reply to `thread/compact/start` itself, so no
    // compaction turn exists to report a failure. Without an outcome here the
    // nonce stays unanswered until the phone's deadline, which the phone
    // shows as an unresponsive resident rather than a refusal.
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_reply_error(-32600, "no such thread");
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: false, busy: false, .. }
                if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn an_error_during_a_compaction_is_the_detail_of_the_outcome_its_completion_reports() {
    // An `error` notification is a diagnostic. The compaction's turn
    // completing is the outcome, and the error explains a failed one.
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.drain_messages();
    s.on_notification(
        "error",
        json!({"threadId":"t-1", "message": "not enough messages to compact"}),
    );
    let sent = s.drain_messages();
    assert_eq!(compact_outcome(&sent), None, "an error ended it: {sent:?}");
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "failed"}}),
    );
    let sent = s.drain_messages();
    assert_eq!(
        compact_outcome(&sent),
        Some((false, Some("not enough messages to compact".into()))),
        "{sent:?}"
    );
}

#[test]
fn an_error_naming_another_turn_does_not_touch_the_compaction() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    started(&s, "c1");
    s.on_notification(
        "error",
        json!({"threadId":"t-1", "turnId": "other", "willRetry": false,
               "error": {"message": "some other turn failed"}}),
    );
    assert_eq!(
        compact_outcome(&s.drain_messages()),
        None,
        "the error ended it"
    );
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "failed"}}),
    );
    assert_eq!(
        compact_outcome(&s.drain_messages()),
        Some((false, None)),
        "the other turn's error explained this compaction"
    );
}

#[test]
fn an_error_before_the_compaction_turn_starts_does_not_end_it() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_reply_to_last(json!({}));
    s.on_notification(
        "error",
        json!({"threadId":"t-1", "message": "stream disconnected"}),
    );
    assert_eq!(compact_outcome(&s.drain_messages()), None);
    started(&s, "c1");
    completed(&s, "c1");
    let sent = s.drain_messages();
    assert_eq!(compact_outcome(&sent), Some((true, None)), "{sent:?}");
    assert!(completed_turns(&sent).is_empty(), "{sent:?}");
}

/// A compaction's `error` in the shape the 0.163.0 app-server's generated
/// schema gives `ErrorNotification`: the text under `error.message`, and
/// `turnId` and `willRetry` required.
fn compaction_error_0_163(will_retry: bool) -> Value {
    json!({
        "threadId": "t-1",
        "turnId": "c1",
        "willRetry": will_retry,
        "error": {
            "message": "not enough messages to compact",
            "codexErrorInfo": null,
            "additionalDetails": null,
        },
    })
}

fn a_compaction_in_flight() -> TestSession {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    s.on_notification("item/started", compaction_item_json("c1"));
    s.drain_messages();
    s
}

#[test]
fn a_compaction_error_in_the_0_163_shape_explains_the_failed_completion() {
    let s = a_compaction_in_flight();
    s.on_notification("error", compaction_error_0_163(false));
    assert_eq!(compact_outcome(&s.drain_messages()), None);
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "failed"}}),
    );
    assert_eq!(
        compact_outcome(&s.drain_messages()),
        Some((false, Some("not enough messages to compact".into())))
    );
}

#[test]
fn a_compaction_error_the_harness_will_retry_is_not_the_outcome() {
    // With `willRetry` true the compaction has not failed. The request
    // stays outstanding until the turn's `turn/completed` answers it.
    let s = a_compaction_in_flight();
    s.on_notification("error", compaction_error_0_163(true));
    let sent = s.drain_messages();
    assert!(
        sent.iter()
            .all(|m| !matches!(m, ShimToCp::CompactOutcome { .. })),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|m| matches!(m, ShimToCp::Trace { .. })),
        "the retried error is still in the trace: {sent:?}"
    );
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "completed"}}),
    );
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: true, .. } if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn a_compaction_turn_that_ends_failed_or_interrupted_after_a_retry_is_a_failure() {
    // After the retries are exhausted the turn ends unsuccessfully, and the
    // outcome's detail is the turn's own error message.
    for status in ["failed", "interrupted"] {
        let s = a_compaction_in_flight();
        s.on_notification("error", compaction_error_0_163(true));
        s.drain_messages();
        s.on_notification(
            "turn/completed",
            json!({"threadId":"t-1", "turn": {
                "id": "c1", "status": status,
                "error": {"message": "stream disconnected before completion"},
            }}),
        );
        let sent = s.drain_messages();
        assert!(
            sent.iter().any(|m| matches!(
                m,
                ShimToCp::CompactOutcome { nonce, ok: false, busy: false, detail: Some(d), .. }
                    if nonce == "nonce-1" && d == "stream disconnected before completion"
            )),
            "{status}: {sent:?}"
        );
    }
}

#[test]
fn an_error_notification_with_no_compaction_outstanding_is_traced_as_before() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "error",
        json!({"threadId":"t-1","message": "the model provider refused"}),
    );
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["method"], "error");
    assert!(s
        .drain_messages()
        .iter()
        .all(|m| !matches!(m, ShimToCp::CompactOutcome { .. })));
}
