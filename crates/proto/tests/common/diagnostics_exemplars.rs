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
            "touch-start",
            json!({"kind": "touch", "t": 3050, "phase": "start", "control": "data-send",
            "at": "m1", "gesture": 7, "x": 38, "y": 85}),
        ),
        (
            "action",
            json!({"kind": "action", "t": 3120, "name": "back"}),
        ),
        (
            "action-back-outcome",
            json!({"kind": "action", "t": 3125, "name": "back", "outcome": "save-then-leave"}),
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
            "focus-editor",
            json!({"kind": "focus", "t": 3250, "field": "data-editor-host", "change": "gained"}),
        ),
        (
            "layout-editor-no-caret",
            json!({"kind": "layout", "t": 4015, "moment": "focus", "layout_w": 393,
            "layout_h": 793, "vv_h": 396, "vv_top": 0, "vv_scale_pct": 100,
            "screen": "file-edit", "file_kind": "md",
            "field": {"name": "data-editor-host", "clip": [0, 48, 393, 300]},
            "column_scroll": 0, "scroll_y": 0}),
        ),
        (
            "viewport",
            json!({"kind": "viewport", "t": 3300, "height": 520, "offset_top": 0,
            "scale_pct": 100, "trigger": "resize", "page_top": 59, "scroll_y": 0,
            "layout_h": 793}),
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
            "link-timeout",
            json!({"kind": "link", "t": 3560, "change": "timeout"}),
        ),
        (
            "pdf",
            json!({"kind": "pdf", "t": 3570, "change": "drawn", "zoom_pct": 250,
            "page": 3, "ms": 412, "canvas_mib": 96}),
        ),
        (
            "pdf-resize",
            json!({"kind": "pdf", "t": 3580, "change": "resize", "zoom_pct": 100,
            "width": 393, "height": 640}),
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
            "layout",
            json!({"kind": "layout", "t": 4000, "moment": "settled", "layout_w": 393,
            "layout_h": 793, "vv_h": 396, "vv_top": 0, "vv_scale_pct": 100,
            "screen": "file-edit", "file_kind": "tex", "column": [0, 0, 393, 396],
            "header": [0, 0, 393, 48], "back": [8, 4, 60, 40], "back_hit": true,
            "field": {"name": "data-rename-input", "rect": [16, 120, 361, 40],
            "clip": [16, 120, 361, 30]}, "sheet": [0, -4, 393, 400],
            "column_scroll": 0, "scroll_y": 0}),
        ),
        (
            "layout-minimal",
            json!({"kind": "layout", "t": 4010, "moment": "start", "layout_w": 393,
            "layout_h": 793, "vv_h": 0, "vv_top": 0, "vv_scale_pct": 100,
            "screen": "workspaces", "column_scroll": 0, "scroll_y": 0}),
        ),
        (
            "touch-sample",
            json!({"kind": "touch-sample", "t": 4020, "gesture": 7,
            "control": "data-file-back", "rect": [8, 4, 60, 40], "hit": false}),
        ),
        (
            "mic-tap",
            json!({"kind": "mic", "t": 5000, "attempt": 1, "stage": "tap",
            "since_tap_ms": 0, "target": "composer", "focused": true,
            "activation_now": false, "activation_ever": true}),
        ),
        (
            "mic-resume",
            json!({"kind": "mic", "t": 5004, "attempt": 1, "stage": "resume",
            "since_tap_ms": 4, "outcome": "ok", "context_before": "suspended",
            "context": "running"}),
        ),
        (
            "mic-media-failed",
            json!({"kind": "mic", "t": 5300, "attempt": 1, "stage": "media",
            "since_tap_ms": 300, "outcome": "failed", "error": "not-allowed"}),
        ),
        (
            "mic-track",
            json!({"kind": "mic", "t": 5310, "attempt": 2, "stage": "track",
            "since_tap_ms": 310, "outcome": "failed", "track": "live-muted"}),
        ),
        (
            "mic-worklet-timeout",
            json!({"kind": "mic", "t": 10_400, "attempt": 2, "stage": "worklet-ready",
            "since_tap_ms": 5400, "outcome": "timeout", "context": "interrupted",
            "track": "live"}),
        ),
        (
            "mic-preparing",
            json!({"kind": "mic", "t": 10_000, "attempt": 2, "stage": "preparing",
            "since_tap_ms": 5000}),
        ),
        (
            "mic-cancelled",
            json!({"kind": "mic", "t": 10_500, "attempt": 2, "stage": "cancelled",
            "since_tap_ms": 5500, "cause": "tap"}),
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
