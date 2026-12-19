//! The constants the app mirrors, written to `tests/constants.json` so the
//! app's tests compare against a file Rust generates instead of reading Rust
//! source as text.

use std::fs;
use std::path::Path;

use proto::diagnostics as diag;
use proto::push::PushKind;
use proto::wire::ServerMsg;

#[path = "common/diagnostics_exemplars.rs"]
mod exemplars;

const REGENERATE: &str = "TUNEL_UPDATE_CONSTANTS=1 cargo test -p proto --test constants";

fn words<T: Copy>(all: &[T], wire: fn(T) -> &'static str) -> Vec<&'static str> {
    all.iter().map(|&w| wire(w)).collect()
}

fn diagnostics() -> serde_json::Value {
    let mut exemplars: serde_json::Map<String, serde_json::Value> = exemplars::events()
        .into_iter()
        .map(|(kind, event)| (kind.to_string(), event))
        .collect();
    exemplars.insert("piece".into(), exemplars::piece());
    serde_json::json!({
        "schema": diag::DIAG_SCHEMA,
        "piece_frame_bytes": diag::DIAG_PIECE_FRAME_BYTES,
        "max_string_bytes": diag::DIAG_MAX_STRING_BYTES,
        "max_t_ms": diag::DIAG_MAX_T_MS,
        "max_px": diag::DIAG_MAX_PX,
        "gap_ms": diag::DIAG_GAP_MS,
        "older_server_refusal": diag::DIAG_OLDER_SERVER_REFUSAL,
        "words": {
            "display": words(diag::Display::ALL, diag::Display::as_wire),
            "browser": words(diag::Browser::ALL, diag::Browser::as_wire),
            "pane": words(diag::Pane::ALL, diag::Pane::as_wire),
            "direction": words(diag::Direction::ALL, diag::Direction::as_wire),
            "activity": words(diag::Activity::ALL, diag::Activity::as_wire),
            "back_outcome": words(diag::BackOutcome::ALL, diag::BackOutcome::as_wire),
            "history_phase": words(diag::HistoryPhase::ALL, diag::HistoryPhase::as_wire),
            "touch_phase": words(diag::TouchPhase::ALL, diag::TouchPhase::as_wire),
            "focus_change": words(diag::FocusChange::ALL, diag::FocusChange::as_wire),
            "focus_cause": words(diag::FocusCause::ALL, diag::FocusCause::as_wire),
            "viewport_trigger": words(diag::ViewportTrigger::ALL, diag::ViewportTrigger::as_wire),
            "lifecycle_change": words(diag::LifecycleChange::ALL, diag::LifecycleChange::as_wire),
            "link_change": words(diag::LinkChange::ALL, diag::LinkChange::as_wire),
            "card_kind": words(diag::CardKind::ALL, diag::CardKind::as_wire),
            "card_change": words(diag::CardChange::ALL, diag::CardChange::as_wire),
            "render_reason": words(diag::RenderReason::ALL, diag::RenderReason::as_wire),
            "error_category": words(diag::ErrorCategory::ALL, diag::ErrorCategory::as_wire),
            "bundle": words(diag::Bundle::ALL, diag::Bundle::as_wire),
            "pdf_stage": words(diag::PdfStage::ALL, diag::PdfStage::as_wire),
            "pdf_change": words(diag::PdfChange::ALL, diag::PdfChange::as_wire),
            "action": words(diag::ActionName::ALL, diag::ActionName::as_wire),
            "screen": words(diag::Screen::ALL, diag::Screen::as_wire),
            "layout_moment": words(diag::LayoutMoment::ALL, diag::LayoutMoment::as_wire),
            "file_kind": words(diag::FileKind::ALL, diag::FileKind::as_wire),
            "mic_stage": words(diag::MicStage::ALL, diag::MicStage::as_wire),
            "mic_outcome": words(diag::MicOutcome::ALL, diag::MicOutcome::as_wire),
            "mic_error": words(diag::MicError::ALL, diag::MicError::as_wire),
            "mic_context": words(diag::MicContext::ALL, diag::MicContext::as_wire),
            "mic_track": words(diag::MicTrack::ALL, diag::MicTrack::as_wire),
            "mic_target": words(diag::MicTarget::ALL, diag::MicTarget::as_wire),
            "mic_cause": words(diag::MicCause::ALL, diag::MicCause::as_wire),
        },
        "exemplars": exemplars,
    })
}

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
        "diagnostics": diagnostics(),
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
