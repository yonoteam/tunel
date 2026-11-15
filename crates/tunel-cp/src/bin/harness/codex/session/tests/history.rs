use super::*;

/// One turn as `thread/resume` gives it back. Both times are passed as
/// `Value` because the whole point of several of these tests is that either
/// can arrive as `null`.
fn resumed_turn(id: Value, started_at: Value, completed_at: Value, items: Value) -> Value {
    json!({
        "id": id,
        "items": items,
        "itemsView": "full",
        "status": "completed",
        "error": null,
        "startedAt": started_at,
        "completedAt": completed_at,
        "durationMs": null,
    })
}

/// A resume reply carrying `turns`, with the rest of the thread elided:
/// nothing on this path reads any other field.
fn a_resumed_thread(turns: Value) -> Value {
    json!({ "thread": { "id": "t-1", "turns": turns } })
}

/// Every held item, as `(turn id, item id, at)` in the order it was
/// forwarded.
fn held(messages: &[ShimToCp]) -> Vec<(String, String, u64)> {
    messages
        .iter()
        .filter_map(|msg| match msg {
            ShimToCp::Held {
                turn_id, item, at, ..
            } => Some((
                turn_id.clone(),
                item["id"].as_str().unwrap_or_default().to_string(),
                *at,
            )),
            _ => None,
        })
        .collect()
}

/// One expected forwarding, in the shape `held` reports them.
fn was_held(turn_id: &str, item_id: &str, at: u64) -> (String, String, u64) {
    (turn_id.to_string(), item_id.to_string(), at)
}

fn ends_of_periods(messages: &[ShimToCp]) -> usize {
    messages
        .iter()
        .filter(|msg| matches!(msg, ShimToCp::HeldDone { .. }))
        .count()
}

#[test]
fn a_resumed_thread_hands_over_every_item_of_every_turn_in_order() {
    // The account of what was done at the keyboard is exactly this
    // sequence. An item left out of it is a thing the operator did that
    // their session will never mention, and nothing downstream can notice
    // the absence: the control plane imports what it is given.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([
        resumed_turn(
            json!("turn-1"),
            json!(1_787_768_000),
            json!(1_787_768_100),
            json!([
                {"type": "userMessage", "id": "item-1"},
                {"type": "agentMessage", "id": "item-2"},
            ]),
        ),
        resumed_turn(
            json!("turn-2"),
            json!(1_787_769_000),
            json!(1_787_769_100),
            json!([{"type": "commandExecution", "id": "item-3"}]),
        ),
    ])));
    let messages = s.drain_messages();
    assert_eq!(
        held(&messages),
        vec![
            was_held("turn-1", "item-1", 1_787_768_100_000),
            was_held("turn-1", "item-2", 1_787_768_100_000),
            was_held("turn-2", "item-3", 1_787_769_100_000),
        ],
        "{messages:?}"
    );
    // One end, and after everything: it is what tells the control plane it
    // has the whole period, and a second would offer to import it twice.
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(
        matches!(messages.last(), Some(ShimToCp::HeldDone { .. })),
        "the period ended before its own items: {messages:?}"
    );
    // The thread is still announced, and before the period: a connection is
    // bound to a model by its first message, and the session id is what a
    // later pick-up resumes by.
    assert!(
        matches!(messages.first(), Some(ShimToCp::SessionStarted { session_id, .. })
            if session_id == "t-1"),
        "{messages:?}"
    );
}

#[test]
fn history_prefix_requires_the_exact_current_request_and_measured_order() {
    let s = a_session();
    s.on_reply_to_thread_resume(
        json!({"thread":{"id":"t","historyMode":"paginated"},"turnsBackwardsCursor":"anchor"}),
    );
    let id = s.with(|i| i.history.as_ref().unwrap().pending.as_ref().unwrap().id);
    let prefix = format!("{{\"id\":{id},\"result\":{{\"data\":[");
    assert_eq!(s.history_prefix(prefix.as_bytes()), Some((id, true)));
    {
        let _busy = s.inner.lock().unwrap();
        assert_eq!(
            s.history_prefix(prefix.as_bytes()),
            Some((id, true)),
            "session ownership must not hide the outstanding history request"
        );
    }
    for wrong in [
        format!("{{\"id\":{id}0,\"result\":{{\"data\":["),
        format!("{{\"id\":\"{id}\",\"result\":{{\"data\":["),
        "{\"result\":{\"data\":[".to_string(),
        format!(" {{\"id\":{id},\"result\":{{\"data\":["),
        format!("{{\"id\":{id},\"method\":\"thread/items/list\",\"result\":{{\"data\":["),
    ] {
        assert_eq!(s.history_prefix(wrong.as_bytes()), None, "{wrong}");
    }
    assert!(s.retry_history(id));
    assert_eq!(
        s.history_prefix(prefix.as_bytes()),
        None,
        "old id was still admitted"
    );
    assert_eq!(s.last_request().1["cursor"], "anchor");
    assert_eq!(s.last_request().1["limit"], 2);
    let id = s.with(|i| i.history.as_ref().unwrap().pending.as_ref().unwrap().id);
    assert!(s.retry_history(id));
    assert_eq!(s.last_request().1["limit"], 1);
    let id = s.with(|i| i.history.as_ref().unwrap().pending.as_ref().unwrap().id);
    let prefix = format!("{{\"id\":{id},\"result\":{{\"data\":[");
    assert_eq!(s.history_prefix(prefix.as_bytes()), Some((id, false)));
    s.with(|i| i.rpc.resolve(&json!(id)));
    assert_eq!(
        s.history_prefix(prefix.as_bytes()),
        None,
        "resolved RPC is not outstanding"
    );
}

#[test]
fn history_reader_retries_and_times_out_while_the_session_mutex_is_held() {
    use proto::testing::WAIT;
    use std::process::{Command, Stdio};
    for mode in ["snapshot-retry", "snapshot-stall"] {
        let s = Arc::new(a_session());
        s.on_reply_to_thread_resume(
            json!({"thread":{"id":"t","historyMode":"paginated"},"turnsBackwardsCursor":"anchor"}),
        );
        let id = s.with(|i| i.history.as_ref().unwrap().pending.as_ref().unwrap().id);
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/line-envelope.mjs"
            ))
            .env("ENVELOPE_MODE", mode)
            .env("SNAPSHOT_HISTORY_ID", id.to_string())
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let reader_session = Arc::clone(&s);
        let mut lines =
            child_group::stdout_lines(child.stdout.take().unwrap(), child.id(), move |prefix| {
                reader_session.history_prefix(prefix)
            });
        let locked = s.inner.lock().unwrap();
        let event = lines.recv_timeout(child_group::HISTORY_DRAIN_DEADLINE + WAIT);
        drop(locked);
        // Always clean up before assertions, including the deliberately
        // failing implementation whose matching prefix was hidden.
        lines.terminate(&mut child);
        match mode {
            "snapshot-retry" => {
                assert!(
                    matches!(event, Ok(Line::HistoryOverflow(got)) if got == id),
                    "{event:?}"
                );
                assert!(s.retry_history(id));
                assert_eq!(s.last_request().1["cursor"], "anchor");
                assert_eq!(s.last_request().1["limit"], 2);
            }
            _ => assert!(
                matches!(event, Ok(Line::Failed { detail, .. }) if detail == "The resident stopped because its history response did not finish within 10 seconds."),
                "{event:?}"
            ),
        }
    }
}

#[test]
fn a_full_stdin_pipe_does_not_hold_the_session_or_hide_later_stdout_overflow() {
    use crate::harness::input::Input;
    use proto::testing::{try_wait_past, PROCESS_START};
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/line-envelope.mjs"
        ))
        .env("ENVELOPE_MODE", "blocked-input-controlled")
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let fd = stdin.as_raw_fd();
    assert!(unsafe { libc::fcntl(fd, libc::F_SETPIPE_SZ, 4096) } > 0);
    let input = Input::new(stdin);
    let status = input.status();
    let session = Arc::new(Session::new(Box::new(input), "blocked"));
    let mut source = Source {
        session: Arc::clone(&session),
        lines: child_group::stdout_lines(child.stdout.take().unwrap(), child.id(), |_| None)
            .with_input(status),
        child,
        line_failed: false,
    };
    session
        .request_within(
            "test/block",
            json!({"text":"p".repeat(64 * 1024)}),
            Duration::from_secs(60),
        )
        .unwrap();
    let full = try_wait_past(PROCESS_START, "the harness stdin pipe to fill", || {
        let mut queued: libc::c_int = 0;
        let result = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut queued) };
        Ok((result == 0 && queued == 4096).then_some(()))
    });
    if let Err(error) = full {
        source.lines.terminate(&mut source.child);
        panic!("{error}");
    }
    assert!(
        session.inner.try_lock().is_ok(),
        "the actual full pipe must not hold Session.inner"
    );
    std::fs::write(dir.path().join("release-output"), b"go").unwrap();
    let mut records = Vec::new();
    while let Some(message) = source.next_message() {
        records.push(message);
    }
    source.wait();
    assert_eq!(
        records
            .iter()
            .filter(|message| matches!(message,
        ShimToCp::Trace { record, .. } if record["detail"] == child_group::LINE_LIMIT_DETAIL))
            .count(),
        1
    );
    let pids = std::fs::read_to_string(dir.path().join("pids")).unwrap();
    for pid in pids.split_whitespace() {
        proto::testing::wait("group SIGKILL to finish the descendant", || {
            Ok(
                (!std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
                    s.split_once(") ")
                        .is_some_and(|(_, tail)| !tail.starts_with('Z'))
                }))
                .then_some(()),
            )
        });
    }
}

#[test]
fn paginated_history_is_anchored_then_forwarded_chronologically() {
    // The server pages backwards from the resume-time boundary. The shim
    // must preserve that boundary while presenting the control plane with
    // the same oldest-to-newest period the legacy reply provided.
    let s = a_session();
    s.on_reply_to_thread_resume(json!({
        "thread": {"id": "t-1", "historyMode": "paginated", "turns": []},
        "turnsBackwardsCursor": "turn-anchor",
        "itemsBackwardsCursor": "item-anchor",
    }));
    let (method, params) = s.last_request();
    assert_eq!(method, "thread/turns/list");
    assert_eq!(params["cursor"], "turn-anchor");
    assert_eq!(params["sortDirection"], "desc");
    assert_eq!(params["itemsView"], "notLoaded");
    assert_eq!(params["limit"], 4);

    // Newest turn first, then the older page.
    s.on_reply_to_last(json!({
        "data": [resumed_turn(json!("turn-2"), json!(20), json!(21), json!([]))],
        "nextCursor": "older-turns",
        "backwardsCursor": "turn-anchor",
    }));
    assert_eq!(s.last_request().1["cursor"], "older-turns");
    s.on_reply_to_last(json!({
        "data": [resumed_turn(json!("turn-1"), json!(10), json!(11), json!([]))],
        "nextCursor": null,
        "backwardsCursor": "older-turns",
    }));
    let (method, params) = s.last_request();
    assert_eq!(method, "thread/items/list");
    assert_eq!(params["cursor"], "item-anchor");
    assert_eq!(params["sortDirection"], "desc");
    assert_eq!(params["limit"], 4);

    // Items are independently paged newest first. Nothing is released
    // while only a prefix exists.
    s.on_reply_to_last(json!({
        "data": [
            {"turnId":"turn-2", "item":{"id":"item-3"}, "startedAtMs":20_000, "completedAtMs":21_000},
            {"turnId":"turn-1", "item":{"id":"item-2"}, "startedAtMs":10_000, "completedAtMs":11_000}
        ],
        "nextCursor": "older-items",
        "backwardsCursor": "item-anchor",
    }));
    let partial = s.drain_messages();
    assert!(held(&partial).is_empty(), "{partial:?}");
    assert_eq!(ends_of_periods(&partial), 0, "{partial:?}");
    assert_eq!(s.last_request().1["cursor"], "older-items");

    s.on_reply_to_last(json!({
        "data": [
            {"turnId":"turn-1", "item":{"id":"item-1"}, "startedAtMs":10_000, "completedAtMs":11_000}
        ],
        "nextCursor": null,
        "backwardsCursor": "older-items",
    }));
    let messages = s.drain_messages();
    assert_eq!(
        held(&messages),
        vec![
            was_held("turn-1", "item-1", 11_000),
            was_held("turn-1", "item-2", 11_000),
            was_held("turn-2", "item-3", 21_000),
        ],
        "{messages:?}"
    );
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(matches!(messages.last(), Some(ShimToCp::HeldDone { .. })));
}

#[test]
fn a_paginated_history_failure_ends_the_period_once_and_says_why() {
    let s = a_session();
    s.on_reply_to_thread_resume(json!({
        "thread": {"id": "t-1", "historyMode": "paginated", "turns": []},
        "turnsBackwardsCursor": "turn-anchor",
        "itemsBackwardsCursor": "item-anchor",
    }));
    s.on_reply_error(-32602, "bad cursor");
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(held(&messages).is_empty(), "{messages:?}");
    let noted = serde_json::to_string(&messages).expect("encode");
    assert!(noted.contains("harness_history_unreadable"), "{noted}");
}

#[test]
fn a_repeated_history_cursor_is_not_followed_forever() {
    let s = a_session();
    s.on_reply_to_thread_resume(json!({
        "thread": {"id": "t-1", "historyMode": "paginated", "turns": []},
        "turnsBackwardsCursor": "same",
        "itemsBackwardsCursor": "items",
    }));
    s.on_reply_to_last(json!({"data": [], "nextCursor": "same"}));
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(
        serde_json::to_string(&messages)
            .expect("encode")
            .contains("repeated a turn-history cursor"),
        "{messages:?}"
    );
}

#[test]
fn a_history_page_timeout_releases_the_pick_up_period() {
    let s = a_session();
    s.on_reply_to_thread_resume(json!({
        "thread": {"id": "t-1", "historyMode": "paginated", "turns": []},
        "turnsBackwardsCursor": "turn-anchor",
        "itemsBackwardsCursor": "item-anchor",
    }));
    s.sweep(Instant::now() + HISTORY_PAGE_DEADLINE + Duration::from_secs(1));
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    let noted = serde_json::to_string(&messages).expect("encode");
    assert!(noted.contains("harness_request_timed_out"), "{noted}");
    assert!(noted.contains("harness_history_unreadable"), "{noted}");
}

#[test]
fn a_turns_time_is_carried_in_the_unit_the_control_plane_counts_in() {
    // Measured: this harness times turns in seconds and the control plane
    // files records in milliseconds. Nothing else between the two converts,
    // so without this every imported item lands in January 1970 — at the
    // very top of the operator's transcript, above the whole conversation
    // it is supposed to precede by minutes.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([resumed_turn(
        json!("turn-1"),
        json!(1_787_768_945),
        json!(1_787_768_953),
        json!([{"type": "userMessage", "id": "item-1"}]),
    )])));
    assert_eq!(
        held(&s.drain_messages())[0].2,
        1_787_768_953_000,
        "the turn's time was not converted out of seconds"
    );
}

#[test]
fn a_turn_that_never_recorded_its_end_is_timed_by_its_beginning() {
    // `completedAt` is null on a turn whose harness never got to write its
    // ending, which is the shape the tunnel's own stop leaves behind: a
    // stop is a SIGKILL. Reading it as zero would file the interrupted
    // turn — the one the operator most wants the prompt of — in 1970.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([resumed_turn(
        json!("turn-1"),
        json!(1_787_768_945),
        json!(null),
        json!([{"type": "userMessage", "id": "item-1"}]),
    )])));
    assert_eq!(held(&s.drain_messages())[0].2, 1_787_768_945_000);
}

#[test]
fn a_turn_with_no_time_at_all_takes_the_time_of_the_one_before_it() {
    // Turns come back in order, so the turn before is the latest moment
    // this one is known not to precede. It keeps an item with no time of
    // its own from sorting above the conversation it belongs after.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([
        resumed_turn(
            json!("turn-1"),
            json!(1_787_768_945),
            json!(1_787_768_953),
            json!([{"type": "userMessage", "id": "item-1"}]),
        ),
        resumed_turn(
            json!("turn-2"),
            json!(null),
            json!(null),
            json!([{"type": "userMessage", "id": "item-2"}]),
        ),
    ])));
    let held = held(&s.drain_messages());
    assert_eq!(held[1].0, "turn-2");
    assert_eq!(held[1].2, 1_787_768_953_000, "{held:?}");
}

#[test]
fn a_resume_answered_without_any_turns_says_so_and_still_ends_the_period() {
    // Two halves of one promise. The note, because a pick-up that silently
    // carried nothing is indistinguishable from a session nobody touched;
    // and the end, because a pick-up records a debt that this message alone
    // discharges — without it the debt stands, the mark announcing the
    // pick-up is held behind a period that never ends, and the session's
    // own trace says nothing at all.
    let s = a_session();
    s.on_reply_to_thread_resume(json!({ "thread": { "id": "t-1" } }));
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(held(&messages).is_empty(), "{messages:?}");
    let noted = serde_json::to_string(&messages).expect("encode");
    assert!(noted.contains("harness_history_unreadable"), "{noted}");
}

#[test]
fn a_thread_with_nothing_in_it_ends_the_period_without_a_note() {
    // The distinction the note lives or dies by. An empty `turns` is a
    // session nobody carried on at a keyboard, which is the ordinary case,
    // and a note there would put "we could not read it" on every quiet
    // pick-up — noise standing where an absence of news belongs.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([])));
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
    assert!(held(&messages).is_empty(), "{messages:?}");
    let noted = serde_json::to_string(&messages).expect("encode");
    assert!(
        !noted.contains("harness_history_unreadable"),
        "a quiet pick-up was reported as a failure: {noted}"
    );
}

#[test]
fn a_fresh_thread_hands_over_no_period_at_all() {
    // Only a resume carries history, and only a pick-up owes an end. A
    // launch that announced a period would discharge a debt nobody
    // recorded and drain the marks of a session that was never picked up.
    let s = a_session();
    s.on_reply_to_thread_start(json!({ "thread": { "id": "t-1", "turns": [] } }));
    let messages = s.drain_messages();
    assert_eq!(ends_of_periods(&messages), 0, "{messages:?}");
    assert!(held(&messages).is_empty(), "{messages:?}");
}

#[test]
fn a_turn_with_no_id_of_its_own_is_stood_in_for_by_its_position() {
    // Its items are the operator's words either way, and dropping them
    // would be the silent loss this whole path is arranged against. A
    // position is a weaker identity than a minted id — it holds only while
    // the thread's history does not change under it — and it is what the
    // control plane already falls back to for an item with no id.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([
        resumed_turn(
            json!("turn-1"),
            json!(1_787_768_945),
            json!(1_787_768_953),
            json!([{"type": "userMessage", "id": "item-1"}]),
        ),
        resumed_turn(
            json!(null),
            json!(1_787_769_000),
            json!(1_787_769_100),
            json!([{"type": "userMessage", "id": "item-2"}]),
        ),
    ])));
    let held = held(&s.drain_messages());
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(held[1].0, "#1", "{held:?}");
}

#[test]
fn a_turn_that_gave_back_no_items_leaves_the_rest_of_the_period_alone() {
    // A turn whose items were not loaded is this harness saying it has none
    // to give, not a reply this side failed to read. Treating it as a
    // failure would put a note on a pick-up that worked; letting it end the
    // walk would drop every turn after it.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([
        json!({"id": "turn-1", "itemsView": "notLoaded", "startedAt": 1_787_768_945}),
        resumed_turn(
            json!("turn-2"),
            json!(1_787_769_000),
            json!(1_787_769_100),
            json!([{"type": "userMessage", "id": "item-2"}]),
        ),
    ])));
    let messages = s.drain_messages();
    assert_eq!(
        held(&messages),
        vec![was_held("turn-2", "item-2", 1_787_769_100_000)],
        "{messages:?}"
    );
    assert_eq!(ends_of_periods(&messages), 1, "{messages:?}");
}

#[test]
fn the_shim_never_mints_the_word_for_what_the_tunnel_did_not_witness() {
    // "Imported" is the control plane's word, written in one place, and it
    // means this tunnel did not see it happen. A shim that wrote it could
    // claim it for something the tunnel watched live — and the record would
    // be indistinguishable from a true one.
    let s = a_session();
    s.on_reply_to_thread_resume(a_resumed_thread(json!([resumed_turn(
        json!("turn-1"),
        json!(1_787_768_945),
        json!(1_787_768_953),
        json!([{"type": "agentMessage", "id": "item-1"}]),
    )])));
    let sent = serde_json::to_string(&s.drain_messages()).expect("encode");
    assert!(!sent.contains("imported"), "{sent}");
}

#[test]
fn a_turn_ending_is_reported_so_the_next_pick_up_knows_where_to_start() {
    // The bound the first pick-up measures from. Without it the account of
    // what was done at the keyboard opens with the whole conversation the
    // tunnel already delivered live, a second time.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "turn/completed",
        json!({"threadId": "t-1", "turn": {"id": "turn-9", "status": "completed"}}),
    );
    let messages = s.drain_messages();
    assert!(
        messages.iter().any(|msg| matches!(msg,
            ShimToCp::TurnCompleted { turn_id, .. } if turn_id == "turn-9")),
        "{messages:?}"
    );
}

#[test]
fn an_interrupted_turn_ends_like_any_other_as_far_as_the_bound_goes() {
    // Measured: this harness announces an interrupt as an ordinary
    // `turn/completed` carrying `status: "interrupted"` inside, and the
    // turn it carries has no items. So the id is all there is to take, and
    // reading the status to decide whether to report it would drop the
    // bound for exactly the session the operator stopped.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "turn/completed",
        json!({
            "threadId": "t-1",
            "turn": {
                "id": "turn-9",
                "items": [],
                "itemsView": "notLoaded",
                "status": "interrupted",
            },
        }),
    );
    let messages = s.drain_messages();
    assert!(
        messages.iter().any(|msg| matches!(msg,
            ShimToCp::TurnCompleted { turn_id, .. } if turn_id == "turn-9")),
        "an interrupted turn was not reported: {messages:?}"
    );
}

#[test]
fn a_turn_completing_with_no_id_reports_nothing_rather_than_a_nameless_bound() {
    // A bound is a name to compare against. An empty one would match no
    // turn on the next resume, which is the same as none — but it would
    // also overwrite a real bound that was already recorded.
    let s = a_session();
    s.on_notification("turn/completed", json!({"threadId": "t-1", "turn": {}}));
    let messages = s.drain_messages();
    assert!(
        !messages
            .iter()
            .any(|msg| matches!(msg, ShimToCp::TurnCompleted { .. })),
        "{messages:?}"
    );
}

#[test]
fn resuming_names_the_thread_being_picked_up() {
    // A resume that opened a new thread would leave the operator's work
    // behind while looking exactly like a pick-up.
    let (method, params) = thread_params(std::path::Path::new("/srv/p"), Some("t-7"), None);
    assert_eq!(method, "thread/resume");
    assert_eq!(params["threadId"], "t-7");
    assert_eq!(params["cwd"], "/srv/p");
    assert_eq!(params["excludeTurns"], true);
}
