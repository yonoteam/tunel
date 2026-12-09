import { expect, test, vi } from 'vitest';
import { readHistoryBatch } from '../../src/model/history-read.js';
import type { HistoryReply, HistoryRow } from '../../src/model/history.js';

type Record = { id: string; hidden?: boolean };
const project = (records: readonly Record[]): HistoryRow[] => records.filter((r) => !r.hidden)
  .map(({ id }) => ({ key: id, sources: [id], record: id }));
const setup = (replies: HistoryReply<number, Record>[], signal = new AbortController().signal) => {
  const read = vi.fn(async () => replies.shift()!);
  const run = () => readHistoryBatch({
    source: { read }, ask: { direction: 'older', at: 9 }, signal,
    retained: [{ id: 'existing' }], previous: project([{ id: 'existing' }]), project, keep: (r) => !r.hidden,
  });
  return { read, run };
};

test('advancing hidden pages reach a short final batch without retaining their bodies', async () => {
  const { run, read } = setup([
    { kind: 'page', next: 5, records: [{ id: 'hidden', hidden: true }] },
    { kind: 'page', next: 2, records: [] },
    { kind: 'edge', edge: 'floor', records: [{ id: 'older' }] },
  ]);
  const result = await run();
  expect(read.mock.calls.map((call: unknown[]) => (call[0] as { at: number }).at)).toEqual([9, 5, 2]);
  expect(result).toMatchObject({ kind: 'batch', edge: 'floor', batch: { added: 1 },
    records: [{ id: 'older' }, { id: 'existing' }] });
});

test('a late read after route cancellation cannot become a batch', async () => {
  const controller = new AbortController();
  const { run } = setup([{ kind: 'edge', edge: 'floor', records: [{ id: 'older' }] }], controller.signal);
  const pending = run();
  controller.abort();
  expect(await pending).toEqual({ kind: 'cancelled' });
});
