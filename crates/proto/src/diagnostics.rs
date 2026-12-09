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
words!(LinkChange { Opened => "opened", Closed => "closed", Resumed => "resumed", Ack => "ack" });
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
                ..
            } => {
                within_t(*t)
                    && data_name(control)
                    && short_opt(at)
                    && acted.is_some() == (*phase != TouchPhase::Start)
            }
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
                ..
            } => {
                within_t(*t)
                    && within_px(*height)
                    && within_px(*offset_top)
                    && (10..=1000).contains(scale_pct)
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
