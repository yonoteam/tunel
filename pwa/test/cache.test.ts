import { test, expect } from 'vitest';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';

const f = (seq: number, channel = 'trace/m1'): Frame => ({
  v: 1, channel, model_id: channel.slice('trace/'.length), seq, ts: seq,
  type: 'trace', content_type: 'application/json', body: { n: seq },
});

test('ring evicts oldest beyond capacity, keeps lastSeq', () => {
  const c = new TraceCache(3);
  for (let s = 1; s <= 5; s++) c.append(f(s));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([3, 4, 5]);
  expect(c.lastSeq('trace/m1')).toBe(5);
});

test('gapBefore reports the missed span between last-seen and first live', () => {
  const c = new TraceCache(10);
  for (let s = 1; s <= 4; s++) c.append(f(s));
  expect(c.gapBefore('trace/m1', 9)).toEqual({ from: 5, to: 8, count: 4 });
  expect(c.gapBefore('trace/m1', 5)).toBeNull();
});

test('rangeFromCache returns cached frames in a span', () => {
  const c = new TraceCache(10);
  for (let s = 1; s <= 6; s++) c.append(f(s));
  expect(c.rangeFromCache('trace/m1', 2, 4).map((x) => x.seq)).toEqual([2, 3, 4]);
});

test('gap-fill frames (lower seq than already-cached live frames) are inserted in order, not appended', () => {
  const c = new TraceCache(10);
  for (const s of [1, 2, 5, 6]) c.append(f(s));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 5, 6]);

  c.append(f(4));
  c.append(f(3));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6]);

  // Backfill must not reduce the highest sequence observed.
  expect(c.lastSeq('trace/m1')).toBe(6);

  c.append(f(3));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6]);
});

test('a backfill no longer evicts the records it just fetched', () => {
  const c = new TraceCache(8);
  for (let s = 20; s <= 27; s++) c.append(f(s));

  // In a full cache, older backfill records are inserted at the front and immediately
  // evicted. Without a reservation, an oldest-first fetch would transfer the span
  // without retaining any of it.
  for (let s = 1; s <= 8; s++) c.append(f(s));
  expect(c.has('trace/m1', 1)).toBe(false);
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([20, 21, 22, 23, 24, 25, 26, 27]);

  const r = new TraceCache(8);
  for (let s = 20; s <= 27; s++) r.append(f(s));
  r.reserve('trace/m1', 8);
  for (let s = 1; s <= 8; s++) r.append(f(s));
  expect(r.has('trace/m1', 1)).toBe(true);
  expect(r.frames('trace/m1').map((x) => x.seq))
    .toEqual([1, 2, 3, 4, 5, 6, 7, 8, 20, 21, 22, 23, 24, 25, 26, 27]);
  expect(r.lastSeq('trace/m1')).toBe(27);
});

test('a second reserve before the records arrive does not raise the ceiling again', () => {
  const c = new TraceCache(8);
  for (let s = 20; s <= 27; s++) c.append(f(s));

  // A repeated tap before backfill arrives must request the same capacity: held records
  // plus incoming records. Adding capacity on every tap would allow unbounded growth.
  c.reserve('trace/m1', 8);
  c.reserve('trace/m1', 8);

  for (let s = 1; s <= 8; s++) c.append(f(s));
  for (let s = 28; s <= 43; s++) c.append(f(s));
  expect(c.frames('trace/m1').length).toBe(16);
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual(
    [28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43],
  );
});

test('reserving room on one channel leaves every other channel bounded', () => {
  const c = new TraceCache(4);
  c.reserve('trace/m1', 100);
  for (let s = 1; s <= 8; s++) { c.append(f(s, 'trace/m1')); c.append(f(s, 'trace/m2')); }
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
  expect(c.frames('trace/m2').map((x) => x.seq)).toEqual([5, 6, 7, 8]);
});

test('gap-fill insertion respects eviction: over-capacity evicts the lowest seq, not the newest', () => {
  const c = new TraceCache(4);
  for (const s of [1, 2, 5, 6]) c.append(f(s));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 5, 6]);
  // Over-capacity backfill must evict the lowest sequences so recent records remain
  // available.
  c.append(f(3));
  c.append(f(4));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([3, 4, 5, 6]);
});

// Return evicted records so the caller can update the gap marker.
test('an append hands back exactly what it pushed off the front', () => {
  const c = new TraceCache(3);
  expect(c.append(f(1))).toEqual([]);
  c.append(f(2)); c.append(f(3));
  expect(c.append(f(4)).map((x) => x.seq)).toEqual([1]);
  expect(c.append(f(4))).toEqual([]);
  c.reserve('trace/m1', 0);
  expect(c.append(f(5)).map((x) => x.seq)).toEqual([2]);
});
