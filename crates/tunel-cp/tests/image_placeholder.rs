//! Replace image data with text placeholders at every trace intake: owner and child live
//! records, child transcript backfill and both stored-only and delivered parts of held-period
//! import. Claude Code image Read measurements on 14 November 2026 found two payload copies in
//! owner records (tool_result content and tool_use_result.file.base64), while forwarded and
//! transcript child records contained only the content block.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use proto::testing::wait;
use tunel_cp::daemon::{Cp, CpConfig};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{NativeKey, Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{self, CpBuilder};

/// The 75-byte 8×8 PNG encoded by the harness in the 14 November 2026 measurement.
const DOT_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC";
const PLACEHOLDER: &str = "Image (png, 1 KB) not shown.";
const BESIDE: &str = "the text beside the image";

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

/// The fixture includes adjacent text to prove image replacement preserves other tool-result content.
fn image_result(tool_use_id: &str) -> serde_json::Value {
    serde_json::json!({
        "tool_use_id": tool_use_id,
        "type": "tool_result",
        "content": [
            {"type": "image", "source": {"type": "base64", "data": DOT_PNG, "media_type": "image/png"}},
            {"type": "text", "text": BESIDE},
        ],
    })
}

/// The fixture models the measured duplicate payload locations in the owner's live record.
fn owner_line() -> serde_json::Value {
    serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": [image_result("toolu_owner")]},
        "parent_tool_use_id": null,
        "session_id": "session-a",
        "tool_use_result": {"type": "image", "file": {
            "base64": DOT_PNG, "type": "image/png", "originalSize": 75,
            "dimensions": {"originalWidth": 8, "originalHeight": 8, "displayWidth": 8, "displayHeight": 8}
        }},
    })
}

/// The fixture models the measured forwarded child record with only the content-block payload.
fn child_line(agent: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": [image_result("toolu_child")]},
        "parent_tool_use_id": "toolu_spawn",
        "agent_id": agent,
        "session_id": "session-a",
        "subagent_type": "Explore",
        "task_description": "Read dot.png image",
    })
}

/// The helper requires a placeholder and unchanged adjacent text while excluding the encoded image payload
/// from stored records.
#[track_caller]
fn assert_placeholdered(body: &serde_json::Value) {
    let result = &body["message"]["content"][0];
    assert_eq!(
        result["type"], "tool_result",
        "the tool result was kept: {body}"
    );
    assert_eq!(
        result["content"][0],
        serde_json::json!({"type": "text", "text": PLACEHOLDER}),
        "the image became its placeholder: {body}"
    );
    assert_eq!(
        result["content"][1],
        serde_json::json!({"type": "text", "text": BESIDE}),
        "the text beside the image is intact: {body}"
    );
    let message = body["message"].to_string();
    assert!(
        !message.contains("\"data\""),
        "image data was stored: {message}"
    );
    assert!(
        !message.contains(DOT_PNG),
        "image bytes were stored: {message}"
    );
    assert!(
        !body.to_string().contains("\"base64\":\"i"),
        "a base64 payload was stored: {body}"
    );
}

fn image_records(store_dir: &Path, channel: &str) -> Vec<serde_json::Value> {
    let store = TraceStore::open(store_dir, u64::MAX).unwrap();
    store
        .range(channel, 0, u64::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.body)
        .filter(|b| b.to_string().contains("tool_result"))
        .collect()
}

struct Live {
    _dir: tempfile::TempDir,
    _tunnel: std::os::unix::net::UnixListener,
    cfg: CpConfig,
    cp: Arc<Cp>,
    owner: String,
    shim: std::os::unix::net::UnixStream,
}

fn live() -> Live {
    let dir = tempfile::tempdir().unwrap();
    let tunnel_path = dir.path().join("cp.sock");
    let tunnel = std::os::unix::net::UnixListener::bind(&tunnel_path).unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(InertLauncher));
    let mut cfg = builder.config();
    cfg.tunnel_socket = tunnel_path;
    let owner = {
        let mut registry = Registry::load_or_create(&cfg.registry_path).unwrap();
        registry
            .reserve(dir.path(), |id| {
                resident(id, dir.path(), "session-a", ResidentState::Starting)
            })
            .unwrap()
    };
    let cp = Arc::new(Cp::new(cfg.clone(), Arc::new(InertLauncher)).unwrap());
    let serving = cp.clone();
    std::thread::spawn(move || {
        let _ = testing::serve_adapter(serving);
    });
    let mut shim = std::os::unix::net::UnixStream::connect(&cfg.adapter_socket).unwrap();
    writeln!(
        shim,
        "{}",
        serde_json::json!({"op": "hello", "model_id": owner})
    )
    .unwrap();
    shim.flush().unwrap();
    wait("the owner's adapter connection to register", || {
        Ok(testing::send_to_resident(&cp, &owner, "registration-probe").ok())
    });
    Live {
        _dir: dir,
        _tunnel: tunnel,
        cfg,
        cp,
        owner,
        shim,
    }
}

fn resident(id: &str, dir: &Path, session: &str, state: ResidentState) -> ResidentRecord {
    ResidentRecord {
        model_id: id.into(),
        unit: unit_for(id),
        dir: dir.into(),
        mandate_path: dir.join("mandate.md"),
        session_id: Some(session.into()),
        state,
        last_trace_ts: 0,
        disk_bytes: 0,
        reason: None,
        created_at: 1,
        state_since: 1,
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
    }
}

fn native_event(
    shim: &mut std::os::unix::net::UnixStream,
    owner: &str,
    agent: &str,
    event: serde_json::Value,
) {
    writeln!(
        shim,
        "{}",
        serde_json::json!({"op": "native_event", "model_id": owner, "envelope": {
            "harness_session_id": "session-a", "native_agent_id": agent,
            "native_generation": null, "source_cursor": 1, "event": event}})
    )
    .unwrap();
    shim.flush().unwrap();
}

#[test]
fn an_owners_image_read_is_stored_as_its_placeholder() {
    let mut live = live();
    writeln!(
        live.shim,
        "{}",
        serde_json::json!({"op": "trace", "model_id": live.owner, "record": owner_line()})
    )
    .unwrap();
    live.shim.flush().unwrap();
    let channel = format!("trace/{}", live.owner);
    wait("the owner's image record to be stored", || {
        Ok(image_records(&live.cfg.store_dir, &channel)
            .into_iter()
            .next())
    });
    let records = image_records(&live.cfg.store_dir, &channel);
    assert_eq!(records.len(), 1);
    let body = &records[0];
    assert_placeholdered(body);
    assert_eq!(
        body["tool_use_result"],
        serde_json::json!({"type": "image", "file": {
            "type": "image/png", "originalSize": 75,
            "dimensions": {"originalWidth": 8, "originalHeight": 8, "displayWidth": 8, "displayHeight": 8}
        }}),
        "the top-level result lost its base64 and kept the rest"
    );
    testing::shutdown(&live.cp);
}

#[test]
fn a_childs_image_read_is_stored_as_its_placeholder() {
    let mut live = live();
    let owner = live.owner.clone();
    let agent = "a99b3b9f7a7cb413e";
    native_event(
        &mut live.shim,
        &owner,
        agent,
        serde_json::json!({"type": "child", "parent": null, "label": "reader", "name": "reader", "state": "running"}),
    );
    native_event(
        &mut live.shim,
        &owner,
        agent,
        serde_json::json!({"type": "record", "record": child_line(agent)}),
    );
    let child = NativeKey {
        execution_owner_id: owner.clone(),
        harness_session_id: "session-a".into(),
        native_agent_id: agent.into(),
    }
    .stable_id();
    let channel = format!("trace/{child}");
    wait("the child's image record to be stored", || {
        Ok(image_records(&live.cfg.store_dir, &channel)
            .into_iter()
            .next())
    });
    let records = image_records(&live.cfg.store_dir, &channel);
    assert_eq!(records.len(), 1);
    assert_placeholdered(&records[0]);
    assert_eq!(
        records[0]["agent_id"], agent,
        "the rest of the record is kept"
    );
    testing::shutdown(&live.cp);
}

/// Place all transcript fixture timestamps after this stop time.
const STOPPED_AT: u64 = 1_786_713_000_000;

struct Picked {
    cp: Arc<Cp>,
    dir: tempfile::TempDir,
    cfg: CpConfig,
}

/// Bind a daemon handle because import requires daemon ownership. Seed a stopped Claude
/// resident that owns its execution.
fn picked(model_id: &str, session: &str) -> (Picked, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).launcher(Arc::new(InertLauncher));
    let cfg = builder.config();
    let cp = builder.bind();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut rec = resident(model_id, &project, session, ResidentState::Stopped);
    rec.created_at = 0;
    rec.state_since = STOPPED_AT;
    rec.execution.execution_owner_id = model_id.into();
    rec.execution.authority_owner_id = model_id.into();
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .insert(rec)
        .unwrap();
    let slug: String = project
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            '/' | '_' | '.' | ' ' => '-',
            other => other,
        })
        .collect();
    let transcripts = dir.path().join("home/.claude/projects").join(slug);
    std::fs::create_dir_all(&transcripts).unwrap();
    (Picked { cp, dir, cfg }, transcripts)
}

fn transcript_line(
    uuid: &str,
    at: &str,
    role: &str,
    content: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "type": role, "uuid": uuid, "timestamp": at,
        "message": {"role": role, "content": content},
    })
}

fn write_lines(path: &Path, lines: &[serde_json::Value]) {
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    std::fs::write(path, text.join("\n")).unwrap();
}

#[test]
fn a_backfilled_childs_image_read_is_stored_as_its_placeholder() {
    const SESSION: &str = "d886b1c6-7dcc-4ef1-ba01-2efac8b92dfa";
    let agent = "a99b3b9f7a7cb413e";
    let (picked, transcripts) = picked("proj-aaaa", SESSION);
    write_lines(
        &transcripts.join(format!("{SESSION}.jsonl")),
        &[transcript_line(
            "u-1",
            "2026-08-14T14:00:01.000Z",
            "user",
            serde_json::json!("read the dot"),
        )],
    );
    let subagents = transcripts.join(SESSION).join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(
        subagents.join(format!("agent-{agent}.meta.json")),
        r#"{"agentType":"Explore","description":"reader","spawnDepth":1}"#,
    )
    .unwrap();
    // Model the child transcript with image content only, without a top-level toolUseResult.
    let mut read = transcript_line(
        "c-2",
        "2026-08-14T14:00:03.000Z",
        "user",
        serde_json::json!([image_result("toolu_child")]),
    );
    read["isSidechain"] = true.into();
    read["agentId"] = agent.into();
    read["parentUuid"] = "c-1".into();
    let mut prompt = transcript_line(
        "c-1",
        "2026-08-14T14:00:02.000Z",
        "user",
        serde_json::json!("Read dot.png"),
    );
    prompt["isSidechain"] = true.into();
    prompt["agentId"] = agent.into();
    prompt["parentUuid"] = serde_json::Value::Null;
    write_lines(
        &subagents.join(format!("agent-{agent}.jsonl")),
        &[prompt, read],
    );

    testing::import_held_period(&picked.cp, "proj-aaaa", &picked.dir.path().join("home"));

    let child = NativeKey {
        execution_owner_id: "proj-aaaa".into(),
        harness_session_id: SESSION.into(),
        native_agent_id: agent.into(),
    }
    .stable_id();
    let records = image_records(&picked.cfg.store_dir, &format!("trace/{child}"));
    assert_eq!(
        records.len(),
        1,
        "the child's image read was carried across"
    );
    assert_placeholdered(&records[0]);
    assert_eq!(
        records[0]["agentId"], agent,
        "the rest of the record is kept"
    );
}

#[test]
fn an_imported_image_read_is_stored_as_its_placeholder_on_both_sides_of_the_tail() {
    const SESSION: &str = "sess-1";
    let (picked, transcripts) = picked("proj-aaaa", SESSION);
    let tool_use = |id: &str| serde_json::json!([{"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": "dot.png"}}]);
    let answer = |text: &str| serde_json::json!([{"type": "text", "text": text}]);
    write_lines(
        &transcripts.join(format!("{SESSION}.jsonl")),
        &[
            // Exercise the stored-only part of the imported period.
            transcript_line(
                "u-1",
                "2026-08-14T14:00:01.000Z",
                "user",
                serde_json::json!("first question"),
            ),
            transcript_line(
                "a-1",
                "2026-08-14T14:00:02.000Z",
                "assistant",
                tool_use("toolu_1"),
            ),
            transcript_line(
                "r-1",
                "2026-08-14T14:00:03.000Z",
                "user",
                serde_json::json!([image_result("toolu_1")]),
            ),
            transcript_line(
                "a-2",
                "2026-08-14T14:00:04.000Z",
                "assistant",
                answer("first answer"),
            ),
            // Exercise the delivered tail as well as stored history.
            transcript_line(
                "u-2",
                "2026-08-14T14:00:05.000Z",
                "user",
                serde_json::json!("second question"),
            ),
            transcript_line(
                "a-3",
                "2026-08-14T14:00:06.000Z",
                "assistant",
                tool_use("toolu_2"),
            ),
            transcript_line(
                "r-2",
                "2026-08-14T14:00:07.000Z",
                "user",
                serde_json::json!([image_result("toolu_2")]),
            ),
            transcript_line(
                "a-4",
                "2026-08-14T14:00:08.000Z",
                "assistant",
                answer("second answer"),
            ),
        ],
    );

    testing::import_held_period(&picked.cp, "proj-aaaa", &picked.dir.path().join("home"));

    let store = TraceStore::open(&picked.cfg.store_dir, u64::MAX).unwrap();
    let frames = store.range("trace/proj-aaaa", 0, u64::MAX).unwrap();
    drop(store);
    let images: Vec<(u64, serde_json::Value)> = frames
        .into_iter()
        .filter_map(|f| Some((f.seq, f.body?)))
        .filter(|(_, b)| b.to_string().contains("tool_result"))
        .collect();
    assert_eq!(images.len(), 2, "both image reads were imported");
    for (seq, body) in &images {
        assert_eq!(body["type"], "imported", "seq {seq} is an imported record");
        assert_placeholdered(body);
    }
}
