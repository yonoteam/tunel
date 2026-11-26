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

function timeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('audio worklet timeout')), ms);
    promise.then((value) => { clearTimeout(timer); resolve(value); }, (error) => { clearTimeout(timer); reject(error); });
  });
}

/** Create and resume the context and request permission synchronously
 * before returning the promise, while the initiating gesture is still active. */
export function startPcmCapture(
  onChunk: (bytes: Uint8Array) => void,
  injected?: CapturePlatform,
): Promise<CaptureSession> {
  const platform = injected ?? browserPlatform();
  const context = platform.createAudioContext();
  let resume: Promise<void>;
  let media: Promise<StreamLike>;
  try {
    resume = context.resume();
    media = platform.getUserMedia({ audio: {
      channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true,
    } });
    media.then(announceMediaSettled, announceMediaSettled);
  } catch (error) {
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
      readyReject(new Error('audio capture interrupted'));
      flushReject?.(new Error('audio capture interrupted'));
      if (readyComplete) interruptionResolve(reason);
      void cleanup();
    };

    try {
      const ownedMedia = media.then((acquired) => {
        stream = acquired;
        if (settled) {
          for (const track of acquired.getTracks()) track.stop();
        }
        return acquired;
      });
      const [acquired] = await timeout(Promise.all([ownedMedia, resume]), deadline);
      const tracks = acquired.getAudioTracks();
      const track = tracks[0];
      if (!track || track.readyState !== 'live' || track.muted) throw new Error('microphone track is not live');
      if (!context.audioWorklet) throw new Error('AudioWorklet is unavailable');
      if (context.state !== 'running') throw new Error('audio context is not running');
      await timeout(context.audioWorklet.addModule('/dictation-worklet.js'), deadline);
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
      await timeout(ready, deadline);
      if (settled || track.readyState !== 'live' || track.muted || context.state !== 'running') {
        throw new Error('audio capture became unavailable');
      }
      readyComplete = true;
    } catch (error) {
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
