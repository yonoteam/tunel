use super::*;

// ---------- heartbeats: `tool_progress` belongs to whoever made the call ----------
//
// An owner's long tool calls drew an unidentified sub-agent row on the phone. Claude Code
// 2.1.304 sends a `tool_progress` heartbeat every 30 s of a long call, naming the call in
// `parent_tool_use_id` and carrying no `agent_id` (measured 27 October 2026). Each test
// checks whether the record is routed to the owner's conversation (`route` returns
// `None`), a child, or the unidentified row.

fn heartbeat(call: &str, n: u64) -> serde_json::Value {
    serde_json::json!({"type":"tool_progress","tool_use_id":format!("{call}-heartbeat-{n}"),
        "tool_name":"Bash","parent_tool_use_id":call,"elapsed_time_seconds":30 * (n + 1),
        "heartbeat":true,"session_id":"S","uuid":format!("u{n}")})
}
fn owner_line(blocks: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"type":"assistant","parent_tool_use_id":null,"session_id":"S",
        "message":{"role":"assistant","content":blocks}})
}
fn child_line(agent: Option<&str>, call: &str, blocks: serde_json::Value) -> serde_json::Value {
    let mut r = serde_json::json!({"type":"assistant","parent_tool_use_id":call,"session_id":"S",
        "message":{"role":"assistant","content":blocks}});
    if let Some(agent) = agent {
        r["agent_id"] = serde_json::json!(agent);
    }
    r
}
fn agent_started(task: &str, call: &str) -> serde_json::Value {
    serde_json::json!({"type":"system","subtype":"task_started","task_id":task,
        "tool_use_id":call,"description":"hb-child","subagent_type":"general-purpose",
        "spawn_depth":1,"task_type":"local_agent","session_id":"S"})
}
/// The channel `record` is routed to: `None` for the owner's conversation,
/// otherwise the native agent id of every event produced from it.
fn channel(c: &mut children::Children, record: &serde_json::Value) -> Option<Vec<String>> {
    c.route("owner", record).map(|out| {
        out.iter()
            .map(|m| match m {
                ShimToCp::NativeEvent { envelope, .. } => envelope.native_agent_id.clone(),
                other => panic!("not a native event: {other:?}"),
            })
            .collect()
    })
}
/// The owner made `Agent` call `toolu_A`, which started child `kid`.
fn with_one_child() -> children::Children {
    let mut c = children::Children::default();
    c.session = "S".into();
    let call = owner_line(serde_json::json!([{"type":"tool_use","id":"toolu_A","name":"Agent"}]));
    assert_eq!(channel(&mut c, &call), None);
    assert_eq!(
        channel(&mut c, &agent_started("kid", "toolu_A")),
        Some(vec!["kid".into(), "kid".into()])
    );
    c
}

#[test]
fn an_owner_bash_heartbeat_is_the_owners_record() {
    // An owner's long tool calls drew an unidentified sub-agent row. Heartbeats for the
    // owner's Bash call must remain in the owner's conversation.
    let mut c = with_one_child();
    let bash = owner_line(serde_json::json!([{"type":"tool_use","id":"toolu_012z","name":"Bash"}]));
    assert_eq!(channel(&mut c, &bash), None);
    for n in 0..2 {
        assert_eq!(
            channel(&mut c, &heartbeat("toolu_012z", n)),
            None,
            "heartbeat {n} must stay in the owner's conversation"
        );
    }
}

#[test]
fn a_childs_bash_heartbeat_goes_to_that_child() {
    // An owner's long tool calls drew an unidentified sub-agent row. Heartbeats for a
    // child's Bash call must be routed to that child.
    // On 2.1.304 a child's own Bash call produced no heartbeat. This test
    // pins where one would be routed if a later version sends it.
    let mut c = with_one_child();
    let bash = child_line(
        Some("kid"),
        "toolu_A",
        serde_json::json!([{"type":"tool_use","id":"toolu_KB","name":"Bash"}]),
    );
    assert_eq!(channel(&mut c, &bash), Some(vec!["kid".into()]));
    assert_eq!(
        channel(&mut c, &heartbeat("toolu_KB", 0)),
        Some(vec!["kid".into()])
    );
}

#[test]
fn a_heartbeat_naming_no_known_call_is_unidentified() {
    // An owner's long tool calls drew an unidentified sub-agent row. A heartbeat naming
    // an unknown call must still be routed to the unidentified row.
    let mut c = with_one_child();
    assert_eq!(
        channel(&mut c, &heartbeat("toolu_never_seen", 0)),
        Some(vec![tunel_cp::native::UNIDENTIFIED_AGENT.into()])
    );
}

#[test]
fn agent_id_and_call_disagreeing_stays_unidentified() {
    // An owner's long tool calls drew an unidentified sub-agent row. Conflicting agent
    // and call identities must still be routed to the unidentified row.
    let mut c = with_one_child();
    let call = owner_line(serde_json::json!([{"type":"tool_use","id":"toolu_B","name":"Agent"}]));
    channel(&mut c, &call);
    channel(&mut c, &agent_started("other", "toolu_B"));
    let line = child_line(Some("kid"), "toolu_B", serde_json::json!([]));
    assert_eq!(
        channel(&mut c, &line),
        Some(vec![tunel_cp::native::UNIDENTIFIED_AGENT.into()])
    );
}

#[test]
fn an_unknown_agent_id_over_a_known_call_is_unidentified() {
    // An owner's long tool calls drew an unidentified sub-agent row. An unknown
    // `agent_id` must prevent routing to the owner even when the call is known.
    // A line naming no known child over the owner's own call goes to the
    // unidentified row, never to the owner's conversation.
    let mut c = with_one_child();
    let bash = owner_line(serde_json::json!([{"type":"tool_use","id":"toolu_012z","name":"Bash"}]));
    channel(&mut c, &bash);
    let mut line = heartbeat("toolu_012z", 0);
    line["agent_id"] = serde_json::json!("zz");
    assert_eq!(
        channel(&mut c, &line),
        Some(vec![tunel_cp::native::UNIDENTIFIED_AGENT.into()])
    );
}

#[test]
fn a_childs_record_without_agent_id_under_the_owners_agent_call_goes_to_the_child() {
    // An owner's long tool calls drew an unidentified sub-agent row. A heartbeat for an
    // `Agent` call must be routed to the child that call started.
    // The measured heartbeat that arrives while a child runs names the
    // owner's `Agent` call and has no `agent_id`. The owner made that call,
    // but the call started the child, so the heartbeat is the child's: the
    // call-to-agent link takes precedence over the call's maker.
    let mut c = with_one_child();
    let mut line = heartbeat("toolu_A", 0);
    line["tool_name"] = serde_json::json!("Agent");
    assert_eq!(channel(&mut c, &line), Some(vec!["kid".into()]));
}

#[test]
fn only_tool_use_blocks_register_calls() {
    // An owner's long tool calls drew an unidentified sub-agent row. A heartbeat must not
    // register its own `tool_use_id` as a new call.
    // A record naming a heartbeat's own `tool_use_id` as its call is
    // unidentified, because a heartbeat makes no call.
    let mut c = with_one_child();
    let bash = owner_line(serde_json::json!([{"type":"tool_use","id":"toolu_012z","name":"Bash"}]));
    channel(&mut c, &bash);
    let mut beats = vec![heartbeat("toolu_012z", 0), heartbeat("toolu_A", 0)];
    beats[1]["tool_name"] = serde_json::json!("Agent");
    for beat in &beats {
        channel(&mut c, beat);
    }
    for beat in &beats {
        let named = beat["tool_use_id"].as_str().unwrap();
        assert_eq!(
            channel(&mut c, &heartbeat(named, 0)),
            Some(vec![tunel_cp::native::UNIDENTIFIED_AGENT.into()]),
            "{named} was taken for a call"
        );
    }
}
