//! What the phone's diagnostics recorder sends: numbered pieces of declared
//! events. The envelope is strict and drops a whole piece; events are judged
//! one by one, so one invalid event costs only itself.

use serde::{Deserialize, Serialize};

use crate::frame::MAX_FRAME_BYTES;
use crate::payload::absent_or_typed as present;

pub const DIAG_SCHEMA: u16 = 1;
/// The whole serialized `send_frame` message, in UTF-8.
pub const DIAG_PIECE_FRAME_BYTES: usize = 48 * 1024;
pub const DIAG_MAX_STRING_BYTES: usize = 16 * 1024;
/// `t`, `since_ask_ms`, `gap_ms` and `rtt_ms`.
pub const DIAG_MAX_T_MS: u32 = 86_400_000;
/// Every pixel field; `top` and `correction` may be negative to the same extent.
pub const DIAG_MAX_PX: i32 = 10_000_000;
/// A callback gap at or under this is not a gap.
pub const DIAG_GAP_MS: u32 = 50;
/// What a server without the kind answers to the frame.
pub const DIAG_OLDER_SERVER_REFUSAL: &str = "clients may not send 'diagnostics' frames";

const MAX_SIZE_PX: u16 = 16_384;

const _: () = assert!(DIAG_PIECE_FRAME_BYTES < MAX_FRAME_BYTES);

macro_rules! words {
    ($(#[$m:meta])* $name:ident { $($variant:ident => $word:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $word)] $variant),+
        }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub const fn as_wire(self) -> &'static str {
                match self { $($name::$variant => $word),+ }
            }
        }
    };
}

words!(Display { HomeScreen => "home-screen", Browser => "browser" });
words!(Browser {
    Safari => "safari", Chrome => "chrome", Firefox => "firefox", Edge => "edge", Other => "other",
});
words!(Pane { Resident => "resident", Subagent => "subagent", Found => "found", File => "file" });
words!(Direction { Older => "older", Newer => "newer" });
words!(Activity { Scrolling => "scrolling", Drawing => "drawing" });
words!(HistoryPhase {
    Asked => "asked", ReadSent => "read-sent", ReadAnswered => "read-answered",
    Committed => "committed", Cancelled => "cancelled", Edge => "edge", Failed => "failed",
});
words!(TouchPhase { Start => "start", End => "end", Cancel => "cancel" });
words!(FocusChange { Gained => "gained", Lost => "lost" });
words!(FocusCause { Rebuild => "rebuild", Navigation => "navigation" });
words!(ViewportTrigger {
    Resize => "resize", Scroll => "scroll", Focus => "focus", Visibility => "visibility",
    Pageshow => "pageshow", MediaSettled => "media-settled",
});
words!(LifecycleChange {
    Visible => "visible", Hidden => "hidden", PageshowNew => "pageshow-new",
    PageshowRestored => "pageshow-restored", Pagehide => "pagehide",
    PagehidePersisted => "pagehide-persisted", ControllerChanged => "controller-changed",
    Reload => "reload",
});
words!(LinkChange {
    Attempt => "attempt", Timeout => "timeout", Opened => "opened", Closed => "closed",
    Resumed => "resumed", Ack => "ack",
});
words!(CardKind {
    Approval => "approval", Question => "question", Deploy => "deploy", Root => "root",
    Enroll => "enroll", Other => "other",
});
words!(CardChange {
    Shown => "shown", Answered => "answered", Withdrawn => "withdrawn", Redrawn => "redrawn",
    Removed => "removed",
});
words!(RenderReason {
    Frame => "frame", History => "history", Navigation => "navigation",
    Preference => "preference", Resize => "resize", Other => "other",
});
words!(ErrorCategory {
    TypeError => "type-error", RangeError => "range-error", ReferenceError => "reference-error",
    SyntaxError => "syntax-error", Rejection => "rejection", Pdf => "pdf", Unknown => "unknown",
});
words!(Bundle { App => "app.js", Editor => "editor.js" });
words!(PdfStage { Ready => "ready", Rendered => "rendered", Fatal => "fatal" });
words!(PdfChange { Zoom => "zoom", Resize => "resize", Drawn => "drawn" });
words!(Screen {
    Conversation => "conversation", Found => "found", Settings => "settings", Launch => "launch",
    Workspaces => "workspaces", Explorer => "explorer", Reader => "reader",
    FileRendered => "file-rendered", FileEdit => "file-edit", Pdf => "pdf", App => "app",
    Other => "other",
});
words!(LayoutMoment {
    Start => "start", Screen => "screen", Focus => "focus", Settled => "settled",
    Reveal => "reveal", Revealed => "revealed",
});
words!(FileKind { Md => "md", Tex => "tex", Pdf => "pdf", Code => "code" });
words!(ActionName {
    Back => "back", NewResident => "new-resident", Send => "send", Stop => "stop",
    Approval => "approval", DeploySubmit => "deploy-submit", DeployDecline => "deploy-decline",
    RootSubmit => "root-submit",
});
words!(BackOutcome {
    Leave => "leave", SaveThenLeave => "save-then-leave", IgnoredSaving => "ignored-saving",
    Conflict => "conflict", Guarded => "guarded",
});

words!(
    /// A step of starting the microphone, or a moment in an attempt.
    MicStage {
        Tap => "tap", Context => "context", Resume => "resume", Media => "media",
        Track => "track", WorkletLoad => "worklet-load", WorkletReady => "worklet-ready",
        FirstBuffer => "first-buffer", Begin => "begin", Preparing => "preparing",
        Cancelled => "cancelled",
    }
);
words!(MicOutcome { Ok => "ok", Failed => "failed", Timeout => "timeout" });
words!(
    /// The browser's error name, from a fixed list; never its message.
    MicError {
        NotAllowed => "not-allowed", NotReadable => "not-readable", Abort => "abort",
        InvalidState => "invalid-state", Security => "security",
        Overconstrained => "overconstrained", Other => "other",
    }
);
words!(MicContext {
    Running => "running", Suspended => "suspended", Interrupted => "interrupted",
    Closed => "closed", Other => "other",
});
words!(
    /// Whether the microphone track exists, is live, and is muted.
    MicTrack {
        Absent => "absent", Live => "live", LiveMuted => "live-muted", Ended => "ended",
        EndedMuted => "ended-muted",
    }
);
words!(MicTarget { Composer => "composer", Editor => "editor" });
words!(
    /// Why an attempt ended before or while recording: a tap while preparing,
    /// leaving, a hidden page, a target that went away, a failed send, or the
    /// capture's own interruption.
    MicCause {
        Tap => "tap", Navigation => "navigation", Hidden => "hidden", Target => "target",
        Send => "send", Track => "track", Context => "context", Worklet => "worklet",
        Consumer => "consumer",
    }
);

/// A rectangle in layout-client CSS pixels: x, y, width, height. The
/// position may be negative; the size may not.
pub type Rect = [i32; 4];

/// The focused field in a `layout` sample: its `data-` name, its rectangle,
/// and that rectangle cut to every scrolling ancestor's client rectangle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutField {
    pub name: String,
    /// Absent where the editor's caret has no rectangle to measure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    pub clip: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneDropped {
    pub events: u32,
    pub pieces: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Piece {
    pub schema: u16,
    pub recording: String,
    pub segment: u32,
    pub piece: u32,
    #[serde(default)]
    pub last: bool,
    pub dropped: PhoneDropped,
    pub events: Vec<serde_json::Value>,
}

impl Piece {
    /// `None` for anything but a well-formed piece of the current schema.
    pub fn parse(value: &serde_json::Value) -> Option<Piece> {
        let piece = Piece::deserialize(value).ok()?;
        (piece.schema == DIAG_SCHEMA && is_recording_id(&piece.recording)).then_some(piece)
    }
}

fn is_recording_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Event {
    Start {
        t: u32,
        build: String,
        display: Display,
        browser: Browser,
        browser_major: u16,
        screen_w: u16,
        screen_h: u16,
        viewport_w: u16,
        viewport_h: u16,
        dpr_pct: u16,
        format_messages: bool,
        thinking_animation: bool,
    },
    Scroll {
        t: u32,
        pane: Pane,
        pane_no: u32,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        at: Option<String>,
        top: i32,
        height: u32,
        viewport: u32,
    },
    History {
        t: u32,
        pane_no: u32,
        batch: u32,
        at: String,
        direction: Direction,
        phase: HistoryPhase,
        since_ask_ms: u32,
        floor: bool,
        newest: bool,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        rows_added: Option<u16>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        rows_removed: Option<u16>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        correction: Option<i32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        seq: Option<u64>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        part: Option<u32>,
    },
    CallbackGap {
        t: u32,
        gap_ms: u32,
        activity: Activity,
    },
    Touch {
        t: u32,
        phase: TouchPhase,
        control: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        at: Option<String>,
        gesture: u32,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        acted: Option<bool>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        x: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        y: Option<u32>,
    },
    /// In the frame after a touch start: the touched control's rectangle,
    /// and whether the element at the touch point is that control.
    TouchSample {
        t: u32,
        gesture: u32,
        control: String,
        rect: Rect,
        hit: bool,
    },
    /// A two-finger text-zoom pinch: its start, then how it ended. `cancel`
    /// is the browser taking the fingers away; `moves` counts the finger
    /// movements that reached the app, and `ratio_pct` is the distance
    /// between the fingers over the distance when they landed.
    Pinch {
        t: u32,
        phase: TouchPhase,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        at: Option<String>,
        moves: u32,
        ratio_pct: u16,
    },
    Focus {
        t: u32,
        field: String,
        change: FocusChange,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        cause: Option<FocusCause>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        text: Option<String>,
    },
    Viewport {
        t: u32,
        height: u32,
        offset_top: u32,
        scale_pct: u16,
        trigger: ViewportTrigger,
        /// Where the layout viewport's top sits on the page, the page's own
        /// scroll and the layout height. All three or none: a page opened
        /// before they existed sends none, and absent means not measured.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        page_top: Option<i32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        scroll_y: Option<i32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        layout_h: Option<u32>,
    },
    /// One sample of the screen's geometry, taken at `moment`: the layout
    /// and visual viewport, the screen's name, and the rectangles of its
    /// column, header, Back, focused field and sheet where each is shown.
    Layout {
        t: u32,
        moment: LayoutMoment,
        layout_w: u32,
        layout_h: u32,
        vv_h: u32,
        vv_top: u32,
        vv_scale_pct: u16,
        screen: Screen,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        file_kind: Option<FileKind>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        column: Option<Rect>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        header: Option<Rect>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        back: Option<Rect>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        back_hit: Option<bool>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        field: Option<LayoutField>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        sheet: Option<Rect>,
        column_scroll: i32,
        scroll_y: i32,
    },
    /// An instrumented handler that ran past its guards, named by handler.
    Action {
        t: u32,
        name: ActionName,
        /// What a Back did; only on `back`, and absent from older builds.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        outcome: Option<BackOutcome>,
    },
    Lifecycle {
        t: u32,
        change: LifecycleChange,
    },
    Link {
        t: u32,
        change: LinkChange,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        code: Option<u16>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        rtt_ms: Option<u32>,
    },
    Card {
        t: u32,
        card: CardKind,
        request_id: String,
        change: CardChange,
    },
    Render {
        t: u32,
        reason: RenderReason,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        pane_no: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        at: Option<String>,
        rows: u32,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        correction: Option<i32>,
    },
    /// What the PDF viewer did: its zoom set, its frame resized, or a page
    /// drawn, how long the drawing took and the memory all its page drawings
    /// hold after it (`canvas_mib`). Its pinches are `pinch` events.
    Pdf {
        t: u32,
        change: PdfChange,
        zoom_pct: u16,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        page: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        ms: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        width: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        height: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        canvas_mib: Option<u32>,
    },
    /// One step of a dictation attempt starting the microphone, numbered
    /// within the recording, with the time since its tap.
    Mic {
        t: u32,
        attempt: u32,
        stage: MicStage,
        since_tap_ms: u32,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        outcome: Option<MicOutcome>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        error: Option<MicError>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        context_before: Option<MicContext>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        context: Option<MicContext>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        track: Option<MicTrack>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        target: Option<MicTarget>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        focused: Option<bool>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        activation_now: Option<bool>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        activation_ever: Option<bool>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        cause: Option<MicCause>,
    },
    Error {
        t: u32,
        category: ErrorCategory,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        bundle: Option<Bundle>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        line: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        column: Option<u32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        pdf_stage: Option<PdfStage>,
    },
}

fn short(s: &str) -> bool {
    s.len() <= DIAG_MAX_STRING_BYTES
}

/// The name of a `data-` attribute, never a value.
fn data_name(s: &str) -> bool {
    s.strip_prefix("data-").is_some_and(|rest| {
        !rest.is_empty()
            && s.len() <= DIAG_MAX_STRING_BYTES
            && rest
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    })
}

fn short_opt(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(short)
}

fn within_t(ms: u32) -> bool {
    ms <= DIAG_MAX_T_MS
}

fn within_px(px: u32) -> bool {
    i64::from(px) <= i64::from(DIAG_MAX_PX)
}

fn within_signed_px(px: i32) -> bool {
    (-DIAG_MAX_PX..=DIAG_MAX_PX).contains(&px)
}

fn within_rect(&[x, y, w, h]: &Rect) -> bool {
    within_signed_px(x)
        && within_signed_px(y)
        && (0..=DIAG_MAX_PX).contains(&w)
        && (0..=DIAG_MAX_PX).contains(&h)
}

impl Event {
    /// The event as the type declares it, and the rules the types cannot carry.
    pub fn parse(value: &serde_json::Value) -> Option<Event> {
        let event = Event::deserialize(value).ok()?;
        event.validate().then_some(event)
    }

    fn validate(&self) -> bool {
        match self {
            Event::Start {
                t,
                build,
                browser_major,
                screen_w,
                screen_h,
                viewport_w,
                viewport_h,
                dpr_pct,
                ..
            } => {
                within_t(*t)
                    && (1..=64).contains(&build.len())
                    && *browser_major <= 999
                    && [screen_w, screen_h, viewport_w, viewport_h]
                        .iter()
                        .all(|&&n| n <= MAX_SIZE_PX)
                    && (50..=800).contains(dpr_pct)
            }
            Event::Scroll {
                t,
                at,
                top,
                height,
                viewport,
                ..
            } => {
                within_t(*t)
                    && short_opt(at)
                    && within_signed_px(*top)
                    && within_px(*height)
                    && within_px(*viewport)
            }
            Event::History {
                t,
                at,
                phase,
                since_ask_ms,
                rows_added,
                rows_removed,
                correction,
                seq,
                part,
                ..
            } => {
                let committed = *phase == HistoryPhase::Committed;
                within_t(*t)
                    && short(at)
                    && within_t(*since_ask_ms)
                    && if committed {
                        rows_added.is_some()
                            && rows_removed.is_some()
                            && correction.is_some_and(within_signed_px)
                    } else {
                        rows_added.is_none()
                            && rows_removed.is_none()
                            && correction.is_none()
                            && seq.is_none()
                            && part.is_none()
                    }
            }
            Event::CallbackGap { t, gap_ms, .. } => {
                within_t(*t) && *gap_ms > DIAG_GAP_MS && within_t(*gap_ms)
            }
            Event::Touch {
                t,
                phase,
                control,
                at,
                acted,
                x,
                y,
                ..
            } => {
                within_t(*t)
                    && data_name(control)
                    && short_opt(at)
                    && (acted.is_none() || *phase != TouchPhase::Start)
                    && x.is_some() == y.is_some()
                    && (*phase == TouchPhase::Start || x.is_none())
                    && x.is_none_or(within_px)
                    && y.is_none_or(within_px)
            }
            Event::TouchSample {
                t, control, rect, ..
            } => within_t(*t) && data_name(control) && within_rect(rect),
            Event::Pinch {
                t,
                phase,
                at,
                moves,
                ratio_pct,
            } => {
                within_t(*t)
                    && short_opt(at)
                    && within_t(*moves)
                    && (10..=1_000).contains(ratio_pct)
                    && (*phase != TouchPhase::Start || (*moves == 0 && *ratio_pct == 100))
            }
            Event::Focus {
                t,
                field,
                change,
                text,
                ..
            } => {
                within_t(*t)
                    && data_name(field)
                    && short_opt(text)
                    && (text.is_none() || *change == FocusChange::Lost)
            }
            Event::Viewport {
                t,
                height,
                offset_top,
                scale_pct,
                page_top,
                scroll_y,
                layout_h,
                ..
            } => {
                within_t(*t)
                    && within_px(*height)
                    && within_px(*offset_top)
                    && (10..=1000).contains(scale_pct)
                    && page_top.is_some() == scroll_y.is_some()
                    && page_top.is_some() == layout_h.is_some()
                    && page_top.is_none_or(within_signed_px)
                    && scroll_y.is_none_or(within_signed_px)
                    && layout_h.is_none_or(within_px)
            }
            Event::Layout {
                t,
                layout_w,
                layout_h,
                vv_h,
                vv_top,
                vv_scale_pct,
                column,
                header,
                back,
                field,
                sheet,
                column_scroll,
                scroll_y,
                ..
            } => {
                within_t(*t)
                    && [layout_w, layout_h, vv_h, vv_top]
                        .iter()
                        .all(|&&n| within_px(n))
                    && (10..=1000).contains(vv_scale_pct)
                    && [column, header, back, sheet]
                        .iter()
                        .all(|r| r.as_ref().is_none_or(within_rect))
                    && field.as_ref().is_none_or(|f| {
                        data_name(&f.name)
                            && f.rect.as_ref().is_none_or(within_rect)
                            && within_rect(&f.clip)
                    })
                    && within_signed_px(*column_scroll)
                    && within_signed_px(*scroll_y)
            }
            Event::Action { t, name, outcome } => {
                within_t(*t) && (outcome.is_none() || *name == ActionName::Back)
            }
            Event::Lifecycle { t, .. } => within_t(*t),
            Event::Link {
                t,
                change,
                code,
                rtt_ms,
            } => {
                within_t(*t)
                    && code
                        .is_none_or(|c| *change == LinkChange::Closed && (1000..=4999).contains(&c))
                    && rtt_ms.is_none_or(|r| *change == LinkChange::Ack && within_t(r))
            }
            Event::Card { t, request_id, .. } => within_t(*t) && short(request_id),
            Event::Render {
                t, at, correction, ..
            } => within_t(*t) && short_opt(at) && correction.is_none_or(within_signed_px),
            Event::Pdf {
                t,
                change,
                zoom_pct,
                page,
                ms,
                width,
                height,
                canvas_mib,
            } => {
                let drawn = *change == PdfChange::Drawn;
                let resize = *change == PdfChange::Resize;
                within_t(*t)
                    && (100..=400).contains(zoom_pct)
                    && page.is_some() == drawn
                    && ms.is_some_and(within_t) == drawn
                    && canvas_mib.is_some_and(within_px) == drawn
                    && width.is_some_and(within_px) == resize
                    && height.is_some_and(within_px) == resize
            }
            Event::Mic {
                t,
                attempt,
                stage,
                since_tap_ms,
                outcome,
                error,
                context_before,
                context: _,
                track: _,
                target,
                focused,
                activation_now,
                activation_ever,
                cause,
            } => {
                let tap = *stage == MicStage::Tap;
                let step = matches!(
                    stage,
                    MicStage::Context
                        | MicStage::Resume
                        | MicStage::Media
                        | MicStage::Track
                        | MicStage::WorkletLoad
                        | MicStage::WorkletReady
                        | MicStage::Begin
                );
                within_t(*t)
                    && (1..=DIAG_MAX_T_MS).contains(attempt)
                    && within_t(*since_tap_ms)
                    && (!tap || *since_tap_ms == 0)
                    && outcome.is_some() == step
                    && (*stage != MicStage::Context || *outcome == Some(MicOutcome::Failed))
                    && (error.is_none() || *outcome == Some(MicOutcome::Failed))
                    && (context_before.is_none() || *stage == MicStage::Resume)
                    && target.is_some() == tap
                    && focused.is_some() == tap
                    && activation_now.is_some() == activation_ever.is_some()
                    && (activation_now.is_none() || tap)
                    && cause.is_some() == (*stage == MicStage::Cancelled)
            }
            Event::Error {
                t,
                category,
                bundle,
                line,
                column,
                pdf_stage,
            } => {
                within_t(*t)
                    && if *category == ErrorCategory::Pdf {
                        pdf_stage.is_some()
                            && bundle.is_none()
                            && line.is_none()
                            && column.is_none()
                    } else {
                        pdf_stage.is_none()
                    }
            }
        }
    }
}
