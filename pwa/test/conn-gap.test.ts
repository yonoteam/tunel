import { test, expect } from 'vitest';
import { nextAsk, advance, boundedAsk } from '../src/conn-gap.js';

// A gap the marker is offering and nobody has tapped: known, not being walked.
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

// Asking is the only thing that starts a walk, and a reply is only this walk's
// next page while one is in flight. Both branches of the ask therefore say so,
// or a tap on "Load a hundred more" would produce a gap the reply to its own
// request is then ignored against.
test('a bounded ask marks the gap as walking', () => {
  expect(boundedAsk(gap, 100).walking).toBe(true);
  expect(boundedAsk(gap).walking).toBe(true);
});

test('a page ending inside a record resumes at the next part, not the next sequence', () => {
  // The last frame delivered was part 1 of 3 at seq 500: the record is not
  // finished, so the walk must come back for part 2 of the same sequence.
  const frames = [{ channel: 'trace/m1', seq: 500, part: 1, parts: 3, body: {} }] as never;
  const r = advance({ from: 400, to: 900, fromPart: 0, walking: true }, frames);
  expect(r.gap).toEqual({ from: 500, to: 900, fromPart: 2, walking: true });
});

// The piece-resume branch above is the walk continuing, so the successor it
// returns is still in flight. A branch that rebuilt the gap without the flag
// would leave the rest of a split record permanently unfetchable: the walk
// asks for the next piece and then ignores the reply.
test('the piece-resume branch keeps the walk flag', () => {
  const frames = [{ channel: 'trace/m1', seq: 12, part: 0, parts: 3, body: {} }] as never;
  const r = advance({ from: 10, to: 20, fromPart: 0, walking: true }, frames);
  expect(r.gap?.walking).toBe(true);
});

// An unbounded walk announces its successor span on every page. That span is
// still being walked, and a successor announced as idle would stop the walk
// dead after one server page — 512 frames or 48KB, whichever comes first.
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
  // Not a client-side page: the server decides how much comes back. The `+1`
  // is what makes the last frame of a gap reachable at all.
  expect(nextAsk({ from: 500, to: 900, fromPart: 2, walking: true }))
    .toEqual({ from: 500, to: 901, fromPart: 2 });
});

test('a bounded ask over a gap that already left something behind re-decides the whole remainder', () => {
  // When the base moves, `fromPart` is zeroed, because the resumed part
  // belonged to the record the previous ask stopped inside.
  const g = boundedAsk({ from: 400, to: 500, fromPart: 3, walking: false, rest: { from: 1, to: 399 } }, 50);
  expect(g.fromPart).toBe(0);
});
