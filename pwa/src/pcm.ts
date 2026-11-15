export const PCM_SAMPLE_RATE = 16_000;
export const MAX_PCM_BYTES = PCM_SAMPLE_RATE * 2 * 120;
const MAX_OUTPUT_SAMPLES = MAX_PCM_BYTES / 2;

function pcmSample(value: number): number {
  const clamped = Math.max(-1, Math.min(1, value));
  return clamped < 0 ? Math.round(clamped * 32_768) : Math.round(clamped * 32_767);
}

/** Stateful streaming linear resampler. Output positions are measured on one
 * continuous source timeline, so push boundaries cannot move a sample. */
export class Pcm16Resampler {
  private readonly step: number;
  private pending = new Float32Array(0);
  private pendingAt = 0;
  private nextOutput = 0;
  private outputCount = 0;
  private flushed = false;

  constructor(readonly sourceRate: number) {
    if (!Number.isFinite(sourceRate) || sourceRate <= 0) throw new Error('invalid source sample rate');
    this.step = sourceRate / PCM_SAMPLE_RATE;
  }

  push(input: Float32Array): Int16Array {
    if (this.flushed) throw new Error('resampler is already flushed');
    if (input.length === 0) return new Int16Array(0);
    const merged = new Float32Array(this.pending.length + input.length);
    merged.set(this.pending);
    merged.set(input, this.pending.length);
    this.pending = merged;
    return this.drain();
  }

  flush(): Int16Array {
    if (this.flushed) return new Int16Array(0);
    this.flushed = true;
    return this.drain();
  }

  private drain(): Int16Array {
    const last = this.pendingAt + this.pending.length - 1;
    const values: number[] = [];
    while (Math.ceil(this.nextOutput) <= last) {
      if (this.outputCount >= MAX_OUTPUT_SAMPLES) throw new Error('PCM ceiling exceeded');
      const lo = Math.floor(this.nextOutput);
      const hi = Math.ceil(this.nextOutput);
      const a = this.pending[lo - this.pendingAt]!;
      const b = this.pending[hi - this.pendingAt]!;
      const fraction = this.nextOutput - lo;
      values.push(pcmSample(a + ((b - a) * fraction)));
      this.outputCount += 1;
      this.nextOutput = this.outputCount * this.step;
    }
    // Keep the sample immediately before the next interpolation point.
    const keepAt = Math.max(this.pendingAt, Math.floor(this.nextOutput));
    const drop = Math.min(this.pending.length, keepAt - this.pendingAt);
    if (drop > 0) {
      this.pending = this.pending.slice(drop);
      this.pendingAt += drop;
    }
    return Int16Array.from(values);
  }
}

export function pcm16LittleEndian(samples: Int16Array): Uint8Array {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) view.setInt16(i * 2, samples[i]!, true);
  return bytes;
}
