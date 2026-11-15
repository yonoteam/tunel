import { afterEach, expect, test, vi } from 'vitest';
import { PROTO_V, type Frame } from '../src/wire.js';
import { pairedConn, readReader, serverSend } from './helpers/conn-fixture.js';
import { apply, initialState } from '../src/model/app-model.js';

afterEach(() => vi.useRealTimers());

function answer(body: unknown): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: 1,
    type: 'finished_children_answer', content_type: 'application/json', body,
  };
}

test('an_unanswered_walk_returns_to_tap_to_list_them', () => {
  vi.useFakeTimers();
  const { conn, events, sent, feed, serverSession } = pairedConn({ finishedAnswerTimeoutMs: 41 });
  const frames = readReader(sent, serverSession, 'finished_children');
  const nonce = conn.sendFinishedChildrenList('root');
  expect(nonce).not.toBeNull();
  expect(frames()[0]).toMatchObject({
    type: 'finished_children', body: { model_id: 'root', nonce },
  });
  vi.advanceTimersByTime(40);
  expect(events.some((event) => event.kind === 'finished-children-unanswered')).toBe(false);
  vi.advanceTimersByTime(1);
  expect(events).toContainEqual({ kind: 'finished-children-unanswered', nonce });
  const model = events.reduce((state, event) => apply(state, event).state, initialState);
  expect(model.finished.requests.size).toBe(0);
  expect(model.finished.walks.get('root')).toMatchObject({ phase: 'idle' });
  serverSend(feed, serverSession, { op: 'frame', frame: answer({
    nonce, finished_generation: 'g1', rows: [], total: 0,
  }) });
  expect(events.some((event) => event.kind === 'finished-children')).toBe(false);
  conn.dispose();
});

test('list_and_ids_answers_are_correlated_before_the_direct_frame_path', () => {
  const { conn, events, sent, feed, serverSession, cache } = pairedConn();
  const frames = readReader(sent, serverSession, 'finished_children');
  const listNonce = conn.sendFinishedChildrenList('child', 'root', '7:before')!;
  expect(frames()[0]?.body).toEqual({ model_id: 'child', nonce: listNonce, after: '7:before' });
  serverSend(feed, serverSession, { op: 'frame', frame: answer({
    nonce: listNonce, finished_generation: 'g1', rows: [], total: 0,
  }) });
  expect(events.at(-1)).toEqual({ kind: 'finished-children', answer: {
    nonce: listNonce, finished_generation: 'g1', rows: [], total: 0,
  } });

  const idsNonce = conn.sendFinishedChildrenIds('root', ['a', 'b'])!;
  expect(frames()[1]?.body).toEqual({ nonce: idsNonce, ids: ['a', 'b'] });
  serverSend(feed, serverSession, { op: 'frame', frame: answer({
    nonce: idsNonce, finished_generation: 'g1', entries: [
      { id: 'a', absent: true }, { id: 'b', retry: true },
    ],
  }) });
  expect(events.at(-1)).toMatchObject({ kind: 'finished-children', answer: { nonce: idsNonce } });
  expect(cache.frames('control')).toEqual([]);
  conn.dispose();
});

test('a_throwing_finished_send_retires_the_started_nonce_and_its_timer', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn({ finishedAnswerTimeoutMs: 17 });
  const internals = conn as unknown as { transport: { send(): void } };
  internals.transport.send = () => { throw new Error('link failed during send'); };
  expect(conn.sendFinishedChildrenList('root')).toBeNull();
  expect(events.slice(-2).map((event) => event.kind)).toEqual([
    'finished-children-started', 'finished-children-unanswered',
  ]);
  const model = events.reduce((state, event) => apply(state, event).state, initialState);
  expect(model.finished.requests.size).toBe(0);
  const before = events.length;
  vi.advanceTimersByTime(17);
  expect(events).toHaveLength(before);
  conn.dispose();
});
