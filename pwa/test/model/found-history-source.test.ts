import { expect, test, vi } from 'vitest';
import { FoundHistorySource } from '../../src/model/found-history-source.js';
import type { FoundTranscript } from '../../src/model/types.js';

const page = (from: number, end: number): FoundTranscript => ({ model_id: 'found/owner/id', from, end, size: 100, records: [] });

test('older byte reads wait for follow and accept only the range nonce', async () => {
  let busy = true;
  const send = vi.fn(() => 'range');
  const source = new FoundHistorySource(send, () => busy);
  const result = source.read({ direction: 'older', at: 20 }, new AbortController().signal);
  expect(send).not.toHaveBeenCalled();
  expect(source.answer({ foundId: 'owner', cursor: 'after', nonce: 'follow', page: page(20, 25) })).toBe(false);
  busy = false;
  source.ready();
  expect(send).toHaveBeenCalledWith('before', { before: 20 });
  expect(source.answer({ foundId: 'owner', cursor: 'before', nonce: 'range', page: page(0, 20) })).toBe(true);
  expect(await result).toEqual({ kind: 'edge', edge: 'floor', records: [page(0, 20)] });
});

test('downward reads advance from the retained byte frontier and only an empty continuation confirms newest', async () => {
  const send = vi.fn(() => 'down');
  const source = new FoundHistorySource(send, () => false);
  const read = (at: number) => source.read({ direction: 'newer', at }, new AbortController().signal);
  const more = read(30);
  expect(send).toHaveBeenLastCalledWith('after', { after: 30 });
  source.answer({ foundId: 'owner', cursor: 'after', nonce: 'down', page: page(30, 45) });
  expect(await more).toEqual({ kind: 'page', next: 45, records: [page(30, 45)] });
  const end = read(45);
  source.answer({ foundId: 'owner', cursor: 'after', nonce: 'down', page: page(45, 45) });
  expect(await end).toEqual({ kind: 'edge', edge: 'newest', records: [] });
});

test('a nonadvancing older reply fails and an aborted read releases the local waiter', async () => {
  const source = new FoundHistorySource(() => 'n', () => false);
  const abort = new AbortController();
  const read = () => source.read({ direction: 'older', at: 12 }, abort.signal);
  const held = read();
  source.answer({ foundId: 'owner', cursor: 'before', nonce: 'n', page: page(12, 12) });
  expect(await held).toEqual({ kind: 'failed', reason: 'nonadvancing' });
  const cancelled = read();
  abort.abort();
  expect(await cancelled).toEqual({ kind: 'failed', reason: 'unanswered' });
});
