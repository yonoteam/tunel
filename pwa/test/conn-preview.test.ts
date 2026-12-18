// @vitest-environment jsdom
import { expect, vi, describe, it, afterEach } from 'vitest';
import type { Conn } from '../src/connection/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { apply, initialState, type AppEvent } from '../src/model/app-model.js';
import type { AppState } from '../src/model/types.js';
import {
  pairedConn, serverSend, controlRecord, connected, sentFramesIn, deliverFrameTo,
} from './helpers/conn-fixture.js';

// Restore real timers even when a test fails before its own cleanup.
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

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
  for (const settlement of ['deadline', 'request-refused', 'parse-error'] as const) {
    it.each(['ready', 'unanswered'] as const)(`keeps read/preview slots independent after ${settlement}, dropping old %s from a failed read-first PDF`, async (outcome) => {
      // Mutation: unrequested-preview-accepted, restoring the checking-only
      // model guard. These events come through the real encrypted Conn path.
      vi.useFakeTimers();
      const { conn, sent, events } = await connected({ readAnswerTimeoutMs: 100, previewAnswerTimeoutMs: 1000 });
      let state: AppState = { ...initialState, navigation: { ...initialState.navigation, openModel: 'm1' } };
      const dispatch = (event: AppEvent) => {
        const next = apply(state, event);
        state = next.state;
        for (const effect of next.effects) {
          if (effect.kind === 'send-read') conn.sendRead(effect.modelId, effect.path, effect.offset);
          else if (effect.kind === 'send-preview') conn.sendPreview(effect.modelId, effect.path);
          else if (effect.kind !== 'report-error') throw new Error(`Unexpected effect: ${effect.kind}`);
        }
        return next;
      };
      conn.on(dispatch);
      // Observe the actual family slots as well as their encrypted replies.
      const slots = (conn as unknown as { files: {
        pendingReads: Map<string, { modelId: string; path: string }>;
        pendingPreviews: Map<string, { modelId: string; path: string }>;
      } }).files;
      const open = (path: string, size?: number) => dispatch({
        kind: 'ui-open-file', modelId: 'm1', path, from: { kind: 'chat' }, screen: path, size,
      });
      const answerPreview = (nonce: string, token: string) => deliverDirectFrame(conn, outcome === 'ready'
        ? { type: 'preview_ready', body: { model_id: 'm1', nonce, token, kind: 'pdf' } }
        : { type: 'request_refused', body: { command: 'preview', nonce } });
      try {
        open('a.pdf', 10);
        const first = previewNonce(sent);
        dispatch({ kind: 'ui-file-back' });
        expect(open('b.pdf').effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'b.pdf' }]);
        const read = [...slots.pendingReads.keys()][0]!;
        expect(slots.pendingReads.get(read)).toMatchObject({ modelId: 'm1', path: 'b.pdf' });
        expect(slots.pendingPreviews.get(first)).toMatchObject({ modelId: 'm1', path: 'a.pdf' });
        expect(state.navigation.preview).toMatchObject({ path: 'b.pdf', checking: true });

        if (settlement === 'deadline') vi.advanceTimersByTime(100);
        else deliverDirectFrame(conn, settlement === 'request-refused'
          ? { type: 'request_refused', body: { command: 'read', nonce: read } }
          : { type: 'file_window', body: { model_id: 'm1', path: 'b.pdf', nonce: read } });
        expect(events.at(-1)).toMatchObject(settlement === 'parse-error'
          ? { kind: 'error', about: 'files' } : { kind: 'read-unanswered', modelId: 'm1', path: 'b.pdf' });
        expect(slots.pendingReads.size).toBe(0);
        expect([...slots.pendingPreviews.keys()]).toEqual([first]);
        expect(previewFramesIn(sent)).toHaveLength(1);
        expect(state.navigation.preview).toMatchObject({ path: 'b.pdf', unanswered: true });
        expect(state.navigation.preview?.checking).toBeUndefined();
        const failed = state;

        answerPreview(first, 'a-token');
        expect(events.at(-1)).toEqual(outcome === 'ready'
          ? { kind: 'preview-ready', modelId: 'm1', token: 'a-token', previewKind: 'pdf' }
          : { kind: 'preview-unanswered', modelId: 'm1', path: 'a.pdf' });
        expect(slots.pendingPreviews.size).toBe(0);
        expect(state).toBe(failed);
        expect(state.navigation.preview?.token).toBeUndefined();

        // A fresh open whose read succeeds does ask for preview. Even zero is
        // a known size; its own first ready or refused answer must still land.
        dispatch({ kind: 'ui-file-back' });
        open('b.pdf');
        deliverDirectFrame(conn, { type: 'file_window', body: {
          model_id: 'm1', path: 'b.pdf', nonce: [...slots.pendingReads.keys()][0],
          total: 0, offset: 0, length: 0, text: '', refused: 'not_text',
        } });
        expect(slots.pendingReads.size).toBe(0);
        const second = previewNonce(sent, 1);
        expect(slots.pendingPreviews.get(second)?.path).toBe('b.pdf');
        answerPreview(second, 'b-token');
        expect(state.navigation.preview).toMatchObject(outcome === 'ready'
          ? { path: 'b.pdf', total: 0, token: 'b-token' } : { path: 'b.pdf', total: 0, unanswered: true });
        expect(slots.pendingPreviews.size).toBe(0);
      } finally { conn.dispose(); }
    });
  }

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

  // Additional options must not be interpreted as preview grants.
  it('signs the file it asks for and no option beside it', async () => {
    const { conn, sent } = await connected();
    conn.sendPreview('m1', 'report.pdf');
    const [payload] = previewFramesIn(sent)
      .map((f) => JSON.parse(f.body.payload) as Record<string, unknown>);
    expect(Object.keys(payload!).sort()).toEqual(['action', 'issued_at', 'model_id', 'nonce', 'path']);
    conn.dispose();
  });

  // An unsupported legacy `html` reply must leave the request pending until a valid
  // answer or its deadline.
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

  // Lost replies still need a deadline even though known server failures
  // now answer immediately with their cause.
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

  // The resident-accessible control-plane link cannot publish on `update`, but that
  // upstream restriction does not make another channel a valid preview reply.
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

for (const reason of ['too_large', 'not_found', 'not_a_file', 'not_previewable', 'unavailable', 'future_reason']) {
  it(`ends a refused preview immediately with ${reason}, before its deadline`, async () => {
    vi.useFakeTimers();
    const {conn, events, cache} = await connected();
    const nonce = conn.sendPreview('m1', 'a.pdf');
    const before = cache.frames('control');
    deliverDirectFrame(conn, {type: 'preview_refused', body: {nonce, reason}});
    expect(events.at(-1)).toEqual({kind: 'preview-refused', modelId: 'm1', path: 'a.pdf', reason});
    expect(cache.frames('control')).toEqual(before);
    expect(events.filter(e => e.kind === 'error')).toEqual([]);
    const answered = [...events];
    deliverDirectFrame(conn, {type: 'request_refused', body: {command: 'preview', nonce}});
    vi.advanceTimersByTime(20_000);
    expect(events).toEqual(answered);
    conn.dispose();
  });
}

it('a lone request_refused still ends a preview immediately', async () => {
  vi.useFakeTimers();
  const {conn, events} = await connected();
  const nonce = conn.sendPreview('m1', 'a.pdf');
  deliverDirectFrame(conn, {type: 'request_refused', body: {command: 'preview', nonce}});
  expect(events.at(-1)).toEqual({kind: 'preview-unanswered', modelId: 'm1', path: 'a.pdf'});
  conn.dispose();
});

it.each([
  ['too_large', 'This file is too large to show.'],
  ['not_found', 'Nothing is there any more.'],
  ['not_a_file', 'This file could not be shown as a document.'],
  ['not_previewable', 'This file could not be shown as a document.'],
  ['unavailable', 'Couldn’t open. Try again.'],
  ['future_reason', 'Couldn’t open. Try again.'],
])('renders preview refusal %s with its cause or the fallback', async (reason, sentence) => {
  const {renderPreview} = await import('../src/views/preview.js');
  const root = document.createElement('div');
  renderPreview(root, {modelId: 'm1', path: 'a.pdf', from: {kind: 'chat'}, refused: reason},
    {onFileBack() {}, onPdfFailed() {}});
  expect(root.querySelector('[data-preview-state="refused"]')?.textContent).toBe(sentence);
});
