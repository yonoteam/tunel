import { expect, test } from 'vitest';
import { historySpacerAdjustment } from '../../src/views/history-spacer.js';

test('measured prefix insertion and eviction exchange exact fractional reserve with no write', () => {
  expect(historySpacerAdjustment(50_000, 24_500.75, true, false))
    .toEqual({ reserve: 25_499.25, correction: 0 });
  expect(historySpacerAdjustment(25_499.25, -24_500.75, true, false))
    .toEqual({ reserve: 50_000, correction: 0 });
});

test('exhaustion waits for settlement, then even an oversized batch can be drawn', () => {
  expect(historySpacerAdjustment(10_000, 51_000, true, false)).toBeNull();
  expect(historySpacerAdjustment(10_000, 51_000, true, true))
    .toEqual({ reserve: 50_000, correction: 91_000 });
});

test('a remaining reserve is removed at confirmed floor after settling', () => {
  expect(historySpacerAdjustment(30_000, 18_000, false, false))
    .toEqual({ reserve: 12_000, correction: 0 });
  expect(historySpacerAdjustment(12_000, 0, false, true))
    .toEqual({ reserve: 0, correction: -12_000 });
});

test('unknown or floor bounds do not allocate a reserve at opening', () => {
  expect(historySpacerAdjustment(0, 0, false, true))
    .toEqual({ reserve: 0, correction: 0 });
  expect(historySpacerAdjustment(0, 0, true, true))
    .toEqual({ reserve: 50_000, correction: 50_000 });
});
