//! The file explorer's server side: what a device may reach inside one
//! resident's working directory, and what fits in one frame on the way back.
//!
//! These are pure functions over a root path — no daemon, no registry, no
//! socket — so every test here is a directory and a call.

use std::path::{Path, PathBuf};

use proto::frame::{Frame, PROTO_V};
use proto::payload::{FileWindow, ServerPayload, FILE_WINDOW};
use tunel_cp::read::{listing, session_root, window, MAX_LISTING_ENTRIES, MAX_STAMPED_BYTES};
use tunel_cp::store::MAX_DELIVER_BYTES;

/// A session root with a sibling directory outside it to escape towards.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    (tmp, session_root(&root).unwrap())
}

/// The frame the control plane will put a window in, stamped as the daemon
/// stamps it.
///
/// Built here rather than borrowed from the module under test: a fitting check
/// measured with the same helper the fitting loop used would agree with itself
/// whatever either of them did.
fn frame_for(window: &FileWindow, seq: u64) -> Frame {
    let mut body = window.clone();
    // The two fields the handler fills in after this module has finished with
    // the payload.
    body.model_id = "tunel-2f9c1a".to_string();
    body.nonce = Some("6b1f0c4d9ae24f77".to_string());
    Frame {
        v: PROTO_V,
        channel: "control".to_string(),
        model_id: None,
        seq,
        ts: 1_755_000_000_000,
        kind: FILE_WINDOW.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The same frame, stamped as wide as the module says a caller may stamp it:
/// the widest resident id, the widest echoed nonce, the trace channel that
/// carries the id a second time, and a real clock and sequence.
///
/// A window is cut before any of these are filled in, so this is the frame the
/// fitting has to have been measured against. With a realistic short id and
/// nonce there are hundreds of spare bytes, which is enough to hide a missing
/// sequence placeholder entirely.
fn widest_frame_for(window: &FileWindow, seq: u64) -> Frame {
    let widest = "m".repeat(MAX_STAMPED_BYTES);
    let mut body = window.clone();
    body.model_id = widest.clone();
    body.nonce = Some(widest.clone());
    Frame {
        v: PROTO_V,
        channel: format!("trace/{widest}"),
        model_id: Some(widest),
        seq,
        ts: 1_755_000_000_000,
        kind: FILE_WINDOW.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body.to_body()),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    std::fs::write(root.join(name), bytes).unwrap();
}

/// A run of control characters, each of which costs six bytes once escaped
/// into a JSON string. NUL is deliberately left out: a NUL is what says a file
/// is not text at all, so a run containing one would be refused rather than
/// windowed.
fn inflating_text(bytes: usize) -> String {
    (0..bytes)
        .map(|i| char::from(1 + (i % 0x1f) as u8))
        .collect()
}

#[test]
fn a_single_line_longer_than_a_window_still_advances_the_rail() {
    let (_tmp, root) = fixture();
    // One minified line, no newline anywhere in it.
    write(&root, "bundle.js", "a".repeat(3 * 1024 * 1024));

    let first = window(&root, "bundle.js", 0);
    assert_eq!(first.refused, None, "the first window was refused");
    assert!(first.length > 0, "the first window carried no text");

    let second = window(&root, "bundle.js", first.offset + first.length);
    assert_ne!(
        second.offset, first.offset,
        "the second window starts where the first did, so the rail cannot advance"
    );

    // And it walks the whole file rather than merely taking one step.
    let mut offset = 0u64;
    let mut steps = 0;
    while offset < first.total {
        let w = window(&root, "bundle.js", offset);
        assert_eq!(w.refused, None, "a window at {offset} was refused");
        assert_eq!(
            w.offset, offset,
            "a window did not start where it was asked to"
        );
        assert!(
            w.length > 0,
            "the window at {offset} carried nothing, so the walk is stuck"
        );
        offset = w.offset + w.length;
        steps += 1;
        assert!(steps < 10_000, "the walk did not reach the end of the file");
    }
    assert_eq!(offset, first.total, "the walk overshot the end of the file");
}

#[test]
fn text_that_inflates_under_json_escaping_still_fits_one_frame() {
    let (_tmp, root) = fixture();
    write(&root, "control.txt", inflating_text(64 * 1024));

    let w = window(&root, "control.txt", 0);
    assert_eq!(w.refused, None, "the window was refused");
    assert!(w.length > 0, "the window carried no text");

    let size = serde_json::to_string(&frame_for(&w, 0)).unwrap().len();
    assert!(
        size <= MAX_DELIVER_BYTES,
        "the frame is {size} bytes, over the {MAX_DELIVER_BYTES} ceiling",
    );
}

#[test]
fn a_window_measured_against_a_real_sequence_still_fits() {
    let (_tmp, root) = fixture();
    write(&root, "control.txt", inflating_text(64 * 1024));

    let w = window(&root, "control.txt", 0);
    assert_eq!(w.refused, None, "the window was refused");

    // The sequence is stamped after the window was cut, in `Outbox::publish`.
    let seq = u64::from(u32::MAX);
    let size = serde_json::to_string(&widest_frame_for(&w, seq))
        .unwrap()
        .len();
    assert!(
        size <= MAX_DELIVER_BYTES,
        "with a real sequence the frame is {size} bytes, over the {MAX_DELIVER_BYTES} ceiling",
    );
}

#[test]
fn a_path_climbing_out_of_the_session_root_is_refused() {
    let (tmp, root) = fixture();
    std::fs::write(tmp.path().join("secret.txt"), "the operator's key").unwrap();

    let w = window(&root, "../secret.txt", 0);
    assert!(
        !w.text.contains("operator's key"),
        "a file above the session root was read: {:?}",
        w.text
    );
    assert_eq!(w.refused.as_deref(), Some("unreadable"));

    let l = listing(&root, "..");
    assert!(
        l.error.is_some(),
        "a listing above the root was not refused"
    );
    assert!(
        l.entries.is_empty(),
        "a refused listing carried entries anyway"
    );
}

#[test]
fn an_absolute_path_outside_the_session_root_is_refused() {
    let (tmp, root) = fixture();
    let outside = tmp.path().join("secret.txt");
    std::fs::write(&outside, "the operator's key").unwrap();

    let w = window(&root, outside.to_str().unwrap(), 0);
    assert!(
        !w.text.contains("operator's key"),
        "a file outside the session root was read: {:?}",
        w.text
    );
    assert_eq!(w.refused.as_deref(), Some("unreadable"));

    let l = listing(&root, tmp.path().join("outside").to_str().unwrap());
    assert!(
        l.error.is_some(),
        "a directory outside the session root was listed"
    );
}

#[test]
fn a_directory_of_nine_hundred_entries_shows_five_hundred_and_says_what_it_left_out() {
    let (_tmp, root) = fixture();
    let many = root.join("many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..900 {
        std::fs::write(many.join(format!("f{i:04}.txt")), "x").unwrap();
    }

    let l = listing(&root, "many");
    assert_eq!(l.error, None, "the listing was refused");
    assert_eq!(l.entries.len(), MAX_LISTING_ENTRIES);
    assert_eq!(l.truncated, Some(400));
}

#[test]
fn a_file_is_text_by_its_bytes_and_never_by_its_name() {
    let (_tmp, root) = fixture();
    // A PNG header under a name that claims otherwise.
    write(
        &root,
        "notes.txt",
        [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
        ],
    );
    // And text under a name that claims to be an image.
    write(&root, "diagram.png", "digraph { a -> b }\n");

    let binary = window(&root, "notes.txt", 0);
    assert_eq!(binary.refused.as_deref(), Some("not_text"));
    assert_eq!(binary.text, "", "a refused window carried text anyway");

    let text = window(&root, "diagram.png", 0);
    assert_eq!(text.refused, None, "text was refused for its name");
    assert_eq!(text.text, "digraph { a -> b }\n");
}

#[test]
fn a_file_of_no_bytes_is_a_window_rather_than_a_refusal() {
    let (_tmp, root) = fixture();
    write(&root, "empty.txt", "");

    let w = window(&root, "empty.txt", 0);
    assert_eq!(w.refused, None, "an empty file was refused");
    assert_eq!(w.total, 0);
    assert_eq!(w.offset, 0);
    assert_eq!(w.length, 0);
    assert_eq!(w.text, "");
    assert_eq!(
        w.first_line,
        Some(1),
        "an empty file's window does not start on line 1"
    );
}

#[test]
fn dotted_names_are_shown() {
    let (_tmp, root) = fixture();
    write(&root, ".env", "SECRET=1\n");
    std::fs::create_dir_all(root.join(".git")).unwrap();

    let l = listing(&root, "");
    let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&".env"), "listed: {names:?}");
    assert!(names.contains(&".git"), "listed: {names:?}");

    // And a dotted file opens, since the path field would reach it anyway.
    let w = window(&root, ".env", 0);
    assert_eq!(w.refused, None);
    assert_eq!(w.text, "SECRET=1\n");
}

#[test]
fn a_listing_puts_folders_before_files() {
    let (_tmp, root) = fixture();
    write(&root, "a-file.txt", "x");
    std::fs::create_dir_all(root.join("z-dir")).unwrap();

    let l = listing(&root, "");
    let order: Vec<(&str, &str)> = l
        .entries
        .iter()
        .map(|e| (e.kind.as_str(), e.name.as_str()))
        .collect();
    assert_eq!(order, vec![("dir", "z-dir"), ("file", "a-file.txt")]);
}

#[test]
fn a_session_root_that_is_not_a_directory_is_refused() {
    let (_tmp, root) = fixture();
    write(&root, "notes.txt", "x");
    assert!(session_root(&root.join("notes.txt")).is_err());
    assert!(session_root(&root.join("nothing-here")).is_err());
}
