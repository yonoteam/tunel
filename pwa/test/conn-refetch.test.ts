import { test, expect, vi } from 'vitest';
import type { Frame } from '../src/wire.js';
import { LEGACY_UNJOINED_TEXT } from '../src/connection/conn-rejoin.js';
import { pairedConn, clientReader, serverSend } from './helpers/conn-fixture.js';

const channel = 'trace/m1';
const markerBody = { unjoined: true, omitted_bytes: 7 };
const legacyMarker = {
  text: LEGACY_UNJOINED_TEXT,
  omitted_bytes: 7,
};
const frame = (seq: number, body: unknown = { n: seq }, ch = channel): Frame => ({
  v: 2, channel: ch, model_id: ch.slice('trace/'.length), seq, ts: seq,
  type: 'trace', content_type: 'application/json', body,
});
const piece = (seq: number, part: number, parts: number, chunk: string): Frame =>
  ({ ...frame(seq, { chunk }), part, parts });

test.each([markerBody, legacyMarker])('a refetch finishes one record across pages: %j', async (body) => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  const marker = frame(4, body);
  const older = frame(3); const newer = frame(8); const other = frame(4, { other: true }, 'trace/m2');
  cache.append(older); cache.append(marker); cache.append(newer); cache.append(other);
  const writes: Promise<void>[] = [];
  conn.on((event) => {
    if (event.kind === 'history') for (const answer of event.frames) {
      writes.push(cache.replace(answer.channel, answer.seq, answer));
      cache.append(answer);
    }
  });
  conn.refetchRecord(channel, 4);
  conn.refetchRecord(channel, 4);
  expect(reader.rangeRequests()).toEqual([{ from_seq: 4, to_seq: 5 }]);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 0, 3, '{"text":')] });
  expect(reader.lastRangeRequest()).toMatchObject({ op: 'range_request', channel, from_seq: 4, to_seq: 5, from_part: 1 });
  expect(cache.frames(channel)[1]).toBe(marker);
  const control = { ...frame(1, {}, 'control'), type: 'heartbeat' };
  serverSend(feed, serverSession, { op: 'frame', frame: control });
  expect(events.some((event) => event.kind === 'frame' && event.frame.type === 'heartbeat')).toBe(true);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 1, 3, '"recovered"')] });
  expect(reader.lastRangeRequest()?.from_part).toBe(2);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 2, 3, '}')] });
  await Promise.all(writes);
  expect(reader.rangeRequests()).toHaveLength(3);
  expect(events.filter((event) => event.kind === 'history').flatMap((event) => event.frames))
    .toEqual([frame(4, { text: 'recovered' })]);
  expect(cache.frames(channel)).toEqual([older, frame(4, { text: 'recovered' }), newer]);
  expect(cache.frames('trace/m2')).toEqual([other]);
  expect(cache.lastSeq(channel)).toBe(8);
  conn.refetchRecord(channel, 4);
  expect(reader.rangeRequests()).toHaveLength(3);
  conn.dispose();
});

test.each(['final part', 'empty'] as const)('tail completion repairs through history and drains its owed %s reply', async (reply) => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  const marker = frame(4, markerBody); const queued = frame(8, legacyMarker);
  cache.append(marker); cache.append(queued);
  conn.subscribe(channel, 'live');
  const writes: Promise<void>[] = [];
  conn.on((event) => {
    if (event.kind === 'history') for (const answer of event.frames) {
      writes.push(cache.replace(answer.channel, answer.seq, answer));
      cache.append(answer);
    }
  });
  conn.refetchRecord(channel, 4); conn.refetchRecord(channel, 8);
  const first = piece(4, 0, 2, '{"text":');
  const last = piece(4, 1, 2, '"recovered"}');
  serverSend(feed, serverSession, { op: 'history', channel, frames: [first] });
  expect(reader.lastRangeRequest()?.from_part).toBe(1);
  serverSend(feed, serverSession, { op: 'frame', frame: first });
  serverSend(feed, serverSession, { op: 'frame', frame: last });
  await Promise.all(writes);
  expect(cache.frames(channel)).toEqual([frame(4, { text: 'recovered' }), queued]);
  expect(events.filter((event) => event.kind === 'history').flatMap((event) => event.frames))
    .toEqual([frame(4, { text: 'recovered' })]);
  expect(reader.rangeRequests()).toHaveLength(2);
  serverSend(feed, serverSession, { op: 'history', channel, frames: reply === 'final part' ? [last] : [] });
  expect(reader.lastRangeRequest()).toMatchObject({ op: 'range_request', channel, from_seq: 8, to_seq: 9, from_part: 0 });
  serverSend(feed, serverSession, { op: 'history', channel, frames: [] });
  expect(reader.rangeRequests()).toHaveLength(3);
  expect(cache.frames(channel)).toEqual([frame(4, { text: 'recovered' }), queued]);
  conn.dispose();
});

test('unrelated history leaves the active target and its continuation intact', () => {
  const { conn, cache, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  cache.append(frame(4, markerBody)); cache.append(frame(8, markerBody, 'trace/m2'));
  conn.refetchRecord(channel, 4); conn.refetchRecord('trace/m2', 8);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [frame(2)] });
  expect(reader.rangeRequests()).toHaveLength(2);
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m2', frames: [] });
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 0, 2, '{"a":')] });
  expect(reader.lastRangeRequest()).toMatchObject({ op: 'range_request', channel, from_seq: 4, to_seq: 5, from_part: 1 });
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 1, 2, '1}')] });
  expect(reader.rangeRequests()).toHaveLength(3);
  expect(cache.frames(channel)).toEqual([frame(4, markerBody)]);
  expect(cache.frames('trace/m2')).toEqual([frame(8, markerBody, 'trace/m2')]);
  conn.dispose();
});

test('offline and interrupted refetches resume at their part and disposal ends them', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  // The fixture owns the cipher state. Only the connection lifecycle seam is
  // driven here, so no wall-clock reconnect or second handshake is needed.
  const lifecycle = conn as unknown as { transport: unknown; resubscribeAll(): void };
  const transport = lifecycle.transport;
  const marker = frame(4, legacyMarker);
  cache.append(marker);
  lifecycle.transport = null;
  conn.refetchRecord(channel, 4);
  expect(reader.rangeRequests()).toEqual([]);
  lifecycle.transport = transport;
  lifecycle.resubscribeAll();
  expect(reader.lastRangeRequest()?.from_part).toBe(0);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 0, 3, '{"a":')] });
  lifecycle.transport = null;
  expect(cache.frames(channel)).toEqual([marker]);
  lifecycle.transport = transport;
  lifecycle.resubscribeAll();
  expect(reader.lastRangeRequest()?.from_part).toBe(1);
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 1, 3, '1')] });
  expect(reader.lastRangeRequest()?.from_part).toBe(2);
  const asked = reader.rangeRequests().length;
  conn.dispose();
  conn.refetchRecord(channel, 4);
  lifecycle.resubscribeAll();
  serverSend(feed, serverSession, { op: 'history', channel, frames: [piece(4, 2, 3, '}')] });
  serverSend(feed, serverSession, { op: 'history', channel, frames: [frame(4, { a: 1 })] });
  expect(reader.rangeRequests()).toHaveLength(asked);
  expect(cache.frames(channel)).toEqual([marker]);
  expect(events.some((event) => event.kind === 'history' && event.frames.some((answer) => answer.seq === 4)))
    .toBe(false);
});

test('a cold unanswered range occupies its channel until a tagged reply proves support', async () => {
  vi.useFakeTimers();
  const { conn, sent, feed, serverSession } = pairedConn({ rangeAnswerTimeoutMs: 10 });
  const reader = clientReader(sent, serverSession);
  const read = () => conn.readHistoryPage(channel, 4, 5, 0, new AbortController().signal);
  try {
    const unanswered = read();
    await vi.advanceTimersByTimeAsync(10);
    await expect(unanswered).resolves.toEqual({ kind: 'unanswered' });
    await expect(read()).resolves.toEqual({ kind: 'unavailable' });
    expect(reader.rangeRequests()).toHaveLength(1);

    const other = conn.readHistoryPage('trace/other', 4, 5, 0, new AbortController().signal);
    serverSend(feed, serverSession, { op: 'history', channel: 'trace/other', rid: 2, frames: [] });
    await expect(other).resolves.toEqual({ kind: 'page', correlated: true, frames: [] });

    const retry = read();
    expect(reader.lastRangeRequest()?.rid).toBe(3);
    serverSend(feed, serverSession, { op: 'history', channel, frames: [] });
    serverSend(feed, serverSession, { op: 'history', channel, rid: 3, frames: [frame(4)] });
    await expect(retry).resolves.toMatchObject({ kind: 'page', correlated: true, frames: [frame(4)] });
  } finally {
    conn.dispose();
    vi.useRealTimers();
  }
});

test('a correlated retry ignores late empty and multipart replies before joining the current record', async () => {
  vi.useFakeTimers();
  const { conn, sent, feed, serverSession } = pairedConn({ rangeAnswerTimeoutMs: 10 });
  const reader = clientReader(sent, serverSession);
  const signal = new AbortController().signal;
  const read = (part = 0) => conn.readHistoryPage(channel, 4, 5, part, signal);
  const send = (rid: number, frames: Frame[]) => serverSend(feed, serverSession, { op: 'history', channel, rid, frames });
  try {
    const opening = read();
    send(1, []);
    await opening;

    const dropped = read();
    await vi.advanceTimersByTimeAsync(10);
    await expect(dropped).resolves.toEqual({ kind: 'unanswered' });

    const retry = read();
    expect(reader.lastRangeRequest()?.rid).toBe(3);
    send(2, []);
    send(2, [piece(4, 0, 2, '{"stale":')]);
    const first = piece(4, 0, 2, '{"current":');
    send(3, [first]);
    await expect(retry).resolves.toEqual({ kind: 'page', correlated: true, frames: [], last: first });

    const continuation = read(1);
    expect(reader.lastRangeRequest()?.rid).toBe(4);
    send(3, [piece(4, 1, 2, 'false}')]);
    send(4, [piece(4, 1, 2, 'true}')]);
    await expect(continuation).resolves.toMatchObject({ kind: 'page', frames: [frame(4, { current: true })] });
  } finally {
    conn.dispose();
    vi.useRealTimers();
  }
});

test('a correlated refetch completed by the tail leaves concurrent window history in flight', async () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  const read = () => conn.readHistoryPage(channel, 1, 4, 0, new AbortController().signal);
  const send = (rid: number, frames: Frame[]) => serverSend(feed, serverSession, { op: 'history', channel, rid, frames });
  try {
    const opening = read();
    send(1, []);
    await opening;

    cache.append(frame(4, markerBody));
    conn.refetchRecord(channel, 4);
    expect(reader.lastRangeRequest()?.rid).toBe(2);
    const window = read();
    expect(reader.lastRangeRequest()?.rid).toBe(3);

    const replacement = frame(4, { recovered: true });
    serverSend(feed, serverSession, { op: 'frame', frame: replacement });
    send(2, []);
    send(3, [frame(2)]);
    await expect(window).resolves.toMatchObject({ kind: 'page', correlated: true, frames: [frame(2)] });
    expect(events.filter((event) => event.kind === 'history')).toEqual([
      { kind: 'history', channel, frames: [replacement] },
    ]);
  } finally { conn.dispose(); }
});

test('reconnect reissues the wanted page once and settles the queued refetch separately', async () => {
  vi.useFakeTimers();
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  const lifecycle = conn as unknown as {
    transport: unknown; session: unknown; scheduleReconnect(): void; resubscribeAll(): void;
  };
  const { transport, session } = lifecycle;
  try {
    const waiting = conn.readHistoryPage(channel, 1, 4, 0, new AbortController().signal);
    cache.append(frame(8, markerBody));
    conn.refetchRecord(channel, 8);
    expect(reader.rangeRequests()).toHaveLength(1);
    lifecycle.scheduleReconnect();
    lifecycle.transport = transport;
    lifecycle.session = session;
    lifecycle.resubscribeAll();
    expect(reader.rangeRequests()).toHaveLength(2);
    expect(reader.lastRangeRequest()?.rid).toBe(2);
    serverSend(feed, serverSession, { op: 'history', channel, rid: 1, frames: [] });
    serverSend(feed, serverSession, { op: 'history', channel, rid: 2, frames: [frame(2)] });
    await expect(waiting).resolves.toMatchObject({ kind: 'page', correlated: true, frames: [frame(2)] });
    expect(reader.rangeRequests()).toHaveLength(3);
    expect(reader.lastRangeRequest()).toMatchObject({ rid: 3, from_seq: 8, to_seq: 9 });
    serverSend(feed, serverSession, { op: 'history', channel, rid: 2, frames: [] });
    expect(events.filter((event) => event.kind === 'history')).toEqual([]);
    serverSend(feed, serverSession, { op: 'history', channel, rid: 3, frames: [frame(8)] });
    expect(events.filter((event) => event.kind === 'history')).toEqual([
      { kind: 'history', channel, frames: [frame(8)] },
    ]);
    expect(reader.rangeRequests()).toHaveLength(3);
  } finally {
    conn.dispose();
    vi.useRealTimers();
  }
});

test('older-server empty history settles one request without an authoritative boundary', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  const read = () => conn.readHistoryPage(channel, 1, 4, 0, new AbortController().signal);
  try {
    const first = read();
    await expect(read()).resolves.toEqual({ kind: 'unavailable' });
    expect(reader.rangeRequests()).toHaveLength(1);
    serverSend(feed, serverSession, { op: 'history', channel, frames: [] });
    await expect(first).resolves.toEqual({ kind: 'page', correlated: false, frames: [] });

    const second = read();
    expect(reader.lastRangeRequest()?.rid).toBe(2);
    serverSend(feed, serverSession, { op: 'history', channel, frames: [frame(1)] });
    await expect(second).resolves.toMatchObject({ kind: 'page', correlated: false, frames: [frame(1)] });
  } finally { conn.dispose(); }
});
