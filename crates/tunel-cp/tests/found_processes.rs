//! Claude Code processes that a resident starts itself, outside Tunel's launcher, were not
//! detected and were absent from the activity map. Such processes are published under their
//! resident as transient rows, and their conversations can be read without granting controls.
//!
//! Unit membership comes from a test table. Real processes run `sleep 300` in separate groups
//! with drop guards. A fake `/proc` permits deterministic PID-reuse checks.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use proto::frame::{Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use proto::payload::{
    Activity, ExecutionKind, FoundTranscript, ModelRow, NativeState, ResidentOrigin,
    FOUND_TRANSCRIPT, MODELS,
};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::ResidentState;
use tunel_cp::store::{TraceStore, MAX_DELIVER_BYTES};
use tunel_cp::testing::{CpBuilder, TestCp};

const ASKED: &str = "phone-a";
const OWNER: &str = "isatools";
const PINNED: &str = "/x/isatoks/origs/claude-code/2.1.226";
const U: &str = "0b4c5f1e-2a3d-4e6f-8a9b-0c1d2e3f4a5b";
const V: &str = "9e8d7c6b-5a49-4382-9170-6f5e4d3c2b1a";
/// The main PID is unrelated to the spawned processes so the scan treats them as nested
/// harnesses.
const UNRELATED_MAIN_PID: i32 = 1;

/// Reports test-defined unit membership. Records and refuses launch or stop calls so
/// assertions can detect them. A worker-thread panic would not fail the calling test.
#[derive(Default, Clone)]
struct UnitTable(
    Arc<Mutex<HashMap<String, Option<UnitPids>>>>,
    Arc<Mutex<Vec<String>>>,
);

/// A unit's main pid and every pid in it.
type UnitPids = (i32, Vec<i32>);

impl UnitTable {
    fn set(&self, owner: &str, pids: Option<Vec<i32>>) {
        self.0
            .lock()
            .unwrap()
            .insert(unit_for(owner), pids.map(|pids| (UNRELATED_MAIN_PID, pids)));
    }
}

impl ResidentLauncher for UnitTable {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        self.1.lock().unwrap().push(format!("launch {}", spec.unit));
        anyhow::bail!("nothing here launches anything (asked for {})", spec.unit)
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        self.1.lock().unwrap().push(format!("stop {unit}"));
        anyhow::bail!("nothing here stops anything (asked for {unit})")
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Alive
    }
    fn unit_processes(&self, unit: &str) -> Option<(i32, Vec<i32>)> {
        self.0.lock().unwrap().get(unit).cloned().flatten()
    }
}

/// One spawned process group, killed and reaped on drop.
struct Group {
    leader: Option<Child>,
    pid: i32,
}

impl Group {
    /// Uses the pinned Claude path as argv[0] with `args` in `cwd`. `CLAUDE_CONFIG_DIR` is
    /// absent unless explicitly supplied.
    fn claude(cwd: &Path, args: &str, config_dir: Option<&str>) -> Group {
        // Bash accepts the harness flags that sleep would reject. Backgrounding sleep prevents
        // exec replacement. The printed PID synchronizes the test with the outer exec.
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(format!(
                "exec -a {PINNED} bash -c 'echo $$; sleep 300 & wait' {args}"
            ))
            .current_dir(cwd)
            .env_remove("CLAUDE_CONFIG_DIR")
            .stdout(Stdio::piped())
            .process_group(0);
        if let Some(dir) = config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }
        let mut leader = cmd.spawn().expect("failed to spawn bash");
        let pid = leader.id() as i32;
        let mut line = String::new();
        BufReader::new(leader.stdout.take().expect("stdout is piped"))
            .read_line(&mut line)
            .expect("reading the printed pid");
        assert_eq!(line.trim(), pid.to_string(), "the script printed {line:?}");
        Group {
            leader: Some(leader),
            pid,
        }
    }

    /// Kills the group and reaps the leader, so its pid is gone from `/proc`.
    fn kill(&mut self) {
        if let Some(mut leader) = self.leader.take() {
            // SAFETY: kill(2) on our own process group; no memory is touched.
            unsafe { libc::kill(-self.pid, libc::SIGKILL) };
            let _ = leader.wait();
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Writes fake process metadata with `start` in stat field 22, a Claude cmdline, `HOME=/home/op`
/// in environ, and a cwd symlink.
fn fake_process(proc_root: &Path, pid: i32, start: u64, cwd: &str, args: &[&str]) {
    let dir = proc_root.join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    write_stat(proc_root, pid, start);
    let mut cmdline = Vec::new();
    for arg in std::iter::once(&PINNED).chain(args) {
        cmdline.extend_from_slice(arg.as_bytes());
        cmdline.push(0);
    }
    std::fs::write(dir.join("cmdline"), cmdline).unwrap();
    std::fs::write(dir.join("environ"), b"HOME=/home/op\0").unwrap();
    std::os::unix::fs::symlink(cwd, dir.join("cwd")).unwrap();
}

/// Uses parent PID 2, unrelated to the unit main process, and puts `start` in stat field 22.
fn write_stat(proc_root: &Path, pid: i32, start: u64) {
    let middle = vec!["0"; 17].join(" ");
    std::fs::write(
        proc_root.join(pid.to_string()).join("stat"),
        format!("{pid} (2.1.226) S 2 {middle} {start} 0 0\n"),
    )
    .unwrap();
}

/// One assistant line naming `label`, padded to exactly `size` bytes including
/// its newline, as the harness writes it.
fn sized_line(label: &str, cwd: &str, session: &str, size: usize) -> String {
    let build = |text: &str| {
        serde_json::json!({
            "parentUuid": null,
            "isSidechain": false,
            "type": "assistant",
            "uuid": format!("uuid-{label}"),
            "timestamp": "2026-10-27T10:00:00.000Z",
            "cwd": cwd,
            "sessionId": session,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }],
            },
        })
        .to_string()
    };
    let bare = build(&format!("{label} "));
    assert!(
        bare.len() < size,
        "a fixture line cannot be made that small"
    );
    let text = format!("{label} {}", "x".repeat(size - 1 - bare.len()));
    let line = build(&text) + "\n";
    assert_eq!(line.len(), size);
    line
}

const LINE: usize = 4096;

/// `projects/<dir>/<session>.jsonl` holding lines labelled `labels`, all
/// recorded in `cwd`.
fn write_transcript(projects: &Path, dir: &str, session: &str, cwd: &str, labels: &[&str]) {
    let text: String = labels
        .iter()
        .map(|l| sized_line(l, cwd, session, LINE))
        .collect();
    std::fs::create_dir_all(projects.join(dir)).unwrap();
    std::fs::write(projects.join(dir).join(format!("{session}.jsonl")), text).unwrap();
}

fn label_of(rec: &serde_json::Value) -> String {
    rec["message"]["content"][0]["text"]
        .as_str()
        .and_then(|t| t.split(' ').next())
        .unwrap_or_default()
        .to_string()
}

struct Fixture {
    cp: TestCp,
    units: UnitTable,
    projects: PathBuf,
    /// The fake `/proc`, for the tests that use one.
    proc_root: PathBuf,
    /// Canonicalize the work directory to match /proc/<pid>/cwd.
    work: PathBuf,
    _dir: tempfile::TempDir,
}

fn fixture_reading(fake_proc: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    let fake_root = dir.path().join("proc");
    std::fs::create_dir_all(&fake_root).unwrap();
    let work = dir.path().join("experiment");
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let units = UnitTable::default();
    let proc_root = if fake_proc {
        fake_root.clone()
    } else {
        PathBuf::from("/proc")
    };
    let launcher = units.clone();
    let scan = (proc_root, projects.clone());
    let cp = CpBuilder::new_temp_with(move |b| {
        b.launcher(Arc::new(launcher)).found_scan(scan.0, scan.1)
    });
    cp.collect_link();
    Fixture {
        cp,
        units,
        projects,
        proc_root: fake_root,
        work,
        _dir: dir,
    }
}

fn fixture() -> Fixture {
    fixture_reading(false)
}

impl Fixture {
    fn rows(&self) -> Vec<ModelRow> {
        self.cp.published_activity().models
    }

    fn found_rows(&self) -> Vec<ModelRow> {
        self.rows()
            .into_iter()
            .filter(|r| r.origin == Some(ResidentOrigin::Found))
            .collect()
    }

    /// A running owner whose unit holds `group`, scanned once.
    fn owner_holding(&self, group: &Group) -> String {
        self.cp.register_running(OWNER);
        self.units.set(OWNER, Some(vec![group.pid]));
        assert!(
            self.cp.refresh_found_processes(),
            "the scan found nothing new"
        );
        self.found_rows()
            .into_iter()
            .next()
            .expect("no found row was published")
            .id
    }

    fn direct_found_answers(&self) -> Vec<(String, Frame)> {
        self.cp
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Direct { device_id, frame } if frame.kind == FOUND_TRANSCRIPT => {
                    Some((device_id, frame))
                }
                _ => None,
            })
            .collect()
    }

    /// Returns the single direct response added by this request.
    fn ask_frame(&self, body: serde_json::Value) -> (String, Frame) {
        let before = self.direct_found_answers().len();
        self.cp
            .deliver(TunToCp::Inbound {
                device_id: ASKED.to_string(),
                frame: inbound(FOUND_TRANSCRIPT, body),
            })
            .unwrap();
        assert!(
            self.cp.wait_for_inbound_workers(),
            "an inbound worker was still running long after the ask"
        );
        let mut answers = self.direct_found_answers();
        assert_eq!(
            answers.len(),
            before + 1,
            "expected exactly one direct answer; the link carried {:?}",
            self.cp.sent()
        );
        answers.pop().unwrap()
    }

    fn ask(&self, body: serde_json::Value) -> FoundTranscript {
        let (_, frame) = self.ask_frame(body);
        serde_json::from_value(frame.body.expect("an answer with no body")).unwrap()
    }

    fn ask_tail(&self, id: &str) -> FoundTranscript {
        self.ask(serde_json::json!({ "model_id": id, "nonce": "f-1" }))
    }
}

fn inbound(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn control_log(cp: &TestCp) -> (String, Option<(u64, u64)>) {
    let store = TraceStore::open(&cp.cfg.store_dir, u64::MAX).unwrap();
    let text = std::fs::read_to_string(store.channel_path("control")).unwrap_or_default();
    (text, store.seq_bounds("control").unwrap())
}

#[track_caller]
fn assert_refused(answer: &FoundTranscript, word: &str) {
    assert_eq!(answer.refused.as_deref(), Some(word), "answered {answer:?}");
    assert!(answer.records.is_empty(), "a refusal carried records");
}

// Claude processes launched by residents were absent from the map. Publish a found
// process under the running resident whose unit contains it.
#[test]
fn a_claude_found_in_a_running_residents_unit_is_published_under_it() {
    let f = fixture();
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), None);
    f.owner_holding(&claude);

    let rows = f.found_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    let start = tunel_cp::found::start_time(Path::new("/proc"), claude.pid).unwrap();
    assert_eq!(row.id, format!("found/{OWNER}/{}-{start}", claude.pid));
    assert_eq!(row.parent_id.as_deref(), Some(OWNER));
    assert_eq!(row.execution_kind, Some(ExecutionKind::Native));
    assert_eq!(row.native_state, Some(NativeState::Running));
    assert_eq!(row.state, "running");
    assert_eq!(row.origin, Some(ResidentOrigin::Found));
    assert_eq!(row.native_task_label, None);
    assert_eq!(row.name.as_deref(), Some("experiment"));
    let caps = row.capabilities.unwrap();
    assert!(!caps.coordinator && !caps.can_spawn, "{caps:?}");
    let native = row.native_capabilities.unwrap();
    assert!(
        !native.direct_input
            && !native.cooperative_cancel
            && !native.context_usage
            && !native.model_selection
            && !native.compaction
            && !native.file_root,
        "{native:?}"
    );
    let owner = f.rows().into_iter().find(|r| r.id == OWNER).unwrap();
    assert_eq!(row.workspace_id, owner.workspace_id);
}

// Claude processes launched by residents were absent from the map. Remove each found row
// after its process exits.
#[test]
fn a_found_row_disappears_when_its_process_exits() {
    let f = fixture();
    let mut claude = Group::claude(&f.work, "", None);
    f.owner_holding(&claude);

    claude.kill();
    assert!(f.cp.refresh_found_processes(), "the exit changed nothing");
    assert_eq!(f.found_rows(), vec![]);
}

// Claude processes launched by residents were absent from the map. Keep found rows
// transient rather than writing them to the registry.
#[test]
fn found_rows_are_never_written_to_the_registry() {
    let f = fixture();
    let claude = Group::claude(&f.work, "", None);
    f.owner_holding(&claude);
    // Also publish through the heartbeat path, which persists the registry activity summary.
    let _ = f.rows();
    let text = std::fs::read_to_string(&f.cp.cfg.registry_path).unwrap();
    assert!(!text.contains("found/"), "{text}");
}

// Claude processes launched by residents were absent from the map. Publish found rows
// only while their owning resident is running.
#[test]
fn found_rows_of_an_owner_that_is_not_running_are_not_published() {
    let f = fixture();
    let claude = Group::claude(&f.work, "", None);
    f.owner_holding(&claude);

    tunel_cp::testing::set_resident_state(&f.cp, OWNER, ResidentState::Stopped).unwrap();
    assert_eq!(f.found_rows(), vec![]);
}

// Claude processes launched by residents were absent from the map. Publish the same found
// rows through immediate and heartbeat activity updates.
#[test]
fn publish_now_carries_the_same_found_rows() {
    let f = fixture();
    let claude = Group::claude(&f.work, "", None);
    f.owner_holding(&claude);
    let heartbeat: Vec<ModelRow> = f.found_rows();

    f.cp.forget_published_models();
    f.cp.publish_models_now();
    let bodies = f.cp.collect_link().bodies(MODELS);
    let now: Activity = serde_json::from_value(bodies.last().cloned().unwrap()).unwrap();
    let now: Vec<ModelRow> = now
        .models
        .into_iter()
        .filter(|r| r.origin == Some(ResidentOrigin::Found))
        .collect();
    assert_eq!(now.len(), 1);
    assert_eq!(now, heartbeat);
}

// Claude processes launched by residents were absent from the map. Publish no found rows
// when the launcher cannot report the unit's processes.
#[test]
fn a_unit_with_no_processes_reported_publishes_no_found_rows() {
    let f = fixture();
    let claude = Group::claude(&f.work, "", None);
    f.owner_holding(&claude);

    f.units.set(OWNER, None);
    assert!(f.cp.refresh_found_processes());
    assert_eq!(f.found_rows(), vec![]);
}

/// A process with a session id whose default-location transcript holds three
/// records, recorded in its own working directory.
fn running_session(f: &Fixture) -> (Group, String) {
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), None);
    write_transcript(
        &f.projects,
        "-x-experiment",
        U,
        f.work.to_str().unwrap(),
        &["r0", "r1", "r2"],
    );
    let id = f.owner_holding(&claude);
    (claude, id)
}

// Transcript reads must not consume control-log sequence numbers or persist conversation
// bytes.
// A found transcript answer goes directly to the requesting device with `seq: 0`.
#[test]
fn a_found_transcript_answer_is_direct_seq_zero_and_never_stored() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    let (before_bytes, before_seqs) = control_log(&f.cp);
    assert!(
        !before_bytes.is_empty(),
        "the control log is empty, so 'unchanged' would say nothing"
    );

    let (device, frame) = f.ask_frame(serde_json::json!({ "model_id": id, "nonce": "f-1" }));

    assert_eq!(control_log(&f.cp), (before_bytes, before_seqs));
    assert_eq!(device, ASKED);
    assert_eq!(frame.seq, 0);
    assert_eq!(frame.channel, "control");
    let answer: FoundTranscript = serde_json::from_value(frame.body.unwrap()).unwrap();
    assert_eq!(answer.refused, None, "{answer:?}");
    assert_eq!(answer.model_id, id);
    assert_eq!(answer.nonce.as_deref(), Some("f-1"));
    let labels: Vec<String> = answer.records.iter().map(label_of).collect();
    assert_eq!(labels, ["r0", "r1", "r2"]);
    assert_eq!(answer.from, 0);
    assert_eq!(answer.end, 3 * LINE as u64);
    assert_eq!(answer.size, 3 * LINE as u64);
    // Omit harness metadata that the phone does not render.
    assert!(
        answer.records[0].get("cwd").is_none(),
        "{:?}",
        answer.records[0]
    );
    // Preserve timestamps for display.
    assert_eq!(
        answer.records[0]["timestamp"], "2026-10-27T10:00:00.000Z",
        "{:?}",
        answer.records[0]
    );
}

// A found transcript frame must fit the link budget with the widest id and nonce.
#[test]
fn a_found_transcript_frame_fits_the_link_at_its_widest() {
    let f = fixture_reading(true);
    let (pid, start) = (4242, 777);
    let tail = format!("/{pid}-{start}");
    let owner = "o".repeat(tunel_cp::read::MAX_STAMPED_BYTES - "found/".len() - tail.len());
    let id = format!("found/{owner}{tail}");
    assert_eq!(id.len(), tunel_cp::read::MAX_STAMPED_BYTES);
    let nonce = "n".repeat(proto::payload::MAX_NONCE_BYTES);
    let cwd = "/home/op/project";
    fake_process(&f.proc_root, pid, start, cwd, &["--session-id", U]);
    f.cp.register_running(&owner);
    f.units.set(&owner, Some(vec![pid]));
    assert!(f.cp.refresh_found_processes());

    // Vary line sizes so a nearly full page exposes any budget that omits the frame envelope.
    let mut largest = 0;
    for size in (LINE..LINE + 600).step_by(13) {
        let lines = 3 * 1024 * 1024 / size;
        let text: String = (0..lines)
            .map(|i| sized_line(&format!("r{i}"), cwd, U, size))
            .collect();
        std::fs::create_dir_all(f.projects.join("-home-op-project")).unwrap();
        std::fs::write(
            f.projects
                .join("-home-op-project")
                .join(format!("{U}.jsonl")),
            text,
        )
        .unwrap();
        let (_, frame) = f.ask_frame(serde_json::json!({ "model_id": id, "nonce": nonce }));
        let bytes = serde_json::to_string(&frame).unwrap().len();
        let answer: FoundTranscript = serde_json::from_value(frame.body.unwrap()).unwrap();
        assert_eq!(answer.refused, None, "{answer:?}");
        assert!(
            answer.records.len() > 1,
            "a page of one record says nothing"
        );
        assert!(
            bytes <= MAX_DELIVER_BYTES,
            "a {size}-byte-line page serialized to {bytes} bytes, past the \
             {MAX_DELIVER_BYTES} the link delivers"
        );
        largest = largest.max(bytes);
    }
    // Ensure the fixture approaches the budget closely enough to expose envelope overhead.
    assert!(largest > MAX_DELIVER_BYTES - 2 * LINE, "{largest}");
}

// A found transcript request must return only the named session's file.
#[test]
fn a_found_transcript_serves_only_that_sessions_file() {
    let f = fixture();
    let cwd = f.work.to_str().unwrap().to_string();
    write_transcript(&f.projects, "-x-experiment", V, &cwd, &["v0", "v1"]);
    let (_claude, id) = running_session(&f);

    let answer = f.ask_tail(&id);
    let labels: Vec<String> = answer.records.iter().map(label_of).collect();
    assert_eq!(labels, ["r0", "r1", "r2"]);
}

// A transcript with the same UUID from another directory must be refused as `unreadable`.
#[test]
fn a_same_uuid_transcript_from_another_directory_is_unreadable() {
    let f = fixture();
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), None);
    write_transcript(&f.projects, "-elsewhere", U, "/somewhere/else", &["r0"]);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "unreadable");
}

// A default-location transcript must not bypass the refusal for a custom `CLAUDE_CONFIG_DIR`.
#[test]
fn a_custom_config_dir_is_not_saved_even_with_a_default_transcript_present() {
    let f = fixture();
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), Some("/elsewhere"));
    write_transcript(&f.projects, "x", U, f.work.to_str().unwrap(), &["r0"]);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "not_saved");
    assert_eq!(f.found_rows().len(), 1, "the row went with the transcript");
}

// A default-location transcript must not bypass `--no-session-persistence`.
#[test]
fn no_session_persistence_is_not_saved_even_with_a_default_transcript_present() {
    let f = fixture();
    let claude = Group::claude(
        &f.work,
        &format!("--session-id {U} --no-session-persistence"),
        None,
    );
    write_transcript(&f.projects, "x", U, f.work.to_str().unwrap(), &["r0"]);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "not_saved");
    assert_eq!(f.found_rows().len(), 1, "the row went with the transcript");
}

// When persistence is disabled, return `not_saved` before checking for a session id.
#[test]
fn no_session_persistence_without_a_session_id_is_not_saved() {
    let f = fixture();
    let claude = Group::claude(&f.work, "-p hi --no-session-persistence", None);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "not_saved");
}

// A found process with no session id must answer `no_session_id`.
#[test]
fn a_process_with_no_session_id_answers_no_session_id() {
    let f = fixture();
    let claude = Group::claude(&f.work, "-p hi", None);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "no_session_id");
}

// A found session whose transcript is not written yet must answer `no_transcript_yet`.
#[test]
fn a_session_with_no_transcript_yet_answers_no_transcript_yet() {
    let f = fixture();
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), None);
    let id = f.owner_holding(&claude);

    assert_refused(&f.ask_tail(&id), "no_transcript_yet");
}

// A transcript request after process exit must answer `gone` without another scan.
#[test]
fn asking_after_the_process_exited_answers_gone_without_a_refresh() {
    let f = fixture();
    let (mut claude, id) = running_session(&f);
    claude.kill();

    assert_refused(&f.ask_tail(&id), "gone");
}

// Changing stat start time simulates PID reuse without requiring another scan.
// A transcript request for a reused PID must answer `gone` without another scan.
#[test]
fn a_reused_pid_answers_gone_without_a_refresh() {
    let f = fixture_reading(true);
    let (pid, start) = (4242, 777);
    let cwd = "/home/op/project";
    fake_process(&f.proc_root, pid, start, cwd, &["--session-id", U]);
    write_transcript(&f.projects, "-home-op-project", U, cwd, &["r0"]);
    f.cp.register_running(OWNER);
    f.units.set(OWNER, Some(vec![pid]));
    assert!(f.cp.refresh_found_processes());
    let id = format!("found/{OWNER}/{pid}-{start}");
    assert_eq!(
        f.ask_tail(&id).refused,
        None,
        "the session was readable before"
    );

    write_stat(&f.proc_root, pid, start + 1);
    assert_refused(&f.ask_tail(&id), "gone");
}

// A transcript request after the owner stops must answer `gone` without another scan.
#[test]
fn asking_after_the_owner_stopped_answers_gone_without_a_refresh() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    tunel_cp::testing::set_resident_state(&f.cp, OWNER, ResidentState::Stopped).unwrap();

    assert_refused(&f.ask_tail(&id), "gone");
}

// A transcript request must answer `gone` when the PID is no longer in the owner's unit.
#[test]
fn a_pid_no_longer_in_the_owners_unit_answers_gone() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    f.units.set(OWNER, Some(vec![]));

    assert_refused(&f.ask_tail(&id), "gone");
}

// A transcript request with both `before` and `after` cursors must answer `unreadable`.
#[test]
fn before_and_after_together_are_unreadable() {
    let f = fixture();
    let (_claude, id) = running_session(&f);

    let answer = f.ask(serde_json::json!({
        "model_id": id, "before": 4096, "after": 0, "nonce": "f-2",
    }));
    assert_refused(&answer, "unreadable");
    assert_eq!(answer.nonce.as_deref(), Some("f-2"));
}

// The `before` and `after` cursors must page from a reported line start.
#[test]
fn before_and_after_page_from_a_reported_line_start() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    let at = LINE as u64;

    let older = f.ask(serde_json::json!({ "model_id": id, "before": at }));
    let newer = f.ask(serde_json::json!({ "model_id": id, "after": at }));
    assert_eq!(
        older.records.iter().map(label_of).collect::<Vec<_>>(),
        ["r0"]
    );
    assert_eq!(
        newer.records.iter().map(label_of).collect::<Vec<_>>(),
        ["r1", "r2"]
    );
}

// A transcript request with no free worker must answer `busy`.
#[test]
fn a_found_transcript_with_no_worker_free_answers_busy() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    let held = tunel_cp::testing::hold_all_worker_slots(&f.cp);

    // Call deliver directly: ask waits for workers to finish, but this test holds every slot.
    // The busy response is queued before deliver returns.
    f.cp.deliver(TunToCp::Inbound {
        device_id: ASKED.to_string(),
        frame: inbound(
            FOUND_TRANSCRIPT,
            serde_json::json!({ "model_id": id, "nonce": "f-1" }),
        ),
    })
    .unwrap();
    let answers = f.direct_found_answers();
    assert_eq!(answers.len(), 1, "{:?}", f.cp.sent());
    let (device, frame) = answers.into_iter().next().unwrap();
    assert_eq!(device, ASKED);
    let answer: FoundTranscript = serde_json::from_value(frame.body.unwrap()).unwrap();
    assert_refused(&answer, "busy");
    assert_eq!(answer.nonce.as_deref(), Some("f-1"));
    drop(held);
}

// A found id must not grant file-explorer access to the transcript.
// A found id permits transcript requests, but must not authorize file-explorer reads.
#[test]
fn a_read_naming_a_found_id_is_still_refused() {
    let f = fixture();
    let (_claude, id) = running_session(&f);
    let file = format!("-x-experiment/{U}.jsonl");

    let directs = |cp: &TestCp| -> Vec<Frame> {
        cp.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Direct { frame, .. } => Some(frame),
                _ => None,
            })
            .collect()
    };
    for path in ["", file.as_str()] {
        let before = directs(&f.cp).len();
        f.cp.deliver(TunToCp::Inbound {
            device_id: ASKED.to_string(),
            frame: inbound(
                "read",
                serde_json::json!({ "model_id": id, "path": path, "nonce": "r-1" }),
            ),
        })
        .unwrap();
        assert!(f.cp.wait_for_inbound_workers());
        // Require a new response for each read. Otherwise the second iteration could accept
        // the first response again.
        let answers = directs(&f.cp);
        assert_eq!(answers.len(), before + 1, "{path:?}: {answers:?}");
        let frame = answers.last().unwrap();
        assert_eq!(frame.kind, "file_listing", "{path:?}: {frame:?}");
        let answer = frame.body.clone().unwrap();
        assert!(
            answer.get("error").is_some_and(|e| e.is_string()),
            "a read naming a found id was served: {answer}"
        );
        assert!(
            answer["entries"].as_array().is_none_or(|e| e.is_empty()),
            "{answer}"
        );
    }
}

/// A signed command as `tunneld` forwards it: fresh, validly signed, with the
/// envelope naming no session.
fn signed_command(kind: &str, payload: serde_json::Value) -> Frame {
    Frame {
        body: Some(proto::identity::signed_body(
            &proto::identity::Keys::generate(),
            &payload,
        )),
        ..inbound(kind, serde_json::Value::Null)
    }
}

/// Every frame that crossed the link whose body names `nonce`, as
/// `(kind, body)`.
fn answers_naming(cp: &TestCp, nonce: &str) -> Vec<(String, serde_json::Value)> {
    cp.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Deliver { frame, .. } | CpToTun::Direct { frame, .. } => Some(frame),
            _ => None,
        })
        .filter_map(|f| {
            let body = f.body?;
            body.to_string()
                .contains(&format!("\"{nonce}\""))
                .then_some((f.kind, body))
        })
        .collect()
}

// Signed bodies can name found ids even though those ids contain `/`. Refuse controls because
// found ids have no registry record or shim. Never route them to the owner.
// Found rows have no controls. Commands naming a found id must not control its process or
// its owning resident.
#[test]
fn a_signed_command_naming_a_found_id_controls_nothing() {
    let f = fixture();
    let (claude, id) = running_session(&f);
    let now = proto::frame::now_ms();
    let commands = [
        (
            "stop",
            serde_json::json!({"action": "stop", "model_id": id, "nonce": "c-stop", "issued_at": now}),
        ),
        (
            "stop",
            serde_json::json!({"action": "stop", "model_id": id, "mode": "interrupt", "nonce": "c-interrupt", "issued_at": now}),
        ),
        (
            "forget",
            serde_json::json!({"action": "forget", "model_id": id, "nonce": "c-forget", "issued_at": now}),
        ),
        (
            "compact",
            serde_json::json!({"action": "compact", "model_id": id, "nonce": "c-compact", "issued_at": now}),
        ),
        (
            "set_harness_model",
            serde_json::json!({"action": "set_harness_model", "model_id": id, "harness_model": "sonnet", "nonce": "c-model", "issued_at": now}),
        ),
        (
            "cancel_native",
            serde_json::json!({"action": "cancel_native", "model_id": id, "native_generation": 0, "nonce": "c-cancel", "issued_at": now}),
        ),
        (
            "approval_response",
            serde_json::json!({"action": "approval_response", "model_id": id, "request_id": "r-1", "decision": "allow", "nonce": "c-approval", "issued_at": now}),
        ),
        (
            "resume",
            serde_json::json!({"action": "resume", "model_id": id, "nonce": "c-resume", "issued_at": now}),
        ),
    ];
    for (kind, payload) in &commands {
        f.cp.deliver(TunToCp::Inbound {
            device_id: ASKED.to_string(),
            frame: signed_command(kind, payload.clone()),
        })
        .unwrap();
        assert!(f.cp.wait_for_inbound_workers());
    }
    // Chat carries the target id in its unsigned body.
    f.cp.deliver(TunToCp::Inbound {
        device_id: ASKED.to_string(),
        frame: inbound(
            "chat",
            serde_json::json!({"model_id": id, "text": "hello", "nonce": "c-chat"}),
        ),
    })
    .unwrap();
    assert!(f.cp.wait_for_inbound_workers());

    // Each command must return its own refusal type for the missing registry record or shim.
    let expected = [
        (
            "c-stop",
            "stop_ack",
            "result",
            serde_json::json!("not-found"),
        ),
        (
            "c-interrupt",
            "stop_ack",
            "result",
            serde_json::json!("not-found"),
        ),
        (
            "c-forget",
            "forget_ack",
            "result",
            serde_json::json!("not-found"),
        ),
        (
            "c-compact",
            "compact_ack",
            "result",
            serde_json::json!("failed"),
        ),
        (
            "c-model",
            "harness_model_ack",
            "result",
            serde_json::json!("refused"),
        ),
        (
            "c-cancel",
            "cancel_native_ack",
            "result",
            serde_json::json!("not-found"),
        ),
        (
            "c-approval",
            "approval_ack",
            "result",
            serde_json::json!("stale"),
        ),
        (
            "c-resume",
            "resume_ack",
            "result",
            serde_json::json!("not-found"),
        ),
        ("c-chat", "chat_ack", "delivered", serde_json::json!(false)),
    ];
    for (nonce, kind, field, word) in expected {
        let answers = answers_naming(&f.cp, nonce);
        assert_eq!(answers.len(), 1, "{nonce}: {answers:?}");
        let (got_kind, body) = &answers[0];
        assert_eq!(got_kind, kind, "{nonce}: {body}");
        assert_eq!(body[field], word, "{nonce}: {body}");
    }
    assert_eq!(
        *f.units.1.lock().unwrap(),
        Vec::<String>::new(),
        "a command naming a found id reached the launcher"
    );
    assert!(
        tunel_cp::found::start_time(Path::new("/proc"), claude.pid).is_some(),
        "the found process was killed"
    );
    let owner = f.rows().into_iter().find(|r| r.id == OWNER).unwrap();
    assert_eq!(owner.state, "running", "the owner was moved");
    assert_eq!(f.found_rows().len(), 1);
}

/// Atomically replaces fake /proc/<pid>/cwd so probes never observe a temporary absence.
fn repoint_cwd(proc_root: &Path, pid: i32, target: Option<&str>) {
    let dir = proc_root.join(pid.to_string());
    let next = dir.join("cwd.next");
    match target {
        Some(t) => std::os::unix::fs::symlink(t, &next).unwrap(),
        // A regular file makes read_link fail.
        None => std::fs::write(&next, b"").unwrap(),
    }
    std::fs::rename(&next, dir.join("cwd")).unwrap();
}

// Revalidate cwd when reading the transcript. A cached scan directory must not authorize a
// transcript after the process changes directories.
// A transcript request must revalidate the process's current working directory.
#[test]
fn the_working_directory_is_read_when_asked() {
    let f = fixture_reading(true);
    let (pid, start) = (4242, 777);
    let cwd = "/home/op/project";
    fake_process(&f.proc_root, pid, start, cwd, &["--session-id", U]);
    write_transcript(&f.projects, "-home-op-project", U, cwd, &["r0"]);
    f.cp.register_running(OWNER);
    f.units.set(OWNER, Some(vec![pid]));
    assert!(f.cp.refresh_found_processes());
    let id = format!("found/{OWNER}/{pid}-{start}");
    assert_eq!(f.ask_tail(&id).refused, None, "readable before the move");

    repoint_cwd(&f.proc_root, pid, Some("/home/op/elsewhere"));
    assert_refused(&f.ask_tail(&id), "unreadable");

    repoint_cwd(&f.proc_root, pid, Some(cwd));
    assert_eq!(f.ask_tail(&id).refused, None, "readable once it moved back");

    repoint_cwd(&f.proc_root, pid, None);
    assert_refused(&f.ask_tail(&id), "unreadable");
}

/// The 8x8 PNG a harness was measured reading.
const DOT_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC";

/// A `user` line recorded in `cwd` whose `tool_result` carries `data` as a
/// PNG beside the words `beside`, with the transcript's `toolUseResult`
/// carrying it a second time when `with_tool_use_result`.
fn image_line(
    cwd: &str,
    uuid: &str,
    data: &str,
    beside: &str,
    with_tool_use_result: bool,
) -> String {
    let mut line = serde_json::json!({
        "parentUuid": null,
        "isSidechain": false,
        "type": "user",
        "uuid": uuid,
        "timestamp": "2026-10-27T10:00:01.000Z",
        "cwd": cwd,
        "sessionId": U,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": [
                { "type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": data,
                }},
                { "type": "text", "text": beside },
            ]},
        ]},
    });
    if with_tool_use_result {
        line["toolUseResult"] = serde_json::json!({
            "type": "image",
            "file": { "base64": data, "type": "image/png", "originalSize": 75 },
        });
    }
    line.to_string() + "\n"
}

// Found transcripts use the same image placeholders as resident traces, including a
// screenshot-sized line above the page budget. No image base64 may reach the answer frame.
#[test]
fn a_found_conversation_shows_an_image_as_its_placeholder() {
    let f = fixture();
    let claude = Group::claude(&f.work, &format!("--session-id {U}"), None);
    let cwd = f.work.to_str().unwrap();
    // 86,016 decoded bytes: 84 KB, as base64 with no padding.
    let screenshot = "A".repeat(86_016 / 3 * 4);
    let text = sized_line("r0", cwd, U, LINE)
        + &image_line(cwd, "uuid-dot", DOT_PNG, "beside the dot", false)
        + &image_line(cwd, "uuid-shot", &screenshot, "beside the shot", true);
    let dir = f.projects.join("-x-experiment");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{U}.jsonl")), text).unwrap();
    let id = f.owner_holding(&claude);

    let (_, frame) = f.ask_frame(serde_json::json!({ "model_id": id, "nonce": "f-1" }));
    let wire = serde_json::to_string(&frame).unwrap();
    let answer: FoundTranscript = serde_json::from_value(frame.body.unwrap()).unwrap();
    assert_eq!(answer.refused, None, "{answer:?}");
    assert_eq!(answer.too_large, None, "{answer:?}");
    assert_eq!(answer.records.len(), 3, "{answer:?}");
    let inner = |i: usize| answer.records[i]["message"]["content"][0]["content"].clone();
    assert_eq!(
        inner(1),
        serde_json::json!([
            { "type": "text", "text": "Image (png, 1 KB) not shown." },
            { "type": "text", "text": "beside the dot" },
        ])
    );
    assert_eq!(
        inner(2),
        serde_json::json!([
            { "type": "text", "text": "Image (png, 84 KB) not shown." },
            { "type": "text", "text": "beside the shot" },
        ])
    );
    assert!(
        !wire.contains("iVBORw0KGgo"),
        "the PNG reached the device: {wire}"
    );
    assert!(
        !wire.contains("AAAAAAAA"),
        "the screenshot's base64 reached the device"
    );
}
