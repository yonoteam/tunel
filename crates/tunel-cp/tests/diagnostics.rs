use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::TunToCp;
use proto::testing::wait;
use serde_json::{json, Value};
use tunel_cp::diagnostics::{diagnostics_dir, Caps, DiagnosticsStore, ServerDropped, Written};
use tunel_cp::testing::{
    collect, diagnostics_pending, flush_diagnostics, hold_diagnostics_writer, CpBuilder,
    DiagnosticsAdmission,
};

const DEVICE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REC_A: &str = "0123456789abcdef0123456789abcdef";
const REC_B: &str = "fedcba9876543210fedcba9876543210";
const REC_C: &str = "00000000000000000000000000000001";
const GOLDEN: &str = "tests/fixtures/diagnostics-segment.jsonl";

fn caps(segment: u64, store: u64, files: usize) -> Caps {
    Caps {
        segment_bytes: segment,
        store_bytes: store,
        files,
    }
}

fn roomy() -> Caps {
    caps(1 << 20, 1 << 22, 64)
}

fn piece(recording: &str, segment: u32, n: u32, events: Value) -> Value {
    json!({"schema": 1, "recording": recording, "segment": segment, "piece": n,
           "dropped": {"events": 0, "pieces": 0}, "events": events})
}

fn lifecycle(t: u32) -> Value {
    json!({"kind": "lifecycle", "t": t, "change": "hidden"})
}

fn none() -> ServerDropped {
    ServerDropped::default()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn seg(device: &str, recording: &str, n: u32) -> String {
    format!("{device}.{recording}.{n}.jsonl")
}

fn lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn set_age(dir: &Path, name: &str, secs_ago: u64) {
    let file = fs::File::options()
        .write(true)
        .open(dir.join(name))
        .unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(secs_ago))
        .unwrap();
}

fn golden_events_reordered() -> Value {
    serde_json::from_str(
        r#"[
        {"viewport_h":700,"thinking_animation":false,"format_messages":true,"dpr_pct":300,
         "viewport_w":390,"screen_h":844,"screen_w":390,"browser_major":17,"browser":"safari",
         "display":"browser","build":"tunel-shell-1","t":0,"kind":"start"},
        { "kind" : "scroll", "t": 10, "pane": "resident", "pane_no": 1, "top": -5,
          "height": 900, "viewport": 700, "extra": "not declared" },
        {"kind":"touch","t":30,"phase":"start","control":"data-send","gesture":1},
        {"viewport":700,"height":900,"top":-5,"pane_no":1,"pane":"resident","t":10,"kind":"scroll","at":"main"}
    ]"#,
    )
    .unwrap()
}

fn golden_second_events() -> Value {
    json!([
        {"kind": "link", "t": 40, "change": "ack", "rtt_ms": 12},
        {"kind": "lifecycle", "t": 50, "change": "hidden"}
    ])
}

fn golden_bytes(dir: &Path) -> String {
    let device = DEVICE;
    let name = seg(device, REC_A, 3);
    let mut store = DiagnosticsStore::open(dir, roomy()).unwrap();
    let first = piece(REC_A, 3, 0, golden_events_reordered());
    assert!(matches!(
        store.write(device, &first, none(), 1000),
        Written::Stored
    ));
    let mut second = piece(REC_A, 3, 1, golden_second_events());
    second["last"] = json!(true);
    second["dropped"] = json!({"events": 2, "pieces": 1});
    assert!(matches!(
        store.write(device, &second, none(), 1005),
        Written::Stored
    ));
    let size = fs::metadata(dir.join(&name)).unwrap().len();
    drop(store);
    let mut store = DiagnosticsStore::open(dir, caps(size + 1, 1 << 20, 8)).unwrap();
    let third = piece(REC_A, 3, 2, json!([lifecycle(60)]));
    assert!(matches!(
        store.write(device, &third, none(), 1010),
        Written::Capped
    ));
    fs::read_to_string(dir.join(name)).unwrap()
}

#[test]
fn a_piece_is_stored_as_its_reserialization_not_its_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let got = golden_bytes(&tmp.path().join("d"));
    if std::env::var_os("TUNEL_UPDATE_GOLDEN").is_some() {
        fs::write(GOLDEN, &got).unwrap();
    }
    assert_eq!(got, fs::read_to_string(GOLDEN).unwrap());
    let parsed: Vec<Value> = got
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(parsed[1]["server"]["invalid_events"], 1);
    assert_eq!(parsed[1]["events"].as_array().unwrap().len(), 3);
}

#[test]
fn a_bad_envelope_drops_the_piece_and_is_counted_next() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let mut unknown = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    unknown["surprise"] = json!(1);
    let mut schema_two = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    schema_two["schema"] = json!(2);
    assert!(matches!(
        store.write(DEVICE, &unknown, none(), 1),
        Written::Invalid
    ));
    assert!(matches!(
        store.write(DEVICE, &schema_two, none(), 1),
        Written::Invalid
    ));
    assert!(names(&dir).is_empty());
    let owed = ServerDropped {
        pieces: 3,
        ..none()
    };
    let ok = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    assert!(matches!(store.write(DEVICE, &ok, owed, 2), Written::Stored));
    let stored = lines(&dir.join(seg(DEVICE, REC_A, 0)));
    assert_eq!(
        stored[1]["server"],
        json!({"pieces": 3, "invalid_pieces": 2, "invalid_events": 0})
    );
    let next = piece(REC_A, 0, 1, json!([lifecycle(2)]));
    store.write(DEVICE, &next, none(), 3);
    let stored = lines(&dir.join(seg(DEVICE, REC_A, 0)));
    assert_eq!(
        stored[2]["server"],
        json!({"pieces": 0, "invalid_pieces": 0, "invalid_events": 0})
    );
}

#[test]
fn a_device_that_is_not_lowercase_hex_is_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let ok = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    for device in ["../x", "ABCDEF", &DEVICE.to_uppercase(), &DEVICE[1..]] {
        assert!(matches!(
            store.write(device, &ok, none(), 1),
            Written::Invalid
        ));
    }
    assert!(names(&dir).is_empty());
}

#[test]
fn a_piece_over_the_frame_bound_is_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let many: Vec<Value> = (0..2000).map(lifecycle).collect();
    let big = piece(REC_A, 0, 0, json!(many));
    assert!(serde_json::to_vec(&big).unwrap().len() > proto::diagnostics::DIAG_PIECE_FRAME_BYTES);
    assert!(matches!(
        store.write(DEVICE, &big, none(), 1),
        Written::Invalid
    ));
    assert!(names(&dir).is_empty());
}

#[test]
fn each_segment_is_one_owner_only_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    let p = piece(REC_A, 3, 0, json!([lifecycle(1)]));
    assert!(matches!(
        store.write(DEVICE, &p, none(), 77),
        Written::Stored
    ));
    assert_eq!(names(&dir), [seg(DEVICE, REC_A, 3)]);
    let path = dir.join(seg(DEVICE, REC_A, 3));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    let stored = lines(&path);
    assert_eq!(
        stored[0],
        json!({"file": "tunel-diagnostics", "schema": 1, "device": DEVICE,
               "recording": REC_A, "segment": 3, "created_s": 77})
    );
}

#[test]
fn the_oldest_recording_goes_first_at_the_byte_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut big = DiagnosticsStore::open(&dir, roomy()).unwrap();
    for (rec, n) in [(REC_A, 0), (REC_B, 0), (REC_A, 1)] {
        let p = piece(rec, n, 0, json!([lifecycle(1)]));
        assert!(matches!(big.write(DEVICE, &p, none(), 1), Written::Stored));
    }
    drop(big);
    set_age(&dir, &seg(DEVICE, REC_B, 0), 300);
    set_age(&dir, &seg(DEVICE, REC_A, 0), 200);
    set_age(&dir, &seg(DEVICE, REC_A, 1), 400);
    let total: u64 = names(&dir)
        .iter()
        .map(|n| fs::metadata(dir.join(n)).unwrap().len())
        .sum();
    let mut store = DiagnosticsStore::open(&dir, caps(1 << 20, total + 10, 64)).unwrap();
    let p = piece(REC_C, 0, 0, json!([lifecycle(1)]));
    assert!(matches!(
        store.write(DEVICE, &p, none(), 1),
        Written::Stored
    ));
    // Recording A's earliest file is its segment 1, so the whole recording goes.
    assert_eq!(names(&dir), [seg(DEVICE, REC_C, 0), seg(DEVICE, REC_B, 0)]);
}

#[test]
fn the_file_cap_counts_the_active_segment() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, caps(1 << 20, 1 << 22, 2)).unwrap();
    for rec in [REC_A, REC_B] {
        let p = piece(rec, 0, 0, json!([lifecycle(1)]));
        assert!(matches!(
            store.write(DEVICE, &p, none(), 1),
            Written::Stored
        ));
    }
    set_age(&dir, &seg(DEVICE, REC_A, 0), 100);
    drop(store);
    let mut store = DiagnosticsStore::open(&dir, caps(1 << 20, 1 << 22, 2)).unwrap();
    let c = piece(REC_C, 0, 0, json!([lifecycle(1)]));
    assert!(matches!(
        store.write(DEVICE, &c, none(), 1),
        Written::Stored
    ));
    assert_eq!(names(&dir), [seg(DEVICE, REC_C, 0), seg(DEVICE, REC_B, 0)]);
    let next_segment = piece(REC_C, 1, 0, json!([lifecycle(2)]));
    assert!(matches!(
        store.write(DEVICE, &next_segment, none(), 1),
        Written::Stored
    ));
    assert_eq!(names(&dir), [seg(DEVICE, REC_C, 0), seg(DEVICE, REC_C, 1)]);
    let third_segment = piece(REC_C, 2, 0, json!([lifecycle(3)]));
    assert!(matches!(
        store.write(DEVICE, &third_segment, none(), 1),
        Written::Capped
    ));
    assert_eq!(names(&dir), [seg(DEVICE, REC_C, 0), seg(DEVICE, REC_C, 1)]);
}

#[test]
fn an_active_segment_at_its_cap_stops_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let first = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    let mut probe = DiagnosticsStore::open(&dir, roomy()).unwrap();
    probe.write(DEVICE, &first, none(), 1);
    let one_piece = fs::metadata(dir.join(seg(DEVICE, REC_A, 0))).unwrap().len();
    drop(probe);
    let path = dir.join(seg(DEVICE, REC_A, 0));
    fs::remove_file(&path).unwrap();
    let mut store = DiagnosticsStore::open(&dir, caps(one_piece + 20, 1 << 20, 8)).unwrap();
    assert!(matches!(
        store.write(DEVICE, &first, none(), 1),
        Written::Stored
    ));
    let second = piece(REC_A, 0, 1, json!([lifecycle(2)]));
    assert!(matches!(
        store.write(DEVICE, &second, none(), 1),
        Written::Capped
    ));
    let stored = lines(&path);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[2], json!({"capped": true, "at_bytes": one_piece}));
    let size = fs::metadata(&path).unwrap().len();
    assert!(matches!(
        store.write(DEVICE, &second, none(), 1),
        Written::Capped
    ));
    assert_eq!(fs::metadata(&path).unwrap().len(), size);
    drop(store);
    let mut reopened = DiagnosticsStore::open(&dir, caps(one_piece + 20, 1 << 20, 8)).unwrap();
    assert!(matches!(
        reopened.write(DEVICE, &second, none(), 1),
        Written::Capped
    ));
    assert_eq!(fs::metadata(&path).unwrap().len(), size);
}

#[test]
fn a_capped_segment_is_still_capped_when_the_tail_read_starts_inside_a_character() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(seg(DEVICE, REC_A, 0));
    let text = format!("x{}\n", "\u{e9}".repeat(60));
    let content = format!("{text}{{\"capped\":true,\"at_bytes\":99}}\n");
    fs::write(&path, &content).unwrap();
    let cut = content.len() - 128;
    assert!(
        !content.is_char_boundary(cut),
        "the tail read must start mid-character"
    );
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let before = fs::metadata(&path).unwrap().len();
    let next = piece(REC_A, 0, 1, json!([lifecycle(2)]));
    assert!(matches!(
        store.write(DEVICE, &next, none(), 1),
        Written::Capped
    ));
    assert_eq!(fs::metadata(&path).unwrap().len(), before);
}

#[test]
fn files_that_do_not_match_the_pattern_are_neither_counted_nor_touched() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("notes.txt"), vec![b'x'; 4096]).unwrap();
    fs::write(dir.join(format!("{DEVICE}.{REC_A}.01.jsonl")), "x").unwrap();
    let mut store = DiagnosticsStore::open(&dir, caps(1 << 20, 600, 1)).unwrap();
    let p = piece(REC_B, 0, 0, json!([lifecycle(1)]));
    assert!(matches!(
        store.write(DEVICE, &p, none(), 1),
        Written::Stored
    ));
    assert_eq!(names(&dir).len(), 3);
}

#[test]
fn an_unwritable_directory_fails_only_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let p = piece(REC_A, 0, 0, json!([lifecycle(1)]));
    assert!(matches!(
        store.write(DEVICE, &p, none(), 1),
        Written::Failed(_)
    ));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        store.write(DEVICE, &p, none(), 1),
        Written::Stored
    ));
    let stored = lines(&dir.join(seg(DEVICE, REC_A, 0)));
    assert_eq!(stored[1]["server"]["pieces"], 1);
}

#[test]
fn another_device_has_its_own_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let mut bad = piece(REC_A, 0, 0, json!([]));
    bad["schema"] = json!(9);
    store.write(DEVICE, &bad, none(), 1);
    let ok = piece(REC_B, 0, 0, json!([lifecycle(1)]));
    store.write(OTHER, &ok, none(), 1);
    let stored = lines(&dir.join(seg(OTHER, REC_B, 0)));
    assert_eq!(stored[1]["server"]["invalid_pieces"], 0);
}

fn diagnostics_frame(body: Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: "diagnostics".into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn inbound(device: &str, frame: Frame) -> TunToCp {
    TunToCp::Inbound {
        device_id: device.into(),
        frame,
    }
}

#[test]
fn admission_allows_a_burst_then_the_refill_rate() {
    let start = std::time::Instant::now();
    let mut bucket = DiagnosticsAdmission::new(start);
    for n in 0..8 {
        assert!(bucket.admit(start), "piece {n} of the burst was refused");
    }
    assert!(!bucket.admit(start), "the ninth piece got past the burst");
    let later = start + Duration::from_secs(2);
    assert!(bucket.admit(later), "two seconds earned no piece");
    assert!(!bucket.admit(later), "two seconds earned more than a piece");
}

#[test]
fn a_full_writer_queue_drops_pieces_and_the_reader_returns() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path()).diagnostics_queue(2);
    let cfg = builder.config();
    let cp = builder.bind();
    let link = collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap(),
    );

    let held = hold_diagnostics_writer(&cp);
    for n in 1..=3 {
        let body = piece(REC_A, 0, n, json!([lifecycle(n)]));
        tunel_cp::testing::deliver(&cp, inbound(DEVICE, diagnostics_frame(body)))
            .expect("the reader returns with the writer held");
    }
    assert_eq!(
        diagnostics_pending(&cp),
        2,
        "the queue was not full before the third piece"
    );

    let stop = signed_body(
        &Keys::generate(),
        &json!({"action": "stop", "model_id": "ghost-0000", "nonce": "s-1", "issued_at": now_ms()}),
    );
    let stop = Frame {
        kind: "stop".into(),
        model_id: Some("ghost-0000".into()),
        body: Some(stop),
        ..diagnostics_frame(Value::Null)
    };
    tunel_cp::testing::deliver(&cp, inbound(DEVICE, stop)).unwrap();
    wait("the stop to be acked while the writer is held", || {
        Ok(link
            .bodies("stop_ack")
            .iter()
            .any(|b| b["nonce"] == "s-1")
            .then_some(()))
    });

    drop(held);
    flush_diagnostics(&cp);
    let body = piece(REC_A, 0, 4, json!([lifecycle(4)]));
    tunel_cp::testing::deliver(&cp, inbound(DEVICE, diagnostics_frame(body))).unwrap();
    flush_diagnostics(&cp);

    let stored = lines(
        &diagnostics_dir(&cfg.store_dir)
            .unwrap()
            .join(seg(DEVICE, REC_A, 0)),
    );
    let dropped: Vec<u64> = stored[1..]
        .iter()
        .map(|p| p["server"]["pieces"].as_u64().unwrap())
        .collect();
    assert_eq!(
        dropped,
        [0, 0, 1],
        "the dropped piece was not owed to the next stored one"
    );
}

#[test]
fn the_directory_is_created_owner_only_beside_the_store_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path());
    let cfg = builder.config();
    let _cp = builder.bind();
    let diag = diagnostics_dir(&cfg.store_dir).unwrap();
    assert_eq!(diag.parent(), cfg.store_dir.parent());
    assert_eq!(
        fs::metadata(&diag).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn dropping_the_control_plane_does_not_wait_for_a_held_writer() {
    let dir = tempfile::tempdir().unwrap();
    let cp = CpBuilder::new(dir.path()).bind();
    let held = hold_diagnostics_writer(&cp);
    let (done, dropped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(cp);
        let _ = done.send(());
    });
    wait("the control plane to drop with the writer held", || {
        Ok(dropped.try_recv().ok())
    });
    drop(held);
}

/// A phone that notes microphone steps, beside one whose events this server
/// does not know: every known event is kept as sent, the unknown one is only
/// counted, and the piece is not lost.
#[test]
fn microphone_steps_are_stored_beside_older_events_and_an_unknown_one_is_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d");
    let mut store = DiagnosticsStore::open(&dir, roomy()).unwrap();
    let mic = [
        json!({"kind": "mic", "t": 20, "attempt": 1, "stage": "tap", "since_tap_ms": 0,
            "target": "composer", "focused": false}),
        json!({"kind": "mic", "t": 24, "attempt": 1, "stage": "resume", "since_tap_ms": 4,
            "outcome": "ok", "context_before": "suspended", "context": "running"}),
        json!({"kind": "mic", "t": 5020, "attempt": 1, "stage": "preparing",
            "since_tap_ms": 5000}),
        json!({"kind": "mic", "t": 5030, "attempt": 1, "stage": "media", "since_tap_ms": 5010,
            "outcome": "timeout"}),
    ];
    let unknown = json!({"kind": "mic-from-a-later-phone", "t": 30, "attempt": 1});
    let events = json!([
        lifecycle(10),
        mic[0],
        mic[1],
        unknown,
        mic[2],
        mic[3],
        lifecycle(40)
    ]);
    assert!(matches!(
        store.write(DEVICE, &piece(REC_A, 0, 0, events), none(), 1),
        Written::Stored
    ));
    let stored = lines(&dir.join(seg(DEVICE, REC_A, 0)));
    assert_eq!(stored[1]["server"]["invalid_events"], 1);
    let kept = stored[1]["events"].as_array().unwrap();
    let mut want = vec![lifecycle(10)];
    want.extend(mic.iter().cloned());
    want.push(lifecycle(40));
    assert_eq!(kept, &want);
}
