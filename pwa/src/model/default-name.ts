import type { ActivityRow } from './types.js';

/** The name limit is in Unicode code points, counted like Rust’s `chars()`, matching
 * `proto::action::MAX_RESIDENT_NAME_CHARS`. */
export const MAX_RESIDENT_NAME_CHARS = 80;

/** Predict the registry’s default: the unused folder basename, else the
 * lowest free suffix N ≥ 2. Reuse freed suffixes. Clip the basename to the
 * name limit, retaining the complete suffix and trimming its end.
 *
 * The registry allocates transactionally and another device can take this
 * name first, so this is only a hint. Return `undefined` for an unusable
 * basename because the server’s fallback cannot be reproduced here. */
export function predictDefaultName(basename: string, names: Iterable<string>): string | undefined {
  const base = basename.trim();
  if (base === '') return undefined;
  const used = new Set(names);
  const chars = [...base];
  const clip = (room: number): string => chars.slice(0, Math.max(0, room)).join('').trimEnd();
  const whole = clip(MAX_RESIDENT_NAME_CHARS);
  if (!used.has(whole)) return whole;
  for (let n = 2; ; n += 1) {
    const suffix = ` ${n}`;
    const candidate = `${clip(MAX_RESIDENT_NAME_CHARS - [...suffix].length)}${suffix}`;
    if (!used.has(candidate)) return candidate;
  }
}

/** Return an empty basename for the root directory. */
export function folderBasename(path: string): string {
  return path.split('/').filter((part) => part.length > 0).at(-1) ?? '';
}

/** The function counts every registry record, including native children, to match the
 * server’s allocator. Exclude found Claude processes, which have no record. */
export function registeredNames(rows: readonly ActivityRow[]): string[] {
  return rows.filter((row) => row.origin !== 'found').map((row) => row.name);
}

export function predictLaunchName(path: string, rows: readonly ActivityRow[]): string | undefined {
  return predictDefaultName(folderBasename(path), registeredNames(rows));
}
