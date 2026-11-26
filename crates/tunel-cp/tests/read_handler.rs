//! Test dispatcher routing in addition to the pure reader tests in
//! `tests/read.rs`. Assert delivery to the requesting device and absence from
//! the control log together: dropping the answer satisfies only the latter,
//! and storing before delivery satisfies only the former.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use proto::frame::{Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{deliver_and_settle, CpBuilder, TestCp};

const ASKED: &str = "phone-a";

/// Panic on launch or stop so a read cannot acquire process side effects
/// without failing these tests.
struct NeverLaunches;

impl ResidentLauncher for NeverLaunches {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("a read must not launch anything (asked for {})", spec.unit);
    }
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        panic!("a read must not stop anything (asked for {unit})");
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, unit: &str) -> Liveness {
        Liveness::Unknown(format!("this double launches nothing, including {unit}"))
    }
}

fn cp_for_test(launcher: Arc<dyn ResidentLauncher>) -> TestCp {
    let t = CpBuilder::new_temp_with(|b| b.launcher(launcher));
    t.collect_link();
    t
}

/// Bypass `start_resident` to test reads of existing sessions. Release the
/// registry file lock before returning so the daemon's transaction can acquire it.
fn register(cp: &TestCp, model_id: &str, dir: &Path) {
    let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
    registry
        .insert(ResidentRecord {
            model_id: model_id.to_string(),
            unit: unit_for(model_id),
            dir: dir.to_path_buf(),
            mandate_path: dir.join("agents/mandate.md"),
            session_id: None,
            state: ResidentState::Running,
            last_trace_ts: 0,
            disk_bytes: 0,
            reason: None,
            created_at: 0,
            state_since: 0,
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

/// The boundary admits `read` through the Noise session without a signature
/// and forwards its body without parsing it.
fn read_frame(body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: "read".into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn direct_answers(cp: &TestCp) -> Vec<(String, Frame)> {
    cp.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } => Some((device_id, frame)),
            _ => None,
        })
        .collect()
}

fn one_direct_answer(cp: &TestCp) -> (String, Frame) {
    let answers = direct_answers(cp);
    assert_eq!(
        answers.len(),
        1,
        "expected exactly one direct answer; the link carried {:?}",
        cp.sent()
    );
    answers.into_iter().next().unwrap()
}

fn body_of(frame: &Frame) -> serde_json::Value {
    frame.body.clone().expect("an answer with no body at all")
}

/// The helper uses `TraceStore`'s path mapping because channel names are
/// percent-encoded. It reads JSONL as text so assertion failures show records
/// rather than byte arrays.
fn control_log(cp: &TestCp) -> (String, Option<(u64, u64)>) {
    let store = TraceStore::open(&cp.cfg.store_dir, u64::MAX).unwrap();
    let path: PathBuf = store.channel_path("control");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    (text, store.seq_bounds("control").unwrap())
}

fn session_with_a_file(cp: &TestCp, model_id: &str) -> PathBuf {
    let dir = cp.dir.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.md"), "what the resident wrote down\n").unwrap();
    register(cp, model_id, &dir);
    dir
}

/// Seed an existing control log so an unchanged-log assertion tests actual
/// contents. A browse answer is stored and broadcast on `control`, whereas
/// file contents from a read must be delivered directly.
fn a_browse_leaves_a_record(cp: &TestCp) {
    deliver_and_settle(
        &cp.cp,
        ASKED,
        Frame {
            kind: "browse".into(),
            body: Some(serde_json::json!({ "path": "/wherever", "nonce": "b-1" })),
            ..read_frame(serde_json::Value::Null)
        },
    );
}

/// Publishing a read answer would persist file contents in `control` and
/// broadcast them to other devices. History and sequence-bound requests load
/// the entire retained channel into memory. Check both an unchanged log and
/// direct delivery: either condition alone would permit a broken handler.
#[test]
fn a_read_answers_the_asking_device_and_leaves_the_control_log_untouched() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    session_with_a_file(&cp, "m1");
    a_browse_leaves_a_record(&cp);

    let (before_bytes, before_seqs) = control_log(&cp);
    assert!(
        !before_bytes.is_empty() && before_seqs.is_some(),
        "the control log is empty before the read, so 'unchanged' afterwards \
         would be a statement about nothing"
    );

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({ "model_id": "m1", "path": "", "nonce": "r-1" })),
    );

    // Check storage first so an accidental publish fails on the log contents
    // before it can fail on the number of delivered answers.
    let (after_bytes, after_seqs) = control_log(&cp);
    assert_eq!(
        after_bytes, before_bytes,
        "the read's answer was written into the control-channel log, which \
         nothing prunes and every restart reads whole"
    );
    assert_eq!(
        after_seqs, before_seqs,
        "the control channel's sequence advanced, so something was stored at it"
    );

    // The collector records messages that crossed the link, rather than
    // messages still queued in the outbox.
    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(
        device_id, ASKED,
        "a read's answer carries the operator's file contents; it went to a \
         device that did not ask for it"
    );
    assert_eq!(frame.kind, "file_listing");
    assert_eq!(frame.channel, "control");
    // A direct answer has no stored sequence. A large placeholder would make
    // the app request nonexistent control history through gap detection.
    assert_eq!(
        frame.seq, 0,
        "a direct answer carried a sequence, which the phone reads as a gap in \
         the control channel"
    );
    let body = body_of(&frame);
    assert_eq!(body["model_id"], "m1");
    assert_eq!(
        body["nonce"], "r-1",
        "the read's own token was not echoed, so two reads in flight cannot be \
         told apart"
    );
    let names: Vec<&str> = body["entries"]
        .as_array()
        .expect("a listing with no entries array")
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["notes.md"]);
}

/// Answer missing-session reads immediately so the app can report the error
/// without waiting for its read deadline.
#[test]
fn a_read_for_a_session_that_does_not_exist_is_answered_rather_than_dropped() {
    let cp = cp_for_test(Arc::new(NeverLaunches));

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({ "model_id": "ghost", "path": "", "nonce": "r-2" })),
    );

    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(device_id, ASKED);
    assert_eq!(frame.kind, "file_listing");
    let body = body_of(&frame);
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "a read of a session that does not exist came back without saying so: {body}"
    );
    assert_eq!(body["entries"], serde_json::json!([]));
    assert_eq!(body["nonce"], "r-2");
}

/// Send containment refusals to the device. Logging alone would leave the
/// app unable to distinguish a refused path from a delayed answer.
#[test]
fn a_path_outside_the_session_root_comes_back_as_an_answer() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    let dir = session_with_a_file(&cp, "m1");
    let outside = dir.parent().unwrap().join("secret.txt");
    std::fs::write(&outside, "the operator's private notes").unwrap();

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({
            "model_id": "m1",
            "path": "../secret.txt",
            "offset": 0,
            "nonce": "r-3",
        })),
    );

    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(device_id, ASKED);
    assert_eq!(frame.kind, "file_window");
    let body = body_of(&frame);
    assert_eq!(
        body["refused"], "unreadable",
        "a path climbing out of the session root was not refused: {body}"
    );
    assert_eq!(body["text"], "");
    assert_eq!(body["nonce"], "r-3");
    assert!(
        !serde_json::to_string(&frame).unwrap().contains("private"),
        "the file outside the session root crossed the link anyway"
    );
}

/// The app advances through a file by adding `length` to `offset`. Dropping
/// the requested offset would repeatedly return the file's first window.
#[test]
fn a_window_is_answered_at_the_offset_the_read_named() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    let dir = cp.dir.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("log.txt"), "0123456789").unwrap();
    register(&cp, "m1", &dir);

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({
            "model_id": "m1",
            "path": "log.txt",
            "offset": 4,
            "nonce": "r-5",
        })),
    );

    let (_, frame) = one_direct_answer(&cp);
    assert_eq!(frame.kind, "file_window");
    let body = body_of(&frame);
    assert_eq!(body["offset"], 4, "{body}");
    assert_eq!(body["text"], "456789");
    assert_eq!(body["length"], 6);
    assert_eq!(body["total"], 10, "the whole file's size sizes the rail");
    assert_eq!(body["path"], "log.txt");
    assert_eq!(body["nonce"], "r-5");
}

/// Determine file or directory kind on the server. Extensions and trailing
/// slashes cannot reliably tell the app what exists. Treat `offset` only as
/// a file position, defaulting to zero when absent, to avoid an erroneous
/// listing and a second request before opening a typed file path.
#[test]
fn a_read_with_no_offset_on_a_path_naming_a_file_opens_the_reader_at_its_top() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    session_with_a_file(&cp, "m1");

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({ "model_id": "m1", "path": "notes.md", "nonce": "r-6" })),
    );

    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(device_id, ASKED);
    assert_eq!(
        frame.kind, "file_window",
        "a path naming a file was not answered with the reader: {:?}",
        frame.body
    );
    let body = body_of(&frame);
    assert_eq!(body["refused"], serde_json::Value::Null, "{body}");
    assert_eq!(
        body["offset"], 0,
        "a read that named no offset opened somewhere other than the top: {body}"
    );
    assert_eq!(body["text"], "what the resident wrote down\n");
    assert_eq!(body["path"], "notes.md");
    assert_eq!(body["nonce"], "r-6");
}

/// The file test alone would accept a handler that always returns windows.
/// Check directory listings too so folders remain accessible.
#[test]
fn a_read_with_no_offset_on_a_directory_still_lists_it() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    let dir = session_with_a_file(&cp, "m1");
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    std::fs::write(dir.join("notes/plan.md"), "one step at a time\n").unwrap();

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({ "model_id": "m1", "path": "notes", "nonce": "r-8" })),
    );

    let (_, frame) = one_direct_answer(&cp);
    assert_eq!(
        frame.kind, "file_listing",
        "a path naming a directory was not listed: {:?}",
        frame.body
    );
    let body = body_of(&frame);
    assert_eq!(body["error"], serde_json::Value::Null, "{body}");
    let names: Vec<&str> = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["plan.md"]);
    assert_eq!(body["path"], "notes");
    assert_eq!(body["nonce"], "r-8");
}

/// Kind resolution must use `resolve_within`, just as window opening does.
/// Joining the root and supplied path without containment validation would
/// inspect files outside the resident's root.
#[test]
fn a_typed_path_climbing_out_of_the_root_is_refused_before_its_kind_is_settled() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    let dir = session_with_a_file(&cp, "m1");
    std::fs::write(
        dir.parent().unwrap().join("secret.txt"),
        "the operator's private notes",
    )
    .unwrap();

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(
            serde_json::json!({ "model_id": "m1", "path": "../secret.txt", "nonce": "r-9" }),
        ),
    );

    let (_, frame) = one_direct_answer(&cp);
    assert_eq!(
        frame.kind, "file_listing",
        "a path that resolves to nothing this session may reach was settled as a file: {:?}",
        frame.body
    );
    let body = body_of(&frame);
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "a path outside the root was not refused: {body}"
    );
    assert!(
        !serde_json::to_string(&frame).unwrap().contains("private"),
        "the file outside the session root crossed the link anyway"
    );
}

/// The echoed path can exceed the frame limit even though window text is
/// sized to fit. Direct answers bypass the store's oversize marker, so replace
/// an oversized answer with a bounded refusal instead of dropping it and
/// leaving the app to reach its read deadline.
#[test]
fn an_answer_too_large_for_the_link_is_replaced_by_one_that_fits() {
    let cp = cp_for_test(Arc::new(NeverLaunches));
    session_with_a_file(&cp, "m1");
    let enormous = "p".repeat(60 * 1024);

    deliver_and_settle(
        &cp.cp,
        ASKED,
        read_frame(serde_json::json!({ "model_id": "m1", "path": enormous, "nonce": "r-7" })),
    );

    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(device_id, ASKED);
    let size = serde_json::to_string(&frame).unwrap().len();
    assert!(
        size <= tunel_cp::store::MAX_DELIVER_BYTES,
        "the answer is {size} bytes, past what one frame carries, so nothing of \
         it reaches the phone"
    );
    let body = body_of(&frame);
    assert_eq!(
        body["path"], "",
        "the path that would not fit came back anyway"
    );
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "an answer was replaced without saying why: {body}"
    );
    assert_eq!(
        body["nonce"], "r-7",
        "the token is what correlates the refusal"
    );
}

/// The launcher blocks stops so the test can occupy every inbound worker slot.
struct HoldsTheStop {
    released: Mutex<bool>,
    wake: Condvar,
}

impl HoldsTheStop {
    fn new() -> Self {
        Self {
            released: Mutex::new(false),
            wake: Condvar::new(),
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

impl ResidentLauncher for HoldsTheStop {
    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        panic!("nothing here launches (asked for {})", spec.unit);
    }
    fn stop(&self, _unit: &str) -> anyhow::Result<StopOutcome> {
        let mut released = self.released.lock().unwrap();
        while !*released {
            let (guard, timeout) = self
                .wake
                .wait_timeout(released, Duration::from_secs(30))
                .unwrap();
            released = guard;
            if timeout.timed_out() {
                break;
            }
        }
        Ok(StopOutcome::Stopped)
    }
    fn verify_peer(&self, _model_id: &str, _peer: Peer) -> anyhow::Result<()> {
        Ok(())
    }
    fn liveness(&self, _unit: &str) -> Liveness {
        Liveness::Gone
    }
}

/// Refuse reads inline when every worker is occupied, as browse does, so
/// the app receives a busy result without waiting for its read deadline.
#[test]
fn a_read_that_arrives_with_every_worker_slot_taken_is_still_answered() {
    let holder = Arc::new(HoldsTheStop::new());
    let cp = cp_for_test(holder.clone());

    // Use distinct residents to avoid serialization on one stop gate. Each
    // slot is claimed synchronously before its worker thread starts.
    let cap = tunel_cp::daemon::MAX_INBOUND_WORKERS;
    for n in 0..cap {
        let dir = cp.dir.path().join(format!("proj{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        let id = format!("m{n}");
        register(&cp, &id, &dir);
        cp.deliver(TunToCp::Inbound {
            device_id: ASKED.into(),
            frame: Frame {
                kind: "stop".into(),
                body: Some(serde_json::json!({
                    "payload": serde_json::json!({
                        "action": "stop",
                        "model_id": id,
                        "nonce": format!("s-{n}"),
                        // A missing timestamp would produce `stale` before claiming a worker slot.
                        "issued_at": proto::frame::now_ms(),
                    })
                    .to_string(),
                    "sig": "the control plane does not verify this",
                })),
                ..read_frame(serde_json::Value::Null)
            },
        })
        .unwrap();
    }

    cp.deliver(TunToCp::Inbound {
        device_id: ASKED.into(),
        frame: read_frame(serde_json::json!({ "model_id": "m0", "path": "", "nonce": "r-4" })),
    })
    .unwrap();

    let answers = direct_answers(&cp);
    holder.release();

    let (device_id, frame) = answers
        .into_iter()
        .next()
        .expect("a read that arrived with every worker slot taken got no answer at all");
    assert_eq!(device_id, ASKED);
    assert_eq!(frame.kind, "file_listing");
    let body = body_of(&frame);
    assert!(
        body["error"].as_str().unwrap_or_default().contains("busy"),
        "the refusal does not say the server was busy, so the phone cannot \
         tell a retryable refusal from a broken one: {body}"
    );
    assert_eq!(
        body["nonce"], "r-4",
        "a refusal that cannot be correlated is shown against whatever the \
         screen happens to be on"
    );
}
