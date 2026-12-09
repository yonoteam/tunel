/**
 * Push uses its own payload protocol rather than `Frame`. Keep this module
 * independent of `frame-body.ts`: `sw.ts` imports it into a separate bundle,
 * so added dependencies also ship in every service worker.
 *
 * The server sends `kind` and an optional resident name, end-to-end encrypted
 * for the subscribed device. Push is decrypted by a worker on the origin
 * that stores extractable private keys in IndexedDB, so restrict the
 * payload's influence to notification text.
 * The operator opens the app for details. The server chooses the kind in the
 * control plane and sends it through `tunneld`. Rendering uses text through
 * `showNotification`, never markup, and performs no action based on the kind.
 *
 * The authoritative vocabulary is in `crates/proto/src/push.rs`. The test
 * `test/sw.test.ts` compares it with `PUSH_KINDS` to detect protocol drift.
 */

/** Mirror Rust's `PushKind` for cross-language conformance tests. */
export const PUSH_KINDS = [
  'resident_exited',
  'approval_requested',
  'trace_store_failed',
  'deploy_requested',
  'root_requested',
] as const;

export type PushKind = (typeof PUSH_KINDS)[number];

export const PUSH_TITLE = 'Tunel';
export const PUSH_BODY = {
  resident_exited: (name?: string) => `${name || 'A resident'} ended.`,
  approval_requested: (name?: string) => `${name || 'A resident'} is waiting for your answer.`,
  trace_store_failed: () => 'A conversation could not be saved on the computer.',
  deploy_requested: () => 'A deploy is waiting for approval.',
  root_requested: () => 'A root command is waiting for approval.',
  unknown: () => 'Something needs your attention.',
} satisfies Record<PushKind | 'unknown', (name?: string) => string>;

/** The payload accepts unknown kinds from newer servers as text. Rejecting them would
 * suppress notifications indistinguishably from no event having occurred. */
export interface PushPayload {
  kind: string;
  name?: string;
}

/** The parser requires a non-empty `kind` and tolerates additional fields so installed
 * apps remain compatible with protocol extensions without a version bump
 * that would require installed apps to reload. Arrays fail the property
 * check, and an `Array.isArray` guard beside it was code no
 * mutation could make fail. The derived `serde` reader
 * fills a struct from a JSON sequence positionally, so `["resident_exited"]`
 * read back as a payload in Rust until that was refused there explicitly. */
export function parsePushPayload(data: unknown): PushPayload | null {
  if (data === null || typeof data !== 'object') return null;
  const kind = (data as { kind?: unknown }).kind;
  if (typeof kind !== 'string' || kind === '') return null;
  const name = (data as { name?: unknown }).name;
  return { kind, ...(typeof name === 'string' ? { name } : {}) };
}

/** Unreadable payloads still produce an unnamed notification so the operator
 * can open the app to inspect the event. */
export function notificationFromPush(data: unknown): { title: string; body: string } {
  const payload = parsePushPayload(data);
  const describe: (name?: string) => string = payload && Object.hasOwn(PUSH_BODY, payload.kind)
    ? PUSH_BODY[payload.kind as keyof typeof PUSH_BODY] : PUSH_BODY.unknown;
  return { title: PUSH_TITLE, body: describe(payload?.name) };
}
