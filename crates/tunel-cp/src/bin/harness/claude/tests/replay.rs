use super::*;

// ---------- the replay matrix: captured stdout through the real Source ----------
//
// Each fixture is Claude Code's own stdout for one captured case
// (`tests/fixtures/subagents/claude/`). Unsuffixed names were captured on
// 2.1.296 and `-2.1.304` names on 2.1.304. Both are kept, because stored
// records were written by the older version. The expected children are
// derived from the same records by a separate, simpler parser than the
// shim's, so the test does not compare the shim's code with itself.

fn fixture(name: &str) -> Vec<serde_json::Value> {
    let path = format!(
        "{}/tests/fixtures/subagents/claude/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Each agent task the records report, with its parent (`None` for the
/// owner) and its last final status, if any.
fn stated(records: &[serde_json::Value]) -> BTreeMap<String, (Option<String>, Option<String>)> {
    let mut by_call = BTreeMap::new();
    for r in records {
        for b in r["message"]["content"].as_array().into_iter().flatten() {
            if b["type"] == "tool_use" && b["name"] == "Agent" {
                by_call.insert(
                    b["id"].as_str().unwrap().to_owned(),
                    r["agent_id"].as_str().map(str::to_owned),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    for r in records {
        if r["subtype"] == "task_started" && r["task_type"] == "local_agent" {
            let parent = by_call
                .get(r["tool_use_id"].as_str().unwrap())
                .cloned()
                .flatten();
            // A second start is a follow-up: running again under the same parent.
            out.entry(r["task_id"].as_str().unwrap().to_owned())
                .and_modify(|entry: &mut (Option<String>, Option<String>)| entry.1 = None)
                .or_insert((parent, None));
        }
        if r["subtype"] == "task_updated" {
            if let Some(entry) = out.get_mut(r["task_id"].as_str().unwrap()) {
                entry.1 = r["patch"]["status"].as_str().map(str::to_owned);
            }
        }
    }
    out
}

struct Replayed {
    traced: Vec<serde_json::Value>,
    children: BTreeMap<String, (Option<String>, String)>,
    records: BTreeMap<String, usize>,
    /// Every record routed to a native channel, with that channel.
    native: Vec<(String, serde_json::Value)>,
}

fn replay(records: &[serde_json::Value]) -> Replayed {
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
    for r in records {
        source.classify(&r.to_string());
    }
    let mut out = Replayed {
        traced: Vec::new(),
        children: BTreeMap::new(),
        records: BTreeMap::new(),
        native: Vec::new(),
    };
    for m in source.queue.drain(..) {
        match m {
            ShimToCp::Trace { record, .. } => out.traced.push(record),
            ShimToCp::NativeEvent { envelope, .. } => match envelope.event {
                tunel_cp::native::NativeEventKind::Child { parent, state, .. } => {
                    out.children
                        .insert(envelope.native_agent_id, (parent, format!("{state:?}")));
                }
                tunel_cp::native::NativeEventKind::Record { record } => {
                    *out.records
                        .entry(envelope.native_agent_id.clone())
                        .or_default() += 1;
                    out.native.push((envelope.native_agent_id, record));
                }
            },
            _ => {}
        }
    }
    out
}

/// Text only a child wrote, which must never reach the owner. Text the owner
/// also wrote, such as its own prompt to the child, belongs in the owner's
/// conversation and is excluded.
fn child_words(records: &[serde_json::Value]) -> Vec<String> {
    let owner_text: String = records
        .iter()
        .filter(|r| {
            r["agent_id"].as_str().is_none_or(str::is_empty)
                && r["parent_tool_use_id"].as_str().is_none_or(str::is_empty)
                && r["type"] != "system"
        })
        .map(|r| r.to_string())
        .collect();
    records
        .iter()
        .filter(|r| r["agent_id"].as_str().is_some_and(|a| !a.is_empty()))
        .flat_map(|r| {
            r["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|b| b["text"].as_str().map(str::to_owned))
        .filter(|t| {
            let escaped = serde_json::to_string(t).unwrap();
            t.len() > 8 && !owner_text.contains(&escaped[1..escaped.len() - 1])
        })
        .collect()
}

/// The calls the owner itself made: `tool_use` blocks on lines carrying
/// no `agent_id`.
fn owner_calls(records: &[serde_json::Value]) -> Vec<String> {
    records
        .iter()
        .filter(|r| r["agent_id"].as_str().is_none_or(str::is_empty))
        .flat_map(|r| {
            r["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| b["id"].as_str().map(str::to_owned))
        .collect()
}

fn assert_kept_apart(name: &str, records: &[serde_json::Value], r: &Replayed) {
    let owner_calls = owner_calls(records);
    for record in &r.traced {
        // A heartbeat names the call it reports on, and one for a call the
        // owner made is the owner's record.
        let owners_heartbeat = record["type"] == "tool_progress"
            && record["parent_tool_use_id"]
                .as_str()
                .is_some_and(|call| owner_calls.iter().any(|c| c == call));
        assert!(
            record["agent_id"].as_str().is_none_or(str::is_empty)
                && (owners_heartbeat
                    || record["parent_tool_use_id"]
                        .as_str()
                        .is_none_or(str::is_empty)),
            "{name}: a child record reached the owner: {record}"
        );
        let text = record.to_string();
        for words in child_words(records) {
            assert!(
                !text.contains(&words),
                "{name}: child words {words:?} reached the owner"
            );
        }
    }
}

fn state_word(status: Option<&str>) -> &'static str {
    match status {
        Some("completed") => "Completed",
        Some("failed") => "Failed",
        Some("killed" | "stopped" | "cancelled") => "Cancelled",
        _ => "Running",
    }
}

const CLAUDE_CASES: [&str; 15] = [
    "sequential-background",
    "concurrent-siblings",
    "nested-grandchild",
    "failing-child",
    "foreground-child",
    "sequential-background-noforward",
    "followup-before-restart",
    "sequential-background-2.1.304",
    "concurrent-siblings-2.1.304",
    "nested-grandchild-2.1.304",
    "failing-child-2.1.304",
    "foreground-child-2.1.304",
    "sequential-background-noforward-2.1.304",
    "followup-before-restart-2.1.304",
    "tool-progress-child",
];

/// Captured cases with no child, which the child-keying test cannot use.
const OWNER_ONLY_CASES: [&str; 1] = ["tool-progress-owner"];

// An owner's long tool calls drew an unidentified sub-agent row. The owner's Bash
// heartbeats must be routed to the owner's conversation, exactly as many as the fixture
// contains. Heartbeats captured while a child runs must be routed to that child's
// channel. Neither fixture may produce a record on the unidentified row.
#[test]
fn a_captured_heartbeat_lands_with_whoever_made_the_call() {
    let progress = |records: &[serde_json::Value]| -> Vec<serde_json::Value> {
        records
            .iter()
            .filter(|r| r["type"] == "tool_progress")
            .cloned()
            .collect()
    };
    let owner = fixture("tool-progress-owner");
    let r = replay(&owner);
    assert_eq!(
        r.records.get(tunel_cp::native::UNIDENTIFIED_AGENT),
        None,
        "owner: {:?}",
        r.records
    );
    assert_eq!(
        progress(&owner).len(),
        2,
        "the fixture holds two heartbeats"
    );
    assert_eq!(progress(&r.traced), progress(&owner), "owner's heartbeats");
    assert_kept_apart("tool-progress-owner", &owner, &r);

    let child = fixture("tool-progress-child");
    let r = replay(&child);
    assert_eq!(
        r.records.get(tunel_cp::native::UNIDENTIFIED_AGENT),
        None,
        "child: {:?}",
        r.records
    );
    let task = child
        .iter()
        .find(|r| r["subtype"] == "task_started" && r["task_type"] == "local_agent")
        .and_then(|r| r["task_id"].as_str())
        .unwrap();
    let on_child: Vec<_> = r
        .native
        .iter()
        .filter(|(agent, record)| agent == task && record["type"] == "tool_progress")
        .map(|(_, record)| record.clone())
        .collect();
    assert_eq!(
        progress(&child).len(),
        2,
        "the fixture holds two heartbeats"
    );
    assert_eq!(on_child, progress(&child), "the child's channel");
    assert!(
        progress(&r.traced).is_empty(),
        "a heartbeat reached the owner's conversation"
    );
}

#[test]
fn every_captured_case_keys_each_child_where_the_harness_said_and_nothing_reaches_the_owner() {
    for name in CLAUDE_CASES {
        let records = fixture(name);
        let expected = stated(&records);
        assert!(!expected.is_empty(), "{name}: the fixture holds no child");
        let r = replay(&records);
        assert_kept_apart(name, &records, &r);
        for (task, (parent, status)) in &expected {
            let (got_parent, got_state) = r
                .children
                .get(task)
                .unwrap_or_else(|| panic!("{name}: no row for {task}"));
            assert_eq!(got_parent, parent, "{name}: {task} under the wrong parent");
            assert_eq!(
                got_state,
                state_word(status.as_deref()),
                "{name}: {task} state"
            );
        }
        assert_eq!(
            r.children.len(),
            expected.len(),
            "{name}: a child the harness never stated"
        );
        assert!(
            !r.records.contains_key(tunel_cp::native::UNIDENTIFIED_AGENT),
            "{name}: a clean capture produced unidentified records: {:?}",
            r.records
        );
    }
}

#[test]
fn a_nested_grandchild_is_keyed_under_its_parent_child() {
    for name in ["nested-grandchild", "nested-grandchild-2.1.304"] {
        let r = replay(&fixture(name));
        assert!(
            r.children.values().any(|(parent, _)| parent.is_some()),
            "{name}: {:?}",
            r.children
        );
    }
}

#[test]
fn after_a_restart_claude_restates_no_child_and_the_owner_reply_stays_the_owners() {
    for name in ["after-restart", "after-restart-2.1.304"] {
        let records = fixture(name);
        let r = replay(&records);
        assert!(
            r.children.is_empty() && r.records.is_empty(),
            "{name}: {:?} {:?}",
            r.children,
            r.records
        );
        assert!(r.traced.iter().any(|t| t["type"] == "result"), "{name}");
    }
}

#[test]
fn an_added_field_changes_nothing() {
    for name in CLAUDE_CASES.into_iter().chain(OWNER_ONLY_CASES) {
        let records = fixture(name);
        let mut widened = records.clone();
        for r in &mut widened {
            r["tunel_future_field"] = serde_json::json!({"x": 1});
        }
        let (a, b) = (replay(&records), replay(&widened));
        assert_eq!(a.children, b.children, "{name}");
        assert_eq!(a.records, b.records, "{name}");
    }
}

#[test]
fn a_removed_field_degrades_to_the_unidentified_never_to_the_owner() {
    for name in CLAUDE_CASES.into_iter().chain(OWNER_ONLY_CASES) {
        let records = fixture(name);
        for field in [
            "agent_id",
            "spawn_depth",
            "task_type",
            "tool_use_id",
            "parent_tool_use_id",
        ] {
            let mut narrowed = records.clone();
            for r in &mut narrowed {
                if let Some(object) = r.as_object_mut() {
                    object.remove(field);
                }
            }
            let r = replay(&narrowed);
            // Removing `agent_id` or `parent_tool_use_id` removes a mark that
            // identifies a child's line. Those two removals are the only
            // cases in which the owner may receive a child's line.
            if field != "agent_id" && field != "parent_tool_use_id" {
                assert_kept_apart(&format!("{name} without {field}"), &records, &r);
            }
        }
    }
}

#[test]
fn a_line_seen_before_its_child_starts_is_unidentified_not_the_owners() {
    for name in CLAUDE_CASES {
        let mut records = fixture(name);
        let Some(start) = records
            .iter()
            .position(|r| r["subtype"] == "task_started" && r["task_type"] == "local_agent")
        else {
            continue;
        };
        let task = records[start]["task_id"].clone();
        let Some(first_line) = records.iter().position(|r| r["agent_id"] == task) else {
            continue;
        };
        let line = records.remove(first_line);
        records.insert(start, line);
        let r = replay(&records);
        assert_kept_apart(&format!("{name} reordered"), &records, &r);
        assert!(
            r.records
                .get(tunel_cp::native::UNIDENTIFIED_AGENT)
                .is_some_and(|n| *n >= 1),
            "{name}"
        );
    }
}
