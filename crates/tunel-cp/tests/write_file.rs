//! Saving a whole file a device edited: `write_whole`, the one function that
//! writes a device's text into a resident's working directory, and the
//! `write_file` command that carries the text there in parts.
//!
//! What a save must never do is lose a resident's work in silence: write over
//! a file that changed after the device loaded it, write a truncated or
//! reassembled-wrong text, or follow a link out of the working directory. So
//! the tests read the bytes on disk, not only the answer.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::payload::{FileWrite, ServerPayload, WriteOutcome, WriteRefusal as Word, FILE_WRITE};
use proto::testing::{wait, window};
use sha2::{Digest, Sha256};
use tunel_cp::daemon::Cp;
use tunel_cp::read::session_root;
use tunel_cp::registry::ResidentState;
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{
    collect, deliver, deliver_and_settle, register_resident_in, CollectedLink, CpBuilder, TestCp,
};
use tunel_cp::write::{write_whole, WriteRefusal};

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    (tmp, session_root(&root).unwrap())
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// ------------------------------------------------------------ write_whole

#[test]
fn a_save_replaces_the_bytes_exactly() {
    let (_tmp, root) = fixture();
    let before = b"a\r\nb";
    std::fs::write(root.join("notes.md"), before).unwrap();
    let text = "a\r\n\u{3b2}\u{1f600}";
    let hash = write_whole(&root, "notes.md", &sha(before), text).expect("the save is written");
    let on_disk = std::fs::read(root.join("notes.md")).unwrap();
    assert_eq!(
        on_disk,
        text.as_bytes(),
        "the bytes on disk are not the text"
    );
    assert_eq!(hash, sha(text.as_bytes()));
    // The temporary file is renamed into place, never left beside it.
    assert_eq!(names_in(&root), ["notes.md"]);
}

#[test]
fn a_save_keeps_the_mode() {
    let (_tmp, root) = fixture();
    let file = root.join("script.sh");
    std::fs::write(&file, "echo a\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    write_whole(&root, "script.sh", &sha(b"echo a\n"), "echo b\n").unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o640, "the save changed the file's mode to {mode:o}");
}

#[test]
fn a_changed_file_is_never_overwritten() {
    let (_tmp, root) = fixture();
    std::fs::write(root.join("notes.md"), "the resident's newer text").unwrap();
    let loaded = sha(b"what the phone loaded");
    let err = write_whole(&root, "notes.md", &loaded, "the phone's edit").unwrap_err();
    assert_eq!(
        err,
        WriteRefusal::Changed {
            disk_sha256: sha(b"the resident's newer text")
        }
    );
    assert_eq!(
        std::fs::read(root.join("notes.md")).unwrap(),
        b"the resident's newer text"
    );
    assert_eq!(names_in(&root), ["notes.md"]);
}

#[test]
fn a_symlink_out_of_the_root_is_refused() {
    let (tmp, root) = fixture();
    let target = tmp.path().join("outside/secret.txt");
    std::fs::write(&target, "outside").unwrap();
    std::os::unix::fs::symlink(&target, root.join("link.txt")).unwrap();
    let err = write_whole(&root, "link.txt", &sha(b"outside"), "overwritten").unwrap_err();
    assert!(
        matches!(err, WriteRefusal::Outside | WriteRefusal::NotAFile),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"outside");
    assert!(std::fs::symlink_metadata(root.join("link.txt"))
        .unwrap()
        .file_type()
        .is_symlink());
    // A linked directory on the way: only the containment check, not a
    // look at the last component, can see this one leave the root.
    std::os::unix::fs::symlink(tmp.path().join("outside"), root.join("away")).unwrap();
    let err = write_whole(&root, "away/secret.txt", &sha(b"outside"), "overwritten").unwrap_err();
    assert_eq!(err, WriteRefusal::Outside);
    assert_eq!(std::fs::read(&target).unwrap(), b"outside");
    // A `..` climbing to the same real file. The interpreter refuses any `..`
    // before looking at the filesystem, a refusal that is not told apart from
    // an unreadable path.
    let err = write_whole(
        &root,
        "../outside/secret.txt",
        &sha(b"outside"),
        "overwritten",
    )
    .unwrap_err();
    assert!(
        matches!(err, WriteRefusal::Outside | WriteRefusal::Unreadable),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"outside");
    assert_eq!(names_in(&tmp.path().join("outside")), ["secret.txt"]);
}

/// The editor keeps the name the operator opened, so a file reached through a
/// link is saved under the link's name. The text lands in the file the link
/// names, and the link is still a link afterwards: a rename onto the link
/// itself would replace it with a copy and leave the real file behind.
#[test]
fn a_save_through_a_link_inside_the_root_writes_the_target_and_keeps_the_link() {
    let (_tmp, root) = fixture();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/TOP.md"), "# Top\n").unwrap();
    std::os::unix::fs::symlink("docs/TOP.md", root.join("TOP.md")).unwrap();
    let hash = write_whole(&root, "TOP.md", &sha(b"# Top\n"), "# Top, edited\n")
        .expect("the save through the link is written");
    assert_eq!(hash, sha(b"# Top, edited\n"));
    assert_eq!(
        std::fs::read(root.join("docs/TOP.md")).unwrap(),
        b"# Top, edited\n"
    );
    let link = std::fs::symlink_metadata(root.join("TOP.md")).unwrap();
    assert!(link.file_type().is_symlink(), "the link became a file");
    assert_eq!(
        std::fs::read_link(root.join("TOP.md")).unwrap(),
        Path::new("docs/TOP.md")
    );
    // The temporary file went where the text went, and nothing was left.
    assert_eq!(names_in(&root), ["TOP.md", "docs"]);
    assert_eq!(names_in(&root.join("docs")), ["TOP.md"]);
}

/// A rename needs only the directory's permission, so a read-only file would
/// be replaced, and given its old mode back, if nothing looked at its own.
#[test]
fn a_read_only_file_is_refused_and_left_alone() {
    let (_tmp, root) = fixture();
    let file = root.join("frozen.md");
    std::fs::write(&file, "kept").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    let err = write_whole(&root, "frozen.md", &sha(b"kept"), "replaced").unwrap_err();
    assert_eq!(err, WriteRefusal::ReadOnly);
    assert_eq!(std::fs::read(&file).unwrap(), b"kept");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o444);
    assert_eq!(names_in(&root), ["frozen.md"], "a temporary file was left");
}

/// A file grown past the ceiling cannot be the one an editor loaded. It is
/// answered `changed` with the fixed marker hash, never read whole under the
/// write lock, and never written.
#[test]
fn a_file_past_the_ceiling_is_changed_without_being_hashed() {
    let (_tmp, root) = fixture();
    let file = root.join("grown.log");
    let big = vec![b'g'; proto::write::EDIT_MAX_BYTES + 1];
    std::fs::write(&file, &big).unwrap();
    // The base is the real hash of what is on disk: a hashing check would
    // pass and write, so only the size check answers `changed` here.
    let err = write_whole(&root, "grown.log", &sha(&big), "short").unwrap_err();
    assert_eq!(
        err,
        WriteRefusal::Changed {
            disk_sha256: proto::payload::TOO_LARGE_TO_EDIT_SHA256.to_string()
        }
    );
    assert_eq!(std::fs::metadata(&file).unwrap().len(), big.len() as u64);
    assert_eq!(names_in(&root), ["grown.log"]);
}

#[test]
fn a_directory_or_missing_file_is_refused() {
    let (_tmp, root) = fixture();
    std::fs::create_dir(root.join("dir")).unwrap();
    let empty = sha(b"");
    assert_eq!(
        write_whole(&root, "dir", &empty, "x").unwrap_err(),
        WriteRefusal::NotAFile
    );
    assert_eq!(
        write_whole(&root, "gone.md", &empty, "x").unwrap_err(),
        WriteRefusal::NotAFile
    );
    assert!(!root.join("gone.md").exists(), "a save created a file");
    assert_eq!(names_in(&root), ["dir"]);
}

#[test]
fn a_file_can_be_saved_empty() {
    let (_tmp, root) = fixture();
    std::fs::write(root.join("notes.md"), "something").unwrap();
    let hash = write_whole(&root, "notes.md", &sha(b"something"), "").unwrap();
    assert_eq!(std::fs::metadata(root.join("notes.md")).unwrap().len(), 0);
    assert_eq!(hash, sha(b""));
}

#[test]
fn text_over_the_ceiling_is_refused() {
    let (_tmp, root) = fixture();
    std::fs::write(root.join("big.txt"), "x").unwrap();
    let over = "y".repeat(proto::write::EDIT_MAX_BYTES + 1);
    assert_eq!(
        write_whole(&root, "big.txt", &sha(b"x"), &over).unwrap_err(),
        WriteRefusal::TooLarge
    );
    assert_eq!(std::fs::read(root.join("big.txt")).unwrap(), b"x");
    let exactly = "z".repeat(proto::write::EDIT_MAX_BYTES);
    write_whole(&root, "big.txt", &sha(b"x"), &exactly).expect("the ceiling itself is allowed");
    assert_eq!(
        std::fs::metadata(root.join("big.txt")).unwrap().len(),
        proto::write::EDIT_MAX_BYTES as u64
    );
}

// ------------------------------------------------------ the write_file command

const ASKED: &str = "phone-a";
const OTHER: &str = "phone-b";
const RESIDENT: &str = "tunel-w1";

/// A control plane with one resident working in `work/`, which holds
/// `notes.md` with `before` in it.
fn daemon(before: &str) -> (TestCp, PathBuf) {
    let cp = CpBuilder::new_temp_collecting();
    let dir = cp.dir.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.md"), before).unwrap();
    register_resident_in(
        &cp.cfg.registry_path,
        RESIDENT,
        ResidentState::Running,
        &dir,
    );
    (cp, dir)
}

struct Part<'a> {
    upload: &'a str,
    part: u32,
    parts: u32,
    base: &'a str,
    text: &'a str,
    nonce: &'a str,
}

fn payload(p: &Part, issued_at: u64) -> serde_json::Value {
    serde_json::json!({
        "action": "write_file", "model_id": RESIDENT, "path": "notes.md",
        "upload_id": p.upload, "part": p.part, "parts": p.parts,
        "base_sha256": p.base, "text": p.text, "nonce": p.nonce, "issued_at": issued_at,
    })
}

fn frame_of(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn part_frame(keys: &Keys, p: &Part) -> Frame {
    frame_of("write_file", signed_body(keys, &payload(p, now_ms())))
}

fn send(cp: &TestCp, device: &str, keys: &Keys, p: &Part) {
    deliver_and_settle(&cp.cp, device, part_frame(keys, p));
}

/// Every `file_write` answer, with the device it went to and its envelope.
fn answers(cp: &TestCp) -> Vec<(String, FileWrite, Frame)> {
    answers_in(cp.sent())
}

fn answers_in(sent: Vec<CpToTun>) -> Vec<(String, FileWrite, Frame)> {
    sent.into_iter()
        .filter_map(|m| match m {
            CpToTun::Direct { device_id, frame } if frame.kind == FILE_WRITE => {
                let body = FileWrite::from_frame(&frame).expect("a file_write answer reads");
                Some((device_id, body, frame))
            }
            _ => None,
        })
        .collect()
}

fn answer_for(cp: &TestCp, nonce: &str) -> FileWrite {
    let found: Vec<_> = answers(cp)
        .into_iter()
        .filter(|(_, a, _)| a.nonce == nonce)
        .collect();
    assert_eq!(found.len(), 1, "expected one answer for {nonce}: {found:?}");
    found.into_iter().next().unwrap().1
}

fn outcome(a: &FileWrite) -> (WriteOutcome, Option<Word>) {
    (a.outcome, a.reason)
}

fn control_log(cp: &TestCp) -> String {
    let store = TraceStore::open(&cp.cfg.store_dir, u64::MAX).unwrap();
    std::fs::read_to_string(store.channel_path("control")).unwrap_or_default()
}

fn refusals(link: &CollectedLink) -> Vec<(String, String, String)> {
    let mut got: Vec<_> = link
        .bodies("refused")
        .into_iter()
        .map(|b| {
            (
                b["command"].as_str().unwrap_or_default().to_string(),
                b["because"].as_str().unwrap_or_default().to_string(),
                b["nonce"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    got
}

/// A save is the operator's file contents, so it goes to the device that
/// sent it alone and is never written into the control log, which every
/// device is sent and which is kept.
#[test]
fn a_one_part_save_is_answered_direct_to_the_asking_device_and_never_stored() {
    let (cp, dir) = daemon("old\n");
    let keys = Keys::generate();
    let log_before = control_log(&cp);
    let base = sha(b"old\n");
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "a1",
            part: 0,
            parts: 1,
            base: &base,
            text: "new\n",
            nonce: "w1",
        },
    );
    let all = answers(&cp);
    assert_eq!(all.len(), 1, "{all:?}");
    let (device, answer, frame) = &all[0];
    assert_eq!(device, ASKED);
    assert_eq!(frame.channel, "control");
    assert_eq!(
        frame.seq, 0,
        "a direct answer has no position in any channel"
    );
    assert_eq!(answer.outcome, WriteOutcome::Saved);
    assert_eq!(answer.sha256.as_deref(), Some(sha(b"new\n").as_str()));
    assert_eq!(
        (answer.model_id.as_str(), answer.path.as_str()),
        (RESIDENT, "notes.md")
    );
    assert_eq!((answer.upload_id.as_str(), answer.part), ("a1", 0));
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"new\n");
    assert_eq!(
        control_log(&cp),
        log_before,
        "the save was written into the control log"
    );
    assert!(
        !cp.sent()
            .iter()
            .any(|m| matches!(m, CpToTun::Deliver { frame, .. } if frame.kind == FILE_WRITE)),
        "the answer was published to every device"
    );
}

#[test]
fn parts_are_assembled_in_order_and_written_once() {
    let (cp, dir) = daemon("old");
    let keys = Keys::generate();
    let base = sha(b"old");
    // A four-byte character on each side of every cut.
    let texts = ["a\r\n\u{1f600}", "\u{1f600}b\r\n\u{1f601}", "\u{1f601}c"];
    for (i, text) in texts.iter().enumerate() {
        let nonce = format!("p{i}");
        send(
            &cp,
            ASKED,
            &keys,
            &Part {
                upload: "b2",
                part: i as u32,
                parts: 3,
                base: &base,
                text,
                nonce: &nonce,
            },
        );
        if i < 2 {
            assert_eq!(
                std::fs::read(dir.join("notes.md")).unwrap(),
                b"old",
                "the file changed before the last part"
            );
        }
    }
    let got: Vec<_> = (0..3)
        .map(|i| outcome(&answer_for(&cp, &format!("p{i}"))))
        .collect();
    assert_eq!(
        got,
        [
            (WriteOutcome::Received, None),
            (WriteOutcome::Received, None),
            (WriteOutcome::Saved, None)
        ]
    );
    let whole = texts.concat();
    assert_eq!(
        std::fs::read(dir.join("notes.md")).unwrap(),
        whole.as_bytes()
    );
    assert_eq!(answer_for(&cp, "p2").sha256, Some(sha(whole.as_bytes())));
}

#[test]
fn a_part_out_of_order_or_from_another_upload_refuses_incomplete() {
    let (cp, dir) = daemon("old");
    let keys = Keys::generate();
    let base = sha(b"old");
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "c3",
            part: 0,
            parts: 3,
            base: &base,
            text: "one",
            nonce: "o0",
        },
    );
    // Part 1 is lost: part 2 arrives next.
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "c3",
            part: 2,
            parts: 3,
            base: &base,
            text: "three",
            nonce: "o2",
        },
    );
    // A late part 1 cannot make the upload whole again.
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "c3",
            part: 1,
            parts: 3,
            base: &base,
            text: "two",
            nonce: "o1",
        },
    );
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "c3",
            part: 2,
            parts: 3,
            base: &base,
            text: "three",
            nonce: "o2b",
        },
    );
    // A part of an upload this server never saw the start of.
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "d4",
            part: 1,
            parts: 2,
            base: &base,
            text: "x",
            nonce: "x1",
        },
    );
    let incomplete = (WriteOutcome::Refused, Some(Word::Incomplete));
    assert_eq!(
        outcome(&answer_for(&cp, "o0")),
        (WriteOutcome::Received, None)
    );
    for nonce in ["o2", "o1", "o2b", "x1"] {
        assert_eq!(outcome(&answer_for(&cp, nonce)), incomplete, "{nonce}");
    }
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"old");
}

/// A save cut short (the link dropped) is replaced by the device's next save,
/// and nothing of the first is ever written.
#[test]
fn a_new_upload_replaces_an_unfinished_one() {
    let (cp, dir) = daemon("old");
    let keys = Keys::generate();
    let base = sha(b"old");
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "aa",
            part: 0,
            parts: 2,
            base: &base,
            text: "first ",
            nonce: "a0",
        },
    );
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "bb",
            part: 0,
            parts: 2,
            base: &base,
            text: "second ",
            nonce: "b0",
        },
    );
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "aa",
            part: 1,
            parts: 2,
            base: &base,
            text: "try",
            nonce: "a1",
        },
    );
    assert_eq!(
        outcome(&answer_for(&cp, "a1")),
        (WriteOutcome::Refused, Some(Word::Incomplete))
    );
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"old");
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "bb",
            part: 1,
            parts: 2,
            base: &base,
            text: "save",
            nonce: "b1",
        },
    );
    assert_eq!(outcome(&answer_for(&cp, "b1")), (WriteOutcome::Saved, None));
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"second save");
}

/// A control plane bound to its own link, which publishes a refusal that
/// names no session on `control`, where the asking device finds it by nonce.
/// The plain test control plane records such a refusal nowhere.
fn bound_daemon(before: &str) -> (tempfile::TempDir, Arc<Cp>, CollectedLink, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(tmp.path());
    let cfg = builder.config();
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.md"), before).unwrap();
    register_resident_in(&cfg.registry_path, RESIDENT, ResidentState::Running, &dir);
    let listener = std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap();
    let cp = builder.bind();
    let link = collect(cp.clone(), listener);
    (tmp, cp, link, dir)
}

/// The held text never passes the ceiling: the part that would take it past
/// is refused, the upload is dropped, and nothing is written.
#[test]
fn an_upload_past_the_ceiling_is_refused_and_dropped() {
    let (cp, dir) = daemon("old");
    let keys = Keys::generate();
    let base = sha(b"old");
    let full = "f".repeat(proto::write::EDIT_MAX_BYTES);
    // Straight into the daemon: a part this large is past a frame, which a
    // phone measures before it sends and tunneld does not reach here.
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "ce",
            part: 0,
            parts: 2,
            base: &base,
            text: &full,
            nonce: "u0",
        },
    );
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "ce",
            part: 1,
            parts: 2,
            base: &base,
            text: "x",
            nonce: "u1",
        },
    );
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "ce",
            part: 1,
            parts: 2,
            base: &base,
            text: "",
            nonce: "u1b",
        },
    );
    assert_eq!(
        outcome(&answer_for(&cp, "u0")),
        (WriteOutcome::Received, None)
    );
    assert_eq!(
        outcome(&answer_for(&cp, "u1")),
        (WriteOutcome::Refused, Some(Word::TooLarge))
    );
    assert_eq!(
        outcome(&answer_for(&cp, "u1b")),
        (WriteOutcome::Refused, Some(Word::Incomplete))
    );
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"old");
}

#[test]
fn a_stale_replayed_or_rekinded_write_burns_nothing() {
    let (_tmp, cp, link, dir) = bound_daemon("old");
    let keys = Keys::generate();
    let base = sha(b"old");
    let part = Part {
        upload: "e5",
        part: 0,
        parts: 1,
        base: &base,
        text: "new",
        nonce: "5a1",
    };
    let long_ago = now_ms() - 2 * proto::freshness::FRESHNESS_WINDOW_MS;
    deliver_and_settle(
        &cp,
        ASKED,
        frame_of("write_file", signed_body(&keys, &payload(&part, long_ago))),
    );
    assert_eq!(
        std::fs::read(dir.join("notes.md")).unwrap(),
        b"old",
        "a stale save was written"
    );
    // A write_file payload under another kind, and another kind's payload
    // under write_file.
    let as_stop = Frame {
        kind: "stop".into(),
        ..part_frame(
            &keys,
            &Part {
                nonce: "b1",
                ..part
            },
        )
    };
    deliver_and_settle(&cp, ASKED, as_stop);
    let stop = serde_json::json!({"action": "stop", "model_id": RESIDENT, "nonce": "b2", "issued_at": now_ms()});
    deliver_and_settle(
        &cp,
        ASKED,
        frame_of("write_file", signed_body(&keys, &stop)),
    );
    // Nonces are hex, the only shape a refusal carries back.
    // The stale refusal burned nothing: the same nonce, fresh, is carried out.
    let once = part_frame(&keys, &part);
    deliver_and_settle(&cp, ASKED, once.clone());
    deliver_and_settle(&cp, ASKED, once);
    let refused = wait("four refusals", || {
        let got = refusals(&link);
        Ok((got.len() >= 4).then_some(got))
    });
    assert_eq!(
        refused,
        [
            (
                "stop".to_string(),
                "unknown_action".to_string(),
                "b1".to_string()
            ),
            (
                "write_file".to_string(),
                "replayed".to_string(),
                "5a1".to_string()
            ),
            (
                "write_file".to_string(),
                "stale".to_string(),
                "5a1".to_string()
            ),
            (
                "write_file".to_string(),
                "unknown_action".to_string(),
                "b2".to_string()
            ),
        ]
    );
    let answered: Vec<_> = answers_in(link.sent())
        .into_iter()
        .map(|(_, a, _)| (a.nonce, a.outcome))
        .collect();
    assert_eq!(
        answered,
        [("5a1".to_string(), WriteOutcome::Saved)],
        "only the fresh save was answered"
    );
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"new");
}

/// A resident wrote the file after the device loaded it (or while it was
/// loading, so the device's copy is torn): the save must not overwrite it.
#[test]
fn a_write_while_the_file_changed_answers_changed_with_the_disk_hash() {
    let (cp, dir) = daemon("what the phone loaded");
    let keys = Keys::generate();
    let base = sha(b"what the phone loaded");
    std::fs::write(dir.join("notes.md"), "what the resident wrote since").unwrap();
    send(
        &cp,
        ASKED,
        &keys,
        &Part {
            upload: "f6",
            part: 0,
            parts: 1,
            base: &base,
            text: "the phone's edit",
            nonce: "c1",
        },
    );
    let answer = answer_for(&cp, "c1");
    assert_eq!(outcome(&answer), (WriteOutcome::Changed, None));
    assert_eq!(answer.sha256, Some(sha(b"what the resident wrote since")));
    assert_eq!(
        std::fs::read(dir.join("notes.md")).unwrap(),
        b"what the resident wrote since"
    );
}

/// Two devices save the same file from the same base. The first save is held
/// inside the write lock, after its hash check, while the second arrives, so
/// without the lock the second would pass the check too and both would
/// report `saved` with one save silently lost.
#[test]
fn two_devices_saving_from_one_base_get_one_saved_and_one_changed() {
    let (cp, dir) = daemon("old");
    let (keys_a, keys_b) = (Keys::generate(), Keys::generate());
    let base = sha(b"old");
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let counted = calls.clone();
    tunel_cp::testing::after_write_check(Some(Arc::new(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            entered_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
    })));
    let inbound = |device: &str, keys: &Keys, text: &str, nonce: &str| TunToCp::Inbound {
        device_id: device.into(),
        frame: part_frame(
            keys,
            &Part {
                upload: "ab",
                part: 0,
                parts: 1,
                base: &base,
                text,
                nonce,
            },
        ),
    };
    deliver(&cp.cp, inbound(ASKED, &keys_a, "from a", "na")).unwrap();
    wait("the first save to be inside the write lock", || {
        Ok(entered_rx.try_recv().ok())
    });
    deliver(&cp.cp, inbound(OTHER, &keys_b, "from b", "nb")).unwrap();
    window(
        Duration::from_millis(200),
        "the second save would pass the hash check now if nothing held it back",
    );
    release_tx.send(()).unwrap();
    assert!(cp.wait_for_inbound_workers(), "a save never finished");
    tunel_cp::testing::after_write_check(None);
    let a = answer_for(&cp, "na");
    let b = answer_for(&cp, "nb");
    assert_eq!(outcome(&a), (WriteOutcome::Saved, None));
    assert_eq!(outcome(&b), (WriteOutcome::Changed, None));
    assert_eq!(
        b.sha256,
        Some(sha(b"from a")),
        "the second was told the first's hash"
    );
    assert_eq!(std::fs::read(dir.join("notes.md")).unwrap(), b"from a");
    let to: Vec<_> = answers(&cp)
        .into_iter()
        .map(|(d, a, _)| (d, a.nonce))
        .collect();
    assert!(
        to.contains(&(ASKED.to_string(), "na".to_string())),
        "{to:?}"
    );
    assert!(
        to.contains(&(OTHER.to_string(), "nb".to_string())),
        "{to:?}"
    );
}
