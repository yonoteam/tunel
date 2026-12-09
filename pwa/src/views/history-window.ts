import { createHistorySpacer, historySpacerAdjustment } from './history-spacer.js';
import { observeScrollSettlement, scrollInRange } from './scroll-settle.js';
import type { HistoryDirection, HistoryGeometry, HistoryRow } from '../model/history.js';

export function scheduleHistoryRetry(ms: number, fn: () => void): () => void {
  const timer = setTimeout(fn, ms);
  return () => clearTimeout(timer);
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

function createPanePosition(tail: HTMLElement) {
  let pin: { target: () => number; explicit: boolean } | null = null;
  let hasEarlier = false;
  let maintaining = false;
  let spacer: ReturnType<typeof createHistorySpacer> | undefined;
  const settledHandlers = new Set<() => void>();
  const gate = observeScrollSettlement(tail, () => {
    if (!gate.settled()) return;
    if (pin && (!tail.isConnected || gate.write(pin.target()))) pin = null;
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
    pin(target: () => number, explicit: boolean) {
      if (pin?.explicit && !explicit) return;
      const top = target();
      pin = tail.scrollTop !== top && !gate.write(top) ? { target, explicit } : null;
    },
    cancelFollowPin() {
      if (!pin?.explicit) pin = null;
    },
    close() {
      pin = null;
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
  panePosition(tail).pin(() => Math.max(0, tail.scrollHeight - tail.clientHeight), explicit);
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
    if (pending) queueMicrotask(apply);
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
      if (intent === 'older') position.cancelFollowPin();
    }
    top = geometry.top;
    report(reader);
  };
  tail.addEventListener('scroll', scroll);
  const markGesture = () => { blankAsked = false; };
  tail.addEventListener('touchstart', markGesture, { passive: true });
  tail.addEventListener('wheel', markGesture, { passive: true });
  const stopSettled = position.onSettled(() => {
    if (pending) queueMicrotask(apply);
    const paint = deferredPaint;
    deferredPaint = null;
    if (!tail.isConnected) return;
    if (paint) paint();
    if (maintenance && position.needsMaintenance()) position.maintain(maintenance);
    if (inBlank(historyGeometry(tail))) {
      const first = tail.querySelector(':scope > [data-history-row]');
      if (first) position.write(tail.scrollTop + first.getBoundingClientRect().top
        - tail.getBoundingClientRect().top - tail.clientTop);
    }
  });
  const resize = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => report(false));
  resize?.observe(tail);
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
