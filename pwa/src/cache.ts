import type { Frame } from './wire.js';

export class TraceCache {
  private rings = new Map<string, Frame[]>();
  private highest = new Map<string, number>();
  // Capacity is per channel, and raised per channel by `reserve`. It stays a
  // bound rather than becoming unlimited because a live session nobody is
  // reading publishes forever: without a ceiling on each channel, a phone left
  // on a running resident grows until the tab is killed.
  private capacities = new Map<string, number>();
  constructor(private capacityPerChannel: number) {}

  private capacity(channel: string): number {
    return this.capacities.get(channel) ?? this.capacityPerChannel;
  }

  /** Makes room on this channel for `extra` records beyond what it holds.
   *
   *  Eviction is from the front, and a backfill walk fetches oldest-first, so
   *  a full ring throws away each fetched record as the next one is inserted:
   *  the whole span crosses the link and the cache ends holding what it
   *  already had. The room has to exist before the records land — appending
   *  first and growing after is too late, they are gone by then.
   *
   *  The new capacity is what the channel needs (held plus incoming), not the
   *  old one plus `extra`, so asking twice for the same span asks for the same
   *  ceiling: a caller that reserves once per tap cannot grow a channel
   *  without limit by tapping while a walk is still running. It never
   *  descends, so a channel's ceiling is the most it was ever asked to hold.
   *  Only the named channel grows; every other keeps the constructor's
   *  bound. */
  reserve(channel: string, extra: number): void {
    if (extra <= 0) return;
    const held = this.rings.get(channel)?.length ?? 0;
    this.capacities.set(channel, Math.max(this.capacity(channel), held + extra));
  }

  /** Holds `f`, and hands back whatever that pushed off the front of the
   *  channel. The caller owns saying so: a record dropped here without the
   *  gap marker learning of it leaves a silent hole between the marker and
   *  the oldest record on screen, which no tap can ever bring back. */
  append(f: Frame): Frame[] {
    let ring = this.rings.get(f.channel);
    if (!ring) { ring = []; this.rings.set(f.channel, ring); }
    // Keep the ring sorted by seq ascending: gap-fill (history/backfill)
    // frames arrive with a LOWER seq than already-cached live frames, so a
    // plain push would land them after newer frames and render out of order.
    let idx = ring.length;
    while (idx > 0 && ring[idx - 1]!.seq > f.seq) idx--;
    if (idx > 0 && ring[idx - 1]!.seq === f.seq) return []; // dedup: already cached, ignore
    ring.splice(idx, 0, f);
    // Evict from the FRONT once over capacity: lowest seq = oldest.
    const cap = this.capacity(f.channel);
    const evicted = ring.length > cap ? ring.splice(0, ring.length - cap) : [];
    const hi = this.highest.get(f.channel) ?? 0;
    if (f.seq > hi) this.highest.set(f.channel, f.seq);
    return evicted;
  }

  /** Forgets everything held for one channel, its high-water mark included.
   *  For a channel whose numbering the server has started again — `update`,
   *  after a restarted `tunneld` — so that the new sequence 1 is not taken
   *  for a repeat of the old one. */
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
