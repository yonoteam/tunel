import { WINDOW_TARGET_BYTES, MAX_LOADED_WINDOWS } from './reader-limits.js';

const enc = new TextEncoder();
const dec = new TextDecoder();

/** One piece of a file the reader has asked for. `text` absent means an
 *  **evicted** window, kept as a spacer so the document's height does not
 *  change under the reader's thumb when its text is dropped to stay under
 *  `MAX_LOADED_WINDOWS`. `height` is the measured height it had while it
 *  still carried text, so the spacer can hold that much room; `first_line`
 *  is carried through from the server for windows that have one.
 *
 *  `refused` is the server's machine word for a refill of this window that was
 *  turned down — the mid-span counterpart of `deadTop`/`deadBottom`. It belongs
 *  on the window because that is what was refused: a hole in the middle of the
 *  span is not either edge, and marking an edge for it neither stops the
 *  reader asking for the hole nor says anything true about the edge. */
export interface LoadedWindow {
  readonly offset: number;
  readonly length: number;
  readonly text?: string;
  readonly first_line?: number;
  readonly height?: number;
  readonly refused?: string;
}

/** The contiguous run of a file the reader currently holds, plus the state
 *  needed to grow it in either direction.
 *
 *  `windows` is the span itself, in order and touching end to end —
 *  `spanLo`/`spanHi` read its first and last entries rather than scanning,
 *  which is only sound because nothing here ever leaves a gap inside it.
 *  `prefix` is scratch: pieces asked for above the span that have not yet
 *  reached it (see `admit`). `deadTop`/`deadBottom` record that the server
 *  has already refused a request at that edge, so the reader does not keep
 *  asking a file that ends exactly where it said it does. `refusedTop`/
 *  `refusedBottom` carry the machine word the server gave for that refusal —
 *  the text already held is still worth reading, so the edge is marked dead
 *  rather than the span being thrown away, but the reason must travel with
 *  it or the screen that draws the dead edge has nothing to say about it.
 *
 *  **Every field is readonly, and so is every field of `LoadedWindow`.** This
 *  is the shape the app's state holds for the file it is reading, and that
 *  tree's one structural guarantee is that a transition mutating its argument
 *  fails to compile. A mutable field here reopens it everywhere the span is
 *  reached — `state.navigation.files.file.windows[0].text = '…'` compiles the
 *  moment `text` is writable. Every function below already produces a fresh
 *  object rather than editing one, so this costs them nothing. */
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

/** One drawn window's measured height, on its way from the screen that
 *  measured it to the span that holds it.
 *
 *  Carried rather than written back onto the window: every field above is
 *  readonly, and a screen editing the state it was handed is exactly what that
 *  rule exists to stop. The measurement belongs to whatever laid the text out,
 *  and only the state tree may act on it. */
export interface WindowHeight {
  readonly offset: number;
  readonly height: number;
}

export function emptySpan(modelId: string, path: string, total: number): Span {
  return { modelId, path, total, windows: [], prefix: [], deadTop: false, deadBottom: false };
}

/** Trims a window's text to `bytes` bytes.
 *
 *  In bytes deliberately: an offset on this wire counts bytes and
 *  `String.prototype.slice` counts UTF-16 code units. They agree only for
 *  ASCII, which is exactly what a fixture is. */
function headBytes(text: string, bytes: number): string {
  return dec.decode(enc.encode(text).slice(0, bytes));
}

/** Both count spacers. A spacer holds a position in the file even though it
 *  holds no text, so a span whose head has been evicted still starts where it
 *  started — and has nothing above it to ask for.
 *
 *  Asked of the windows alone rather than of a whole `Span`, because the
 *  reader asks them too and what it draws carries no `modelId`: the session is
 *  the explorer's, and a second copy of that id on the span would be a second
 *  thing that can be wrong. */
export const spanLo = (s: Pick<Span, 'windows'>): number => (s.windows.length ? s.windows[0]!.offset : 0);
export const spanHi = (s: Pick<Span, 'windows'>): number => {
  if (!s.windows.length) return 0;
  const last = s.windows[s.windows.length - 1]!;
  return last.offset + last.length;
};

/** Asked of the prefix alone, for the reason `spanLo` gives: the reader calls
 *  the two functions below on what it is drawing, and what it draws carries no
 *  `modelId`. */
const prefixHi = (s: Pick<Span, 'prefix'>): number | null => {
  if (!s.prefix.length) return null;
  const last = s.prefix[s.prefix.length - 1]!;
  return last.offset + last.length;
};

export function admit(s: Span, win: LoadedWindow): Span {
  if (!s.windows.length) return { ...s, windows: [win] };

  // A spacer being refilled: same offset, text restored, nothing moves.
  const at = s.windows.findIndex((x) => x.offset === win.offset && x.text === undefined);
  if (at >= 0) {
    const windows = [...s.windows];
    // `refused` goes with the text arriving: a window carrying both would say
    // the server would not serve what it just served.
    windows[at] = { ...windows[at]!, text: win.text, first_line: win.first_line, refused: undefined };
    return { ...s, windows };
  }

  const lo = spanLo(s), hi = spanHi(s);
  if (win.offset === hi) return { ...s, windows: [...s.windows, win] };

  // Below the span it is a prefix piece, and it must start exactly where the
  // prefix left off (or at a fresh prepend when there is no prefix yet).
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
  // The wire's `offset` is a u64, so this clamps rather than going negative.
  return lo > 0 ? Math.max(0, lo - WINDOW_TARGET_BYTES) : null;
}

/** The first window on screen that has been evicted, or `null`.
 *
 *  Separate from `nextRequest` because it answers a different question: not
 *  "what is beyond the span" but "what inside the span is no longer drawn".
 *  `visibleOffsets` comes from the view, which is the only thing that knows
 *  what the reader can see.
 *
 *  A spacer the server has already refused is skipped, for the reason the edges
 *  are: this is asked on every gesture, and a hole that cannot be filled would
 *  otherwise be asked for on every one of them, forever. */
export function nextRefill(s: Omit<Span, 'modelId'>, visibleOffsets: readonly number[]): number | null {
  for (const off of visibleOffsets) {
    const w = s.windows.find((x) => x.offset === off);
    if (w && w.text === undefined && w.refused === undefined) return off;
  }
  return null;
}

/** Records that the server has already turned down a request at this edge —
 *  a file's exact length is not known ahead of a read, and without this the
 *  reader would ask for the same doomed offset on every scroll event past the
 *  end. `word` is the server's machine word for the refusal; carried here so
 *  the screen drawing this edge has something to say about it, and optional
 *  only so a caller that has no word of its own (there is none in this tree)
 *  still marks the edge dead rather than being forced to invent one. */
export function markRefused(s: Span, edge: 'top' | 'bottom', word?: string): Span {
  return edge === 'top'
    ? { ...s, deadTop: true, refusedTop: word }
    : { ...s, deadBottom: true, refusedBottom: word };
}

/** The same record for a refusal that answered a **refill** — a request naming
 *  a spacer inside the span rather than an offset beyond an edge.
 *
 *  Separate from `markRefused` because the two answer different questions and
 *  are read by different callers: `nextRequest` consults the edges, and
 *  `nextRefill` consults the windows. A mid-span refusal filed against an edge
 *  leaves `nextRefill` handing the same doomed offset back on every gesture
 *  that passes it, and kills an edge the server never turned down — which for
 *  the top edge means a span that can never load upward again.
 *
 *  `word` is required here, unlike on an edge: the only caller is an answer
 *  that carried one, and a spacer marked with nothing is indistinguishable
 *  from one still waiting.
 *
 *  A refusal naming an offset that is not a spacer in this span is nothing to
 *  record — the span moved under the request, and inventing a mark for it
 *  would blank a window the reader can still read. */
export function markRefill(s: Span, offset: number, word: string): Span {
  const at = s.windows.findIndex((x) => x.offset === offset && x.text === undefined);
  if (at < 0) return s;
  const windows = [...s.windows];
  windows[at] = { ...windows[at]!, refused: word };
  return { ...s, windows };
}

/** Blanks the text of the windows furthest from `keepNear`, down to at most
 *  `MAX_LOADED_WINDOWS` still carrying it. Every entry stays in place with
 *  its `offset`, `length` and measured `height` — eviction removes text, not
 *  position, which is the whole reason a reader scrolling away and back does
 *  not see the document's height change under their thumb. */
export function evict(s: Span, keepNear: 'top' | 'bottom'): Span {
  const withText = s.windows.reduce((n, x) => n + (x.text !== undefined ? 1 : 0), 0);
  const over = withText - MAX_LOADED_WINDOWS;
  if (over <= 0) return s;

  // Indices in the order eviction should consume them: furthest from
  // `keepNear` first. The span is ordered top to bottom, so keeping the
  // bottom means starting eviction at index 0, and keeping the top means
  // starting at the last index.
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
