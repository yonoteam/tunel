//! These tests exercise phone and one-shot pick-up with the home captured by the control plane at
//! construction. Direct importer tests use a caller-supplied home instead. Serialize every
//! construction through `with_home` because HOME is process-wide and tests in this binary can
//! share threads. Keep these HOME mutations isolated from integration files that spawn
//! environment-inheriting children.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{
    unit_for, ChildLauncher, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome,
};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::CpBuilder;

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

/// Place all keyboard fixture records after this stop timestamp.
const STOPPED_AT: u64 = 1_786_713_000_000;

/// Serialize HOME changes and recover mutex poison so one failed test does not hide its cause
/// behind unrelated poisoned-lock failures.
static HOME_LOCK: Mutex<()> = Mutex::new(());

/// The helper holds the HOME lock only during construction because each control plane captures its home
/// once. Restore the previous value after a successful build. The helper does not restore it
/// if the build closure panics.
fn with_home<T>(home: &Path, build: impl FnOnce() -> T) -> T {
    let _serialised = HOME_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = std::env::var("HOME").ok();
    std::env::set_var("HOME", home);
    let built = build();
    match previous {
        Some(home) => std::env::set_var("HOME", home),
        None => std::env::remove_var("HOME"),
    }
    built
}

fn slug(dir: &Path) -> String {
    dir.to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect()
}

/// Write a keyboard exchange at the harness transcript path for the supplied directory and
/// session.
fn write_transcript(home: &Path, dir: &Path, session_id: &str) {
    let project = home.join(".claude/projects").join(slug(dir));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join(format!("{session_id}.jsonl")),
        [
            serde_json::json!({
                "type": "user",
                "uuid": "u-1",
                "timestamp": "2026-08-14T14:00:01.000Z",
                "message": { "role": "user", "content": "what I typed at the keyboard" },
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a-1",
                "timestamp": "2026-08-14T14:00:02.000Z",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "what it said back" }],
                },
            })
            .to_string(),
        ]
        .join("\n"),
    )
    .unwrap();
}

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

fn register(cfg: &CpConfig, model_id: &str, session_id: &str, dir: &Path, state: ResidentState) {
    register_as(
        cfg,
        model_id,
        session_id,
        dir,
        state,
        proto::harness::Harness::ClaudeCode,
    );
}

/// Set the harness explicitly because the file importer must accept Claude transcripts only.
fn register_as(
    cfg: &CpConfig,
    model_id: &str,
    session_id: &str,
    dir: &Path,
    state: ResidentState,
    harness: proto::harness::Harness,
) {
    let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: dir.to_path_buf(),
            mandate_path: dir.join("agents/mandate.md"),
            session_id: Some(session_id.to_string()),
            state,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: STOPPED_AT,
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness,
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

/// Represent each persisted record as `(seq, text-or-subtype)` for content and ordering
/// assertions.
fn channel(cfg: &CpConfig, model_id: &str) -> Vec<(u64, String)> {
    let store = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{model_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body.map(|b| (f.seq, b)))
        .map(|(seq, b)| {
            let label = b
                .pointer("/message/content/0/text")
                .and_then(|v| v.as_str())
                .or_else(|| b.get("subtype").and_then(|v| v.as_str()))
                .unwrap_or("?")
                .to_string();
            (seq, label)
        })
        .collect()
}

/// Inspect only top-level JSONL trace files. One-shot handles can create lifecycle lock
/// metadata under `store/control` without appending trace records.
fn trace_channel_files(cfg: &CpConfig) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(&cfg.store_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    Ok(paths
        .into_iter()
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .collect())
}

fn record(cfg: &CpConfig, model_id: &str) -> ResidentRecord {
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .get(model_id)
        .expect("the resident is in the registry")
        .clone()
}

/// The test uses `Cp::new` to model phone pick-up in the serving daemon, the only process allowed to
/// append imported records. A one-shot handle writing the same records would demonstrate the
/// forbidden path.
#[test]
fn a_pick_up_from_the_phone_carries_the_keyboards_words_into_the_trace() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");

    let cfg = config(scratch.path());
    let cp = with_home(&home, || {
        Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    register(&cfg, "proj-aaaa", "sess-1", &dir, ResidentState::Stopped);

    assert_eq!(
        tunel_cp::testing::resume_resident(&cp, "proj-aaaa", None).unwrap(),
        "resumed"
    );

    assert_eq!(
        channel(&cfg, "proj-aaaa")
            .into_iter()
            .map(|(_, label)| label)
            .collect::<Vec<String>>(),
        vec![
            "keyboard_resume",
            "what I typed at the keyboard",
            "what it said back",
            // Place the resume mark after the imported conversation it closes.
            "resumed",
        ],
        "picking the session up did not bring back what was said at the keyboard"
    );

    let rec = record(&cfg, "proj-aaaa");
    assert_eq!(
        rec.imported_through.as_ref().map(|c| c.uuids.clone()),
        Some(vec!["a-1".to_string()])
    );
    assert!(
        rec.import_owed.is_none(),
        "the daemon carried the period across and left the debt standing"
    );
}

/// Terminal resume runs through a one-shot `Cp::open`. Its independent sequence cache can
/// allocate values the daemon will reuse, creating conflicting records that phone
/// deduplication silently hides. Queue `import_owed` under the registry lock instead of
/// appending trace data. Drop the CLI before constructing the daemon so recovery uses only the
/// durable registry state.
#[test]
fn a_pick_up_in_a_one_shot_process_writes_nothing_and_the_daemon_carries_the_words_across() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");

    let cfg = config(scratch.path());
    register(&cfg, "proj-aaaa", "sess-1", &dir, ResidentState::HandedOff);

    // Use the one-shot constructor used by terminal resume.
    {
        let cli = with_home(&home, || {
            Cp::open(cfg.clone(), Arc::new(InertLauncher)).unwrap()
        });
        cli.resume("proj-aaaa").unwrap();

        assert!(
            trace_channel_files(&cfg).unwrap().is_empty(),
            "a one-shot `tunel-cp resume` wrote to the trace store; its sequence cache \
             is process-local, so those records collide with the daemon's own and the \
             channel comes to hold two different records at one sequence"
        );
    }

    // Keep the pre-launch stop timestamp in `import_owed.held_since`, or the relaunch
    // timestamp would exclude the keyboard conversation.
    let owed = record(&cfg, "proj-aaaa")
        .import_owed
        .expect("the pick-up recorded that it owes the trace the held period");
    assert_eq!(
        owed.held_since, STOPPED_AT,
        "the obligation carries a bound from after the relaunch, so the keyboard's \
         conversation is below it and can never be imported"
    );
    assert_eq!(
        record(&cfg, "proj-aaaa").state,
        ResidentState::Starting,
        "the relaunch was not recorded"
    );

    // Start a fresh daemon and drain the persisted import request, modelling a control plane
    // that was down during keyboard work.
    let daemon = with_home(&home, || {
        Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    tunel_cp::testing::drain_marks_once(&daemon);

    let carried = channel(&cfg, "proj-aaaa");
    assert_eq!(
        carried
            .iter()
            .map(|(_, label)| label.clone())
            .collect::<Vec<String>>(),
        vec![
            "keyboard_resume",
            "what I typed at the keyboard",
            "what it said back",
            "picked_up",
        ],
        "the daemon did not carry across the period the one-shot pick-up recorded as owed"
    );
    // Check sequence uniqueness to detect conflicting appends by independent process-local
    // caches.
    let mut seqs: Vec<u64> = carried.iter().map(|(seq, _)| *seq).collect();
    let written = seqs.len();
    seqs.dedup();
    assert_eq!(
        written,
        seqs.len(),
        "two records share a sequence: {carried:?}"
    );

    let rec = record(&cfg, "proj-aaaa");
    assert!(
        rec.import_owed.is_none(),
        "the period was carried across and the debt still stands, so the next pass \
         carries it again"
    );
    assert_eq!(
        rec.imported_through.as_ref().map(|c| c.uuids.clone()),
        Some(vec!["a-1".to_string()])
    );

    tunel_cp::testing::drain_marks_once(&daemon);
    assert_eq!(
        channel(&cfg, "proj-aaaa"),
        carried,
        "a later pass carried the same conversation across again"
    );
}

/// Check the complete one-shot start, handoff, resume and stop surface never appends trace
/// records. Supply a real transcript under the captured HOME: without it an empty store could
/// mean only that import found nothing. Keep this test with the serialized HOME fixtures
/// rather than child-launching CLI tests.
#[test]
fn a_one_shot_handle_never_appends_to_any_trace_channel() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(ChildLauncher::default()));
    let cfg = builder.config();
    let cp = with_home(&home, || builder.open());

    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mandate = proj.join("mandate.md");
    std::fs::write(&mandate, "x").unwrap();

    let id = cp.start_resident(&proj, &mandate, Some("x")).unwrap();
    tunel_cp::testing::set_session(&cp, &id, "sess-cli-surface").unwrap();
    // Provide the keyboard period that an incorrectly writing one-shot resume would import.
    write_transcript(&home, &proj.canonicalize().unwrap(), "sess-cli-surface");

    let _ = cp.handoff(&id);
    let _ = cp.resume(&id);
    let _ = cp.stop_resident(&id, tunel_cp::daemon::StopMode::Stop);

    assert!(
        trace_channel_files(&cfg).unwrap().is_empty(),
        "a Cp::open handle — exactly the shape every one-shot `tunel-cp` \
         subcommand builds — appended to the trace store; a future change \
         routing any of `start`/`handoff`/`resume`/`stop` through \
         record_trace/record_marker/import_held_period would silently \
         reintroduce the cross-process sequence collision this round's fix \
         removed"
    );
    // Require `import_owed` to prove resume selected an import, so an empty trace is evidence
    // of write suppression rather than a missing transcript.
    assert!(
        record(&cfg, &id).import_owed.is_some(),
        "the resume never recorded a held period as owed, so this test proved \
         nothing about where it would have been written"
    );
}

/// Codex pick-up persists `import_owed`, but only its shim's `Held/HeldDone` protocol can
/// complete that import. The Claude importer tries `~/.claude/projects/<slug>/<session_id>.jsonl`,
/// then searches every project directory for that filename. A coincidentally named Claude
/// transcript must not satisfy a Codex import. Start with `Cp::open` so the queued import can
/// be inspected before a daemon drain.
#[test]
fn a_codex_pick_up_owes_a_period_no_claude_transcript_may_discharge() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    // Create a matching Claude transcript so the negative assertion proves harness selection
    // rather than file absence.
    write_transcript(&home, &dir, "0199-thread-uuid");

    let cfg = config(scratch.path());
    register_as(
        &cfg,
        "proj-codex",
        "0199-thread-uuid",
        &dir,
        ResidentState::HandedOff,
        proto::harness::Harness::Codex,
    );

    let cli = with_home(&home, || {
        Cp::open(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    cli.resume("proj-codex").unwrap();

    assert!(
        record(&cfg, "proj-codex").import_owed.is_some(),
        "a Codex pick-up recorded no debt, so a period the shim never delivers is \
         owed to nobody and no later pass will look for it"
    );
    assert_eq!(
        record(&cfg, "proj-codex").state,
        ResidentState::Starting,
        "the relaunch was not recorded, so this test says nothing about the import"
    );

    let daemon = with_home(&home, || {
        Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    tunel_cp::testing::drain_marks_once(&daemon);

    assert_eq!(
        channel(&cfg, "proj-codex")
            .into_iter()
            .map(|(_, label)| label)
            .collect::<Vec<String>>(),
        Vec::<String>::new(),
        "a drain carried another program's conversation into a Codex resident's trace"
    );
    assert!(
        record(&cfg, "proj-codex").import_owed.is_some(),
        "the drain struck off a debt it had not paid; the period the shim is about \
         to forward is now owed to nobody"
    );
}

/// The daemon keeps Claude import requests enabled while excluding Claude transcripts from Codex imports.
#[test]
fn resuming_a_claude_resident_still_owes_the_period_a_keyboard_held() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");

    let cfg = config(scratch.path());
    register_as(
        &cfg,
        "proj-claude",
        "sess-1",
        &dir,
        ResidentState::HandedOff,
        proto::harness::Harness::ClaudeCode,
    );

    let cli = with_home(&home, || {
        Cp::open(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    cli.resume("proj-claude").unwrap();

    assert!(
        record(&cfg, "proj-claude").import_owed.is_some(),
        "a Claude pick-up stopped owing the trace what was said at the keyboard"
    );
}

fn imported_bodies(cfg: &CpConfig, model_id: &str) -> Vec<serde_json::Value> {
    let store = TraceStore::open(&cfg.store_dir, u64::MAX).unwrap();
    store
        .range(&format!("trace/{model_id}"), 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("imported"))
        .collect()
}

fn transcript_path(home: &Path, dir: &Path, session_id: &str) -> PathBuf {
    home.join(".claude/projects")
        .join(slug(dir))
        .join(format!("{session_id}.jsonl"))
}

/// Picks the session up from the phone and returns the one imported body it wrote.
fn pick_up_and_take_the_note(scratch: &Path, home: &Path, dir: &Path) -> serde_json::Value {
    let cfg = config(scratch);
    let cp = with_home(home, || {
        Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap()
    });
    register(&cfg, "proj-aaaa", "sess-1", dir, ResidentState::Stopped);
    tunel_cp::testing::resume_resident(&cp, "proj-aaaa", None).unwrap();
    let bodies = imported_bodies(&cfg, "proj-aaaa");
    assert_eq!(
        bodies.len(),
        1,
        "a transcript that could not be read produced records: {bodies:?}"
    );
    assert_eq!(bodies[0]["subtype"], "unreadable", "{:?}", bodies[0]);
    bodies.into_iter().next().unwrap()
}

/// A transcript past the read bound is the one failure the app can name
/// precisely, so its note carries the closed word for size. The prose stays
/// beside it for an older app and for the log.
#[test]
fn an_oversized_transcript_boundary_says_too_large_and_keeps_its_reason() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");
    // Enlarge an existing transcript past the read bound, so the note cannot
    // come from the missing-file path.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(transcript_path(&home, &dir, "sess-1"))
        .unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);

    let note = pick_up_and_take_the_note(scratch.path(), &home, &dir);

    assert_eq!(note["cause"], "too_large", "{note:?}");
    assert!(
        note["reason"]
            .as_str()
            .is_some_and(|r| r.contains("past the")),
        "the note lost the account an older app draws: {note:?}"
    );
}

/// Any other read failure carries the generic word, never the size word.
#[test]
fn an_unreadable_transcript_boundary_says_unreadable() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");
    // Bytes that are not UTF-8 fail the read itself, well inside the bound.
    std::fs::write(
        transcript_path(&home, &dir, "sess-1"),
        [0xff, 0xfe, 0x00, 0x80],
    )
    .unwrap();

    let note = pick_up_and_take_the_note(scratch.path(), &home, &dir);

    assert_eq!(note["cause"], "unreadable", "{note:?}");
    assert!(
        note["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "the note lost its account: {note:?}"
    );
}
