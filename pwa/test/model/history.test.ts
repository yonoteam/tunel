import { expect, test } from 'vitest';
import {
  advanceHistory, historyBatch, historyEdge, historyStatus, trimHistoryWindow,
  type HistoryControl, type HistoryRow,
} from '../../src/model/history.js';

const row = (n: number): HistoryRow => ({ key: String(n), record: String(n), sources: [String(n)] });

test('an older batch counts novel rows and keeps the final record and surplus intact', () => {
  const old = [{ ...row(200), logicalId: 'message' }];
  const folded = { ...old[0]!, key: 'moved', sources: ['200', 'earlier'] };
  const rows = Array.from({ length: 130 }, (_, i) => row(i));
  rows[30] = { ...rows[30]!, record: 'split' };
  rows[29] = { ...rows[29]!, record: 'split' };
  const batch = historyBatch(old, [folded, ...rows], 'older');
  expect(batch.added).toBe(101);
  expect(batch.surplus.map((r) => r.key)).toEqual(rows.slice(0, 29).map((r) => r.key));
  expect(batch.rows[0]?.key).toBe('200');
});

test('both directions trim the opposite end while retaining protected and oversized records', () => {
  const rows = Array.from({ length: 5 }, (_, i) => row(i));
  expect(trimHistoryWindow(rows, 'older', new Set(['4']), 3).map((r) => r.key)).toEqual(['0', '1', '4']);
  expect(trimHistoryWindow(rows, 'newer', new Set(), 3).map((r) => r.key)).toEqual(['2', '3', '4']);
  expect(trimHistoryWindow(rows.map((r) => ({ ...r, record: 'one' })), 'older', new Set(), 3)).toHaveLength(5);
});

test('zero geometry is inert and a scrollable opening at newest requires upward intent', () => {
  expect(historyEdge({ viewport: 0, height: 0, drawnRows: 0, first: -1, last: -1 }, null, true)).toBeNull();
  expect(historyEdge({ viewport: 100, height: 40, drawnRows: 0, first: -1, last: -1 }, null, true)).toBe('older');
  expect(historyEdge({ viewport: 100, height: 150, drawnRows: 9, first: 2, last: 8 }, null, true)).toBeNull();
  expect(historyEdge({ viewport: 100, height: 150, drawnRows: 9, first: 2, last: 8 }, 'older', false)).toBe('older');
  expect(historyEdge({ viewport: 100, height: 400, drawnRows: 9, first: 5, last: 8 }, 'newer', false)).toBe('newer');
});

test('row thirds use inclusive outer indices and exclude the middle', () => {
  const edge = (first: number, last: number, intent: 'older' | 'newer', drawnRows = 300) =>
    historyEdge({ viewport: 100, height: 3000, drawnRows, first, last }, intent, false);
  expect(edge(99, 110, 'older')).toBe('older');
  expect(edge(100, 110, 'older')).toBeNull();
  expect(edge(180, 199, 'newer')).toBeNull();
  expect(edge(180, 200, 'newer')).toBe('newer');
  expect(edge(100, 200, 'older', 302)).toBeNull();
  expect(edge(180, 201, 'newer', 302)).toBeNull();
  expect(edge(0, 0, 'older', 1)).toBe('older');
  expect(edge(0, 0, 'newer', 1)).toBe('newer');
  expect(edge(0, 0, 'newer', 2)).toBeNull();
  expect(edge(1, 1, 'newer', 2)).toBe('newer');
  expect(edge(99, 110, 'newer')).toBeNull();
});

test('failed earlier loads wait for two retry tickets and then fresh reader intent', () => {
  let state: HistoryControl = { demand: null, floor: false, newest: true };
  const act = (event: Parameters<typeof advanceHistory>[1]) => {
    const next = advanceHistory(state, event);
    state = next.state;
    return next.effects;
  };
  expect(act({ kind: 'approach', direction: 'older', rearm: true })).toEqual([{ kind: 'read', direction: 'older' }]);
  expect(historyStatus(state)).toBe('Loading earlier messages.');
  for (const delay of [5_000, 30_000]) {
    expect(act({ kind: 'failed' })).toEqual([{ kind: 'schedule', delay }]);
    expect(act({ kind: 'retry-due' })).toEqual([{ kind: 'read', direction: 'older' }]);
  }
  expect(act({ kind: 'failed' })).toEqual([]);
  expect(historyStatus(state)).toBeNull();
  expect(act({ kind: 'approach', direction: 'older', rearm: false })).toEqual([]);
  expect(act({ kind: 'approach', direction: 'older', rearm: true })).toEqual([{ kind: 'read', direction: 'older' }]);
  expect(historyStatus({ ...state, demand: null, floor: true })).toBe('Start of available history.');
});

test.each(['floor', 'newest'] as const)('an evicted %s edge loads toward it again', (edge) => {
  const direction = edge === 'floor' ? 'older' : 'newer';
  const approach = { kind: 'approach', direction, rearm: true } as const;
  const initial: HistoryControl = { demand: null, floor: true, newest: true };
  expect(advanceHistory(initial, approach).effects).toEqual([]);
  const evicted = { ...initial, [edge]: false };
  expect(advanceHistory(evicted, approach).effects).toEqual([{ kind: 'read', direction }]);
});
