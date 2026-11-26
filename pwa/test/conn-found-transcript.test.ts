import { test, expect, vi, afterEach } from 'vitest';
import { Conn, foundTranscriptTimeoutMs } from '../src/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import {
  fakeTransport, pairedConn, serverSend, clientReader, readReader, controlRecord,
} from './helpers/conn-fixture.js';

// Restore real timers even when a test fails before its own cleanup.
afterEach(() => { vi.useRealTimers(); });


const FOUND_ID = 'found/owner-1/4242-987654321';
function foundAnswer(body: Record<string, unknown>): Frame {
  return {
    v: PROTO_V, channel: 'control', model_id: FOUND_ID, seq: 0, ts: 3, type: 'found_transcript',
    content_type: 'application/json',
    body: { model_id: FOUND_ID, records: [], from: 0, end: 0, size: 0, ...body },
  };
}

// Found conversations are polled while open. Keep their id and cursor in the request
// body without naming a resident in the frame envelope.
// A found conversation must update while open. The `FOUND_REFRESH_MS` interval in
// `views/found-conversation.ts` controls repeated requests. This test inspects the wire
// request, not polling cadence.
test('a found_transcript ask carries its cursor and the found id in the body alone', () => {
  const { conn, sent, serverSession } = pairedConn();
  const frames = readReader(sent, serverSession, 'found_transcript');
  const tail = conn.askFoundTranscript(FOUND_ID, undefined);
  conn.askFoundTranscript(FOUND_ID, { after: 100 });
  conn.askFoundTranscript(FOUND_ID, { before: 40 });
  const got = frames();
  expect(got.map((f) => f.body)).toEqual([
    { model_id: FOUND_ID, nonce: tail },
    { model_id: FOUND_ID, nonce: expect.any(String), after: 100 },
    { model_id: FOUND_ID, nonce: expect.any(String), before: 40 },
  ]);
  expect(got.every((f) => f.model_id === undefined && f.channel === 'control' && f.seq === 0)).toBe(true);
  conn.dispose();
});

test('a found_transcript answer with seq 0 is applied above gap detection', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  const ranges = clientReader(sent, serverSession);
  conn.subscribe('control', 'live');
  serverSend(feed, serverSession, { op: 'frame', frame: controlRecord(5) });
  const before = events.length;
  const rangesBefore = ranges.rangeRequests().length;
  const nonce = conn.askFoundTranscript(FOUND_ID, { after: 10 })!;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: foundAnswer({ nonce, from: 10, end: 60, size: 60, records: [{ type: 'assistant', message: { content: [] } }] }),
  });
  const answers = events.filter((e) => e.kind === 'found-transcript');
  expect(answers).toHaveLength(1);
  expect(answers[0]).toMatchObject({ kind: 'found-transcript', foundId: FOUND_ID, nonce, cursor: 'after' });
  expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
  expect(cache.lastSeq('control')).toBe(5);
  expect(events.slice(before).map((e) => e.kind)).toEqual(['found-transcript']);
  expect(ranges.rangeRequests()).toHaveLength(rangesBefore);
  conn.dispose();
});

test('a found_transcript answer to a superseded ask is dropped', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const old = conn.askFoundTranscript(FOUND_ID, { before: 100 })!;
  const fresh = conn.askFoundTranscript(FOUND_ID, undefined)!;
  serverSend(feed, serverSession, { op: 'frame', frame: foundAnswer({ nonce: old, from: 0, end: 100, size: 900 }) });
  expect(events.some((e) => e.kind === 'found-transcript')).toBe(false);
  serverSend(feed, serverSession, { op: 'frame', frame: foundAnswer({ nonce: fresh, from: 800, end: 900, size: 900 }) });
  expect(events.filter((e) => e.kind === 'found-transcript').map((e) => (e as { cursor: string }).cursor)).toEqual(['tail']);
  conn.dispose();
});

test('a found_transcript answer that will not parse retires its ask as unreadable', () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.askFoundTranscript(FOUND_ID, undefined)!;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: { ...foundAnswer({ nonce }), body: { model_id: FOUND_ID, nonce, records: 'not a list' } },
  });
  const answers = events.filter((e) => e.kind === 'found-transcript');
  expect(answers).toHaveLength(1);
  expect((answers[0] as { page: { refused?: string } }).page.refused).toBe('unreadable');
  vi.advanceTimersByTime(foundTranscriptTimeoutMs * 2);
  expect(events.some((e) => e.kind === 'found-transcript-unanswered')).toBe(false);
  conn.dispose();
  vi.useRealTimers();
});

test('an unanswered found_transcript raises found-transcript-unanswered once', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.askFoundTranscript(FOUND_ID, { after: 7 })!;
  vi.advanceTimersByTime(foundTranscriptTimeoutMs - 1);
  expect(events.filter((e) => e.kind === 'found-transcript-unanswered')).toEqual([]);
  vi.advanceTimersByTime(2);
  vi.advanceTimersByTime(foundTranscriptTimeoutMs * 3);
  expect(events.filter((e) => e.kind === 'found-transcript-unanswered')).toEqual([
    { kind: 'found-transcript-unanswered', foundId: FOUND_ID, nonce },
  ]);
  conn.dispose();
  vi.useRealTimers();
});

test('with no link a found_transcript ask sends nothing and says so', () => {
  const { t } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(16), connect: () => t });
  expect(conn.askFoundTranscript(FOUND_ID, undefined)).toBeNull();
  conn.dispose();
});
