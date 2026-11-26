import { WINDOW_TARGET_BYTES, MAX_LOADED_WINDOWS } from './reader-limits.js';

const enc = new TextEncoder();
const dec = new TextDecoder();

/** Absent `text` marks an evicted window. Preserve its measured `height` as a
 *  spacer to avoid changing document height while enforcing the DOM cap.
 *  The optional `first_line` comes from the server.
 *
 *  Store a refill refusal on its window, separately from edge refusals.
 *  Marking an edge instead would neither stop repeated refill requests nor
 *  describe the actual failure. */
export interface LoadedWindow {
  readonly offset: number;
  readonly length: number;
  readonly text?: string;
  readonly first_line?: number;
  readonly height?: number;
  readonly refused?: string;
}

/** Windows remain ordered and contiguous. The `spanLo` and `spanHi` helpers
 *  rely on this invariant when reading only the first and last entries.
 *  The `prefix` holds earlier pieces until `admit` can join them to the span.
 *  Dead edges stop repeated refused requests while preserving loaded text.
 *  Retain each edge's refusal reason so the view can explain it.
 *
 *  Keep all fields, including window fields, readonly. Mutable nested fields
 *  would let transitions mutate their input through the navigation state.
 *  Updates must return fresh objects so TypeScript enforces this boundary. */
export interface Span {
  readonly modelId: string;
  readonly path: string;
  readonly total: number;
  readonly windows: readonly LoadedWindow[];
  readonly prefix: readonly LoadedWindow[];
  readonly deadTop: boolean;
  readonly deadBottom: boolean;
  readonly refusedTop?: string;
  readonly refusedBottom?: string;
}

/** The height record supplies layout measurements to the state transition to avoid mutating
 *  the readonly window supplied to the view. */
export interface WindowHeight {
  readonly offset: number;
  readonly height: number;
}

export function emptySpan(modelId: string, path: string, total: number): Span {
  return { modelId, path, total, windows: [], prefix: [], deadTop: false, deadBottom: false };
}

/** Wire offsets count UTF-8 bytes. String slicing counts UTF-16 code units,
 *  which would produce different boundaries for non-ASCII text. ASCII-only
 *  fixtures cannot detect that slicing error because both counts agree. */
function headBytes(text: string, bytes: number): string {
  return dec.decode(enc.encode(text).slice(0, bytes));
}

/** The span bounds include spacers so eviction does not change the span's byte bounds.
 *  Accept windows alone for reuse by the reader's view, which derives session
 *  identity from the explorer rather than duplicating `modelId`. */
export const spanLo = (s: Pick<Span, 'windows'>): number => (s.windows.length ? s.windows[0]!.offset : 0);
export const spanHi = (s: Pick<Span, 'windows'>): number => {
  if (!s.windows.length) return 0;
  const last = s.windows[s.windows.length - 1]!;
  return last.offset + last.length;
};

/** The prefix bound accepts the prefix alone so the reader view need not duplicate `modelId`. */
const prefixHi = (s: Pick<Span, 'prefix'>): number | null => {
  if (!s.prefix.length) return null;
  const last = s.prefix[s.prefix.length - 1]!;
  return last.offset + last.length;
};

export function admit(s: Span, win: LoadedWindow): Span {
  if (!s.windows.length) return { ...s, windows: [win] };

  // Preserve position and geometry when refilling a spacer.
  const at = s.windows.findIndex((x) => x.offset === win.offset && x.text === undefined);
  if (at >= 0) {
    const windows = [...s.windows];
    // A successful refill invalidates the earlier refusal.
    windows[at] = { ...windows[at]!, text: win.text, first_line: win.first_line, refused: undefined };
    return { ...s, windows };
  }

  const lo = spanLo(s), hi = spanHi(s);
  if (win.offset === hi) return { ...s, windows: [...s.windows, win] };

  // Earlier pieces must abut the pending prefix before joining the span.
  const wantsFrom = prefixHi(s);
  const startsRight = wantsFrom === null ? win.offset < lo : win.offset === wantsFrom;
  if (win.offset < lo && startsRight) {
    const end = win.offset + win.length;
    if (end >= lo) {
      const keep = lo - win.offset;
      const trimmed = { ...win, length: keep, text: headBytes(win.text!, keep) };
      return { ...s, prefix: [], windows: [...s.prefix, trimmed, ...s.windows] };
    }
    return { ...s, prefix: [...s.prefix, win] };
  }
  return s;
}

export function nextRequest(s: Omit<Span, 'modelId'>, near: 'top' | 'bottom' | null): number | null {
  if (near === null) return null;
  if (near === 'bottom') {
    if (s.deadBottom) return null;
    const hi = spanHi(s);
    return hi < s.total ? hi : null;
  }
  if (s.deadTop) return null;
  const from = prefixHi(s);
  if (from !== null) return from;
  const lo = spanLo(s);
  // Clamp to zero because the wire offset is a u64.
  return lo > 0 ? Math.max(0, lo - WINDOW_TARGET_BYTES) : null;
}

/** Refill evicted windows inside the span, separately from `nextRequest`'s
 *  edge extension. The view supplies visible offsets from layout. Skip refused
 *  spacers to avoid retrying the same failed refill on every gesture. */
export function nextRefill(s: Omit<Span, 'modelId'>, visibleOffsets: readonly number[]): number | null {
  for (const off of visibleOffsets) {
    const w = s.windows.find((x) => x.offset === off);
    if (w && w.text === undefined && w.refused === undefined) return off;
  }
  return null;
}

/** Stop repeated requests at a refused edge: exact file length is not known
 *  before reading. Preserve the refusal reason for display. Allow callers
 *  without a reason to mark the edge dead without inventing one. */
export function markRefused(s: Span, edge: 'top' | 'bottom', word?: string): Span {
  return edge === 'top'
    ? { ...s, deadTop: true, refusedTop: word }
    : { ...s, deadBottom: true, refusedBottom: word };
}

/** The refill marker records refill failures on spacers for `nextRefill`, not on edges consulted
 *  by `nextRequest`. Marking an edge would leave the refill retrying and could
 *  prevent further upward loading at an edge the server never refused.
 *
 *  Require the answer's reason: without one the spacer still appears pending.
 *  Ignore offsets that no longer identify a spacer after the span changes,
 *  rather than marking a readable window as refused. */
export function markRefill(s: Span, offset: number, word: string): Span {
  const at = s.windows.findIndex((x) => x.offset === offset && x.text === undefined);
  if (at < 0) return s;
  const windows = [...s.windows];
  windows[at] = { ...windows[at]!, refused: word };
  return { ...s, windows };
}

/** Evict text while retaining byte positions and measured heights as spacers.
 *  This bounds DOM size without changing document height during scrolling. */
export function evict(s: Span, keepNear: 'top' | 'bottom'): Span {
  const withText = s.windows.reduce((n, x) => n + (x.text !== undefined ? 1 : 0), 0);
  const over = withText - MAX_LOADED_WINDOWS;
  if (over <= 0) return s;

  // Evict from the edge opposite `keepNear` first to retain nearby text.
  const order = s.windows.map((_, i) => i);
  if (keepNear === 'top') order.reverse();

  const drop = new Set<number>();
  for (const i of order) {
    if (drop.size >= over) break;
    if (s.windows[i]!.text !== undefined) drop.add(i);
  }

  const windows = s.windows.map((x, i) => (drop.has(i) ? { ...x, text: undefined, first_line: undefined } : x));
  return { ...s, windows };
}
