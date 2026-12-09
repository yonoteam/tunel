import {
  DIAG, DIAG_GAP_MS, DIAG_MAX_STRING_BYTES, DIAG_WORDS, type Browser, type Bundle, type CardChange, type CardKind,
  type DiagEvent, type ErrorCategory, type FocusCause, type Pane, type PdfStage,
  type StartEvent, type ViewportTrigger,
} from './schema.js';
import { parseBundle } from '../store.js';
import { PINCH_EVENT, type PinchDetail } from '../views/pinch.js';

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
  action(): void;
  pdf(stage: PdfStage): void;
}>();

export function noteDiagnosticAction(doc: Document): void {
  try { hooks.get(doc)?.action(); } catch { /* The action has already run. */ }
}

export function noteDiagnosticPdf(doc: Document, stage: PdfStage): void {
  try { hooks.get(doc)?.pdf(stage); } catch { /* A diagnostics note cannot fail PDF rendering. */ }
}

const fieldSelector = 'input,textarea,select';
const controlSelector = 'button,a,summary,[data-tap],input,textarea,select,[role="button"],[role="slider"]';
const typedFields = '[data-chat],[data-answer-text],[data-answer-note],[data-search]';
const contextAttributes = ['data-approval', 'data-deploy-request', 'data-root-card', 'data-reader',
  'data-editor-path', 'data-found', 'data-session'] as const;
const contextSelector = contextAttributes.map((attr) => `[${attr}]`).join(',');
const enc = new TextEncoder();
const dec = new TextDecoder();

function dataName(element: Element): string | undefined {
  const names = element.getAttributeNames().filter((name) => /^data-[a-z0-9-]+$/.test(name));
  return names.find((name) => name !== 'data-tap' && name !== 'data-slider') ?? names[0];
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
  node: Element;
  at?: string;
  phase?: 'end' | 'cancel';
  acted: boolean;
  cleanup?: number;
}

export function attachInteractions(
  root: HTMLElement,
  view: Window,
  record: (event: DiagEvent) => void,
  documentNudges: readonly string[],
  windowNudges: readonly string[],
) {
  const doc = root.ownerDocument;
  const emit = (event: DiagEvent) => {
    try { record(event); } catch { /* Diagnostics cannot interrupt the source. */ }
  };
  const cleanups: (() => void)[] = [];
  const gestures = new Map<number, Gesture>();
  let nextGesture = 1;
  let current: Gesture | undefined;
  let focused: { field: HTMLElement; private: boolean } | undefined;
  let viewportFrame: number | undefined;
  let trigger: ViewportTrigger = 'resize';
  let closed = false;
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
  const finish = (pointer: number, gesture: Gesture) => {
    if (gestures.get(pointer) !== gesture || !gesture.phase) return;
    gestures.delete(pointer);
    if (current === gesture) current = undefined;
    emit(DIAG.touch({
      t: 0, control: gesture.control, gesture: gesture.id, phase: gesture.phase, acted: gesture.acted,
      ...(gesture.at === undefined ? {} : { at: gesture.at }),
    }));
  };

  listen(root, 'pointerdown', (event) => {
    const node = control(event);
    const name = node && dataName(node);
    if (!node || !name) return;
    const at = atControl(node);
    const gesture = { node, control: name, id: nextGesture++, acted: false, ...(at === undefined ? {} : { at }) };
    gestures.set((event as PointerEvent).pointerId, gesture);
    current = gesture;
    emit(DIAG.touch({ t: 0, phase: 'start', control: name, gesture: gesture.id, ...(at === undefined ? {} : { at }) }));
  }, true);
  const release = (event: Event) => {
    const pointer = (event as PointerEvent).pointerId;
    const gesture = gestures.get(pointer);
    if (!gesture) return;
    gesture.phase = event.type === 'pointercancel' ? 'cancel' : 'end';
    current = gesture;
    // Sliders act during release. Native clicks follow release and get one
    // animation turn to dispatch before reporting an unacted gesture.
    gesture.cleanup = view.requestAnimationFrame(() => { if (!closed) finish(pointer, gesture); });
  };
  listen(doc, 'pointerup', release, true);
  listen(doc, 'pointercancel', release, true);
  listen(root, 'click', (event) => {
    const node = control(event);
    const match = [...gestures.entries()].find(([, gesture]) => gesture.node === node && gesture.phase === 'end');
    current = match?.[1];
    if (match) queueMicrotask(() => { if (!closed) finish(...match); });
  }, true);

  listen(root, PINCH_EVENT, (event) => {
    const { phase, moves, ratio } = (event as CustomEvent<PinchDetail>).detail;
    const at = event.target instanceof Element ? atControl(event.target) : undefined;
    emit(DIAG.pinch({
      t: 0, phase, moves,
      ratio_pct: phase === 'start' ? 100 : Math.min(1_000, Math.max(10, Math.round(ratio * 100))),
      ...(at === undefined ? {} : { at }),
    }));
  });

  const lose = (field: HTMLElement, wasPrivate: boolean, cause?: FocusCause) => {
    const name = dataName(field);
    if (!name) return;
    const text = !wasPrivate && (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement)
      ? visibleText(field) : undefined;
    emit(DIAG.focus({
      t: 0, field: name, change: 'lost',
      ...(cause === undefined ? {} : { cause }), ...(text === undefined ? {} : { text }),
    }));
  };
  listen(root, 'focusin', (event) => {
    const field = event.target;
    if (!(field instanceof HTMLElement) || !field.matches(fieldSelector)) return;
    const name = dataName(field);
    if (!name) return;
    focused = { field, private: privateField(field) };
    emit(DIAG.focus({ t: 0, field: name, change: 'gained' }));
  }, true);
  listen(root, 'focusout', (event) => {
    const field = event.target;
    if (!(field instanceof HTMLElement) || !field.matches(fieldSelector)) return;
    const held = focused?.field === field ? focused : undefined;
    if (held) focused = undefined;
    lose(field, held?.private ?? false, !field.isConnected ? 'rebuild' : undefined);
  }, true);

  const viewport = (event: Event) => {
    const next = viewportTriggers[event.type];
    if (!next) return;
    trigger = next;
    if (viewportFrame !== undefined) return;
    viewportFrame = view.requestAnimationFrame(() => {
      viewportFrame = undefined;
      const visual = view.visualViewport;
      const height = Math.round(visual?.height ?? view.innerHeight);
      const offset_top = Math.round(visual?.offsetTop ?? 0);
      const scale_pct = Math.round((visual?.scale ?? 1) * 100);
      if ([height, offset_top, scale_pct].every(Number.isFinite)) {
        emit(DIAG.viewport({
          t: 0, height: Math.max(0, height), offset_top: Math.max(0, offset_top),
          scale_pct: Math.min(1_000, Math.max(10, scale_pct)), trigger,
        }));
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

  hooks.set(doc, {
    action() { if (current?.phase === 'end') current.acted = true; },
    pdf(stage) { emit(DIAG.error({ t: 0, category: 'pdf', pdf_stage: stage })); },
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
    drawn(navigation: boolean) {
      try {
        if (focused && !focused.field.isConnected) {
          const held = focused;
          focused = undefined;
          lose(held.field, held.private, navigation ? 'navigation' : 'rebuild');
        }
      } catch { /* A detached field cannot interrupt a draw. */ }
    },
    close() {
      closed = true;
      for (const cleanup of cleanups) cleanup();
      for (const { cleanup } of gestures.values()) if (cleanup !== undefined) view.cancelAnimationFrame(cleanup);
      if (viewportFrame !== undefined) view.cancelAnimationFrame(viewportFrame);
      gestures.clear();
      cards.clear();
      hooks.delete(doc);
    },
  };
}
