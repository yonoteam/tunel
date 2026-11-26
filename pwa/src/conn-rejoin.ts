import type { Frame } from './wire.js';

/** The buffer holds split records by `channel:seq` across live and history delivery.
 * Remaining parts can arrive on another page or after reconnect, so the
 * caller must share this buffer across both paths. */
export type Pieces = ReadonlyMap<string, readonly Frame[]>;

/** Return null while parts are missing and the reconstructed record once
 * complete. If the completed text does not parse, return a frame at that
 * sequence with a visible omission note rather than dropping it. */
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
    // Preserve the sequence with an omission note, as for oversized records,
    // so parse failure is visible rather than silently removing a record.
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
