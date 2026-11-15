// @vitest-environment jsdom
//
// The model wheel at launch: a snapping scroller whose middle band is the
// choice. jsdom has no layout, so these tests drive `scrollTop` directly; the
// geometry and the snap are the device layer's to measure.
//
// The operator's words, verbatim:
//   "shouldn't it be a spinning wheel (like the one shown when choosing a
//    time in a phone)"
//   "let's simplify it to just the wheel without the alphabet on the right
//    but with the models most recently used at the top"
//   "“this computer” could be replaced with “local” for simplicity"
import { test, expect, vi } from 'vitest';
import {
  mountWheel, WHEEL_ROW_PX, WHEEL_SETTLE_QUIET_FRAMES, PLACE_TAG, type WheelView,
} from '../../src/views/model-wheel.js';
import type { WheelEntry } from '../../src/model/launch-models.js';

const rowsOf = (...ids: string[]): WheelEntry[] => ids.map((id) => ({ id, label: id }));

function mount(view: WheelView) {
  const slot = document.createElement('div');
  document.body.append(slot);
  const wheel = mountWheel(slot, view);
  const scroller = slot.querySelector<HTMLElement>('[data-model-wheel]')!;
  const row = (id: string) => slot.querySelector<HTMLElement>(`[data-wheel-row="${id}"]`)!;
  return { slot, wheel, scroller, row };
}

const centredRows = (slot: HTMLElement) =>
  [...slot.querySelectorAll<HTMLElement>('[data-centred]')].map((r) => r.dataset.wheelRow);

test('a wheel opens with its opening row centred', () => {
  const { wheel, scroller, slot } = mount({ rows: rowsOf('a', 'b', 'c', 'd'), recentCount: 0, opening: 'c' });
  expect(scroller.scrollTop).toBe(2 * WHEEL_ROW_PX);
  expect(wheel.centredId()).toBe('c');
  expect(centredRows(slot)).toEqual(['c']);
  expect(slot.contains(wheel.el)).toBe(true);
});

test('centredId reads the scroll position at the moment it is asked', () => {
  const { wheel, scroller } = mount({ rows: rowsOf('a', 'b', 'c', 'd', 'e'), recentCount: 0, opening: 'a' });
  scroller.scrollTop = 2.6 * WHEEL_ROW_PX;
  // No scroll event, no animation frame: the answer is the position now.
  expect(wheel.centredId()).toBe('d');
  scroller.scrollTop = 99 * WHEEL_ROW_PX;
  expect(wheel.centredId()).toBe('e');
});

test('tapping a row brings it to the band', () => {
  const { wheel, scroller, row } = mount({ rows: rowsOf('a', 'b', 'c', 'd'), recentCount: 0, opening: 'a' });
  row('d').click();
  expect(scroller.scrollTop).toBe(3 * WHEEL_ROW_PX);
  expect(wheel.centredId()).toBe('d');
});

test('an update with the same rows replaces no node and keeps the scroll position', () => {
  const { wheel, scroller, slot, row } = mount({ rows: rowsOf('a', 'b', 'c'), recentCount: 1, opening: 'a' });
  scroller.scrollTop = WHEEL_ROW_PX;
  const before = row('b');
  const scrollerBefore = scroller;
  wheel.update({ rows: rowsOf('a', 'b', 'c'), recentCount: 1, opening: 'c' });
  expect(row('b')).toBe(before);
  expect(slot.querySelector('[data-model-wheel]')).toBe(scrollerBefore);
  expect(scroller.scrollTop).toBe(WHEEL_ROW_PX);
  expect(wheel.centredId()).toBe('b');
});

test('an update with new rows keeps the centred model when it is still offered', () => {
  const { wheel, scroller, slot } = mount({ rows: rowsOf('a', 'b', 'c'), recentCount: 0, opening: 'a' });
  const el = wheel.el;
  scroller.scrollTop = 2 * WHEEL_ROW_PX; // 'c'
  wheel.update({ rows: rowsOf('x', 'a', 'b', 'c'), recentCount: 1, opening: 'x' });
  expect(wheel.el).toBe(el);
  expect(slot.querySelector('[data-model-wheel]')).toBe(scroller);
  expect(wheel.centredId()).toBe('c');
  expect(scroller.scrollTop).toBe(3 * WHEEL_ROW_PX);
  // When it is gone, the wheel goes to the opening row.
  wheel.update({ rows: rowsOf('x', 'y'), recentCount: 0, opening: 'y' });
  expect(wheel.centredId()).toBe('y');
  expect(centredRows(slot)).toEqual(['y']);
});

test('the first row after the recent ones carries the separator, and none does without recents', () => {
  const marked = (slot: HTMLElement) =>
    [...slot.querySelectorAll<HTMLElement>('[data-wheel-first-other]')].map((r) => r.dataset.wheelRow);
  expect(marked(mount({ rows: rowsOf('r1', 'r2', 'a', 'b'), recentCount: 2 }).slot)).toEqual(['a']);
  expect(marked(mount({ rows: rowsOf('a', 'b'), recentCount: 0 }).slot)).toEqual([]);
  // All recent: there is nothing below to separate.
  expect(marked(mount({ rows: rowsOf('a', 'b'), recentCount: 2 }).slot)).toEqual([]);
});

test('an Ollama row carries its place, a Claude row none', () => {
  const { row } = mount({
    rows: [
      { id: 'gemma4:e4b', label: 'gemma4:e4b', place: 'local' },
      { id: 'kimi-k3', label: 'kimi-k3', place: 'cloud' },
      { id: 'opus', label: 'opus' },
    ],
    recentCount: 0,
  });
  expect(row('gemma4:e4b').querySelector('[data-wheel-place]')?.textContent).toBe(PLACE_TAG.local);
  expect(row('kimi-k3').querySelector('[data-wheel-place]')?.textContent).toBe(PLACE_TAG.cloud);
  expect(PLACE_TAG).toEqual({ local: 'local', cloud: 'cloud' });
  expect(row('opus').querySelector('[data-wheel-place]')).toBeNull();
  expect(row('opus').textContent).toBe('opus');
});

test('the scale is on the face, never on the row button', () => {
  // A row is a 44px touch target and `assertTargets` measures transformed
  // boxes, so the shrink may only ever reach the content inside it.
  const { row } = mount({ rows: rowsOf('a', 'b', 'c', 'd', 'e', 'f'), recentCount: 0, opening: 'b' });
  for (const id of ['a', 'b', 'c', 'd', 'e', 'f']) {
    const r = row(id);
    expect(r.tagName).toBe('BUTTON');
    expect(r.getAttribute('type')).toBe('button');
    expect(r.style.transform).toBe('');
  }
  const face = (id: string) => row(id).querySelector<HTMLElement>('.model-wheel-face')!.style.transform;
  expect(face('b')).toBe('scale(1)');
  expect(face('a')).toBe('scale(0.94)');
  expect(face('d')).toBe('scale(0.88)');
  expect(face('f')).toBe('scale(0.82)'); // capped at three rows away
});

/* A turn that ends off a row. Measured in WebKit at iPhone metrics: a keyboard
 * scroll of the wheel rested 5 to 7 px short of a row, under CSS scroll-snap
 * alone, until focus left it. A phone's time picker never rests between rows. */

test('a turn that ends off a row is put on the nearest row, the one the band already marks', () => {
  const { wheel, scroller, slot } = mount({ rows: rowsOf('a', 'b', 'c', 'd', 'e'), recentCount: 0, opening: 'a' });
  scroller.scrollTop = 2 * WHEEL_ROW_PX - 7;
  scroller.dispatchEvent(new Event('scroll'));
  expect(wheel.centredId()).toBe('c');
  scroller.dispatchEvent(new Event('scrollend'));
  expect(scroller.scrollTop).toBe(2 * WHEEL_ROW_PX);
  expect(wheel.centredId()).toBe('c');
  expect(centredRows(slot)).toEqual(['c']);
  // Past the middle of a row it goes on to the next, as `centredId` says.
  scroller.scrollTop = 3 * WHEEL_ROW_PX - 20;
  expect(wheel.centredId()).toBe('d');
  scroller.dispatchEvent(new Event('scrollend'));
  expect(scroller.scrollTop).toBe(3 * WHEEL_ROW_PX);
  expect(centredRows(slot)).toEqual(['d']);
});

/** Mounts with the engine's `scrollend` taken away and animation frames run
 *  by hand, as an engine without the event would run them. */
function withoutScrollEnd(f: (frames: (n: number) => void) => void): void {
  let owner: object | null = document.createElement('div');
  while (owner !== null && !Object.prototype.hasOwnProperty.call(owner, 'onscrollend')) {
    owner = Object.getPrototypeOf(owner) as object | null;
  }
  const descriptor = owner === null ? undefined : Object.getOwnPropertyDescriptor(owner, 'onscrollend');
  if (owner !== null) delete (owner as Record<string, unknown>).onscrollend;
  const queue: FrameRequestCallback[] = [];
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => queue.push(cb));
  try {
    expect('onscrollend' in document.createElement('div')).toBe(false);
    f((n) => {
      for (let i = 0; i < n; i++) for (const cb of queue.splice(0)) cb(0);
    });
  } finally {
    vi.unstubAllGlobals();
    if (owner !== null && descriptor !== undefined) Object.defineProperty(owner, 'onscrollend', descriptor);
  }
}

function touch(type: string, held: number): Event {
  const e = new Event(type);
  Object.defineProperty(e, 'touches', { value: { length: held } });
  return e;
}

test('without scrollend, the wheel settles on a row once it has been still for its quiet frames, never under a finger', () => {
  withoutScrollEnd((frames) => {
    const { wheel, scroller, slot } = mount({ rows: rowsOf('a', 'b', 'c', 'd', 'e'), recentCount: 0, opening: 'a' });
    scroller.scrollTop = 2 * WHEEL_ROW_PX - 7;
    scroller.dispatchEvent(new Event('scroll'));
    frames(WHEEL_SETTLE_QUIET_FRAMES - 1);
    expect(scroller.scrollTop, 'settled before the wheel was still for long enough').toBe(2 * WHEEL_ROW_PX - 7);
    frames(2);
    expect(scroller.scrollTop).toBe(2 * WHEEL_ROW_PX);
    expect(wheel.centredId()).toBe('c');
    expect(centredRows(slot)).toEqual(['c']);

    // A finger held still on the wheel is not a turn that has ended.
    scroller.dispatchEvent(touch('touchstart', 1));
    scroller.scrollTop = 3 * WHEEL_ROW_PX - 10;
    scroller.dispatchEvent(new Event('scroll'));
    frames(5 * WHEEL_SETTLE_QUIET_FRAMES);
    expect(scroller.scrollTop, 'the wheel moved under a finger').toBe(3 * WHEEL_ROW_PX - 10);
    scroller.dispatchEvent(touch('touchend', 0));
    frames(WHEEL_SETTLE_QUIET_FRAMES + 1);
    expect(scroller.scrollTop).toBe(3 * WHEEL_ROW_PX);
    expect(wheel.centredId()).toBe('d');
  });
});
