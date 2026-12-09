// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { historyGeometry, historyReserveHeight, observeHistoryWindow, paintHistoryStatus, pinHistoryNewest, renderHistoryWindow } from '../../src/views/history-window.js';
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
