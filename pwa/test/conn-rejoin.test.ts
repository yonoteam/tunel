import { test, expect } from 'vitest';
import { rejoin, type Pieces } from '../src/conn-rejoin.js';
import type { Frame } from '../src/wire.js';

const piece = (seq: number, part: number, parts: number, chunk: string): Frame =>
  ({ channel: 'trace/m1', seq, type: 'record', part, parts, body: { chunk } } as Frame);

test('a whole record passes straight through', () => {
  const f = { channel: 'trace/m1', seq: 1, type: 'record', body: { text: 'hi' } } as Frame;
  const r = rejoin(new Map(), f);
  expect(r.frame).toBe(f);
});

test('pieces are held until the last one arrives, then rejoined in part order', () => {
  let p: Pieces = new Map();
  let out = rejoin(p, piece(7, 1, 2, '"there"}'));
  expect(out.frame).toBeNull();          // held, not emitted
  p = out.pieces;
  out = rejoin(p, piece(7, 0, 2, '{"text":'));
  expect(out.frame?.body).toEqual({ text: 'there' });
  expect(out.frame).not.toHaveProperty('part');
  expect(out.pieces.size).toBe(0);       // buffer released
});

test('a duplicate piece does not count toward completeness', () => {
  let p: Pieces = new Map();
  p = rejoin(p, piece(7, 0, 2, '{"a":1')).pieces;
  const out = rejoin(p, piece(7, 0, 2, '{"a":1'));
  expect(out.frame).toBeNull();
});

test('pieces that cannot be parsed become a note, not a silent drop', () => {
  let p: Pieces = new Map();
  p = rejoin(p, piece(7, 0, 2, 'not')).pieces;
  const out = rejoin(p, piece(7, 1, 2, 'json'));
  expect((out.frame?.body as { text: string }).text)
    .toBe('Part of this message went missing on the way, so it can’t be shown. It is kept in full.');
  expect((out.frame?.body as { omitted_bytes: number }).omitted_bytes).toBe(7);
});
