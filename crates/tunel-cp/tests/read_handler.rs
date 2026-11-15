//! The `read` arm of the control plane's dispatcher: what a device asking to
//! look inside one resident's working directory actually gets back.
//!
//! `tests/read.rs` covers the reader itself — the pure functions over a root
//! path. This file covers the wiring around them, which is where the two
//! properties that matter live and where neither could be observed before: a
//! read's answer must reach **one device** and must land in **no log**.
//!
//! Those two are asserted together, in one test, deliberately. Half of it
//! passes against a handler that drops the answer on the floor; the other half
//! passes against one that stores it *and* sends it. Only the pair says what
//! the deliverable is.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use proto::frame::{Frame, PROTO_V};
use proto::link::{CpToTun, TunToCp};
use tunel_cp::launcher::{unit_for, LaunchSpec, Liveness, Peer, ResidentLauncher, StopOutcome};
use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{deliver_and_settle, CpBuilder, TestCp};

/// The device these tests ask from. Named rather than repeated, because the
/// assertion that matters most in this file is that the answer went to *this*
/// device and not to whoever else is enrolled.
const ASKED: &str = "phone-a";

/// A read starts nothing and stops nothing. Both verbs panic, so a read that
/// ever grew a call into the launcher fails loudly rather than quietly killing
/// something on a path nobody expected it to touch.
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

/// Inserts a resident record directly, bypassing `start_resident`: these tests
/// are about what a read does with a session that is already on disk, not about
/// how one gets there. The registry's file lock is dropped before returning, or
/// the daemon's own transaction would wait on this function forever.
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

/// A `read` frame as it reaches the control plane: `tunneld` admits it
/// unsigned, on the Noise session, and forwards the body unexamined.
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

/// Every direct answer the daemon wrote to the link, in order.
fn direct_answers(cp: &TestCp) -> Vec<(String, Frame)> {
    cp.sent()
        .into_iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } => Some((device_id, frame)),
            _ => None,
        })
        .collect()
}

/// The one direct answer, or a failure naming what did arrive instead.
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

/// The control channel's log as it sits on disk, and the sequences it holds.
///
/// Read through `TraceStore`'s own naming rather than a hand-built path: a
/// channel is percent-encoded into a filename, not treated as one.
/// Read as text, not as bytes: the log is JSONL, and a failure that prints two
/// four-hundred-element byte vectors says nothing about what was appended.
fn control_log(cp: &TestCp) -> (String, Option<(u64, u64)>) {
    let store = TraceStore::open(&cp.cfg.store_dir, u64::MAX).unwrap();
    let path: PathBuf = store.channel_path("control");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    (text, store.seq_bounds("control").unwrap())
}

/// A session whose working directory holds one file worth reading.
fn session_with_a_file(cp: &TestCp, model_id: &str) -> PathBuf {
    let dir = cp.dir.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.md"), "what the resident wrote down\n").unwrap();
    register(cp, model_id, &dir);
    dir
}

/// Puts something in the control-channel log, so "unchanged" below is a
/// statement about a log that exists rather than about an absent file.
///
/// A `browse` is what does it, and the contrast is the point: browse's answer
/// is published — stored durably and broadcast to every device on `control` —
/// and a read's answer must not be, though both are read-only directory
/// questions asked over the same link.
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

/// **The two halves, in one test.**
///
/// Half one: nothing was stored. `Outbox::publish` appends every frame to a
/// control-channel log that nothing prunes and that is read whole into memory
/// after each restart, so answering a read through it would write the
/// operator's file contents there permanently — and `Deliver` would put them on
/// every other enrolled phone's link on the way.
///
/// Half two: the answer reached the link, addressed to the device that asked.
///
/// Neither half is the deliverable on its own. A handler that drops the answer
/// on the floor passes half one; a handler that stores it *and* sends it passes
/// half two. Together they say the answer went to one device and into no log.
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

    // Half one: the log on disk did not move, in bytes or in sequence. Asserted
    // before the answer is looked at, so that an implementation which stored it
    // fails *here* — on the log — rather than further down on a count.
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

    // Half two: the answer exists, it is direct, and it names the device whose
    // Noise session asked. `sent()` reads what actually crossed the link, not
    // what the outbox happened to be holding.
    let (device_id, frame) = one_direct_answer(&cp);
    assert_eq!(
        device_id, ASKED,
        "a read's answer carries the operator's file contents; it went to a \
         device that did not ask for it"
    );
    assert_eq!(frame.kind, "file_listing");
    assert_eq!(frame.channel, "control");
    // Stamped zero, and not left to some placeholder: this frame lands in the
    // app's live-frame path, where gap detection compares control sequences. A
    // large number here makes the phone announce a gap it then walks — a
    // backlog of thousands of heartbeats — for a file listing.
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

/// A read naming a session this server does not hold is answered, not dropped.
/// The phone sets nothing running against a read of its own; silence here is a
/// screen that waits forever on an answer that was never coming.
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

/// Containment is decided by the reader, and its refusal has to travel. A
/// refusal that is logged and dropped looks exactly like a slow filesystem from
/// the phone, and the operator retries it forever.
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

/// The offset a read names is the offset it is answered at. Nothing else here
/// carries a window's position: the app walks a file by adding `length` to
/// `offset` and asking again, so a handler that dropped the field would answer
/// every step with the top of the file and the rail could never move.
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

/// **A path names a file or a directory, and the server is what knows which.**
///
/// This test used to say the opposite, and it was right about the code and
/// wrong about the product: the presence of `offset` was the sole
/// discriminator, so a path naming a file, asked for without one, came back as
/// a listing carrying an error. The operator types one path field for both
/// jobs and the app cannot tell a file from a directory by its text — an
/// extension or a trailing slash is a guess about somebody else's filesystem —
/// so that contract cost two round trips and showed an error on the way for
/// the most ordinary thing anyone does with a path field.
///
/// So the resolution moved to the only party that can make it. `offset` is now
/// what it reads as — where in the file to start — and a read that names none
/// on a regular file opens the reader at the top.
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

/// A path naming a directory is still listed, with or without the resolution
/// above. This is the half of the pair the file test cannot state: a server
/// that answered every read with a window would satisfy that one and leave the
/// explorer unable to show a folder at all.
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

/// A typed path climbing out of the session root is refused, and the question
/// of what kind of thing it is never reaches the filesystem outside.
///
/// The read that settles a path's kind is itself a read of a device-supplied
/// path, so it goes through the one interpreter — the same `resolve_within`
/// that will decide containment again if a window is opened. Deciding it by
/// joining the root to the request instead would be a second reading of where a
/// path points, and this is what says the first reading is the only one.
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

/// An answer too large to cross the link is replaced by one that fits, not
/// dropped.
///
/// A window's text is cut to fit before it is built, but the path a device
/// sends is bounded nowhere and every refusal echoes it back. On the published
/// path the store would substitute its oversize marker; the direct path has no
/// such step, so an oversized frame is one the phone never hears about at all —
/// which is the same silence a dropped answer produces, on a screen that times
/// nothing out.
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

/// A launcher whose `stop` blocks until the test releases it, so every inbound
/// worker slot can be held at once. Nothing else here needs a launcher that
/// does anything.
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

/// A read that arrives with every worker slot taken is answered as busy rather
/// than left blank. The reader loop refuses it inline — the same shape `browse`
/// already has, and for the same reason: the app sets no timeout on the answer,
/// so silence is a screen that never fills in.
#[test]
fn a_read_that_arrives_with_every_worker_slot_taken_is_still_answered() {
    let holder = Arc::new(HoldsTheStop::new());
    let cp = cp_for_test(holder.clone());

    // Distinct models, so none of these serialise behind another's stop gate
    // and the slots are really all held at once. Each claims its slot
    // synchronously, before its worker thread is even spawned.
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
                        // Stamped, or the stop is refused as stale and never
                        // claims the worker slot this test is filling.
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
