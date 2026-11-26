import { test, expect, vi, describe, it, afterEach } from 'vitest';
import type { Conn } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import {
  pairedConn, serverSend, readReader, controlRecord, connected, sentFramesIn, deliverFrameTo,
} from './helpers/conn-fixture.js';

// Restore real timers even when a test fails before its own cleanup.
afterEach(() => { vi.useRealTimers(); });

/* Read replies are per-device, unstored and never replayed. They use `seq: 0` on
 * `control` without claiming a position in the shared log.
 */

function readAnswer(type: 'file_listing' | 'file_window', body: unknown): Frame {
  return { v: PROTO_V, channel: 'control', seq: 0, ts: 3, type, content_type: 'application/json', body };
}

/** Narrow the body to request fields so queue assertions can inspect path and offset
 * without repeated casts.
 */
interface ReadFrame extends Omit<Frame, 'body'> {
  body: { model_id: string; path: string; nonce: string; offset?: number };
}

/** The helper keeps one cumulative decryption cursor through `sentFramesIn`. Session
 * cipher state advances per message, so decrypting an earlier frame again would throw.
 */
function readFramesIn(sent: (Uint8Array | string)[]): ReadFrame[] {
  return sentFramesIn(sent).filter((f) => f.type === 'read') as ReadFrame[];
}

/** Fill irrelevant total/text fields with defaults so queue tests can focus on the next
 * requested offset. Deliver direct sequence-zero replies correlated by nonce.
 */
function deliverWindowFrame(
  conn: Conn,
  body: { nonce: string; model_id: string; path: string; offset: number; length: number; total?: number; text?: string },
): void {
  deliverFrameTo(conn, readAnswer('file_window', { total: 999999, text: '', ...body }));
}

test('a typed path is one ask, and carries no offset for the server to read as a question', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendRead('m1', 'src/read.rs');
  const frames = readReader(sent, serverSession)();
  // Let the server resolve whether a typed path needs a listing or file window in one
  // request. Probing for a listing and retrying after refusal would add a round trip
  // and display an unnecessary error.
  expect(frames).toHaveLength(1);
  const f = frames[0]!;
  expect(f.channel).toBe('control');
  expect(f.type).toBe('read');
  expect(f.body).toEqual({ model_id: 'm1', path: 'src/read.rs', nonce: expect.any(String) });
  // The server treats offset presence as a file-window request, even for zero. Omit it
  // for a typed path so the server can choose a listing or file window.
  expect(Object.keys(f.body as object)).not.toContain('offset');
  // File reads are unsigned, like browse and device listing. They grant no write
  // authority.
  expect(JSON.stringify(f.body)).not.toContain('sig');
  conn.dispose();
});

test('a file row asks at the top of the file; the rail asks where it was dragged to', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = readReader(sent, serverSession);
  conn.sendRead('m1', 'src/read.rs', 0);
  const opened = (reader()[0]!.body as { nonce: string }).nonce;
  // Deliver the file-open answer before simulating a rail drag because the real rail
  // does not exist until that answer arrives.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_window', {
      model_id: 'm1', path: 'src/read.rs', total: 100000, offset: 0, length: 1024, text: 'x', nonce: opened,
    }),
  });
  // A non-null nonce proves the rail read was sent immediately. A `null` return would
  // mean it was incorrectly queued behind the already-answered read.
  const dragged = conn.sendRead('m1', 'src/read.rs', 24576);
  expect(dragged).not.toBeNull();
  expect(reader().map((f) => (f.body as { offset?: number }).offset)).toEqual([0, 24576]);
  conn.dispose();
});

// Inspect cache state as well as the read event. Falling through after emitting the
// event would fill the control cache with unstored file windows and evict
// acknowledgements and snapshots.
test('a read answer never enters the control channel, which was never its channel', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  conn.subscribe('control', 'live');
  conn.sendRead('m1', 'src', undefined);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;

  serverSend(feed, serverSession, { op: 'frame', frame: controlRecord(5) });
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_listing', {
      model_id: 'm1', path: 'src', nonce,
      entries: [{ name: 'read.rs', kind: 'file', size: 10, modified: 1 }],
    }),
  });

  expect(events).toContainEqual({
    kind: 'file-listing', modelId: 'm1', path: 'src',
    entries: [{ name: 'read.rs', kind: 'file', size: 10, modified: 1 }],
  });
  expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
  expect(cache.lastSeq('control')).toBe(5);
  expect(events.some((e) => e.kind === 'frame' && e.frame.type === 'file_listing')).toBe(false);
  conn.dispose();
});

test('a window is not a record either, however many of them a scrub asks for', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  conn.subscribe('control', 'live');
  serverSend(feed, serverSession, { op: 'frame', frame: controlRecord(5) });
  const reads = readReader(sent, serverSession);
  for (let i = 0; i < 4; i++) {
    conn.sendRead('m1', 'big.log', i * 1024);
    const nonce = (reads()[i]!.body as { nonce: string }).nonce;
    serverSend(feed, serverSession, {
      op: 'frame',
      frame: readAnswer('file_window', {
        model_id: 'm1', path: 'big.log', total: 8192, offset: i * 1024, length: 1024,
        text: `page ${i}`, nonce,
      }),
    });
  }
  expect(events.filter((e) => e.kind === 'file-window')).toHaveLength(4);
  expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
  conn.dispose();
});

// Direct replies have `must_keep: false` and use `try_send` into a bounded per-device
// queue. Either can drop a reply without a wire diagnostic, so the reader needs an
// unanswered deadline.
test('a read nobody answers is reported as unanswered — after its deadline, and not before', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  conn.sendRead('m1', 'src/read.rs', 0);
  vi.advanceTimersByTime(9000);
  expect(events.filter((e) => e.kind === 'read-unanswered')).toEqual([]);
  vi.advanceTimersByTime(2000);
  expect(events.filter((e) => e.kind === 'read-unanswered')).toEqual([
    { kind: 'read-unanswered', modelId: 'm1', path: 'src/read.rs' },
  ]);
  conn.dispose();
  vi.useRealTimers();
});

test('a read that was answered does not go on to report itself unanswered', () => {
  vi.useFakeTimers();
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'src/read.rs', 0);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_window', {
      model_id: 'm1', path: 'src/read.rs', total: 20, offset: 0, length: 20, text: 'fn main() {}', nonce,
    }),
  });
  vi.advanceTimersByTime(60000);
  expect(events.some((e) => e.kind === 'read-unanswered')).toBe(false);
  conn.dispose();
  vi.useRealTimers();
});

test('an offline read supersession leaves the original answerable without a deadline', () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession } = pairedConn();
  try {
    const nonce = conn.sendRead('m1', 'first', 0)!;
    const inner = conn as any;
    const transport = inner.transport;
    const session = inner.session;
    inner.transport = null;
    inner.session = null;
    expect(() => conn.sendRead('m1', 'second', 0)).toThrow();
    expect(inner.files.pendingReads.has(nonce)).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
    vi.runAllTimers();
    expect(events).toEqual([]);
    inner.transport = transport;
    inner.session = session;
    serverSend(feed, serverSession, { op: 'frame', frame: readAnswer('file_listing', { nonce, path: 'first', entries: [] }) });
    expect(events).toEqual([{ kind: 'file-listing', modelId: 'm1', path: 'first', entries: [] }]);
    expect(inner.files.pendingReads.size).toBe(0);
  } finally {
    conn.dispose();
    vi.useRealTimers();
  }
});

// Cancel a superseded read's deadline so its late timeout cannot report failure over
// the replacement's answered screen.
test('a superseded read takes its own deadline with it', () => {
  vi.useFakeTimers();
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'first', undefined);
  conn.sendRead('m1', 'second', undefined);
  const nonce = (readReader(sent, serverSession)()[1]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_listing', { model_id: 'm1', path: 'second', entries: [], nonce }),
  });
  vi.advanceTimersByTime(60000);
  expect(events.some((e) => e.kind === 'read-unanswered')).toBe(false);
  conn.dispose();
  vi.useRealTimers();
});

// Drop superseded read answers without caching them. They describe a folder the
// operator has left and remain unstored replies even when ignored.
test('an answer this device is no longer waiting for is dropped, and still not cached', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  conn.subscribe('control', 'live');
  serverSend(feed, serverSession, { op: 'frame', frame: controlRecord(5) });
  conn.sendRead('m1', 'a', undefined);
  const first = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  conn.sendRead('m1', 'b', undefined);
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_listing', { model_id: 'm1', path: 'a', entries: [], nonce: first }),
  });
  expect(events.some((e) => e.kind === 'file-listing')).toBe(false);
  expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
  conn.dispose();
});

test('a refused window reaches the reader as the word the server chose', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'icon.png', 0);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_window', {
      model_id: 'm1', path: 'icon.png', total: 24576, offset: 0, length: 0, text: '',
      refused: 'not_text', nonce,
    }),
  });
  expect(events).toContainEqual({
    kind: 'file-window', modelId: 'm1', path: 'icon.png', requestedPath: 'icon.png',
    total: 24576, offset: 0, length: 0, text: '', refused: 'not_text',
  });
  conn.dispose();
});

// The server names a window by the path a link resolves to. The screen that
// asked knows the file by the name it asked for, so the event carries both.
test('a window answered under the path a link resolves to carries the path that was asked', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'TOP.md', 0);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_window', {
      model_id: 'm1', path: 'docs/TOP.md', total: 3, offset: 0, length: 3, text: 'top', nonce,
    }),
  });
  expect(events).toContainEqual({
    kind: 'file-window', modelId: 'm1', path: 'docs/TOP.md', requestedPath: 'TOP.md',
    total: 3, offset: 0, length: 3, text: 'top',
  });
  conn.dispose();
});

// Report an unreadable answer separately from no answer, on the explorer that requested
// it rather than only the session list.
test('an answer in a shape this build cannot read is reported about the explorer', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'src/read.rs', 0);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    // Omit `total`, which the rail needs to size itself against the whole file.
    frame: readAnswer('file_window', { model_id: 'm1', path: 'src/read.rs', offset: 0, length: 0, text: '', nonce }),
  });
  const err = events.find((e) => e.kind === 'error') as { about?: string; message: string } | undefined;
  expect(err?.about).toBe('files');
  expect(err?.message).toContain('how large the whole file is');
  expect(events.some((e) => e.kind === 'file-window')).toBe(false);
  conn.dispose();
});

describe('two reads in flight', () => {
  it('supersedes a read for a different file', async () => {
    const { conn, sent } = await connected();
    conn.sendRead('m1', 'a.md', 0);
    conn.sendRead('m1', 'b.md', 0);
    expect(readFramesIn(sent).map((f) => f.body.path)).toEqual(['a.md', 'b.md']);
  });

  // Compare resident id as well as path. Different sessions commonly share relative
  // paths, and one session's read must not queue behind another's window.
  it('supersedes a read for the same path in a different session', async () => {
    const { conn, sent } = await connected();
    conn.sendRead('m1', 'README.md', 0);
    conn.sendRead('m2', 'README.md', 0);
    expect(readFramesIn(sent)).toHaveLength(2);
  });

  it('queues the next window of the file already in flight', async () => {
    const { conn, sent } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    expect(conn.sendRead('m1', 'a.md', 9000)).toBe(null);
    expect(readFramesIn(sent)).toHaveLength(1);
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 9000 });
    expect(readFramesIn(sent)).toHaveLength(2);
    expect(readFramesIn(sent)[1]!.body.offset).toBe(9000);
  });

  it('queues at most one deep, and the newest wins', async () => {
    const { conn, sent } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    conn.sendRead('m1', 'a.md', 9000);
    conn.sendRead('m1', 'a.md', 18000);
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 9000 });
    expect(readFramesIn(sent)[1]!.body.offset).toBe(18000);
  });

  // Queue release bypasses the `send-read` effect that sets loading. Emit
  // `read-queue-released` so the first answer cannot clear loading while its queued
  // successor is already outstanding. The `emitRead` send alone would not update model
  // loading state.
  it('announces a queued read once it goes out, so a consumer can re-arm the loading state', async () => {
    const { conn, sent, events } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    conn.sendRead('m1', 'a.md', 9000);
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 9000 });
    expect(readFramesIn(sent)).toHaveLength(2);
    expect(events).toContainEqual({ kind: 'read-queue-released', modelId: 'm1', path: 'a.md', offset: 9000 });
  });

  // Emit release only for an actual queued request. A release after the sole
  // outstanding read completes would display a spinner over a finished screen.
  it('does not announce a release when nothing was queued', async () => {
    const { conn, events } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 0 });
    expect(events.some((e) => e.kind === 'read-queue-released')).toBe(false);
  });
});
