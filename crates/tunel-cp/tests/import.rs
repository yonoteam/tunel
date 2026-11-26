//! Check daemon import of keyboard transcripts: selective live delivery, complete persisted
//! history, explicit imported provenance and durable deduplication. Translation of individual
//! transcript records is tested beside `daemon/transcript.rs`.

use std::path::Path;
use std::sync::Arc;

use proto::link::CpToTun;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{ImportCursor, Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{self, CollectedLink, CpBuilder};

/// Launch no processes while tests seed registry states directly.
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

/// Place every fixture transcript record after this stop timestamp.
const STOPPED_AT: u64 = 1_786_713_000_000;

/// The fixture uses a bound daemon handle because only the daemon may append trace records. One-shot
/// `Cp::open` handles have independent sequence caches and would collide with the daemon on
/// shared channels. Do not substitute `CpBuilder::new_temp`: it calls `Cp::open` and would
/// test imports through the forbidden one-shot writer. The import path asserts daemon
/// ownership. The builder used here binds the daemon adapter listener.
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

    /// Collect actual link output rather than inspecting only the outbox.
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

fn line(uuid: &str, at: &str, role: &str, content: serde_json::Value) -> String {
    serde_json::json!({
        "type": role,
        "uuid": uuid,
        "timestamp": at,
        "message": { "role": role, "content": content },
    })
    .to_string()
}

/// Write two completed exchanges and a final unanswered prompt under a temporary harness home.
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

/// Represent imported link records as `(type, subtype-or-role, first text)` in delivery order.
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

/// Check complete storage and selective delivery together. Publishing all imported history
/// would flood the phone, while publishing none would hide even the most recent exchange
/// behind a gap.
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

    // Undelivered records still consume sequences in storage. Their missing live sequences are
    // how the phone detects the history gap.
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

/// The importer marks the final unanswered prompt so a killed turn cannot appear to have been ignored or
/// answered.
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

/// The importer uses a structured type to distinguish imported transcript data from live adapter records.
/// Consumers of `Trace` records must not infer provenance from prose.
#[test]
fn every_imported_record_declares_itself_on_the_wire() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    // Include a live-style record as a control so imported type assertions distinguish both
    // paths.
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
    // Imported records must also identify terminal origin, not merely absence of live
    // observation.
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

/// Restore the original stopped state and timestamp before the second import to isolate cursor
/// deduplication. Keeping the updated timestamp would exclude all fixture records even without
/// a cursor, allowing the test to pass without deduplication.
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

    // Restore the original stopped timestamp while retaining the cursor.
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

/// Append new transcript content after setting a cursor so an implementation that blocks every
/// subsequent import cannot pass.
#[test]
fn a_later_terminal_conversation_is_still_carried_after_a_cursor_is_set() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");

    testing::import_held_period(&cp, "proj-aaaa", &home);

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

/// Persist cursors per record. After failure between records with one timestamp, the next
/// import must admit unimported UUIDs in that millisecond rather than permanently discard
/// them. Prefer possible duplicates to silent loss if identity is insufficient.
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
            // Use the preceding record's timestamp with a distinct UUID.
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

    // Seed the cursor left after the first record succeeds and the next append fails.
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
    // Retain every imported UUID at the final timestamp so retry can distinguish
    // already-copied records from their unimported siblings.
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

/// Admitting unimported UUIDs at the cursor timestamp must not duplicate UUIDs already copied
/// there.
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

    // Restore the old stopped timestamp so only the cursor can suppress reimport.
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

/// If the transcript cannot be read, append an unreadable note at the import position rather
/// than inventing conversation content.
#[test]
fn a_transcript_that_cannot_be_read_becomes_a_note_and_never_a_record() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", "sess-1", &dir);
    held(&home, &dir, "sess-1");
    // Enlarge an existing transcript beyond the read bound so this cannot pass through the
    // missing-file case.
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
    // Leave the cursor unset so a later readable transcript remains eligible for import.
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

/// A missing transcript adds no import boundary or unreadable note, avoiding a false keyboard
/// interruption on every pick-up.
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

/// Derive transcript lookup from registry session and directory values. Do not apply the
/// device-path interpreter, whose containment contract is for device-supplied paths rather
/// than harness state.
#[test]
fn a_transcript_is_found_by_the_registry_session_id_and_nothing_else() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    // Place the transcript under another project to exercise a session relocated during
    // keyboard work.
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

/// The importer uses the stop timestamp as a lower bound so transcript records already delivered live are
/// not imported again.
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
            // Model a record already delivered before stop.
            line(
                "w-1",
                "2026-08-14T12:00:00.000Z",
                "user",
                serde_json::json!("said while the tunnel was watching"),
            ),
            // Model a keyboard record after stop.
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

/// Canonicalise the working directory before deriving the harness project slug. Otherwise
/// sessions launched through symlinks miss the transcript fast path.
#[test]
fn a_directory_reached_through_a_symlink_still_finds_its_transcript() {
    let cp = harness();
    let home = cp.dir.path().join("home");
    let real = cp.dir.path().join("real-project");
    let via_link = cp.dir.path().join("linked-project");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &via_link).unwrap();
    held(&home, &real, "sess-1");
    // Use a symlink spelling in the registry while the transcript is under its canonical slug.
    register(&cp, "proj-aaaa", "sess-1", &via_link);

    testing::import_held_period(&cp, "proj-aaaa", &home);

    assert_eq!(
        stored(&cp, "proj-aaaa").len(),
        6,
        "the transcript of a session anchored through a symlink was not found"
    );
}

/// Exclude harness metadata from conversation import. Measured Claude transcript shapes
/// include `isMeta` resume prompts and synthetic assistant placeholders. Importing them would
/// make an unanswered turn appear answered.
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

// Tests in `tests/import_on_resume.rs` exercise the pick-up path with a controlled HOME. Keep
// those process-wide environment changes isolated from other import fixtures.

/// Claude Code 2.1.296 did not restate keyboard-spawned sub-agents on stdout after resume.
/// Import their adjacent transcripts into distinct child rows, using `.meta.json` parent
/// relationships and `NativeState::Unknown` rather than guessing an end state. Repeated
/// pick-up must not duplicate them.
#[test]
fn a_pick_up_carries_sub_agents_spawned_at_the_keyboard_into_rows_of_their_own() {
    const SESSION: &str = "b92f0a1f-db8d-46b2-bbb6-3d54e72ec524";
    let cp = harness();
    let home = cp.dir.path().join("home");
    let dir = cp.dir.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    register(&cp, "proj-aaaa", SESSION, &dir);
    {
        // Set the resident as its own execution and authority owner so native children can
        // bind beneath it.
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
    // Release each store handle after reading so the next import is not blocked by a retained
    // lock.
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
    // Keep child output out of the owner's conversation.
    let owner = bodies("proj-aaaa")
        .iter()
        .map(|b| b.to_string())
        .collect::<String>();
    assert!(!owner.contains("child inner done\\nchild outer done"));
}
