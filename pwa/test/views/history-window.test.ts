// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { atHistoryBottom, historyGeometry, historyReserveHeight, moveHistoryPane, observeHistoryWindow, paintHistoryStatus, pinHistoryNewest, renderHistoryWindow } from '../../src/views/history-window.js';
import { EDGE_PX } from '../../src/views/session-tail.js';
import { installTextZoom, textZoomHolds } from '../../src/views/text-zoom.js';
import { fingersOn } from '../helpers/fingers.js';
import { scrollInRange } from '../../src/views/scroll-settle.js';
import { HistoryDriver } from '../../src/model/history-driver.js';
import type { HistoryRow } from '../../src/model/history.js';

function setup() {
  const tail = document.createElement('div');
  tail.scrollTop = 100;
  const rect = (top: number, bottom: number) => DOMRect.fromRect({ y: top, height: bottom - top });
  Object.defineProperty(tail, 'clientHeight', { value: 100 });
  tail.getBoundingClientRect = () => rect(0, 100);
  const row = (key: string, top: number, sources = [key]) => ({ key, record: key, sources, top });
  const draw = (item: HistoryRow & { top: number }) => {
    const node = document.createElement('div');
    node.getBoundingClientRect = () => rect(item.top + 100 - tail.scrollTop, item.top + 120 - tail.scrollTop);
    return node;
  };
  return { tail, row, draw };
}

test.each([
  { gap: 7.5, expected: true },
  { gap: 8, expected: false },
  { gap: 8.5, expected: false },
])('atHistoryBottom with a $gap px gap returns $expected', ({ gap, expected }) => {
  const { tail } = setup();
  Object.defineProperty(tail, 'scrollHeight', { value: 500 });
  tail.scrollTop = 400 - gap;
  expect(atHistoryBottom(tail)).toBe(expected);
});

test('replacing the visible anchor with a folded row preserves the contributor offset', () => {
  const { tail, row, draw } = setup();
  Object.defineProperty(tail, 'scrollHeight', { value: 500 });
  const next = row('neighbor', 30);
  const prior = renderHistoryWindow(tail, [row('first', 10), next], draw, { hasEarlier: false });
  renderHistoryWindow(tail, [row('folded', 40, ['first', 'summary']), next], draw, { hasEarlier: false }, prior);
  expect(tail.scrollTop).toBe(130);
});

test('if the visible row vanishes its nearest surviving neighbor is the anchor', () => {
  const { tail, row, draw } = setup();
  Object.defineProperty(tail, 'scrollHeight', { value: 500 });
  const prior = renderHistoryWindow(tail, [row('visible', 90), row('just below', 110), row('further', 130)], draw, { hasEarlier: false });
  renderHistoryWindow(tail, [row('just below', 80), row('further', 100)], draw, { hasEarlier: false }, prior);
  expect(tail.scrollTop).toBe(70);
});

test.each([
  { rest: 0, pull: -10, direction: 'older' },
  { rest: 200, pull: 210, direction: 'newer' },
] as const)('a pull at rest rearms a parked $direction demand once', ({ rest, pull, direction }) => {
  const { tail } = setup();
  Object.defineProperty(tail, 'scrollHeight', { value: 300 });
  tail.scrollTop = rest;
  for (const offset of [10, 210]) {
    const row = tail.appendChild(document.createElement('div'));
    row.setAttribute('data-history-row', String(offset));
    row.getBoundingClientRect = () => DOMRect.fromRect({ y: offset - tail.scrollTop, height: 20 });
  }
  const read = vi.fn();
  const driver = new HistoryDriver({ read, changed() {}, cancelRead() {}, later: vi.fn() });
  driver.committed(false, false);
  driver.dispatch({ kind: 'approach', direction, rearm: true });
  driver.dispatch({ kind: 'reject-window' });
  read.mockClear();
  const report = vi.fn(driver.approach.bind(driver));
  const observer = observeHistoryWindow(tail, report);
  const scroll = (position: number) => {
    tail.scrollTop = position;
    tail.dispatchEvent(new Event('scroll'));
  };
  observer.painted();
  expect(read).not.toHaveBeenCalled();
  scroll(pull);
  expect(read.mock.calls).toEqual([[direction]]);
  scroll(2 * pull - rest);
  scroll(rest);
  expect(report.mock.calls.filter(([, , reader]) => reader).map(([, intent]) => intent)).toEqual([direction]);
  expect(read.mock.calls).toEqual([[direction]]);
  observer.close();
});

test.each([[0, -10], [200, 210]])('a correction waits for settlement after returning to %i from %i', async (rest, bounce) => {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  const { tail } = setup();
  document.body.append(tail);
  Object.defineProperties(tail, { scrollHeight: { value: 300 }, onscrollend: { value: null } });
  tail.scrollTop = rest;
  const report = vi.fn();
  const observer = observeHistoryWindow(tail, report);
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  const item = { key: 'reader', record: 'reader', sources: ['reader'] };
  const neighbor = { key: 'neighbor', record: 'neighbor', sources: ['neighbor'] };
  const draw = (row: HistoryRow) => {
    const node = document.createElement('div');
    node.getBoundingClientRect = () => DOMRect.fromRect({
      y: rest + 30 + (row === item && node.previousElementSibling?.hasAttribute('data-history-row') ? 20 : 0)
        - tail.scrollTop, height: 20,
    });
    return node;
  };
  const prior = renderHistoryWindow(tail, [item], draw, { hasEarlier: false });
  const reader = tail.querySelector('[data-history-row]')!;
  const committed = vi.fn();
  try {
    scroll(bounce);
    observer.applyWhenReady(new AbortController().signal, () => {
      if (!scrollInRange(tail)) return false;
      const next = renderHistoryWindow(tail, [neighbor, item], draw, { hasEarlier: false },
        prior, undefined, undefined, committed);
      return next !== prior;
    });
    scroll(rest);
    await Promise.resolve();
    expect(committed).not.toHaveBeenCalled();
    expect(tail.scrollTop).toBe(rest);
    expect(report.mock.calls.filter(([, , moved]) => moved)).toHaveLength(1);
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
    await Promise.resolve();
    expect(committed).toHaveBeenCalledTimes(1);
    expect(reader.getBoundingClientRect().top).toBe(30);
  } finally { observer.close(); tail.remove(); vi.useRealTimers(); }
});

test.each(['abort', 'close'])('a held draw is cancelled on %s', async (reason) => {
  const { tail } = setup();
  Object.defineProperty(tail, 'scrollHeight', { value: 300 });
  tail.scrollTop = -10;
  const observer = observeHistoryWindow(tail, () => {});
  const active = new AbortController();
  const apply = vi.fn();
  observer.applyWhenReady(active.signal, () => {
    if (!scrollInRange(tail)) return false;
    apply();
    return true;
  });
  if (reason === 'abort') active.abort();
  else observer.close();
  tail.scrollTop = 0;
  tail.dispatchEvent(new Event('scroll'));
  await Promise.resolve();
  expect(apply).not.toHaveBeenCalled();
  observer.close();
});

test('geometry counts visible history rows across unequal heights and ignores chrome', () => {
  const { tail } = setup();
  const append = (top: number, height: number, key?: string) => {
    const node = document.createElement('div');
    if (key) node.setAttribute('data-history-row', key);
    node.getBoundingClientRect = () => DOMRect.fromRect({ y: top, height });
    tail.append(node);
  };
  append(-60, 59, 'above');
  append(-1, 2);
  append(-1, 150, 'tall');
  append(150, 2, 'below');
  append(150, 20);
  expect(historyGeometry(tail)).toMatchObject({ drawnRows: 3, first: 1, last: 1 });
});


test.each([false, true])('reader motion cancels a queued follow pin but preserves an explicit jump (explicit=%s)', (explicit) => {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  const { tail } = setup();
  document.body.append(tail);
  Object.defineProperties(tail, { scrollHeight: { value: 500 }, onscrollend: { value: null } });
  const window = observeHistoryWindow(tail, () => {});
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  try {
    scroll(390);
    pinHistoryNewest(tail, explicit);
    expect(tail.scrollTop).toBe(390);
    scroll(50);
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
    expect(tail.scrollTop).toBe(explicit ? 400 : 50);
  } finally { window.close(); tail.remove(); vi.useRealTimers(); }
});

// A pane held unsettled by a lifted finger, whose content can grow.
function heldPane() {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  const { tail } = setup();
  document.body.append(tail);
  const content = { height: 500 };
  Object.defineProperties(tail, { scrollHeight: { get: () => content.height }, onscrollend: { value: null } });
  const window = observeHistoryWindow(tail, () => {});
  const lift = () => {
    const event = new Event('touchend');
    Object.defineProperty(event, 'touches', { value: { length: 0 } });
    tail.dispatchEvent(event);
  };
  const settle = () => {
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
  };
  const close = () => { window.close(); tail.remove(); vi.useRealTimers(); vi.restoreAllMocks(); };
  return { tail, content, lift, settle, close };
}

// Mutations: let an explicit pin keep its priority whatever its field; drop
// the focus check from the reveal's liveness.
test.each([
  ['answered and gone', (box: HTMLElement) => box.remove(), 600],
  ['left, still in the page', (box: HTMLElement) => box.blur(), 600],
  ['still focused', () => {}, 250],
] as const)('a held reveal for a field %s decides whether the pane follows the newest', (_, after, expected) => {
  const pane = heldPane();
  const { tail, content } = pane;
  const box = tail.appendChild(document.createElement('input'));
  box.focus();
  try {
    pane.lift();
    moveHistoryPane(tail, () => 250, () => box.isConnected && document.activeElement === box);
    expect(tail.scrollTop).toBe(100);
    after(box);
    pinHistoryNewest(tail);
    content.height = 700;
    pane.settle();
    expect(tail.scrollTop).toBe(expected);
  } finally { pane.close(); }
});

// Mutation: read the clock again after the notification to decide whether
// to wake once more.
test('a held follow is written when the quiet mark passes while the gate wakes', () => {
  const pane = heldPane();
  const { tail } = pane;
  try {
    pane.lift();
    pinHistoryNewest(tail);
    expect(tail.scrollTop).toBe(100);
    tail.dispatchEvent(new Event('scrollend'));
    // The wake-up's first reading of the clock falls just short of the quiet
    // mark, and every later one is past it.
    const now = performance.now.bind(performance);
    let first = true;
    vi.spyOn(performance, 'now').mockImplementation(() => {
      const at = now();
      if (at < 150 || !first) return at;
      first = false;
      return at - 1;
    });
    vi.advanceTimersByTime(150);
    vi.advanceTimersByTime(1);
    expect(tail.scrollTop).toBe(400);
  } finally { pane.close(); }
});

function mountedWindow() {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  const tail = document.body.appendChild(document.createElement('div'));
  const viewport = 100;
  const bottomInset = 45;
  const measuredChildren = () => [...tail.children]
    .filter((node) => !node.hasAttribute('data-history-measure')) as HTMLElement[];
  const height = (node: HTMLElement) => parseFloat(node.style.height) || 0;
  Object.defineProperties(tail, {
    onscrollend: { value: null },
    clientHeight: { value: viewport },
    scrollHeight: { get: () => {
      const guard = tail.querySelector<HTMLElement>('[data-history-measure]');
      const guardedExtent = guard ? parseFloat(guard.style.top) + height(guard) : 0;
      const contentExtent = bottomInset + measuredChildren().reduce((sum, node) => sum + height(node), 0);
      return Math.max(viewport, guardedExtent, contentExtent);
    } },
  });
  tail.getBoundingClientRect = () => DOMRect.fromRect({ height: viewport });
  const row = (key: string, height: number) => ({ key, sources: [key], record: key, height });
  const draw = (item: ReturnType<typeof row>) => {
    const node = document.createElement('div');
    node.style.height = `${item.height}px`;
    node.getBoundingClientRect = () => {
      const children = measuredChildren();
      const prefix = children.slice(0, children.indexOf(node)).reduce((sum, child) => sum + height(child), 0);
      return DOMRect.fromRect({ y: prefix - tail.scrollTop, height: item.height });
    };
    return node;
  };
  const changed = vi.fn();
  const observer = observeHistoryWindow(tail, changed);
  let rows = new Map<string, ReturnType<typeof row>>();
  const painted = vi.fn();
  const paint = (input: ReturnType<typeof row>[], hasEarlier = true, updateStatus?: () => void) => {
    const next = renderHistoryWindow(tail, input, draw, { hasEarlier }, rows, undefined, updateStatus, painted);
    if (next === rows) return false;
    rows = next;
    observer.painted();
    return true;
  };
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  const settle = () => {
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
  };
  const close = () => { observer.close(); tail.remove(); vi.useRealTimers(); };
  return { tail, row, paint, painted, changed, observer, scroll, settle, close };
}

test.each(['deferred', 'maintenance', 'both', 'continue', 'reverse', 'detach'])(
  'settle reports reach the history driver before a held batch applies (%s)', async (mode) => {
    const view = mountedWindow();
    const { tail, paint, row, scroll, settle, observer, changed } = view;
    try {
      const rows = Array.from({ length: 9 }, (_, i) => row(String(i), 50));
      paint(rows, false);
      tail.scrollTop = 300;
      observer.painted();
      const request = new AbortController();
      const reads: number[] = [];
      let reportedRows = 0;
      const driver = new HistoryDriver({
        changed: vi.fn(), later: vi.fn(), cancelRead: () => request.abort(),
        read: () => reads.push(reportedRows),
      });
      changed.mockImplementation((geometry, intent, reader) => queueMicrotask(() => {
        reportedRows = geometry.drawnRows;
        driver.approach(geometry, intent, reader);
      }));
      scroll(50);
      const maintain = mode === 'maintenance' || mode === 'both';
      if (maintain) paint(rows, true);
      await Promise.resolve();
      expect(reads).toEqual([9]);

      let held = true;
      const retry = vi.fn();
      const commit = vi.fn();
      observer.applyWhenReady(request.signal, () => {
        if (held) return false;
        retry();
        if (!tail.isConnected) {
          driver.stop();
          return true;
        }
        // A short batch leaves the reader in the first third.
        const older = rows.slice(0, mode === 'continue' ? 1 : 9).map(r => row('old-' + r.key, 50));
        if (!paint([...older, ...rows])) return false;
        driver.committed(false, true);
        commit();
        return true;
      });
      if (maintain) observer.maintain(() => { paint(rows, true); });
      if (mode === 'detach') tail.remove();
      else if (mode === 'reverse') observer.deferPaint(() => scroll(380));
      else if (mode !== 'maintenance') observer.deferPaint(() => observer.painted());
      held = false;
      settle();
      await Promise.resolve();
      await Promise.resolve();

      if (mode === 'reverse' || mode === 'detach') {
        if (mode === 'reverse') expect(changed).toHaveBeenCalledWith(expect.anything(), 'newer', true);
        expect(retry).toHaveBeenCalledTimes(mode === 'reverse' ? 0 : 1);
        expect(request.signal.aborted).toBe(true);
        expect(driver.state.demand).toBeNull();
        expect(commit).not.toHaveBeenCalled();
      } else {
        expect(commit).toHaveBeenCalledTimes(1);
      }
      expect(reads).toEqual(mode === 'continue' ? [9, 10] : [9]);
    } finally { view.close(); }
  },
);

test('an exhausted moving pane rolls back the DOM and retries the whole batch at rest', () => {
  const view = mountedWindow();
  const { tail, paint, painted, row, scroll, settle, observer } = view;
  try {
    const first = row('first', 180);
    paint([first], true, () => paintHistoryStatus(tail, 'Loading earlier messages…'));
    scroll(50_010);
    const children = [...tail.childNodes];
    const anchor = tail.querySelector('[data-history-row]')!;
    const offset = anchor.getBoundingClientRect().top;
    const rows = [row('older', 72_800), first];
    painted.mockClear();
    const nextStatus = () => paintHistoryStatus(tail, 'Earlier messages');
    expect(paint(rows, true, nextStatus)).toBe(false);
    expect(tail.querySelector('[data-history-status]')?.textContent).toBe('Loading earlier messages…');
    expect([...tail.childNodes].every((child, index) => child === children[index])).toBe(true);
    expect(tail.childNodes).toHaveLength(children.length);
    expect(historyReserveHeight(tail)).toBe(50_000);
    expect(tail.scrollTop).toBe(50_010);
    expect(painted).not.toHaveBeenCalled();
    observer.deferPaint(() => { paint(rows, true, nextStatus); });
    settle();
    expect(painted).toHaveBeenCalledTimes(1);
    expect(tail.querySelector('[data-history-status]')?.textContent).toBe('Earlier messages');
    expect(tail.querySelector('[data-history-row="first"]')).toBe(anchor);
    expect(anchor.getBoundingClientRect().top).toBe(offset);
  } finally { view.close(); }
});

test('moving eviction grows reserve without a write and settled rebase preserves the bottom inset', () => {
  const view = mountedWindow();
  const { tail, paint, row, scroll, settle, observer } = view;
  try {
    const first = row('first', 30_000);
    const last = row('last', 180);
    paint([first, last]);
    const bottom = tail.scrollHeight - tail.clientHeight;
    scroll(bottom);
    const anchor = tail.querySelector('[data-history-row="last"]')!;
    const offset = anchor.getBoundingClientRect().top;
    expect(paint([last])).toBe(true);
    expect(historyReserveHeight(tail)).toBe(80_000);
    expect(tail.scrollTop).toBe(bottom);
    expect(anchor.getBoundingClientRect().top).toBe(offset);
    observer.maintain(() => { paint([last]); });
    settle();
    expect(historyReserveHeight(tail)).toBe(50_000);
    expect(tail.scrollTop).toBe(tail.scrollHeight - tail.clientHeight);
    expect(anchor.getBoundingClientRect().top).toBe(offset);
  } finally { view.close(); }
});

test('blank travel reports one older edge and reveals the oldest row at rest', () => {
  const view = mountedWindow();
  const { tail, paint, row, scroll, settle, changed, observer } = view;
  try {
    const first = row('first', 180);
    paint([first]);
    scroll(50_020);
    changed.mockClear();
    scroll(10_000);
    observer.painted();
    scroll(9_000);
    const edgeReports = () => changed.mock.calls.filter(([geometry, direction, moved]) =>
      geometry.first === 0 && direction === 'older' && moved);
    expect(edgeReports()).toHaveLength(1);
    expect(tail.scrollTop).toBe(9_000);
    settle();
    expect(tail.scrollTop).toBe(50_000);
    expect(tail.querySelector('[data-history-row]')!.getBoundingClientRect().top).toBe(0);
    expect(edgeReports()).toHaveLength(1);
  } finally { view.close(); }
});

test('a stale deferred paint cannot skip floor maintenance on the first settle', () => {
  const view = mountedWindow();
  const { tail, paint, row, scroll, settle, observer } = view;
  try {
    const first = row('first', 180);
    paint([first]);
    scroll(50_020);
    const stale = vi.fn();
    observer.deferPaint(stale);
    expect(paint([first], false)).toBe(true);
    expect(historyReserveHeight(tail)).toBe(50_000);
    observer.maintain(() => { paint([first], false); });
    settle();
    expect(stale).toHaveBeenCalledTimes(1);
    expect(historyReserveHeight(tail)).toBe(0);
    expect(tail.scrollTop).toBe(20);
  } finally { view.close(); }
});

test('the trailing inset allows a short append during contact at the bottom', () => {
  const view = mountedWindow();
  const { tail, paint, row, scroll } = view;
  try {
    const first = row('first', 180);
    paint([first]);
    const bottom = tail.scrollHeight - tail.clientHeight;
    scroll(bottom);
    const contact = new Event('touchstart');
    Object.defineProperty(contact, 'touches', { value: [{}] });
    tail.dispatchEvent(contact);
    expect(paint([first, row('last', 4)])).toBe(true);
    expect(tail.scrollTop).toBe(bottom);
    expect(tail.scrollHeight - tail.clientHeight).toBe(bottom + 4);
  } finally { view.close(); }
});

/** A pane whose text re-wraps with its width, for a turn of the phone. Rows
 * `k1`…`k12`, each a bubble holding a lead paragraph and a body paragraph.
 * Heights are per width, as text re-wrapping would make them: row k7's lead
 * is an unequal sibling above `p3`, and row k9's body is `p9`. Positions are
 * stacked from the heights and the scroll, which clamps as a browser's does.
 * `ResizeObserver` is stubbed: `turn` changes the width and fires it. */
function turnablePane() {
  vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
  const resized: (() => void)[] = [];
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: () => void) { resized.push(callback); }
    observe() {}
    disconnect() {}
  });
  // `top` is the pane's own place on the screen: a header that re-wraps
  // or the lock's translation moves it.
  const layout = { width: 414, height: 300, top: 0 };
  const FACTOR: Record<number, number> = { 414: 1, 500: 1, 896: 0.6, 300: 1.4, 276: 1.5 };
  const SPECIAL: Record<string, Record<number, number>> = {
    lead7: { 414: 150, 500: 150, 896: 30, 300: 200, 276: 220 },
    p3: { 414: 100, 500: 100, 896: 200, 300: 140, 276: 150 },
    body12: { 414: 100, 500: 100, 896: 60, 300: 400, 276: 150 },
  };
  const tail = document.body.appendChild(document.createElement('div'));
  const leafHeight = (node: Element) => {
    const id = node.id;
    const base = id.startsWith('lead') ? 50 : 100;
    return (SPECIAL[id]?.[layout.width] ?? Math.round(base * FACTOR[layout.width]!));
  };
  const heightOf = (node: Element): number => node.children.length === 0
    ? leafHeight(node) : [...node.children].reduce((sum, child) => sum + heightOf(child), 0);
  const contentHeight = () => [...tail.children].reduce((sum, child) => sum + heightOf(child), 0);
  const max = () => Math.max(0, contentHeight() - layout.height);
  let stored = 0;
  const clamp = (top: number) => Math.max(0, Math.min(top, max()));
  Object.defineProperties(tail, {
    onscrollend: { value: null },
    clientWidth: { get: () => layout.width },
    clientHeight: { get: () => layout.height },
    scrollHeight: { get: () => Math.max(layout.height, contentHeight()) },
    scrollTop: { get: () => (stored = clamp(stored)), set: (top: number) => { stored = clamp(top); } },
  });
  tail.getBoundingClientRect = () => DOMRect.fromRect({ y: layout.top, width: layout.width, height: layout.height });
  /** The top of `node` inside the pane's content. */
  const offset = (node: Element): number => {
    const parent = node.parentElement!;
    const before = [...parent.children].slice(0, [...parent.children].indexOf(node))
      .reduce((sum, child) => sum + heightOf(child), 0);
    return (parent === tail ? 0 : offset(parent)) + before;
  };
  const boxed = <E extends Element>(node: E): E => {
    node.getBoundingClientRect = () => DOMRect.fromRect({
      y: layout.top + offset(node) - tail.scrollTop, width: layout.width, height: heightOf(node),
    });
    return node;
  };
  const leaf = (id: string) => {
    const p = boxed(document.createElement('p'));
    p.id = id;
    p.textContent = `${id} text`;
    return p;
  };
  const makeRow = (i: number, body = i === 7 ? 'p3' : i === 9 ? 'p9' : `body${i}`) => {
    const row = boxed(document.createElement('div'));
    row.setAttribute('data-history-row', `k${i}`);
    const bubble = boxed(document.createElement('div'));
    bubble.append(leaf(`lead${i}`), leaf(body));
    row.append(bubble);
    return row;
  };
  for (let i = 1; i <= 12; i++) tail.append(makeRow(i));
  const observer = observeHistoryWindow(tail, () => {});
  const byId = (id: string) => document.getElementById(id)!;
  /** How far down `id` the pane's top edge lies, as a fraction. */
  const placeOf = (id: string) => {
    const r = byId(id).getBoundingClientRect();
    return (layout.top - r.top) / r.height;
  };
  /** Scroll so the pane's top is `fraction` down `id`. */
  const scrollTo = (id: string, fraction: number) => scroll(offset(byId(id)) + fraction * heightOf(byId(id)));
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  const settle = () => {
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
  };
  const touch = (type: 'touchstart' | 'touchend', fingers: number) => {
    const event = new Event(type);
    Object.defineProperty(event, 'touches', { value: Array.from({ length: fingers }, () => ({})) });
    tail.dispatchEvent(event);
  };
  const lift = () => { touch('touchend', 0); vi.advanceTimersByTime(150); };
  const fire = () => { for (const callback of resized) callback(); };
  const turn = (width: number) => { layout.width = width; fire(); };
  const close = () => { observer.close(); tail.remove(); vi.useRealTimers(); vi.unstubAllGlobals(); };
  return {
    tail, layout, observer, byId, placeOf, scrollTo, scroll, settle, touch, lift, fire, turn, close, makeRow, leaf, max,
  };
}

// Mutation: note the row instead of the innermost block. With an unequal
// sibling above p3 the result is off.
test('a change of width puts the noted text back at the top', () => {
  const pane = turnablePane();
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.turn(896);
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutation: decide "newest" from a pending pin.
test('a pane at its newest stays at its newest, with no pin left from before', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pinHistoryNewest(tail);
    pane.settle();
    expect(tail.scrollHeight - tail.scrollTop - tail.clientHeight).toBeLessThan(EDGE_PX);
    pane.settle();
    pane.turn(300);
    expect(tail.scrollHeight - tail.scrollTop - tail.clientHeight).toBeLessThan(EDGE_PX);
  } finally { pane.close(); }
});

// Mutations: write scrollTop directly; drop a refused write.
test('a restore the pane refuses is written when it settles', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    const held = tail.scrollTop;
    pane.turn(300);
    expect(tail.scrollTop).toBe(held);
    pane.lift();
    pane.settle();
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutations: let painted() take the note while a restore is pending; read
// the live note in the pin.
test('a paint while a restore is pending does not replace what it restores', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    pane.turn(300);
    // Older history arrives above: p3 is still drawn, and lower.
    tail.prepend(pane.makeRow(0));
    pane.observer.painted();
    pane.lift();
    pane.settle();
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutation: let the scroll handler's cancelFollowPin drop a restore.
test('a scroll the reflow causes after the width change does not cancel the restore', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    const before = tail.scrollTop;
    pane.turn(896);
    // The shorter text leaves the old position past the end: the browser
    // clamps it toward older history and says so with a scroll.
    expect(tail.scrollTop).toBeLessThan(before);
    tail.dispatchEvent(new Event('scroll'));
    pane.lift();
    pane.settle();
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutations: never cancel; cancel from only one of the two listeners.
test.each(['touchstart', 'wheel'] as const)('a new %s cancels a held restore', (kind) => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    // Momentum: the pane moves with no finger on it.
    pane.scroll(tail.scrollTop + 10);
    pane.turn(300);
    if (kind === 'touchstart') pane.touch('touchstart', 1);
    else tail.dispatchEvent(new Event('wheel'));
    pane.scrollTo('p9', 0.25);
    const left = tail.scrollTop;
    if (kind === 'touchstart') pane.lift();
    pane.settle();
    expect(tail.scrollTop).toBe(left);
    expect(pane.placeOf('p9')).toBeCloseTo(0.25, 2);
    // The note is taken again where the reader left the pane, at its new width.
    pane.turn(414);
    expect(pane.placeOf('p9')).toBeCloseTo(0.25, 2);
  } finally { pane.close(); }
});

// Mutation: end a restore without discarding the old note (the width guard
// then refuses every later note).
test('after a turn the pane notes again at its new width', () => {
  const pane = turnablePane();
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.turn(896);
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
    pane.scrollTo('p9', 0.3);
    pane.settle();
    pane.turn(414);
    expect(pane.placeOf('p9')).toBeCloseTo(0.3, 2);
  } finally { pane.close(); }
});

// Mutation: end a restore only where gate.write returned true.
test('a restore that needs no write still ends', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    // At 500 the text wraps as it did at 414: the place is already right.
    const was = tail.scrollTop;
    pane.turn(500);
    expect(tail.scrollTop).toBe(was);
    pane.scrollTo('p9', 0.3);
    pane.settle();
    pane.turn(896);
    expect(pane.placeOf('p9')).toBeCloseTo(0.3, 2);
  } finally { pane.close(); }
});

// Mutations: let a follow request replace a held restore; leave a held
// follow pin unmarked at the width change.
test.each(['lock first', 'observer first'] as const)("at the newest, the lock's own pin and the restore leave one protected pin (%s)", (order) => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pinHistoryNewest(tail);
    // The write's own scroll, as the browser sends it.
    tail.dispatchEvent(new Event('scroll'));
    pane.settle();
    pane.touch('touchstart', 1);
    // As the viewport lock asks on a turn when the pane was at its end. At
    // 300 the text is taller, so the end has moved away from the position.
    if (order === 'lock first') { pane.layout.width = 300; pinHistoryNewest(tail); pane.fire(); }
    else { pane.turn(300); pinHistoryNewest(tail); }
    // The re-wrap moves the position toward older history, with no new
    // gesture: a scroll the reader did not make.
    pane.scroll(tail.scrollTop - 40);
    pane.lift();
    pane.settle();
    expect(tail.scrollHeight - tail.scrollTop - tail.clientHeight).toBeLessThan(EDGE_PX);
  } finally { pane.close(); }
});

// Mutation: keep the old note when the pin is replaced.
test('a restore replaced by an explicit jump ends too', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    pane.turn(300);
    pinHistoryNewest(tail, true);
    pane.lift();
    pane.settle();
    expect(tail.scrollTop).toBe(pane.max());
    pane.scrollTo('p9', 0.3);
    pane.settle();
    pane.turn(414);
    expect(pane.placeOf('p9')).toBeCloseTo(0.3, 2);
  } finally { pane.close(); }
});

// Mutation: note on every settle whatever the width.
test('a settle at the new width before the width change is seen does not replace the note', () => {
  const pane = turnablePane();
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.layout.width = 896;
    pane.scroll(pane.tail.scrollTop - 1);
    pane.settle();
    pane.fire();
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutation: ignore textZoomHolds.
test('a text-zoom pinch changing the width restores nothing', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    installTextZoom(tail);
    pane.scrollTo('p3', 0.4);
    pane.settle();
    const finger = fingersOn(tail);
    finger('pointerdown', 1, 100, 50); finger('pointerdown', 2, 200, 50);
    expect(textZoomHolds(tail)).toBe(true);
    finger('pointermove', 2, 250, 50);
    const during = tail.scrollTop;
    pane.turn(276);
    expect(tail.scrollTop, 'nothing written while the pinch holds the pane').toBe(during);
    // The pinch ends: its styles go, the pane has its old width, and text
    // zoom holds the text under the fingers.
    pane.layout.width = 414;
    finger('pointerup', 2, 250, 50); finger('pointerup', 1, 100, 50);
    expect(textZoomHolds(tail)).toBe(false);
    const left = tail.scrollTop;
    pane.fire();
    pane.settle();
    expect(tail.scrollTop).toBe(left);
  } finally { pane.close(); }
});

// Mutation: restore on any resize.
test('a change of height alone restores nothing', () => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    pane.scrollTo('p9', 0.5);
    pane.layout.height = 200;
    pane.fire();
    pane.lift();
    pane.settle();
    expect(pane.placeOf('p9')).toBeCloseTo(0.5, 2);
    expect(tail.clientHeight).toBe(200);
  } finally { pane.close(); }
});

// Mutation: leave the old note in place when the noted element is gone.
// And: the old target, `scrollTop + (back()?.dy ?? 0) - (pane displacement)`,
// still subtracts the pane's move when no noted text survives.
test.each([0, 59, -59])('noted text redrawn before the turn restores nothing, and the next turn works (pane moved %i px)', (moved) => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    // The row is drawn again: p3 is a new element, the noted one is gone.
    pane.byId('p3').replaceWith(pane.leaf('p3'));
    const was = tail.scrollTop;
    pane.layout.top = moved;
    pane.turn(300);
    expect(tail.scrollTop).toBe(was);
    pane.scrollTo('p9', 0.3);
    pane.settle();
    pane.turn(896);
    expect(pane.placeOf('p9')).toBeCloseTo(0.3, 2);
  } finally { pane.close(); }
});

// Mutation: drop the pane-top compensation from the restore target.
test.each([59, -59])('noted text that survives is put back at the pane\'s top when the pane moved %i px', (moved) => {
  const pane = turnablePane();
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.layout.top = moved;
    pane.turn(896);
    expect(pane.placeOf('p3')).toBeCloseTo(0.4, 2);
  } finally { pane.close(); }
});

// Mutation: the old target, which subtracts the pane's move with no text left.
test.each([59, -59])('noted text redrawn while a restore waits leaves the position, and the next turn works (pane moved %i px)', (moved) => {
  const pane = turnablePane();
  const { tail } = pane;
  try {
    pane.scrollTo('p3', 0.4);
    pane.settle();
    pane.touch('touchstart', 1);
    pane.layout.top = moved;
    pane.turn(300);
    const was = tail.scrollTop;
    pane.byId('p3').replaceWith(pane.leaf('p3'));
    pane.lift();
    pane.settle();
    expect(tail.scrollTop).toBe(was);
    pane.scrollTo('p9', 0.3);
    pane.settle();
    pane.turn(896);
    expect(pane.placeOf('p9')).toBeCloseTo(0.3, 2);
  } finally { pane.close(); }
});
