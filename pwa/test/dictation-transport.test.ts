import { describe, expect, it, vi } from 'vitest';
import { DictationTransport, DictationTransportError, MAX_PCM_BYTES } from '../src/dictation-transport.js';

function conn() {
  return {
    sendDictateBegin: vi.fn(() => 'nonce'),
    retireDictation: vi.fn(),
  };
}

function requestBytes(body: BodyInit | null | undefined): Uint8Array {
  if (body instanceof Uint8Array) return body.slice();
  if (body instanceof ArrayBuffer) return new Uint8Array(body).slice();
  throw new Error('expected a byte request body');
}

describe('DictationTransport', () => {
  it('buffers before ready, serializes exact chunks, and sends the short tail before finish', async () => {
    const c = conn();
    const calls: Array<{ url: string; init: RequestInit }> = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      calls.push({ url, init }); return new Response(null, { status: 204 });
    });
    const t = new DictationTransport({
      modelId: 'm', requestId: 'r', conn: c, fetch: fetcher,
    });
    t.begin('', '');
    const original = new Uint8Array(16_003).fill(7);
    t.append(original);
    original.fill(9);
    t.acceptReady('a/b');
    await t.finish();
    expect(calls.map((x) => [x.url, x.init.method])).toEqual([
      ['/dictation/a%2Fb/chunk/0', 'POST'],
      ['/dictation/a%2Fb/chunk/1', 'POST'],
      ['/dictation/a%2Fb/finish/2', 'POST'],
    ]);
    expect([...requestBytes(calls[0]!.init.body)]).toEqual(new Array(16_000).fill(7));
    expect(requestBytes(calls[1]!.init.body)).toHaveLength(3);
    expect(calls.every((x) => x.init.cache === 'no-store')).toBe(true);
    expect(c.retireDictation).not.toHaveBeenCalled();
  });

  it('retries one ambiguous chunk with identical sequence and bytes, but never retries finish', async () => {
    const c = conn();
    let n = 0;
    const bodies: BodyInit[] = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      if (url.includes('/chunk/')) {
        if (!init.body) throw new Error('missing chunk body');
        bodies.push(init.body);
        if (n++ === 0) throw new TypeError('network');
        return new Response(null, { status: 204 });
      }
      if (init.method === 'DELETE') return new Response(null, { status: 204 });
      throw new TypeError('finish ambiguity');
    });
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', ''); t.acceptReady('tok'); t.append(new Uint8Array(16_000).fill(3));
    await expect(t.finish()).rejects.toMatchObject({ code: 'network' });
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toBe(bodies[0]);
    expect(requestBytes(bodies[1])).toEqual(requestBytes(bodies[0]));
    expect(fetcher.mock.calls.filter(([url]) => String(url).includes('/finish/'))).toHaveLength(1);
    expect(fetcher.mock.calls.filter(([url]) => String(url) === '/dictation/tok')).toHaveLength(1);
  });

  it('does not retry an HTTP refusal and reports only a fixed typed error', async () => {
    const c = conn();
    const fetcher = vi.fn(async (_url: string, init: RequestInit) =>
      init.method === 'DELETE' ? new Response(null, { status: 204 }) : new Response('secret response', { status: 429 }));
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', ''); t.acceptReady('secret-token'); t.append(new Uint8Array(16_000));
    const error = await t.finish().catch((e: unknown) => e) as DictationTransportError;
    expect(error).toBeInstanceOf(DictationTransportError);
    expect(error.code).toBe('http');
    expect(error.message).not.toContain('secret');
    expect(fetcher).toHaveBeenCalledTimes(2);
  });

  it('cancels before or after ready, ignores late ready, retires correlation, and bounds bytes', async () => {
    const c = conn();
    const fetcher = vi.fn(async () => new Response(null, { status: 204 }));
    const early = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    early.begin('', ''); await early.cancel(); early.acceptReady('late'); early.append(new Uint8Array(1));
    expect(fetcher).not.toHaveBeenCalled();
    expect(c.retireDictation).toHaveBeenCalledWith('m', 'r');

    const ready = new DictationTransport({ modelId: 'm2', requestId: 'r2', conn: c, fetch: fetcher });
    ready.begin('', ''); ready.acceptReady('tok'); await ready.cancel();
    expect(fetcher).toHaveBeenCalledWith('/dictation/tok', expect.objectContaining({ method: 'DELETE' }));

    const bounded = new DictationTransport({ modelId: 'm3', requestId: 'r3', conn: c, fetch: fetcher });
    bounded.begin('', ''); bounded.append(new Uint8Array(MAX_PCM_BYTES));
    expect(() => bounded.append(new Uint8Array(1))).toThrow(/ceiling/);
  });

  it('aborts an in-flight chunk without retrying it and uses DELETE, never Finish', async () => {
    const c = conn();
    const urls: string[] = [];
    const fetcher = vi.fn((url: string, init: RequestInit): Promise<Response> => {
      urls.push(url);
      if (init.method === 'DELETE') return Promise.resolve(new Response(null, { status: 204 }));
      return new Promise((_resolve, reject) => {
        init.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
      });
    });
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', ''); t.acceptReady('tok'); t.append(new Uint8Array(16_000));
    const finishing = t.finish();
    await Promise.resolve();
    await t.cancel();
    await expect(finishing).rejects.toMatchObject({ code: 'cancelled' });
    expect(urls.filter((url) => url.includes('/chunk/'))).toHaveLength(1);
    expect(urls.some((url) => url.includes('/finish/'))).toBe(false);
    expect(urls.filter((url) => url === '/dictation/tok')).toHaveLength(1);
  });

  it('deletes once after the safe chunk retry is also ambiguous', async () => {
    const c = conn();
    const calls: Array<[string, string | undefined]> = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      calls.push([url, init.method]);
      if (init.method === 'DELETE') return new Response(null, { status: 204 });
      throw new TypeError('network');
    });
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', ''); t.acceptReady('tok'); t.append(new Uint8Array(16_000));
    await expect(t.finish()).rejects.toMatchObject({ code: 'network' });
    expect(calls.filter(([url]) => url.includes('/chunk/0'))).toHaveLength(2);
    expect(calls.filter(([url, method]) => url === '/dictation/tok' && method === 'DELETE')).toHaveLength(1);
    expect(calls.some(([url]) => url.includes('/finish/'))).toBe(false);
  });

  it('freezes PCM on first finish and shares one finish promise and request', async () => {
    const c = conn();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const calls: string[] = [];
    const fetcher = vi.fn(async (url: string) => {
      calls.push(url);
      if (url.includes('/chunk/0')) await gate;
      return new Response(null, { status: 204 });
    });
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', ''); t.acceptReady('tok'); t.append(new Uint8Array(16_003).fill(4));
    const first = t.finish();
    const second = t.finish();
    expect(second).toBe(first);
    expect(() => t.append(Uint8Array.of(9))).toThrow(/state/);
    release();
    await Promise.all([first, second]);
    expect(calls.filter((url) => url.includes('/chunk/1'))).toHaveLength(1);
    expect(calls.filter((url) => url.includes('/finish/2'))).toHaveLength(1);
  });

  it('retains a finished capability for bounded cancel, while settle clears it without DELETE', async () => {
    const c = conn();
    const calls: Array<[string, string | undefined]> = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      calls.push([url, init.method]); return new Response(null, { status: 204 });
    });
    const cancelled = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    cancelled.begin('', ''); cancelled.acceptReady('tok'); await cancelled.finish();
    await Promise.all([cancelled.cancel(), cancelled.cancel()]);
    expect(calls.filter(([url, method]) => url === '/dictation/tok' && method === 'DELETE')).toHaveLength(1);

    calls.length = 0;
    const settled = new DictationTransport({ modelId: 'm2', requestId: 'r2', conn: c, fetch: fetcher });
    settled.begin('', ''); settled.acceptReady('tok2'); await settled.finish();
    settled.settle();
    await settled.cancel();
    expect(calls.some(([, method]) => method === 'DELETE')).toBe(false);
    expect(c.retireDictation).toHaveBeenCalledWith('m2', 'r2');
  });

  it('settles an admission failure before ready without hanging or sending DELETE', async () => {
    const c = conn();
    const fetcher = vi.fn(async () => new Response(null, { status: 204 }));
    const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
    t.begin('', '');
    const finishing = t.finish();
    t.settle();
    await expect(finishing).rejects.toMatchObject({ code: 'cancelled' });
    expect(fetcher).not.toHaveBeenCalled();
    expect(() => t.append(Uint8Array.of(1))).toThrow(/state/);
  });

  it('stores tiny pre-ready appends without recopying prefixes or exceeding owned capacity', async () => {
    const c = conn();
    const stats: Array<{ retainedBytes: number; retainedCapacityBytes: number; copiedBytes: number }> = [];
    const bodies: Uint8Array[] = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      if (url.includes('/chunk/')) bodies.push(requestBytes(init.body));
      return new Response(null, { status: 204 });
    });
    const t = new DictationTransport({
      modelId: 'm', requestId: 'r', conn: c, fetch: fetcher,
      observeStorage: (value) => stats.push(value),
    });
    t.begin('', '');
    for (let i = 0; i < 20_003; i += 1) t.append(Uint8Array.of(i & 0xff));
    t.acceptReady('tok'); await t.finish();
    expect(stats.length).toBeGreaterThan(20_000);
    expect(Math.max(...stats.map((x) => x.retainedBytes))).toBeLessThanOrEqual(MAX_PCM_BYTES);
    expect(stats.every((x) => typeof x.retainedCapacityBytes === 'number')).toBe(true);
    expect(Math.max(...stats.map((x) => x.retainedCapacityBytes))).toBeLessThanOrEqual(MAX_PCM_BYTES);
    expect(Math.max(...stats.map((x) => x.copiedBytes))).toBeLessThanOrEqual(20_003);
    expect(Uint8Array.from(bodies.flatMap((b) => [...b])))
      .toEqual(Uint8Array.from({ length: 20_003 }, (_, i) => i & 0xff));
  });

  it('keeps MAX-1 bytes within allocated capacity and sends an exact zero-copy tail', async () => {
    const c = conn();
    const stats: Array<{ retainedBytes: number; retainedCapacityBytes: number; copiedBytes: number }> = [];
    const bodies: Array<{ original: BodyInit; bytes: Uint8Array }> = [];
    const fetcher = vi.fn(async (url: string, init: RequestInit) => {
      if (url.includes('/chunk/')) {
        if (!init.body) throw new Error('missing chunk body');
        bodies.push({ original: init.body, bytes: requestBytes(init.body) });
      }
      return new Response(null, { status: 204 });
    });
    const t = new DictationTransport({
      modelId: 'm', requestId: 'r', conn: c, fetch: fetcher,
      observeStorage: (value) => stats.push(value),
    });
    const pcm = Uint8Array.from({ length: MAX_PCM_BYTES - 1 }, (_, i) => i & 0xff);
    t.begin('', ''); t.append(pcm); t.acceptReady('tok'); await t.finish();

    expect(stats.every((x) => typeof x.retainedCapacityBytes === 'number')).toBe(true);
    expect(Math.max(...stats.map((x) => x.retainedCapacityBytes))).toBeLessThanOrEqual(MAX_PCM_BYTES);
    expect(bodies.at(-1)!.original).toBeInstanceOf(Uint8Array);
    expect((bodies.at(-1)!.original as Uint8Array).buffer.byteLength).toBe(16_000);
    expect(bodies.at(-1)!.bytes).toHaveLength(15_999);
    expect(bodies.reduce((total, body) => total + body.bytes.byteLength, 0)).toBe(MAX_PCM_BYTES - 1);
    expect(bodies.at(-1)!.bytes).toEqual(pcm.subarray(pcm.length - 15_999));
  });

  it.each(['cancel', 'settle'] as const)(
    'does not let a late Finish response overwrite %s',
    async (terminal) => {
      const c = conn();
      let resolveFinish!: (response: Response) => void;
      let markFinishStarted!: () => void;
      const finishStarted = new Promise<void>((resolve) => { markFinishStarted = resolve; });
      const finishResponse = new Promise<Response>((resolve) => { resolveFinish = resolve; });
      const calls: Array<[string, string | undefined]> = [];
      const fetcher = vi.fn((url: string, init: RequestInit): Promise<Response> => {
        calls.push([url, init.method]);
        if (url.includes('/finish/')) {
          markFinishStarted();
          return finishResponse; // Deliberately ignores AbortSignal.
        }
        return Promise.resolve(new Response(null, { status: 204 }));
      });
      const t = new DictationTransport({ modelId: 'm', requestId: 'r', conn: c, fetch: fetcher });
      t.begin('', ''); t.acceptReady('tok');
      const finishing = t.finish();
      const sameFinish = t.finish();
      expect(sameFinish).toBe(finishing);
      await finishStarted;
      if (terminal === 'cancel') await t.cancel();
      else t.settle();
      resolveFinish(new Response(null, { status: 204 }));

      await expect(finishing).rejects.toMatchObject({ code: 'cancelled' });
      await expect(sameFinish).rejects.toMatchObject({ code: 'cancelled' });
      expect(calls.filter(([url, method]) => url === '/dictation/tok' && method === 'DELETE'))
        .toHaveLength(terminal === 'cancel' ? 1 : 0);
      await t.cancel();
      expect(calls.filter(([url, method]) => url === '/dictation/tok' && method === 'DELETE'))
        .toHaveLength(terminal === 'cancel' ? 1 : 0);
    },
  );
});
