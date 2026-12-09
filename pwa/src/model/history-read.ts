import {
  HISTORY_BATCH_ROWS, historyBatch,
  type HistoryAsk, type HistoryRow, type HistorySource,
} from './history.js';

interface BatchRead<C, R, Row extends HistoryRow> {
  source: HistorySource<C, R>;
  ask: HistoryAsk<C>;
  signal: AbortSignal;
  retained: readonly R[];
  previous: readonly Row[];
  project(records: readonly R[]): Row[];
  keep?(record: R): boolean;
}

export async function readHistoryBatch<C, R, Row extends HistoryRow>(input: BatchRead<C, R, Row>) {
  const { source, ask, signal, previous, project, keep } = input;
  let records = [...input.retained];
  let at = ask.at;
  const cut = (current: readonly R[]) => historyBatch(previous, project(current), ask.direction);
  let batch = cut(records);
  while (batch.added < HISTORY_BATCH_ROWS) {
    if (signal.aborted) return { kind: 'cancelled' } as const;
    const reply = await source.read({ ...ask, at }, signal);
    if (signal.aborted) return { kind: 'cancelled' } as const;
    if (reply.kind === 'failed') return reply;
    const incoming = keep ? reply.records.filter(keep) : reply.records;
    records = ask.direction === 'older' ? [...incoming, ...records] : [...records, ...incoming];
    batch = cut(records);
    if (reply.kind === 'edge') return { kind: 'batch', batch, records, edge: reply.edge, at } as const;
    at = reply.next;
  }
  return { kind: 'batch', batch, records, edge: undefined, at } as const;
}
