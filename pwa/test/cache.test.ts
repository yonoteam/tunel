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
  for (let s = 1; s <= 4; s++) c.append(f(s)); // last seen = 4
  // reconnect: first live frame observed is seq 9 -> gap is 5..8 (4 events)
  expect(c.gapBefore('trace/m1', 9)).toEqual({ from: 5, to: 8, count: 4 });
  // no gap when the next frame is contiguous
  expect(c.gapBefore('trace/m1', 5)).toBeNull();
});

test('rangeFromCache returns cached frames in a span', () => {
  const c = new TraceCache(10);
  for (let s = 1; s <= 6; s++) c.append(f(s));
  expect(c.rangeFromCache('trace/m1', 2, 4).map((x) => x.seq)).toEqual([2, 3, 4]);
});

test('gap-fill frames (lower seq than already-cached live frames) are inserted in order, not appended', () => {
  const c = new TraceCache(10);
  // Live frames arrive first, with a gap: 1, 2, then 5, 6 (3, 4 missing).
  for (const s of [1, 2, 5, 6]) c.append(f(s));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 5, 6]);

  // Backfill (gap-fill/history) delivers the missing frames out of live order.
  c.append(f(4));
  c.append(f(3));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6]);

  // lastSeq must stay pinned to the highest seq ever seen (unaffected by backfill).
  expect(c.lastSeq('trace/m1')).toBe(6);

  // A duplicate seq (already cached) must not be inserted again.
  c.append(f(3));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6]);
});

test('a backfill no longer evicts the records it just fetched', () => {
  // The ring is full of the newest records, exactly as a session that has been
  // open for a while holds them.
  const c = new TraceCache(8);
  for (let s = 20; s <= 27; s++) c.append(f(s));

  // A backfill walk fetches oldest-first. Each record it inserts at the front
  // puts the ring over capacity and is evicted again immediately, so the whole
  // span crosses the link and nothing older than the ring survives.
  for (let s = 1; s <= 8; s++) c.append(f(s));
  expect(c.has('trace/m1', 1)).toBe(false);
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([20, 21, 22, 23, 24, 25, 26, 27]);

  // Reserving room for what the walk is about to bring back keeps all of it.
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
  for (let s = 20; s <= 27; s++) c.append(f(s)); // ring full

  // The operator taps again while the walk is still running. `reserve` says how
  // much room the channel needs — held plus incoming — so asking twice for the
  // same span asks for the same ceiling, and a channel cannot be grown without
  // limit by tapping.
  c.reserve('trace/m1', 8);
  c.reserve('trace/m1', 8);

  for (let s = 1; s <= 8; s++) c.append(f(s)); // the backfill lands: 16 held
  for (let s = 28; s <= 43; s++) c.append(f(s)); // 16 newer records push it over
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
  // Backfilling 3 and 4 pushes the ring over capacity (4); the two lowest
  // seqs (the oldest) must be evicted from the FRONT, keeping the highest four.
  c.append(f(3));
  c.append(f(4));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([3, 4, 5, 6]);
});

// The caller has to tell the gap marker what was dropped, so the cache says.
test('an append hands back exactly what it pushed off the front', () => {
  const c = new TraceCache(3);
  expect(c.append(f(1))).toEqual([]);
  c.append(f(2)); c.append(f(3));
  expect(c.append(f(4)).map((x) => x.seq)).toEqual([1]);
  expect(c.append(f(4))).toEqual([]);
  c.reserve('trace/m1', 0);
  expect(c.append(f(5)).map((x) => x.seq)).toEqual([2]);
});
