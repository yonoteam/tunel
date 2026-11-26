import type { Frame } from './wire.js';

/** A gap tracks missing records and active pagination for one channel. The
 * inclusive `from`..`to` range is being fetched, resuming inside `from`
 * at `fromPart`. A bounded request leaves the older span in `rest` and
 * announces it as a gap when this range completes, without fetching it.
 * Without `rest`, the active range covers all missing records. */
export interface Gap {
  from: number;
  to: number;
  fromPart: number;
  /** True only during pagination requested by this client. A gap merely
   * shown for a later tap is false. Replies are routed by device, not view,
   * so an earlier app instance's request can deliver into a new view.
   * Without this distinction, those replies would fetch and close an
   * untapped gap automatically, loading a conversation the user did not request. */
  walking: boolean;
  rest?: { from: number; to: number };
}

/** The server chooses each page size. Continue from the end of its reply.
 * The wire range has an exclusive upper bound, so add 1 to include the
 * gap's final sequence. */
export function nextAsk(g: Gap): { from: number; to: number; fromPart: number } {
  return { from: g.from, to: g.to + 1, fromPart: g.fromPart };
}

/** Select the newest `limit` missing records, or all missing records when
 * the limit is absent or does not narrow the range. Merge any older
 * `g.rest` span before splitting again, so a new tap applies to the entire
 * remaining gap rather than extending the previous request. */
export function boundedAsk(g: Gap, limit?: number): Gap {
  const from = g.rest ? g.rest.from : g.from;
  // A part offset belongs only to its recorded sequence. Starting at an
  // earlier sequence must start with a whole record.
  const fromPart = from === g.from ? g.fromPart : 0;
  // Both branches start pagination because only a gap-marker tap calls
  // this function.
  if (limit !== undefined && g.to - from + 1 > limit) {
    const start = g.to - limit + 1;
    return { from: start, to: g.to, fromPart: 0, walking: true, rest: { from, to: start - 1 } };
  }
  return { from, to: g.to, fromPart, walking: true };
}

/** Return the next gap, or `null` when the requested range is complete.
 * After bounded pagination, return the older untouched span as `rest`.
 * The `announce` flag requests a caller gap event. Bounded pagination
 * updates its range silently until completion, avoiding a partial missing
 * count. Unbounded pagination announces its remaining range immediately.
 * When `gap` is null and `rest` exists, `endWalk` calls `noteGap` for `rest`,
 * so return `announce: false` to avoid a duplicate event.
 * An empty reply, or one wholly below the requested range, ends pagination.
 * Repeating that request would return the same missing server data forever. */
export function advance(
  g: Gap,
  frames: readonly Frame[],
): { gap: Gap | null; rest?: { from: number; to: number }; announce: boolean } {
  const last = frames[frames.length - 1];
  if (last !== undefined && last.parts !== undefined && (last.part ?? 0) + 1 < last.parts) {
    // Resume at the next part of this sequence for bounded and unbounded
    // pagination. Advancing to the next sequence would permanently skip the
    // record's remaining parts. This continuation does not announce a new gap.
    return { gap: { ...g, from: last.seq, fromPart: (last.part ?? 0) + 1 }, announce: false };
  }
  const top = frames.reduce((m, f) => Math.max(m, f.seq), 0);
  if (top < g.from || top >= g.to) {
    // Keep `announce` false: `endWalk` announces `rest`. Although
    // `Conn.advanceGap` currently reads this flag only when `r.gap` exists,
    // reading it outside that branch must not duplicate the `noteGap` event.
    if (g.rest) return { gap: null, rest: g.rest, announce: false };
    return { gap: null, announce: false };
  }
  if (g.rest) {
    // Leave the marker unchanged during bounded pagination. The missing
    // count includes both this page's remainder and the older untouched span.
    // Announcing only the remainder would understate that count.
    return { gap: { ...g, from: top + 1, fromPart: 0 }, announce: false };
  }
  // Preserve `walking` in the announced successor gap. Dropping it would
  // classify the next page as another app instance's reply and stop
  // pagination after one page.
  return { gap: { from: top + 1, to: g.to, fromPart: 0, walking: g.walking }, announce: true };
}
