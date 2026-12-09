//! One valid event per kind and one valid piece. `constants.json` carries
//! them, and the app's constructors are checked against them.

use serde_json::{json, Value};

pub const RECORDING: &str = "0123456789abcdef0123456789abcdef";

pub fn events() -> Vec<(&'static str, Value)> {
    vec![
        (
            "start",
            json!({"kind": "start", "t": 0, "build": "tunel-shell-under-test",
            "display": "home-screen", "browser": "safari", "browser_major": 18,
            "screen_w": 414, "screen_h": 896, "viewport_w": 414, "viewport_h": 780,
            "dpr_pct": 300, "format_messages": true, "thinking_animation": false}),
        ),
        (
            "scroll",
            json!({"kind": "scroll", "t": 1200, "pane": "resident", "pane_no": 1,
            "at": "m1", "top": -12, "height": 4800, "viewport": 700}),
        ),
        (
            "history",
            json!({"kind": "history", "t": 2500, "pane_no": 1, "batch": 3, "at": "m1",
            "direction": "older", "phase": "committed", "since_ask_ms": 140, "floor": false,
            "newest": true, "rows_added": 20, "rows_removed": 0, "correction": -4,
            "seq": 812, "part": 2}),
        ),
        (
            "callback-gap",
            json!({"kind": "callback-gap", "t": 3000, "gap_ms": 220,
            "activity": "scrolling"}),
        ),
        (
            "touch",
            json!({"kind": "touch", "t": 3100, "phase": "end", "control": "data-send",
            "at": "m1", "gesture": 7, "acted": true}),
        ),
        (
            "pinch",
            json!({"kind": "pinch", "t": 3150, "phase": "cancel",
            "at": "notes.md", "moves": 1, "ratio_pct": 104}),
        ),
        (
            "focus",
            json!({"kind": "focus", "t": 3200, "field": "data-chat", "change": "lost",
            "cause": "rebuild", "text": "hello"}),
        ),
        (
            "viewport",
            json!({"kind": "viewport", "t": 3300, "height": 520, "offset_top": 0,
            "scale_pct": 100, "trigger": "resize"}),
        ),
        (
            "lifecycle",
            json!({"kind": "lifecycle", "t": 3400, "change": "pageshow-restored"}),
        ),
        (
            "link",
            json!({"kind": "link", "t": 3500, "change": "closed", "code": 1006}),
        ),
        (
            "card",
            json!({"kind": "card", "t": 3600, "card": "approval", "request_id": "r1",
            "change": "shown"}),
        ),
        (
            "link-ack",
            json!({"kind": "link", "t": 3550, "change": "ack", "rtt_ms": 38}),
        ),
        (
            "scroll-minimal",
            json!({"kind": "scroll", "t": 1300, "pane": "file", "pane_no": 2,
            "top": 0, "height": 900, "viewport": 700}),
        ),
        (
            "render",
            json!({"kind": "render", "t": 3700, "reason": "history", "pane_no": 1,
            "at": "m1", "rows": 40, "correction": 0}),
        ),
        (
            "error",
            json!({"kind": "error", "t": 3800, "category": "type-error",
            "bundle": "app.js", "line": 10, "column": 4}),
        ),
        (
            "error-pdf",
            json!({"kind": "error", "t": 3900, "category": "pdf", "pdf_stage": "fatal"}),
        ),
    ]
}

pub fn piece() -> Value {
    json!({"schema": 1, "recording": RECORDING, "segment": 0, "piece": 0, "last": true,
        "dropped": {"events": 0, "pieces": 0},
        "events": events().into_iter().map(|(_, e)| e).collect::<Vec<_>>()})
}
