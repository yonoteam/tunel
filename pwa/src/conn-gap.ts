import type { Frame } from './wire.js';

/** What is still missing on one channel, and how much of it is being fetched.
 *
 *  `from`..`to` is the span the walk in flight covers, and `fromPart` where
 *  inside `from` it resumes. `rest` is the older part of the gap a bounded ask
 *  deliberately left behind: the walk stops when `from`..`to` is drained and
 *  announces `rest` as the new gap, instead of continuing into it. Absent
 *  where the ask was for everything, and then `from`..`to` is the whole of
 *  what is missing. */
export interface Gap {
  from: number;
  to: number;
  fromPart: number;
  /** True only while a walk this client asked for is in flight.
   *
   *  A gap that is merely *known* — announced to the marker and waiting for a
   *  tap — is false, and a history reply arriving against it is somebody
   *  else's delivery rather than this walk's next page. The direct channel a
   *  reply comes back on is keyed by device, not by view, so a reply to a walk
   *  an earlier instance of the app started outlives the screen that asked for
   *  it. Without this flag the two states are the same record, and any reply
   *  advances a walk nobody started: the marker drains itself and closes, and
   *  the reader is handed a whole conversation they did not ask for. */
  walking: boolean;
  rest?: { from: number; to: number };
}

/** What to ask the server for to cover the rest of `g`.
 *
 *  There is no client-side page size: the server decides how much of the
 *  span comes back in one reply, and the walk continues from wherever that
 *  reply stopped. `to` is half-open on the wire, so the `+1` is what makes
 *  the last frame of the gap reachable at all — without it the final
 *  sequence of every gap could never be fetched. */
export function nextAsk(g: Gap): { from: number; to: number; fromPart: number } {
  return { from: g.from, to: g.to + 1, fromPart: g.fromPart };
}

/**
 * Decides what to walk next: the newest `limit` records of `g`, or the whole
 * of it when `limit` is absent (or does not narrow the span).
 *
 * This is always a fresh decision about everything still missing, including
 * whatever an earlier bounded ask had set aside in `g.rest` — that older span
 * is re-merged into the full remainder and re-split, not appended to.
 */
export function boundedAsk(g: Gap, limit?: number): Gap {
  const from = g.rest ? g.rest.from : g.from;
  // A resume point inside a record only belongs to the sequence it was
  // recorded against; starting further back means starting at a whole one.
  const fromPart = from === g.from ? g.fromPart : 0;
  // Both branches are walking: this function is only ever reached from a tap
  // on the marker, which is the one thing that starts a walk.
  if (limit !== undefined && g.to - from + 1 > limit) {
    const start = g.to - limit + 1;
    return { from: start, to: g.to, fromPart: 0, walking: true, rest: { from, to: start - 1 } };
  }
  return { from, to: g.to, fromPart, walking: true };
}

/**
 * Moves the walk past what a history reply brought back.
 *
 * `gap` is the successor gap to keep walking, or `null` once the span in
 * flight is drained. `rest` carries what a bounded ask had set aside, once
 * the walk that had been covering `from`..`to` is done with it. `announce`
 * says whether the *caller* must emit a gap event for what came back: a
 * bounded walk sets its successor gap silently and only reveals it once the
 * walk itself finishes, while an unbounded walk (and a bounded one running
 * out) announces immediately. It means nothing when `gap` is `null` and
 * `rest` is set — that case ends the walk, and it is `endWalk`'s own call to
 * `noteGap` that announces `rest`, not this field — so `announce` is `false`
 * there, not a promise the caller happens not to act on.
 *
 * A reply that brings nothing back — or nothing at or above what was asked
 * for — ends the walk rather than being retried: the frames are not on the
 * server, and asking again would produce the same empty answer forever.
 */
export function advance(
  g: Gap,
  frames: readonly Frame[],
): { gap: Gap | null; rest?: { from: number; to: number }; announce: boolean } {
  const last = frames[frames.length - 1];
  if (last !== undefined && last.parts !== undefined && (last.part ?? 0) + 1 < last.parts) {
    // The page stopped inside a record. Resume at the next piece of the same
    // sequence: asking for the sequence after it would step over the rest of
    // this record and never come back for it. This runs whether or not the
    // walk is bounded, and is never itself an announcement — it is the walk
    // continuing, not a new gap coming to light.
    return { gap: { ...g, from: last.seq, fromPart: (last.part ?? 0) + 1 }, announce: false };
  }
  const top = frames.reduce((m, f) => Math.max(m, f.seq), 0);
  if (top < g.from || top >= g.to) {
    // `announce: false`, not `true`: the sole caller (`Conn.advanceGap`) only
    // ever reads `announce` inside its `if (r.gap)` branch, so this is dead
    // today — but the obvious future simplification, hoisting that read out
    // of the `if`, would fire a second `noteGap` for the same span right next
    // to the one `endWalk` already issues for `rest` below. Keep it `false`.
    if (g.rest) return { gap: null, rest: g.rest, announce: false };
    return { gap: null, announce: false };
  }
  if (g.rest) {
    // A bounded walk keeps its marker still until it is done. What is
    // missing is this page's remainder *and* the older span it set aside,
    // and the marker counts one number: publishing the remainder alone would
    // say a few dozen records are missing while hundreds are.
    return { gap: { ...g, from: top + 1, fromPart: 0 }, announce: false };
  }
  // Still the same walk, so it inherits `walking` rather than being rebuilt
  // without it. The caller announces this span, and an announcement that
  // dropped the flag would leave the next reply looking like somebody else's
  // delivery and stall the walk after one server page.
  return { gap: { from: top + 1, to: g.to, fromPart: 0, walking: g.walking }, announce: true };
}
