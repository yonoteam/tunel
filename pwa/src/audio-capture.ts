import type { MicNote, MicObserver } from './diagnostics/sources.js';

export type CaptureInterruption = 'track' | 'context' | 'worklet' | 'consumer';

export interface CaptureSession {
  readonly interrupted: Promise<CaptureInterruption>;
  stop(): Promise<void>;
  cancel(): Promise<void>;
}

interface TrackLike {
  readyState: string;
  muted: boolean;
  stop(): void;
  addEventListener(type: string, listener: () => void): void;
}
interface StreamLike { getAudioTracks(): TrackLike[]; getTracks(): TrackLike[] }
interface PortLike {
  postMessage(message: unknown): void;
  addEventListener(type: 'message', listener: (event: MessageEvent) => void): void;
  start(): void;
}
interface NodeLike { port: PortLike; connect(destination: unknown): unknown; disconnect(): void }
interface SourceLike { connect(destination: unknown): unknown; disconnect(): void }
interface ContextLike {
  state: string;
  sampleRate: number;
  destination: unknown;
  audioWorklet?: { addModule(url: string): Promise<void> };
  resume(): Promise<void>;
  close(): Promise<void>;
  createMediaStreamSource(stream: StreamLike): SourceLike;
  addEventListener(type: 'statechange', listener: () => void): void;
}

/** Dispatch on `window` when `getUserMedia` resolves or rejects. On iOS,
 * closing the microphone permission sheet also dismisses the keyboard
 * without a `visualViewport` event. The viewport-locked session column
 * listens for this event to remeasure its available space. */
export const MEDIA_SETTLED_EVENT = 'tunel-media-settled';

function announceMediaSettled(): void {
  if (typeof window !== 'undefined') window.dispatchEvent(new Event(MEDIA_SETTLED_EVENT));
}

export interface CapturePlatform {
  createAudioContext(): ContextLike;
  getUserMedia(constraints: MediaStreamConstraints): Promise<StreamLike>;
  createWorkletNode(context: ContextLike, name: string): NodeLike;
  deadlineMs?: number;
}

function browserPlatform(): CapturePlatform {
  return {
    createAudioContext: () => new AudioContext() as unknown as ContextLike,
    getUserMedia: (constraints) => navigator.mediaDevices.getUserMedia(constraints) as unknown as Promise<StreamLike>,
    createWorkletNode: (context, name) => new AudioWorkletNode(context as unknown as BaseAudioContext, name) as unknown as NodeLike,
  };
}

function timeout<T>(promise: Promise<T>, ms: number, expired?: () => void): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { expired?.(); reject(new Error('audio worklet timeout')); }, ms);
    promise.then((value) => { clearTimeout(timer); resolve(value); }, (error) => { clearTimeout(timer); reject(error); });
  });
}

/** Create and resume the context and request permission synchronously
 * before returning the promise, while the initiating gesture is still active.
 * `observe`, given only while a diagnostics recording runs, is told each
 * step's outcome as it settles; it never changes what the capture does. */
export function startPcmCapture(
  onChunk: (bytes: Uint8Array) => void,
  injected?: CapturePlatform,
  observe?: MicObserver,
): Promise<CaptureSession> {
  const platform = injected ?? browserPlatform();
  // Built only when observed, so an unobserved capture reads nothing extra.
  const note = (make: () => MicNote) => {
    if (!observe) return;
    try { observe(make()); } catch { /* Diagnostics cannot change the capture. */ }
  };
  let context: ContextLike;
  try {
    context = platform.createAudioContext();
  } catch (error) {
    note(() => ({ stage: 'context', outcome: 'failed', error }));
    throw error;
  }
  let contextBefore = '';
  if (observe) {
    try { contextBefore = context.state; } catch { /* Diagnostics cannot change the capture. */ }
  }
  let resumeSettled = false;
  let mediaSettled = false;
  let resume: Promise<void> | undefined;
  let media: Promise<StreamLike>;
  try {
    resume = context.resume();
    if (observe) {
      resume.then(() => {
        resumeSettled = true;
        note(() => ({ stage: 'resume', outcome: 'ok', contextBefore, context: context.state }));
      }, (error: unknown) => {
        resumeSettled = true;
        note(() => ({ stage: 'resume', outcome: 'failed', error, contextBefore, context: context.state }));
      });
    }
    media = platform.getUserMedia({ audio: {
      channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true,
    } });
    media.then(announceMediaSettled, announceMediaSettled);
    if (observe) {
      media.then(() => {
        mediaSettled = true;
        note(() => ({ stage: 'media', outcome: 'ok' }));
      }, (error: unknown) => {
        mediaSettled = true;
        note(() => ({ stage: 'media', outcome: 'failed', error }));
      });
    }
  } catch (error) {
    note(() => (resume === undefined
      ? { stage: 'resume', outcome: 'failed', error, contextBefore, context: context.state }
      : { stage: 'media', outcome: 'failed', error }));
    void context.close();
    return Promise.reject(error);
  }
  const deadline = platform.deadlineMs ?? 5_000;

  return (async () => {
    let stream: StreamLike | null = null;
    let source: SourceLike | null = null;
    let node: NodeLike | null = null;
    let settled = false;
    let cleanupPromise: Promise<void> | null = null;
    let stopPromise: Promise<void> | null = null;
    let flushId = 0;
    let flushResolve: ((value: void) => void) | null = null;
    let flushReject: ((reason: unknown) => void) | null = null;
    let readyComplete = false;
    let readyResolve!: () => void;
    let readyReject!: (reason: unknown) => void;
    const ready = new Promise<void>((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
    let interruptionResolve!: (reason: CaptureInterruption) => void;
    const interrupted = new Promise<CaptureInterruption>((resolve) => { interruptionResolve = resolve; });

    const trackOf = (acquired: StreamLike | null) => acquired?.getAudioTracks()[0] ?? null;
    // The states an interruption before ready met, taken before its cleanup
    // stops the track and closes the context.
    let interruptedAt: Pick<MicNote, 'context' | 'track'> | undefined;
    const cleanup = (): Promise<void> => {
      if (cleanupPromise) return cleanupPromise;
      settled = true;
      cleanupPromise = (async () => {
        try { node?.disconnect(); } catch { /* Continue cleanup if already disconnected. */ }
        try { source?.disconnect(); } catch { /* Continue cleanup if already disconnected. */ }
        for (const track of stream?.getTracks() ?? []) {
          try { track.stop(); } catch { /* Continue cleanup if already stopped. */ }
        }
        try { await context.close(); } catch { /* Tracks must be stopped even if closing the context fails. */ }
      })();
      return cleanupPromise;
    };
    const interrupt = (reason: CaptureInterruption) => {
      if (settled) return;
      if (observe && !readyComplete) {
        try {
          const track = trackOf(stream);
          interruptedAt = { context: context.state, track: track && { readyState: track.readyState, muted: track.muted } };
        } catch { /* Diagnostics cannot change the capture. */ }
      }
      readyReject(new Error('audio capture interrupted'));
      flushReject?.(new Error('audio capture interrupted'));
      if (readyComplete) interruptionResolve(reason);
      void cleanup();
    };

    // The step a throw below belongs to, unless a timeout or an explicit
    // check has already noted it. The wait for media and resume is noted by
    // their own handlers.
    let step: MicNote['stage'] | undefined;
    try {
      const ownedMedia = media.then((acquired) => {
        stream = acquired;
        if (settled) {
          for (const track of acquired.getTracks()) track.stop();
        }
        return acquired;
      });
      const [acquired] = await timeout(Promise.all([ownedMedia, resume]), deadline, () => {
        if (!resumeSettled) note(() => ({ stage: 'resume', outcome: 'timeout', contextBefore, context: context.state }));
        if (!mediaSettled) note(() => ({ stage: 'media', outcome: 'timeout' }));
      });
      const tracks = acquired.getAudioTracks();
      const track = tracks[0];
      if (!track || track.readyState !== 'live' || track.muted) {
        note(() => ({ stage: 'track', outcome: 'failed', track: track ?? null }));
        throw new Error('microphone track is not live');
      }
      note(() => ({ stage: 'track', outcome: 'ok', track }));
      if (!context.audioWorklet) {
        note(() => ({ stage: 'worklet-load', outcome: 'failed' }));
        throw new Error('AudioWorklet is unavailable');
      }
      if (context.state !== 'running') {
        note(() => ({ stage: 'context', outcome: 'failed', context: context.state }));
        throw new Error('audio context is not running');
      }
      step = 'worklet-load';
      await timeout(context.audioWorklet.addModule('/dictation-worklet.js'), deadline, () => {
        step = undefined;
        note(() => ({ stage: 'worklet-load', outcome: 'timeout' }));
      });
      node = platform.createWorkletNode(context, 'tunel-dictation');
      node.port.addEventListener('message', (event) => {
        const data = event.data as { type?: string; buffer?: ArrayBuffer; id?: number };
        if (data.type === 'pcm' && data.buffer instanceof ArrayBuffer && !settled) {
          try { onChunk(new Uint8Array(data.buffer)); } catch { interrupt('consumer'); }
        } else if (data.type === 'ready') {
          readyResolve();
        } else if (data.type === 'flushed' && data.id === flushId) {
          flushResolve?.();
        } else if (data.type === 'error') {
          interrupt('worklet');
        }
      });
      node.port.start();
      source = context.createMediaStreamSource(acquired);
      source.connect(node);
      node.connect(context.destination);
      track.addEventListener('mute', () => interrupt('track'));
      track.addEventListener('ended', () => interrupt('track'));
      context.addEventListener('statechange', () => {
        if (context.state !== 'running') interrupt('context');
      });
      note(() => ({ stage: 'worklet-load', outcome: 'ok' }));
      step = 'worklet-ready';
      await timeout(ready, deadline, () => {
        step = undefined;
        note(() => ({ stage: 'worklet-ready', outcome: 'timeout', context: context.state, track: trackOf(stream) }));
      });
      if (settled || track.readyState !== 'live' || track.muted || context.state !== 'running') {
        throw new Error('audio capture became unavailable');
      }
      step = undefined;
      note(() => ({ stage: 'worklet-ready', outcome: 'ok', context: context.state, track }));
      readyComplete = true;
    } catch (error) {
      const failed = step;
      if (failed !== undefined) {
        note(() => ({
          stage: failed, outcome: 'failed', error,
          ...(failed === 'worklet-ready' ? interruptedAt ?? { context: context.state, track: trackOf(stream) } : {}),
        }));
      }
      await cleanup();
      throw error;
    }

    return {
      interrupted,
      stop(): Promise<void> {
        if (stopPromise) return stopPromise;
        if (settled) return cleanup();
        stopPromise = (async () => {
          const ack = new Promise<void>((resolve, reject) => { flushResolve = resolve; flushReject = reject; });
          flushId += 1;
          node!.port.postMessage({ type: 'flush', id: flushId });
          try { await timeout(ack, deadline); } finally { await cleanup(); }
        })();
        return stopPromise;
      },
      cancel(): Promise<void> {
        flushReject?.(new Error('audio capture cancelled'));
        return cleanup();
      },
    };
  })();
}
