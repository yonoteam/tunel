//! The account of a session carried on at a keyboard, when the harness answers
//! it over its own protocol instead of leaving a file behind.
//!
//! Everything here drives the daemon through `on_shim_message`, which is what a
//! resident's shim reaches: the verbs are decoded by the adapter and acted on
//! there, and a test that called the handlers directly would pass with the arm
//! that dispatches to them deleted.
//!
//! The control planes are built with `Cp::new` — bound, with an adapter
//! listener, the daemon's own shape — because held items arrive on that socket
//! and only a daemon may write the trace. Nothing here touches `HOME`: a
//! thread's history never comes off the disk, which is the whole reason this
//! import exists.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tunel_cp::adapter::ShimToCp;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{ImportCursor, Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;

/// Launches nothing. Every test here is about what the daemon does with the
/// messages a resident sends, not about the resident starting.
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

/// When the session went down. Everything the tunnel witnessed is before it and
/// everything the keyboard did is after it.
const STOPPED_AT: u64 = 1_786_713_000_000;
/// A turn the tunnel watched go by, live, before the stop.
const WATCHED_AT: u64 = STOPPED_AT - 60_000;
/// A turn done at the keyboard afterwards.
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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
        memory_max: "8G".into(),
        tasks_max: 4096,
        cpu_weight: 50,
        trace_cap_bytes: tunel_cp::store::DEFAULT_TRACE_CAP_BYTES,
    }
}

/// A stopped Codex resident with a thread to resume, and whatever a previous
/// import or a watched turn left on the record.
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

/// A control plane in the daemon's own shape, with a stopped Codex resident on
/// its registry.
fn daemon(scratch: &Path, last_seen_turn_id: Option<&str>) -> (Arc<Cp>, CpConfig) {
    let dir = scratch.join("project");
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = config(scratch);
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap());
    register(&cfg, &dir, ResidentState::Stopped, last_seen_turn_id, None);
    (cp, cfg)
}

/// What the harness gives back for something the model said.
fn agent_item(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({ "type": "agentMessage", "id": id, "text": text })
}

/// What it gives back for something a person typed.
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

/// Every record in the resident's channel, as `(seq, label)` — the words where
/// there are any, otherwise the record's own subtype.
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

/// Every body in the resident's channel, whole, for the assertions that are
/// about the shape of a record rather than about the words in it.
fn bodies(cfg: &CpConfig) -> Vec<serde_json::Value> {
    let store = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{MODEL}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .collect()
}

/// The whole feature in one sentence: a session picked back up carries an
/// account of what was done at the keyboard.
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
            // And the mark that says the session was brought back comes after
            // the conversation it closes, never before it.
            "resumed",
        ],
        "picking the session up did not bring back what was said at the keyboard"
    );

    // Each of them says it was imported, by its own kind on the wire rather
    // than by a label inside the text of a witnessed record.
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

    // And the record says how far it got, keyed by the turn as well as the
    // item, so the next pick-up does not do it again — and owes nothing more.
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

/// The cursor's whole job. A duplicate here is not the accepted trade — that
/// one is for a turn the tunnel saw only part of.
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

    // The session goes down again and is picked back up, and the harness hands
    // back the same history it did before — which is what a resumed thread
    // does: it carries the whole conversation, not the part that is new.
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

/// `last_seen_turn_id`. Without it the first pick-up carries the whole
/// conversation the tunnel witnessed live and delivered already. Keyed on the
/// turn id, which is the one identity that survives the live/resumed boundary —
/// item ids do not.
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

/// The other half of the bound above, and the reason it is a fallback rather
/// than a rule: a turn the tunnel *did not* watch, in the same period as one it
/// did, is carried.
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

/// The headline case, and the one the time bound alone gets wrong.
///
/// A resident stopped mid-turn has a turn that *started* while the tunnel was
/// watching and ended at the keyboard — or never ended at all. Measured: what
/// comes back for it is the operator's prompt and nothing the model said, and
/// the model's own words exist only in whatever the tunnel witnessed live. So
/// the prompt is worth carrying, and a bound that compared the turn's own time
/// against the stop would drop it: it started before the stop.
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
    // Interrupted: it began before the session went down, its `completedAt` is
    // null, and `startedAt` is what stands in — so its time is *below* the
    // stop, and only the turn bound can tell it from a turn already delivered.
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

/// A bound naming a turn this thread's history does not carry cannot answer,
/// and must not be read as "skip nothing" on its own: the fallback is the time
/// the session went down, or the first pick-up after a deploy floods the trace
/// with duplicates of a whole watched session.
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

/// The same fallback with no bound recorded at all, which is every resident
/// stopped before this shipped.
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

/// Claude is deliberately silent here, and so is this: a note would be noise
/// standing where an absence of news belongs. The failure note is for a reply
/// that is structurally wrong, never for a thread with nothing new in it.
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

/// `drain_owed` puts the held period first, deliberately: a drain that wrote
/// the mark first would file the keyboard's words after the record announcing
/// they were over. For a harness whose period arrives over the socket the mark
/// would otherwise drain on the pick-up itself, long before the resume is
/// answered.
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

    // The shim's first messages, before the resume has been answered. Every one
    // of them drains what the record owes on its way in.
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

/// A mark held for a period that never arrives is written once the record stops
/// being one anything can speak from — the hold is bounded by the resident's
/// life, not by a timeout, and never by giving up on the debt.
#[test]
fn a_mark_held_for_a_period_that_never_arrives_lands_when_the_resident_goes_down() {
    let scratch = tempfile::tempdir().unwrap();
    let (cp, cfg) = daemon(scratch.path(), None);

    tunel_cp::testing::resume_resident(&cp, MODEL, None).unwrap();
    assert_eq!(labels(&cfg), Vec::<String>::new());

    // The shim is killed before it answers: no period, no `HeldDone`.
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

/// The bound is written as each turn ends, because the session may not end in a
/// way that gets to write anything: a stop SIGKILLs the shim.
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

    // And it moves with each turn rather than sticking at the first.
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

    // Which is what the next import measures from, end to end: nothing here
    // wrote that bound by hand.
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

/// What the phone is shown and what it is only offered, which is the same split
/// a transcript import makes because it is the same code making it: the last
/// exchange is delivered, and everything before it is in the store for the gap
/// marker to offer.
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

    // All four are in the store, in the order they were said.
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
    // Two of them were delivered, and so was the boundary that explains them:
    // the rest is behind the phone's own gap marker.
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

/// A period that ends in something nobody answered says so, which is what keeps
/// a turn the model never replied to from looking answered.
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
    // And it is the operator's own words, marked the way `deliver_chat` marks
    // what they type into the phone.
    assert_eq!(
        marked[0].get("tunel_origin").and_then(|v| v.as_str()),
        Some("operator")
    );
}

/// Puts the resident back down between pick-ups, the way a stop does, without
/// disturbing what the record has learned in the meantime.
fn stop(cfg: &CpConfig) {
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    let mut rec = registry.get(MODEL).expect("registered").clone();
    rec.state = ResidentState::Stopped;
    rec.state_since = STOPPED_AT;
    registry.insert(rec).unwrap();
}
