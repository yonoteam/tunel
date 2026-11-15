import { expect, vi, describe, it, afterEach } from 'vitest';
import type { Conn } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import {
  pairedConn, serverSend, controlRecord, connected, sentFramesIn, deliverFrameTo,
} from './helpers/conn-fixture.js';

// A fake-timer test that fails part-way never reaches its own restore.
afterEach(() => { vi.useRealTimers(); });

// ---------------------------------------------------------------------------
// Asking for a preview, and being told where to find it.
//
// The ask is signed where a read is not, because the answer is a URL: whoever
// holds it reads the file with no Noise session at all. The answer comes back
// on the same `Direct`/`seq: 0` path a read's answer does, so it is handled
// above the rejoin, the gap check and the cache.

/** A `preview` frame, narrowed from `Frame`'s own `body?: unknown` to the
 *  signed envelope `sendPreview` puts there, so a test can read
 *  `.body.payload` without casting at every assertion. */
interface PreviewFrame extends Omit<Frame, 'body'> {
  body: { payload: string; sig: string };
}

/** Every `preview` frame sent so far on a connection `connected()` set up.
 *  Reads through the single cursor `sentFramesIn` keeps — see `connected()`
 *  for why there can only be one. */
function previewFramesIn(sent: (Uint8Array | string)[]): PreviewFrame[] {
  return sentFramesIn(sent).filter((f) => f.type === 'preview') as PreviewFrame[];
}

/** Delivers one direct answer to `conn`, in the shape the control plane sends
 *  one: `seq: 0`, on `control` unless the caller says otherwise, carrying no
 *  position because nothing stored it. */
function deliverDirectFrame(
  conn: Conn,
  frame: { type: string; body: unknown; channel?: string },
): void {
  deliverFrameTo(conn, {
    v: PROTO_V, channel: frame.channel ?? 'control', seq: 0, ts: 4,
    type: frame.type, content_type: 'application/json', body: frame.body,
  });
}

/** The nonce the one outstanding preview went out under. */
function previewNonce(sent: (Uint8Array | string)[], i = 0): string {
  return (JSON.parse(previewFramesIn(sent)[i]!.body.payload) as { nonce: string }).nonce;
}

describe('asking for a preview', () => {
  // The path decides which file a URL will serve, and a URL is redeemed with
  // no session behind it. A path outside the signature could be rewritten in
  // transit into a capability for a different file — and the kind must match
  // the action word inside, or a payload signed for one action could be
  // re-kinded into another.
  it('signs a preview and sends the action inside the signature', async () => {
    const { conn, sent } = await connected();
    conn.sendPreview('m1', 'docs/report.pdf');
    const frames = previewFramesIn(sent);
    expect(frames).toHaveLength(1);
    const frame = frames[0]!;
    expect(frame.type).toBe('preview');
    expect(frame.channel).toBe('control');
    expect(typeof frame.body.sig).toBe('string');
    // Nothing but the signed bytes and the signature over them: a second copy
    // of the path beside the envelope would be a path nothing signed.
    expect(Object.keys(frame.body).sort()).toEqual(['payload', 'sig']);
    const payload = JSON.parse(frame.body.payload) as Record<string, unknown>;
    expect(payload.action).toBe('preview');
    expect(payload.model_id).toBe('m1');
    expect(payload.path).toBe('docs/report.pdf');
    expect(payload.nonce).toEqual(expect.any(String));
    conn.dispose();
  });

  // The whole of what is signed: the action, the session, the file, a nonce
  // and a time. No option rides beside them, so there is nothing in the
  // signed bytes for a server to read as a grant.
  it('signs the file it asks for and no option beside it', async () => {
    const { conn, sent } = await connected();
    conn.sendPreview('m1', 'report.pdf');
    const [payload] = previewFramesIn(sent)
      .map((f) => JSON.parse(f.body.payload) as Record<string, unknown>);
    expect(Object.keys(payload!).sort()).toEqual(['action', 'issued_at', 'model_id', 'nonce', 'path']);
    conn.dispose();
  });

  // An earlier server answered a page with `kind: "html"`. This app opens only
  // a PDF, so that answer raises nothing, and the deadline is left to speak.
  it('raises nothing for an answer of any kind but pdf', async () => {
    const { conn, events } = await connected();
    const nonce = conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 't1', kind: 'html', nonce, scripts: true },
    });
    expect(events.filter((e) => e.kind === 'preview-ready')).toEqual([]);
    // The ask is still outstanding: the same nonce answered as a PDF is taken.
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 't2', kind: 'pdf', nonce },
    });
    expect(events.filter((e) => e.kind === 'preview-ready')).toEqual([
      { kind: 'preview-ready', modelId: 'm1', token: 't2', previewKind: 'pdf' },
    ]);
    conn.dispose();
  });

  it('raises the token it was given, correlated by nonce', async () => {
    const { conn, sent, events } = await connected();
    const nonce = conn.sendPreview('m1', 'a.pdf');
    expect(previewNonce(sent)).toBe(nonce);
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 'abc', kind: 'pdf', nonce },
    });
    expect(events).toContainEqual({
      kind: 'preview-ready', modelId: 'm1', token: 'abc', previewKind: 'pdf',
    });
    conn.dispose();
  });

  // It rides the same Direct/seq:0 path a read's answer does, so it is handled
  // above the rejoin, the gap check and the cache — it was never stored, so it
  // has no position, and a larger placeholder makes gap detection walk a
  // backlog that does not exist.
  it('does not advance the cache or the gap marker', async () => {
    const { conn, sent, cache, events } = await connected();
    conn.subscribe('control', 'live');
    deliverFrameTo(conn, controlRecord(5));
    const nonce = conn.sendPreview('m1', 'a.pdf');
    const before = cache.lastSeq('control');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 'abc', kind: 'pdf', nonce },
    });
    expect(cache.lastSeq('control')).toBe(before);
    // The whole of it: a fall-through would splice `seq: 0` into the ring
    // ahead of the record actually at 5, which is the position gap detection
    // and every later range request are measured from.
    expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
    expect(cache.has('control', 0)).toBe(false);
    // Not a record, so not a frame every view redraws for either.
    expect(events.some((e) => e.kind === 'frame' && e.frame.type === 'preview_ready')).toBe(false);
    expect(events.map((e) => e.kind)).toContain('preview-ready');
    expect(previewNonce(sent)).toBe(nonce);
    conn.dispose();
  });

  // There is no `preview_refused` on this wire. A server with no preview
  // socket, a control plane with no worker slot free, a path the opener
  // refuses, and a descriptor handoff that fails all end the same way: a line
  // in the operator's log on the server and nothing at all on the phone. This
  // deadline is the only thing between any of those four and a screen that
  // waits forever.
  it('says so when nobody answers — after the deadline, and not before', async () => {
    vi.useFakeTimers();
    const { conn, events } = await connected({ previewAnswerTimeoutMs: 100 });
    conn.sendPreview('m1', 'docs/report.pdf');
    vi.advanceTimersByTime(90);
    expect(events.filter((e) => e.kind === 'preview-unanswered')).toEqual([]);
    vi.advanceTimersByTime(20);
    expect(events.filter((e) => e.kind === 'preview-unanswered')).toEqual([
      { kind: 'preview-unanswered', modelId: 'm1', path: 'docs/report.pdf' },
    ]);
    conn.dispose();
    vi.useRealTimers();
  });

  // Superseding must not disarm the deadline: a second tap replaces the ask,
  // and the ask that replaced it is the one whose silence the operator has to
  // hear about. The one it replaced says nothing — the operator has left it.
  it('keeps a deadline over the ask that superseded another', async () => {
    vi.useFakeTimers();
    const { conn, events } = await connected({ previewAnswerTimeoutMs: 100 });
    conn.sendPreview('m1', 'first.pdf');
    conn.sendPreview('m1', 'second.pdf');
    vi.advanceTimersByTime(200);
    expect(events.filter((e) => e.kind === 'preview-unanswered')).toEqual([
      { kind: 'preview-unanswered', modelId: 'm1', path: 'second.pdf' },
    ]);
    conn.dispose();
    vi.useRealTimers();
  });

  it('does not go on to report an answered preview unanswered', async () => {
    vi.useFakeTimers();
    const { conn, sent, events } = await connected({ previewAnswerTimeoutMs: 100 });
    conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 'abc', kind: 'pdf', nonce: previewNonce(sent) },
    });
    vi.advanceTimersByTime(60000);
    expect(events.some((e) => e.kind === 'preview-unanswered')).toBe(false);
    conn.dispose();
    vi.useRealTimers();
  });

  it('an offline preview supersession leaves the original answerable without a deadline', () => {
    vi.useFakeTimers();
    const { conn, events, feed, serverSession } = pairedConn();
    try {
      const nonce = conn.sendPreview('m1', 'first.pdf');
      const inner = conn as any;
      const transport = inner.transport;
      const session = inner.session;
      inner.transport = null;
      inner.session = null;
      expect(() => conn.sendPreview('m1', 'second.pdf')).toThrow();
      expect(inner.pendingPreviews.has(nonce)).toBe(true);
      expect(vi.getTimerCount()).toBe(0);
      vi.runAllTimers();
      expect(events).toEqual([]);
      inner.transport = transport;
      inner.session = session;
      serverSend(feed, serverSession, { op: 'frame', frame: {
        v: PROTO_V, channel: 'control', seq: 0, ts: 3, type: 'preview_ready',
        content_type: 'application/json', body: { nonce, model_id: 'm1', token: 'token', kind: 'pdf' },
      } });
      expect(events).toEqual([{ kind: 'preview-ready', modelId: 'm1', token: 'token', previewKind: 'pdf' }]);
      expect(inner.pendingPreviews.size).toBe(0);
    } finally {
      conn.dispose();
      vi.useRealTimers();
    }
  });

  // A token this device cannot attribute frames a file the operator is not
  // looking at. It is dropped — and still not stored on the way to being
  // dropped, because it is not a record.
  it('drops an answer to a nonce this device never sent, and caches nothing', async () => {
    const { conn, cache, events } = await connected();
    conn.subscribe('control', 'live');
    deliverFrameTo(conn, controlRecord(5));
    conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 'abc', kind: 'pdf', nonce: 'not-a-nonce-this-device-sent' },
    });
    expect(events.some((e) => e.kind === 'preview-ready')).toBe(false);
    expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
    conn.dispose();
  });

  // The token is what the phone puts in a URL; an empty one builds a request
  // for something else entirely, and `preview_ready`'s parser refuses it. The
  // ask keeps its deadline in that case rather than being retired by an
  // answer that names nothing redeemable, so the operator still hears about
  // it instead of watching a screen frame a URL with a hole in it.
  it('leaves the deadline running when the answer names no token', async () => {
    vi.useFakeTimers();
    const { conn, sent, events } = await connected({ previewAnswerTimeoutMs: 100 });
    conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: '', kind: 'pdf', nonce: previewNonce(sent) },
    });
    expect(events.some((e) => e.kind === 'preview-ready')).toBe(false);
    vi.advanceTimersByTime(200);
    expect(events.filter((e) => e.kind === 'preview-unanswered')).toEqual([
      { kind: 'preview-unanswered', modelId: 'm1', path: 'a.pdf' },
    ]);
    conn.dispose();
    vi.useRealTimers();
  });

  // Matched on the channel as well as the kind. The control-plane link a
  // resident can reach cannot put a frame on `update`, but this app must not
  // assume a fence on one wire gates a kind on another: a `preview_ready`
  // arriving anywhere but `control` is not the answer to anything asked here.
  it('ignores a preview_ready arriving on another channel', async () => {
    vi.useFakeTimers();
    const { conn, sent, events } = await connected({ previewAnswerTimeoutMs: 100 });
    conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready', channel: 'update',
      body: { model_id: 'm1', token: 'abc', kind: 'pdf', nonce: previewNonce(sent) },
    });
    expect(events.some((e) => e.kind === 'preview-ready')).toBe(false);
    vi.advanceTimersByTime(200);
    expect(events.map((e) => e.kind)).toContain('preview-unanswered');
    conn.dispose();
    vi.useRealTimers();
  });
});
