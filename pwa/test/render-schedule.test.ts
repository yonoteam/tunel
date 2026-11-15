import { test, expect, vi } from 'vitest';
import { coalesceRerender } from '../src/render-schedule.js';

test('many requests inside one scheduling window produce a single render', () => {
  let ticks: (() => void)[] = [];
  const scheduleTick = (cb: () => void) => { ticks.push(cb); };
  let calls = 0;
  const request = coalesceRerender(() => { calls++; }, scheduleTick);

  for (let i = 0; i < 500; i++) request();
  expect(ticks.length).toBe(1);   // only the first request() scheduled a tick
  expect(calls).toBe(0);          // nothing has actually rendered yet

  ticks[0]!();
  expect(calls).toBe(1);          // the whole burst collapsed into one render
});

test('a request after the pending tick fires schedules a fresh one', () => {
  const ticks: (() => void)[] = [];
  const scheduleTick = (cb: () => void) => { ticks.push(cb); };
  let calls = 0;
  const request = coalesceRerender(() => { calls++; }, scheduleTick);

  request();
  ticks[0]!();
  expect(calls).toBe(1);

  request(); // a later, separate burst
  expect(ticks.length).toBe(2);
  ticks[1]!();
  expect(calls).toBe(2);
});

test('a single request still renders promptly with the real default scheduler', () => {
  vi.useFakeTimers();
  let calls = 0;
  const request = coalesceRerender(() => { calls++; });

  request();
  expect(calls).toBe(0); // not synchronous — but...
  vi.runAllTimers();     // ...needs no more than the very next tick
  expect(calls).toBe(1);

  vi.useRealTimers();
});
