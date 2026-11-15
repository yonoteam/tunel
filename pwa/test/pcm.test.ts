import { describe, expect, it } from 'vitest';
import { Pcm16Resampler, pcm16LittleEndian, MAX_PCM_BYTES } from '../src/pcm.js';

function ramp(n: number): Float32Array {
  return Float32Array.from({ length: n }, (_, i) => ((i % 997) / 498.5) - 1);
}

function run(rate: number, input: Float32Array, blocks: number[]): Int16Array {
  const r = new Pcm16Resampler(rate);
  const parts: Int16Array[] = [];
  let at = 0;
  let bi = 0;
  while (at < input.length) {
    const end = Math.min(input.length, at + blocks[bi++ % blocks.length]!);
    parts.push(r.push(input.subarray(at, end)));
    at = end;
  }
  parts.push(r.flush());
  return Int16Array.from(parts.flatMap((p) => [...p]));
}

describe('Pcm16Resampler', () => {
  for (const rate of [44_100, 48_000]) {
    it(`is block-independent and emits exactly one second at ${rate} Hz`, () => {
      const input = ramp(rate);
      const one = run(rate, input, [rate]);
      const fragmented = run(rate, input, [128, 257, 31]);
      expect(fragmented).toEqual(one);
      expect(one).toHaveLength(16_000);
    });
  }

  it('pins clipping, rounding, and little-endian bytes', () => {
    const r = new Pcm16Resampler(16_000);
    const values = r.push(Float32Array.from([-2, -1, -0.5, 0, 0.5, 1, 2]));
    expect([...values]).toEqual([-32768, -32768, -16384, 0, 16384, 32767, 32767]);
    expect([...pcm16LittleEndian(Int16Array.from([-32768, 1, 32767]))])
      .toEqual([0x00, 0x80, 0x01, 0x00, 0xff, 0x7f]);
  });

  it('flush is idempotent and never pads a tail', () => {
    const r = new Pcm16Resampler(48_000);
    r.push(Float32Array.from([0, 0.5]));
    expect(r.flush()).toHaveLength(0);
    expect(r.flush()).toHaveLength(0);
  });

  it('accepts exactly the shared ceiling and refuses the next output', () => {
    const r = new Pcm16Resampler(16_000);
    expect(r.push(new Float32Array(MAX_PCM_BYTES / 2))).toHaveLength(MAX_PCM_BYTES / 2);
    expect(() => r.push(Float32Array.of(0))).toThrow(/ceiling/);
  });

  it('rejects invalid source rates', () => {
    for (const rate of [0, -1, Infinity, NaN]) expect(() => new Pcm16Resampler(rate)).toThrow();
  });
});
