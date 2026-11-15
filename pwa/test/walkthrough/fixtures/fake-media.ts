import { afterEach } from 'vitest';

interface FakeMicrophoneOptions { denied?: boolean; pcmBytes?: number }
/** One 16-bit sample: enough to begin a request, less than one upload. */
const LEADING_SAMPLE_BYTES = 2;
interface Patch {
  token: symbol; active: boolean; audioContext: unknown; workletNode: unknown; mediaDevices: unknown;
  latestTrack: (EventTarget & { readyState: string; muted: boolean; stop(): void }) | null;
  /** The first audio gate that failed while this fixture was active. */
  gateFailure: unknown;
}
interface OriginalDescriptors {
  audioContext?: PropertyDescriptor;
  workletNode?: PropertyDescriptor;
  mediaDevices?: PropertyDescriptor;
}
let originals: OriginalDescriptors | null = null;
const patches: Patch[] = [];

function restoreProperty(target: object, name: string, descriptor: PropertyDescriptor | undefined): void {
  if (descriptor) Object.defineProperty(target, name, descriptor);
  else delete (target as Record<string, unknown>)[name];
}
function applyCurrent(): void {
  let current: Patch | undefined;
  for (let index = patches.length - 1; index >= 0; index -= 1) {
    const candidate = patches[index];
    if (candidate?.active) { current = candidate; break; }
  }
  if (current) {
    Object.defineProperty(globalThis, 'AudioContext', { configurable: true, writable: true, value: current.audioContext });
    Object.defineProperty(globalThis, 'AudioWorkletNode', { configurable: true, writable: true, value: current.workletNode });
    Object.defineProperty(navigator, 'mediaDevices', { configurable: true, writable: true, value: current.mediaDevices });
    return;
  }
  if (!originals) return;
  restoreProperty(globalThis, 'AudioContext', originals.audioContext);
  restoreProperty(globalThis, 'AudioWorkletNode', originals.workletNode);
  restoreProperty(navigator, 'mediaDevices', originals.mediaDevices);
  patches.length = 0;
  originals = null;
}

/** Browser-only physical-media stand-in. Production capture still constructs
 * AudioContext/AudioWorkletNode and performs its complete ready/flush handshake.
 * Ownership is generation-safe: an older fixture cannot restore over a newer. */
export function installDeterministicMicrophone(options: FakeMicrophoneOptions = {}) {
  if (!originals) originals = {
    audioContext: Object.getOwnPropertyDescriptor(globalThis, 'AudioContext'),
    workletNode: Object.getOwnPropertyDescriptor(globalThis, 'AudioWorkletNode'),
    mediaDevices: Object.getOwnPropertyDescriptor(navigator, 'mediaDevices'),
  };
  const patch: Patch = { token: Symbol('microphone'), active: true,
    audioContext: undefined, workletNode: undefined, mediaDevices: undefined, latestTrack: null,
    gateFailure: undefined };
  let audioGate: (() => Promise<void>) | null = null;
  const samples = new Uint8Array(options.pcmBytes ?? 64_000);
  for (let i = 0; i < samples.length; i += 2) { samples[i] = i & 0xff; samples[i + 1] = (i >>> 8) & 0xff; }
  const freshStream = () => {
    const track = new EventTarget() as EventTarget & { readyState: string; muted: boolean; stop(): void };
    track.readyState = 'live'; track.muted = false;
    track.stop = () => { track.readyState = 'ended'; };
    patch.latestTrack = track;
    return { getAudioTracks: () => [track], getTracks: () => [track] };
  };
  class FakeAudioContext extends EventTarget {
    state = 'running'; sampleRate = 48_000; destination = {};
    audioWorklet = { addModule: async (_url: string) => {} };
    async resume() { this.state = 'running'; }
    async close() { this.state = 'closed'; }
    createMediaStreamSource(_stream: unknown) { return { connect() {}, disconnect() {} }; }
  }
  class FakeAudioWorkletNode {
    private listener: ((event: MessageEvent) => void) | null = null;
    port = {
      addEventListener: (_type: string, listener: (event: MessageEvent) => void) => { this.listener = listener; },
      start: () => {
        // Taken when this press's capture starts, before anything is sent,
        // so the gate's own baseline precedes this press's Start.
        const held = audioGate?.();
        queueMicrotask(() => {
          this.listener?.({ data: { type: 'ready' } } as MessageEvent);
          if (!held) {
            const copy = samples.slice();
            this.listener?.({ data: { type: 'pcm', buffer: copy.buffer } } as MessageEvent);
            return;
          }
          // The app begins a request on its first audio and uploads only whole
          // chunks, so one leading sample begins the request and uploads
          // nothing. The rest waits for the gate.
          const head = samples.slice(0, LEADING_SAMPLE_BYTES);
          this.listener?.({ data: { type: 'pcm', buffer: head.buffer } } as MessageEvent);
          void held.then(() => {
            const rest = samples.slice(LEADING_SAMPLE_BYTES);
            this.listener?.({ data: { type: 'pcm', buffer: rest.buffer } } as MessageEvent);
          }, (failure: unknown) => {
            // Kept for the story that pressed, which `restore()` (or the
            // afterEach net) throws it in, rather than left as an unhandled
            // rejection that vitest pins on whichever story runs next. The
            // press itself ends as a worklet failure, so nothing waits on
            // audio that will never come.
            if (!patch.active) return;
            patch.gateFailure ??= failure;
            this.listener?.({ data: { type: 'error' } } as MessageEvent);
          });
        });
      },
      postMessage: (message: { type?: string; id?: number }) => {
        if (message.type === 'flush') queueMicrotask(() =>
          this.listener?.({ data: { type: 'flushed', id: message.id } } as MessageEvent));
      },
    };
    connect() {} disconnect() {}
  }
  patch.audioContext = FakeAudioContext;
  patch.workletNode = FakeAudioWorkletNode;
  patch.mediaDevices = { getUserMedia: () => options.denied
    ? Promise.reject(new DOMException('denied', 'NotAllowedError'))
    : Promise.resolve(freshStream()) };
  patches.push(patch);
  applyCurrent();
  return {
    token: patch.token,
    get track() { return patch.latestTrack; },
    /** From the next press on, hold all but one leading sample until `gate`
     *  resolves; `null` delivers the audio at once again. The gate is called
     *  once per press, when its capture starts. */
    holdAudioUntil(gate: (() => Promise<void>) | null) { audioGate = gate; },
    /** Hands the microphone back, and throws if an audio gate failed during
     *  a press while this fixture was active. */
    restore() {
      if (!patch.active) return;
      patch.active = false;
      applyCurrent();
      throwGateFailure([patch]);
    },
  };
}

function throwGateFailure(owners: Patch[]): void {
  const failed = owners.find((patch) => patch.gateFailure !== undefined);
  if (!failed) return;
  const cause = failed.gateFailure;
  for (const patch of owners) patch.gateFailure = undefined;
  throw new Error(`the fake microphone's audio gate failed for a press: ${
    cause instanceof Error ? cause.message : String(cause)}`, { cause });
}

export function cleanupDeterministicMicrophonesForTest(): void {
  const active = patches.filter((patch) => patch.active);
  for (const patch of patches) patch.active = false;
  applyCurrent();
  throwGateFailure(active);
}

// A timed-out story's own finally may never run. Vitest's hook still does.
afterEach(() => cleanupDeterministicMicrophonesForTest());
