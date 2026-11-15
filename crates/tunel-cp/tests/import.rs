//! Carrying a keyboard's conversation across at pick-up.
//!
//! The unit tests beside `daemon/transcript.rs` cover the translation — what a
//! real transcript means. This file covers what the *control plane* does with
//! it: which records reach the phone and which only reach the store, what the
//! trace says about where they came from, and whether picking the same session
//! up twice carries the same words twice.

use std::path::Path;
use std::sync::Arc;

use proto::link::CpToTun;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{ImportCursor, Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{self, CollectedLink, CpBuilder};

/// Launches nothing and confirms nothing, so a test can name a state and have
/// it stay named.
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

/// When the session went down. Every transcript timestamp below is after this,
/// so the held period is the whole of the fixture written by `held`.
const STOPPED_AT: u64 = 1_786_713_000_000;

/// A control plane in the shape the import actually runs in: **bound**, the
/// daemon's own construction, with an adapter listener of its own.
///
/// `CpBuilder::new_temp` would be shorter and is the wrong shape. It builds
/// through `Cp::open` — the one-shot CLI's constructor, a process that must
/// never write the trace, because its per-process sequence cache collides with
/// the running daemon's on the very channel it would be writing. A file of
/// import tests driven through that handle demonstrates the forbidden shape
/// working, which is how a pick-up in a one-shot process came to write the store
/// without a single test noticing. The import now asserts it is bound, so this
/// harness is what the tests below are allowed to use.
struct Harness {
    cp: Arc<Cp>,
    dir: tempfile::TempDir,
    cfg: CpConfig,
}

impl std::ops::Deref for Harness {
    type Target = Cp;
    fn deref(&self) -> &Cp {
        &self.cp
    }
}

impl Harness {
    fn config(&self) -> CpConfig {
        self.cfg.clone()
    }

    /// A collector on the daemon's own link socket, so a test asserts on what
    /// actually crossed the link rather than on what the outbox holds.
    fn collect_link(&self) -> CollectedLink {
        let listener = std::os::unix::net::UnixListener::bind(&self.cfg.tunnel_socket)
            .expect("bind the collecting link");
        testing::collect(self.cp.clone(), listener)
    }
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(InertLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    Harness { cp, dir, cfg }
}

fn register(cp: &Harness, model_id: &str, session_id: &str, dir: &Path) {
    let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: dir.to_path_buf(),
            mandate_path: dir.join("agents/mandate.md"),
            session_id: Some(session_id.to_string()),
            state: ResidentState::Stopped,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: STOPPED_AT,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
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

/// One transcript line in the harness's own shape.
fn line(uuid: &str, at: &str, role: &str, content: serde_json::Value) -> String {
    serde_json::json!({
        "type": role,
        "uuid": uuid,
        "timestamp": at,
        "message": { "role": role, "content": content },
    })
    .to_string()
}

/// A held period of five records: two complete exchanges and then a prompt the
/// session was killed before it could answer. Written where the harness would
/// have written it for a session anchored at `dir`, under a throwaway home.
fn held(home: &Path, dir: &Path, session_id: &str) {
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let project = home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&project).unwrap();
    let text = [
        line(
            "u-1",
            "2026-08-14T14:00:01.000Z",
            "user",
            serde_json::json!("first question"),
        ),
        line(
            "a-1",
            "2026-08-14T14:00:02.000Z",
            "assistant",
            serde_json::json!([{ "type": "text", "text": "first answer" }]),
        ),
        line(
            "u-2",
            "2026-08-14T14:00:03.000Z",
            "user",
            serde_json::json!("second question"),
        ),
        line(
            "a-2",
            "2026-08-14T14:00:04.000Z",
            "assistant",
            serde_json::json!([{ "type": "text", "text": "second answer" }]),
        ),
        line(
            "u-3",
            "2026-08-14T14:00:05.000Z",
            "user",
            serde_json::json!("a question nobody answered"),
        ),
    ]
    .join("\n");
    std::fs::write(project.join(format!("{session_id}.jsonl")), text).unwrap();
}

/// Every record the link actually carried, in order, as
/// `(type, subtype-or-role, the first text in it)`.
fn delivered(link: &CollectedLink) -> Vec<(String, String, String)> {
    link.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } => frame.body,
            _ => None,
        })
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("imported"))
        .map(|b| {
            (
                "imported".to_string(),
                b.get("subtype")
                    .or_else(|| b.get("role"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_string(),
                first_text(&b),
            )
        })
        .collect()
}

fn first_text(body: &serde_json::Value) -> String {
    body.pointer("/message/content/0/text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Every imported record in the store, whether or not it was delivered.
fn stored(cp: &Harness, model_id: &str) -> Vec<(u64, String)> {
    let store = TraceStore::open(&cp.config().store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{model_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body.map(|b| (f.seq, b)))
        .filter(|(_, b)| b.get("type").and_then(|t| t.as_str()) == Some("imported"))
        .map(|(seq, b)| {
            let text = first_text(&b);
            let label = if text.is_empty() {
                b.get("subtype")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_string()
            } else {
                text
            };
            (seq, label)
        })
        .collect()
}

/// The whole shape of a pick-up, in one test, because each half of it is
/// satisfied by an implementation that gets the other half wrong. An import
/// that published everything would put the operator's whole afternoon on a
/// screen they did not ask for; one that published nothing would leave them
/// looking at a gap marker with no idea what is behind it. The account has to
/// be complete in the *store* and selective on the *link*, and only asserting
/// both says so.
#[test]
fn a_pick_up_shows_the_last_exchange_and_leaves_the_rest_behind_the_gap_marker() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    let link = cp.collect_link();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        delivered(&link),
        vec![
            (
                "imported".to_string(),
                "keyboard_resume".to_string(),
                String::new()
            ),
            (
                "imported".to_string(),
                "user".to_string(),
                "second question".to_string()
            ),
            (
                "imported".to_string(),
                "assistant".to_string(),
                "second answer".to_string()
            ),
            (
                "imported".to_string(),
                "user".to_string(),
                "a question nobody answered".to_string()
            ),
        ],
        "the wrong part of the held period crossed the link"
    );

    let in_store: Vec<String> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(_, label)| label)
        .collect();
    assert_eq!(
        in_store,
        vec![
            "keyboard_resume",
            "first question",
            "first answer",
            "second question",
            "second answer",
            "a question nobody answered",
        ],
        "the store does not hold the whole held period, so the gap marker leads nowhere"
    );

    // The two records nobody was sent still took sequences of their own,
    // between the ones that were: that run of missing sequences *is* the gap
    // the phone draws its marker over.
    let seqs: Vec<u64> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    assert_eq!(
        seqs,
        (1..=6).collect::<Vec<u64>>(),
        "the held period is not contiguous in the store"
    );
}

/// A message the session was stopped before answering says so on the wire.
/// Without it the operator comes back to their own last question sitting at the
/// bottom of the conversation looking like something the model ignored.
#[test]
fn the_message_that_was_never_answered_is_marked_as_such() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    let link = cp.collect_link();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let marked: Vec<String> = link
        .sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } => frame.body,
            _ => None,
        })
        .filter(|b| b.get("unanswered").and_then(|v| v.as_bool()) == Some(true))
        .map(|b| first_text(&b))
        .collect();
    assert_eq!(
        marked,
        vec!["a question nobody answered".to_string()],
        "exactly the dangling message should carry the mark"
    );
}

/// An imported record is told from a witnessed one by reading a field, never by
/// reading the prose. A record the tunnel actually saw and one it read out of
/// another program's file are different claims about what is true, and an agent
/// exploring a trace has to be able to tell them apart mechanically.
#[test]
fn every_imported_record_declares_itself_on_the_wire() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    // A witnessed record, written the way a resident's own output is, so this
    // test can show the two are distinguishable rather than only that one of
    // them carries a field.
    testing::record_trace(
        &cp,
        "proj-aaaa",
        serde_json::json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "witnessed" }] },
        }),
    )
    .unwrap();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let store = TraceStore::open(&cp.config().store_dir, u64::MAX).unwrap();
    let kinds: Vec<String> = store
        .range("trace/proj-aaaa", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .map(|b| {
            b.get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("?")
                .to_string()
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "assistant",
            "imported",
            "imported",
            "imported",
            "imported",
            "imported",
            "imported"
        ],
        "witnessed and imported records are not distinguishable by their kind"
    );
    // And the imported ones say where they came from, which "not witnessed"
    // alone does not.
    let sources: Vec<String> = store
        .range("trace/proj-aaaa", 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("imported"))
        .map(|b| {
            b.get("source")
                .and_then(|t| t.as_str())
                .unwrap_or("?")
                .to_string()
        })
        .collect();
    assert_eq!(sources, vec!["terminal"; 6]);
}

/// Two cycles, and the transcript has not changed between them. Without a
/// durable cursor the second pick-up carries the same conversation across
/// again, and the trace this round exists to make trustworthy fills with
/// duplicates of an afternoon that happened once.
///
/// The registry is deliberately put back exactly as it stood before the first
/// import, `state_since` included. That is what makes this a test of the
/// *cursor*: leave `state_since` where the first pick-up moved it and the
/// second import writes nothing whether or not a cursor exists, and the test
/// passes with the feature deleted.
#[test]
fn a_second_pick_up_carries_nothing_across_a_second_time() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");

    testing::import_held_period(&cp, "proj-aaaa", &home);
    let after_first = stored(&cp, "proj-aaaa");
    assert_eq!(after_first.len(), 6, "the first import carried nothing");

    let cursor = {
        let registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        registry
            .get("proj-aaaa")
            .unwrap()
            .imported_through
            .clone()
            .expect("the first import recorded how far it got")
    };
    assert_eq!(
        cursor.uuids,
        vec!["u-3".to_string()],
        "the cursor does not name the last record carried across"
    );

    // Back to a stopped session waiting to be picked up, with the same
    // `state_since` it had before — the state the operator's second
    // stop → terminal → pick-up cycle would find it in, minus any new words.
    {
        let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        let mut rec = registry.get("proj-aaaa").unwrap().clone();
        rec.state = ResidentState::Stopped;
        rec.state_since = STOPPED_AT;
        registry.insert(rec).unwrap();
    }

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        stored(&cp, "proj-aaaa"),
        after_first,
        "the second pick-up carried the terminal's words across a second time"
    );
}

/// The third cycle is the one that has to keep working. A cursor that stopped a
/// re-import by refusing to import anything ever again would pass the test
/// above and lose every word said at a keyboard afterwards.
#[test]
fn a_later_terminal_conversation_is_still_carried_after_a_cursor_is_set() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");

    testing::import_held_period(&cp, "proj-aaaa", &home);

    // The operator goes back to the terminal and says one more thing.
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let path = home
        .join(".claude/projects")
        .join(slug)
        .join("sess-1.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push('\n');
    text.push_str(&line(
        "a-3",
        "2026-08-14T14:00:06.000Z",
        "assistant",
        serde_json::json!([{ "type": "text", "text": "answered later" }]),
    ));
    std::fs::write(&path, text).unwrap();

    {
        let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        let mut rec = registry.get("proj-aaaa").unwrap().clone();
        rec.state = ResidentState::Stopped;
        rec.state_since = STOPPED_AT;
        registry.insert(rec).unwrap();
    }

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let labels: Vec<String> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(
        labels,
        vec![
            "keyboard_resume",
            "first question",
            "first answer",
            "second question",
            "second answer",
            "a question nobody answered",
            "keyboard_resume",
            "answered later",
        ],
        "the second terminal conversation was not carried across"
    );
}

/// An import that stopped between two records written in the same millisecond
/// must carry the second one across afterwards.
///
/// This is the shape a per-record cursor really produces — the cursor is written
/// after each record, so a store failure or a process that died mid-period
/// leaves it naming the first of a pair sharing a millisecond. A bound that
/// closed that millisecond then excluded the sibling from every later import:
/// not duplicated, not reported, simply gone from the account. Everywhere else
/// this import takes a visible duplicate over a silent loss, and the cursor has
/// to take the same trade.
#[test]
fn a_record_sharing_the_cursors_millisecond_is_still_carried_after_a_partial_import() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let project = home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("sess-1.jsonl"),
        [
            line(
                "u-1",
                "2026-08-14T14:00:01.500Z",
                "user",
                serde_json::json!("what I typed"),
            ),
            // Its own millisecond, shared with the record above.
            line(
                "a-1",
                "2026-08-14T14:00:01.500Z",
                "assistant",
                serde_json::json!([{ "type": "text", "text": "the answer beside it" }]),
            ),
            line(
                "u-2",
                "2026-08-14T14:00:02.000Z",
                "user",
                serde_json::json!("and one more thing"),
            ),
        ]
        .join("\n"),
    )
    .unwrap();

    // Exactly what an import that wrote the first record and then failed leaves
    // behind: the cursor names that record and its own millisecond, and nothing
    // else.
    {
        let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        registry
            .set_import_cursor(
                "proj-aaaa",
                ImportCursor {
                    uuids: vec!["u-1".to_string()],
                    at: 1_786_716_001_500,
                },
            )
            .unwrap();
    }

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let labels: Vec<String> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(
        labels,
        vec![
            "keyboard_resume",
            "the answer beside it",
            "and one more thing"
        ],
        "a record sharing the interrupted cursor's millisecond was lost rather than carried"
    );
    // And the cursor now names every record carried out of the last
    // millisecond, not only the last of them — which is what keeps the same
    // trade available to the import after this one.
    let registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
    assert_eq!(
        registry
            .get("proj-aaaa")
            .unwrap()
            .imported_through
            .as_ref()
            .map(|c| (c.at, c.uuids.clone())),
        Some((1_786_716_002_000, vec!["u-2".to_string()]))
    );
}

/// The other half of the same property: an open millisecond must not become a
/// duplicate. Two records sharing one, both carried, and the next pick-up
/// carries neither again.
#[test]
fn two_records_in_one_millisecond_are_carried_once_and_not_again() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let project = home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("sess-1.jsonl"),
        [
            line(
                "u-1",
                "2026-08-14T14:00:01.500Z",
                "user",
                serde_json::json!("what I typed"),
            ),
            line(
                "a-1",
                "2026-08-14T14:00:01.500Z",
                "assistant",
                serde_json::json!([{ "type": "text", "text": "the answer beside it" }]),
            ),
        ]
        .join("\n"),
    )
    .unwrap();

    testing::import_held_period(&cp, "proj-aaaa", &home);
    let after_first = stored(&cp, "proj-aaaa");
    assert_eq!(
        after_first
            .iter()
            .map(|(_, l)| l.clone())
            .collect::<Vec<String>>(),
        vec!["keyboard_resume", "what I typed", "the answer beside it"],
    );
    assert_eq!(
        Registry::load_or_create(&cp.config().registry_path)
            .unwrap()
            .get("proj-aaaa")
            .unwrap()
            .imported_through
            .as_ref()
            .map(|c| c.uuids.clone()),
        Some(vec!["u-1".to_string(), "a-1".to_string()]),
        "the cursor named one of the two records sharing a millisecond, so the other \
         is either lost or about to be imported twice"
    );

    // Back to a session waiting to be picked up, with the stamp it had before —
    // so the only thing that can stop a re-import is the cursor.
    {
        let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        let mut rec = registry.get("proj-aaaa").unwrap().clone();
        rec.state = ResidentState::Stopped;
        rec.state_since = STOPPED_AT;
        registry.insert(rec).unwrap();
    }

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        stored(&cp, "proj-aaaa"),
        after_first,
        "an open millisecond carried its records across a second time"
    );
}

/// The transcript is another program's file and may be a shape this one does
/// not understand. What must never happen is a reconstruction: the operator is
/// told the words could not be read, and the trace says so at the point where
/// they would have been.
#[test]
fn a_transcript_that_cannot_be_read_becomes_a_note_and_never_a_record() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    // Present, and past the bound this will read.
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let path = home
        .join(".claude/projects")
        .join(slug)
        .join("sess-1.jsonl");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);
    let link = cp.collect_link();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let bodies: Vec<serde_json::Value> = link
        .sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } => frame.body,
            _ => None,
        })
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("imported"))
        .collect();
    assert_eq!(bodies.len(), 1, "an unreadable transcript produced records");
    assert_eq!(
        bodies[0].get("subtype").and_then(|v| v.as_str()),
        Some("unreadable")
    );
    assert!(
        bodies[0]
            .get("reason")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.contains("past the")),
        "the note does not say why it could not be read: {:?}",
        bodies[0]
    );
    // And no cursor, so a transcript that becomes readable later is still
    // carried across.
    let registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
    assert!(
        registry
            .get("proj-aaaa")
            .unwrap()
            .imported_through
            .is_none(),
        "an import that carried nothing recorded that it had"
    );
}

/// A session nobody touched at a keyboard must produce nothing at all — not a
/// boundary, not a note. Every pick-up runs this path, and a record on each one
/// would be a rule drawn across a conversation that was never interrupted.
#[test]
fn a_pick_up_with_no_transcript_writes_nothing() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(home.join(".claude/projects")).unwrap();
    register(&cp, "proj-aaaa", "sess-nothing-here", &dir);
    let link = cp.collect_link();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert!(
        delivered(&link).is_empty(),
        "a pick-up of a session no terminal ever held put a record in the trace"
    );
    assert!(stored(&cp, "proj-aaaa").is_empty());
}

/// The path is derived from the registry's own session id and the resident's
/// own directory. Nothing a device supplied reaches it, and it does not travel
/// through the device-path interpreter: that module's contract is
/// device-supplied paths, and a containment check that also means "paths we
/// derived ourselves" is a check with two meanings.
#[test]
fn a_transcript_is_found_by_the_registry_session_id_and_nothing_else() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    // Filed under a project directory that has nothing to do with the
    // resident's own, which is what a transcript that relocated mid-session
    // looks like on disk.
    let elsewhere = home.join(".claude/projects/-some-other-project");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(
        elsewhere.join("sess-moved.jsonl"),
        line(
            "u-1",
            "2026-08-14T14:00:01.000Z",
            "user",
            serde_json::json!("said at a keyboard"),
        ),
    )
    .unwrap();
    register(&cp, "proj-aaaa", "sess-moved", &dir);

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let labels: Vec<String> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(labels, vec!["keyboard_resume", "said at a keyboard"]);
}

/// Words said *before* the session went down are already in the trace — the
/// tunnel watched them happen. The transcript holds them too, so an import with
/// no lower bound would carry the whole conversation across as a second, ghost
/// copy of itself.
#[test]
fn the_conversation_the_tunnel_already_witnessed_is_not_carried_again() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let project = home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("sess-1.jsonl"),
        [
            // Before the stop: the tunnel saw this.
            line(
                "w-1",
                "2026-08-14T12:00:00.000Z",
                "user",
                serde_json::json!("said while the tunnel was watching"),
            ),
            // After it: nobody here saw this.
            line(
                "u-1",
                "2026-08-14T14:00:01.000Z",
                "user",
                serde_json::json!("said at a keyboard"),
            ),
        ]
        .join("\n"),
    )
    .unwrap();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let labels: Vec<String> = stored(&cp, "proj-aaaa")
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(
        labels,
        vec!["keyboard_resume", "said at a keyboard"],
        "the import reached back past the moment the session went down"
    );
}

/// A resident's own working directory is where the harness anchors its
/// transcript, and a path reaching it through a symlink derives a different
/// slug. The harness resolves the link before it builds one, so this must too
/// or the fast path finds nothing for every session started through one.
#[test]
fn a_directory_reached_through_a_symlink_still_finds_its_transcript() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let real = cp.dir.path().join("real-project");
    let via_link = cp.dir.path().join("linked-project");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &via_link).unwrap();
    held(&home, &real, "sess-1");
    // The registry names the session through the symlink; only the resolved
    // path produces the slug the harness filed the transcript under.
    register(&cp, "proj-aaaa", "sess-1", &via_link);

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        stored(&cp, "proj-aaaa").len(),
        6,
        "the transcript of a session anchored through a symlink was not found"
    );
}

/// A record the harness wrote about its own machinery is not something anybody
/// said. Two shapes matter here and both were measured in a real transcript: a
/// `user` record marked `isMeta`, which is the "Continue from where you left
/// off." a resume injects, and the synthetic assistant placeholder that closes
/// a turn whose answer was never persisted. Carrying either would make a turn
/// nobody answered look answered.
#[test]
fn the_harness_notes_to_itself_are_not_carried_as_things_that_were_said() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    let slug: String = dir
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let project = home.join(".claude/projects").join(slug);
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("sess-1.jsonl"),
        [
            line(
                "u-1",
                "2026-08-14T14:00:01.000Z",
                "user",
                serde_json::json!("a question nobody answered"),
            ),
            serde_json::json!({
                "type": "user",
                "uuid": "meta-1",
                "timestamp": "2026-08-14T14:00:02.000Z",
                "isMeta": true,
                "message": { "role": "user", "content": [{ "type": "text", "text": "Continue from where you left off." }] },
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "uuid": "synth-1",
                "timestamp": "2026-08-14T14:00:03.000Z",
                "isApiErrorMessage": false,
                "message": {
                    "role": "assistant",
                    "model": "<synthetic>",
                    "content": [{ "type": "text", "text": "No response requested." }],
                },
            })
            .to_string(),
        ]
        .join("\n"),
    )
    .unwrap();
    let link = cp.collect_link();

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        delivered(&link),
        vec![
            (
                "imported".to_string(),
                "keyboard_resume".to_string(),
                String::new()
            ),
            (
                "imported".to_string(),
                "user".to_string(),
                "a question nobody answered".to_string()
            ),
        ],
        "the harness's own bookkeeping reached the phone as conversation"
    );
    let unanswered = link
        .sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } => frame.body,
            _ => None,
        })
        .filter(|b| b.get("unanswered").and_then(|v| v.as_bool()) == Some(true))
        .count();
    assert_eq!(
        unanswered, 1,
        "a placeholder the harness wrote closed the turn, so a question nobody \
         answered arrived looking answered"
    );
}

// The pick-up path itself — a resume carrying the held period across before it
// relaunches anything — is in `tests/import_on_resume.rs`, alone in a file
// because it has to build a control plane with `HOME` pointing at a directory
// a test may write into, and `HOME` is process state.

/// Sub-agents a session spawned while it was held at a keyboard exist only in
/// the transcripts Claude Code keeps beside the owner's: nothing restates them
/// on stdout after a resume (measured, 2.1.296). A pick-up carries each into a
/// row of its own, below the parent its `.meta.json` names, in a state that
/// claims nothing about how it ended, and never twice.
#[test]
fn a_pick_up_carries_sub_agents_spawned_at_the_keyboard_into_rows_of_their_own() {
    const SESSION: &str = "b92f0a1f-db8d-46b2-bbb6-3d54e72ec524";
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", SESSION, &dir);
    {
        // An owner children can be bound beneath: its own execution owner.
        let mut registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
        let mut owner = registry.get("proj-aaaa").unwrap().clone();
        owner.execution.execution_owner_id = "proj-aaaa".into();
        owner.execution.authority_owner_id = "proj-aaaa".into();
        registry.insert(owner).unwrap();
    }
    held(&home, &dir, SESSION);
    let main = std::fs::read_dir(home.join(".claude/projects"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let subagents = main.join(SESSION).join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let fixtures = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/subagents/claude-transcript-subagents"
    );
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), subagents.join(entry.file_name())).unwrap();
    }

    testing::import_held_period(&cp, "proj-aaaa", &home);

    let id = |agent: &str| {
        tunel_cp::native::NativeKey {
            execution_owner_id: "proj-aaaa".into(),
            harness_session_id: SESSION.into(),
            native_agent_id: agent.into(),
        }
        .stable_id()
    };
    let (outer, inner) = (id("a651809b1dfe4f9ac"), id("ac2fa085ea0d408bf"));
    let registry = Registry::load_or_create(&cp.config().registry_path).unwrap();
    let row = |id: &str| {
        registry
            .get(id)
            .unwrap_or_else(|| panic!("no row for {id}"))
            .clone()
    };
    assert_eq!(row(&outer).parent_id.as_deref(), Some("proj-aaaa"));
    assert_eq!(row(&inner).parent_id.as_deref(), Some(outer.as_str()));
    assert_eq!(
        row(&outer).execution.native_task_label.as_deref(),
        Some("outer")
    );
    assert_eq!(
        row(&inner).execution.native_state,
        Some(proto::payload::NativeState::Unknown)
    );
    drop(registry);
    // Opened per read and dropped at once: a store held open across an
    // import locks the import out.
    let config = cp.config();
    let bodies = |id: &str| -> Vec<serde_json::Value> {
        let store = TraceStore::open(&config.store_dir, u64::MAX).unwrap();
        store
            .range(&format!("trace/{id}"), 0, u64::MAX)
            .unwrap()
            .into_iter()
            .filter_map(|f| f.body)
            .collect()
    };
    let inner_records = bodies(&inner);
    assert_eq!(
        inner_records[0]["subtype"], "task_started",
        "its opening prompt is its task"
    );
    assert!(inner_records[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("child inner done"));
    assert!(inner_records.iter().any(|r| r
        .to_string()
        .contains("child inner done\\nchild outer done")));
    let once = inner_records.len();
    testing::import_held_period(&cp, "proj-aaaa", &home);
    assert_eq!(
        bodies(&inner).len(),
        once,
        "a second pick-up carries nothing again"
    );
    // Nothing a child wrote is in the owner's conversation.
    let owner = bodies("proj-aaaa")
        .iter()
        .map(|b| b.to_string())
        .collect::<String>();
    assert!(!owner.contains("child inner done\\nchild outer done"));
}
