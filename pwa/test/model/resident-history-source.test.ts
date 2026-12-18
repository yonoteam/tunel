import { expect, test, vi } from 'vitest';
import { ResidentHistorySource } from '../../src/model/resident-history-source.js';
import { historyStatus } from '../../src/model/history.js';
import type { HistoryPage } from '../../src/connection/conn.js';
import type { Frame } from '../../src/wire.js';

const channel = 'trace/m1';
const older = { direction: 'older', at: 240 } as const;

test.each([true, false])('an empty probe confirms the floor only with correlation (%s)', async (correlated) => {
  const page = { kind: 'page', correlated, frames: [] } satisfies HistoryPage;
  const readHistoryPage = vi.fn().mockResolvedValue(page);
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 3, newest: 400 }));
  const signal = new AbortController().signal;

  const reply = await source.read(older, signal);
  expect(readHistoryPage.mock.calls).toEqual([[channel, 140, 240, 0, signal], [channel, 3, 240, 0, signal]]);
  const opening = { demand: null, newest: true, floor: false };
  const state = reply.kind === 'edge' && reply.edge === 'floor' ? { ...opening, floor: true } : opening;
  expect(historyStatus(state)).toBe(correlated ? 'Start of available history.' : null);
});

test('older servers can reach the floor by draining nonempty records to the opening bound', async () => {
  const record: Frame = {
    v: 2, channel, seq: 239, ts: 239, type: 'trace', content_type: 'application/json', body: { text: 'first' },
  };
  const readHistoryPage = vi.fn().mockResolvedValue({ kind: 'page', correlated: false, frames: [record], last: record });
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 239, newest: 400 }));
  const signal = new AbortController().signal;
  await expect(source.read(older, signal)).resolves.toEqual({ kind: 'edge', edge: 'floor', records: [record] });
  expect(readHistoryPage.mock.calls).toEqual([[channel, 239, 240, 0, signal]]);
});

test('an empty narrow interval leaves the floor open when the whole remaining range still has records', async () => {
  const record: Frame = {
    v: 2, channel, seq: 100, ts: 100, type: 'trace', content_type: 'application/json', body: { text: 'still stored' },
  };
  const readHistoryPage = vi.fn()
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: [] } satisfies HistoryPage)
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: [record], last: record } satisfies HistoryPage);
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 3, newest: 400 }));
  const signal = new AbortController().signal;

  await expect(source.read(older, signal)).resolves.toEqual({ kind: 'page', next: 140, records: [] });
  expect(readHistoryPage.mock.calls).toEqual([[channel, 140, 240, 0, signal], [channel, 3, 240, 0, signal]]);
});

test('a newer read advances through bounded intervals before confirming the newest edge', async () => {
  const trace = (seq: number): Frame => ({
    v: 2, channel, seq, ts: seq, type: 'trace', content_type: 'application/json', body: { text: `row ${seq}` },
  });
  const first = Array.from({ length: 100 }, (_, index) => trace(100 + index));
  const last = [trace(200), trace(201)];
  const readHistoryPage = vi.fn()
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: first, last: first[99]! } satisfies HistoryPage)
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: last, last: last[1]! } satisfies HistoryPage);
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 3, newest: 201 }));
  const signal = new AbortController().signal;

  const page = await source.read({ direction: 'newer', at: 100 }, signal);
  expect(page).toEqual({ kind: 'page', next: 200, records: first });
  const reply = await source.read({ direction: 'newer', at: 200 }, signal);
  expect(reply).toEqual({ kind: 'edge', edge: 'newest', records: last });
  expect(readHistoryPage.mock.calls).toEqual([[channel, 100, 200, 0, signal], [channel, 200, 202, 0, signal]]);
});

test.each([true, false])('newer repair crosses an empty evicted interval only with a tagged reply (%s)', async (correlated) => {
  const recovered: Frame = {
    v: 2, channel, seq: 205, ts: 205, type: 'trace', content_type: 'application/json', body: { text: 'still stored' },
  };
  const readHistoryPage = vi.fn()
    .mockResolvedValueOnce({ kind: 'page', correlated, frames: [] } satisfies HistoryPage)
    .mockResolvedValueOnce({ kind: 'page', correlated, frames: [recovered], last: recovered } satisfies HistoryPage);
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 3, newest: 205 }));
  const signal = new AbortController().signal;
  const ask = { direction: 'newer', at: 100 } as const;

  const page = await source.read(ask, signal);
  if (!correlated) {
    expect(page).toEqual({ kind: 'failed', reason: 'nonadvancing' });
    return;
  }
  expect(page).toEqual({ kind: 'page', next: 200, records: [] });
  await expect(source.read({ ...ask, at: 200 }, signal))
    .resolves.toEqual({ kind: 'edge', edge: 'newest', records: [recovered] });
  expect(readHistoryPage.mock.calls).toEqual([[channel, 100, 200, 0, signal], [channel, 200, 206, 0, signal]]);
});

test('forward repair asks only for the hole before reading held live records', async () => {
  const trace = (seq: number): Frame => ({
    v: 2, channel, seq, ts: seq, type: 'trace', content_type: 'application/json', body: { text: `row ${seq}` },
  });
  const held = [trace(108), trace(109), trace(111)];
  const readHistoryPage = vi.fn()
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: [] } satisfies HistoryPage)
    .mockResolvedValueOnce({ kind: 'page', correlated: true, frames: [trace(110)], last: trace(110) } satisfies HistoryPage);
  const source = new ResidentHistorySource({ readHistoryPage }, channel, () => ({ floor: 104, newest: 111 }), () => held);
  const signal = new AbortController().signal;
  const ask = { direction: 'newer', at: 100 } as const;

  await expect(source.read(ask, signal)).resolves.toEqual({ kind: 'page', next: 104, records: [] });
  await expect(source.read({ ...ask, at: 104 }, signal))
    .resolves.toEqual({ kind: 'page', next: 108, records: [] });
  await expect(source.read({ ...ask, at: 108 }, signal))
    .resolves.toEqual({ kind: 'page', next: 110, records: held.slice(0, 2) });
  await expect(source.read({ ...ask, at: 110 }, signal))
    .resolves.toEqual({ kind: 'page', next: 111, records: [trace(110)] });
  await expect(source.read({ ...ask, at: 111 }, signal))
    .resolves.toEqual({ kind: 'edge', edge: 'newest', records: [held[2]] });
  expect(readHistoryPage.mock.calls).toEqual([[channel, 104, 108, 0, signal], [channel, 110, 111, 0, signal]]);
});
