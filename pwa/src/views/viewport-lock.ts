import { moveHistoryPane, pinHistoryNewest } from './history-window.js';
import { EDGE_PX } from './session-tail.js';
import { MEDIA_SETTLED_EVENT } from '../audio-capture.js';

/** A viewport loss above this threshold counts as bottom coverage. The
 * threshold exceeds browser-chrome changes (a URL bar is well under half of
 * it) but is below phone keyboard heights (the smallest iPhone keyboard is
 * around 216pt).
 *
 * Exclude pinch zoom by multiplying visual height by scale in the
 * comparison. Zoom divides CSS-pixel height without covering the home
 * indicator. */
export const KEYBOARD_MIN_PX = 150;

/** The viewport lock is reapplied for this many animation frames after a
 * nudge. See `attachViewportLock`. */
export const RELOCK_FRAMES = 4;

/** A revealed text box is kept up to this far inside the visible rows, as
 * much as fits on both sides. A focused field draws its focus ring
 * outside its box (2px wide at a 2px offset, beyond a 1.5px border on a
 * `.field`), so a box placed flush against the keyboard had the lower part
 * of its ring cut off. Eight pixels shows the whole ring with room left. */
export const REVEAL_MARGIN_PX = 8;

/** A nonzero `offsetTop` is written only once it has stood unchanged this
 * long, longer than the longest offset a phone was recorded reporting for a
 * moment (93 ms). See `attachViewportLock`. */
export const OFFSET_HOLD_MS = 150;

/** Dispatched as a plain `Event` on the document right after the lock writes
 * a reveal into an ordinary scrolling body, so a recording shows each one. */
export const REVEAL_EVENT = 'tunel-reveal';

export const DOCUMENT_NUDGES = ['focusin', 'focusout', 'visibilitychange'] as const;
export const WINDOW_NUDGES = ['pageshow', 'scroll', MEDIA_SETTLED_EVENT] as const;

export interface ViewportReading { height: number; offsetTop: number; covered: boolean }

/** What the visual viewport says now, or null when the engine has none.
 *
 * `covered` uses a threshold because browser chrome also moves the visual
 * viewport. Multiply height by scale to exclude pinch zoom. Compare with
 * `documentElement.clientHeight`: iOS `window.innerHeight` follows visual
 * height under zoom and some keyboards, making the difference zero while the
 * keyboard is visible.
 *
 * A visual height of 0 or less is no usable reading, and the layout height
 * stands in for it. After a keyboard was used in landscape a phone was
 * recorded reporting 0 and keeping it after the keyboard went and across the
 * turn back to portrait, until the next keyboard. Holding the last positive
 * height instead left the column at its landscape height in portrait. A 0
 * carries no keyboard boundary, so the layout is the only height to use. */
export function readViewport(view: Window): ViewportReading | null {
  const vv = view.visualViewport;
  if (!vv) return null;
  const layout = view.document.documentElement.clientHeight;
  const height = vv.height > 0 ? vv.height : layout;
  const offsetTop = vv.offsetTop;
  const scale = vv.scale || 1;
  const covered = layout - height * scale > KEYBOARD_MIN_PX;
  return { height, offsetTop, covered };
}

const atNewest = (pane: HTMLElement): boolean => pane.scrollHeight - pane.scrollTop - pane.clientHeight < EDGE_PX;

/** Kinds of `input` that take typed text and raise a keyboard. */
const TYPED = new Set(['text', 'search', 'url', 'email', 'tel', 'password', 'number']);

/** A field the operator types into: a `textarea`, or an `input` of a typed
 * kind (the DOM's normalised `type`). A content-editable region is not one:
 * the only one in the app is the editor's, which brings its own caret into
 * view inside its own scroller when the lock asks (`setEditorReveal`). */
function isTextBox(el: Element | null): el is HTMLElement {
  if (el instanceof HTMLTextAreaElement) return true;
  return el instanceof HTMLInputElement && TYPED.has(el.type);
}

/** The nearest ancestor of `box`, up to and including `column`, that scrolls:
 * its computed `overflow-y` lets it, and it has more content than it shows.
 * A slot styled to scroll whose content fits is passed over. */
function scrollerOf(box: HTMLElement, column: HTMLElement): HTMLElement | null {
  for (let el = box.parentElement; el !== null; el = el.parentElement) {
    const overflow = getComputedStyle(el).overflowY;
    if ((overflow === 'auto' || overflow === 'scroll') && el.scrollHeight > el.clientHeight) return el;
    if (el === column) return null;
  }
  return null;
}

/** How far `scroller` must scroll for `box` to lie inside the part of it in
 * the visible rows: the whole box, with as much clearance on either side as
 * fits up to `REVEAL_MARGIN_PX`, or its top when the box is taller than
 * that part. A box inside a `.field` is measured by the field, which draws
 * the focus ring: a pane left 61px by a keyboard held a 51px field with
 * room for its ring but not for the full margin, and dropping the margin
 * cut the ring. Zero when it already lies there, or when no part is
 * visible. */
function revealBy(box: HTMLElement, scroller: HTMLElement, reading: ViewportReading | null): number {
  if (reading === null) return 0;
  const field = box.parentElement?.closest('.field');
  const r = (field && scroller.contains(field) ? field : box).getBoundingClientRect();
  const inner = scroller.getBoundingClientRect().top + scroller.clientTop;
  let top = Math.max(inner, reading.offsetTop);
  let bottom = Math.min(inner + scroller.clientHeight, reading.offsetTop + reading.height);
  if (bottom <= top) return 0;
  const margin = Math.min(REVEAL_MARGIN_PX, Math.max(0, (bottom - top - r.height) / 2));
  top += margin;
  bottom -= margin;
  if (r.height > bottom - top) return r.top >= top && r.top < bottom ? 0 : r.top - top;
  if (r.top < top) return r.top - top;
  if (r.bottom > bottom) return r.bottom - bottom;
  return 0;
}

interface Lock { setColumn(column: HTMLElement): void; held(): number | null; close(): void }

/** One lock per document, so a test page or a second app in another document
 * cannot replace this one. Weak keys do not retain a discarded document. */
const locks = new WeakMap<Document, Lock>();

/** Size and position the locked column from visual viewport height and
 * offset. Let the trace pane's `flex:1` consume the space left by headers,
 * slots, composer and sliders. Script-calculated fractions or measured
 * remainders failed on a phone despite passing the gates.
 *
 * On iOS the keyboard shrinks the visual viewport without changing `vh` or
 * the layout viewport. Focus scrolling moves an in-flow column off the top.
 * Fixing the column prevents document scrolling from carrying it away, while
 * `translateY` follows visual-viewport panning relative to the layout
 * viewport. Listen to visual `scroll` as well as `resize`: a pan or pinch
 * can change offset without changing height. Retain window `resize` for
 * layout-only changes, read again over the relock frames: the layout height
 * can update after the event, and with no visual height to read the column
 * follows the layout alone.
 *
 * A nonzero offset is a candidate, written once it has stood unchanged for
 * `OFFSET_HOLD_MS` by the animation frames' own timestamps, so the bound
 * holds at any frame rate, counted only from a frame read with the
 * document's scroll at 0. After a turn back to portrait a phone was recorded
 * reporting an offset of 59 for 24 to 93 ms, once while iOS had scrolled the
 * document by as much (the lock's own `scrollTo` returns it). Writing it
 * moved the column down by an offset already cancelled, and back a frame or
 * two later: the screen jumped. The wait restarts only when the candidate's
 * value or the document's scroll changes, never because another event
 * arrived, so a steady real pan is followed. While a candidate is held back
 * the lock reads on every frame, so one that arrived by any event gets its
 * second read. Zero is written at once. The height is written at once too,
 * and the reveal measures against the offset written, not the one read.
 *
 * Keep a bottom-pinned reader at the newest records when the keyboard
 * reduces the pane height. Write styles only when height or offset changes,
 * without rounding. Redundant writes relayout during gestures. With the
 * previous sizer, a redundant write delayed the start of keyboard scrolling
 * by about 300ms.
 *
 * Attach once per page. The listeners live as long as the page, so a screen
 * that replaces the column needs no cleanup: `lockScreen` names the element to
 * size, and a column that leaves the document is forgotten on the next read.
 * A lock already on this document is closed first, so there is never more
 * than one. `close` takes the writes off the element it held. */
export function attachViewportLock(view: Window): { close(): void } {
  const doc = view.document;
  const vv = view.visualViewport;
  if (!vv) return { close() {} };

  let column: HTMLElement | null = null;
  let wrote = '';
  let pending = 0;
  let framesLeft = 0;
  // The offset written, and an offset read but not yet written: its value,
  // the document's scroll it was read with, and the first frame's timestamp
  // that read it with that scroll at 0.
  let shown = 0;
  let candidate: { y: number; scroll: number; since: number | null } | null = null;

  // Reread the viewport after focus, visibility, page, window-scroll and
  // media-settled events. A microphone permission sheet left the phone's
  // column at keyboard height and offset until another read. Missing
  // viewport events are inferred from that symptom. WebKit at iPhone metrics
  // reproduced the failure by restoring viewport values without dispatching
  // an event.
  //
  // Read immediately and for `RELOCK_FRAMES` afterward because viewport
  // values can update one or two frames after the event. Unchanged values
  // cause no writes.
  function kick(): void {
    if (view.scrollY !== 0) view.scrollTo(0, 0);
    apply();
    framesLeft = RELOCK_FRAMES;
    schedule();
  }
  function schedule(): void {
    if (pending === 0) pending = view.requestAnimationFrame(again);
  }
  function again(now: number): void {
    pending = 0;
    apply(now);
    if (framesLeft > 0) framesLeft -= 1;
    if (framesLeft > 0) schedule();
  }
  // The offset to write for `read`: zero and the offset already written at
  // once, any other once it qualifies on a frame (`now`), else the one
  // written stays.
  function offsetFor(read: number, now: number | undefined): number {
    if (read === 0 || read === shown) { candidate = null; return read; }
    const scroll = view.scrollY;
    if (candidate === null || candidate.y !== read || candidate.scroll !== scroll) {
      candidate = { y: read, scroll, since: null };
    }
    if (now !== undefined && scroll === 0) {
      if (candidate.since === null) candidate.since = now;
      else if (now - candidate.since >= OFFSET_HOLD_MS) { candidate = null; return read; }
    }
    return shown;
  }
  const onViewport = (): void => apply();
  function apply(now?: number): void {
    // Other screens detach the column without telling the lock. Forget it
    // on the next read so the lock does not retain the detached subtree.
    if (column !== null && !column.isConnected) { column = null; watched = null; }
    const reading = readViewport(view);
    if (!reading || column === null) { candidate = null; return; }
    const h = reading.height;
    const y = offsetFor(reading.offsetTop, now);
    // A candidate held back is read again on the next frame.
    if (candidate !== null) schedule();
    shown = y;
    const key = `${h}:${y}`;
    if (h <= 0) return;
    const sized = key !== wrote;
    let tail: HTMLElement | null = null;
    let atBottom = false;
    if (sized) {
      wrote = key;
      tail = column.querySelector<HTMLElement>('.trace-tail');
      // Measure bottom pinning before relayout.
      atBottom = tail !== null && atNewest(tail);
      column.style.height = `${h}px`;
      column.style.transform = y === 0 ? '' : `translateY(${y}px)`;
      // Remove home-indicator clearance when the keyboard covers the bottom.
      // The constant safe-area inset otherwise reserves 34px below the Stop
      // slider, plus the slot's 12px, producing a grey band above the keys on
      // a phone.
      column.toggleAttribute('data-bottom-covered', reading.covered);
      if (tail && atBottom) pinHistoryNewest(tail);
    }
    reveal(column, sized, tail, atBottom);
  }

  // The text box last brought into view, and a pane that was at its newest
  // when a box inside it was revealed: once no box in it is revealed on a
  // later change of size (the keyboard went down), it is taken back to its
  // newest, since a pane lifted above its end stops following new output.
  // A reader who scrolled it back toward older records meanwhile is reading
  // there, and the pane is left where they put it.
  let revealed: Element | null = null;
  // The box revealed by a write and measured again until the reader touches
  // or wheels the screen or focus leaves it, and the box that was focused at
  // the reader's last touch or wheel, until focus moves to another.
  let watched: HTMLElement | null = null;
  let yielded: Element | null = null;
  let lifted: { pane: HTMLElement; readerMoved: () => boolean } | null = null;

  // iOS reveals a focused field by panning the visual viewport, and the lock
  // follows the pan with the whole column, so a field low in a scrolling
  // screen stays under the keyboard. Bring it inside the part of its
  // scroller that lies within the visible rows, by the smallest move, on a
  // change of size or offset or when focus reaches another field. Only the
  // scroller is written: the document and anything above the column stay
  // still.
  //
  // A phone may supersede an ordinary scroller's reveal write, or move the
  // body after it. So a box revealed by a write is measured again on the
  // relock frames, on nudges and on scrolls, until the reader touches or
  // wheels the screen or focus leaves it. After a touch the same box is never
  // pulled back by a nudge or a scroll, so a hand scroll is not fought; a
  // change of size or offset still reveals it once. A box in a history pane
  // is left to the pane's position owner and not measured again.
  function reveal(held: HTMLElement, sized: boolean, tail: HTMLElement | null, tailAtNewest: boolean): void {
    const active = doc.activeElement;
    const box = isTextBox(active) && held.contains(active) ? active : null;
    if (box !== yielded) yielded = null;
    if (sized && lifted !== null && !(box !== null && lifted.pane.contains(box))) {
      if (lifted.pane.isConnected && !lifted.readerMoved()) pinHistoryNewest(lifted.pane, true);
      lifted = null;
    }
    if (box === null) {
      revealed = null;
      watched = null;
      // The editor lies inside its own scroller, so the lock says when and
      // the editor decides how, from its selection, a blank line included.
      if (sized && editorReveal !== null && active instanceof HTMLElement && active.isContentEditable
        && held.contains(active)) editorReveal(REVEAL_MARGIN_PX);
      return;
    }
    if (!sized && box === revealed && box !== watched) return;
    if (box !== revealed) watched = null;
    revealed = box;
    const scroller = scrollerOf(box, held);
    if (scroller === null) { watched = null; return; }
    const wasNewest = scroller === tail ? tailAtNewest : atNewest(scroller);
    const by = (): number => revealBy(box, scroller, written());
    const move = by();
    if (move === 0) return;
    // A history pane is moved by its position owner, which waits for a
    // moving pane to settle and measures again when it writes. The move is
    // held only while the box is in the page and focused, so a reveal for a
    // field already answered cannot stop the pane following its newest.
    const readerMoved = moveHistoryPane(scroller, () => scroller.scrollTop + by(),
      () => box.isConnected && doc.activeElement === box);
    if (readerMoved !== null) {
      watched = null;
      if (wasNewest) lifted = { pane: scroller, readerMoved };
      return;
    }
    scroller.scrollTop += move;
    // A write the phone drops with no scroll event after it is measured
    // again on the frames. A recheck of a box already watched does not
    // restart them, so a body clamped at its end cannot keep them running.
    if (sized || watched !== box) { framesLeft = RELOCK_FRAMES; schedule(); }
    if (box !== yielded) watched = box;
    doc.dispatchEvent(new Event(REVEAL_EVENT));
  }

  // A touch or a wheel ends the watch, and the box focused then is not
  // pulled back until focus moves to another. A scroll anywhere in the page
  // measures a watched box again; the lock's own write raises one, which
  // measures zero and writes nothing.
  const onTouch = (): void => { yielded = doc.activeElement; watched = null; };
  const onScroll = (): void => { if (watched !== null) apply(); };

  // The viewport as the column was placed: the offset written, not the one
  // read.
  function written(): ViewportReading | null {
    const reading = readViewport(view);
    return reading && { ...reading, offsetTop: shown };
  }

  // An element the lock no longer holds and that is still in the document
  // (`#app` is never removed) must not keep a keyboard's height or an
  // offset's translation: a translated `#app` would become the containing
  // block of the fixed column drawn into it next.
  function release(): void {
    if (column === null || !column.isConnected) return;
    column.style.height = '';
    column.style.transform = '';
    column.removeAttribute('data-bottom-covered');
  }

  const close = (): void => {
    vv.removeEventListener('resize', onViewport);
    vv.removeEventListener('scroll', onViewport);
    view.removeEventListener('resize', kick);
    for (const type of DOCUMENT_NUDGES) doc.removeEventListener(type, kick);
    for (const type of WINDOW_NUDGES) view.removeEventListener(type, kick);
    doc.removeEventListener('pointerdown', onTouch, true);
    doc.removeEventListener('wheel', onTouch, true);
    doc.removeEventListener('scroll', onScroll, true);
    if (pending !== 0) view.cancelAnimationFrame(pending);
    pending = 0;
    candidate = null;
    release();
    column = null;
    if (locks.get(doc) === lock) locks.delete(doc);
  };
  const lock: Lock = {
    setColumn(next) {
      // A redraw hands over the element already held: nothing to write.
      if (next === column) return;
      release();
      column = next;
      wrote = '';
      apply();
    },
    held: () => candidate?.y ?? null,
    close,
  };
  // A second attach replaces the first, so the page never runs two.
  locks.get(doc)?.close();
  locks.set(doc, lock);

  vv.addEventListener('resize', onViewport, { passive: true });
  vv.addEventListener('scroll', onViewport, { passive: true });
  view.addEventListener('resize', kick, { passive: true });
  for (const type of DOCUMENT_NUDGES) doc.addEventListener(type, kick, { passive: true });
  for (const type of WINDOW_NUDGES) view.addEventListener(type, kick, { passive: true });
  doc.addEventListener('pointerdown', onTouch, { capture: true, passive: true });
  doc.addEventListener('wheel', onTouch, { capture: true, passive: true });
  doc.addEventListener('scroll', onScroll, { capture: true, passive: true });
  return { close };
}

/** The focused editor's reveal: brings its selection's head into view,
 * `margin` clear of its scroller's edges. CodeMirror is a separate bundle,
 * so the lock holds the editor's call and imports nothing from it. */
let editorReveal: ((margin: number) => void) | null = null;

/** The editor screen hands over its editor's reveal, or null when the editor
 * goes. The lock calls it with `REVEAL_MARGIN_PX` when the column's size or
 * offset changes while that editor is focused; a hand scroll changes neither,
 * so a reader scrolled away is left there. */
export function setEditorReveal(fn: ((margin: number) => void) | null): void {
  editorReveal = fn;
}

/** Make `column` the one the page's lock sizes, replacing any other, and size
 * it at once. The same element again does nothing. Call it after the column
 * is attached: a detached column is forgotten on the first read. No lock
 * attached: nothing happens. */
function lockColumn(column: HTMLElement): void {
  locks.get(column.ownerDocument)?.setColumn(column);
}

/** The offset the page's lock holds back while it waits to see it stand,
 * or null when it holds none (or no lock is attached). */
export function heldOffset(doc: Document = document): number | null {
  return locks.get(doc)?.held() ?? null;
}

/** The one place that says which element is a screen's root: a
 * `.session-column` or `.files-column` child of `root` that is not hidden,
 * else `root` itself. An app's frame keeps its explorer column hidden while
 * a source pane is on show, so the hidden one is passed over. */
export function screenColumn(root: HTMLElement): HTMLElement {
  const column = Array.from(root.children).find((child): child is HTMLElement => child instanceof HTMLElement
    && !child.hidden && (child.classList.contains('session-column') || child.classList.contains('files-column')));
  return column ?? root;
}

/** Hands the screen's column to the page's lock, so every screen is sized
 * and placed by the same writes as the conversation. Call it after a screen
 * is drawn. */
export function lockScreen(root: HTMLElement): void {
  lockColumn(screenColumn(root));
}
