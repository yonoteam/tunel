import type { ActivityRow } from './types.js';

/** Mirrors `proto::action::MAX_RESIDENT_NAME_CHARS`, counted in characters
 *  (code points) the way Rust's `chars()` counts them. */
export const MAX_RESIDENT_NAME_CHARS = 80;

/** The name the server gives a launch that names none, predicted on the
 *  phone: the folder's own name when no resident holds it, otherwise
 *  `<folder> N` with the lowest N from 2 that none holds, so a freed number
 *  is handed out again. Clipped to the name ceiling with the number kept
 *  whole and the folder's part cut from the end and re-trimmed.
 *
 *  A prediction, not an authority: the server allocates inside the registry
 *  transaction and another device can take the name first. `undefined` where
 *  the folder has no usable name of its own, which is where the server falls
 *  back to a derivation this side cannot reproduce. */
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

/** The last component of `path`, which is what a launch there is named
 *  after; '' for the root. */
export function folderBasename(path: string): string {
  return path.split('/').filter((part) => part.length > 0).at(-1) ?? '';
}

/** Every name the registry holds, read off the activity map: the server's
 *  allocator and its "already used" check count every record's name, a
 *  sub-agent's included. A found Claude Code has no record — it is a process
 *  seen running, never registered — so its name takes nothing. */
export function registeredNames(rows: readonly ActivityRow[]): string[] {
  return rows.filter((row) => row.origin !== 'found').map((row) => row.name);
}

/** `predictDefaultName` for a launch of the folder at `path`, against
 *  `registeredNames`. */
export function predictLaunchName(path: string, rows: readonly ActivityRow[]): string | undefined {
  return predictDefaultName(folderBasename(path), registeredNames(rows));
}
