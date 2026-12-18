import type { Frame } from './wire.js';
import { isUnjoinedBody } from './connection/conn-rejoin.js';

export class TraceCache {
  private rings = new Map<string, Frame[]>();
  private highest = new Map<string, number>();
  constructor(private readonly capacityPerChannel: number) {}

  append(f: Frame): void {
    let ring = this.rings.get(f.channel);
    if (!ring) { ring = []; this.rings.set(f.channel, ring); }
    // History frames can precede cached live frames in sequence. Insert
    // in sequence order so backfill does not render after newer content.
    let idx = ring.length;
    while (idx > 0 && ring[idx - 1]!.seq > f.seq) idx--;
    if (idx > 0 && ring[idx - 1]!.seq === f.seq) return;
    ring.splice(idx, 0, f);
    const cap = this.capacityPerChannel;
    if (ring.length > cap) ring.splice(0, ring.length - cap);
    const hi = this.highest.get(f.channel) ?? 0;
    if (f.seq > hi) this.highest.set(f.channel, f.seq);
  }

  /** The reset clears cached frames and the high-water mark when server numbering
   * restarts, such as `update` after a `tunneld` restart. Otherwise new
   * sequence 1 could be treated as a duplicate of the old sequence 1. */
  reset(channel: string): void {
    this.rings.delete(channel);
    this.highest.delete(channel);
  }

  frames(channel: string): Frame[] { return (this.rings.get(channel) ?? []).slice(); }
  lastSeq(channel: string): number { return this.highest.get(channel) ?? 0; }

  async replace(channel: string, seq: number, frame: Frame): Promise<void> {
    if (frame.channel !== channel || frame.seq !== seq) return;
    const ring = this.rings.get(channel);
    const index = ring?.findIndex((held) => held.seq === seq) ?? -1;
    if (index >= 0 && isUnjoinedBody(ring![index]!.body)) ring![index] = frame;
  }

  has(channel: string, seq: number): boolean {
    return (this.rings.get(channel) ?? []).some((f) => f.seq === seq);
  }
  rangeFromCache(channel: string, from: number, to: number): Frame[] {
    return (this.rings.get(channel) ?? []).filter((f) => f.seq >= from && f.seq <= to);
  }
}
