import { describe, expect, it, vi } from 'vitest';
import { MEDIA_SETTLED_EVENT, startPcmCapture, type CapturePlatform } from '../src/audio-capture.js';

async function waitForListener(messages: Array<unknown>): Promise<void> {
  for (let i = 0; i < 20 && messages.length === 0; i += 1) await Promise.resolve();
  expect(messages.length).toBeGreaterThan(0);
}

function platform() {
  const messages: Array<(e: MessageEvent) => void> = [];
  const trackListeners = new Map<string, () => void>();
  const contextListeners = new Map<string, () => void>();
  const track = { readyState: 'live', muted: false, stop: vi.fn(),
    addEventListener: vi.fn((kind: string, cb: () => void) => trackListeners.set(kind, cb)) };
  const stream = { getAudioTracks: () => [track], getTracks: () => [track] };
  const context = {
    state: 'running', sampleRate: 48_000, resume: vi.fn(() => Promise.resolve()), close: vi.fn(() => Promise.resolve()),
    audioWorklet: { addModule: vi.fn(() => Promise.resolve()) },
    createMediaStreamSource: vi.fn(() => ({ connect: vi.fn(), disconnect: vi.fn() })),
    destination: {}, addEventListener: vi.fn((kind: string, cb: () => void) => contextListeners.set(kind, cb)),
  };
  const port = {
    postMessage: vi.fn((m: { type: string; id?: number }) => {
      if (m.type === 'flush') queueMicrotask(() => {
        messages.forEach((cb) => cb({ data: { type: 'pcm', buffer: new Uint8Array([1, 2]).buffer } } as MessageEvent));
        messages.forEach((cb) => cb({ data: { type: 'flushed', id: m.id } } as MessageEvent));
      });
    }),
    addEventListener: vi.fn((_kind: string, cb: (e: MessageEvent) => void) => messages.push(cb)),
    start: vi.fn(),
  };
  const node = { port, connect: vi.fn(), disconnect: vi.fn() };
  const p: CapturePlatform = {
    createAudioContext: vi.fn(() => context),
    getUserMedia: vi.fn(() => Promise.resolve(stream)),
    createWorkletNode: vi.fn(() => node),
    deadlineMs: 100,
  } as unknown as CapturePlatform;
  return { p, context, track, node, messages, trackListeners, contextListeners };
}

describe('startPcmCapture', () => {
  it('starts gesture-sensitive operations synchronously and resolves only after ready', async () => {
    const x = platform();
    const sessionPromise = startPcmCapture(vi.fn(), x.p);
    expect(x.p.createAudioContext).toHaveBeenCalled();
    expect(x.context.resume).toHaveBeenCalled();
    expect(x.p.getUserMedia).toHaveBeenCalled();
    await waitForListener(x.messages);
    let settled = false; sessionPromise.then(() => { settled = true; });
    await Promise.resolve(); expect(settled).toBe(false);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    await expect(sessionPromise).resolves.toBeDefined();
  });

  it('flushes delayed PCM before stop resolves and cleans every resource once', async () => {
    const x = platform();
    const chunks: Uint8Array[] = [];
    const pending = startPcmCapture((b) => chunks.push(b), x.p);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    const s = await pending;
    await Promise.all([s.stop(), s.stop()]);
    expect(chunks).toEqual([new Uint8Array([1, 2])]);
    expect(x.track.stop).toHaveBeenCalledTimes(1);
    expect(x.context.close).toHaveBeenCalledTimes(1);
    expect(x.node.disconnect).toHaveBeenCalledTimes(1);
  });

  it('permission denial and a missing ready acknowledgement release resources', async () => {
    vi.useFakeTimers();
    const x = platform();
    (x.p.getUserMedia as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error('denied'));
    await expect(startPcmCapture(vi.fn(), x.p)).rejects.toThrow();
    expect(x.context.close).toHaveBeenCalled();

    const y = platform();
    const pending = startPcmCapture(vi.fn(), y.p);
    const assertion = expect(pending).rejects.toThrow(/timeout/);
    await vi.advanceTimersByTimeAsync(101);
    await assertion;
    expect(y.track.stop).toHaveBeenCalled();
    vi.useRealTimers();
  });

  it('exposes a normal exactly-once interruption promise for track loss', async () => {
    const x = platform();
    const pending = startPcmCapture(vi.fn(), x.p);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    const session = await pending;
    x.track.muted = true;
    x.trackListeners.get('mute')?.();
    x.trackListeners.get('ended')?.();
    await expect(session.interrupted).resolves.toBe('track');
    expect(x.track.stop).toHaveBeenCalledTimes(1);
    expect(x.context.close).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['context', (x: ReturnType<typeof platform>) => {
      x.context.state = 'suspended'; x.contextListeners.get('statechange')?.();
    }],
    ['worklet', (x: ReturnType<typeof platform>) => {
      x.messages.forEach((cb) => cb({ data: { type: 'error' } } as MessageEvent));
    }],
  ] as const)('reports %s interruption after readiness', async (reason, interrupt) => {
    const x = platform();
    const pending = startPcmCapture(vi.fn(), x.p);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    const session = await pending;
    interrupt(x);
    await expect(session.interrupted).resolves.toBe(reason);
    expect(x.track.stop).toHaveBeenCalledTimes(1);
  });

  it('turns an onChunk exception into an observable consumer interruption and cleanup', async () => {
    const x = platform();
    const pending = startPcmCapture(() => { throw new Error('consumer bug'); }, x.p);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    const session = await pending;
    x.messages.forEach((cb) => cb({
      data: { type: 'pcm', buffer: new Uint8Array([1, 2]).buffer },
    } as MessageEvent));
    await expect(session.interrupted).resolves.toBe('consumer');
    expect(x.track.stop).toHaveBeenCalledTimes(1);
  });

  it.each(['stop', 'cancel'] as const)('%s does not emit a stale interruption', async (operation) => {
    const x = platform();
    const pending = startPcmCapture(vi.fn(), x.p);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));
    const session = await pending;
    const interrupted = vi.fn();
    void session.interrupted.then(interrupted);
    await session[operation]();
    x.trackListeners.get('ended')?.();
    x.context.state = 'closed';
    x.contextListeners.get('statechange')?.();
    await Promise.resolve(); await Promise.resolve();
    expect(interrupted).not.toHaveBeenCalled();
  });

  // The iOS permission sheet can close without a viewport event, leaving the session
  // column displaced. Emit `MEDIA_SETTLED_EVENT` once per granted or refused permission
  // answer so the column can restore its position.
  // A repeated permission sheet displaced the screen downward, and allowing access
  // did not restore its position.
  // Count events reaching `window` per answer.
  it('getUserMedia settling, granted or refused, is announced once on window', async () => {
    const target = new EventTarget();
    vi.stubGlobal('window', target);
    try {
      let count = 0;
      target.addEventListener(MEDIA_SETTLED_EVENT, () => { count += 1; });

      const granted = platform();
      let grant!: (s: unknown) => void;
      const grantedMedia = new Promise((resolve) => { grant = resolve; });
      (granted.p.getUserMedia as ReturnType<typeof vi.fn>).mockReturnValueOnce(grantedMedia);
      const first = startPcmCapture(vi.fn(), granted.p);
      first.catch(() => { /* The fixture never reports ready. Its deadline rejects this promise. */ });
      expect(count).toBe(0);
      grant({ getAudioTracks: () => [granted.track], getTracks: () => [granted.track] });
      await grantedMedia;
      expect(count).toBe(1);

      count = 0;
      const refused = platform();
      const denial = new Error('denied');
      (refused.p.getUserMedia as ReturnType<typeof vi.fn>).mockRejectedValueOnce(denial);
      await expect(startPcmCapture(vi.fn(), refused.p)).rejects.toBe(denial);
      expect(count).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
