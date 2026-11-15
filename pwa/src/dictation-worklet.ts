import { Pcm16Resampler, pcm16LittleEndian } from './pcm.js';

declare const sampleRate: number;
declare function registerProcessor(name: string, processor: typeof AudioWorkletProcessor): void;
declare class AudioWorkletProcessor {
  readonly port: MessagePort;
  process(inputs: Float32Array[][]): boolean;
}

class DictationProcessor extends AudioWorkletProcessor {
  private readonly resampler = new Pcm16Resampler(sampleRate);
  private ended = false;

  constructor() {
    super();
    this.port.onmessage = (event: MessageEvent<{ type?: string; id?: number }>) => {
      if (event.data.type !== 'flush' || this.ended) return;
      this.ended = true;
      this.send(this.resampler.flush());
      this.port.postMessage({ type: 'flushed', id: event.data.id });
    };
    this.port.postMessage({ type: 'ready' });
  }

  process(inputs: Float32Array[][]): boolean {
    if (this.ended) return false;
    const mono = inputs[0]?.[0];
    try {
      if (mono) this.send(this.resampler.push(mono));
    } catch {
      this.ended = true;
      this.port.postMessage({ type: 'error' });
      return false;
    }
    return true;
  }

  private send(samples: Int16Array): void {
    if (samples.length === 0) return;
    const bytes = pcm16LittleEndian(samples);
    this.port.postMessage({ type: 'pcm', buffer: bytes.buffer }, [bytes.buffer]);
  }
}

registerProcessor('tunel-dictation', DictationProcessor);
