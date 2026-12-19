import { describe, expect, it, vi } from 'vitest';
import { MEDIA_SETTLED_EVENT, startPcmCapture, type CapturePlatform } from '../src/audio-capture.js';
import type { MicNote } from '../src/diagnostics/sources.js';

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

describe('startPcmCapture observed for diagnostics', () => {
  function observed() {
    const x = platform();
    const notes: MicNote[] = [];
    return { x, notes, observe: (note: MicNote) => { notes.push(note); } };
  }
  const ready = (x: ReturnType<typeof platform>) =>
    x.messages.forEach((cb) => cb({ data: { type: 'ready' } } as MessageEvent));

  // Mutation: note a step before it settles, or drop the context's state before resume.
  it('notes each step in order as it settles, with the context state before and after resume', async () => {
    const { x, notes, observe } = observed();
    x.context.state = 'suspended';
    x.context.resume.mockImplementation(() => { x.context.state = 'running'; return Promise.resolve(); });
    const pending = startPcmCapture(vi.fn(), x.p, observe);
    expect(x.p.getUserMedia).toHaveBeenCalled();
    expect(notes).toEqual([]);
    await waitForListener(x.messages);
    ready(x);
    await pending;
    expect(notes).toEqual([
      { stage: 'resume', outcome: 'ok', contextBefore: 'suspended', context: 'running' },
      { stage: 'media', outcome: 'ok' },
      { stage: 'track', outcome: 'ok', track: x.track },
      { stage: 'worklet-load', outcome: 'ok' },
      { stage: 'worklet-ready', outcome: 'ok', context: 'running', track: x.track },
    ]);
  });

  // Mutation: note the denial as some other step, or drop the thrown value.
  it('a denial is the media step failing with the thrown value, and the capture still rejects with it', async () => {
    const { x, notes, observe } = observed();
    const denied = new DOMException('denied', 'NotAllowedError');
    (x.p.getUserMedia as ReturnType<typeof vi.fn>).mockRejectedValueOnce(denied);
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toBe(denied);
    expect(notes).toEqual([
      { stage: 'resume', outcome: 'ok', contextBefore: 'running', context: 'running' },
      { stage: 'media', outcome: 'failed', error: denied },
    ]);
  });

  // Mutation: report a timeout for a step that had already settled.
  it('a timeout names the step that had not settled and changes no deadline', async () => {
    vi.useFakeTimers();
    try {
      const { x, notes, observe } = observed();
      (x.p.getUserMedia as ReturnType<typeof vi.fn>).mockReturnValueOnce(new Promise(() => {}));
      const pending = startPcmCapture(vi.fn(), x.p, observe);
      const assertion = expect(pending).rejects.toThrow('audio worklet timeout');
      await vi.advanceTimersByTimeAsync(99);
      expect(notes.map((note) => note.stage)).toEqual(['resume']);
      await vi.advanceTimersByTimeAsync(2);
      await assertion;
      expect(notes).toEqual([
        { stage: 'resume', outcome: 'ok', contextBefore: 'running', context: 'running' },
        { stage: 'media', outcome: 'timeout' },
      ]);

      const y = observed();
      const late = startPcmCapture(vi.fn(), y.x.p, y.observe);
      const lateAssertion = expect(late).rejects.toThrow('audio worklet timeout');
      await vi.advanceTimersByTimeAsync(101);
      await lateAssertion;
      expect(y.notes.at(-1)).toEqual({ stage: 'worklet-ready', outcome: 'timeout', context: 'running', track: y.x.track });
    } finally { vi.useRealTimers(); }
  });

  it.each([
    ['muted', (x: ReturnType<typeof platform>) => { x.track.muted = true; }],
    ['ended', (x: ReturnType<typeof platform>) => { x.track.readyState = 'ended'; }],
  ] as const)('a %s track is the track step failing with its state', async (_name, change) => {
    const { x, notes, observe } = observed();
    change(x);
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toThrow('microphone track is not live');
    expect(notes.at(-1)).toEqual({ stage: 'track', outcome: 'failed', track: x.track });
  });

  it('a stream with no audio track is the track step failing with none', async () => {
    const { x, notes, observe } = observed();
    (x.p.getUserMedia as ReturnType<typeof vi.fn>).mockResolvedValueOnce({ getAudioTracks: () => [], getTracks: () => [] });
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toThrow('microphone track is not live');
    expect(notes.at(-1)).toEqual({ stage: 'track', outcome: 'failed', track: null });
  });

  it('a context that is not running after resume is the context step failing with its state', async () => {
    const { x, notes, observe } = observed();
    x.context.state = 'interrupted';
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toThrow('audio context is not running');
    expect(notes.at(-1)).toEqual({ stage: 'context', outcome: 'failed', context: 'interrupted' });
  });

  it('a worklet that will not load, or a browser without one, is the worklet load failing', async () => {
    const { x, notes, observe } = observed();
    const broken = new DOMException('x', 'AbortError');
    x.context.audioWorklet.addModule.mockRejectedValueOnce(broken);
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toBe(broken);
    expect(notes.at(-1)).toEqual({ stage: 'worklet-load', outcome: 'failed', error: broken });

    const y = observed();
    Reflect.deleteProperty(y.x.context, 'audioWorklet');
    await expect(startPcmCapture(vi.fn(), y.x.p, y.observe)).rejects.toThrow('AudioWorklet is unavailable');
    expect(y.notes.at(-1)).toEqual({ stage: 'worklet-load', outcome: 'failed' });
  });

  // Mutation: read the states in the catch, after cleanup stopped and closed them.
  it('a worklet error before ready is the ready step failing, with the states it met before cleanup', async () => {
    const { x, notes, observe } = observed();
    x.track.stop.mockImplementation(() => { x.track.readyState = 'ended'; });
    x.context.close.mockImplementation(() => { x.context.state = 'closed'; return Promise.resolve(); });
    const pending = startPcmCapture(vi.fn(), x.p, observe);
    await waitForListener(x.messages);
    x.messages.forEach((cb) => cb({ data: { type: 'error' } } as MessageEvent));
    await expect(pending).rejects.toThrow('audio capture interrupted');
    expect(x.track.readyState).toBe('ended');
    expect(x.context.state).toBe('closed');
    expect(notes.filter((note) => note.stage === 'worklet-ready')).toEqual([{
      stage: 'worklet-ready', outcome: 'failed', error: new Error('audio capture interrupted'),
      context: 'running', track: { readyState: 'live', muted: false },
    }]);
  });

  // Mutation: let the context failure escape asynchronously, or skip its note.
  it('a context that cannot be made fails synchronously, as before, and is noted', () => {
    const { x, notes, observe } = observed();
    const unsupported = new DOMException('x', 'NotSupportedError');
    (x.p.createAudioContext as ReturnType<typeof vi.fn>).mockImplementationOnce(() => { throw unsupported; });
    expect(() => startPcmCapture(vi.fn(), x.p, observe)).toThrow(unsupported);
    expect(notes).toEqual([{ stage: 'context', outcome: 'failed', error: unsupported }]);
  });

  // Mutation: drop the context's states from a resume that throws at once.
  it('a resume that throws at once is the resume step failing with the context state before and after', async () => {
    const { x, notes, observe } = observed();
    const thrown = new DOMException('x', 'InvalidStateError');
    x.context.state = 'suspended';
    x.context.resume.mockImplementationOnce(() => { throw thrown; });
    await expect(startPcmCapture(vi.fn(), x.p, observe)).rejects.toBe(thrown);
    expect(notes).toEqual([
      { stage: 'resume', outcome: 'failed', error: thrown, contextBefore: 'suspended', context: 'suspended' },
    ]);
    expect(x.p.getUserMedia).not.toHaveBeenCalled();
  });

  // Mutation: read the context's state for diagnostics outside a guard.
  it('a context whose state cannot be read for diagnostics still starts', async () => {
    const x = platform();
    let reads = 0;
    Object.defineProperty(x.context, 'state', {
      get() { reads += 1; if (reads === 1) throw new Error('test state getter'); return 'running'; },
    });
    const pending = startPcmCapture(vi.fn(), x.p, () => {});
    await waitForListener(x.messages);
    ready(x);
    await expect(pending).resolves.toBeDefined();
  });

  // Mutation: let an observer's exception reach the capture.
  it('a throwing observer changes nothing about the capture', async () => {
    const x = platform();
    const pending = startPcmCapture(vi.fn(), x.p, () => { throw new Error('test observer failure'); });
    await waitForListener(x.messages);
    ready(x);
    await expect(pending).resolves.toBeDefined();
  });
});
