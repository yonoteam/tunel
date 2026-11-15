use super::*;
use std::collections::BTreeMap;

#[test]
fn a_claude_that_cannot_be_run_names_its_binary_the_way_every_harness_does() {
    // Both harnesses write `harness_bin`, and nothing renders the field —
    // so the only thing standing between the record and a silent drift
    // back to two words for one thing is this assertion. The record is
    // the evidence an operator reads when a resident never spoke; a trace
    // that describes the same field two ways describes it wrong once.
    let args = StartArgs {
        model_id: "tunel-abcd".into(),
        dir: std::path::PathBuf::from("/nonexistent"),
        harness_bin: "/nonexistent/claude".into(),
        mcp_enabled: false,
        claude_correlated_echo_acceptance_enabled: false,
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_revision: None,
    };
    let Err(failure) = start(&args) else {
        panic!("a harness that is not there cannot start");
    };
    let ShimToCp::Trace { record, .. } = &failure.records[0] else {
        panic!("the first record is the account of the failure");
    };
    assert_eq!(record["subtype"], "harness_failed");
    assert_eq!(record["harness_bin"], "/nonexistent/claude");
    assert!(
        record.get("claude_bin").is_none(),
        "the record went back to a second word for the binary: {record}"
    );
}

/// A child whose stdin can be read back afterwards. `cat` and nothing
/// else, so what is asserted is exactly the bytes the harness would have
/// been handed.
fn a_recording_child() -> Child {
    std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("cat")
}

/// Everything written to `sink`, once its stdin has been closed and the
/// recorder has finished. Closing first is what makes this deterministic:
/// a read that waited on a line would hang instead of failing if nothing
/// were ever written.
fn what_the_harness_saw(sink: Sink, mut child: Child) -> String {
    drop(sink);
    let mut seen = String::new();
    use std::io::Read as _;
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut seen)
        .expect("read back");
    let _ = child.wait();
    seen
}

/// A harness process that emits `lines` on stdout and reads nothing.
fn a_child_that_says(lines: &str) -> Child {
    std::process::Command::new("printf")
        .arg("%s\n")
        .arg(lines)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("printf")
}

/// The failure this guards: the link writing Claude's stream-json line to
/// whatever process it happens to be holding. Another harness would
/// receive a record it has no idea what to do with, and say nothing about
/// it.
#[test]
fn a_harness_owns_its_own_stdin_encoding() {
    let mut child = a_recording_child();
    let session = Sink::new(
        child.stdin.take().expect("piped stdin"),
        "tunel-abcd".into(),
        false,
    );
    session
        .deliver(&CpToShim::UserMessage {
            text: "hello".into(),
        })
        .expect("deliver");
    let written = what_the_harness_saw(session, child);
    let record: serde_json::Value = serde_json::from_str(written.trim()).expect("a JSON line");
    assert_eq!(record["type"], "user");
    assert_eq!(record["message"]["content"][0]["text"], "hello");
}

#[test]
fn an_unmeasured_exact_coordinator_echo_does_not_claim_harness_acceptance() {
    let mut recorder = a_recording_child();
    let sink = Arc::new(Sink::new(
        recorder.stdin.take().expect("piped stdin"),
        "resident-1".into(),
        false,
    ));
    let envelope = "[tunel-message:message-unmeasured]\nMessage from Planner: inspect this.";
    sink.deliver(&CpToShim::ResidentMessage {
        message_id: "message-unmeasured".into(),
        request_id: "message-unmeasured".into(),
        text: envelope.into(),
    })
    .expect("the fake harness stdin accepts the request");

    let mut talker = a_child_that_says("");
    let mut source = Source {
        model_id: "resident-1".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().expect("piped stdout"), talker.id()),
        child: talker,
        sink: Arc::clone(&sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    source.classify(
        &serde_json::json!({
            "type":"user",
            "message":{"content":[{"type":"text","text":envelope}]}
        })
        .to_string(),
    );

    assert!(
        source.queue.iter().all(|message| !matches!(
            message,
            ShimToCp::ResidentMessageOutcome {
                outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
                ..
            }
        )),
        "the unmeasured exact echo must not queue HarnessAccepted"
    );
    assert_eq!(
        sink.pending_resident_messages.lock().unwrap().len(),
        0,
        "with echo acceptance off nothing waits on an echo; the message \
         was settled as delivered when it was written"
    );
    source.wait();
    drop(source);
    let sink = Arc::try_unwrap(sink).unwrap_or_else(|_| panic!("source released its sink"));
    let written = what_the_harness_saw(sink, recorder);
    let written: serde_json::Value = serde_json::from_str(written.trim()).unwrap();
    assert_eq!(written["message"]["content"][0]["text"], envelope);
}

#[test]
fn a_resident_message_reports_delivered_once_written_when_no_echo_can_confirm_it() {
    let mut recorder = a_recording_child();
    let sink = Sink::new(
        recorder.stdin.take().expect("piped stdin"),
        "resident-1".into(),
        false,
    );
    let envelope = "[tunel-message:message-delivered-1]\nMessage from Planner: inspect this.";
    sink.deliver(&CpToShim::ResidentMessage {
        message_id: "message-delivered-1".into(),
        request_id: "message-delivered-1".into(),
        text: envelope.into(),
    })
    .expect("the fake harness stdin accepts the request");

    let outbound = proto::testing::wait("the input writer to report Delivered", || {
        let outbound = sink.take_outbound();
        Ok((!outbound.is_empty()).then_some(outbound))
    });
    assert!(
        matches!(
            outbound.as_slice(),
            [ShimToCp::ResidentMessageOutcome {
                model_id,
                message_id,
                request_id,
                outcome: tunel_cp::adapter::ResidentMessageOutcome::Delivered,
            }] if model_id == "resident-1"
                && message_id == "message-delivered-1"
                && request_id == "message-delivered-1"
        ),
        "the sender must hear Delivered after the pipe write: {outbound:?}"
    );
    let written = what_the_harness_saw(sink, recorder);
    let written: serde_json::Value = serde_json::from_str(written.trim()).unwrap();
    assert_eq!(
        written["message"]["content"][0]["text"], envelope,
        "Delivered is reported only for text that was written"
    );
}

#[test]
fn a_resident_message_reports_nothing_at_once_while_an_echo_can_confirm_it() {
    let mut recorder = a_recording_child();
    let sink = Sink::new(
        recorder.stdin.take().expect("piped stdin"),
        "resident-1".into(),
        true,
    );
    sink.deliver(&CpToShim::ResidentMessage {
        message_id: "message-echo-1".into(),
        request_id: "message-echo-1".into(),
        text: "[tunel-message:message-echo-1]\nMessage from Planner: inspect this.".into(),
    })
    .expect("the fake harness stdin accepts the request");
    assert!(
        sink.take_outbound().is_empty(),
        "with echo acceptance on, the echo is what settles the message"
    );
    assert_eq!(sink.pending_resident_messages.lock().unwrap().len(), 1);
    let _ = what_the_harness_saw(sink, recorder);
}

#[test]
fn explicit_echo_compatibility_gate_accepts_only_the_exact_coordinator_user_echo() {
    let mut recorder = a_recording_child();
    let sink = Arc::new(Sink::new(
        recorder.stdin.take().expect("piped stdin"),
        "resident-1".into(),
        true,
    ));
    let envelope = "[tunel-message:message-exact-1]\nMessage from Planner: inspect this.";
    sink.deliver(&CpToShim::ResidentMessage {
        message_id: "message-exact-1".into(),
        request_id: "message-exact-1".into(),
        text: envelope.into(),
    })
    .expect("the fake harness stdin accepts the request");
    for record in [
        serde_json::json!({
            "type":"assistant",
            "message":{"content":[{"type":"text","text":envelope}]}
        }),
        serde_json::json!({
            "type":"user",
            "message":{"content":[{"type":"text","text":"[tunel-message:message-exact-1]"}]}
        }),
        serde_json::json!({
            "type":"user",
            "message":{"content":[{"type":"text","text":"[tunel-message:message-exact-1]\nUnrelated user text"}]}
        }),
    ] {
        assert!(
            sink.resident_message_outcome(&record).is_none(),
            "a non-exact or non-user record is not acceptance: {record}"
        );
    }
    assert_eq!(
        sink.pending_resident_messages.lock().unwrap().len(),
        1,
        "non-matches leave the exact envelope pending"
    );

    let mut talker = a_child_that_says("");
    let mut source = Source {
        model_id: "resident-1".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().expect("piped stdout"), talker.id()),
        child: talker,
        sink: Arc::clone(&sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    source.classify(
        &serde_json::json!({
            "type":"user",
            "message":{"content":[{"type":"text","text":envelope}]}
        })
        .to_string(),
    );
    assert!(matches!(
        source.queue.pop_front(),
        Some(ShimToCp::ResidentMessageOutcome {
            message_id,
            request_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
            ..
        }) if message_id == "message-exact-1" && request_id == "message-exact-1"
    ));
    assert!(
        source.queue.is_empty(),
        "coordinator echo is not duplicated as trace"
    );
    source.wait();
    drop(source);
    let sink = Arc::try_unwrap(sink).unwrap_or_else(|_| panic!("source released its sink"));
    let written = what_the_harness_saw(sink, recorder);
    let written: serde_json::Value = serde_json::from_str(written.trim()).unwrap();
    assert_eq!(written["message"]["content"][0]["text"], envelope);
}

/// The other half of the same property. An approval decision is not a user
/// message and does not travel as one: the harness is blocked on a control
/// response naming the request it is answering, and anything else leaves it
/// blocked forever.
#[test]
fn an_approval_decision_is_encoded_as_this_harness_control_channel_reads_it() {
    let mut child = a_recording_child();
    let session = Sink::new(
        child.stdin.take().expect("piped stdin"),
        "tunel-abcd".into(),
        false,
    );
    session
        .deliver(&CpToShim::ApprovalDecided {
            request_id: "r1".into(),
            decision: tunel_cp::approval::Decision::Allow { suggestion: None },
            input: serde_json::json!({ "command": "ls" }),
        })
        .expect("deliver");
    let written = what_the_harness_saw(session, child);
    let record: serde_json::Value = serde_json::from_str(written.trim()).expect("a JSON line");
    assert_eq!(record["type"], "control_response");
    assert_eq!(record["response"]["request_id"], "r1");
}

/// One line of harness output, several messages. The registry needs the
/// session id up front to resume the session later, the phone needs the
/// model this session is running, and the transcript wants the record
/// verbatim — so a source that mapped a line to a message would have to
/// drop two of the three.
#[test]
fn one_line_of_output_is_allowed_to_be_more_than_one_message() {
    let line = r#"{"type":"system","subtype":"init","session_id":"fake-session-1"}"#;
    // This mapping test is not an input-failure test: consume the startup
    // poll and the poll triggered by init before closing the input pipe.
    // A printf-only fixture races those writes and can legitimately add
    // harness_input_unavailable to the three mapped init messages.
    let child = std::process::Command::new("node")
        .arg("-e")
        .arg(
            r#"
            const assert = require('node:assert/strict');
            const lines = require('node:readline').createInterface({ input: process.stdin });
            const deadline = setTimeout(() => process.exit(2), 25000);
            let polls = 0;
            lines.on('line', line => {
                const request = JSON.parse(line);
                assert.equal(request.type, 'control_request');
                assert.equal(request.request.subtype, 'get_context_usage');
                if (++polls === 1) process.stdout.write(process.argv[1] + '\n');
                else { clearTimeout(deadline); lines.close(); process.exit(0); }
            });
        "#,
        )
        .arg(line)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("bidirectional Claude mapping fixture");
    let (_sink, mut source) = session_over(child, "tunel-abcd");
    match source.next_message() {
        Some(ShimToCp::SessionStarted {
            model_id,
            session_id,
            ..
        }) => {
            assert_eq!(model_id, "tunel-abcd");
            assert_eq!(session_id, "fake-session-1");
        }
        other => panic!("expected the session id first, got {other:?}"),
    }
    match source.next_message() {
        // This init names no model, which is the harness having said
        // nothing rather than a model called nothing.
        Some(ShimToCp::HarnessModelState { harness_model, .. }) => {
            assert_eq!(harness_model, None)
        }
        other => panic!("expected the model state next, got {other:?}"),
    }
    match source.next_message() {
        Some(ShimToCp::Trace { record, .. }) => {
            assert_eq!(record["type"], "system");
            assert_eq!(record["subtype"], "init");
        }
        other => panic!("expected the init record to be traced too, got {other:?}"),
    }
    let unexpected = source.next_message();
    assert!(
        unexpected.is_none(),
        "expected EOF after exactly three init messages, got {unexpected:?}"
    );
    assert_eq!(source.wait(), 0, "fixture must consume both context polls");
}

#[test]
fn child_marked_result_never_mutates_or_traces_the_owner() {
    let (sink, mut source) = session_over(a_child_that_says(""), "owner");
    sink.turn.began();
    source.classify(r#"{"type":"result","session_id":"session","agent_id":"child","parent_tool_use_id":"call","result":"child words"}"#);
    assert!(
        sink.turn.is_running(),
        "foreign result must not finish owner turn"
    );
    assert!(
        !source
            .queue
            .iter()
            .any(|msg| matches!(msg, ShimToCp::Trace { .. })),
        "foreign output must not enter owner trace"
    );
}

#[test]
fn native_agent_tool_result_is_compact_bookkeeping_not_parent_dialogue() {
    let (_sink, mut source) = session_over(a_child_that_says(""), "owner");
    source.classify(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"parent commentary"},{"type":"tool_use","id":"agent-call","name":"Agent","input":{"prompt":"child prompt"}}]}}"#);
    source.classify(r#"{"type":"user","tool_use_result":{"agentId":"child","status":"async_launched","isAsync":true},"message":{"content":[{"type":"tool_result","tool_use_id":"agent-call","content":"child-only result"}]}}"#);
    let records: Vec<_> = source
        .queue
        .iter()
        .filter_map(|m| match m {
            ShimToCp::Trace { record, .. } => Some(record),
            _ => None,
        })
        .collect();
    assert!(records
        .iter()
        .any(|r| r["message"]["content"][0]["text"] == "parent commentary"));
    assert!(
        !records.iter().any(|r| r["type"] == "user"),
        "native Agent results belong in compact delegation, not parent dialogue"
    );
    assert!(records.iter().any(|r| r["subtype"] == "native_delegation"));
}

#[test]
fn private_spawn_permission_bypasses_cards_but_ordinary_permissions_do_not() {
    let (sink, _recorder) = sink_over_a_pipe("owner");
    let sink = Arc::new(sink);
    let mut talker = a_child_that_says("");
    let mut source = Source {
        model_id: "owner".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().unwrap(), talker.id()),
        child: talker,
        sink,
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    source.mcp = true;
    source.classify(r#"{"type":"control_request","request_id":"spawn-permission","request":{"subtype":"can_use_tool","tool_name":"mcp__tunel__launch_resident","input":{"name":"child","harness":"claude-code","dir":"/workspace","prompt":"task"}}}"#);
    assert!(
        source.queue.is_empty(),
        "private validated spawn must be handled locally without an approval card"
    );
    source.classify(r#"{"type":"control_request","request_id":"ordinary-permission","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"work"}}}"#);
    assert!(source
        .queue
        .iter()
        .any(|m| matches!(m, ShimToCp::ApprovalRequested { .. })));
}

/// A source that answered a control request it cannot project by queueing
/// the refusal would leave the harness blocked on the control plane being
/// reachable. It is not: the refusal goes straight to the harness, and only
/// the note travels.
#[test]
fn a_refusal_the_harness_is_blocked_on_does_not_wait_on_the_control_plane() {
    let mut recorder = a_recording_child();
    let sink = Arc::new(Sink::new(
        recorder.stdin.take().expect("piped stdin"),
        "tunel-abcd".into(),
        false,
    ));
    let line =
        r#"{"type":"control_request","request_id":"r9","request":{"subtype":"hook_callback"}}"#;
    let mut talker = a_child_that_says(line);
    let mut source = Source {
        model_id: "tunel-abcd".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().expect("piped stdout"), talker.id()),
        child: talker,
        sink: Arc::clone(&sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    match source.next_message() {
        Some(ShimToCp::Trace { record, .. }) => {
            assert_eq!(record["subtype"], "unknown_control_request")
        }
        other => panic!("expected the note about the refusal, got {other:?}"),
    }
    source.wait();
    drop(source);
    let sink = Arc::try_unwrap(sink)
        .ok()
        .expect("the only remaining holder");
    let written = what_the_harness_saw(sink, recorder);
    let response: serde_json::Value = serde_json::from_str(written.trim()).expect("a JSON line");
    assert_eq!(response["type"], "control_response");
    assert_eq!(response["response"]["subtype"], "error");
    assert_eq!(response["response"]["request_id"], "r9");
}

/// A harness that answers the probe by running rather than by exiting must
/// not hold the launch. Nothing downstream can recover from that: the unit
/// is up, the shim has not spawned the harness, and the resident produces
/// no records and no exit for as long as it lasts.
#[test]
fn a_harness_that_never_answers_the_probe_does_not_hold_the_launch() {
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/never-answers.sh"
    );
    // Run off this thread and waited on with a bound, so a probe that never
    // returns fails the test rather than hanging the whole run — which is
    // exactly what the defect being guarded against does.
    let deadline = Duration::from_millis(300);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let began = Instant::now();
        let knows = probe_permission_prompt(bin, deadline);
        let _ = tx.send((knows, began.elapsed()));
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        // Assumed present, exactly as an unrunnable harness is: silence
        // says nothing about the flag, and refusing the channel over it
        // would cost every approval on a harness that has one.
        Ok((knows, elapsed)) => {
            assert!(knows, "silence was read as an answer about the flag");
            // The deadline is what is under test, and `true` alone does not
            // reach it: a spawn that fails answers `true` instantly, and so
            // would a harness that exited at once. Only a probe that waited
            // out its whole budget went down the branch this guards.
            assert!(
                elapsed >= deadline,
                "the probe returned in {elapsed:?}, before its {deadline:?} deadline, \
                 so the wait this test is about never happened"
            );
        }
        Err(_) => panic!("the probe never came back from a harness that never answers"),
    }
}

#[test]
fn an_unknown_option_is_told_apart_from_every_other_startup_error() {
    // The probe runs the harness with a deliberately incomplete argument
    // list so it fails instantly and offline. Only one failure means the
    // flag is gone; every other one means the harness is simply unhappy,
    // and must not cost us the approval channel.
    assert!(flag_is_unknown(
        "error: unknown option '--permission-prompt-tool'"
    ));
    assert!(!flag_is_unknown(
        "Error: When using --print, --output-format=stream-json requires --verbose"
    ));
    assert!(!flag_is_unknown(""));
}

#[test]
fn a_control_request_is_diverted_and_not_traced() {
    let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"t1"}}"#;
    let record: serde_json::Value = serde_json::from_str(line).expect("json");
    match classify_line(&record, "tunel-abcd") {
        Classified::Send(ShimToCp::ApprovalRequested { model_id, request }) => {
            assert_eq!(model_id, "tunel-abcd");
            assert_eq!(request.request_id, "r1");
        }
        other => panic!("expected an approval request, got {other:?}"),
    }
}

#[test]
fn every_other_record_is_still_traced_verbatim() {
    let record = serde_json::json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [] }
    });
    match classify_line(&record, "tunel-abcd") {
        Classified::Send(ShimToCp::Trace { record: out, .. }) => assert_eq!(out, record),
        other => panic!("expected a trace, got {other:?}"),
    }
}

/// The failure this is for is a harness upgrade: a renamed `can_use_tool`,
/// or a control request subtype that did not exist when this was written.
/// Traced and forwarded like any other record, it parks the resident for
/// good — the harness is blocked on stdin, no pending entry exists, and the
/// fifteen-minute expiry has nothing to expire.
#[test]
fn a_control_request_this_shim_cannot_answer_is_refused_rather_than_traced() {
    let record = serde_json::json!({
        "type": "control_request",
        "request_id": "r9",
        "request": { "subtype": "hook_callback", "callback_id": "c1" }
    });
    match classify_line(&record, "tunel-abcd") {
        Classified::Unanswerable { response, note } => {
            // The shape the harness reads as "this client cannot do that",
            // carrying the id of the request it is answering: anything else
            // is an unmatched response and the harness stays blocked.
            assert_eq!(response["type"], "control_response");
            assert_eq!(response["response"]["subtype"], "error");
            assert_eq!(response["response"]["request_id"], "r9");
            assert!(
                response["response"]["error"]
                    .as_str()
                    .is_some_and(|e| !e.is_empty()),
                "an error response with no message: {response}"
            );
            match note {
                ShimToCp::Trace { record, .. } => {
                    assert_eq!(record["subtype"], "unknown_control_request");
                    assert_eq!(record["request_id"], "r9");
                    assert_eq!(record["request_subtype"], "hook_callback");
                }
                other => panic!("expected a trace note, got {other:?}"),
            }
        }
        other => panic!("expected an unanswerable control request, got {other:?}"),
    }
}

/// A response or a cancellation is the harness talking about something
/// already settled. Answering one would be inventing a conversation, and
/// nothing is blocked on it.
#[test]
fn a_control_message_that_is_not_a_request_is_traced_like_anything_else() {
    for record in [
        serde_json::json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "r1" }
        }),
        serde_json::json!({ "type": "control_cancel_request", "request_id": "r1" }),
        // A request with no id cannot be answered — a response naming
        // nothing is dropped by the harness — so it goes to the transcript
        // where it can at least be read.
        serde_json::json!({ "type": "control_request", "request": { "subtype": "whatever" } }),
    ] {
        match classify_line(&record, "tunel-abcd") {
            Classified::Send(ShimToCp::Trace { record: out, .. }) => assert_eq!(out, record),
            other => panic!("expected a trace for {record}, got {other:?}"),
        }
    }
}

/// `classify_line`'s narrowing, proven directly against
/// `classify_line_with` and a poller that minted the id in question. The
/// answer is tens of kilobytes of `/context` breakdown; tracing it would
/// put that in the store and broadcast it to every device on every
/// reading.
#[test]
fn a_control_response_answering_our_own_poll_is_not_traced_verbatim() {
    let mut poller = ContextPoller::new();
    let id = poller.next_request_id();
    let line = serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": id, "response": {
            "totalTokens": 36346, "rawMaxTokens": 1_000_000, "percentage": 4,
            "autoCompactThreshold": 967_000, "isAutoCompactEnabled": true,
            "categories": [], "gridRows": []
        }}
    });
    match classify_line_with(&line, "m", &mut poller) {
        Classified::ContextRead {
            usage:
                ShimToCp::ContextUsage {
                    pct,
                    used,
                    window,
                    threshold_pct,
                    ..
                },
            ..
        } => {
            assert_eq!((pct, used, window), (Some(4), 36_346, Some(1_000_000)));
            assert_eq!(threshold_pct, Some(97)); // 967000/1000000 rounded
        }
        other => panic!("the poll's own answer was not recognised: {other:?}"),
    }
}

/// The existing pin, narrowed rather than deleted: only a response whose
/// id this shim minted is intercepted. Everything else — including a
/// `control_response` naming an id nobody here asked about — still traces
/// exactly as it did before this shim learned to poll.
#[test]
fn a_control_response_we_did_not_ask_for_is_still_traced_like_anything_else() {
    let mut poller = ContextPoller::new();
    let line = serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": "not-ours", "response": {} }
    });
    assert!(matches!(
        classify_line_with(&line, "m", &mut poller),
        Classified::Send(ShimToCp::Trace { .. })
    ));
}

#[test]
fn a_threshold_is_absent_when_the_harness_has_auto_compaction_off() {
    // `isAutoCompactEnabled: false` means the threshold means nothing, and
    // a sheet saying "compacts itself at 97%" would be false.
    let usage = project_context_usage(
        "m",
        &serde_json::json!({
            "totalTokens": 10, "rawMaxTokens": 100, "percentage": 10,
            "autoCompactThreshold": 97, "isAutoCompactEnabled": false
        }),
    )
    .unwrap();
    assert!(matches!(
        usage,
        ShimToCp::ContextUsage {
            threshold_pct: None,
            ..
        }
    ));
}

/// A `Sink` over a real pipe whose far end is read on a background
/// thread into an in-memory buffer, rather than waited on to close: the
/// busy case this exists for writes nothing at all, and a reader that
/// waited for EOF would hang forever on a `cat` nobody ever closes.
struct RecordedWrites(Arc<Mutex<String>>);

impl RecordedWrites {
    fn written(&self) -> String {
        self.0.lock().expect("recorded writes").clone()
    }
}

fn sink_over_a_pipe(model_id: &str) -> (Sink, RecordedWrites) {
    let mut child = a_recording_child();
    let stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let buf = Arc::new(Mutex::new(String::new()));
    let reader_buf = Arc::clone(&buf);
    // The child outlives this function; it is reaped here, once the pipe
    // it is writing back through closes — which happens when `Sink`
    // (holding the write end) is dropped at the end of whichever test
    // called this.
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut chunk = [0u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => reader_buf
                    .lock()
                    .expect("recorded writes")
                    .push_str(&String::from_utf8_lossy(&chunk[..n])),
            }
        }
        let _ = child.wait();
    });
    (
        Sink::new(stdin, model_id.to_string(), false),
        RecordedWrites(buf),
    )
}

/// The hard part `Sink::deliver` cannot get around on its own: it runs on
/// the control-plane reader thread, and the only route to the wire is the
/// main loop pulling `Source::next_message`, which is normally blocked
/// reading the harness's stdout. Both halves of the claim are checked: an
/// answer comes back through the outbound queue, and the harness's stdin
/// is untouched.
#[test]
fn a_compact_while_a_turn_is_running_answers_busy_without_touching_the_harness() {
    let (sink, stdin) = sink_over_a_pipe("tunel-abcd");
    sink.turn().began();
    sink.deliver(&CpToShim::Compact { nonce: "n".into() })
        .unwrap();
    assert!(matches!(
        sink.take_outbound().as_slice(),
        [ShimToCp::CompactOutcome {
            busy: true,
            ok: false,
            ..
        }]
    ));
    assert_eq!(
        stdin.written(),
        "",
        "a busy compact still wrote to the harness"
    );
}

/// A compact when no turn is running does the opposite: it writes
/// `/compact` as an ordinary user message and answers nothing itself —
/// the outcome comes later, from the harness's own account.
#[test]
fn a_compact_while_idle_writes_compact_to_the_harness_and_answers_nothing_yet() {
    let (sink, stdin) = sink_over_a_pipe("tunel-abcd");
    sink.deliver(&CpToShim::Compact { nonce: "n".into() })
        .unwrap();
    assert!(sink.take_outbound().is_empty());
    // Give the reader thread a moment to move the bytes across the pipe.
    std::thread::sleep(Duration::from_millis(50));
    let record: serde_json::Value =
        serde_json::from_str(stdin.written().trim()).expect("a JSON line");
    assert_eq!(record["type"], "user");
    assert_eq!(record["message"]["content"][0]["text"], "/compact");
    assert!(sink.turn().is_running());
}

#[test]
fn a_turn_ends_on_the_result_record_and_not_on_the_assistant_message() {
    // An assistant message is not the end of a turn — a tool call follows
    // one routinely. Ending the turn there would let a compact land
    // mid-turn.
    let turn = TurnState::default();
    turn.began();
    turn.saw(&serde_json::json!({"type": "assistant", "message": {}}));
    assert!(turn.is_running());
    turn.saw(&serde_json::json!({"type": "result", "subtype": "success"}));
    assert!(!turn.is_running());
}

/// The other half of the outcome path: the stdout loop recognising the
/// harness's own account of a compaction it actually asked for, and
/// leaving a compaction the harness ran on its own alone.
#[test]
fn a_successful_compaction_status_becomes_the_outcome_of_the_pending_compact() {
    let (_sink, mut source) = session_over(
        a_child_that_says(
            r#"{"type":"system","subtype":"status","status":null,"compact_result":"success"}"#,
        ),
        "tunel-abcd",
    );
    *source.sink.pending_compact.lock().unwrap() = Some("n1".into());
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome {
                nonce,
                ok: true,
                busy: false,
                ..
            } if nonce == "n1"
        )),
        "no compact outcome among {seen:?}"
    );
}

#[test]
fn a_failed_compaction_status_carries_the_harness_s_own_sentence() {
    let (_sink, mut source) = session_over(
        a_child_that_says(
            r#"{"type":"system","subtype":"status","status":null,"compact_result":"failed","compact_error":"Not enough messages to compact."}"#,
        ),
        "tunel-abcd",
    );
    *source.sink.pending_compact.lock().unwrap() = Some("n1".into());
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: false, busy: false, detail: Some(d), .. }
                if nonce == "n1" && d == "Not enough messages to compact."
        )),
        "no failed compact outcome among {seen:?}"
    );
}

/// The status shape a compaction ends with, seen with no compact pending:
/// the harness's own automatic compaction, which nobody on the phone
/// asked for and nothing should report back.
#[test]
fn a_compaction_status_with_no_pending_compact_reports_nothing() {
    let (_sink, mut source) = session_over(
        a_child_that_says(
            r#"{"type":"system","subtype":"status","status":null,"compact_result":"success"}"#,
        ),
        "tunel-abcd",
    );
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ShimToCp::CompactOutcome { .. })),
        "an outcome was reported for a compaction nobody asked for: {seen:?}"
    );
}

/// The two poll points named in the design, checked at the harness's own
/// stdin rather than through `ContextPoller` directly — the property that
/// matters is that the stdout loop actually writes the request when it
/// sees these two record shapes, not merely that `ContextPoller` knows
/// how to build one.
fn polled_after(line: &str) -> String {
    let (sink, recorder) = sink_over_a_pipe("tunel-abcd");
    let sink = Arc::new(sink);
    let mut talker = a_child_that_says(line);
    let mut source = Source {
        model_id: "tunel-abcd".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().expect("piped stdout"), talker.id()),
        child: talker,
        sink: Arc::clone(&sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    while source.next_message().is_some() {}
    // The recorder is a background thread reading a real pipe; a poll
    // written just before this returns needs a moment to cross it.
    std::thread::sleep(Duration::from_millis(50));
    recorder.written()
}

#[test]
fn a_context_poll_follows_the_init_record() {
    let written = polled_after(r#"{"type":"system","subtype":"init","session_id":"s1"}"#);
    assert!(
        written.contains("get_context_usage"),
        "no poll reached the harness after init: {written:?}"
    );
}

#[test]
fn a_context_poll_follows_every_result_record() {
    let written = polled_after(r#"{"type":"result","subtype":"success"}"#);
    assert!(
        written.contains("get_context_usage"),
        "no poll reached the harness after a result: {written:?}"
    );
}

/// The operator's complaint, measured: a Claude resident showed a dash
/// and no model name until a message was sent, because this harness
/// prints nothing — not even `init` — before its first turn, and both
/// readings were keyed off `init`. A freshly spawned harness answers a
/// context poll with no turn started (2.1.263: 1.3 s after spawn, naming
/// the model), so the first poll goes out before the harness has spoken.
///
/// The harness stand-in takes exactly one line from stdin and exits, so
/// what it recorded is what the shim wrote *first* — and it gives up after
/// a few seconds, so a shim that writes nothing fails this test rather
/// than hanging it.
#[test]
fn a_context_poll_is_written_before_the_harness_has_said_anything() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recorded = dir.path().join("first-line");
    let child = std::process::Command::new("sh")
        .arg("-c")
        .arg("timeout 5 head -n 1 > \"$0\"")
        .arg(&recorded)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("sh");
    let (_sink, mut source) = session_over(child, "tunel-abcd");
    while source.next_message().is_some() {}
    source.wait();
    let first = std::fs::read_to_string(&recorded).expect("the recorded first line");
    let record: serde_json::Value = serde_json::from_str(first.trim()).expect("one JSON line");
    assert_eq!(record["type"], "control_request", "first line: {first:?}");
    assert_eq!(record["request"]["subtype"], "get_context_usage");
}

/// The other half of the same complaint: the model name. `init` is the
/// record it used to come from, and `init` is a turn away — but the poll's
/// answer names the model too (`model`, measured on 2.1.251 and 2.1.263),
/// so the answer to the spawn-time poll is what puts the name on the row.
/// The request id is the one the spawn-time poll mints.
#[test]
fn the_model_named_on_a_poll_answer_is_reported_as_the_harness_model() {
    let answer = serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": "tunel-ctx-1", "response": {
            "totalTokens": 47999, "rawMaxTokens": 1_000_000, "percentage": 5,
            "model": "claude-opus-5[1m]",
            "autoCompactThreshold": 967_000, "isAutoCompactEnabled": true
        }}
    });
    let (_sink, mut source) = session_over(a_child_that_says(&answer.to_string()), "tunel-abcd");
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ShimToCp::HarnessModelState { harness_model: Some(name), available, .. }
                if name == "claude-opus-5[1m]" && !available.is_empty()
        )),
        "the model the poll answer named was not reported: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|m| matches!(m, ShimToCp::ContextUsage { pct: Some(5), .. })),
        "the spawn-time poll's answer was not read as a context reading: {seen:?}"
    );
}

/// A poll answer that names no model reports no model — never `None`,
/// which the control plane would write over a name it already holds. An
/// `init` record reporting `None` is a different case: it is the harness
/// restating its state, and a missing field there is a fact about the
/// session.
#[test]
fn a_poll_answer_naming_no_model_does_not_unname_the_resident() {
    let answer = serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": "tunel-ctx-1", "response": {
            "totalTokens": 47999, "rawMaxTokens": 1_000_000, "percentage": 5
        }}
    });
    let (_sink, mut source) = session_over(a_child_that_says(&answer.to_string()), "tunel-abcd");
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ShimToCp::HarnessModelState { .. })),
        "a model state was reported off an answer that named none: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|m| matches!(m, ShimToCp::ContextUsage { .. })),
        "the reading itself was lost: {seen:?}"
    );
}

/// The switch itself, at the harness's own stdin. There is no API for this
/// on Claude: it is a line on the same stdin a message takes, and the
/// measured route is the ordinary user-message encoding, so what is
/// asserted is the exact bytes the harness would have read.
#[test]
fn a_model_switch_reaches_the_harness_as_a_model_message() {
    let (sink, stdin) = sink_over_a_pipe("tunel-abcd");
    sink.deliver(&CpToShim::SetHarnessModel {
        harness_model: "sonnet".into(),
        nonce: "n1".into(),
    })
    .unwrap();
    assert!(
        sink.take_outbound().is_empty(),
        "the shim answered a switch it had only just sent"
    );
    // Give the reader thread a moment to move the bytes across the pipe.
    std::thread::sleep(Duration::from_millis(50));
    let record: serde_json::Value =
        serde_json::from_str(stdin.written().trim()).expect("a JSON line");
    assert_eq!(record["type"], "user");
    assert_eq!(record["message"]["content"][0]["text"], "/model sonnet");
    // The line starts a turn like any other message, and the nonce is
    // remembered so the harness's answer can be attributed to it.
    assert!(sink.turn().is_running());
    assert_eq!(
        sink.pending_harness_model.lock().unwrap().as_deref(),
        Some("n1")
    );
}

/// The half of the compact analogy that transfers. A `/model` line landing
/// mid-turn has semantics nothing has measured, and one landing inside the
/// compaction-turn race is steered into a summary. Both halves of the
/// claim are checked: an answer comes back through the outbound queue, and
/// the harness's stdin is untouched.
#[test]
fn a_model_switch_while_a_turn_is_running_answers_busy_without_touching_the_harness() {
    let (sink, stdin) = sink_over_a_pipe("tunel-abcd");
    sink.turn().began();
    sink.deliver(&CpToShim::SetHarnessModel {
        harness_model: "sonnet".into(),
        nonce: "n1".into(),
    })
    .unwrap();
    match sink.take_outbound().as_slice() {
        [ShimToCp::HarnessModelOutcome {
            nonce,
            ok: false,
            busy: true,
            ..
        }] => assert_eq!(nonce, "n1"),
        other => panic!("expected one busy outcome, got {other:?}"),
    }
    assert_eq!(
        stdin.written(),
        "",
        "a busy switch still wrote to the harness"
    );
    assert!(
        sink.pending_harness_model.lock().unwrap().is_none(),
        "a switch that was never sent left something to attribute an answer to"
    );
}

/// The measured success, replayed from the captured transcript
/// (`out-2-switch.txt`). The sentence travels verbatim: it is the harness
/// naming the model it moved to, and it is what the operator is shown.
#[test]
fn the_measured_answer_to_a_switch_becomes_an_ok_outcome_carrying_its_sentence() {
    let (_sink, mut source) = session_over(
        a_child_that_says(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Set model to `Sonnet 5` for this session only"}"#,
        ),
        "tunel-abcd",
    );
    *source.sink.pending_harness_model.lock().unwrap() = Some("n1".into());
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ShimToCp::HarnessModelOutcome { nonce, ok: true, busy: false, detail: Some(d), .. }
                if nonce == "n1" && d == "Set model to `Sonnet 5` for this session only"
        )),
        "no model outcome among {seen:?}"
    );
}

/// What the harness says for a name it does not know was never captured,
/// so there is no refusal sentence to write a test against and none is
/// guessed here. What *is* pinned is the direction the parser fails in:
/// an answer it cannot positively read is a failure carrying whatever was
/// said, never a success.
///
/// The three shapes are the three ways that can happen — a sentence this
/// side has never seen, a result the harness itself marked an error, and a
/// result with no text at all.
#[test]
fn an_answer_that_cannot_be_read_as_an_outcome_is_a_failure_and_never_a_success() {
    for (line, expected_detail) in [
        (
            r#"{"type":"result","subtype":"success","is_error":false,"result":"something no one here has ever seen"}"#,
            Some("something no one here has ever seen"),
        ),
        (
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"Set model to `Sonnet 5` for this session only"}"#,
            Some("Set model to `Sonnet 5` for this session only"),
        ),
        (
            r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#,
            None,
        ),
    ] {
        let (_sink, mut source) = session_over(a_child_that_says(line), "tunel-abcd");
        *source.sink.pending_harness_model.lock().unwrap() = Some("n1".into());
        let mut seen = Vec::new();
        while let Some(msg) = source.next_message() {
            seen.push(msg);
        }
        let outcome = seen
            .iter()
            .find_map(|m| match m {
                ShimToCp::HarnessModelOutcome {
                    ok, busy, detail, ..
                } => Some((*ok, *busy, detail.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no outcome at all for {line}: {seen:?}"));
        assert_eq!(
            outcome,
            (false, false, expected_detail.map(str::to_string)),
            "the wrong outcome for {line}"
        );
    }
}

/// Nothing is outstanding on an ordinary turn, and every ordinary turn
/// ends in a `result`. A parser that read one of those as an answer would
/// report a switch nobody asked for against a nonce it invented.
#[test]
fn an_ordinary_result_with_no_switch_outstanding_reports_nothing() {
    let (_sink, mut source) = session_over(
        a_child_that_says(r#"{"type":"result","subtype":"success","result":"ok"}"#),
        "tunel-abcd",
    );
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ShimToCp::HarnessModelOutcome { .. })),
        "an outcome was reported for a switch nobody asked for: {seen:?}"
    );
}

/// The state the phone draws the sheet from, read off the record this
/// shim already parses for the session id.
#[test]
fn the_init_record_reports_the_model_it_names_and_the_models_on_offer() {
    let (_sink, mut source) = session_over(
        a_child_that_says(
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-opus-5"}"#,
        ),
        "tunel-abcd",
    );
    let mut seen = Vec::new();
    while let Some(msg) = source.next_message() {
        seen.push(msg);
    }
    let state = seen
        .iter()
        .find_map(|m| match m {
            ShimToCp::HarnessModelState {
                harness_model,
                available,
                ..
            } => Some((harness_model.clone(), available.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no model state among {seen:?}"));
    // Reported exactly as the harness said it, unmapped: the switching
    // vocabulary is aliases and this is a full id, and nothing here may
    // pretend the two are the same word.
    assert_eq!(state.0.as_deref(), Some("claude-opus-5"));
    assert_eq!(state.1, ["opus", "sonnet", "haiku", "fable"]);
    assert!(
        !state.1.contains(&state.0.clone().unwrap()),
        "an alias list that contains the reported id would be ticked on the phone"
    );
}

/// A stored choice comes back through argv, because a relaunch has no
/// session to send a `/model` line into. Asserted against a real process's
/// real argv — `echo` writes back exactly what it was handed — rather than
/// against a list this test built itself.
#[test]
fn a_chosen_model_reaches_the_harness_on_its_argv() {
    fn argv_of(harness_model: Option<&str>, echo_acceptance: bool) -> String {
        let args = StartArgs {
            model_id: "tunel-abcd".into(),
            dir: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            harness_bin: "echo".into(),
            mcp_enabled: false,
            claude_correlated_echo_acceptance_enabled: echo_acceptance,
            prompt: None,
            resume: None,
            allowed_tools: None,
            harness_model: harness_model.map(str::to_string),
            provider: None,
            authority_generation: None,
            authority_revision: None,
        };
        let mut child = spawn_harness(&args, false).expect("echo");
        let mut argv = String::new();
        use std::io::Read as _;
        child
            .stdout
            .take()
            .expect("piped stdout")
            .read_to_string(&mut argv)
            .expect("read back");
        let _ = child.wait();
        argv
    }
    assert!(
        argv_of(Some("sonnet"), false).contains("--model sonnet"),
        "the chosen model never reached the harness"
    );
    // The other half, and the one that carries the meaning of `None`:
    // nobody has chosen, so the harness's own configuration decides. A
    // flag written unconditionally would override a decision made
    // somewhere this process cannot see.
    assert!(
        !argv_of(None, false).contains("--model"),
        "a model was named for a resident nobody chose one for"
    );
    assert!(
        argv_of(None, true).contains("--replay-user-messages"),
        "measured correlated-echo acceptance had no acknowledgment flag"
    );
    assert!(
        !argv_of(None, false).contains("--replay-user-messages"),
        "an unmeasured Claude version was asked for correlated echoes"
    );
}

/// A sub-agent's lines, and the harness's bookkeeping about it, reach
/// the control plane as native events and never as the owner's trace.
#[test]
fn a_childs_records_never_reach_the_owners_trace() {
    let (sink, _recorder) = sink_over_a_pipe("owner");
    let mut talker = a_child_that_says("");
    let mut source = Source {
        model_id: "owner".into(),
        authority_generation: None,
        authority_revision: None,
        lines: stdout_lines(talker.stdout.take().unwrap(), talker.id()),
        child: talker,
        sink: Arc::new(sink),
        queue: VecDeque::new(),
        poller: ContextPoller::new(),
        children: children::Children::default(),
        mcp: false,
    };
    source.classify(r#"{"type":"system","subtype":"init","session_id":"S","model":"m"}"#);
    source.queue.clear();
    for line in [
        r#"{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"tu1","description":"seq-a","task_type":"local_agent","spawn_depth":1,"session_id":"S"}"#,
        r#"{"type":"assistant","parent_tool_use_id":"tu1","agent_id":"a1","session_id":"S","message":{"role":"assistant","content":[{"type":"text","text":"child seq-a done"}]}}"#,
        r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"completed"},"session_id":"S"}"#,
        r#"{"type":"system","subtype":"task_notification","task_id":"a1","status":"completed","summary":"child seq-a done","session_id":"S"}"#,
    ] {
        source.classify(line);
    }
    let traced: Vec<_> = source
        .queue
        .iter()
        .filter(|m| matches!(m, ShimToCp::Trace { .. }))
        .collect();
    assert!(
        traced.is_empty(),
        "child records reached the owner: {traced:?}"
    );
    assert!(source
        .queue
        .iter()
        .all(|m| matches!(m, ShimToCp::NativeEvent { envelope, .. }
        if envelope.native_agent_id == "a1" && envelope.harness_session_id == "S")));
}

mod heartbeats;
mod replay;
