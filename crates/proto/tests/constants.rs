//! The constants the app mirrors, written to `tests/constants.json` so the
//! app's tests compare against a file Rust generates instead of reading Rust
//! source as text.

use std::fs;
use std::path::Path;

use proto::push::PushKind;
use proto::wire::ServerMsg;

const REGENERATE: &str = "TUNEL_UPDATE_CONSTANTS=1 cargo test -p proto --test constants";

fn rendered() -> String {
    let push_kinds: Vec<&str> = PushKind::ALL.into_iter().map(PushKind::as_wire).collect();
    let tail_complete = serde_json::to_value(&ServerMsg::TailComplete {
        channel: "trace/m1".into(),
    })
    .expect("a tail_complete serializes");
    let constants = serde_json::json!({
        "generator": "crates/proto/tests/constants.rs",
        "regenerate": REGENERATE,
        "proto_v": proto::frame::PROTO_V,
        "push_kinds": push_kinds,
        "edit_max_bytes": proto::write::EDIT_MAX_BYTES,
        "write_part_frame_bytes": proto::write::WRITE_PART_FRAME_BYTES,
        "preview_max_bytes": proto::preview::PREVIEW_MAX_BYTES,
        "app_ports": {
            "lo": *proto::app::APP_PORTS.start(),
            "hi": *proto::app::APP_PORTS.end(),
        },
        "tail_complete": tail_complete,
    });
    serde_json::to_string_pretty(&constants).expect("the constants render") + "\n"
}

/// The drift check: the checked-in file is an output of the code, so the
/// app's tests never compare against a hand-kept copy.
#[test]
fn the_checked_in_constants_are_what_the_code_says() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/constants.json");
    let want = rendered();
    if std::env::var_os("TUNEL_UPDATE_CONSTANTS").is_some() {
        fs::write(&path, &want).expect("the constants file can be written");
        return;
    }
    match fs::read_to_string(&path) {
        Ok(found) => assert!(
            found == want,
            "{} differs from what the code says.\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
        Err(err) => panic!(
            "{} could not be read: {err}\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
    }
}
