import { test, expect } from 'vitest';
import { nextAsk, advance, boundedAsk } from '../src/conn-gap.js';

const gap = { from: 1, to: 900, fromPart: 0, walking: false };

test('a bounded ask takes the newest page and leaves the rest behind', () => {
  const g = boundedAsk(gap, 100);
  expect(g.from).toBe(801);
  expect(g.to).toBe(900);
  expect(g.rest).toEqual({ from: 1, to: 800 });
});

test('an unbounded ask covers the whole span and leaves nothing behind', () => {
  const g = boundedAsk(gap, undefined);
  expect(g).toEqual({ from: 1, to: 900, fromPart: 0, walking: true });
  expect(g.rest).toBeUndefined();
});

// Both bounded and unbounded requests must set `walking`. Replies are applied only to
// an active fetch, so omitting the flag would cause a request's own answer to be
// ignored.
test('a bounded ask marks the gap as walking', () => {
  expect(boundedAsk(gap, 100).walking).toBe(true);
  expect(boundedAsk(gap).walking).toBe(true);
});

test('a page ending inside a record resumes at the next part, not the next sequence', () => {
  // Part 1 of 3 is incomplete. Resume at part 2 of the same sequence rather than
  // skipping to the next record.
  const frames = [{ channel: 'trace/m1', seq: 500, part: 1, parts: 3, body: {} }] as never;
  const r = advance({ from: 400, to: 900, fromPart: 0, walking: true }, frames);
  expect(r.gap).toEqual({ from: 500, to: 900, fromPart: 2, walking: true });
});

// Keep `walking` when resuming a split record. Otherwise the next part would be
// requested but its reply ignored, leaving the record incomplete.
test('the piece-resume branch keeps the walk flag', () => {
  const frames = [{ channel: 'trace/m1', seq: 12, part: 0, parts: 3, body: {} }] as never;
  const r = advance({ from: 10, to: 20, fromPart: 0, walking: true }, frames);
  expect(r.gap?.walking).toBe(true);
});

// An unbounded fetch remains active when announcing its next span. Marking it idle
// would stop after one server page. The first limit reached, `MAX_HISTORY_FRAMES` or
// `MAX_HISTORY_BYTES` in `crates/tunel-cp/src/daemon/mod.rs`, bounds each page.
test('an unbounded walk keeps the flag on the span it announces', () => {
  const frames = [{ channel: 'trace/m1', seq: 500, body: {} }] as never;
  const r = advance({ from: 400, to: 900, fromPart: 0, walking: true }, frames);
  expect(r.announce).toBe(true);
  expect(r.gap?.walking).toBe(true);
});

test('a drained span with nothing held back closes the gap', () => {
  const frames = [{ channel: 'trace/m1', seq: 900, body: {} }] as never;
  expect(advance({ from: 900, to: 900, fromPart: 0, walking: true }, frames).gap).toBeNull();
});

test('a drained bounded span re-announces what it left behind', () => {
  const frames = [{ channel: 'trace/m1', seq: 900, body: {} }] as never;
  const r = advance({ from: 900, to: 900, fromPart: 0, walking: true, rest: { from: 1, to: 800 } }, frames);
  expect(r.gap).toBeNull();
  expect(r.rest).toEqual({ from: 1, to: 800 });
});

test('an ask covers the whole remaining span, half-open, from the cursor', () => {
  // The server chooses page size. Add one to the inclusive gap end to request its last
  // frame through the half-open wire range.
  expect(nextAsk({ from: 500, to: 900, fromPart: 2, walking: true }))
    .toEqual({ from: 500, to: 901, fromPart: 2 });
});

test('a bounded ask over a gap that already left something behind re-decides the whole remainder', () => {
  // Reset `fromPart` when the base sequence changes because the old part cursor belongs
  // to a different record.
  const g = boundedAsk({ from: 400, to: 500, fromPart: 3, walking: false, rest: { from: 1, to: 399 } }, 50);
  expect(g.fromPart).toBe(0);
});
