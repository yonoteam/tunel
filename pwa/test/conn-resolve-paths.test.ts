import { afterEach, expect, test, vi } from 'vitest';
import { PROTO_V, type Frame } from '../src/wire.js';
import { MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES } from '../src/model/path-links.js';
import { pairedConn, serverSend, readReader, controlRecord } from './helpers/conn-fixture.js';

afterEach(() => { vi.useRealTimers(); });

function answer(body: unknown, seq = 0): Frame {
  return { v: PROTO_V, channel: 'control', seq, ts: 1,
    type: 'resolve_paths_answer', content_type: 'application/json', body };
}

test('the_answer_is_intercepted_before_replay_and_gap_handling', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const frames = readReader(sent, serverSession, 'resolve_paths');
  conn.subscribe('control', 'live');
  serverSend(feed, serverSession, { op: 'frame', frame: controlRecord(5) });
  const gaps = events.filter((e) => e.kind === 'gap');
  expect(conn.sendResolvePaths('a', ['README', 'none'], 'n1')).toBe(true);
  expect(frames()[0]).toMatchObject({
    channel: 'control', model_id: 'a', seq: 0, type: 'resolve_paths',
    body: { model_id: 'a', nonce: 'n1', candidates: ['README', 'none'] },
  });
  const results = [{ path: 'dir/README' }, null];
  serverSend(feed, serverSession, { op: 'frame', frame: answer({ nonce: 'n1', results }) });
  expect(events).toContainEqual({ kind: 'resolve-paths', modelId: 'a', nonce: 'n1', answer: { nonce: 'n1', results } });
  // Intercept even high-sequence, multipart or invalid answers before replay and gap
  // handling, including after the request has retired.
  const before = events.length;
  serverSend(feed, serverSession, { op: 'frame', frame: answer({ nonce: 'retired', busy: true }, 500) });
  serverSend(feed, serverSession, { op: 'frame', frame: { ...answer({}, 700), part: 0, parts: 2 } });
  expect(events.slice(before)).toEqual([]);
  expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
  expect(cache.lastSeq('control')).toBe(5);
  expect(events.filter((e) => e.kind === 'gap')).toEqual(gaps);
  expect(events.some((e) => e.kind === 'frame' && e.frame.type === 'resolve_paths_answer')).toBe(false);
  // Intercept only control answers. A trace record with the same type must remain a
  // trace record.
  serverSend(feed, serverSession, { op: 'frame', frame: { ...answer({}), channel: 'trace/a', seq: 1 } });
  expect(cache.frames('trace/a')).toHaveLength(1);
  conn.dispose();
});

test('the_deadline_fires_from_the_injected_timeout', () => {
  vi.useFakeTimers();
  const { conn, events, sent, feed, serverSession } = pairedConn({ resolveAnswerTimeoutMs: 37 });
  const frames = readReader(sent, serverSession, 'resolve_paths');
  expect(conn.sendResolvePaths('a', ['README'], 'old')).toBe(true);
  expect(conn.sendResolvePaths('a', ['two'], 'blocked')).toBe(false);
  expect(conn.sendResolvePaths('b', ['README'], 'other')).toBe(true);
  expect(frames()).toHaveLength(2);
  vi.advanceTimersByTime(36);
  expect(events.filter((e) => e.kind === 'resolve-paths-unanswered')).toEqual([]);
  vi.advanceTimersByTime(1);
  expect(events.filter((e) => e.kind === 'resolve-paths-unanswered')).toEqual([
    { kind: 'resolve-paths-unanswered', modelId: 'a', nonce: 'old' },
    { kind: 'resolve-paths-unanswered', modelId: 'b', nonce: 'other' },
  ]);
  expect(conn.sendResolvePaths('a', ['README'], 'new')).toBe(true);
  serverSend(feed, serverSession, { op: 'frame', frame: answer({ nonce: 'old', results: [{ path: 'stale' }] }) });
  expect(events.filter((e) => e.kind === 'resolve-paths')).toEqual([]);
  serverSend(feed, serverSession, { op: 'frame', frame: answer({ nonce: 'new', results: [{ path: 'README' }] }) });
  expect(events.filter((e) => e.kind === 'resolve-paths')).toHaveLength(1);
  vi.advanceTimersByTime(37);
  expect(events.filter((e) => e.kind === 'resolve-paths-unanswered')).toHaveLength(2);
  conn.sendResolvePaths('a', ['dispose'], 'dispose');
  conn.dispose();
  vi.advanceTimersByTime(37);
  expect(events.filter((e) => e.kind === 'resolve-paths-unanswered')).toHaveLength(2);
});

test('busy_retires_the_request_but_bad_or_wrong_connection_answers_do_not', () => {
  vi.useFakeTimers();
  const first = pairedConn({ resolveAnswerTimeoutMs: 23 });
  const second = pairedConn({ resolveAnswerTimeoutMs: 23 });
  first.conn.sendResolvePaths('a', ['README'], 'n1');
  serverSend(second.feed, second.serverSession, { op: 'frame', frame: answer({ nonce: 'n1', busy: true }) });
  expect(second.events.filter((e) => e.kind === 'resolve-paths')).toEqual([]);
  expect(first.conn.sendResolvePaths('a', ['two'], 'n2')).toBe(false);
  serverSend(first.feed, first.serverSession, { op: 'frame', frame: answer({ nonce: 'n1', results: [] }) });
  serverSend(first.feed, first.serverSession, { op: 'frame', frame: answer({ nonce: 'n1', results: [{}] }) });
  expect(first.events.filter((e) => e.kind === 'resolve-paths')).toEqual([]);
  expect(first.conn.sendResolvePaths('a', ['two'], 'n2')).toBe(false);
  serverSend(first.feed, first.serverSession, { op: 'frame', frame: answer({ nonce: 'n1', busy: true }) });
  expect(first.events).toContainEqual({
    kind: 'resolve-paths', modelId: 'a', nonce: 'n1', answer: { nonce: 'n1', busy: true },
  });
  expect(first.conn.sendResolvePaths('a', ['two'], 'n2')).toBe(true);
  vi.advanceTimersByTime(23);
  expect(first.events.filter((e) => e.kind === 'resolve-paths-unanswered')).toEqual([
    { kind: 'resolve-paths-unanswered', modelId: 'a', nonce: 'n2' },
  ]);
  first.conn.dispose();
  second.conn.dispose();
});

test('only_bounded_requests_go_on_the_wire', () => {
  const { conn, sent, serverSession } = pairedConn();
  const frames = readReader(sent, serverSession, 'resolve_paths');
  expect(conn.sendResolvePaths('a', ['x'.repeat(MAX_RESOLVE_CANDIDATE_BYTES + 1)], 'long')).toBe(false);
  expect(conn.sendResolvePaths('a', ['é'.repeat(145)], 'bytes')).toBe(false);
  expect(conn.sendResolvePaths('a', Array(MAX_RESOLVE_CANDIDATES + 1).fill('x'), 'count')).toBe(false);
  expect(conn.sendResolvePaths('a', ['x'], 'n'.repeat(129))).toBe(false);
  expect(conn.sendResolvePaths('a', ['x'], '')).toBe(false);
  expect(conn.sendResolvePaths('m'.repeat(129), ['x'], 'id')).toBe(false);
  expect(frames()).toEqual([]);
  expect(conn.sendResolvePaths('a', ['x'.repeat(MAX_RESOLVE_CANDIDATE_BYTES)], 'n'.repeat(128))).toBe(true);
  expect(frames()).toHaveLength(1);
  conn.dispose();
  expect(conn.sendResolvePaths('b', ['x'], 'after-dispose')).toBe(false);
});
