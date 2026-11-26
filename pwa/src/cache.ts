import type { Frame } from './wire.js';

export class TraceCache {
  private rings = new Map<string, Frame[]>();
  private highest = new Map<string, number>();
  // Bound each channel independently, even after `reserve` raises its
  // capacity. An unread live session can publish indefinitely and otherwise
  // grow the phone's memory until the tab is killed.
  private capacities = new Map<string, number>();
  constructor(private capacityPerChannel: number) {}

  private capacity(channel: string): number {
    return this.capacities.get(channel) ?? this.capacityPerChannel;
  }

  /** Reserve space before history arrives. Backfill is oldest-first and
   * front eviction would discard each fetched record as the next arrives,
   * leaving the cache with only its original records. Growing after append
   * cannot recover records already evicted.
   * Use held records plus `extra`, rather than old capacity plus `extra`, so
   * repeated taps for the same span do not increase capacity without limit.
   * Capacity never decreases. Only the named channel grows, and channels
   * without a reservation retain the constructor's bound. */
  reserve(channel: string, extra: number): void {
    if (extra <= 0) return;
    const held = this.rings.get(channel)?.length ?? 0;
    this.capacities.set(channel, Math.max(this.capacity(channel), held + extra));
  }

  /** Return evicted frames so the caller can announce their gap. Omitting
   * the announcement would leave an unfetchable, unmarked span between the
   * visible marker and the oldest displayed record. */
  append(f: Frame): Frame[] {
    let ring = this.rings.get(f.channel);
    if (!ring) { ring = []; this.rings.set(f.channel, ring); }
    // History frames can precede cached live frames in sequence. Insert
    // in sequence order so backfill does not render after newer content.
    let idx = ring.length;
    while (idx > 0 && ring[idx - 1]!.seq > f.seq) idx--;
    if (idx > 0 && ring[idx - 1]!.seq === f.seq) return [];
    ring.splice(idx, 0, f);
    const cap = this.capacity(f.channel);
    const evicted = ring.length > cap ? ring.splice(0, ring.length - cap) : [];
    const hi = this.highest.get(f.channel) ?? 0;
    if (f.seq > hi) this.highest.set(f.channel, f.seq);
    return evicted;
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

  gapBefore(channel: string, firstLiveSeq: number): { from: number; to: number; count: number } | null {
    const last = this.lastSeq(channel);
    const from = last + 1;
    const to = firstLiveSeq - 1;
    if (to < from) return null;
    return { from, to, count: to - from + 1 };
  }

  has(channel: string, seq: number): boolean {
    return (this.rings.get(channel) ?? []).some((f) => f.seq === seq);
  }
  rangeFromCache(channel: string, from: number, to: number): Frame[] {
    return (this.rings.get(channel) ?? []).filter((f) => f.seq >= from && f.seq <= to);
  }
}
