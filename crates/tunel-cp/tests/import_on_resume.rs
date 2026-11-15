//! Pick-up, in the two process shapes it really happens in.
//!
//! Everything else about carrying a keyboard's words across is driven directly
//! in `tests/import.rs`, against a home the test hands the importer. What is
//! left over needs the daemon's *own* home — the one it reads from the
//! environment when it is built — because the claims here are about which
//! process does the writing, and a caller-supplied home is exactly the argument
//! those paths do not take.
//!
//! **`HOME` is process state**, and cargo runs the tests in one file on threads
//! of one process. Every control plane below is therefore constructed inside
//! [`with_home`], which holds a file-local mutex across setting `HOME`, building
//! the handle, and putting `HOME` back — so no test here can see a home another
//! one set. Nothing outside this file may change `HOME`: each integration test
//! file is its own process, and this is the only one that does it at all.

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

/// When the session went down; the keyboard's words are all after it.
const STOPPED_AT: u64 = 1_786_713_000_000;

/// Serializes the window in which `HOME` is not this process's own. Poison is
/// recovered rather than propagated: a test that panicked while holding this has
/// already failed, and turning that into a cascade of unrelated failures hides
/// which one it was.
static HOME_LOCK: Mutex<()> = Mutex::new(());

/// Builds something with `HOME` pointing at `home`, and puts `HOME` back.
///
/// The control plane reads its home once, when it is built, and keeps it. So the
/// window that has to be guarded is the construction and nothing else — every
/// handle built here goes on using the home it was given long after `HOME` is
/// its old self again.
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

/// One exchange, said at a keyboard while the session was down. Written where
/// the harness would have written it for a session anchored at `dir`.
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
        // The shipped ceilings. A test that means to drive one names it for
        // itself; nothing here is about what a resident may take.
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

/// The same insert, naming the harness. The importer reads a Claude transcript
/// path, so which harness the record is decides whether there is anything to
/// carry across at all.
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

/// Every record in a session's channel, as `(seq, label)` — the imported text
/// where there is one, otherwise the record's own subtype.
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

/// TraceStore channel files are top-level JSONL files. One-shot lifecycle
/// handles now also create stable lock metadata under `store/control`, which
/// is not a trace append and must not invalidate the assertions below.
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

/// A session picked up from the phone comes back to what was said at the
/// keyboard while it was down. This is the whole feature in one sentence, and it
/// is the only test that drives it through the path a phone actually uses.
///
/// The control plane is built with `Cp::new` — bound, with an adapter listener,
/// the daemon's own shape — because that is the process a pick-up from the phone
/// happens in, and it is the only shape allowed to write the trace. Built
/// through `Cp::open` this test would pass while demonstrating the forbidden
/// shape doing exactly what it must never do.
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
            // And the mark that says the session was brought back comes *after*
            // the conversation it closes, not before it.
            "resumed",
        ],
        "picking the session up did not bring back what was said at the keyboard"
    );

    // And the record says how far it got, so the next pick-up does not do it
    // again — and owes nothing more.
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

/// **The pick-up an operator actually types.** `tunel-cp handoff` prints
/// `claude --resume <id>`, they work at the keyboard, and then they run
/// `tunel-cp resume <id>` — a one-shot process, the same `Cp::open` handle every
/// other subcommand builds.
///
/// That process must write **nothing** to the trace. Its `TraceStore` opens a
/// fresh, process-local sequence cache seeded from disk, while a running daemon
/// holds one of its own for the same channel that it never revalidates; so
/// records written from here take sequences the daemon will hand out again, and
/// the channel file ends up holding two different records at one sequence. The
/// phone dedups by sequence, so one of the two silently disappears — either the
/// keyboard's words or the live ones — and a history page offers two records for
/// one `(seq, part)` slot. That is permanent corruption of the account, not a
/// lost footnote.
///
/// So the period is recorded as *owed*, durably, under the registry lock, and
/// the daemon carries it across. The CLI handle is dropped before the daemon is
/// built, standing in for the process exiting the moment it has written the
/// obligation: nothing of it survives but the registry file, which is the only
/// state the two processes share.
#[test]
fn a_pick_up_in_a_one_shot_process_writes_nothing_and_the_daemon_carries_the_words_across() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    write_transcript(&home, &dir, "sess-1");

    let cfg = config(scratch.path());
    register(&cfg, "proj-aaaa", "sess-1", &dir, ResidentState::HandedOff);

    // The operator's own `tunel-cp resume`, in the process shape it runs in.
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

    // What it left behind: the debt, bounded by the stamp the session went down
    // at rather than by the one `Launched` has since written over it.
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

    // A daemon comes along — this one starting fresh, which is also what a
    // daemon that was down while the operator worked at the keyboard looks
    // like. Its first reconciliation pass drains whatever anything left owing.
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
    // The corruption this whole shape exists to prevent, named directly: one
    // record per sequence in the channel file.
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

    // And a second pass adds nothing: a discharged debt is discharged.
    tunel_cp::testing::drain_marks_once(&daemon);
    assert_eq!(
        channel(&cfg, "proj-aaaa"),
        carried,
        "a later pass carried the same conversation across again"
    );
}

/// The structural half of this round's fix, alongside `Cp::record_marker`'s and
/// `Cp::import_held_period`'s `debug_assert`s: not merely that `handoff` and
/// `resume_resident` happen not to write the trace today, but that the whole
/// one-shot CLI surface a `Cp::open` handle exposes — every subcommand
/// `bin/tunel-cp.rs` builds one for (`start`, `handoff`, `resume`, `stop`) —
/// never appends anything to the trace store, in one place a future change to
/// any of them has to break past.
///
/// **A transcript is on disk for the session it resumes**, and that is what
/// makes this a test of behaviour rather than of absence. Without one the
/// pick-up's import finds nothing to carry and writes nothing whether or not
/// anything guards it, so the assertion held for a reason that had nothing to do
/// with the property it names. It lives in this file rather than beside the rest
/// of the CLI tests for the same reason everything here does: the transcript has
/// to sit under the home the handle resolved, and `HOME` is process state that
/// only this file is allowed to move.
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
    // Said at a keyboard while the session was down: the period a pick-up in
    // this process would otherwise carry into the store.
    write_transcript(&home, &proj.canonicalize().unwrap(), "sess-cli-surface");

    // The full sequence an operator's terminal can drive against a live
    // resident, in the one process shape it always runs in.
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
    // And the arrangement was real: the pick-up did reach the point of owing the
    // trace a period, so the empty store above is a guard holding rather than a
    // transcript nobody could find.
    assert!(
        record(&cfg, &id).import_owed.is_some(),
        "the resume never recorded a held period as owed, so this test proved \
         nothing about where it would have been written"
    );
}

/// A Codex resident owes the trace the period its thread holds — and no drain
/// discharges that debt out of a Claude transcript.
///
/// Both halves matter, and they used to be one claim: that a Codex pick-up owed
/// nothing at all, because nothing could read a thread's history. That is no
/// longer true. The period is answered over the harness's own protocol and
/// forwarded by the shim, so the debt is recorded like every other and
/// discharged when the period arrives.
///
/// What has *not* changed is where the words may come from. The importer that
/// reads a file derives `~/.claude/projects/<slug>/<session_id>.jsonl` and,
/// failing that, scans every project directory the operator has ever run Claude
/// in for that file name. A Codex thread id is not a Claude session id, and a
/// file found under one by coincidence belongs to a different program entirely
/// — so this arranges exactly that coincidence and asserts the drain leaves it
/// alone.
///
/// Driven through the one-shot `Cp::open` shape first on purpose: that is where
/// the debt is durable and readable, because a daemon's pick-up drains on its
/// way out.
#[test]
fn a_codex_pick_up_owes_a_period_no_claude_transcript_may_discharge() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let dir = scratch.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    // A Claude transcript really is on disk under this session id, so the
    // silence below is the harness being read rather than a file being missing.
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

    // And now the daemon, whose drain is the one thing that reads a transcript.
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

/// The complement, and the one that keeps the branch above from being written
/// as "owe nothing, ever": a Claude pick-up still owes the period it held.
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
