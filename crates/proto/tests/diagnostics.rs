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
    rejects("touch", json!({"acted": null}), "end without acted");
    rejects("touch", json!({"phase": "start"}), "start with acted");
    accepts(
        "touch",
        json!({"phase": "start", "acted": null}),
        "start without acted",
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
