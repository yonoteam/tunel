use super::*;

#[test]
fn resolved_sandbox_uses_codex_reported_workspace_and_explicit_roots() {
    let resolved = resolved_sandbox(&serde_json::json!({
        "sandbox": {
            "type": "workspaceWrite",
            "writableRoots": ["/tmp/explicit"]
        },
        "runtimeWorkspaceRoots": ["/work/project"]
    }));
    assert_eq!(
        resolved,
        tunel_cp::grant::ResolvedSandbox::Restricted {
            writable_roots: vec![
                std::path::PathBuf::from("/tmp/explicit"),
                std::path::PathBuf::from("/work/project"),
            ]
        }
    );
}

#[test]
fn unknown_codex_sandbox_never_becomes_unrestricted() {
    assert_eq!(
        resolved_sandbox(&serde_json::json!({"sandbox": {"type": "futureMode"}})),
        tunel_cp::grant::ResolvedSandbox::Unknown
    );
}

/// The whole argument vector, spelled out.
///
/// Written as one exact comparison rather than as four `contains` checks,
/// because every way this can go wrong is a way a looser assertion would
/// miss. An unrecognised `-c` dotted path is accepted by the server in
/// silence — no error at spawn, none later — so a typo anywhere in these
/// strings switches the question tool off and reports nothing at all. The
/// order matters too: `-c` takes the following argument, so a value that
/// drifts away from its flag is a different command.
///
/// What this does **not** show is that the flags have any effect. That is a
/// claim about a live server on a paid turn, and nothing in this file
/// measures it.
#[test]
fn the_app_server_is_started_with_the_question_tool_switched_on() {
    let args = app_server_args(
        std::path::Path::new("/usr/local/bin/tunel-resident"),
        false,
        None,
        std::path::Path::new("/nonexistent/config.toml"),
    );
    assert_eq!(
        &args[..7],
        vec![
            "app-server".to_owned(),
            "-c".to_owned(),
            "features.default_mode_request_user_input=true".to_owned(),
            "-c".to_owned(),
            "tools.experimental_request_user_input.enabled=true".to_owned(),
            "-c".to_owned(),
            "suppress_unstable_features_warning=true".to_owned(),
        ],
    );
    assert!(
        args.iter().all(|arg| !arg.contains("mcp_servers.tunel")),
        "the unsupported-version path passed MCP configuration: {args:?}"
    );
}

#[test]
fn the_app_server_layers_the_tunel_server_with_process_local_config() {
    let args = app_server_args(
        std::path::Path::new("/usr/local/bin/tunel-resident"),
        true,
        None,
        std::path::Path::new("/nonexistent/config.toml"),
    );
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("mcp_servers.tunel.command=")),
        "the measured per-process Tunel MCP override is absent: {args:?}"
    );
    assert!(
        args.iter()
            .any(|arg| arg.starts_with("mcp_servers.tunel.args=")),
        "the same-binary bridge args are absent: {args:?}"
    );
    assert!(
        args.iter()
            .any(|arg| arg.contains("mcp_servers.tunel.env.TUNEL_MCP_RELAY_SOCKET=")),
        "the unit-private relay location was not passed to the bridge: {args:?}"
    );
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("sandbox=") || arg.contains("approvalPolicy=")),
        "MCP layering changed unrelated operator policy: {args:?}"
    );
}

/// A writer that keeps what was written, so a test can read the half of
/// the conversation this side sent.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<u8>>>);

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("recorder").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A session with nothing on the other end but a notebook.
pub struct TestSession {
    session: Session,
    written: Recorder,
}

impl std::ops::Deref for TestSession {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

impl TestSession {
    /// Everything this side sent, as `(method, body)`. A request or
    /// notification is named by its method; an answer to the server is
    /// named `reply`, since that is what it is.
    pub fn requests_sent(&self) -> Vec<(String, Value)> {
        let bytes = self.written.0.lock().expect("recorder").clone();
        String::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| {
                let message: Value =
                    serde_json::from_str(line).expect("each write is one JSON line");
                match message.get("method").and_then(Value::as_str) {
                    Some(method) => (
                        method.to_string(),
                        message.get("params").cloned().unwrap_or(Value::Null),
                    ),
                    None => ("reply".to_string(), message),
                }
            })
            .collect()
    }

    pub fn last_request(&self) -> (String, Value) {
        self.requests_sent().pop().expect("something was sent")
    }

    /// The trace records queued so far, taken out of the queue and leaving
    /// everything else in it.
    pub fn drain_traces(&self) -> Vec<Value> {
        self.with(|inner| {
            let mut traces = Vec::new();
            inner.outbound.retain(|msg| match msg {
                ShimToCp::Trace { record, .. } => {
                    traces.push(record.clone());
                    false
                }
                _ => true,
            });
            traces
        })
    }

    pub fn drain_messages(&self) -> Vec<ShimToCp> {
        std::iter::from_fn(|| self.take_outbound()).collect()
    }

    /// Answer the most recent request with an error, as the server would.
    pub fn on_reply_error(&self, code: i64, message: &str) {
        let id = self.with(|inner| inner.last_id.expect("something was sent"));
        self.on_incoming(Incoming::Failure {
            id: json!(id),
            code,
            message: message.to_string(),
        });
    }

    /// Answer the most recent request with a result, as the server would.
    /// The reply's own shape is the caller's business; what this settles is
    /// which request it resolves.
    pub fn on_reply_to_last(&self, result: Value) {
        let id = self.with(|inner| inner.last_id.expect("something was sent"));
        self.on_incoming(Incoming::Reply {
            id: json!(id),
            result,
        });
    }

    /// Ask what this harness offers and answer with `result`, the way the
    /// handshake asks and the way `on_reply` reads the answer.
    pub fn on_reply_to_model_list(&self, result: Value) {
        let id = self
            .request_within("model/list", json!({}), HANDSHAKE_DEADLINE)
            .expect("sent");
        self.on_incoming(Incoming::Reply {
            id: json!(id),
            result,
        });
    }

    /// Ask for a thread and answer with `result`, which is the only thing
    /// that promotes a resident.
    pub fn on_reply_to_thread_start(&self, result: Value) {
        let id = self
            .request_within("thread/start", json!({}), HANDSHAKE_DEADLINE)
            .expect("sent");
        self.on_incoming(Incoming::Reply {
            id: json!(id),
            result,
        });
    }

    /// Pick a thread back up and answer with `result`, which is the only
    /// reply that carries the history a keyboard left behind.
    pub fn on_reply_to_thread_resume(&self, result: Value) {
        let id = self
            .request_within("thread/resume", json!({}), HANDSHAKE_DEADLINE)
            .expect("sent");
        self.on_incoming(Incoming::Reply {
            id: json!(id),
            result,
        });
    }

    /// Force the active turn's owner directly, for a test that needs to
    /// start from a turn already running without replaying the
    /// notifications that would normally produce one.
    fn force_active_turn(&self, turn_id: &str, owner: TurnOwner) {
        self.with(|inner| inner.active_turn = Some((turn_id.to_string(), owner)));
    }

    /// Force a `compact` request to look already sent, so a test can jump
    /// straight to the notification that would confirm which turn it
    /// caused.
    fn force_pending_compact(&self, nonce: &str) {
        self.with(|inner| inner.compact_nonce = Some(nonce.to_string()));
    }
}

pub fn a_session() -> TestSession {
    let written = Recorder::default();
    TestSession {
        session: Session::new(Box::new(written.clone()), "tunel-abcd"),
        written,
    }
}

fn a_session_with_no_running_turn(thread: &str) -> TestSession {
    let s = a_session();
    s.on_reply_to_thread_start(json!({ "thread": { "id": thread } }));
    s.drain_messages();
    s
}

/// The records an `initialize` reply naming `user_agent` leaves behind.
fn unmeasured_notes_after_initialize(user_agent: &str) -> Vec<Value> {
    let s = a_session();
    let id = s
        .request_within("initialize", json!({}), HANDSHAKE_DEADLINE)
        .expect("sent");
    s.on_incoming(Incoming::Reply {
        id: json!(id),
        result: json!({ "userAgent": user_agent }),
    });
    s.drain_messages()
        .into_iter()
        .filter_map(|m| match m {
            ShimToCp::Trace { record, .. } => Some(record),
            _ => None,
        })
        .filter(|r| r["subtype"] == "harness_version_unmeasured")
        .collect()
}

#[test]
fn a_measured_app_server_version_is_not_reported_unmeasured() {
    for version in ["0.162.1", "0.163.0"] {
        let notes = unmeasured_notes_after_initialize(&format!("tunel/{version} (Ubuntu)"));
        assert!(notes.is_empty(), "{version} was measured: {notes:?}");
    }
}

#[test]
fn an_unseen_app_server_version_is_reported_unmeasured_once() {
    let notes = unmeasured_notes_after_initialize("tunel/0.164.0 (Ubuntu)");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["version"], "0.164.0");
}

fn a_session_with_a_running_turn(thread: &str, turn: &str) -> TestSession {
    let s = a_session_with_no_running_turn(thread);
    s.on_notification(
        "turn/started",
        json!({"threadId": thread, "turn": {"id": turn}}),
    );
    s
}

/// A session with one turn already active, its owner set directly rather
/// than through the notifications that would normally set it.
fn test_session_with_active_turn(turn_id: &str, owner: TurnOwner) -> TestSession {
    let s = a_session_with_no_running_turn("t-1");
    s.force_active_turn(turn_id, owner);
    s
}

/// A session that has already sent `thread/compact/start` and is waiting
/// to learn which turn it caused.
fn test_session_after_compact_requested() -> TestSession {
    let s = a_session_with_no_running_turn("t-1");
    s.force_pending_compact("nonce-1");
    s
}

/// One `contextCompaction` item notification, in the shape items carry:
/// `turnId` beside `item`, per `item_json` above.
fn compaction_item_json(turn_id: &str) -> Value {
    json!({ "threadId":"t-1", "turnId": turn_id, "item": { "type": "contextCompaction", "id": "comp-1" } })
}

/// One item notification's params, as the server sends them.
fn item_json(id: &str, kind: &str, status: &str) -> Value {
    json!({
        "threadId": "t-1",
        "turnId": "turn-1",
        "startedAtMs": 1,
        "item": { "type": kind, "id": id, "status": status },
    })
}

fn start_args(harness_bin: &str) -> StartArgs {
    StartArgs {
        model_id: "tunel-abcd".into(),
        dir: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        harness_bin: harness_bin.into(),
        mcp_enabled: false,
        claude_correlated_echo_acceptance_enabled: false,
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_revision: None,
    }
}

#[test]
fn fake_codex_identity_is_scoped_to_the_explicit_fake_wrapper() {
    assert_eq!(
        fake_codex_resident_key_for_test("/scratch/fake-codex-launcher.mjs", "resident-one", true,),
        Some("resident-one".into())
    );
    assert_eq!(
        fake_codex_resident_key_for_test("/home/operator/.local/bin/codex", "resident-one", true,),
        None,
        "an explicit test opt-in must never add fake identity to real Codex"
    );
    assert_eq!(
        fake_codex_resident_key_for_test("/scratch/fake-codex-launcher.mjs", "resident-one", false,),
        None,
        "the fake identity requires the debug test opt-in"
    );
}

/// A harness that runs and never says anything, which is the case the
/// handshake's deadline exists for: the protocol answers a bad line with
/// silence, so nothing in it would ever end the wait.
fn start_against_a_binary_that_never_answers() -> Vec<Value> {
    let bin = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/never-answers.sh"
    );
    let failure = start_within(
        &start_args(bin),
        Duration::from_millis(200),
        "http://127.0.0.1:9",
    )
    .err()
    .expect("a harness that never answers cannot start");
    failure
        .records
        .iter()
        .map(|record| serde_json::to_value(record).expect("encode"))
        .collect()
}

#[test]
fn the_handshake_opts_out_of_every_delta_the_installed_build_emits() {
    // The operator chose finished items only. The trace store keeps records
    // verbatim and the spool was sized for harness-sized records, not one
    // per token.
    let params = initialize_params(false);
    let opts = params["capabilities"]["optOutNotificationMethods"]
        .as_array()
        .expect("opt-outs");
    let named: Vec<&str> = opts.iter().map(|v| v.as_str().unwrap()).collect();
    for method in [
        "item/agentMessage/delta",
        "item/reasoning/textDelta",
        "item/reasoning/summaryTextDelta",
        "item/plan/delta",
        "item/commandExecution/outputDelta",
        "item/fileChange/outputDelta",
        "command/exec/outputDelta",
        "process/outputDelta",
        "item/mcpToolCall/progress",
    ] {
        assert!(
            named.contains(&method),
            "{method} would still stream: {named:?}"
        );
    }
    // `turn/started` and `turn/completed` must NOT be opted out: the active
    // turn id comes from them, and a steer fails without it.
    assert!(!named.contains(&"turn/started"));
    assert!(!named.contains(&"turn/completed"));
}

#[test]
fn the_handshake_declares_only_capabilities_this_client_can_honour() {
    // Both fields are required by the installed build's own types, and a
    // capability declared here is a request kind the server may then send —
    // one this side could only refuse, blocking whatever asked for it.
    let params = initialize_params(false);
    assert_eq!(params["capabilities"]["experimentalApi"], false);
    assert_eq!(
        initialize_params(true)["capabilities"]["experimentalApi"],
        true
    );
    assert_eq!(params["capabilities"]["requestAttestation"], false);
    assert_eq!(params["clientInfo"]["name"], "tunel");
    assert_eq!(params["clientInfo"]["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn a_command_is_traced_when_it_starts_and_again_when_it_finishes() {
    // Two records, deliberately. This is the same shape a Claude tool call
    // already has — a row for the call and a row for its result — so a
    // Codex command reads the way the operator is used to.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "item/started",
        item_json("i1", "commandExecution", "inProgress"),
    );
    // The other half of the same rule: suppressing `started` outright would
    // leave a long build showing nothing at all until it ended.
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["item"]["status"], "inProgress");
    s.on_notification(
        "item/completed",
        item_json("i1", "commandExecution", "completed"),
    );
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["item"]["status"], "completed");
}

#[test]
fn a_file_change_is_visible_before_it_finishes_too() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification("item/started", item_json("i1", "fileChange", "inProgress"));
    assert_eq!(s.drain_traces().len(), 1);
}

#[test]
fn a_reasoning_item_is_traced_when_it_starts() {
    // The phone's thinking signal: an empty reasoning item is all Codex
    // says while the model thinks, and only its start says so in time.
    // The line is the app-server's own, as measured on 0.163.0.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "item/started",
        serde_json::json!({
            "item": {"type": "reasoning", "id": "rs_1", "summary": [], "content": []},
            "threadId": "t-1",
            "turnId": "u-1",
            "startedAtMs": 1_792_512_668_298_u64,
        }),
    );
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["item"]["type"], "reasoning");
    assert_eq!(traced[0]["startedAtMs"], 1_792_512_668_298_u64);
}

#[test]
fn a_message_is_not_traced_until_it_is_finished() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "item/started",
        item_json("i2", "agentMessage", "inProgress"),
    );
    assert!(
        s.drain_traces().is_empty(),
        "a half-written message reached the trace"
    );
    s.on_notification(
        "item/completed",
        item_json("i2", "agentMessage", "completed"),
    );
    assert_eq!(
        s.drain_traces().len(),
        1,
        "the finished message never arrived"
    );
}

#[test]
fn an_item_record_reaches_the_trace_in_the_shape_the_app_reads() {
    // The app reads `item` off the record and nothing else; a record
    // wrapped in an envelope of this side's invention draws as a raw line
    // for every item a Codex resident ever produces.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "item/completed",
        item_json("i3", "agentMessage", "completed"),
    );
    let traced = s.drain_traces();
    assert_eq!(traced[0]["item"]["type"], "agentMessage");
    assert_eq!(traced[0]["item"]["id"], "i3");
    assert_eq!(traced[0]["threadId"], "t-1");
}

#[test]
fn native_raw_collaboration_is_quarantined_from_parent_trace() {
    // “the sub-agent messages still flood the main conversation. They shouldn’t.”
    // The envelope is the parent's thread, but the typed raw response item
    // is an inter-agent message, not an ordinary agentMessage.
    let s = a_session_with_no_running_turn("owner");
    s.force_active_turn("owner-turn", TurnOwner::Operator);
    s.force_pending_compact("owner-compact");
    s.on_notification("rawResponseItem/completed", json!({
        "threadId":"owner", "turnId":"owner-turn", "item":{
            "type":"agent_message", "id":"amsg-1", "author":"/root/count_to_ten",
            "recipient":"/root", "content":[{"type":"input_text","text":"1\n2\n3\n4\n5\n6\n7\n8\n9\n10"}]}}));
    assert_eq!(s.active_turn_id().as_deref(), Some("owner-turn"));
    let messages = s.drain_messages();
    assert!(
        !messages.iter().any(|m| matches!(
            m,
            ShimToCp::Trace { .. }
                | ShimToCp::TurnCompleted { .. }
                | ShimToCp::ContextUsage { .. }
                | ShimToCp::ApprovalRequested { .. }
                | ShimToCp::CompactOutcome { .. }
        )),
        "{messages:?}"
    );
    assert!(messages
        .iter()
        .any(|m| matches!(m, ShimToCp::NativeEvent { .. })));
}

#[test]
fn native_thread_affine_notifications_never_mutate_owner_state() {
    for (method, params) in [
        (
            "turn/started",
            json!({"threadId":"child", "turn":{"id":"child-turn"}}),
        ),
        (
            "turn/completed",
            json!({"threadId":"child", "turn":{"id":"owner-turn"}}),
        ),
        (
            "item/started",
            json!({"threadId":"child", "turnId":"owner-turn", "item":{"type":"commandExecution", "id":"command"}}),
        ),
        (
            "item/completed",
            json!({"threadId":"child", "turnId":"owner-turn", "item":{"type":"agentMessage", "id":"message", "text":"child only"}}),
        ),
        (
            "item/completed",
            json!({"threadId":"child", "turnId":"owner-turn", "item":{"type":"contextCompaction", "id":"compact"}}),
        ),
        (
            "thread/tokenUsage/updated",
            json!({"threadId":"child", "tokenUsage":{"last":{"totalTokens":900}, "modelContextWindow":1000}}),
        ),
        (
            "error",
            json!({"threadId":"child", "message":"child error"}),
        ),
        (
            "future/notification",
            json!({"threadId":"child", "payload":"child news"}),
        ),
    ] {
        let s = a_session_with_no_running_turn("owner");
        s.force_active_turn("owner-turn", TurnOwner::Operator);
        s.force_pending_compact("owner-compact");
        s.on_notification(method, params);
        assert_eq!(
            s.active_turn_id().as_deref(),
            Some("owner-turn"),
            "{method}"
        );
        assert_eq!(
            s.turn_owner("owner-turn"),
            Some(TurnOwner::Operator),
            "{method}"
        );
        let messages = s.drain_messages();
        assert!(
            !messages.iter().any(|message| matches!(
                message,
                ShimToCp::Trace { .. }
                    | ShimToCp::TurnCompleted { .. }
                    | ShimToCp::ContextUsage { .. }
                    | ShimToCp::CompactOutcome { .. }
                    | ShimToCp::ApprovalRequested { .. }
            )),
            "{method}: {messages:?}"
        );
        assert!(
            !messages.is_empty(),
            "foreign evidence must not be silently discarded: {method}"
        );
    }
}

#[test]
fn native_missing_thread_identity_does_not_become_owner_output() {
    for method in ["item/completed", "future/notification"] {
        let s = a_session_with_no_running_turn("owner");
        s.on_notification(
            method,
            json!({"item":{"type":"agentMessage", "id":"unscoped", "text":"unknown author"}}),
        );
        assert!(s.drain_traces().is_empty(), "{method}");
        assert!(
            !s.drain_messages().is_empty(),
            "missing identity needs explicit evidence"
        );
    }
}

#[test]
fn native_notifications_before_owner_reply_wait_for_exact_thread_identity() {
    let s = a_session();
    s.on_notification(
        "turn/started",
        json!({"threadId":"child","turn":{"id":"child-turn"}}),
    );
    s.on_notification("item/completed",json!({"threadId":"child","item":{"id":"child-item","type":"agentMessage","text":"child only"}}));
    assert!(s.drain_messages().is_empty());
    assert!(s.with(|inner| inner.active_turn.is_none()));
    s.on_reply_to_thread_start(json!({"thread":{"id":"owner"}}));
    let messages = s.drain_messages();
    assert!(!messages
        .iter()
        .any(|m| matches!(m, ShimToCp::Trace { .. } | ShimToCp::TurnCompleted { .. })));
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, ShimToCp::NativeEvent { .. }))
            .count(),
        2
    );
    assert!(s.with(|inner| inner.active_turn.is_none()));
}

#[test]
fn a_real_app_server_process_keeps_children_nested_and_unknowns_unidentified() {
    let args = start_args(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/native-codex.py"
    ));
    let mut started = start_within(&args, Duration::from_secs(3), "http://127.0.0.1:9")
        .unwrap_or_else(|_| panic!("fixture handshake failed"));
    let mut children = Vec::new();
    let mut records: BTreeMap<String, Vec<String>> = BTreeMap::new();
    while let Some(message) = started.source.next_message() {
        match message {
            ShimToCp::NativeEvent { envelope, .. } => match envelope.event {
                tunel_cp::native::NativeEventKind::Child {
                    parent,
                    state,
                    label,
                    ..
                } => children.push(format!(
                    "{} {state:?} under {} as {}",
                    envelope.native_agent_id,
                    parent.as_deref().unwrap_or("owner"),
                    label.as_deref().unwrap_or("-")
                )),
                tunel_cp::native::NativeEventKind::Record { record } => records
                    .entry(envelope.native_agent_id)
                    .or_default()
                    .push(record.to_string()),
            },
            ShimToCp::Trace { record, .. } => assert!(
                !record.to_string().contains("only"),
                "foreign content reached owner: {record}"
            ),
            ShimToCp::TurnCompleted { .. } | ShimToCp::ApprovalRequested { .. } => {
                panic!("a child's events created owner lifecycle or an approval")
            }
            _ => {}
        }
    }
    assert_eq!(started.source.wait(), 0);
    assert_eq!(
        children,
        [
            "child Running under owner as count_to_ten",
            "grandchild Running under child as inner",
            "child Completed under owner as count_to_ten",
        ]
    );
    let has = |agent: &str, text: &str| {
        records
            .get(agent)
            .is_some_and(|r| r.iter().any(|r| r.contains(text)))
    };
    assert!(has("child", "\"child only\""), "{records:?}");
    assert!(
        has("child", "1\\n2"),
        "the inter-agent message belongs to its author: {records:?}"
    );
    assert!(has("grandchild", "grandchild only"), "{records:?}");
    assert!(
        has("unidentified", "sibling only") && has("unidentified", "unverified only"),
        "{records:?}"
    );
    assert!(
        !records
            .values()
            .flatten()
            .any(|r| r.contains("status/changed")),
        "an empty status is dropped"
    );
}

#[test]
fn native_server_request_is_immediately_owner_unverified_not_parent_authored() {
    let s = a_session_with_no_running_turn("owner");
    s.set_approvals(Arc::new(super::super::approvals::CodexApprovals::new()));
    s.on_server_request(
        json!(71),
        "item/commandExecution/requestApproval",
        json!({
        "threadId":"child", "turnId":"child-turn", "itemId":"command", "command":"echo child",
        "cwd":"/work", "reason":"test request"}),
    );
    let messages = s.drain_messages();
    let cards: Vec<_> = messages
        .iter()
        .filter_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some(request),
            _ => None,
        })
        .collect();
    assert_eq!(
        cards.len(),
        1,
        "a blocking request cannot wait for ancestry"
    );
    assert!(cards[0]
        .description
        .as_deref()
        .unwrap_or("")
        .contains("Native source unverified"));
    assert!(messages
        .iter()
        .any(|m| matches!(m, ShimToCp::NativeEvent { .. })));
    assert!(!messages.iter().any(|m| matches!(m, ShimToCp::Trace { .. })));
    assert!(s.active_turn_id().is_none());
}

#[test]
fn the_resident_is_not_running_until_a_thread_exists() {
    // Measured: `configWarning` and `remoteControl/status/changed` arrive
    // before `thread/start`. Traced, they would promote a resident that has
    // no thread yet — and the session id the registry stores is what a
    // keyboard resumes.
    let s = a_session();
    s.on_notification("configWarning", json!({"summary": "x"}));
    assert!(
        !s.has_announced_session(),
        "a config warning promoted the resident"
    );
    assert!(
        !s.drain_messages()
            .iter()
            .any(|m| matches!(m, ShimToCp::SessionStarted { .. })),
        "a session was announced before there was a thread"
    );
    s.on_reply_to_thread_start(json!({"thread": {"id": "t-1"}}));
    assert!(s.has_announced_session());
}

#[test]
fn the_session_the_control_plane_is_told_about_is_the_thread_id() {
    // It is what `codex resume` is handed, so a session announced under any
    // other name sends the operator to a harness that never heard of it.
    let s = a_session();
    s.on_reply_to_thread_start(json!({"thread": {"id": "t-1", "sessionId": "s-9"}}));
    let announced = s.drain_messages();
    assert!(
        announced.iter().any(|m| matches!(m,
            ShimToCp::SessionStarted { session_id, .. } if session_id == "t-1")),
        "{announced:?}"
    );
}

#[test]
fn a_thread_reply_with_no_id_is_said_out_loud_rather_than_half_believed() {
    let s = a_session();
    s.on_reply_to_thread_start(json!({"thread": {}}));
    assert!(!s.has_announced_session());
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(traced.contains("harness_thread_unusable"), "{traced}");
}

#[test]
fn a_message_typed_mid_turn_steers_the_running_turn_and_names_which_turn() {
    // `expectedTurnId` is a required precondition on `TurnSteerParams` and
    // the request fails when it does not match the active turn. A steer
    // without it fails every time.
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::UserMessage {
        text: "actually, stop".into(),
    })
    .expect("deliver");
    let sent = s.last_request();
    assert_eq!(sent.0, "turn/steer");
    assert_eq!(sent.1["threadId"], "t-1");
    assert_eq!(sent.1["expectedTurnId"], "turn-1");
    assert_eq!(sent.1["input"][0]["text"], "actually, stop");
}

#[test]
fn codex_correlates_only_the_message_turn_rpc_success() {
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::ResidentMessage {
        message_id: "message-codex-1".into(),
        request_id: "message-codex-1".into(),
        text: "[tunel-message:message-codex-1] inspect the failure".into(),
    })
    .expect("app-server request is written");
    assert_eq!(s.last_request().0, "turn/steer");
    s.on_reply_to_last(json!({"accepted":true}));
    let outcomes = s
        .drain_messages()
        .into_iter()
        .filter_map(|message| match message {
            ShimToCp::ResidentMessageOutcome { .. } => Some(message),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        outcomes.as_slice(),
        [ShimToCp::ResidentMessageOutcome {
            message_id,
            request_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::HarnessAccepted,
            ..
        }] if message_id == "message-codex-1" && request_id == "message-codex-1"
    ));
}

#[test]
fn codex_correlated_turn_rpc_failure_refuses_without_operator_fallback() {
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::ResidentMessage {
        message_id: "message-codex-refused".into(),
        request_id: "message-codex-refused".into(),
        text: "[tunel-message:message-codex-refused] inspect the failure".into(),
    })
    .expect("app-server request is written");
    s.on_reply_error(400, "turn no longer active");
    let outcomes = s
        .drain_messages()
        .into_iter()
        .filter_map(|message| match message {
            ShimToCp::ResidentMessageOutcome { .. } => Some(message),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        outcomes.as_slice(),
        [ShimToCp::ResidentMessageOutcome {
            message_id,
            request_id,
            outcome: tunel_cp::adapter::ResidentMessageOutcome::Refused { .. },
            ..
        }] if message_id == "message-codex-refused" && request_id == "message-codex-refused"
    ));
    assert_eq!(
        s.requests_sent()
            .iter()
            .filter(|(method, _)| method == "turn/start" || method == "turn/steer")
            .count(),
        1,
        "a failed coordinator turn request is refused, never resent as operator chat"
    );
}

#[test]
fn the_active_turn_id_comes_from_the_notifications_that_announce_it() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1","turn":{"id":"turn-9"}}),
    );
    assert_eq!(s.active_turn_id(), Some("turn-9".to_string()));
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1","turn":{"id":"turn-9"}}),
    );
    assert_eq!(s.active_turn_id(), None);
}

#[test]
fn a_turn_completing_says_nothing_about_a_different_turn() {
    // Clearing on somebody else's completion would send the next message
    // as a new turn while a turn is still running.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1","turn":{"id":"turn-9"}}),
    );
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1","turn":{"id":"turn-8"}}),
    );
    assert_eq!(s.active_turn_id(), Some("turn-9".to_string()));
}

#[test]
fn a_steer_that_arrives_too_late_becomes_a_new_turn_rather_than_vanishing() {
    // The turn ended between the operator typing and the steer landing. The
    // words must still reach the model, and the trace must say which path
    // carried them.
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::UserMessage {
        text: "hello".into(),
    })
    .expect("deliver");
    s.on_reply_error(-32600, "expectedTurnId does not match the active turn");
    let sent = s.requests_sent();
    assert_eq!(sent.last().unwrap().0, "turn/start");
    assert_eq!(sent.last().unwrap().1["input"][0]["text"], "hello");
    assert_eq!(sent.last().unwrap().1["threadId"], "t-1");
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(traced.contains("steer_fell_back_to_turn_start"), "{traced}");
}

#[test]
fn a_refused_steer_takes_this_sides_belief_about_the_turn_with_it() {
    // Otherwise the next message steers the same dead turn, and the one
    // after that, each of them going nowhere until a new turn happens to
    // start.
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::UserMessage {
        text: "hello".into(),
    })
    .expect("deliver");
    s.on_reply_error(-32600, "expectedTurnId does not match the active turn");
    assert_eq!(s.active_turn_id(), None);
}

#[test]
fn a_steer_that_landed_is_not_resent_when_something_else_fails() {
    // The fallback keys on the words a steer is still carrying. A steer
    // that was answered is carrying none, so a later failure must not
    // deliver the operator's message a second time.
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::UserMessage {
        text: "hello".into(),
    })
    .expect("deliver");
    let steer = s.with(|inner| inner.last_id.expect("sent"));
    s.on_incoming(Incoming::Reply {
        id: json!(steer),
        result: json!({"turnId": "turn-1"}),
    });
    s.on_incoming(Incoming::Failure {
        id: json!(steer),
        code: -32600,
        message: "too late".into(),
    });
    assert!(
        !s.requests_sent().iter().any(|(m, _)| m == "turn/start"),
        "an answered steer was resent: {:?}",
        s.requests_sent()
    );
}

/// Reported from a phone against a live resident: every message the
/// operator sent appeared twice in the app. The control plane writes its
/// own account of what they typed, and the server then echoes the same
/// words back as a `userMessage` item, which `item/completed` traced like
/// any other item.
#[test]
fn the_operators_own_words_are_not_traced_twice() {
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::UserMessage {
        text: "hello".into(),
    })
    .expect("deliver");
    let sent = s.last_request();
    let ours = sent.1["clientUserMessageId"]
        .as_str()
        .expect("a turn names the message it carries")
        .to_string();
    s.drain_traces();

    s.on_notification(
        "item/completed",
        json!({ "threadId":"t-1", "item": { "type": "userMessage", "id": "item-1",
                          "clientId": ours, "content": [] } }),
    );
    assert!(
        s.drain_traces().is_empty(),
        "the server's echo of the operator's own message reached the trace"
    );
}

/// The other half, and the one that makes the suppression safe: a user
/// message this shim did not send is the harness injecting something into
/// its own conversation, and a hole there reads exactly like nothing
/// having happened.
#[test]
fn a_user_message_this_shim_did_not_send_is_still_traced() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "item/completed",
        json!({ "threadId":"t-1", "item": { "type": "userMessage", "id": "item-9",
                          "clientId": null, "content": [] } }),
    );
    assert_eq!(s.drain_traces().len(), 1);

    s.on_notification(
        "item/completed",
        json!({ "threadId":"t-1", "item": { "type": "userMessage", "id": "item-10",
                          "clientId": "someone-elses", "content": [] } }),
    );
    assert_eq!(s.drain_traces().len(), 1);
}

/// A steer carries the operator's words too, so it needs the same id or
/// the duplicate comes back the moment they type into a running turn.
#[test]
fn a_steer_names_the_message_it_carries_as_well() {
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.deliver(&CpToShim::UserMessage {
        text: "actually, stop".into(),
    })
    .expect("deliver");
    let sent = s.last_request();
    assert_eq!(sent.0, "turn/steer");
    let ours = sent.1["clientUserMessageId"]
        .as_str()
        .expect("a steer names the message it carries");
    s.drain_traces();
    s.on_notification(
        "item/completed",
        json!({ "item": { "type": "userMessage", "id": "item-2",
                          "clientId": ours, "content": [] } }),
    );
    assert!(s.drain_traces().is_empty());
}

#[test]
fn a_message_typed_between_turns_starts_one() {
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::UserMessage {
        text: "hello".into(),
    })
    .expect("deliver");
    let sent = s.last_request();
    assert_eq!(sent.0, "turn/start");
    assert_eq!(sent.1["threadId"], "t-1");
    assert_eq!(sent.1["input"][0]["type"], "text");
    assert_eq!(sent.1["input"][0]["text"], "hello");
    // Required on the text variant of `UserInput` rather than optional.
    assert!(sent.1["input"][0]["text_elements"].is_array(), "{}", sent.1);
}

#[test]
fn a_message_with_nowhere_to_go_is_reported_rather_than_dropped() {
    // Not reachable after a finished handshake, and traced anyway: the
    // failure it guards is words that went nowhere with nothing saying so.
    let s = a_session();
    assert!(s
        .deliver(&CpToShim::UserMessage {
            text: "hello".into()
        })
        .is_err());
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(traced.contains("message_undeliverable"), "{traced}");
}

#[test]
fn a_turn_is_given_a_deadline_no_ordinary_turn_could_exceed() {
    // It is not established whether `turn/start` replies when the turn is
    // accepted or when it finishes. Under the second reading the
    // transport's default deadline would write a timeout record into the
    // trace for every turn longer than a minute — a lie about work that is
    // proceeding normally.
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::UserMessage {
        text: "a long one".into(),
    })
    .expect("deliver");
    s.sweep(Instant::now() + Duration::from_secs(2 * 60 * 60));
    assert!(
        s.drain_traces().is_empty(),
        "a turn still running two hours in was reported as a timeout"
    );
}

#[test]
fn a_request_nobody_answers_is_accounted_for_in_the_trace() {
    // The other half of the same rule: a deadline that passes silently is
    // a resident parked with nothing anywhere saying why.
    let s = a_session();
    s.request_within("thread/start", json!({}), Duration::from_millis(1))
        .expect("sent");
    s.sweep(Instant::now() + Duration::from_secs(1));
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["subtype"], "harness_request_timed_out");
    assert_eq!(traced[0]["method"], "thread/start");
}

#[test]
fn an_answered_request_is_never_reported_as_a_timeout() {
    // `resolve` is what takes it off the outstanding map. Without that call
    // every answered request resurfaces as a timeout a minute later, and
    // the trace fills with failures for work that completed.
    let s = a_session();
    s.on_reply_to_thread_start(json!({"thread": {"id": "t-1"}}));
    s.sweep(Instant::now() + Duration::from_secs(3600));
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(!traced.contains("timed_out"), "{traced}");
}

#[test]
fn a_failed_request_says_what_failed_and_why() {
    // A `turn/start` that is refused is the operator's message never
    // reaching the model. Silence there is the failure this whole file is
    // arranged against.
    let s = a_session();
    let id = s
        .request_within("turn/start", json!({}), TURN_DEADLINE)
        .expect("sent");
    s.on_incoming(Incoming::Failure {
        id: json!(id),
        code: -32600,
        message: "no such thread".into(),
    });
    let traced = s.drain_traces();
    assert_eq!(traced[0]["subtype"], "harness_request_failed");
    assert_eq!(traced[0]["method"], "turn/start");
    assert_eq!(traced[0]["error"], "no such thread");
}

#[test]
fn bookkeeping_is_read_and_not_kept() {
    // Every one of these arrives repeatedly during an ordinary turn.
    // Traced, they would bury the transcript they are supposed to be
    // describing.
    let s = a_session();
    for method in [
        "turn/started",
        "turn/completed",
        "thread/status/changed",
        "thread/tokenUsage/updated",
        "item/autoApprovalReview/started",
        "item/autoApprovalReview/completed",
    ] {
        s.on_notification(method, json!({"turn": {"id": "turn-1"}}));
    }
    assert!(s.drain_traces().is_empty(), "bookkeeping reached the trace");
}

#[test]
fn a_method_this_build_has_never_heard_of_is_still_visible() {
    // Codex is moving, and the failure being avoided is a line that
    // quietly vanishes from a view whose whole job is to be complete.
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "somethingNewEntirely",
        json!({"threadId":"t-1","detail": "x"}),
    );
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["method"], "somethingNewEntirely");
    assert_eq!(traced[0]["params"]["detail"], "x");
}

#[test]
fn the_notifications_that_carry_news_are_traced() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "error",
        json!({"threadId":"t-1","message": "the model provider refused"}),
    );
    s.on_notification("configWarning", json!({"summary": "unknown key"}));
    s.on_notification("deprecationNotice", json!({"summary": "moving"}));
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 3, "{traced:?}");
    assert_eq!(traced[0]["method"], "error");
}

#[test]
fn a_line_the_client_cannot_read_is_surfaced_rather_than_dropped() {
    let s = a_session();
    s.on_line("<html>502 Bad Gateway</html>");
    let traced = s.drain_traces();
    assert_eq!(traced[0]["subtype"], "harness_line_unreadable");
    assert!(traced[0]["raw"].as_str().unwrap().contains("502"));
}

#[test]
fn a_server_request_nothing_can_answer_is_refused_with_its_own_id() {
    // The server is blocked on it. With no handler installed there is no
    // card, so the fifteen-minute expiry has nothing to expire and the turn
    // would wait forever.
    let s = a_session_with_no_running_turn("t-1");
    s.on_server_request(
        json!(9),
        "item/somethingNew/requestApproval",
        json!({"threadId":"t-1"}),
    );
    let sent = s.last_request();
    assert_eq!(sent.0, "reply");
    assert_eq!(sent.1["id"], json!(9));
    assert!(sent.1["error"]["message"]
        .as_str()
        .expect("a message")
        .contains("tunel"));
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(traced.contains("unknown_server_request"), "{traced}");
}

/// A handler that takes everything and remembers what it took.
struct Taker(Mutex<Vec<String>>);

impl Approvals for Taker {
    fn on_server_request(&self, _: &Session, _: &Value, method: &str, _: &Value) -> Handled {
        self.0.lock().expect("taker").push(method.to_string());
        Handled::Yes
    }
    fn on_notification(&self, _: &Session, method: &str, _: &Value) -> Handled {
        self.0.lock().expect("taker").push(method.to_string());
        Handled::Yes
    }
    fn on_decision(&self, _: &Session, id: &str, _: &Decision, _: &Value) -> Handled {
        self.0.lock().expect("taker").push(id.to_string());
        Handled::Yes
    }
}

#[test]
fn the_part_a_person_answers_is_handed_over_rather_than_decided_here() {
    // The seam this file draws: an approval is a card on a phone, and the
    // conversation must not answer it on the operator's behalf.
    let s = a_session();
    let taker = Arc::new(Taker(Mutex::new(Vec::new())));
    s.set_approvals(taker.clone());
    s.on_server_request(json!(9), "item/commandExecution/requestApproval", json!({}));
    s.on_notification("serverRequest/resolved", json!({"requestId": "r1"}));
    s.deliver(&CpToShim::ApprovalDecided {
        request_id: "r1".into(),
        decision: Decision::Allow { suggestion: None },
        input: json!({}),
    })
    .expect("deliver");
    assert_eq!(
        *taker.0.lock().expect("taker"),
        vec![
            "item/commandExecution/requestApproval".to_string(),
            "serverRequest/resolved".to_string(),
            "r1".to_string()
        ]
    );
    assert!(
        s.requests_sent().is_empty(),
        "the session answered a question that was handed over: {:?}",
        s.requests_sent()
    );
    assert!(
        s.drain_traces().is_empty(),
        "it was traced as well as handed over"
    );
}

#[test]
fn an_answer_with_no_channel_to_carry_it_is_reported() {
    // The tap happened, and the card will sit on the phone until it
    // expires. The operator is owed the news that it did not land.
    let s = a_session();
    assert!(s
        .deliver(&CpToShim::ApprovalDecided {
            request_id: "r1".into(),
            decision: Decision::Allow { suggestion: None },
            input: json!({}),
        })
        .is_err());
    let traced = serde_json::to_string(&s.drain_traces()).unwrap();
    assert!(traced.contains("approval_answer_undeliverable"), "{traced}");
}

#[test]
fn a_harness_that_never_completes_the_handshake_says_so_in_its_own_trace() {
    // The failure being avoided: a resident sitting on the activity map as
    // `starting` with nothing anywhere saying why.
    let records = start_against_a_binary_that_never_answers();
    assert!(
        records
            .iter()
            .any(|r| r["record"]["subtype"] == "harness_handshake_timeout"),
        "a silent app-server produced no explanation: {records:?}"
    );
}

#[test]
fn a_harness_that_never_completes_the_handshake_still_reports_an_exit() {
    // Without it the resident sits as `starting` forever: the trace record
    // says why, but nothing says it is over.
    let records = start_against_a_binary_that_never_answers();
    assert!(
        records.iter().any(|r| r["op"] == "exited"),
        "no exit was reported: {records:?}"
    );
}

#[test]
fn a_binary_that_cannot_be_run_at_all_is_a_different_account() {
    // Not a handshake failure: the operator has a binary name to go and
    // fix, and reporting a protocol timeout would send them looking at the
    // wrong thing.
    let failure = start_within(
        &start_args("/nonexistent/codex"),
        Duration::from_millis(50),
        "http://127.0.0.1:9",
    )
    .err()
    .expect("a binary that is not there cannot start");
    let ShimToCp::Trace { record, .. } = &failure.records[0] else {
        panic!("the first record is the account of the failure");
    };
    assert_eq!(record["subtype"], "harness_failed");
}

#[test]
fn a_thread_is_opened_where_the_resident_works() {
    let (method, params) = thread_params(std::path::Path::new("/srv/p"), None, None);
    assert_eq!(method, "thread/start");
    assert_eq!(params["cwd"], "/srv/p");
    assert!(params.get("threadId").is_none(), "{params}");
    // Nobody chose a model, so none is named and the harness reads its own
    // configuration — which is where the operator's own choice lives.
    assert!(params.get("model").is_none(), "{params}");
    assert!(params.get("excludeTurns").is_none(), "{params}");
}

#[test]
fn a_launch_names_neither_sandbox_nor_approval_policy_on_either_method() {
    // Both are read from the operator's own configuration, and a param
    // here would silently beat it — which is how a resident launched from
    // the phone came to be confined more tightly than the same repository
    // is at the keyboard. Asserted on `thread/resume` as well, because a
    // pick-up that re-imposed an override would move a live session's
    // policy underneath it.
    // Asserted with a chosen model as well as without one: the model is
    // the one param this file was later given a reason to send, and the
    // reason does not extend to the other two.
    for resume in [None, Some("t-7")] {
        for model in [None, Some("gpt-5.6-terra")] {
            let (method, params) = thread_params(std::path::Path::new("/srv/p"), resume, model);
            assert!(
                params.get("sandbox").is_none(),
                "{method} names a sandbox: {params}"
            );
            assert!(
                params.get("approvalPolicy").is_none(),
                "{method} names an approval policy: {params}"
            );
        }
    }
}

mod history;
mod model;
mod replay;
mod steering_compact;
mod token_usage;
