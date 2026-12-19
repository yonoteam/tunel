export const DIAG_SCHEMA = 1;
export const DIAG_PIECE_FRAME_BYTES = 48 * 1024;
export const DIAG_MAX_STRING_BYTES = 16 * 1024;
export const DIAG_MAX_T_MS = 86_400_000;
export const DIAG_MAX_PX = 10_000_000;
export const DIAG_GAP_MS = 50;
export const DIAG_OLDER_SERVER_REFUSAL = "clients may not send 'diagnostics' frames";

export const DIAG_WORDS = {
  action: ['back', 'new-resident', 'send', 'stop', 'approval', 'deploy-submit', 'deploy-decline', 'root-submit'],
  activity: ['scrolling', 'drawing'],
  back_outcome: ['leave', 'save-then-leave', 'ignored-saving', 'conflict', 'guarded'],
  browser: ['safari', 'chrome', 'firefox', 'edge', 'other'],
  bundle: ['app.js', 'editor.js'],
  card_change: ['shown', 'answered', 'withdrawn', 'redrawn', 'removed'],
  card_kind: ['approval', 'question', 'deploy', 'root', 'enroll', 'other'],
  direction: ['older', 'newer'],
  display: ['home-screen', 'browser'],
  error_category: ['type-error', 'range-error', 'reference-error', 'syntax-error', 'rejection', 'pdf', 'unknown'],
  file_kind: ['md', 'tex', 'pdf', 'code'],
  focus_cause: ['rebuild', 'navigation'],
  focus_change: ['gained', 'lost'],
  history_phase: ['asked', 'read-sent', 'read-answered', 'committed', 'cancelled', 'edge', 'failed'],
  layout_moment: ['start', 'screen', 'focus', 'settled', 'reveal', 'revealed'],
  lifecycle_change: [
    'visible', 'hidden', 'pageshow-new', 'pageshow-restored',
    'pagehide', 'pagehide-persisted', 'controller-changed', 'reload',
  ],
  link_change: ['attempt', 'timeout', 'opened', 'closed', 'resumed', 'ack'],
  mic_cause: ['tap', 'navigation', 'hidden', 'target', 'send', 'track', 'context', 'worklet', 'consumer'],
  mic_context: ['running', 'suspended', 'interrupted', 'closed', 'other'],
  mic_error: ['not-allowed', 'not-readable', 'abort', 'invalid-state', 'security', 'overconstrained', 'other'],
  mic_outcome: ['ok', 'failed', 'timeout'],
  mic_stage: [
    'tap', 'context', 'resume', 'media', 'track', 'worklet-load', 'worklet-ready',
    'first-buffer', 'begin', 'preparing', 'cancelled',
  ],
  mic_target: ['composer', 'editor'],
  mic_track: ['absent', 'live', 'live-muted', 'ended', 'ended-muted'],
  pane: ['resident', 'subagent', 'found', 'file'],
  pdf_change: ['zoom', 'resize', 'drawn'],
  pdf_stage: ['ready', 'rendered', 'fatal'],
  render_reason: ['frame', 'history', 'navigation', 'preference', 'resize', 'other'],
  screen: [
    'conversation', 'found', 'settings', 'launch', 'workspaces', 'explorer', 'reader',
    'file-rendered', 'file-edit', 'pdf', 'app', 'other',
  ],
  touch_phase: ['start', 'end', 'cancel'],
  viewport_trigger: ['resize', 'scroll', 'focus', 'visibility', 'pageshow', 'media-settled'],
} as const;

export type ActionName = typeof DIAG_WORDS.action[number];
export type Activity = typeof DIAG_WORDS.activity[number];
export type BackOutcome = typeof DIAG_WORDS.back_outcome[number];
export type Browser = typeof DIAG_WORDS.browser[number];
export type Bundle = typeof DIAG_WORDS.bundle[number];
export type CardChange = typeof DIAG_WORDS.card_change[number];
export type CardKind = typeof DIAG_WORDS.card_kind[number];
export type Direction = typeof DIAG_WORDS.direction[number];
export type Display = typeof DIAG_WORDS.display[number];
export type ErrorCategory = typeof DIAG_WORDS.error_category[number];
export type FileKind = typeof DIAG_WORDS.file_kind[number];
export type FocusCause = typeof DIAG_WORDS.focus_cause[number];
export type FocusChange = typeof DIAG_WORDS.focus_change[number];
export type HistoryPhase = typeof DIAG_WORDS.history_phase[number];
export type LayoutMoment = typeof DIAG_WORDS.layout_moment[number];
export type LifecycleChange = typeof DIAG_WORDS.lifecycle_change[number];
export type LinkChange = typeof DIAG_WORDS.link_change[number];
export type MicCause = typeof DIAG_WORDS.mic_cause[number];
export type MicContext = typeof DIAG_WORDS.mic_context[number];
export type MicError = typeof DIAG_WORDS.mic_error[number];
export type MicOutcome = typeof DIAG_WORDS.mic_outcome[number];
export type MicStage = typeof DIAG_WORDS.mic_stage[number];
export type MicTarget = typeof DIAG_WORDS.mic_target[number];
export type MicTrack = typeof DIAG_WORDS.mic_track[number];
export type Pane = typeof DIAG_WORDS.pane[number];
export type PdfChange = typeof DIAG_WORDS.pdf_change[number];
export type PdfStage = typeof DIAG_WORDS.pdf_stage[number];
export type RenderReason = typeof DIAG_WORDS.render_reason[number];
export type Screen = typeof DIAG_WORDS.screen[number];
export type TouchPhase = typeof DIAG_WORDS.touch_phase[number];
export type ViewportTrigger = typeof DIAG_WORDS.viewport_trigger[number];

export interface DiagPiece {
  schema: typeof DIAG_SCHEMA;
  recording: string;
  segment: number;
  piece: number;
  last?: boolean;
  dropped: { events: number; pieces: number };
  events: DiagEvent[];
}

export interface StartEvent {
  kind: 'start';
  t: number;
  build: string;
  display: Display;
  browser: Browser;
  browser_major: number;
  screen_w: number;
  screen_h: number;
  viewport_w: number;
  viewport_h: number;
  dpr_pct: number;
  format_messages: boolean;
  thinking_animation: boolean;
}

export interface ScrollEvent {
  kind: 'scroll';
  t: number;
  pane: Pane;
  pane_no: number;
  at?: string;
  top: number;
  height: number;
  viewport: number;
}

export interface HistoryEvent {
  kind: 'history';
  t: number;
  pane_no: number;
  batch: number;
  at: string;
  direction: Direction;
  phase: HistoryPhase;
  since_ask_ms: number;
  floor: boolean;
  newest: boolean;
  rows_added?: number;
  rows_removed?: number;
  correction?: number;
  seq?: number;
  part?: number;
}

export interface CallbackGapEvent {
  kind: 'callback-gap';
  t: number;
  gap_ms: number;
  activity: Activity;
}

export interface TouchEvent {
  kind: 'touch';
  t: number;
  phase: TouchPhase;
  control: string;
  at?: string;
  gesture: number;
  /** Where the finger landed, on a start only; both or neither. */
  x?: number;
  y?: number;
}

/** In the frame after a touch start: the control's rectangle, and whether
 *  the element at the touch point is that control or inside it. */
export interface TouchSampleEvent {
  kind: 'touch-sample';
  t: number;
  gesture: number;
  control: string;
  rect: Rect;
  hit: boolean;
}

/** A rectangle in layout-client CSS pixels: x, y, width, height, rounded. */
export type Rect = [number, number, number, number];

/** The screen on show, as the app's route names it. */
export interface ShownScreen {
  screen: Screen;
  file_kind?: FileKind;
}

/** One self-contained sample of the screen's geometry: numbers, booleans
 *  and closed names only. */
export interface LayoutEvent {
  kind: 'layout';
  t: number;
  moment: LayoutMoment;
  layout_w: number;
  layout_h: number;
  vv_h: number;
  vv_top: number;
  vv_scale_pct: number;
  screen: Screen;
  file_kind?: FileKind;
  column?: Rect;
  header?: Rect;
  back?: Rect;
  /** Whether the element at Back's centre is Back or inside it. */
  back_hit?: boolean;
  /** The focused field's recorded name, its rectangle, and that rectangle
   *  cut to every scrolling ancestor's client rectangle. */
  field?: { name: string; rect?: Rect; clip: Rect };
  sheet?: Rect;
  column_scroll: number;
  scroll_y: number;
}

/** A two-finger text-zoom pinch: its start, then how it ended. */
export interface PinchEvent {
  kind: 'pinch';
  t: number;
  phase: TouchPhase;
  at?: string;
  moves: number;
  ratio_pct: number;
}

export interface FocusEvent {
  kind: 'focus';
  t: number;
  field: string;
  change: FocusChange;
  cause?: FocusCause;
  text?: string;
}

export interface ViewportEvent {
  kind: 'viewport';
  t: number;
  height: number;
  offset_top: number;
  scale_pct: number;
  trigger: ViewportTrigger;
  /** All three or none; absent means not measured. */
  page_top?: number;
  scroll_y?: number;
  layout_h?: number;
}

/** An instrumented handler that ran past its guards, named by handler. */
export interface ActionEvent {
  kind: 'action';
  t: number;
  name: ActionName;
  /** What a Back did; only on `back`, and absent from older builds. */
  outcome?: BackOutcome;
}

export interface LifecycleEvent {
  kind: 'lifecycle';
  t: number;
  change: LifecycleChange;
}

export interface LinkEvent {
  kind: 'link';
  t: number;
  change: LinkChange;
  code?: number;
  rtt_ms?: number;
}

export interface CardEvent {
  kind: 'card';
  t: number;
  card: CardKind;
  request_id: string;
  change: CardChange;
}

export interface RenderEvent {
  kind: 'render';
  t: number;
  reason: RenderReason;
  pane_no?: number;
  at?: string;
  rows: number;
  correction?: number;
}

/** What the PDF viewer did: its zoom set, its frame resized, or a page
 * drawn and how long the drawing took. Its pinches are `pinch` events. */
export interface PdfEvent {
  kind: 'pdf';
  t: number;
  change: PdfChange;
  zoom_pct: number;
  page?: number;
  ms?: number;
  /** After a drawing: the memory all the viewer's page drawings hold, MiB. */
  canvas_mib?: number;
  width?: number;
  height?: number;
}

export interface ErrorEvent {
  kind: 'error';
  t: number;
  category: ErrorCategory;
  bundle?: Bundle;
  line?: number;
  column?: number;
  pdf_stage?: PdfStage;
}

/** One step of a dictation attempt starting the microphone, numbered within
 *  the recording, with the time since its tap. Words, flags and times only:
 *  never an error message, a device, sound, or the words dictated. */
export interface MicEvent {
  kind: 'mic';
  t: number;
  attempt: number;
  stage: MicStage;
  since_tap_ms: number;
  /** On each step (`context` to `begin`); `context` is noted only failing. */
  outcome?: MicOutcome;
  /** Only on a failure. */
  error?: MicError;
  /** Only on `resume`: the context's state before it was resumed. */
  context_before?: MicContext;
  context?: MicContext;
  track?: MicTrack;
  /** The tap's own fields: the target and whether its field had focus. */
  target?: MicTarget;
  focused?: boolean;
  /** Both or neither, on a tap where the browser reports user activation. */
  activation_now?: boolean;
  activation_ever?: boolean;
  /** Only on `cancelled`. */
  cause?: MicCause;
}

export type DiagEvent =
  | StartEvent
  | ScrollEvent
  | HistoryEvent
  | CallbackGapEvent
  | TouchEvent
  | TouchSampleEvent
  | PinchEvent
  | FocusEvent
  | ViewportEvent
  | LayoutEvent
  | ActionEvent
  | LifecycleEvent
  | LinkEvent
  | CardEvent
  | RenderEvent
  | PdfEvent
  | ErrorEvent
  | MicEvent;

export const DIAG = {
  start(fields: Omit<StartEvent, 'kind'>): StartEvent {
    return { ...fields, kind: 'start' };
  },
  scroll(fields: Omit<ScrollEvent, 'kind'>): ScrollEvent {
    return { ...fields, kind: 'scroll' };
  },
  history(fields: Omit<HistoryEvent, 'kind'>): HistoryEvent {
    return { ...fields, kind: 'history' };
  },
  'callback-gap'(fields: Omit<CallbackGapEvent, 'kind'>): CallbackGapEvent {
    return { ...fields, kind: 'callback-gap' };
  },
  touch(fields: Omit<TouchEvent, 'kind'>): TouchEvent {
    return { ...fields, kind: 'touch' };
  },
  'touch-sample'(fields: Omit<TouchSampleEvent, 'kind'>): TouchSampleEvent {
    return { ...fields, kind: 'touch-sample' };
  },
  pinch(fields: Omit<PinchEvent, 'kind'>): PinchEvent {
    return { ...fields, kind: 'pinch' };
  },
  focus(fields: Omit<FocusEvent, 'kind'>): FocusEvent {
    return { ...fields, kind: 'focus' };
  },
  viewport(fields: Omit<ViewportEvent, 'kind'>): ViewportEvent {
    return { ...fields, kind: 'viewport' };
  },
  layout(fields: Omit<LayoutEvent, 'kind'>): LayoutEvent {
    return { ...fields, kind: 'layout' };
  },
  action(fields: Omit<ActionEvent, 'kind'>): ActionEvent {
    return { ...fields, kind: 'action' };
  },
  lifecycle(fields: Omit<LifecycleEvent, 'kind'>): LifecycleEvent {
    return { ...fields, kind: 'lifecycle' };
  },
  link(fields: Omit<LinkEvent, 'kind'>): LinkEvent {
    return { ...fields, kind: 'link' };
  },
  card(fields: Omit<CardEvent, 'kind'>): CardEvent {
    return { ...fields, kind: 'card' };
  },
  render(fields: Omit<RenderEvent, 'kind'>): RenderEvent {
    return { ...fields, kind: 'render' };
  },
  pdf(fields: Omit<PdfEvent, 'kind'>): PdfEvent {
    return { ...fields, kind: 'pdf' };
  },
  error(fields: Omit<ErrorEvent, 'kind'>): ErrorEvent {
    return { ...fields, kind: 'error' };
  },
  mic(fields: Omit<MicEvent, 'kind'>): MicEvent {
    return { ...fields, kind: 'mic' };
  },
};
