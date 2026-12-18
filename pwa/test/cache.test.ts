import { test, expect } from 'vitest';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { LEGACY_UNJOINED_TEXT } from '../src/connection/conn-rejoin.js';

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

  expect(c.lastSeq('trace/m1')).toBe(6);

  c.append(f(3));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([1, 2, 3, 4, 5, 6]);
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

test('a repeated sequence is not appended twice and pushes nothing off the front', () => {
  const c = new TraceCache(3);
  for (const s of [2, 3, 4, 4]) c.append(f(s));
  expect(c.frames('trace/m1').map((x) => x.seq)).toEqual([2, 3, 4]);
});

const legacyMarker = {
  text: LEGACY_UNJOINED_TEXT,
  omitted_bytes: 7,
};

test.each([{ unjoined: true, omitted_bytes: 7 }, legacyMarker])(
  'replacement repairs only its cached marker and leaves append unchanged: %j', async (body) => {
    const c = new TraceCache(3);
    const marker = { ...f(2), body };
    const other = f(2, 'trace/m2');
    c.append(f(1)); c.append(marker); c.append(f(3)); c.append(other);
    const recovered = f(2);
    c.append(recovered);
    expect(c.frames('trace/m1')[1]).toBe(marker);

    await c.replace('trace/m1', 2, recovered);
    expect(c.frames('trace/m1')).toEqual([f(1), recovered, f(3)]);
    expect(c.frames('trace/m1')[1]).toBe(recovered);
    expect(c.frames('trace/m2')).toEqual([other]);
    expect(c.lastSeq('trace/m1')).toBe(3);
    c.append(f(4));
    expect(c.frames('trace/m1').map((frame) => frame.seq)).toEqual([2, 3, 4]);
  },
);

test('replacement rejects unrelated bodies, mismatched identities and absent targets', async () => {
  const c = new TraceCache(20);
  const bodies = [
    { n: 1 }, { omitted_bytes: 7 }, { text: `${legacyMarker.text}!`, omitted_bytes: 7 },
    { text: legacyMarker.text }, { text: legacyMarker.text, omitted_bytes: '7' },
    { unjoined: false, omitted_bytes: 7 },
  ];
  for (const [i, body] of bodies.entries()) {
    const held = { ...f(i + 1), body };
    c.append(held);
    await c.replace(held.channel, held.seq, f(held.seq));
    expect(c.frames(held.channel)[i]).toBe(held);
  }
  const marker = { ...f(10), body: { unjoined: true, omitted_bytes: 7 } };
  c.append(marker);
  await c.replace('trace/m1', 10, f(11));
  await c.replace('trace/m1', 10, f(10, 'trace/m2'));
  await c.replace('trace/m1', 12, f(12));
  await c.replace('trace/missing', 10, f(10, 'trace/missing'));
  expect(c.frames('trace/m1').at(-1)).toBe(marker);
  expect(c.frames('trace/m1')).toHaveLength(bodies.length + 1);
  expect(c.frames('trace/missing')).toEqual([]);
  expect(c.lastSeq('trace/m1')).toBe(10);
});
