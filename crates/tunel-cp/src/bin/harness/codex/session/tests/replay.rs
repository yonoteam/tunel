//! The replay matrix: captured app-server events run through the real `Session`.

use super::*;
//
// Each fixture in `tests/fixtures/subagents/codex/` holds the notifications
// Codex emitted for one sub-agent scenario. Unsuffixed names were captured on
// 0.162.1, `-0.163.0` names on 0.163.0 and `-0.172.0` names on 0.172.0. All
// are kept because stored records were written by the older versions. The
// capture `large-child` is a
// 0.163.0 child whose edits and command output exceed the frame size, cut to
// the records these tests use. The expected children are computed from the
// same records by `announced`, a simpler reading independent of the shim's.

fn codex_fixture(name: &str) -> Vec<Value> {
    let path = format!(
        "{}/tests/fixtures/subagents/codex/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn owner_thread(records: &[Value]) -> String {
    records
        .iter()
        .find(|r| r["method"] == "thread/started")
        .and_then(|r| r["params"]["thread"]["id"].as_str())
        .expect("the capture names its thread")
        .to_owned()
}

/// Returns the state of the daemon's row for a child after `reported`
/// arrives. The first report creates the row, with `Discovered` stored as
/// `Running` as `bind_child` does. A `Discovered` report leaves an existing row
/// unchanged, `Running` reopens a settled row, and a settling or `Unknown`
/// report applies only to an unsettled row. Both `announced` and the replay
/// fold their states through this function, so the test compares final rows
/// rather than the last message emitted.
fn row_after(current: Option<&str>, reported: &str) -> String {
    let Some(current) = current else {
        return if reported == "Discovered" {
            "Running"
        } else {
            reported
        }
        .into();
    };
    let settled = matches!(
        current,
        "Completed" | "Cancelled" | "Failed" | "Detached" | "Unknown"
    );
    match reported {
        "Running" => "Running".into(),
        "Completed" | "Cancelled" | "Failed" | "Unknown" if !settled => reported.into(),
        _ => current.into(),
    }
}

/// Maps each announced child to its spawner (`None` for the owner) and the
/// state its row ends in. The reading uses the owner's or a parent's
/// `subAgentActivity` items, and an announced child's own turn and
/// `notLoaded` status events.
fn announced(records: &[Value], owner: &str) -> BTreeMap<String, (Option<String>, String)> {
    let mut out: BTreeMap<String, (Option<String>, String)> = BTreeMap::new();
    for r in records {
        let item = &r["params"]["item"];
        let (child, spawner, reported) = if matches!(
            r["method"].as_str(),
            Some("item/started" | "item/completed")
        ) && item["type"] == "subAgentActivity"
        {
            let spawner = r["params"]["threadId"]
                .as_str()
                .filter(|t| *t != owner)
                .map(str::to_owned);
            let reported = match item["kind"].as_str() {
                Some("started") => "Running",
                Some("completed") => "Completed",
                Some("interrupted") => "Cancelled",
                _ => "Discovered",
            };
            (
                item["agentThreadId"].as_str().unwrap().to_owned(),
                spawner,
                reported,
            )
        } else {
            let Some(thread) = r["params"]["threadId"].as_str() else {
                continue;
            };
            let reported = match r["method"].as_str() {
                Some("turn/started") => "Running",
                Some("turn/completed") => match r["params"]["turn"]["status"].as_str() {
                    Some("completed") => "Completed",
                    Some("interrupted") => "Cancelled",
                    Some("failed") => "Failed",
                    _ => "Unknown",
                },
                Some("thread/status/changed") if r["params"]["status"]["type"] == "notLoaded" => {
                    "Unknown"
                }
                _ => continue,
            };
            // Events from a thread not yet announced have no row to update.
            if !out.contains_key(thread) {
                continue;
            }
            (thread.to_owned(), None, reported)
        };
        let entry = out.entry(child).or_insert((spawner, String::new()));
        entry.1 = row_after((!entry.1.is_empty()).then_some(entry.1.as_str()), reported);
    }
    out
}

struct CodexReplay {
    traced: Vec<Value>,
    children: BTreeMap<String, (Option<String>, String)>,
    records: BTreeMap<String, usize>,
}

fn codex_replay(records: &[Value], owner: &str) -> CodexReplay {
    let s = a_session_with_no_running_turn(owner);
    for r in records {
        let method = r["method"].as_str().unwrap();
        if r.get("id").is_some() {
            s.on_server_request(r["id"].clone(), method, r["params"].clone());
        } else {
            s.on_notification(method, r["params"].clone());
        }
    }
    let mut out = CodexReplay {
        traced: Vec::new(),
        children: BTreeMap::new(),
        records: BTreeMap::new(),
    };
    for m in s.drain_messages() {
        match m {
            ShimToCp::Trace { record, .. } => out.traced.push(record),
            ShimToCp::NativeEvent { envelope, .. } => match envelope.event {
                tunel_cp::native::NativeEventKind::Child { parent, state, .. } => {
                    let reported = format!("{state:?}");
                    let row = row_after(
                        out.children
                            .get(&envelope.native_agent_id)
                            .map(|(_, state)| state.as_str()),
                        &reported,
                    );
                    out.children.insert(envelope.native_agent_id, (parent, row));
                }
                tunel_cp::native::NativeEventKind::Record { .. } => {
                    *out.records.entry(envelope.native_agent_id).or_default() += 1;
                }
            },
            _ => {}
        }
    }
    out
}

fn codex_child_records(records: &[Value], owner: &str) -> Vec<(String, Value)> {
    let s = a_session_with_no_running_turn(owner);
    for r in records {
        let method = r["method"].as_str().unwrap();
        if r.get("id").is_some() {
            s.on_server_request(r["id"].clone(), method, r["params"].clone());
        } else {
            s.on_notification(method, r["params"].clone());
        }
    }
    s.drain_messages()
        .into_iter()
        .filter_map(|m| match m {
            ShimToCp::NativeEvent { envelope, .. } => match envelope.event {
                tunel_cp::native::NativeEventKind::Record { record } => {
                    Some((envelope.native_agent_id, record))
                }
                tunel_cp::native::NativeEventKind::Child { .. } => None,
            },
            _ => None,
        })
        .collect()
}

/// Returns item text that appears only on child threads, longer than 8 bytes
/// and absent from the owner's records. None of it may reach the owner's
/// trace.
fn codex_child_words(records: &[Value], owner: &str) -> Vec<String> {
    let owner_text: String = records
        .iter()
        .filter(|r| r["params"]["threadId"].as_str() == Some(owner))
        .map(|r| r.to_string())
        .collect();
    records
        .iter()
        .filter(|r| r["params"]["threadId"].as_str().is_some_and(|t| t != owner))
        .filter_map(|r| r["params"]["item"]["text"].as_str().map(str::to_owned))
        .filter(|t| {
            let escaped = serde_json::to_string(t).unwrap();
            t.len() > 8 && !owner_text.contains(&escaped[1..escaped.len() - 1])
        })
        .collect()
}

fn assert_codex_kept_apart(name: &str, records: &[Value], owner: &str, r: &CodexReplay) {
    for record in &r.traced {
        let thread = record["threadId"]
            .as_str()
            .or(record["params"]["threadId"].as_str());
        assert!(
            thread.is_none_or(|t| t == owner),
            "{name}: a child's record reached the owner: {record}"
        );
        let text = record.to_string();
        for words in codex_child_words(records, owner) {
            assert!(
                !text.contains(&words),
                "{name}: child words {words:?} reached the owner"
            );
        }
    }
}

const CODEX_CASES: [&str; 22] = [
    "sequential-background",
    "concurrent-siblings",
    "nested-grandchild",
    "failing-child",
    "foreground-child",
    "closed-child",
    "followup-before-restart",
    "sequential-background-0.163.0",
    "concurrent-siblings-0.163.0",
    "nested-grandchild-0.163.0",
    "failing-child-0.163.0",
    "foreground-child-0.163.0",
    "closed-child-0.163.0",
    "followup-before-restart-0.163.0",
    "large-child",
    "complete-0.172.0",
    "parent-interrupt-0.172.0",
    "interrupt-agent-0.172.0",
    "followup-completed-0.172.0",
    "followup-interrupted-0.172.0",
    "followup-unloaded-0.172.0",
    "evict-0.172.0",
];

/// The final row state of each child, in thread-id order, measured on
/// 0.172.0 (30 November 2026) and checked against the capture summaries.
const ENDINGS_0_172: &[(&str, &[&str])] = &[
    ("complete-0.172.0", &["Completed"]),
    ("parent-interrupt-0.172.0", &["Completed"]),
    ("interrupt-agent-0.172.0", &["Cancelled"]),
    ("followup-completed-0.172.0", &["Completed"]),
    ("followup-interrupted-0.172.0", &["Completed"]),
    (
        "followup-unloaded-0.172.0",
        &["Completed", "Completed", "Completed", "Completed"],
    ),
    (
        "evict-0.172.0",
        &["Completed", "Completed", "Completed", "Completed"],
    ),
];

#[test]
fn codex_0_172_endings_settle_each_child_row_as_measured() {
    for (name, expected) in ENDINGS_0_172 {
        let records = codex_fixture(name);
        let owner = owner_thread(&records);
        let r = codex_replay(&records, &owner);
        let states: Vec<&str> = r.children.values().map(|(_, s)| s.as_str()).collect();
        assert_eq!(&states, expected, "{name}");
    }
}

#[test]
fn every_captured_codex_case_keys_each_child_where_the_harness_said_and_nothing_reaches_the_owner()
{
    for name in CODEX_CASES {
        let records = codex_fixture(name);
        let owner = owner_thread(&records);
        let expected = announced(&records, &owner);
        let r = codex_replay(&records, &owner);
        assert_codex_kept_apart(name, &records, &owner, &r);
        assert_eq!(r.children, expected, "{name}");
        assert!(
            !r.records.contains_key(tunel_cp::native::UNIDENTIFIED_AGENT),
            "{name}: a clean capture produced unidentified records: {:?}",
            r.records
        );
        for child in expected.keys() {
            assert!(
                r.records.get(child).is_some_and(|n| *n > 0),
                "{name}: {child} has no conversation"
            );
        }
    }
    // In the failing-child captures no child starts: the model the parent
    // named does not exist, and Codex reports that on the parent's thread.
    for name in ["failing-child", "failing-child-0.163.0"] {
        assert!(
            announced(&codex_fixture(name), &owner_thread(&codex_fixture(name))).is_empty(),
            "{name}"
        );
    }
}

#[test]
fn an_added_codex_field_changes_nothing() {
    for name in CODEX_CASES {
        let records = codex_fixture(name);
        let owner = owner_thread(&records);
        let mut widened = records.clone();
        for r in &mut widened {
            r["params"]["tunelFutureField"] = json!(1);
            if r["params"]["item"].is_object() {
                r["params"]["item"]["tunelFutureField"] = json!(1);
            }
        }
        let (a, b) = (
            codex_replay(&records, &owner),
            codex_replay(&widened, &owner),
        );
        assert_eq!(a.children, b.children, "{name}");
        assert_eq!(a.records, b.records, "{name}");
    }
}

#[test]
fn a_removed_codex_field_degrades_to_the_unidentified_never_to_the_owner() {
    for name in CODEX_CASES {
        let records = codex_fixture(name);
        let owner = owner_thread(&records);
        for field in ["agentThreadId", "agentPath", "kind"] {
            let mut narrowed = records.clone();
            for r in &mut narrowed {
                if let Some(item) = r["params"]["item"].as_object_mut() {
                    item.remove(field);
                }
            }
            let r = codex_replay(&narrowed, &owner);
            assert_codex_kept_apart(&format!("{name} without {field}"), &records, &owner, &r);
        }
    }
}

#[test]
fn a_child_event_seen_before_its_announcement_is_unidentified_not_the_owners() {
    for name in CODEX_CASES {
        let mut records = codex_fixture(name);
        let owner = owner_thread(&records);
        let Some(start) = records
            .iter()
            .position(|r| r["params"]["item"]["type"] == "subAgentActivity")
        else {
            continue;
        };
        let child = records[start]["params"]["item"]["agentThreadId"].clone();
        let Some(first) = records
            .iter()
            .position(|r| r["params"]["threadId"] == child && r["method"] == "item/completed")
        else {
            continue;
        };
        let event = records.remove(first);
        records.insert(start, event);
        let r = codex_replay(&records, &owner);
        assert_codex_kept_apart(&format!("{name} reordered"), &records, &owner, &r);
        assert!(
            r.records
                .get(tunel_cp::native::UNIDENTIFIED_AGENT)
                .is_some_and(|n| *n >= 1),
            "{name}"
        );
    }
}

const LARGE_CHILD: &str = "large-child";

fn notification_thread(r: &Value) -> Option<&str> {
    r["params"]["threadId"].as_str()
}

#[test]
fn a_codex_child_turn_diff_is_never_forwarded() {
    let records = codex_fixture(LARGE_CHILD);
    let owner = owner_thread(&records);
    assert!(
        records.iter().any(|r| r["method"] == "turn/diff/updated"
            && notification_thread(r).is_some_and(|t| t != owner)),
        "the capture holds a child's turn diff"
    );
    for (agent, record) in codex_child_records(&records, &owner) {
        assert_ne!(
            record["method"], "turn/diff/updated",
            "a turn diff reached {agent}"
        );
    }
}

#[test]
fn every_codex_child_edit_and_command_reaches_its_conversation_whole() {
    let records = codex_fixture(LARGE_CHILD);
    let owner = owner_thread(&records);
    let collected = codex_child_records(&records, &owner);
    let mut checked = 0;
    let mut largest = 0;
    for r in &records {
        let Some(child) = notification_thread(r).filter(|t| *t != owner) else {
            continue;
        };
        if !matches!(
            r["method"].as_str(),
            Some("item/started" | "item/completed")
        ) || !matches!(
            r["params"]["item"]["type"].as_str(),
            Some("commandExecution" | "fileChange")
        ) {
            continue;
        }
        let matching = collected
            .iter()
            .filter(|(agent, record)| agent == child && *record == r["params"])
            .count();
        assert_eq!(
            matching, 1,
            "{} {} on {child}: expected exactly one equal record",
            r["method"], r["params"]["item"]["type"]
        );
        checked += 1;
        largest = largest.max(r["params"].to_string().len());
    }
    assert_eq!(
        checked, 4,
        "two edits and two command records in the capture"
    );
    assert!(
        largest > 2 * proto::frame::MAX_FRAME_BYTES,
        "one record is larger than the old envelope bound: {largest}"
    );
}

#[test]
fn a_turn_diff_from_a_thread_not_yet_announced_is_not_forwarded() {
    let mut records = codex_fixture(LARGE_CHILD);
    let owner = owner_thread(&records);
    let announcement = records
        .iter()
        .position(|r| r["params"]["item"]["type"] == "subAgentActivity")
        .expect("the capture announces its child");
    let diff = records
        .iter()
        .position(|r| r["method"] == "turn/diff/updated")
        .expect("the capture holds a turn diff");
    let event = records.remove(diff);
    records.insert(announcement, event);
    for (agent, record) in codex_child_records(&records, &owner) {
        if agent == tunel_cp::native::UNIDENTIFIED_AGENT {
            assert_ne!(
                record["method"], "turn/diff/updated",
                "an unannounced thread's turn diff reached the unidentified channel"
            );
        }
    }
}

#[test]
fn the_owners_own_turn_diff_is_still_traced() {
    let records = codex_fixture(LARGE_CHILD);
    let owner = owner_thread(&records);
    let mut params = records
        .iter()
        .find(|r| r["method"] == "turn/diff/updated")
        .expect("the capture holds a turn diff")["params"]
        .clone();
    params["threadId"] = json!(owner);
    let s = a_session_with_no_running_turn(&owner);
    s.on_notification("turn/diff/updated", params);
    let traced: Vec<Value> = s
        .drain_messages()
        .into_iter()
        .filter_map(|m| match m {
            ShimToCp::Trace { record, .. } => Some(record),
            _ => None,
        })
        .collect();
    assert!(
        traced.iter().any(|r| r["method"] == "turn/diff/updated"),
        "the owner's turn diff is traced: {traced:?}"
    );
}
