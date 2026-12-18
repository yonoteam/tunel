import { createHistorySpacer, historySpacerAdjustment } from './history-spacer.js';
import { observeScrollSettlement, scrollInRange } from './scroll-settle.js';
import { blockAtHeight, holdPlace } from '../hold-place.js';
import { textZoomHolds } from './text-zoom.js';
import type { HistoryDirection, HistoryGeometry, HistoryRow } from '../model/history.js';

export function scheduleHistoryRetry(ms: number, fn: () => void): () => void {
  const timer = setTimeout(fn, ms);
  return () => clearTimeout(timer);
}

/** A tail scrolled to within this many pixels of its end counts as pinned. */
export const EDGE_PX = 8;

export function atHistoryBottom(pane: HTMLElement): boolean {
  return pane.scrollHeight - pane.scrollTop - pane.clientHeight < EDGE_PX;
}

function scrollGeometry(tail: HTMLElement) {
  return { top: tail.scrollTop, viewport: tail.clientHeight, height: tail.scrollHeight };
}

interface Anchor { key: string; top: number; index: number }

function positionedRows(tail: HTMLElement) {
  return Array.from(tail.children).flatMap((node) => {
    const key = node.getAttribute('data-history-row');
    if (key === null) return [];
    const rect = node.getBoundingClientRect();
    return [{ key, top: rect.top, bottom: rect.bottom }];
  });
}

function intersectsViewport(tail: HTMLElement) {
  const top = tail.getBoundingClientRect().top + tail.clientTop;
  const bottom = top + tail.clientHeight;
  return (row: { top: number; bottom: number }) => row.bottom > top && row.top < bottom;
}

export function visibleHistoryKeys(tail: HTMLElement): Set<string> {
  if (tail.clientHeight === 0) return new Set();
  return new Set(positionedRows(tail).filter(intersectsViewport(tail)).map((row) => row.key));
}

export function historyGeometry(tail: HTMLElement): HistoryGeometry {
  const { viewport, height } = scrollGeometry(tail);
  const rows = viewport > 0 ? positionedRows(tail) : [];
  const visible = intersectsViewport(tail);
  let first = -1;
  let last = -1;
  rows.forEach((row, i) => {
    if (!visible(row)) return;
    if (first === -1) first = i;
    last = i;
  });
  return { viewport, height: Math.max(0, height - (panePositions.get(tail)?.reserve() ?? 0)), drawnRows: rows.length, first, last };
}

function capture(tail: HTMLElement): Anchor[] {
  if (tail.clientHeight === 0) return [];
  const rows = positionedRows(tail);
  const first = rows.findIndex(intersectsViewport(tail));
  if (first < 0) return [];
  const nearest = [{ ...rows[first]!, index: first }];
  for (let distance = 1; distance < rows.length; distance++) {
    if (rows[first + distance]) nearest.push({ ...rows[first + distance]!, index: first + distance });
    if (rows[first - distance]) nearest.push({ ...rows[first - distance]!, index: first - distance });
  }
  return nearest;
}

export interface HistoryPaint {
  added: number;
  removed: number;
  correction?: number;
  anchorIndex?: number;
}

/** Leave unchanged nodes connected so focused card inputs survive a slide. */
export function renderHistoryWindow<R extends HistoryRow>(
  tail: HTMLElement, rows: readonly R[], draw: (row: R) => HTMLElement,
  staged: { hasEarlier: boolean },
  previous: ReadonlyMap<string, R> = new Map(), protect: ReadonlySet<string> = new Set(),
  updateStatus?: () => void,
  observe?: (paint: HistoryPaint) => void,
): Map<string, R> {
  const spacer = panePosition(tail).spacer(staged.hasEarlier);
  const anchor = capture(tail);
  let measurement: Pick<HistoryPaint, 'correction' | 'anchorIndex'> = {};
  const existing = new Map<string, Element>();
  for (const node of Array.from(tail.children)) {
    const key = node.getAttribute('data-history-row');
    if (key !== null) existing.set(key, node);
  }
  const next = new Map(rows.map((row) => [row.key, row]));
  const bySource = new Map<string, R>();
  for (const row of rows) for (const source of row.sources) bySource.set(source, row);
  const targetKey = (key: string) => next.has(key) ? key
    : previous.get(key)?.sources.map((source) => bySource.get(source)).find(Boolean)?.key;
  const selected = anchor.find(({ key }) => targetKey(key) !== undefined);
  const boundaryKey = selected?.key ?? [...existing.keys()].find((key) => targetKey(key) !== undefined);
  const anchorKey = boundaryKey === undefined ? undefined : targetKey(boundaryKey);
  let patched = false;
  const apply = () => {
    updateStatus?.();
    for (const [key, node] of existing) {
      if (!next.has(key) || (previous.get(key) !== next.get(key) && !protect.has(key))) {
        node.remove();
        existing.delete(key);
      }
    }
    let after: Element | null = tail.querySelector(':scope > [data-history-status]')
      ?? tail.querySelector(':scope > [data-history-spacer]');
    const boundary = tail.querySelector(':scope > [data-history-end]');
    for (const row of rows) {
      const held = existing.get(row.key);
      const node = held ?? draw(row);
      existing.set(row.key, node);
      node.setAttribute('data-history-row', row.key);
      const followed = after ? after.nextElementSibling : tail.firstElementChild;
      if (followed !== node) tail.insertBefore(node, followed ?? boundary);
      after = node;
    }
    patched = true;
  };
  const children = [...tail.childNodes];
  const original = new Set(children);
  const chrome = [...tail.querySelectorAll(':scope > [data-history-status], :scope > [data-history-end]')]
    .map((node) => ({ node, children: [...node.childNodes] }));
  if (!spacer.apply(staged.hasEarlier, {
    apply,
    rollback() {
      for (const node of [...tail.childNodes]) {
        if (!original.has(node) && !(node instanceof Element && node.hasAttribute('data-history-measure'))) node.remove();
      }
      let after: ChildNode | null = null;
      for (const node of children) {
        const following: ChildNode | null = after ? after.nextSibling : tail.firstChild;
        if (following !== node) tail.insertBefore(node, following);
        after = node;
      }
      for (const { node, children } of chrome) node.replaceChildren(...children);
    },
    anchorTop() {
      const key = patched ? anchorKey : boundaryKey;
      return key === undefined ? undefined : existing.get(key)?.getBoundingClientRect().top;
    },
  })) return previous as Map<string, R>;
  if (observe && selected && anchorKey !== undefined) {
    measurement = {
      correction: Math.round(existing.get(anchorKey)!.getBoundingClientRect().top - selected.top) || 0,
      anchorIndex: selected.index,
    };
  }
  if (observe) {
    const added = rows.reduce((count, row) => count + Number(!previous.has(row.key)), 0);
    const removed = Array.from(previous.keys()).reduce((count, key) => count + Number(!next.has(key)), 0);
    try { observe({ added, removed, ...measurement }); }
    catch { /* An observer cannot undo a drawn window. */ }
  }
  return next;
}

export function preservesVisibleHistory(
  tail: HTMLElement, previous: Iterable<HistoryRow>, rows: readonly HistoryRow[],
): boolean {
  const keys = new Set(rows.map((row) => row.key));
  const sources = new Set(rows.flatMap((row) => row.sources));
  const visible = visibleHistoryKeys(tail);
  for (const row of previous) {
    if (visible.has(row.key) && !keys.has(row.key) && !row.sources.some((source) => sources.has(source))) return false;
  }
  return true;
}

const panePositions = new WeakMap<HTMLElement, ReturnType<typeof createPanePosition>>();

/** The pane's top edge inside its border, in client pixels. */
function paneTop(tail: HTMLElement): number {
  return tail.getBoundingClientRect().top + tail.clientTop;
}

const newestTop = (tail: HTMLElement) => Math.max(0, tail.scrollHeight - tail.clientHeight);

/** What the pane showed at its top edge when it last came to rest: the text
 *  block there and how far down it, whether it was at its newest, and its
 *  width then. */
interface PlaceNote { back: () => { dx: number; dy: number } | null; top: number; newest: boolean; width: number }

function createPanePosition(tail: HTMLElement) {
  // A held write. `restore` marks the one a change of width asked for: a
  // restore is pending exactly while that pin is held. `live`, on a reveal
  // for a field, says whether that field still asks for it.
  let pin: { target: () => number; explicit: boolean; restore: boolean; live?: () => boolean } | null = null;
  let note: PlaceNote | null = null;
  let hasEarlier = false;
  let maintaining = false;
  // How many times the reader has scrolled the pane toward older records.
  let older = 0;
  let spacer: ReturnType<typeof createHistorySpacer> | undefined;
  const settledHandlers = new Set<() => void>();
  // Every change of the held pin goes through here. A restore that stops
  // being held, however it stops, takes the note it restored with it, so the
  // next note is taken at the width the pane has now.
  const hold = (next: typeof pin) => {
    if (pin?.restore && next !== pin) note = null;
    pin = next;
  };
  // The held pin, once a reveal whose field was answered, removed or left
  // is let go: it no longer outranks a follow request or a restore.
  const held = () => {
    if (pin?.live && !pin.live()) hold(null);
    return pin;
  };
  // The held pin was written, or needs no write: a restore's new width gets
  // its note at once, even if no settle follows.
  const done = () => {
    const restored = pin?.restore === true;
    hold(null);
    if (restored && tail.isConnected) notePlace();
  };
  const request = (next: NonNullable<typeof pin>) => {
    hold(next);
    const top = next.target();
    if (tail.scrollTop === top || gate.write(top)) done();
  };
  function notePlace(): void {
    if (pin?.restore) return;
    const width = tail.clientWidth;
    // A pane not drawn, or one a pinch is resizing, has no width to keep.
    if (width === 0 || tail.clientHeight === 0 || textZoomHolds(tail)) return;
    // A settle after the text re-wrapped and before the width change is
    // seen would note the place the re-wrap moved to.
    if (note && note.width !== width) return;
    const top = paneTop(tail);
    const block = blockAtHeight(tail, top);
    note = {
      back: block ? holdPlace(block, 0, top) : () => null,
      top,
      newest: atHistoryBottom(tail),
      width,
    };
  }
  const gate = observeScrollSettlement(tail, (settled) => {
    if (!settled) return;
    const current = held();
    if (current && (!tail.isConnected || gate.write(current.target()))) done();
    for (const handler of settledHandlers) handler();
  });
  return {
    ...gate,
    spacer(earlier: boolean) {
      hasEarlier = earlier;
      return spacer ??= createHistorySpacer(tail, gate);
    },
    maintaining: () => maintaining,
    maintain(draw: () => void) {
      maintaining = true;
      try { draw(); } finally { maintaining = false; }
    },
    needsMaintenance: () => spacer !== undefined && gate.settled()
      && historySpacerAdjustment(spacer.height(), 0, hasEarlier, true)?.correction !== 0,
    reserve: () => spacer?.height() ?? 0,
    onSettled(handler: () => void) {
      settledHandlers.add(handler);
      return () => settledHandlers.delete(handler);
    },
    pin(target: () => number, explicit: boolean, live?: () => boolean) {
      // A follow request gives way to a jump the reader asked for and to a
      // restore: both are already taking the pane where it should be.
      const current = held();
      if ((current?.explicit || current?.restore) && !explicit) return;
      request({ target, explicit, restore: false, live });
    },
    cancelFollowPin() {
      if (pin && !pin.explicit && !pin.restore) hold(null);
    },
    /** The reader scrolled toward older records. */
    movedOlder() { older += 1; },
    readerOlder: () => older,
    /** Take the note: the place at the pane's top edge, whether it is at its newest, its width.
     * Does nothing while a restore is held, or when a note exists whose width is not the pane's. */
    notePlace,
    /** The pane's width changed: pin the newest if the note says so, else the noted place. The pin
     * holds the note as it was at this call and is marked as a restore. */
    restorePlace() {
      if (!note) return;
      // A jump the reader asked for wins over the place they were reading.
      if (held()?.explicit) { note = null; return; }
      // The pane was already on its way somewhere: it still goes there, now
      // protected as a restore.
      if (pin) { note = null; hold({ ...pin, restore: true }); return; }
      const taken = note;
      request({
        target: taken.newest ? () => newestTop(tail)
          // The noted place, at the pane's top edge as it is now. With the
          // noted text gone there is no place: the position stays, which
          // ends the restore with no write, and the pane notes afresh.
          : () => {
            const back = taken.back();
            return back === null ? tail.scrollTop : tail.scrollTop + back.dy - (paneTop(tail) - taken.top);
          },
        explicit: false,
        restore: true,
      });
    },
    /** The reader began a new gesture on the pane: a held restore is dropped. */
    cancelRestore() {
      if (pin?.restore) hold(null);
    },
    close() {
      hold(null);
      note = null;
      settledHandlers.clear();
      gate.close();
      spacer?.close();
      panePositions.delete(tail);
    },
  };
}

function panePosition(tail: HTMLElement) {
  let position = panePositions.get(tail);
  if (!position) {
    position = createPanePosition(tail);
    panePositions.set(tail, position);
  }
  return position;
}

export function historyReserveNeedsPaint(tail: HTMLElement): boolean {
  return panePositions.get(tail)?.maintaining() ?? false;
}

export function pinHistoryNewest(tail: HTMLElement, explicit = false): void {
  panePosition(tail).pin(() => newestTop(tail), explicit);
}

/** Move a pane that has a position owner to `target` as a jump the reader
 * asked for: the owner holds it until the pane settles, writes it then, and
 * does not take the write for the reader scrolling. A bare `scrollTop` write
 * is lost on a phone while a finger or a fling moves the pane. A move with
 * `live` is held only while `live()` is true: once it is false the move is
 * dropped unwritten, and a follow request takes its place. Returns null,
 * doing nothing, for an element no history window observes; otherwise a
 * reading of whether the reader has since scrolled the pane toward older
 * records themselves. */
export function moveHistoryPane(
  pane: HTMLElement, target: () => number, live?: () => boolean,
): (() => boolean) | null {
  const position = panePositions.get(pane);
  if (!position) return null;
  position.pin(target, true, live);
  const at = position.readerOlder();
  return () => position.readerOlder() !== at;
}

export function historyReserveHeight(tail: HTMLElement): number {
  return panePositions.get(tail)?.reserve() ?? 0;
}

export function pinHistoryStart(tail: HTMLElement): void {
  panePosition(tail).pin(() => Math.min(historyReserveHeight(tail),
    Math.max(0, tail.scrollHeight - tail.clientHeight)), true);
}

export function observeHistoryWindow(
  tail: HTMLElement, changed: (geometry: HistoryGeometry, intent: HistoryDirection | null, reader: boolean) => void,
) {
  const position = panePosition(tail);
  let top = tail.scrollTop;
  let bouncing = false;
  let intent: HistoryDirection | null = null;
  let pending: { signal: AbortSignal; apply: () => boolean } | null = null;
  let deferredPaint: (() => void) | null = null;
  let paintingAtRest = false;
  let maintenance: (() => void) | null = null;
  let blankAsked = false;
  let allowInitialFill = true;
  const inBlank = (geometry: HistoryGeometry) => geometry.first < 0 && geometry.drawnRows > 0
    && position.reserve() > tail.scrollTop;
  const clear = () => {
    pending?.signal.removeEventListener('abort', clear);
    pending = null;
  };
  const apply = () => {
    const request = pending;
    if (request?.apply() && pending === request) clear();
  };
  const report = (reader: boolean) => {
    if (reader) allowInitialFill = false;
    const geometry = { ...historyGeometry(tail), allowInitialFill };
    if (!inBlank(geometry)) blankAsked = false;
    else if (!blankAsked && intent === 'older' && reader) {
      blankAsked = true;
      geometry.first = geometry.last = 0;
    }
    changed(geometry, intent, reader);
    // Adapters process reader intent in a microtask before a held draw can run.
    if (pending && !paintingAtRest) queueMicrotask(apply);
  };
  const scroll = () => {
    const geometry = scrollGeometry(tail);
    if (!scrollInRange(tail)) {
      if (!bouncing) {
        bouncing = true;
        intent = geometry.top < 0 ? 'older' : 'newer';
        report(true);
      }
      return;
    }
    const reader = !bouncing && !position.echoed() && geometry.top !== top;
    bouncing = false;
    if (reader) {
      intent = geometry.top < top ? 'older' : 'newer';
      if (intent === 'older') {
        position.cancelFollowPin();
        position.movedOlder();
      }
    }
    top = geometry.top;
    report(reader);
  };
  tail.addEventListener('scroll', scroll);
  // A new gesture is the reader moving on: a place held for a turn of the
  // phone is no longer the one to go back to. A scroll is not one, since
  // after a change of width it may be the re-wrap's own.
  const markGesture = () => { blankAsked = false; position.cancelRestore(); };
  tail.addEventListener('touchstart', markGesture, { passive: true });
  tail.addEventListener('wheel', markGesture, { passive: true });
  const stopSettled = position.onSettled(() => {
    const paint = deferredPaint;
    deferredPaint = null;
    // Both paints can report the old window. Let adapters process both
    // before a held batch commits and clears the outstanding demand.
    paintingAtRest = true;
    try {
      if (!tail.isConnected) return;
      if (paint) paint();
      if (maintenance && position.needsMaintenance()) position.maintain(maintenance);
      if (inBlank(historyGeometry(tail))) {
        const first = tail.querySelector(':scope > [data-history-row]');
        if (first) position.write(tail.scrollTop + first.getBoundingClientRect().top
          - tail.getBoundingClientRect().top - tail.clientTop);
      }
      position.notePlace();
    } finally {
      paintingAtRest = false;
      if (pending) queueMicrotask(apply);
    }
  });
  // A turn of the phone re-wraps the text: the place being read is put back
  // at the top, or the newest kept at the end. A width a text-zoom pinch
  // sets is the pinch's, and its own hold moves the text, so it is not taken
  // for a turn. A pane not drawn has no width.
  let width = tail.clientWidth;
  const resize = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => {
    const now = tail.clientWidth;
    if (!textZoomHolds(tail) && now !== 0 && now !== width) {
      width = now;
      position.restorePlace();
    }
    report(false);
  });
  resize?.observe(tail);
  position.notePlace();
  return {
    deferPaint(draw: () => void) { deferredPaint = draw; },
    onSettled: position.onSettled,
    maintain(draw: () => void) { maintenance = draw; },
    applyWhenReady(signal: AbortSignal, draw: () => boolean) {
      if (signal.aborted) return;
      clear();
      pending = { signal, apply: draw };
      signal.addEventListener('abort', clear, { once: true });
      apply();
    },
    clearIntent() { intent = null; allowInitialFill = false; },
    painted() {
      const geometry = scrollGeometry(tail);
      if (scrollInRange(tail)) top = geometry.top;
      report(false);
      position.notePlace();
    },
    close() {
      clear();
      deferredPaint = null;
      stopSettled();
      position.close();
      tail.removeEventListener('scroll', scroll);
      tail.removeEventListener('touchstart', markGesture);
      tail.removeEventListener('wheel', markGesture);
      resize?.disconnect();
    },
  };
}

export function paintHistoryStatus(tail: HTMLElement, line: string | null): void {
  let slot = tail.querySelector<HTMLElement>(':scope > [data-history-status]');
  if (line === null) { slot?.remove(); return; }
  if (!slot) {
    slot = document.createElement('div');
    slot.className = 'hint';
    slot.setAttribute('data-history-status', '');
    slot.setAttribute('role', 'status');
    const spacer = tail.querySelector(':scope > [data-history-spacer]');
    if (spacer) spacer.after(slot);
    else tail.prepend(slot);
  }
  if (slot.textContent !== line) slot.textContent = line;
}
