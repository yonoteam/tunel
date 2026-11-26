import { expect, vi, describe, it, afterEach } from 'vitest';
import type { Conn } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import {
  pairedConn, serverSend, controlRecord, connected, sentFramesIn, deliverFrameTo,
} from './helpers/conn-fixture.js';

// Restore real timers even when a test fails before its own cleanup.
afterEach(() => { vi.useRealTimers(); });

// Sign preview requests because their response grants a URL usable without a Noise
// session. Direct replies use sequence zero and must be intercepted before multipart
// joining, gap detection and caching.

/** Narrow the body to the signed envelope so assertions can inspect payload fields
 * without repeated casts.
 */
interface PreviewFrame extends Omit<Frame, 'body'> {
  body: { payload: string; sig: string };
}

/** The helper reuses `sentFramesIn`'s single decryption cursor. Decrypting a message twice
 * would advance cipher state incorrectly.
 */
function previewFramesIn(sent: (Uint8Array | string)[]): PreviewFrame[] {
  return sentFramesIn(sent).filter((f) => f.type === 'preview') as PreviewFrame[];
}

/** The helper uses the unstored direct-reply shape: sequence zero on control unless
 * overridden.
 */
function deliverDirectFrame(
  conn: Conn,
  frame: { type: string; body: unknown; channel?: string },
): void {
  deliverFrameTo(conn, {
    v: PROTO_V, channel: frame.channel ?? 'control', seq: 0, ts: 4,
    type: frame.type, content_type: 'application/json', body: frame.body,
  });
}

function previewNonce(sent: (Uint8Array | string)[], i = 0): string {
  return (JSON.parse(previewFramesIn(sent)[i]!.body.payload) as { nonce: string }).nonce;
}

describe('asking for a preview', () => {
  // The preview URL grants file access without a session. Sign the path so it cannot be
  // substituted to grant another file, and sign the action so another command's payload
  // cannot be reused for preview.
  it('signs a preview and sends the action inside the signature', async () => {
    const { conn, sent } = await connected();
    conn.sendPreview('m1', 'docs/report.pdf');
    const frames = previewFramesIn(sent);
    expect(frames).toHaveLength(1);
    const frame = frames[0]!;
    expect(frame.type).toBe('preview');
    expect(frame.channel).toBe('control');
    expect(typeof frame.body.sig).toBe('string');
    // Do not duplicate the path outside the signed envelope, where it would be
    // unsigned.
    expect(Object.keys(frame.body).sort()).toEqual(['payload', 'sig']);
    const payload = JSON.parse(frame.body.payload) as Record<string, unknown>;
    expect(payload.action).toBe('preview');
    expect(payload.model_id).toBe('m1');
    expect(payload.path).toBe('docs/report.pdf');
    expect(payload.nonce).toEqual(expect.any(String));
    conn.dispose();
  });

  // The signature covers only action, resident, path, nonce and timestamp. Additional
  // options must not be interpreted as preview grants.
  it('signs the file it asks for and no option beside it', async () => {
    const { conn, sent } = await connected();
    conn.sendPreview('m1', 'report.pdf');
    const [payload] = previewFramesIn(sent)
      .map((f) => JSON.parse(f.body.payload) as Record<string, unknown>);
    expect(Object.keys(payload!).sort()).toEqual(['action', 'issued_at', 'model_id', 'nonce', 'path']);
    conn.dispose();
  });

  // Accept only PDF preview replies. An unsupported legacy `html` reply must leave the
  // request pending until a valid answer or its deadline.
  it('raises nothing for an answer of any kind but pdf', async () => {
    const { conn, events } = await connected();
    const nonce = conn.sendPreview('m1', 'a.pdf');
    deliverDirectFrame(conn, {
      type: 'preview_ready',
      body: { model_id: 'm1', token: 't1', kind: 'html', nonce, scripts: true },
    });
    expect(events.filter((e) => e.kind === 'preview-ready')).toEqual([]);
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

  // Preview replies were never stored and have no log position. Intercept direct
  // sequence-zero replies before joining, gap detection and cache updates. Assigning a
  // higher sequence could request nonexistent history.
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
    // Falling through would insert sequence zero ahead of record 5, corrupting the
    // cache range used by later gap and history requests.
    expect(cache.frames('control').map((f) => f.seq)).toEqual([5]);
    expect(cache.has('control', 0)).toBe(false);
    expect(events.some((e) => e.kind === 'frame' && e.frame.type === 'preview_ready')).toBe(false);
    expect(events.map((e) => e.kind)).toContain('preview-ready');
    expect(previewNonce(sent)).toBe(nonce);
    conn.dispose();
  });

  // There is no `preview_refused` reply. An unavailable preview socket, exhausted
  // worker slots, a rejected path or a failed descriptor handoff can leave no preview
  // answer. Keep a deadline so these failures cannot leave the screen waiting
  // indefinitely.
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

  // Supersession must cancel the old deadline and retain one for the replacement
  // request. Report only the replacement's unanswered status.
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
      expect(inner.files.pendingPreviews.has(nonce)).toBe(true);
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
      expect(inner.files.pendingPreviews.size).toBe(0);
    } finally {
      conn.dispose();
      vi.useRealTimers();
    }
  });

  // Drop an uncorrelated token to avoid opening an unrelated file. Also exclude it from
  // caching because direct replies are not records.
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

  // An empty token cannot construct a redeemable preview URL. Reject it without
  // clearing the request deadline so the operator still receives an unanswered outcome.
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

  // Require `control` as well as `preview_ready`. The resident-accessible control-plane
  // link cannot publish on `update`, but that upstream restriction does not make
  // another channel a valid preview reply.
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
