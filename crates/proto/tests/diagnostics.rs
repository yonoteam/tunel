//! The diagnostics piece and the declared events.

#[path = "common/diagnostics_exemplars.rs"]
mod exemplars;

use proto::diagnostics::{Event, Piece, DIAG_GAP_MS};
use serde_json::{json, Value};

fn exemplar(kind: &str) -> Value {
    exemplars::events()
        .into_iter()
        .find(|(k, _)| *k == kind)
        .unwrap_or_else(|| panic!("no exemplar for {kind}"))
        .1
}

fn with(kind: &str, edits: Value) -> Value {
    let mut event = exemplar(kind);
    for (field, value) in edits.as_object().expect("edits are an object") {
        if value.is_null() {
            event.as_object_mut().unwrap().remove(field);
        } else {
            event[field] = value.clone();
        }
    }
    event
}

fn rejects(kind: &str, edits: Value, why: &str) {
    let event = with(kind, edits);
    assert!(Event::parse(&event).is_none(), "{why}: {event}");
}

fn accepts(kind: &str, edits: Value, why: &str) {
    let event = with(kind, edits);
    assert!(Event::parse(&event).is_some(), "{why}: {event}");
}

#[test]
fn every_exemplar_parses() {
    for (kind, event) in exemplars::events() {
        let parsed = Event::parse(&event).unwrap_or_else(|| panic!("{kind} exemplar is invalid"));
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            event,
            "{kind} does not round-trip"
        );
    }
    assert!(Piece::parse(&exemplars::piece()).is_some());
}

#[test]
fn each_rule_beyond_the_types_rejects_its_counterexample() {
    let long = "x".repeat(proto::diagnostics::DIAG_MAX_STRING_BYTES + 1);
    accepts(
        "start",
        json!({"build": "tunel-shell-under-test"}),
        "the vitest build id",
    );
    rejects("start", json!({"build": ""}), "empty build");
    rejects(
        "start",
        json!({"build": "b".repeat(65)}),
        "build over 64 bytes",
    );
    rejects("start", json!({"browser_major": 1000}), "browser major");
    rejects("start", json!({"screen_w": 16385}), "size");
    rejects("start", json!({"dpr_pct": 49}), "dpr low");
    rejects("start", json!({"dpr_pct": 801}), "dpr high");
    rejects("start", json!({"t": 86_400_001u32}), "t over a day");
    rejects("scroll", json!({"at": long}), "long string");
    rejects("scroll", json!({"top": 10_000_001}), "top over range");
    rejects(
        "scroll",
        json!({"height": 10_000_001u32}),
        "height over range",
    );
    accepts("scroll", json!({"top": -10_000_000}), "negative overscroll");
    rejects("viewport", json!({"scale_pct": 9}), "scale low");
    rejects("viewport", json!({"scale_pct": 1001}), "scale high");
    rejects("viewport", json!({"offset_top": 10_000_001u32}), "offset");
    rejects(
        "callback-gap",
        json!({"gap_ms": DIAG_GAP_MS}),
        "gap at the floor",
    );
    accepts(
        "callback-gap",
        json!({"gap_ms": DIAG_GAP_MS + 1}),
        "gap above the floor",
    );
    rejects(
        "history",
        json!({"since_ask_ms": 86_400_001u32}),
        "since_ask_ms",
    );
    rejects(
        "history",
        json!({"rows_added": null}),
        "committed without rows_added",
    );
    rejects(
        "history",
        json!({"rows_removed": null}),
        "committed without rows_removed",
    );
    rejects(
        "history",
        json!({"correction": null}),
        "committed without correction",
    );
    accepts(
        "history",
        json!({"seq": null, "part": null}),
        "seq and part are optional",
    );
    for field in ["rows_added", "rows_removed", "correction", "seq", "part"] {
        let mut edits = json!({"phase": "asked", "rows_added": null, "rows_removed": null,
            "correction": null, "seq": null, "part": null});
        edits[field] = json!(1);
        rejects(
            "history",
            edits,
            &format!("{field} on a phase that is not committed"),
        );
    }
    accepts(
        "history",
        json!({"phase": "asked", "rows_added": null, "rows_removed": null, "correction": null,
            "seq": null, "part": null}),
        "an asked history carries none of them",
    );
    rejects("touch-start", json!({"y": null}), "x without y");
    accepts(
        "touch-start",
        json!({"x": null, "y": null}),
        "a start from a build without coordinates",
    );
    accepts("touch-start", json!({}), "a start with its coordinates");
    rejects(
        "touch",
        json!({"x": 38, "y": 85}),
        "coordinates after the start",
    );
    rejects("touch-start", json!({"x": 10_000_001u32}), "x");
    accepts(
        "viewport",
        json!({"page_top": null, "scroll_y": null, "layout_h": null}),
        "the viewport shape of a build before this one",
    );
    rejects(
        "viewport",
        json!({"layout_h": null}),
        "two of the three new viewport fields",
    );
    rejects(
        "viewport",
        json!({"layout_h": 10_000_001u32}),
        "layout height",
    );
    rejects("viewport", json!({"scroll_y": -10_000_001i32}), "scroll");
    rejects("viewport", json!({"page_top": 10_000_001}), "page top");
    rejects("action", json!({"name": "forward"}), "an unknown action");
    for outcome in [
        "leave",
        "save-then-leave",
        "ignored-saving",
        "conflict",
        "guarded",
    ] {
        accepts(
            "action-back-outcome",
            json!({ "outcome": outcome }),
            "a Back's outcome",
        );
    }
    accepts(
        "action-back-outcome",
        json!({"outcome": null}),
        "a Back from a build before outcomes",
    );
    rejects(
        "action-back-outcome",
        json!({"name": "send"}),
        "an outcome on a handler that is not Back",
    );
    rejects(
        "action-back-outcome",
        json!({"outcome": "stayed"}),
        "an unknown outcome",
    );
    rejects(
        "touch",
        json!({"acted": "yes"}),
        "an acted of the wrong type",
    );
    rejects(
        "touch",
        json!({"phase": "start", "acted": false}),
        "a start carrying acted",
    );
    accepts("touch", json!({"acted": true}), "an older end with acted");
    accepts(
        "touch",
        json!({"phase": "cancel", "acted": false}),
        "an older cancel with acted",
    );
    accepts("touch", json!({"acted": null}), "an end without acted");
    accepts(
        "touch",
        json!({"phase": "cancel", "acted": null}),
        "a cancel without acted",
    );
    accepts(
        "touch",
        json!({"phase": "start", "acted": null}),
        "a start without acted",
    );
    for name in [
        "send",
        "data-",
        "data-Send",
        "data-send=\"x\"",
        "data-a b",
        "data-answer-text=0",
    ] {
        rejects(
            "touch",
            json!({"control": name}),
            "a touch control that is not a data- name",
        );
        rejects(
            "focus",
            json!({"field": name}),
            "a focus field that is not a data- name",
        );
    }
    rejects(
        "pinch",
        json!({"phase": "start"}),
        "start with moves and a ratio",
    );
    accepts(
        "pinch",
        json!({"phase": "start", "moves": 0, "ratio_pct": 100}),
        "start before any move",
    );
    rejects("pinch", json!({"ratio_pct": 9}), "ratio low");
    rejects("pinch", json!({"ratio_pct": 1001}), "ratio high");
    rejects("pinch", json!({"at": long}), "long at");
    rejects("focus", json!({"change": "gained"}), "text on gained");
    rejects("focus", json!({"text": long}), "long text");
    rejects("link", json!({"code": 999}), "code low");
    rejects("link", json!({"code": 5000}), "code high");
    rejects("link", json!({"change": "opened"}), "code on opened");
    rejects("link", json!({"rtt_ms": 5}), "rtt on closed");
    accepts(
        "link",
        json!({"change": "ack", "code": null, "rtt_ms": 5}),
        "rtt on ack",
    );
    rejects(
        "link",
        json!({"change": "ack", "code": null, "rtt_ms": 86_400_001u32}),
        "rtt range",
    );
    rejects("link-timeout", json!({"code": 1006}), "code on a timeout");
    rejects("link-timeout", json!({"rtt_ms": 5}), "rtt on a timeout");
    rejects("pdf", json!({"zoom_pct": 99}), "pdf zoom low");
    rejects("pdf", json!({"zoom_pct": 401}), "pdf zoom high");
    rejects("pdf", json!({"page": null}), "drawn without a page");
    rejects("pdf", json!({"ms": null}), "drawn without its time");
    rejects("pdf", json!({"ms": 86_400_001u32}), "drawing time range");
    rejects("pdf", json!({"width": 393}), "a width on drawn");
    rejects(
        "pdf",
        json!({"canvas_mib": null}),
        "drawn without its canvas memory",
    );
    rejects(
        "pdf",
        json!({"canvas_mib": 10_000_001}),
        "canvas memory range",
    );
    rejects("pdf", json!({"change": "zoom"}), "a page and time on zoom");
    accepts(
        "pdf",
        json!({"change": "zoom", "page": null, "ms": null, "canvas_mib": null}),
        "zoom alone",
    );
    rejects(
        "pdf-resize",
        json!({"height": null}),
        "resize without a height",
    );
    rejects(
        "pdf-resize",
        json!({"width": null}),
        "resize without a width",
    );
    rejects(
        "pdf-resize",
        json!({"width": 10_000_001}),
        "resize width range",
    );
    rejects("pdf-resize", json!({"page": 1}), "a page on resize");
    rejects(
        "pdf-resize",
        json!({"canvas_mib": 10}),
        "canvas memory on resize",
    );
    rejects(
        "render",
        json!({"correction": 10_000_001}),
        "render correction",
    );
    rejects("card", json!({"request_id": long}), "long request id");
    rejects("error", json!({"category": "pdf"}), "pdf without a stage");
    rejects(
        "error",
        json!({"pdf_stage": "ready"}),
        "a stage on a non-pdf error",
    );
    rejects(
        "error",
        json!({"category": "pdf", "pdf_stage": "fatal"}),
        "bundle, line and column on a pdf error",
    );
    accepts(
        "error",
        json!({"category": "pdf", "pdf_stage": "fatal", "bundle": null, "line": null, "column": null}),
        "a pdf error",
    );
}

#[test]
fn a_layout_sample_is_geometry_and_closed_names_only() {
    accepts("layout", json!({}), "a layout with every field");
    accepts(
        "layout-minimal",
        json!({}),
        "a layout with only the required fields",
    );
    accepts(
        "layout",
        json!({"column": [-12, -400, 393, 793], "column_scroll": -3, "scroll_y": -61}),
        "a rectangle above the viewport and an overscroll",
    );
    accepts(
        "layout",
        json!({"field": {"name": "data-editor-host", "rect": [16, 120, 2, 18],
            "clip": [16, 120, 0, 0]}}),
        "an editor caret clipped away",
    );
    accepts(
        "layout-editor-no-caret",
        json!({}),
        "an editor field with no caret rectangle",
    );
    for moment in ["reveal", "revealed"] {
        accepts(
            "layout",
            json!({ "moment": moment }),
            "a sample at a reveal write",
        );
    }
    rejects("layout", json!({"extra": 1}), "an unknown field");
    rejects(
        "layout",
        json!({"field": {"name": "data-chat", "rect": [0, 0, 1, 1], "clip": [0, 0, 1, 1],
            "text": "hello"}}),
        "an unknown field on the focused field",
    );
    rejects(
        "layout",
        json!({"screen": "inbox"}),
        "a screen outside the list",
    );
    rejects(
        "layout",
        json!({"moment": "later"}),
        "a moment outside the list",
    );
    rejects(
        "layout",
        json!({"file_kind": "docx"}),
        "a file kind outside the list",
    );
    for rect in ["column", "header", "back", "sheet"] {
        rejects(
            "layout",
            json!({ rect: [0, 0, -1, 40] }),
            "a negative width",
        );
        rejects(
            "layout",
            json!({ rect: [0, 0, 40, -1] }),
            "a negative height",
        );
        rejects(
            "layout",
            json!({ rect: [0, 0, 10_000_001, 40] }),
            "a width over range",
        );
        rejects(
            "layout",
            json!({ rect: [-10_000_001, 0, 4, 4] }),
            "an x under range",
        );
        rejects("layout", json!({ rect: [0, 0, 4] }), "three numbers");
        rejects("layout", json!({ rect: [0, 0, 4, 4.5] }), "a fraction");
    }
    rejects(
        "layout",
        json!({"field": {"name": "data-chat", "rect": [0, 0, -1, 1], "clip": [0, 0, 1, 1]}}),
        "a negative field width",
    );
    rejects(
        "layout",
        json!({"field": {"name": "data-chat", "rect": [0, 0, 1, 1], "clip": [0, 0, 1, -1]}}),
        "a negative clip height",
    );
    rejects(
        "layout",
        json!({"field": {"name": "chat", "rect": [0, 0, 1, 1], "clip": [0, 0, 1, 1]}}),
        "a field name that is not a data- name",
    );
    rejects("layout", json!({"layout_w": -1}), "a negative layout width");
    rejects(
        "layout",
        json!({"layout_h": 10_000_001u32}),
        "a layout height over range",
    );
    rejects(
        "layout",
        json!({"vv_h": 10_000_001u32}),
        "a visible height over range",
    );
    rejects("layout", json!({"vv_scale_pct": 9}), "a scale low");
    rejects("layout", json!({"vv_scale_pct": 1001}), "a scale high");
    rejects(
        "layout",
        json!({"scroll_y": 10_000_001}),
        "a scroll over range",
    );
    rejects(
        "layout",
        json!({"column_scroll": -10_000_001}),
        "a column scroll under range",
    );
    rejects("layout", json!({"t": 86_400_001u32}), "t over a day");
    rejects(
        "layout",
        json!({"back_hit": "yes"}),
        "a centre hit of the wrong type",
    );
    accepts(
        "touch-sample",
        json!({}),
        "a touch sample that missed its control",
    );
    accepts(
        "touch-sample",
        json!({"hit": true}),
        "a touch sample with hit",
    );
    rejects(
        "touch-sample",
        json!({"hit": null}),
        "a touch sample without hit",
    );
    rejects(
        "touch-sample",
        json!({"control": "file-back"}),
        "a control that is not a data- name",
    );
    rejects(
        "touch-sample",
        json!({"rect": [0, 0, -1, 4]}),
        "a negative width",
    );
    rejects("touch-sample", json!({"x": 4}), "an unknown field");
    rejects("touch-sample", json!({"t": 86_400_001u32}), "t over a day");
}

/// Each instrumented handler in the app names itself in an `action` event.
#[test]
fn every_handler_name_is_an_action() {
    for name in [
        "back",
        "new-resident",
        "send",
        "stop",
        "approval",
        "deploy-submit",
        "deploy-decline",
        "root-submit",
    ] {
        accepts("action", json!({ "name": name }), "a handler's action name");
    }
}

#[test]
fn the_envelope_is_strict() {
    let mut piece = exemplars::piece();
    piece["recording"] = json!("ABCDEF0123456789abcdef0123456789");
    assert!(Piece::parse(&piece).is_none(), "uppercase recording");
    for edit in [
        ("schema", json!(2)),
        ("recording", json!("abc")),
        ("extra", json!(1)),
    ] {
        let mut piece = exemplars::piece();
        piece[edit.0] = edit.1;
        assert!(Piece::parse(&piece).is_none(), "{} accepted", edit.0);
    }
    let mut piece = exemplars::piece();
    piece.as_object_mut().unwrap().remove("dropped");
    assert!(Piece::parse(&piece).is_none(), "missing dropped");
    let mut piece = exemplars::piece();
    piece.as_object_mut().unwrap().remove("last");
    assert!(Piece::parse(&piece).is_some(), "last may be absent");
    let mut piece = exemplars::piece();
    piece["dropped"]["extra"] = json!(1);
    assert!(Piece::parse(&piece).is_none(), "unknown dropped field");
}

#[test]
fn optional_fields_are_absent_never_null_and_integers_have_no_fraction() {
    let mut touch = exemplar("touch");
    touch["acted"] = Value::Null;
    assert!(Event::parse(&touch).is_none(), "acted: null");
    let mut scroll = exemplar("scroll");
    scroll["top"] = json!(1.5);
    assert!(Event::parse(&scroll).is_none(), "top: 1.5");
    let mut scroll = exemplar("scroll");
    scroll["at"] = Value::Null;
    assert!(Event::parse(&scroll).is_none(), "at: null");
    let mut scroll = exemplar("scroll");
    scroll["extra"] = json!(1);
    assert!(Event::parse(&scroll).is_none(), "unknown field");
    let mut scroll = exemplar("scroll");
    scroll["top"] = json!(3.0);
    assert!(Event::parse(&scroll).is_none(), "top: 3.0");

    let bare = with("scroll", json!({"at": null}));
    let parsed = Event::parse(&bare).expect("a scroll without at");
    assert!(
        serde_json::to_value(&parsed).unwrap().get("at").is_none(),
        "a None field is absent"
    );
}

/// A microphone attempt is stage and outcome words, elapsed times, flags and
/// a recording-local number: no error text, device, audio or editor content.
#[test]
fn a_microphone_event_is_stages_outcomes_and_closed_words_only() {
    for stage in [
        "context",
        "resume",
        "media",
        "track",
        "worklet-load",
        "worklet-ready",
        "begin",
    ] {
        for outcome in ["ok", "failed", "timeout"] {
            let edits = json!({"stage": stage, "outcome": outcome, "error": null});
            if stage == "context" && outcome != "failed" {
                rejects(
                    "mic-media-failed",
                    edits,
                    "a context step is noted only when it fails",
                );
            } else {
                accepts("mic-media-failed", edits, "a step and its outcome");
            }
        }
        rejects(
            "mic-media-failed",
            json!({"stage": stage, "outcome": null, "error": null}),
            "a step without an outcome",
        );
    }
    for stage in ["first-buffer", "preparing"] {
        accepts(
            "mic-preparing",
            json!({"stage": stage}),
            "a moment with no outcome",
        );
        rejects(
            "mic-preparing",
            json!({"stage": stage, "outcome": "ok"}),
            "a moment with an outcome",
        );
    }
    for error in [
        "not-allowed",
        "not-readable",
        "abort",
        "invalid-state",
        "security",
        "overconstrained",
        "other",
    ] {
        accepts(
            "mic-media-failed",
            json!({"error": error}),
            "a closed error name",
        );
    }
    rejects(
        "mic-media-failed",
        json!({"error": "NotAllowedError"}),
        "the browser's own error name",
    );
    rejects(
        "mic-media-failed",
        json!({"error": "Permission denied by system"}),
        "error text",
    );
    rejects(
        "mic-media-failed",
        json!({"outcome": "timeout"}),
        "an error on a timeout",
    );
    accepts(
        "mic-media-failed",
        json!({"error": null}),
        "a failure with no error to name",
    );
    for state in ["running", "suspended", "interrupted", "closed", "other"] {
        accepts(
            "mic-resume",
            json!({"context": state, "context_before": state}),
            "a context state",
        );
    }
    rejects(
        "mic-resume",
        json!({"context": "Running"}),
        "an open context state",
    );
    rejects(
        "mic-media-failed",
        json!({"context_before": "suspended"}),
        "the state before resume outside resume",
    );
    for track in ["absent", "live", "live-muted", "ended", "ended-muted"] {
        accepts("mic-track", json!({"track": track}), "a track state");
    }
    rejects(
        "mic-track",
        json!({"track": "muted"}),
        "an open track state",
    );
    rejects(
        "mic-track",
        json!({"track_label": "iPhone Microphone"}),
        "a device name",
    );

    accepts(
        "mic-tap",
        json!({"activation_now": null, "activation_ever": null}),
        "a browser without user activation",
    );
    rejects(
        "mic-tap",
        json!({"activation_ever": null}),
        "only one activation flag",
    );
    accepts(
        "mic-tap",
        json!({"target": "editor", "focused": false}),
        "the editor target",
    );
    rejects(
        "mic-tap",
        json!({"target": null}),
        "a tap without its target",
    );
    rejects(
        "mic-tap",
        json!({"focused": null}),
        "a tap without its focus",
    );
    rejects("mic-tap", json!({"target": "data-chat"}), "an open target");
    rejects(
        "mic-tap",
        json!({"since_tap_ms": 1}),
        "a tap is the attempt's origin",
    );
    rejects("mic-tap", json!({"outcome": "ok"}), "a tap has no outcome");
    for (field, value) in [
        ("target", json!("composer")),
        ("focused", json!(true)),
        ("activation_now", json!(true)),
        ("cause", json!("tap")),
        ("context_before", json!("running")),
    ] {
        rejects(
            "mic-preparing",
            json!({ field: value }),
            &format!("{field} outside its stage"),
        );
    }

    for cause in [
        "tap",
        "navigation",
        "hidden",
        "target",
        "send",
        "track",
        "context",
        "worklet",
        "consumer",
    ] {
        accepts(
            "mic-cancelled",
            json!({"cause": cause}),
            "a closed cancel cause",
        );
    }
    rejects(
        "mic-cancelled",
        json!({"cause": null}),
        "a cancel without its cause",
    );
    rejects(
        "mic-cancelled",
        json!({"cause": "timeout"}),
        "an open cancel cause",
    );
    rejects(
        "mic-cancelled",
        json!({"outcome": "failed"}),
        "a cancel has no outcome",
    );

    rejects("mic-tap", json!({"attempt": 0}), "attempts count from one");
    rejects(
        "mic-preparing",
        json!({"since_tap_ms": 86_400_001u32}),
        "since_tap_ms over a day",
    );
    rejects(
        "mic-preparing",
        json!({"stage": "chunk"}),
        "a per-chunk stage",
    );
    rejects("mic-preparing", json!({"level": 12}), "a sound level");
    rejects("mic-preparing", json!({"text": "hello"}), "dictated text");
    rejects(
        "mic-preparing",
        json!({"request_id": "0123456789abcdef"}),
        "a session identifier",
    );
}

/// A recording from a phone that knows microphone events, read by a server
/// that does not, keeps every event the older server knows.
#[test]
fn an_unknown_event_kind_costs_only_itself() {
    let mut unknown = exemplar("mic-tap");
    unknown["kind"] = json!("mic-from-a-later-phone");
    assert!(Event::parse(&unknown).is_none());
    let mut piece = exemplars::piece();
    piece["events"].as_array_mut().unwrap().push(unknown);
    let parsed = Piece::parse(&piece).expect("the envelope stays valid");
    let valid = parsed
        .events
        .iter()
        .filter(|e| Event::parse(e).is_some())
        .count();
    assert_eq!(valid, exemplars::events().len());
}
