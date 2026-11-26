import { test, expect, vi, describe, afterEach } from 'vitest';
import type { ConnEvent } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { EDIT_MAX_BYTES, WRITE_PART_FRAME_BYTES } from '../src/model/editor-limits.js';
import { splitForUpload, fitsWithWorstCase } from '../src/upload.js';
import { signedBody } from '../src/identity.js';
import { pairedConn as paired, readReader, serverSend } from './helpers/conn-fixture.js';

// The signer, counted: measuring a part must not sign it.
vi.mock('../src/identity.js', async (actual) => {
  const real = await actual<typeof import('../src/identity.js')>();
  return { ...real, signedBody: vi.fn(real.signedBody) };
});

afterEach(() => { vi.useRealTimers(); });

const SHA = 'a'.repeat(64);
const part = (over: Record<string, unknown> = {}) => ({
  modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', part: 0, parts: 2, baseSha256: SHA, text: 'hi', ...over,
});
const answer = (body: Record<string, unknown>): Frame => ({
  v: PROTO_V, channel: 'control', seq: 0, ts: 1, type: 'file_write', content_type: 'application/json', body,
});
/** The paired connection with a sender for server frames and a reader of what it sent. */
function pairedConn(opts: { writeAnswerTimeoutMs?: number } = {}) {
  const p = paired(opts);
  const frames = readReader(p.sent, p.serverSession, null);
  return {
    ...p, frames,
    deliver: (frame: Frame) => serverSend(p.feed, p.serverSession, { op: 'frame', frame }),
  };
}
const writes = (events: ConnEvent[]) => events.filter((e) => e.kind === 'file-write');

describe('saving a file in parts', () => {
  test('a part is a signed write_file frame with exactly the agreed fields', () => {
    const { conn, frames } = pairedConn();
    const nonce = conn.sendWritePart(part());
    const f = frames().find((x) => x.type === 'write_file')!;
    expect(f.channel).toBe('control');
    const body = f.body as { payload: string; sig: string };
    expect(body.sig).toBeTruthy();
    const payload = JSON.parse(body.payload) as Record<string, unknown>;
    expect(Object.keys(payload).sort()).toEqual([
      'action', 'base_sha256', 'issued_at', 'model_id', 'nonce', 'part', 'parts', 'path', 'text', 'upload_id',
    ]);
    expect(payload).toMatchObject({
      action: 'write_file', model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, parts: 2,
      base_sha256: SHA, text: 'hi', nonce,
    });
    conn.dispose();
  });

  test('each part has its own nonce', () => {
    const { conn } = pairedConn();
    expect(conn.sendWritePart(part())).not.toBe(conn.sendWritePart(part({ part: 1 })));
    conn.dispose();
  });

  test('an answer becomes a file-write event for the part, passing the hash through', () => {
    const { conn, events, deliver } = pairedConn();
    const n0 = conn.sendWritePart(part());
    deliver(answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, nonce: n0, outcome: 'received' }));
    const n1 = conn.sendWritePart(part({ part: 1 }));
    const zeros = '0'.repeat(64);
    deliver(answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 1, nonce: n1, outcome: 'changed', sha256: zeros }));
    expect(writes(events)).toEqual([
      { kind: 'file-write', modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', part: 0, outcome: 'received' },
      { kind: 'file-write', modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', part: 1, outcome: 'changed', sha256: zeros },
    ]);
    conn.dispose();
  });

  test('a refusal carries its reason', () => {
    const { conn, events, deliver } = pairedConn();
    const n = conn.sendWritePart(part());
    deliver(answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, nonce: n, outcome: 'refused', reason: 'read_only' }));
    expect(writes(events)[0]).toMatchObject({ outcome: 'refused', reason: 'read_only' });
    conn.dispose();
  });

  test('an answer to an unknown nonce is dropped, and a repeat answer is not delivered twice', () => {
    const { conn, events, deliver } = pairedConn();
    deliver(answer({ model_id: 'm1', path: 'p', upload_id: 'ab', part: 0, nonce: 'nope', outcome: 'received' }));
    const n = conn.sendWritePart(part());
    const a = answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, nonce: n, outcome: 'received' });
    deliver(a);
    deliver(a);
    expect(writes(events)).toHaveLength(1);
    conn.dispose();
  });

  test('a missing answer emits write-unanswered once', () => {
    vi.useFakeTimers();
    const { conn, events, deliver } = pairedConn({ writeAnswerTimeoutMs: 1000 });
    conn.sendWritePart(part({ part: 3 }));
    vi.advanceTimersByTime(5000);
    expect(events.filter((e) => e.kind === 'write-unanswered')).toEqual([
      { kind: 'write-unanswered', modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', part: 3 },
    ]);
    conn.dispose();
  });

  test('an answer cancels the deadline', () => {
    vi.useFakeTimers();
    const { conn, events, deliver } = pairedConn({ writeAnswerTimeoutMs: 1000 });
    const n = conn.sendWritePart(part());
    deliver(answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, nonce: n, outcome: 'received' }));
    vi.advanceTimersByTime(5000);
    expect(events.filter((e) => e.kind === 'write-unanswered')).toEqual([]);
    conn.dispose();
  });

  test('a malformed answer is an error about files, like a read', () => {
    vi.useFakeTimers();
    const { conn, events, deliver } = pairedConn();
    const n = conn.sendWritePart(part());
    deliver(answer({ model_id: 'm1', path: 'a/b.txt', upload_id: 'ab12', part: 0, nonce: n, outcome: 'saved' }));
    expect(writes(events)).toEqual([]);
    expect(events.filter((e) => e.kind === 'error')).toMatchObject([{ about: 'files' }]);
    // Exactly one terminal event follows, and the deadline adds no second.
    const unanswered = () => events.filter((e) => e.kind === 'write-unanswered');
    expect(unanswered()).toEqual([{ kind: 'write-unanswered', modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', part: 0 }]);
    vi.advanceTimersByTime(60_000);
    expect(unanswered()).toHaveLength(1);
    conn.dispose();
  });

  test('a part over the frame limit is refused and nothing is sent', () => {
    const { conn, frames } = pairedConn();
    expect(() => conn.sendWritePart(part({ text: 'x'.repeat(WRITE_PART_FRAME_BYTES) }))).toThrow();
    expect(frames().filter((f) => f.type === 'write_file')).toEqual([]);
    conn.dispose();
  });

  test('a part measured with worst-case numbers still fits when sent as part 9 of 10 or 10 of 10', () => {
    const { conn, frames } = pairedConn();
    const text = 'y'.repeat(WRITE_PART_FRAME_BYTES * 3);
    const base = { modelId: 'm1', path: 'a/b.txt', uploadId: 'ab12', baseSha256: SHA };
    const parts = splitForUpload(text, fitsWithWorstCase((p) => conn.writeFits(p), base));
    expect(parts.length).toBeGreaterThanOrEqual(4);
    // Send each part with the real numbers, and again as if there were ten.
    parts.forEach((t, i) => {
      expect(conn.writeFits({ ...base, part: i, parts: parts.length, text: t })).toBe(true);
      expect(conn.writeFits({ ...base, part: 9, parts: 10, text: t })).toBe(true);
      conn.sendWritePart({ ...base, part: 9, parts: 10, text: t });
    });
    expect(frames().filter((f) => f.type === 'write_file')).toHaveLength(parts.length);
    conn.dispose();
  });

  // Leaving a large file prepares its save inside the tap. Signing every
  // probe, and probing the whole remainder before each part, froze the phone
  // for seconds at this size.
  test('splitting a save of EDIT_MAX_BYTES signs nothing while measuring, and every part fits when signed', () => {
    const { conn, frames } = pairedConn();
    const text = 'abcdefghi\n'.repeat(EDIT_MAX_BYTES / 10 + 1).slice(0, EDIT_MAX_BYTES);
    const base = { modelId: 'm1', path: 'a/b.txt', baseSha256: SHA };
    const probed: number[] = [];
    const fits = fitsWithWorstCase((p) => { probed.push(p.text.length); return conn.writeFits(p); },
      { ...base, uploadId: '0'.repeat(32) });
    const signs = vi.mocked(signedBody);
    signs.mockClear();
    // The split is what measures. The hash beside it in `prepareSave` signs nothing.
    const save = { uploadId: 'cd'.repeat(16), parts: splitForUpload(text, fits) };
    expect(signs).not.toHaveBeenCalled();
    // No probe is longer than a frame could ever hold.
    expect(Math.max(...probed)).toBeLessThanOrEqual(WRITE_PART_FRAME_BYTES);
    expect(save.parts.join('')).toBe(text);
    // Each part is still as long as a frame allows: one more character would not fit.
    let at = 0;
    save.parts.slice(0, -1).forEach((t) => {
      at += t.length;
      expect(fits(t + text[at]!)).toBe(false);
    });
    // Every part is as long as a frame allows, so a sample shows they fit
    // when signed: a part over the limit throws rather than sending.
    const sample = [...new Set([0, 1, Math.floor(save.parts.length / 2), save.parts.length - 1])];
    for (const i of sample) {
      conn.sendWritePart({ ...base, uploadId: save.uploadId, part: i, parts: save.parts.length, text: save.parts[i]! });
    }
    expect(signs).toHaveBeenCalledTimes(sample.length);
    expect(frames().filter((f) => f.type === 'write_file')).toHaveLength(sample.length);
    conn.dispose();
  });

  test('writeFits measures the whole signed frame against the limit', () => {
    const { conn } = pairedConn();
    expect(conn.writeFits(part({ text: 'x'.repeat(1000) }))).toBe(true);
    expect(conn.writeFits(part({ text: 'x'.repeat(WRITE_PART_FRAME_BYTES) }))).toBe(false);
    // Escaping makes the same character count larger on the wire.
    const n = WRITE_PART_FRAME_BYTES - 1500;
    expect(conn.writeFits(part({ text: 'x'.repeat(n / 2) }))).toBe(true);
    expect(conn.writeFits(part({ text: '"'.repeat(n / 2) }))).toBe(false);
    conn.dispose();
  });
});
