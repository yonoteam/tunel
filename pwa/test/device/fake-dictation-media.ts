/** Serialized into WebKit before app load. It replaces only the physical
 * media source; production capture, worklet handshake and network stay real.
 *
 * `holdPermission` stands in for the iOS permission sheet: `getUserMedia`
 * stays pending until the story answers it, with `__dictationMedia.grant()`
 * or `__dictationMedia.deny()` (a `NotAllowedError`, which is what a refusal
 * is). Without it a request is granted at once, as before. Passed as the init
 * script's argument, because a serialized function closes over nothing. */
export function installDeviceDictationMedia(options?: { holdPermission?: boolean }): void {
  const state: { release?: () => void; grant?: () => void; deny?: () => void } = {};
  (window as unknown as { __dictationMedia: typeof state }).__dictationMedia = state;
  const freshStream = () => {
    const track = new EventTarget() as EventTarget & { readyState: string; muted: boolean; stop(): void };
    track.readyState = 'live'; track.muted = false;
    track.stop = () => { track.readyState = 'ended'; };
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
    listener: ((event: MessageEvent) => void) | null = null;
    port = {
      addEventListener: (_type: string, listener: (event: MessageEvent) => void) => { this.listener = listener; },
      start: () => {
        state.release = () => {
          this.listener?.({ data: { type: 'ready' } } as MessageEvent);
          const pcm = new Uint8Array(64_000);
          for (let i = 0; i < pcm.length; i += 2) pcm[i] = i & 0xff;
          this.listener?.({ data: { type: 'pcm', buffer: pcm.buffer } } as MessageEvent);
        };
      },
      postMessage: (message: { type?: string; id?: number }) => {
        if (message.type === 'flush') queueMicrotask(() =>
          this.listener?.({ data: { type: 'flushed', id: message.id } } as MessageEvent));
      },
    };
    connect() {} disconnect() {}
  }
  Object.defineProperty(window, 'AudioContext', { configurable: true, value: FakeAudioContext });
  Object.defineProperty(window, 'AudioWorkletNode', { configurable: true, value: FakeAudioWorkletNode });
  Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: {
    getUserMedia: () => {
      if (!options?.holdPermission) return Promise.resolve(freshStream());
      return new Promise((resolve, reject) => {
        state.grant = () => resolve(freshStream());
        state.deny = () => reject(new DOMException('Permission denied', 'NotAllowedError'));
      });
    },
  } });
}
