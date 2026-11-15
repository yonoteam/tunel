import { test, expect, vi, describe, it, afterEach } from 'vitest';
import type { Conn } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import {
  pairedConn, serverSend, readReader, controlRecord, connected, sentFramesIn, deliverFrameTo,
} from './helpers/conn-fixture.js';

// A fake-timer test that fails part-way never reaches its own restore.
afterEach(() => { vi.useRealTimers(); });

/* ---------------------------------------------------------------------------
 * Reading inside one resident's own working directory.
 *
 * A read's answer is unlike everything else that arrives on this link: it is
 * delivered to one device rather than published, so nothing stored it, nothing
 * will redeliver it, and it carries `seq: 0` on `control` — a position no log
 * gave it. The tests below are about the three consequences of that.
 * ------------------------------------------------------------------------- */

/** An answer to a read, as the control plane sends one: `control`, `seq: 0`. */
function readAnswer(type: 'file_listing' | 'file_window', body: unknown): Frame {
  return { v: PROTO_V, channel: 'control', seq: 0, ts: 3, type, content_type: 'application/json', body };
}

/** A `read` frame, narrowed from `Frame`'s own `body?: unknown` to the shape
 *  `sendRead` actually puts there — so the queueing tests below can read
 *  `.body.path` and `.body.offset` directly, the way the brief they were
 *  written from does, rather than casting at every assertion. */
interface ReadFrame extends Omit<Frame, 'body'> {
  body: { model_id: string; path: string; nonce: string; offset?: number };
}

/** Every `read` frame sent so far on a connection `connected()` set up,
 *  cumulative across calls. Reads through the one cursor `sentFramesIn`
 *  keeps, rather than one made fresh each call: the session's cipher state
 *  advances with every message, so decrypting the same one twice throws
 *  rather than repeating an answer. */
function readFramesIn(sent: (Uint8Array | string)[]): ReadFrame[] {
  return sentFramesIn(sent).filter((f) => f.type === 'read') as ReadFrame[];
}

/** Delivers one file-window answer to `conn`, in the shape the control plane
 *  sends one: `control`, `seq: 0`, correlated by the nonce alone. `total` and
 *  `text` fill in where the caller left them out — the queueing tests below
 *  never look at either, only at which read this device sends next. */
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
  // One. The control plane resolves the path against the filesystem and
  // answers with whichever fits, so there is nothing here to probe and nothing
  // to retry — asking for a listing and re-asking on the refusal it comes back
  // with costs two round trips and puts an error on screen for the most
  // ordinary thing a person does with a path field.
  expect(frames).toHaveLength(1);
  const f = frames[0]!;
  expect(f.channel).toBe('control');
  expect(f.type).toBe('read');
  expect(f.body).toEqual({ model_id: 'm1', path: 'src/read.rs', nonce: expect.any(String) });
  // Absent, not zero: zero is the top of a file, named, and the server reads
  // the field's presence as "a window was asked for".
  expect(Object.keys(f.body as object)).not.toContain('offset');
  // Unsigned, in the same class as a browse and a chat: it is a read.
  expect(JSON.stringify(f.body)).not.toContain('sig');
  conn.dispose();
});

test('a file row asks at the top of the file; the rail asks where it was dragged to', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = readReader(sent, serverSession);
  conn.sendRead('m1', 'src/read.rs', 0);
  const opened = (reader()[0]!.body as { nonce: string }).nonce;
  // The rail is drawn from the row's own answer, so it does not exist before
  // that answer has arrived — on a real screen there is no way to drag it
  // while the row's read is still outstanding. Delivering the answer here
  // first is that constraint, not a simplification of it.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: readAnswer('file_window', {
      model_id: 'm1', path: 'src/read.rs', total: 100000, offset: 0, length: 1024, text: 'x', nonce: opened,
    }),
  });
  // Nothing is in flight for this file any more, so the rail's own ask must
  // supersede rather than queue behind it: a non-null return is exactly that
  // distinction — `sendRead` returns `null` only when it queued behind a read
  // still outstanding — and would fail if the guard wrongly treated this
  // file as still answered-for rather than free.
  const dragged = conn.sendRead('m1', 'src/read.rs', 24576);
  expect(dragged).not.toBeNull();
  expect(reader().map((f) => (f.body as { offset?: number }).offset)).toEqual([0, 24576]);
  conn.dispose();
});

// The assertion is the cache, not the screen. An implementation that falls
// through to the live-frame path below still produces the event a view test
// would look at — it is what happens *underneath* it that costs: every page of
// a scrub appended into the control channel's ring, which evicts from the
// front, so the acks and snapshots that channel exists for are what leave to
// make room for file windows that were never records.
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

  // It arrived, and it arrived as what it is.
  expect(events).toContainEqual({
    kind: 'file-listing', modelId: 'm1', path: 'src',
    entries: [{ name: 'read.rs', kind: 'file', size: 10, modified: 1 }],
  });
  // And nothing below the answer path saw it: not the cache, not the
  // high-water mark, and not the frame event every view redraws for.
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

// `must_keep` is false for a direct answer and the send is a `try_send` into a
// bounded per-device queue, so a read can vanish twice over with nothing on the
// wire admitting it. Without a deadline the rail sits under a waiting line
// forever.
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
    expect(inner.pendingReads.has(nonce)).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
    vi.runAllTimers();
    expect(events).toEqual([]);
    inner.transport = transport;
    inner.session = session;
    serverSend(feed, serverSession, { op: 'frame', frame: readAnswer('file_listing', { nonce, path: 'first', entries: [] }) });
    expect(events).toEqual([{ kind: 'file-listing', modelId: 'm1', path: 'first', entries: [] }]);
    expect(inner.pendingReads.size).toBe(0);
  } finally {
    conn.dispose();
    vi.useRealTimers();
  }
});

// Superseding is not merely un-awaiting: the deadline of the read being
// replaced has to go with it, or a screen that has since been answered is told
// that a read it has forgotten about was never answered.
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

// The control channel carries every answer this device is sent, and a
// superseded read's answer is one of them. It is dropped — the operator has
// moved on from the folder it describes — but it is still not a record, so it
// must not be stored on the way to being dropped.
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
    kind: 'file-window', modelId: 'm1', path: 'icon.png',
    total: 24576, offset: 0, length: 0, text: '', refused: 'not_text',
  });
  conn.dispose();
});

// An answer that arrives and will not parse is a different outcome from one
// that never arrives, and it is captioned on the explorer rather than left to
// the session list — the same rule a listing's own unreadable answer follows.
test('an answer in a shape this build cannot read is reported about the explorer', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendRead('m1', 'src/read.rs', 0);
  const nonce = (readReader(sent, serverSession)()[0]!.body as { nonce: string }).nonce;
  serverSend(feed, serverSession, {
    op: 'frame',
    // No `total`: the one field a window may not be missing, since the rail
    // sizes itself against it.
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

  // Two sessions routinely hold the same relative path. Comparing the path
  // alone would queue a new session's open behind the old session's window.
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

  // The `loading` state on the reader is armed by the `send-read` effect that
  // produced the original ask, which a queue release does not go through —
  // `emitRead` only sends a frame. Without an event of its own here, the
  // answer that resolves the read in flight clears `loading` and nothing
  // re-arms it for the window queued behind it, even though that window is
  // now the one actually outstanding.
  it('announces a queued read once it goes out, so a consumer can re-arm the loading state', async () => {
    const { conn, sent, events } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    conn.sendRead('m1', 'a.md', 9000);
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 9000 });
    expect(readFramesIn(sent)).toHaveLength(2);
    expect(events).toContainEqual({ kind: 'read-queue-released', modelId: 'm1', path: 'a.md', offset: 9000 });
  });

  // The event says a *queued* read went out. An ordinary answer to the only
  // read in flight must not raise it — there is nothing behind it to release,
  // and a consumer arming a spinner off a release nobody asked for would show
  // one over a screen that just finished loading.
  it('does not announce a release when nothing was queued', async () => {
    const { conn, events } = await connected();
    const nonce = conn.sendRead('m1', 'a.md', 0)!;
    deliverWindowFrame(conn, { nonce, model_id: 'm1', path: 'a.md', offset: 0, length: 0 });
    expect(events.some((e) => e.kind === 'read-queue-released')).toBe(false);
  });
});
