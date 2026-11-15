/**
 * The push payload — the third protocol between the server and this app, and
 * the smallest of the three.
 *
 * It does not ride a `Frame`, so nothing in `frame-body.ts` reaches it and
 * nothing here should reach back: this module is imported by `sw.ts`, which
 * builds as its own bundle, and a dependency added here is code shipped into
 * every service worker for the sake of one field.
 *
 * A wake-up is `{"kind": …}` and nothing else. That is the security property
 * rather than minimalism — the payload is decrypted inside a worker running on
 * this app's origin, where its extractable private keys sit in IndexedDB, so
 * the less a wake-up can say the less one can be made to say. It names what
 * happened and nothing about it; opening the app is how the operator finds out
 * more. Nothing a device or a resident wrote travels on this path, and the
 * only use made of the word here is to display it — `showNotification` renders
 * text, never markup, and nothing below acts on the value.
 *
 * The words are the server's, minted in the control plane and passed through
 * `crates/tunneld/src/push.rs`, which is where the vocabulary is declared.
 * `PUSH_KINDS` below is this language's copy of that declaration and is
 * checked against it by `test/sw.test.ts`, which reads the Rust enum. Before
 * both sides named these words, the only statement of this protocol was that
 * the sender and the reader happened to spell the same three strings — and a
 * test on each side had been carrying a fourth, `approval_pending`, that
 * nothing has ever sent.
 */

/** The kinds the server names, mirroring `PushKind` in
 *  `crates/tunneld/src/push.rs`. Declared rather than used: nothing in this
 *  app branches on which kind arrived, and the list exists so that the two
 *  languages can be compared by a test instead of by eye. */
export const PUSH_KINDS = [
  'resident_exited',
  'approval_requested',
  'trace_store_failed',
  'deploy_requested',
  'root_requested',
] as const;

export type PushKind = (typeof PUSH_KINDS)[number];

/** A wake-up, once it has been read. `kind` is a plain string and not a
 *  `PushKind`: the control plane is a separate binary that need not be the
 *  same age as this app, so a word not in the list above is a newer server and
 *  is carried through. Nothing acts on it, so there is nothing to get wrong by
 *  not recognising it — and a notification withheld is silence, which on this
 *  path cannot be told apart from the server having nothing to say. */
export interface PushPayload {
  kind: string;
}

/** Reads a decrypted push payload, or `null` if it is not one.
 *
 *  `kind` is required and must be a non-empty string, because it is the whole
 *  payload; a field beside it is tolerated, which is what lets this protocol
 *  grow without a version bump, and a bump is every installed copy of the app
 *  dead until it is force-closed once.
 *
 *  An array is not a payload — it carries no `kind`, so the property check
 *  below turns it away and an `Array.isArray` guard beside it was code no
 *  mutation could make fail. Worth stating anyway, because it is the one place
 *  the two languages could have disagreed for free: `serde`'s derived reader
 *  fills a struct from a JSON sequence positionally, so `["resident_exited"]`
 *  read back as a payload in Rust until that was refused there explicitly. */
export function parsePushPayload(data: unknown): PushPayload | null {
  if (data === null || typeof data !== 'object') return null;
  const kind = (data as { kind?: unknown }).kind;
  if (typeof kind !== 'string' || kind === '') return null;
  return { kind };
}

/** What the worker shows. A payload it cannot read still wakes the phone,
 *  unnamed: the notification is what makes the operator open the app, and an
 *  app opened for a reason it cannot state is still an app opened. */
export function notificationFromPush(data: unknown): { title: string; body: string } {
  const payload = parsePushPayload(data);
  return { title: 'tunel', body: payload ? `wake: ${payload.kind}` : 'wake' };
}
