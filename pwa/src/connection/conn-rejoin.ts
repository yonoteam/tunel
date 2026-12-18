import type { Frame } from '../wire.js';

/** Exact body text emitted by older clients when incompatible part sets failed
 * to join. Other omission markers cannot be repaired by fetching them again. */
export const LEGACY_UNJOINED_TEXT = 'Part of this message went missing on the way, so it can’t be shown. It is kept in full.';

export function isUnjoinedBody(body: unknown): boolean {
  if (body === null || typeof body !== 'object') return false;
  const b = body as { unjoined?: unknown; omitted_bytes?: unknown; text?: unknown };
  return typeof b.omitted_bytes === 'number' && (b.unjoined === true || b.text === LEGACY_UNJOINED_TEXT);
}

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
          unjoined: true,
          omitted_bytes: text.length,
        },
      },
    };
  }
}
