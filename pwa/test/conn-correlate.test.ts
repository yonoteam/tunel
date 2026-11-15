import { afterEach, test, expect, vi } from 'vitest';
import { correlate, PendingRequests } from '../src/conn-correlate.js';

afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });

test('arm and take settle one value, cancel its injected timer and reject replay', () => {
  vi.useFakeTimers();
  const expired = vi.fn();
  const pending = new PendingRequests<string, string>();
  const timer = setTimeout(() => expired(), 100);
  pending.arm('a', 'first', timer);
  expect(pending.has('a')).toBe(true);
  expect(pending.take('wrong')).toBeUndefined();
  expect(pending.take('a')).toBe('first');
  expect(pending.has('a')).toBe(false);
  expect(pending.take('a')).toBeUndefined();
  expect(vi.getTimerCount()).toBe(0);
  vi.runAllTimers();
  expect(expired).not.toHaveBeenCalled();
});

test('a rejected predicate keeps the entry and its timer alive', () => {
  vi.useFakeTimers();
  const expired = vi.fn();
  const pending = new PendingRequests<string, number>();
  pending.arm('a', 3, setTimeout(() => expired(), 100));
  expect(pending.take('a', (value) => value === 4)).toBeUndefined();
  expect(pending.has('a')).toBe(true);
  expect(vi.getTimerCount()).toBe(1);
  vi.runAllTimers();
  expect(expired).toHaveBeenCalledOnce();
  expect(pending.take('a', (value) => value === 3)).toBe(3);
});

test('duplicate arm throws and cancels only the rejected injected timer', () => {
  vi.useFakeTimers();
  const pending = new PendingRequests<string, string>();
  const first = setTimeout(() => {}, 100);
  const second = setTimeout(() => {}, 100);
  pending.arm('a', 'first', first);
  expect(() => pending.arm('a', 'second', second)).toThrow();
  expect([...pending.entries()]).toEqual([['a', 'first']]);
  expect(vi.getTimerCount()).toBe(1);
  expect(pending.cancel('a')).toBe('first');
  expect(vi.getTimerCount()).toBe(0);
});

test('cancel and cancelAll clear only owned timers and remove their entries', () => {
  vi.useFakeTimers();
  const pending = new PendingRequests<string, number>();
  pending.arm('a', 1, setTimeout(() => {}, 100));
  pending.arm('b', 2, setTimeout(() => {}, 100));
  const unrelated = setTimeout(() => {}, 100);
  expect(pending.cancel('missing')).toBeUndefined();
  expect(pending.cancel('a')).toBe(1);
  expect(pending.cancel('a')).toBeUndefined();
  expect(pending.has('a')).toBe(false);
  expect(pending.has('b')).toBe(true);
  expect(vi.getTimerCount()).toBe(2);
  pending.cancelAll();
  pending.cancelAll();
  expect(pending.has('b')).toBe(false);
  expect([...pending.entries()]).toEqual([]);
  expect(vi.getTimerCount()).toBe(1);
  clearTimeout(unrelated);
});

test('entries yield value pairs without exposing timers or mutable map storage', () => {
  vi.useFakeTimers();
  const pending = new PendingRequests<string, string>();
  pending.arm('a', 'first', setTimeout(() => {}, 100));
  pending.arm('b', 'second', setTimeout(() => {}, 100));
  const entries = [...pending.entries()];
  expect(entries).toEqual([['a', 'first'], ['b', 'second']]);
  expect(entries[0]).toHaveLength(2);
  // A caller may alter its copied pair but cannot alter the owner's key/value.
  (entries[0] as [string, string])[1] = 'changed';
  expect([...pending.entries()]).toEqual([['a', 'first'], ['b', 'second']]);
  pending.cancelAll();
});

test('an ack naming a different request leaves the decision pending', () => {
  const pending = new Map([['n1', { modelId: 'm1', requestId: 'r1' }]]);
  const r = correlate(pending, 'n1', (p) => p.requestId === 'r2');
  expect(r.entry).toBeUndefined();
  expect([...r.pending.keys()]).toEqual(['n1']);   // still outstanding
});

test('an ack retires exactly its own entry and leaves its siblings alone', () => {
  const pending = new Map([['n1', { modelId: 'm1' }], ['n2', { modelId: 'm2' }]]);
  const r = correlate(pending, 'n1');
  expect(r.entry).toEqual({ modelId: 'm1' });
  expect([...r.pending.keys()]).toEqual(['n2']);
});

test('an unknown nonce retires nothing and reports no entry', () => {
  const pending = new Map([['n1', { modelId: 'm1' }]]);
  const r = correlate(pending, 'n9');
  expect(r.entry).toBeUndefined();
  expect([...r.pending.keys()]).toEqual(['n1']);
});

test('correlating does not mutate the map it was given', () => {
  const pending = new Map([['n1', { modelId: 'm1' }]]);
  correlate(pending, 'n1');
  expect(pending.size).toBe(1);
});
