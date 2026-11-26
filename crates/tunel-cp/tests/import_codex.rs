//! These tests exercise shim dispatch of Codex held-history events so deleting a dispatch arm cannot pass
//! direct-handler tests. Use bound daemon handles because only the daemon may append trace
//! records. These imports receive thread history through the harness protocol and do not
//! change HOME or read Claude transcript files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tunel_cp::adapter::ShimToCp;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{ImportCursor, Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;

/// Launch no process so tests isolate held-message handling.
struct InertLauncher;

impl ResidentLauncher for InertLauncher {
    fn launch(&self, _spec: &LaunchSpec) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        Ok(StopOutcome::NotFound)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// Separate previously delivered records from later keyboard work with this stop timestamp.
const STOPPED_AT: u64 = 1_786_713_000_000;
/// Timestamp a previously delivered turn before stop.
const WATCHED_AT: u64 = STOPPED_AT - 60_000;
/// Timestamp keyboard work after stop.
const KEYBOARD_AT: u64 = STOPPED_AT + 60_000;

const MODEL: &str = "proj-codex";

fn config(scratch: &Path) -> CpConfig {
    CpConfig {
        registry_path: scratch.join("registry.json"),
        store_dir: scratch.join("store"),
        adapter_socket: scratch.join("adapter.sock"),
        tunnel_socket: scratch.join("cp.sock"),
        resident_bin: PathBuf::from("/nonexistent/tunel-resident"),
        claude_bin: "/nonexistent/claude".to_string(),
        codex_bin: "/nonexistent/codex".to_string(),
        allowed_tools: None,
        heartbeat_ms: 10_000,
        browse_root: None,
        preview_socket: None,
        // Use default ceilings because these cases exercise import rather than resource
        // limits.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// Seed the selected state, completed-turn bound and previous import cursor on a resumable
/// Codex record.
fn register(
    cfg: &CpConfig,
    dir: &Path,
    state: ResidentState,
    last_seen_turn_id: Option<&str>,
    imported_through: Option<ImportCursor>,
) {
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: MODEL.to_string(),
            unit: unit_for(MODEL),
            dir: dir.to_path_buf(),
            mandate_path: dir.join("agents/mandate.md"),
            session_id: Some("0199-thread-uuid".to_string()),
            state,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: STOPPED_AT,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through,
            import_owed: None,
            harness: proto::harness::Harness::Codex,
            last_seen_turn_id: last_seen_turn_id.map(str::to_string),
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
}

/// Bind the daemon so held events can append trace records.
fn daemon(scratch: &Path, last_seen_turn_id: Option<&str>) -> (Arc<Cp>, CpConfig) {
    let dir = scratch.join("project");
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = config(scratch);
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap());
    register(&cfg, &dir, ResidentState::Stopped, last_seen_turn_id, None);
    (cp, cfg)
}

fn agent_item(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({ "type": "agentMessage", "id": id, "text": text })
}

fn user_item(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "userMessage",
        "id": id,
        "clientId": null,
        "content": [{ "type": "text", "text": text }],
    })
}

fn held(turn_id: &str, item: serde_json::Value, at: u64) -> ShimToCp {
    ShimToCp::Held {
        model_id: MODEL.to_string(),
        turn_id: turn_id.to_string(),
        item,
        at,
    }
}

fn done() -> ShimToCp {
    ShimToCp::HeldDone {
        model_id: MODEL.to_string(),
    }
}

/// Represent persisted records by sequence and text, falling back to subtype for markers.
fn channel(cfg: &CpConfig) -> Vec<(u64, String)> {
    let store = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{MODEL}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body.map(|b| (f.seq, b)))
        .map(|(seq, b)| {
            let label = b
                .pointer("/item/text")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    b.pointer("/item/content/0/text")
                        .and_then(serde_json::Value::as_str)
                })
                .or_else(|| b.get("subtype").and_then(serde_json::Value::as_str))
                .unwrap_or("?")
                .to_string();
            (seq, label)
        })
        .collect()
}

fn labels(cfg: &CpConfig) -> Vec<String> {
    channel(cfg).into_iter().map(|(_, label)| label).collect()
}

fn record(cfg: &CpConfig) -> ResidentRecord {
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(MODEL)
        .expect("the resident is in the registry")
        .clone()
}

fn bodies(cfg: &CpConfig) -> Vec<serde_json::Value> {
    let store = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{MODEL}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .collect()
}

#[test]
fn a_codex_pick_up_carries_what_was_said_at_the_keyboard() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    assert_eq!(
        tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap(),
        "resumed"
    );
    cp.deliver_shim_message(held(
        "turn-9",
        user_item("item-6", "what I asked at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec![
            "keyboard_resume",
            "what I asked at the desk",
            "done at the desk",
            // Append `resumed` after the imported keyboard period it closes.
            "resumed",
        ],
        "picking the session up did not bring back what was said at the keyboard"
    );

    // Distinguish imported data from live records through the wire type rather than prose
    // labels.
    let carried = bodies(&cfg);
    let kinds: Vec<Option<&str>> = carried
        .iter()
        .map(|b| b.get("type").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(
        kinds,
        vec![
            Some("imported"),
            Some("imported"),
            Some("imported"),
            Some("tunel")
        ],
        "an imported record did not declare itself, so nothing reading this trace \
         can tell what the tunnel witnessed from what it was told afterwards"
    );

    // Persist both turn and item ids for every item sharing the final timestamp, then clear
    // `import_owed` so another pick-up cannot duplicate the period.
    let rec = record(&cfg);
    assert_eq!(
        rec.imported_through.as_ref().map(|c| c.uuids.clone()),
        Some(vec![
            "turn-9/item-6".to_string(),
            "turn-9/item-7".to_string()
        ]),
        "the cursor does not name every item carried across at that time, so a \
         sibling of the last one is excluded by its millisecond and lost"
    );
    assert!(
        rec.import_owed.is_none(),
        "the period was carried across and the debt still stands"
    );
}

/// Deduplicate completed imports. Reimporting an interrupted live turn is a separate
/// deliberate tradeoff.
#[test]
fn a_second_pick_up_does_not_carry_it_again() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();
    let after_one = labels(&cfg);
    assert!(
        after_one.contains(&"done at the desk".to_string()),
        "the first pick-up carried nothing, so a second carrying nothing proves \
         nothing: {after_one:?}"
    );

    // Return the same history on a second resume because the harness reports the full snapshot
    // rather than only newly added turns.
    stop(&cfg);
    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg)
            .iter()
            .filter(|label| *label == "done at the desk")
            .count(),
        1,
        "the keyboard's words are in the trace twice: {:?}",
        labels(&cfg)
    );
    assert!(
        record(&cfg).import_owed.is_none(),
        "a pick-up that had nothing to carry left the debt standing, so every \
         later pass looks for a period that has already been delivered"
    );
}

/// The importer uses `last_seen_turn_id` to exclude completed turns already delivered live. Turn ids remain
/// stable across live and resumed representations, while item ids can change.
#[test]
fn a_turn_the_tunnel_already_watched_is_not_imported() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), Some("turn-9"));

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "watched live"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["resumed"],
        "a turn the tunnel had already delivered live was imported on top of itself"
    );
}

/// Import turns after the completed-turn bound rather than treating its entire period as
/// already delivered.
#[test]
fn the_turn_after_the_last_one_watched_is_carried() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), Some("turn-9"));

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "watched live"),
        WATCHED_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        agent_item("item-8", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["keyboard_resume", "done at the desk", "resumed"],
        "the bound swallowed the turns after the one it names as well as the one it names"
    );
}

/// An interrupted turn starts before stop but can continue at the keyboard. Measured history
/// for that case retained the prompt without the model's prior output, which existed only in
/// live trace. A timestamp-only lower bound would discard that prompt, so use the last
/// completed turn.
#[test]
fn the_turn_that_was_in_flight_at_the_stop_is_carried() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), Some("turn-9"));

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "watched live"),
        WATCHED_AT,
    ))
    .unwrap();
    // A null `completedAt` falls back to `startedAt`, before stop. Only the completed-turn
    // bound can retain this interrupted turn.
    cp.deliver_shim_message(held(
        "turn-10",
        user_item("item-8", "the prompt that was cut off"),
        STOPPED_AT - 10_000,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["keyboard_resume", "the prompt that was cut off", "resumed"],
        "the turn the stop landed in the middle of was dropped; its prompt is the \
         only part of it a pick-up can give back"
    );
}

/// If the recorded turn bound is absent from history, fall back to the stop timestamp.
/// Treating it as no bound would duplicate an entire previously delivered session after
/// deployment.
#[test]
fn a_bound_that_names_no_turn_falls_back_to_when_the_session_went_down() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), Some("turn-from-another-thread"));

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "watched live"),
        WATCHED_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        agent_item("item-8", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["keyboard_resume", "done at the desk", "resumed"],
        "the whole conversation the tunnel had already delivered came back with it"
    );
}

/// Also use the time fallback for records lacking a completed-turn bound, including older
/// persisted records.
#[test]
fn a_record_with_no_bound_carries_only_what_came_after_the_stop() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "watched live"),
        WATCHED_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        agent_item("item-8", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["keyboard_resume", "done at the desk", "resumed"],
        "a record with no bound carried everything, which is the flood this \
         fallback exists to prevent"
    );
}

/// An empty held period adds no import note. Reserve unreadable notes for invalid history
/// responses, matching Claude transcript import.
#[test]
fn a_quiet_pick_up_says_nothing_at_all() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["resumed"],
        "a pick-up with nothing to report put something in the trace anyway"
    );
    assert!(
        record(&cfg).import_owed.is_none(),
        "an empty period left the debt standing, so a pick-up that had nothing to \
         say is owed forever and the mark it holds back never lands"
    );
}

/// The daemon holds the queued pick-up mark until imported history is written. Otherwise shim registration
/// can drain it before the protocol history arrives and place keyboard output after its
/// closing mark.
#[test]
fn the_pick_up_mark_does_not_precede_the_words_it_announces() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    assert_eq!(
        labels(&cfg),
        Vec::<String>::new(),
        "the mark landed before the account it announces"
    );

    // Registration messages also drain queued marks, so test them before delivering held
    // history.
    cp.deliver_shim_message(ShimToCp::Hello {
        model_id: MODEL.to_string(),
    })
    .unwrap();
    cp.deliver_shim_message(ShimToCp::SessionStarted {
        model_id: MODEL.to_string(),
        session_id: "0199-thread-uuid".to_string(),
        authority_generation: None,
        authority_revision: None,
        resolved_sandbox: None,
    })
    .unwrap();
    tunel_cp::testing::drain_marks_for(&cp, MODEL);
    assert_eq!(
        labels(&cfg),
        Vec::<String>::new(),
        "the mark landed while the period was still on its way"
    );

    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-7", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec!["keyboard_resume", "done at the desk", "resumed"],
        "the mark and the words it announces are in the wrong order"
    );
}

/// Release the queued pick-up mark when the resident stops even if `HeldDone` never arrives.
/// Retain `import_owed`: no history was imported, and no timeout authorises discarding it.
#[test]
fn a_mark_held_for_a_period_that_never_arrives_lands_when_the_resident_goes_down() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    assert_eq!(labels(&cfg), Vec::<String>::new());

    // Model termination before any held history or `HeldDone` is delivered.
    stop(&cfg);
    tunel_cp::testing::drain_marks_for(&cp, MODEL);

    assert_eq!(
        labels(&cfg),
        vec!["resumed"],
        "the mark is still waiting on a period nothing will ever deliver"
    );
    assert!(
        record(&cfg).import_owed.is_some(),
        "the debt was struck off by a drain that carried nothing, so the words \
         said at the keyboard are owed to nobody"
    );
}

/// Persist the bound at each completed turn because SIGKILL prevents an end-of-session write.
#[test]
fn a_turn_watched_to_its_end_is_recorded_as_the_bound() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    cp.deliver_shim_message(ShimToCp::TurnCompleted {
        model_id: MODEL.to_string(),
        turn_id: "turn-9".to_string(),
    })
    .unwrap();
    assert_eq!(record(&cfg).last_seen_turn_id.as_deref(), Some("turn-9"));

    // Advance the completed-turn bound rather than retaining only the first turn.
    cp.deliver_shim_message(ShimToCp::TurnCompleted {
        model_id: MODEL.to_string(),
        turn_id: "turn-10".to_string(),
    })
    .unwrap();
    assert_eq!(record(&cfg).last_seen_turn_id.as_deref(), Some("turn-10"));
    assert_eq!(
        bodies(&cfg),
        vec![
            serde_json::json!({
                "type": "tunel",
                "subtype": "codex_turn_completed",
                "turn_id": "turn-9",
            }),
            serde_json::json!({
                "type": "tunel",
                "subtype": "codex_turn_completed",
                "turn_id": "turn-10",
            }),
        ],
        "a watched turn's authoritative end is absent from the trace"
    );

    // Resume using the bound written by real turn events rather than a manually seeded value.
    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        agent_item("item-7", "watched live"),
        WATCHED_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-11",
        agent_item("item-8", "done at the desk"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec![
            "codex_turn_completed",
            "codex_turn_completed",
            "keyboard_resume",
            "done at the desk",
            "resumed",
        ],
        "the turns the tunnel recorded as watched came back anyway"
    );
}

/// The shared import policy delivers the last exchange and retains earlier exchanges in
/// storage for gap loading.
#[test]
fn only_the_last_exchange_is_delivered_and_the_rest_waits_behind_the_gap() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);
    let listener = std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap();
    let link = tunel_cp::testing::collect(cp.clone(), listener);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        user_item("item-1", "the first thing I asked"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-2", "the first answer"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        user_item("item-3", "the last thing I asked"),
        KEYBOARD_AT + 1_000,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        agent_item("item-4", "the last answer"),
        KEYBOARD_AT + 1_000,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    assert_eq!(
        labels(&cfg),
        vec![
            "keyboard_resume",
            "the first thing I asked",
            "the first answer",
            "the last thing I asked",
            "the last answer",
            "resumed",
        ]
    );
    // Deliver only the final exchange and boundary, leaving earlier sequences available
    // through history.
    let delivered: Vec<String> = link
        .bodies("trace")
        .iter()
        .map(|b| {
            b.pointer("/item/text")
                .and_then(serde_json::Value::as_str)
                .or_else(|| {
                    b.pointer("/item/content/0/text")
                        .and_then(serde_json::Value::as_str)
                })
                .or_else(|| b.get("subtype").and_then(serde_json::Value::as_str))
                .unwrap_or("?")
                .to_string()
        })
        .collect();
    assert_eq!(
        delivered,
        vec![
            "keyboard_resume",
            "the last thing I asked",
            "the last answer",
            "resumed",
        ],
        "the whole held period was delivered live, which floods a screen nobody \
         opened rather than leaving it behind the gap marker"
    );
}

/// The importer marks a trailing unanswered prompt so the imported period cannot imply a model reply exists.
#[test]
fn a_period_ending_in_an_unanswered_prompt_marks_it() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        user_item("item-1", "the first thing I asked"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-9",
        agent_item("item-2", "the first answer"),
        KEYBOARD_AT,
    ))
    .unwrap();
    cp.deliver_shim_message(held(
        "turn-10",
        user_item("item-3", "the one nobody answered"),
        KEYBOARD_AT + 1_000,
    ))
    .unwrap();
    cp.deliver_shim_message(done()).unwrap();

    let carried = bodies(&cfg);
    let marked: Vec<&serde_json::Value> = carried
        .iter()
        .filter(|b| b.get("unanswered") == Some(&serde_json::Value::Bool(true)))
        .collect();
    assert_eq!(
        marked.len(),
        1,
        "exactly the dangling prompt should carry the mark: {carried:?}"
    );
    assert_eq!(
        marked[0].pointer("/item/content/0/text").unwrap(),
        "the one nobody answered"
    );
    // Preserve operator origin using the same field as phone chat.
    assert_eq!(
        marked[0].get("tunel_origin").and_then(|v| v.as_str()),
        Some("operator")
    );
}

/// Reset only state and stop time between pick-ups, preserving learned bounds and cursors.
fn stop(cfg: &CpConfig) {
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let mut rec = registry.get(MODEL).expect("registered").clone();
    rec.state = ResidentState::Stopped;
    rec.state_since = STOPPED_AT;
    registry.insert(rec).unwrap();
}
