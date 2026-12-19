import {
  DIAG, DIAG_GAP_MS, DIAG_MAX_PX, DIAG_MAX_STRING_BYTES, DIAG_MAX_T_MS, DIAG_WORDS, type ActionName, type BackOutcome, type Browser, type Bundle, type CardChange, type CardKind,
  type DiagEvent, type ErrorCategory, type FileKind, type FocusCause, type LayoutEvent, type LayoutMoment,
  type MicCause, type MicContext, type MicError, type MicEvent, type MicOutcome, type MicStage, type MicTarget,
  type MicTrack, type Pane, type PdfStage, type Rect, type ShownScreen, type StartEvent, type ViewportTrigger,
} from './schema.js';
import { extension, isMarkdown } from '../model/editor-doc.js';
import { screenRoute } from '../model/navigation.js';
import type { NavigationState } from '../model/types.js';
import { parseBundle } from '../store.js';
import { PINCH_EVENT, type PinchDetail } from '../views/pinch.js';
import { heldOffset, RELOCK_FRAMES, REVEAL_EVENT, screenColumn } from '../views/viewport-lock.js';

export function browserVersion(ua: string): { browser: Browser; browser_major: number } {
  const versions: [Browser, RegExp][] = [
    ['edge', /\bEdg(?:A|iOS)?\/(\d+)/], ['chrome', /\b(?:Chrome|CriOS)\/(\d+)/],
    ['firefox', /\b(?:Firefox|FxiOS)\/(\d+)/], ['safari', /\bVersion\/(\d+).*\bSafari\//],
  ];
  for (const [browser, pattern] of versions) {
    const version = pattern.exec(ua)?.[1];
    if (version) return { browser, browser_major: Math.min(999, Number(version)) };
  }
  return { browser: 'other', browser_major: 0 };
}

type PaneInfo = { pane: Pane; at: string };
type ActivityWindow = Pick<Window, 'requestAnimationFrame' | 'cancelAnimationFrame'>;

export function attachActivity(
  doc: Document,
  view: ActivityWindow,
  emit: (event: DiagEvent) => void,
  start: Omit<StartEvent, 'kind' | 't'>,
  identify: (element: HTMLElement) => PaneInfo | undefined,
) {
  const panes = new WeakMap<HTMLElement, number>();
  let nextPane = 1;
  const paneNumber = (element: HTMLElement) => {
    const held = panes.get(element);
    if (held !== undefined) return held;
    const id = nextPane++;
    panes.set(element, id);
    return id;
  };
  let previousCallback: number | undefined;
  let frame: number | undefined;
  let activeScrolling = new Set<HTMLElement>();
  const pendingScrolls = new Set<HTMLElement>();
  let drawing = false;
  let closed = false;

  const reset = () => {
    if (frame !== undefined) view.cancelAnimationFrame(frame);
    frame = undefined;
    previousCallback = undefined;
    pendingScrolls.clear();
    activeScrolling.clear();
    drawing = false;
  };

  const schedule = () => {
    if (!closed && doc.visibilityState !== 'hidden' && frame === undefined) {
      frame = view.requestAnimationFrame(sample);
    }
  };

  const sample = (now: number) => {
    frame = undefined;
    if (doc.visibilityState === 'hidden' || (!drawing && pendingScrolls.size === 0)) {
      reset();
      return;
    }
    const gap = previousCallback === undefined ? 0 : Math.round(now - previousCallback);
    if (gap > DIAG_GAP_MS) {
      emit(DIAG['callback-gap']({ t: 0, gap_ms: gap, activity: pendingScrolls.size > 0 ? 'scrolling' : 'drawing' }));
    }
    previousCallback = now;
    drawing = false;
    const sampled = new Set<HTMLElement>();
    for (const element of pendingScrolls) {
      if (!element.isConnected) continue;
      const info = identify(element);
      if (!info) continue;
      const top = Math.round(element.scrollTop);
      const height = Math.round(element.scrollHeight);
      const viewport = Math.round(element.clientHeight);
      if (![top, height, viewport].every(Number.isFinite)) continue;
      const pane_no = paneNumber(element);
      emit(DIAG.scroll({
        t: 0, pane: info.pane, pane_no, top, height, viewport,
        ...(!activeScrolling.has(element) ? { at: info.at } : {}),
      }));
      sampled.add(element);
    }
    pendingScrolls.clear();
    activeScrolling = sampled;
    schedule();
  };

  const scroll = (event: Event) => {
    const target = event.target;
    if (!(target instanceof HTMLElement)
      || !target.matches('[data-tail], [data-reader-scroll], [data-spawned-pane]')) return;
    pendingScrolls.add(target);
    schedule();
  };
  const visibility = () => { if (doc.visibilityState === 'hidden') reset(); };
  doc.addEventListener('scroll', scroll, { capture: true, passive: true });
  doc.addEventListener('visibilitychange', visibility);
  emit(DIAG.start({ t: 0, ...start }));
  return {
    paneNumber,
    drawn() { drawing = true; schedule(); },
    close() {
      closed = true;
      reset();
      doc.removeEventListener('scroll', scroll, true);
      doc.removeEventListener('visibilitychange', visibility);
    },
  };
}

const hooks = new WeakMap<Document, {
  action(name: ActionName, outcome?: BackOutcome): void;
  pdf(stage: PdfStage): void;
  emit(event: DiagEvent): void;
  mic(target: MicTarget, surface: Element): MicObserver;
}>();

/** What the microphone code reports of one step, as it saw it. The
 *  diagnostics code turns each value into a closed word, so an error's
 *  message, a device or a track label never reaches the recording. */
export interface MicNote {
  stage: Exclude<MicStage, 'tap'>;
  outcome?: MicOutcome;
  /** The thrown value; only its name is read, and only on a failure. */
  error?: unknown;
  /** `AudioContext.state` as read. */
  context?: string;
  contextBefore?: string;
  /** The audio track, or null when the stream had none. */
  track?: { readyState: string; muted: boolean } | null;
  cause?: MicCause;
}
export type MicObserver = (note: MicNote) => void;

/** An attempt still preparing this long after its tap is noted once. The
 *  note changes no deadline and stops or retries nothing. */
export const MIC_PREPARING_MS = 5_000;
const MIC_MAX_EVENTS = 24;
const micErrors: Record<string, MicError> = {
  NotAllowedError: 'not-allowed', NotReadableError: 'not-readable', AbortError: 'abort',
  InvalidStateError: 'invalid-state', SecurityError: 'security', OverconstrainedError: 'overconstrained',
};

function micError(error: unknown): MicError {
  const name = typeof error === 'object' && error !== null ? (error as { name?: unknown }).name : undefined;
  return typeof name === 'string' && Object.hasOwn(micErrors, name) ? micErrors[name]! : 'other';
}

function micContext(state: string): MicContext {
  return DIAG_WORDS.mic_context.find((word) => word === state) ?? 'other';
}

function micTrack(track: { readyState: string; muted: boolean } | null): MicTrack {
  if (track === null) return 'absent';
  const live = track.readyState === 'live';
  return track.muted ? (live ? 'live-muted' : 'ended-muted') : (live ? 'live' : 'ended');
}

/** Notes a dictation tap while a diagnostics recording runs, and returns the
 *  observer for the attempt's later steps; undefined, with nothing noted and
 *  no timer, when no recording runs. Reads focus and activation only. */
export function startMicDiagnostics(doc: Document, target: MicTarget, surface: Element): MicObserver | undefined {
  try { return hooks.get(doc)?.mic(target, surface); } catch { return undefined; }
}

/** Records that the named handler ran past its guards, as an `action` event
 *  of its own, so it is in the recording even when no gesture is held or the
 *  touch was named after another control. A Back says what it did. */
export function noteDiagnosticAction(doc: Document, name: ActionName, outcome?: BackOutcome): void {
  try { hooks.get(doc)?.action(name, outcome); } catch { /* The action has already run. */ }
}

export function noteDiagnosticPdf(doc: Document, stage: PdfStage): void {
  try { hooks.get(doc)?.pdf(stage); } catch { /* A diagnostics note cannot fail PDF rendering. */ }
}

/** A `pinch` or `did` message from the PDF viewer's frame. The frame draws
 *  an untrusted document, so its message is checked field by field and
 *  dropped whole when any field is off. */
export function noteDiagnosticPdfViewer(frame: Element, data: unknown): void {
  try {
    const event = viewerEvent(data);
    if (event) hooks.get(frame.ownerDocument)?.emit(event);
  } catch { /* A diagnostics note cannot fail PDF rendering. */ }
}

const count = (v: unknown, max: number): v is number => Number.isInteger(v) && (v as number) >= 0 && (v as number) <= max;

/** A percentage as the recording holds it: whole, and between 10 and 1000. */
export const pct = (percent: number): number => Math.min(1_000, Math.max(10, Math.round(percent)));

/** The `at` of a pinch on the PDF viewer, apart from a text zoom's file path. */
export const PDF_PINCH_AT = 'pdf';

function viewerEvent(data: unknown): DiagEvent | null {
  const m = data as Record<string, unknown> | null;
  if (typeof m !== 'object' || m === null) return null;
  if (m.t === 'pinch') {
    const phase = DIAG_WORDS.touch_phase.find((p) => p === m.phase);
    if (!phase || !count(m.moves, DIAG_MAX_T_MS) || typeof m.ratio !== 'number' || !Number.isFinite(m.ratio)) return null;
    return DIAG.pinch({
      t: 0, phase, at: PDF_PINCH_AT, moves: phase === 'start' ? 0 : m.moves,
      ratio_pct: phase === 'start' ? 100 : pct(m.ratio * 100),
    });
  }
  if (m.t !== 'did' || typeof m.zoom !== 'number' || !Number.isFinite(m.zoom)) return null;
  const zoom_pct = Math.min(400, Math.max(100, Math.round(m.zoom * 100)));
  if (m.change === 'zoom') return DIAG.pdf({ t: 0, change: 'zoom', zoom_pct });
  if (m.change === 'resize' && count(m.width, DIAG_MAX_PX) && count(m.height, DIAG_MAX_PX)) {
    return DIAG.pdf({ t: 0, change: 'resize', zoom_pct, width: m.width, height: m.height });
  }
  if (m.change === 'drawn' && count(m.page, DIAG_MAX_T_MS) && count(m.ms, DIAG_MAX_T_MS) && count(m.canvasMib, DIAG_MAX_PX)) {
    return DIAG.pdf({ t: 0, change: 'drawn', zoom_pct, page: m.page, ms: m.ms, canvas_mib: m.canvasMib });
  }
  return null;
}

const fieldSelector = 'input,textarea,select';
const controlSelector = 'button,a,summary,[data-tap],input,textarea,select,[role="button"],[role="slider"]';
const typedFields = '[data-chat],[data-answer-text],[data-answer-note],[data-search]';
const contextAttributes = ['data-approval', 'data-deploy-request', 'data-root-card', 'data-reader',
  'data-editor-path', 'data-entry-path', 'data-found', 'data-session'] as const;
const contextSelector = contextAttributes.map((attr) => `[${attr}]`).join(',');
const enc = new TextEncoder();
const dec = new TextDecoder();

function dataName(element: Element): string | undefined {
  const names = element.getAttributeNames().filter((name) => /^data-[a-z0-9-]+$/.test(name));
  return names.find((name) => name !== 'data-tap' && name !== 'data-slider') ?? names[0];
}

/** The recorded name of a focused field: its `data-` name, or the editor
 *  host's for the editor's content, which carries none of its own. */
const EDITOR_FOCUS = 'data-editor-host';
const editorContent = (node: Element) => node.matches('.cm-content') && node.closest('[data-editor-host]') !== null;
const isFocusField = (node: Element) => node.matches(fieldSelector) || editorContent(node);
function fieldName(node: Element): string | undefined {
  return editorContent(node) ? EDITOR_FOCUS : dataName(node);
}

/** The editor's caret rectangle; none where the selection is not placed or
 *  the engine reports no rectangle for it. */
function caretBox(node: HTMLElement, view: Window): Box | undefined {
  const range = view.getSelection?.()?.rangeCount ? view.getSelection()!.getRangeAt(0) : undefined;
  const rects = range && node.contains(range.startContainer) && typeof range.getClientRects === 'function'
    ? range.getClientRects() : undefined;
  const r = rects && rects.length > 0 ? rects[0]! : undefined;
  return r;
}

function boundedText(value: string): string {
  const bytes = enc.encode(value);
  if (bytes.length <= DIAG_MAX_STRING_BYTES) return value;
  let end = DIAG_MAX_STRING_BYTES;
  while ((bytes[end]! & 0xc0) === 0x80) end--;
  return dec.decode(bytes.subarray(0, end));
}

function privateField(field: HTMLElement): boolean {
  return field.matches('input[type="password"], [data-pair-text], [data-pair-name]')
    || !!field.closest('[data-approval]')?.querySelector('[data-answer-secret]')
    || !!field.closest('[data-diagnostics-secret-card]');
}

function visibleText(field: HTMLInputElement | HTMLTextAreaElement): string | undefined {
  if (!field.matches(typedFields) || privateField(field)) return undefined;
  const text = field.value;
  if (!text || text.includes('#pair=')) return undefined;
  for (const candidate of [text, `#pair=${text.trim()}`]) {
    try {
      parseBundle(candidate);
      return undefined;
    } catch { /* The other representation may still identify a pairing bundle. */ }
  }
  return boundedText(text);
}

function atControl(node: Element): string | undefined {
  const context = node.closest(contextSelector);
  if (!context) return undefined;
  for (const attr of contextAttributes) {
    const value = context.getAttribute(attr);
    if (value) return boundedText(attr === 'data-session' ? `trace/${value}` : value);
  }
  return undefined;
}

function categoryOf(error: unknown): ErrorCategory {
  if (error instanceof TypeError) return 'type-error';
  if (error instanceof RangeError) return 'range-error';
  if (error instanceof ReferenceError) return 'reference-error';
  if (error instanceof SyntaxError) return 'syntax-error';
  return 'unknown';
}

function bundleOf(filename: string): Bundle | undefined {
  try {
    const path = new URL(filename, 'https://diagnostics.invalid').pathname;
    return DIAG_WORDS.bundle.find((bundle) => path === `/${bundle}`);
  } catch { return undefined; }
}

const viewportTriggers: Record<string, ViewportTrigger> = {
  resize: 'resize', scroll: 'scroll', focusin: 'focus', focusout: 'focus',
  visibilitychange: 'visibility', pageshow: 'pageshow', 'tunel-media-settled': 'media-settled',
};

interface Gesture {
  id: number;
  control: string;
  at?: string;
}

function fileKind(path: string): FileKind {
  if (isMarkdown(path)) return 'md';
  const ext = extension(path);
  return ext === 'tex' || ext === 'pdf' ? ext : 'code';
}

/** The recorded name of the screen `screenRoute` says the shell draws. A
 *  route this does not name is `other`, never another screen's name. */
export function shownScreen(n: NavigationState): ShownScreen {
  const route = screenRoute(n);
  switch (route.kind) {
    case 'app':
      return route.source && n.editor && !n.rendered
        ? { screen: 'file-edit', file_kind: fileKind(n.editor.path) } : { screen: 'app' };
    case 'editor':
      return { screen: n.rendered ? 'file-rendered' : 'file-edit', file_kind: fileKind(n.editor!.path) };
    case 'preview':
      return n.preview && fileKind(n.preview.path) === 'pdf' ? { screen: 'pdf', file_kind: 'pdf' } : { screen: 'other' };
    case 'files':
      return n.files?.file ? { screen: 'reader', file_kind: fileKind(n.files.file.path) } : { screen: 'explorer' };
    case 'found': return { screen: 'found' };
    case 'settings': return { screen: 'settings' };
    case 'browsing': return { screen: 'launch' };
    case 'conversation': return { screen: 'conversation' };
    case 'workspaces': return { screen: 'workspaces' };
    default: return { screen: 'other' };
  }
}

const backSelector = '[data-back],[data-file-back],[data-files-back],[data-settings-back],[data-close-browser],[data-preview-back]';
const signedPx = (n: number) => Math.max(-DIAG_MAX_PX, Math.min(DIAG_MAX_PX, Math.round(n)));
const sizePx = (n: number) => Math.max(0, Math.min(DIAG_MAX_PX, Math.round(n)));

type Box = { left: number; top: number; width: number; height: number };

function rectOf(r: Box): Rect | undefined {
  const values = [r.left, r.top, r.width, r.height];
  if (!values.every(Number.isFinite)) return undefined;
  return [signedPx(r.left), signedPx(r.top), sizePx(r.width), sizePx(r.height)];
}

function visible(node: Element): boolean {
  const r = node.getBoundingClientRect();
  return r.width > 0 && r.height > 0;
}

/** Whether the element at the point is `node` or inside it; undefined where
 *  the engine cannot say. */
function hitAt(doc: Document, node: Element, x: number, y: number): boolean | undefined {
  if (typeof doc.elementFromPoint !== 'function') return undefined;
  const at = doc.elementFromPoint(x, y);
  return at !== null && node.contains(at);
}

/** The field's rectangle cut to the client rectangle of every ancestor that
 *  scrolls in either direction. */
function clipOf(field: HTMLElement, view: Window): Box {
  const r = field.getBoundingClientRect();
  let left = r.left; let top = r.top; let right = r.right; let bottom = r.bottom;
  for (let el = field.parentElement; el !== null; el = el.parentElement) {
    const style = view.getComputedStyle(el);
    if (!/auto|scroll/.test(style.overflowY) && !/auto|scroll/.test(style.overflowX)) continue;
    const b = el.getBoundingClientRect();
    const innerLeft = b.left + el.clientLeft;
    const innerTop = b.top + el.clientTop;
    left = Math.max(left, innerLeft);
    top = Math.max(top, innerTop);
    right = Math.min(right, innerLeft + el.clientWidth);
    bottom = Math.min(bottom, innerTop + el.clientHeight);
  }
  return { left, top, width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
}

/** The viewport numbers the `layout` and `viewport` samples carry, rounded
 * and clamped to the wire's bounds, or null when one is not a number. */
function viewportNumbers(doc: Document, view: Window) {
  const visual = view.visualViewport;
  const raw = {
    layout_w: doc.documentElement.clientWidth, layout_h: doc.documentElement.clientHeight,
    height: visual?.height ?? view.innerHeight, offset_top: visual?.offsetTop ?? 0,
    scale_pct: (visual?.scale ?? 1) * 100, page_top: visual?.pageTop ?? 0, scroll_y: view.scrollY,
  };
  if (!Object.values(raw).every(Number.isFinite)) return null;
  return {
    layout_w: sizePx(raw.layout_w), layout_h: sizePx(raw.layout_h),
    height: sizePx(raw.height), offset_top: sizePx(raw.offset_top),
    scale_pct: pct(raw.scale_pct),
    page_top: signedPx(raw.page_top), scroll_y: signedPx(raw.scroll_y),
  };
}

/** Every `layout` sample, whatever the moment. */
function measureLayout(
  root: HTMLElement, view: Window, moment: LayoutMoment, shown: ShownScreen, focused: HTMLElement | undefined,
): LayoutEvent | null {
  const doc = root.ownerDocument;
  const numbers = viewportNumbers(doc, view);
  if (!numbers) return null;
  const column = screenColumn(root);
  const back = Array.from(root.querySelectorAll(backSelector)).find(visible);
  // Every screen's bar, with or without Back, is the column's `data-session-top` child.
  const header = column.querySelector(':scope > [data-session-top]');
  const sheet = Array.from(root.querySelectorAll('.sheetwrap')).find(visible);
  const columnRect = rectOf(column.getBoundingClientRect());
  const headerRect = header ? rectOf(header.getBoundingClientRect()) : undefined;
  const backRect = back ? rectOf(back.getBoundingClientRect()) : undefined;
  const backHit = back && backRect ? hitAt(doc, back, backRect[0] + backRect[2] / 2, backRect[1] + backRect[3] / 2) : undefined;
  const sheetRect = sheet ? rectOf(sheet.getBoundingClientRect()) : undefined;
  const name = focused?.isConnected ? fieldName(focused) : undefined;
  const editor = !!name && editorContent(focused!);
  const caret = editor ? caretBox(focused!, view) : undefined;
  const fieldRect = !name ? undefined : editor ? (caret && rectOf(caret)) : rectOf(focused!.getBoundingClientRect());
  const clip = name && (fieldRect || editor) ? rectOf(clipOf(focused!, view)) : undefined;
  // The scrolling body under the bar, where a screen has one; else the root.
  const scroll = Math.round((column.querySelector(':scope > .screen-body') ?? column).scrollTop);
  return DIAG.layout({
    t: 0, moment,
    layout_w: numbers.layout_w, layout_h: numbers.layout_h,
    vv_h: numbers.height, vv_top: numbers.offset_top, vv_scale_pct: numbers.scale_pct,
    screen: shown.screen, ...(shown.file_kind === undefined ? {} : { file_kind: shown.file_kind }),
    ...(columnRect ? { column: columnRect } : {}),
    ...(headerRect ? { header: headerRect } : {}),
    ...(backRect ? { back: backRect } : {}),
    ...(backHit === undefined ? {} : { back_hit: backHit }),
    ...(name && clip ? { field: { name, ...(fieldRect ? { rect: fieldRect } : {}), clip } } : {}),
    ...(sheetRect ? { sheet: sheetRect } : {}),
    column_scroll: Number.isFinite(scroll) ? signedPx(scroll) : 0,
    scroll_y: numbers.scroll_y,
  });
}

export function attachInteractions(
  root: HTMLElement,
  view: Window,
  record: (event: DiagEvent) => void,
  documentNudges: readonly string[],
  windowNudges: readonly string[],
  initialScreen: ShownScreen,
) {
  const doc = root.ownerDocument;
  const emit = (event: DiagEvent) => {
    try { record(event); } catch { /* Diagnostics cannot interrupt the source. */ }
  };
  let shown = initialScreen;
  const layout = (moment: LayoutMoment) => {
    try {
      const event = measureLayout(root, view, moment, shown, focused?.field);
      if (event) emit(event);
    } catch { /* Measuring cannot interrupt the app. */ }
  };
  const frames = new Set<number>();
  const nextFrame = (fn: () => void) => {
    const id = view.requestAnimationFrame(() => {
      frames.delete(id);
      try { fn(); } catch { /* Measuring cannot interrupt the app. */ }
    });
    frames.add(id);
  };
  let settleLeft = 0;
  let settling = false;
  const settleStep = () => {
    settleLeft -= 1;
    if (settleLeft > 0 || heldOffset(doc) !== null) { nextFrame(settleStep); return; }
    settling = false;
    layout('settled');
  };
  // A viewport change is sampled once the lock's frames after the latest
  // nudge have run and it holds back no offset, so the sample sees what the
  // lock last wrote.
  const settle = () => {
    settleLeft = RELOCK_FRAMES + 1;
    if (!settling) { settling = true; nextFrame(settleStep); }
  };
  const cleanups: (() => void)[] = [];
  const gestures = new Map<number, Gesture>();
  let nextGesture = 1;
  let focused: { field: HTMLElement; private: boolean } | undefined;
  let viewportFrame: number | undefined;
  let trigger: ViewportTrigger = 'resize';
  type VisibleCard = { node: Element; kind: CardKind; withdrawn: boolean };
  let cards = new Map<string, VisibleCard>();
  const cardEvent = (request_id: string, card: CardKind, change: CardChange) => {
    emit(DIAG.card({ t: 0, request_id, card, change }));
  };

  function listen(target: EventTarget | null, kind: string, handler: (e: Event) => void, capture = false) {
    if (!target) return;
    const guarded = (event: Event) => {
      try { handler(event); } catch { /* Observing an event cannot stop its handlers. */ }
    };
    target.addEventListener(kind, guarded, { capture, passive: true });
    cleanups.push(() => target.removeEventListener(kind, guarded, capture));
  }

  const control = (event: Event) => {
    const hit = event.target instanceof Element ? event.target.closest(controlSelector) : null;
    const node = hit?.hasAttribute('data-slider-knob') ? hit.closest('[data-slider]') : hit;
    return node && root.contains(node) ? node : null;
  };
  // A touch on no control is recorded under its nearest named ancestor, so
  // a recording shows that the touch reached the page.
  const named = (event: Event) => {
    for (let node = event.target instanceof Element ? event.target : null; node && root.contains(node); node = node.parentElement) {
      if (dataName(node)) return node;
    }
    return null;
  };

  listen(root, 'pointerdown', (event) => {
    // An unnamed control, such as a file row's hit button, is recorded under
    // its nearest named ancestor.
    let node = control(event);
    let name = node && dataName(node);
    if (!node || !name) { node = named(event); name = node && dataName(node); }
    if (!node || !name) return;
    const at = atControl(node);
    const gesture: Gesture = { control: name, id: nextGesture++, ...(at === undefined ? {} : { at }) };
    gestures.set((event as PointerEvent).pointerId, gesture);
    const { clientX, clientY } = event as PointerEvent;
    const pointed = Number.isFinite(clientX) && Number.isFinite(clientY);
    const where = pointed ? { x: sizePx(clientX), y: sizePx(clientY) } : {};
    emit(DIAG.touch({
      t: 0, phase: 'start', control: name, gesture: gesture.id, ...where, ...(at === undefined ? {} : { at }),
    }));
    if (pointed) {
      nextFrame(() => {
        // A control a draw removed in this frame measures as an empty box
        // that nothing hits, which would read as a missed touch.
        if (!node.isConnected) return;
        const rect = rectOf(node.getBoundingClientRect());
        const hit = hitAt(doc, node, clientX, clientY);
        if (rect && hit !== undefined) {
          emit(DIAG['touch-sample']({ t: 0, gesture: gesture.id, control: name, rect, hit }));
        }
      });
    }
  }, true);
  const release = (event: Event) => {
    const pointer = (event as PointerEvent).pointerId;
    const gesture = gestures.get(pointer);
    if (!gesture) return;
    gestures.delete(pointer);
    emit(DIAG.touch({
      t: 0, control: gesture.control, gesture: gesture.id,
      phase: event.type === 'pointercancel' ? 'cancel' : 'end',
      ...(gesture.at === undefined ? {} : { at: gesture.at }),
    }));
  };
  listen(doc, 'pointerup', release, true);
  listen(doc, 'pointercancel', release, true);

  listen(root, PINCH_EVENT, (event) => {
    const { phase, moves, ratio } = (event as CustomEvent<PinchDetail>).detail;
    const at = event.target instanceof Element ? atControl(event.target) : undefined;
    emit(DIAG.pinch({
      t: 0, phase, moves,
      ratio_pct: phase === 'start' ? 100 : pct(ratio * 100),
      ...(at === undefined ? {} : { at }),
    }));
  });

  const lose = (field: HTMLElement, wasPrivate: boolean, cause?: FocusCause) => {
    const name = fieldName(field);
    if (!name) return;
    const text = !wasPrivate && (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement)
      ? visibleText(field) : undefined;
    emit(DIAG.focus({
      t: 0, field: name, change: 'lost',
      ...(cause === undefined ? {} : { cause }), ...(text === undefined ? {} : { text }),
    }));
    layout('focus');
  };
  listen(root, 'focusin', (event) => {
    const field = event.target;
    if (!(field instanceof HTMLElement) || !isFocusField(field)) return;
    const name = fieldName(field);
    if (!name) return;
    focused = { field, private: privateField(field) };
    emit(DIAG.focus({ t: 0, field: name, change: 'gained' }));
    // The editor places its selection after the focus event, so its caret is
    // measured in the next frame.
    if (editorContent(field)) nextFrame(() => layout('focus')); else layout('focus');
  }, true);
  listen(root, 'focusout', (event) => {
    const field = event.target;
    if (!(field instanceof HTMLElement) || !isFocusField(field)) return;
    const held = focused?.field === field ? focused : undefined;
    if (held) focused = undefined;
    lose(field, held?.private ?? false, !field.isConnected ? 'rebuild' : undefined);
  }, true);
  // Each reveal the lock writes, and where it left the field a frame later.
  listen(doc, REVEAL_EVENT, () => {
    layout('reveal');
    nextFrame(() => layout('revealed'));
  });

  const viewport = (event: Event) => {
    const next = viewportTriggers[event.type];
    if (!next) return;
    trigger = next;
    settle();
    if (viewportFrame !== undefined) return;
    viewportFrame = view.requestAnimationFrame(() => {
      viewportFrame = undefined;
      const numbers = viewportNumbers(doc, view);
      if (numbers) {
        const { height, offset_top, scale_pct, page_top, scroll_y, layout_h } = numbers;
        emit(DIAG.viewport({ t: 0, height, offset_top, scale_pct, trigger, page_top, scroll_y, layout_h }));
      }
    });
  };
  for (const nudge of documentNudges) listen(doc, nudge, viewport);
  for (const nudge of new Set([...windowNudges, 'resize'])) listen(view, nudge, viewport);
  listen(view.visualViewport, 'scroll', viewport);
  listen(view.visualViewport, 'resize', viewport);

  listen(doc, 'visibilitychange', () => {
    emit(DIAG.lifecycle({ t: 0, change: doc.visibilityState === 'hidden' ? 'hidden' : 'visible' }));
  });
  listen(view, 'pageshow', (event) => {
    emit(DIAG.lifecycle({ t: 0, change: (event as PageTransitionEvent).persisted ? 'pageshow-restored' : 'pageshow-new' }));
  });
  listen(view, 'pagehide', (event) => {
    emit(DIAG.lifecycle({ t: 0, change: (event as PageTransitionEvent).persisted ? 'pagehide-persisted' : 'pagehide' }));
  });
  listen(view.navigator.serviceWorker ?? null, 'controllerchange', () => {
    emit(DIAG.lifecycle({ t: 0, change: 'controller-changed' }));
  });
  if (typeof view.performance.getEntriesByType === 'function'
    && view.performance.getEntriesByType('navigation').some((entry) => (entry as PerformanceNavigationTiming).type === 'reload')) {
    emit(DIAG.lifecycle({ t: 0, change: 'reload' }));
  }
  listen(view, 'error', (event) => {
    const error = event as ErrorEvent;
    const bundle = bundleOf(error.filename);
    emit(DIAG.error({
      t: 0, category: categoryOf(error.error),
      ...(bundle === undefined ? {} : { bundle }),
      ...(Number.isInteger(error.lineno) && error.lineno > 0 ? { line: error.lineno } : {}),
      ...(Number.isInteger(error.colno) && error.colno > 0 ? { column: error.colno } : {}),
    }));
  });
  listen(view, 'unhandledrejection', () => emit(DIAG.error({ t: 0, category: 'rejection' })));

  // Attempts are numbered within this recording. An observer from an earlier
  // recording, or one outliving this one, notes nothing.
  let micAttempts = 0;
  const micTimers = new Set<number>();
  let micOpen = true;
  const mic = (target: MicTarget, surface: Element): MicObserver => {
    const attempt = ++micAttempts;
    const tapped = view.performance.now();
    let count = 0;
    let firstBuffer = false;
    let timer: number | undefined;
    const since = () => Math.min(DIAG_MAX_T_MS, Math.max(0, Math.round(view.performance.now() - tapped)));
    const put = (event: Omit<MicEvent, 'kind' | 't' | 'attempt'>) => {
      if (!micOpen || count >= MIC_MAX_EVENTS) return;
      count += 1;
      emit(DIAG.mic({ t: 0, attempt, ...event }));
    };
    const settle = () => {
      if (timer === undefined) return;
      view.clearTimeout(timer);
      micTimers.delete(timer);
      timer = undefined;
    };
    const active = surface.ownerDocument.activeElement;
    const activation = (view.navigator as Navigator & {
      userActivation?: { isActive?: unknown; hasBeenActive?: unknown };
    }).userActivation;
    const flags = typeof activation?.isActive === 'boolean' && typeof activation.hasBeenActive === 'boolean'
      ? { activation_now: activation.isActive, activation_ever: activation.hasBeenActive } : {};
    put({ stage: 'tap', since_tap_ms: 0, target, focused: active !== null && surface.contains(active), ...flags });
    timer = view.setTimeout(() => {
      if (timer !== undefined) micTimers.delete(timer);
      timer = undefined;
      try { put({ stage: 'preparing', since_tap_ms: since() }); } catch { /* Observing cannot fail dictation. */ }
    }, MIC_PREPARING_MS);
    micTimers.add(timer);
    return (note) => {
      try {
        if (!micOpen) return;
        const { stage, outcome, error, context, contextBefore, track, cause } = note;
        if (stage === 'first-buffer') {
          if (firstBuffer) return;
          firstBuffer = true;
        }
        if (stage === 'first-buffer' || stage === 'begin' || stage === 'cancelled'
          || outcome === 'failed' || outcome === 'timeout') settle();
        put({
          stage, since_tap_ms: since(),
          ...(outcome === undefined ? {} : { outcome }),
          ...(outcome === 'failed' && error !== undefined ? { error: micError(error) } : {}),
          ...(stage === 'resume' && contextBefore !== undefined ? { context_before: micContext(contextBefore) } : {}),
          ...(context === undefined ? {} : { context: micContext(context) }),
          ...(track === undefined ? {} : { track: micTrack(track) }),
          ...(stage === 'cancelled' && cause !== undefined ? { cause } : {}),
        });
      } catch { /* Observing cannot fail dictation. */ }
    };
  };

  layout('start');
  hooks.set(doc, {
    mic,
    action(name, outcome) {
      emit(DIAG.action({ t: 0, name, ...(name === 'back' && outcome !== undefined ? { outcome } : {}) }));
    },
    pdf(stage) { emit(DIAG.error({ t: 0, category: 'pdf', pdf_stage: stage })); },
    emit,
  });
  return {
    answered(request: string) {
      const card = cards.get(request);
      if (card) cardEvent(request, card.kind, 'answered');
    },
    cards() {
      const next = new Map<string, VisibleCard>();
      for (const node of root.querySelectorAll('[data-approval], [data-deploy-request], [data-root-card]')) {
        const approval = node.getAttribute('data-approval');
        const deploy = node.getAttribute('data-deploy-request');
        const id = approval ?? deploy ?? node.getAttribute('data-root-card');
        if (!id) continue;
        const kind = approval !== null
          ? node.getAttribute('data-approval-kind') === 'question' ? 'question' : 'approval'
          : deploy !== null ? 'deploy' : 'root';
        const withdrawn = node.getAttribute('data-approval-settled') === 'withdrawn';
        const old = cards.get(id);
        if (!old) cardEvent(id, kind, 'shown');
        else if (old.node !== node) cardEvent(id, kind, 'redrawn');
        if (withdrawn && !old?.withdrawn) cardEvent(id, kind, 'withdrawn');
        next.set(id, { node, kind, withdrawn });
      }
      for (const [id, old] of cards) if (!next.has(id)) cardEvent(id, old.kind, 'removed');
      cards = next;
    },
    drawn(navigation: boolean, next: ShownScreen) {
      const changed = navigation || next.screen !== shown.screen || next.file_kind !== shown.file_kind;
      shown = next;
      try {
        if (focused && !focused.field.isConnected) {
          const held = focused;
          focused = undefined;
          lose(held.field, held.private, navigation ? 'navigation' : 'rebuild');
        }
      } catch { /* A detached field cannot interrupt a draw. */ }
      if (changed) layout('screen');
    },
    close() {
      for (const cleanup of cleanups) cleanup();
      if (viewportFrame !== undefined) view.cancelAnimationFrame(viewportFrame);
      for (const id of frames) view.cancelAnimationFrame(id);
      frames.clear();
      gestures.clear();
      cards.clear();
      micOpen = false;
      for (const timer of micTimers) view.clearTimeout(timer);
      micTimers.clear();
      hooks.delete(doc);
    },
  };
}
