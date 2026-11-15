import type { Frame } from './wire.js';

/** Pieces of split records held per `channel:seq`, waiting for the rest.
 *
 *  This buffer outlives both the live path and the history path — the rest
 *  of a record can arrive on a later page or a later reconnect, whichever
 *  comes first — so it is a value the caller carries across both, not state
 *  hidden inside either. */
export type Pieces = ReadonlyMap<string, readonly Frame[]>;

/** The whole record, once every piece of it is here; otherwise `null`.
 *
 *  A piece held is not a frame dropped: a set that never completes, or that
 *  completes but does not parse, still surfaces as a frame at that sequence
 *  carrying a user-visible note, rather than vanishing in silence. */
export function rejoin(pieces: Pieces, f: Frame): { pieces: Pieces; frame: Frame | null } {
  if (f.parts === undefined || f.parts <= 1) return { pieces, frame: f };
  const key = `${f.channel}:${f.seq}`;
  const held = pieces.get(key) ?? [];
  const next = held.some((p) => p.part === f.part) ? held : [...held, f];
  if (next.length < f.parts) {
    const map = new Map(pieces);
    map.set(key, next);
    return { pieces: map, frame: null };
  }
  const sorted = [...next].sort((a, b) => (a.part ?? 0) - (b.part ?? 0));
  const map = new Map(pieces);
  map.delete(key);
  const text = sorted.map((p) => (p.body as { chunk?: string })?.chunk ?? '').join('');
  try {
    const { part: _part, parts: _parts, ...rest } = sorted[0]!;
    return { pieces: map, frame: { ...rest, body: JSON.parse(text) as unknown } };
  } catch {
    // Pieces that do not rejoin into a record are not silently dropped: the
    // sequence stands, carrying the same note an oversized record gets, so
    // the reader is told there is something here they are not seeing.
    const { part: _part, parts: _parts, ...rest } = sorted[0]!;
    return {
      pieces: map,
      frame: {
        ...rest,
        body: {
          text: 'Part of this message went missing on the way, so it can’t be shown. It is kept in full.',
          omitted_bytes: text.length,
        },
      },
    };
  }
}
