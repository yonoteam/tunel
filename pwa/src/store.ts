import type { PairingBundle } from './wire.js';
import type { WrappedKey } from './deploy-identity.js';
import type { ArgonOpts } from '@vendor/@noble/hashes/argon2.js';

export interface PairedState { serverPubHex: string; deviceId: string; wsUrl: string }

function b64urlDecode(s: string): string {
  const b64 = s.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((s.length + 3) % 4);
  return atob(b64);
}

export function parseBundle(input: string): PairingBundle {
  let jsonText = input.trim();
  const frag = jsonText.includes('#pair=') ? jsonText.slice(jsonText.indexOf('#pair=') + 6) : null;
  let b: PairingBundle;
  try {
    if (frag) jsonText = b64urlDecode(frag);
    b = JSON.parse(jsonText) as PairingBundle;
  } catch { throw new Error('invalid pairing bundle'); }
  const okHex = typeof b.server_pub_hex === 'string' && /^[0-9a-fA-F]{64}$/.test(b.server_pub_hex);
  const okUrl = typeof b.ws_url === 'string' && /^wss?:\/\//.test(b.ws_url);
  if (!b.token || !okHex || !okUrl) throw new Error('invalid pairing bundle');
  return b;
}

const DB = 'tunel';
const STORE = 'keys';
const KEY = 'pairing';

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB, 1);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(STORE)) req.result.createObjectStore(STORE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

/** A successful request only means IndexedDB accepted the write into its
 * transaction. Callers may reload or close the page as soon as a save
 * resolves, so the durable boundary is the transaction completing. */
async function putDurably(value: unknown, key: string): Promise<void> {
  const db = await openDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE, 'readwrite');
    const request = tx.objectStore(STORE).put(value, key);
    const writeError = () => request.error ?? tx.error ?? new Error('IndexedDB write transaction failed');
    tx.oncomplete = () => resolve();
    // A request error bubbles through the transaction before the default
    // abort action has populated tx.error, so retain the request itself.
    tx.onerror = () => reject(writeError());
    tx.onabort = () => reject(writeError());
  });
}

export async function savePairedState(s: PairedState): Promise<void> {
  await putDurably(s, KEY);
}

export async function loadPairedState(): Promise<PairedState | null> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readonly').objectStore(STORE).get(KEY);
    r.onsuccess = () => resolve((r.result as PairedState) ?? null);
    r.onerror = () => reject(r.error);
  });
}

// Where the file explorer was last open, per session, so that the folder icon
// in a conversation returns to the directory or file the operator left rather
// than to the session root. It lives beside the pairing record in IndexedDB
// rather than in a module variable because the app is force-closed during a
// deploy, which is exactly when the location is wanted next.
//
// A path and nothing else. A cached listing or file body would be a stale
// picture of someone's filesystem; only the server knows what is there now.
const EXPLORER_KEY = 'explorer';

/** Session id -> the path the explorer was last showing for it. */
export type ExplorerLocations = Record<string, string>;

/** Anything that is not a string path is dropped rather than trusted: this
 *  record outlives the build that wrote it, and a non-string here would be
 *  handed straight to a browse request. */
function readLocations(raw: unknown): ExplorerLocations {
  if (typeof raw !== 'object' || raw === null) return {};
  const out: ExplorerLocations = {};
  for (const [id, path] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof path === 'string') out[id] = path;
  }
  return out;
}

/** Read-modify-write inside one transaction. Two writes racing across
 *  separate transactions would let the later read a map the earlier had
 *  already superseded, and the loser's location would vanish. Returning
 *  `null` from `edit` means nothing changed and skips the write. */
function editLocations(edit: (m: ExplorerLocations) => ExplorerLocations | null): Promise<void> {
  return openDb().then((db) => new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE, 'readwrite');
    const os = tx.objectStore(STORE);
    const r = os.get(EXPLORER_KEY);
    r.onsuccess = () => {
      const next = edit(readLocations(r.result));
      if (next) os.put(next, EXPLORER_KEY);
    };
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error);
  }));
}

export async function loadExplorerLocations(): Promise<ExplorerLocations> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readonly').objectStore(STORE).get(EXPLORER_KEY);
    r.onsuccess = () => resolve(readLocations(r.result));
    r.onerror = () => reject(r.error);
  });
}

/** Null for a session that has never had one, so a caller that cannot tell
 *  falls back to the session root rather than to some other session's path. */
export async function loadExplorerLocation(modelId: string): Promise<string | null> {
  return (await loadExplorerLocations())[modelId] ?? null;
}

export async function saveExplorerLocation(modelId: string, path: string): Promise<void> {
  await editLocations((m) => ({ ...m, [modelId]: path }));
}

/** Called when a session is forgotten. The location is the only thing left
 *  naming it here, and a removal that leaves it behind is a removal that did
 *  not finish. */
export async function forgetExplorerLocation(modelId: string): Promise<void> {
  await editLocations((m) => {
    if (!(modelId in m)) return null;
    const { [modelId]: _gone, ...rest } = m;
    return rest;
  });
}

// The deploy-approval key, wrapped under the operator's PIN
// (pwa/src/deploy-identity.ts). Beside `pairing` and `explorer` under the
// same `keys` object store rather than a store of its own — a new persisted
// value here is a new string key, never a schema version bump (no
// `onupgradeneeded` change), because store.ts and identity.ts each open this
// same database with their own copy of `openDb()` and a version bump would
// need changing both or they fight over `VersionError`.
//
// Only ever the *wrapped* form. The unwrapped private key is never written
// to IndexedDB under any key, here or elsewhere — it exists in memory only
// for as long as a caller holds the `Uint8Array` `unwrapDeployKey` returned.
const DEPLOY_KEY = 'deploy';

/** Bounds on a stored Argon2 profile, applied before any of it ever reaches
 *  `argon2idAsync`. A wrapped blob is untrusted, on-disk data read *before*
 *  any PIN is checked, and an unbounded cost parameter there is not merely a
 *  slow derivation: a planted `m` of 1 GiB measured at 28.8 seconds and 1.18
 *  GB of resident memory before returning, several-GiB `m` and a maxed-out
 *  `dkLen` did not finish in 90 seconds, and a maxed-out `t` never returned
 *  at all and starved this app's own event loop for the ten minutes it was
 *  left running. On a phone the first of those is already a frozen or
 *  killed tab. Every realistic re-tune of `DEPLOY_ARGON2_OPTS`
 *  (`deploy-identity.ts`) stays well inside this range; the range is
 *  refused rather than clamped, since a caller cannot use only part of an
 *  attempted derivation and clamping would silently accept a value nobody
 *  meant. `t` and `m`'s bounds have several times the headroom
 *  `DEPLOY_ARGON2_OPTS` currently needs, `p` is bounded even though this
 *  constant does not use parallelism, and `dkLen` is required to be exactly
 *  32 because `wrapDeployKey` seals a 32-byte ed25519 private key and any
 *  other length could not have come from this module's own `wrapDeployKey`. */
function boundedArgon2(a: Record<string, unknown>): ArgonOpts | null {
  const { t, m, p, dkLen } = a;
  if (typeof t !== 'number' || !Number.isInteger(t) || t < 1 || t > 10) return null;
  if (typeof m !== 'number' || !Number.isInteger(m) || m < 8192 || m > 262144) return null;
  if (typeof p !== 'number' || !Number.isInteger(p) || p < 1 || p > 4) return null;
  if (dkLen !== 32) return null;
  return { t, m, p, dkLen };
}

/** Anything that is not a well-formed, in-bounds `WrappedKey` is read back
 *  as absent, the same posture `readLocations` takes above: this record
 *  outlives the build that wrote it, and a malformed or out-of-range value
 *  here must never be handed to `unwrapDeployKey` as if it were real
 *  ciphertext. Reconstructs `argon2` from exactly the four fields
 *  `boundedArgon2` validated — a `version`, or any other field
 *  `DEPLOY_ARGON2_OPTS` might grow later, is silently dropped here rather
 *  than carried through. That is fine for any re-tune within today's four
 *  fields; a future field that itself needs to survive a read would need
 *  this function extended to know about it, the same way `dkLen` would have
 *  needed adding here the day `wrapDeployKey` started setting it. */
function readWrappedKey(raw: unknown): WrappedKey | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.salt !== 'string' || typeof r.nonce !== 'string' || typeof r.ciphertext !== 'string') return null;
  if (typeof r.argon2 !== 'object' || r.argon2 === null) return null;
  const argon2 = boundedArgon2(r.argon2 as Record<string, unknown>);
  if (!argon2) return null;
  const key: WrappedKey = { salt: r.salt, nonce: r.nonce, ciphertext: r.ciphertext, argon2 };
  // A key stored by an older build carries none of these and is returned as
  // it was, unmigrated. A public key that is not 64 hex characters is not one
  // `deploy_enroll` could have carried, so it is dropped with the marks that
  // describe it, and the key reads as an older build's.
  if (typeof r.public_hex === 'string' && /^[0-9a-f]{64}$/.test(r.public_hex)) {
    key.public_hex = r.public_hex;
    key.sent = r.sent === true;
    key.done = r.done === true;
  }
  return key;
}

export async function saveDeployKey(wrapped: WrappedKey): Promise<void> {
  await putDurably(wrapped, DEPLOY_KEY);
}

/** Records what has become of the stored key: the server has echoed it
 *  (`sent`), or the operator has finished at the computer (`done`).
 *
 *  Read and written in one transaction, and only when the stored key is still
 *  the one named by `publicHex`: a mark that arrives after another key has
 *  replaced it describes a key that is gone, and must not be written onto the
 *  new one. Answers whether the mark was written. */
export async function markDeployKey(
  publicHex: string, marks: { sent?: boolean; done?: boolean },
): Promise<boolean> {
  const db = await openDb();
  return new Promise<boolean>((resolve, reject) => {
    const tx = db.transaction(STORE, 'readwrite');
    const os = tx.objectStore(STORE);
    let written = false;
    const r = os.get(DEPLOY_KEY);
    r.onsuccess = () => {
      const held = readWrappedKey(r.result);
      if (!held || held.public_hex !== publicHex) return;
      os.put({ ...held, ...marks }, DEPLOY_KEY);
      written = true;
    };
    tx.oncomplete = () => resolve(written);
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error);
  });
}

/** Removes the stored key, only while it is still the one named by
 *  `publicHex`, in one transaction for the same reason `markDeployKey` reads
 *  and writes in one. Answers whether it was removed. */
export async function forgetDeployKey(publicHex: string): Promise<boolean> {
  const db = await openDb();
  return new Promise<boolean>((resolve, reject) => {
    const tx = db.transaction(STORE, 'readwrite');
    const os = tx.objectStore(STORE);
    let removed = false;
    const r = os.get(DEPLOY_KEY);
    r.onsuccess = () => {
      const held = readWrappedKey(r.result);
      if (!held || held.public_hex !== publicHex) return;
      os.delete(DEPLOY_KEY);
      removed = true;
    };
    tx.oncomplete = () => resolve(removed);
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error);
  });
}

export async function loadDeployKey(): Promise<WrappedKey | null> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readonly').objectStore(STORE).get(DEPLOY_KEY);
    r.onsuccess = () => resolve(readWrappedKey(r.result));
    r.onerror = () => reject(r.error);
  });
}

// How a conversation is drawn on this phone. Kept here, beside the pairing
// record, because it is a choice about this screen and nothing the server
// needs to know; a new value is a new string key under the same `keys` store,
// never a schema bump (see DEPLOY_KEY above).
const DISPLAY_KEY = 'display-prefs';

export interface DisplayPrefs {
  readonly formatMessages: boolean;
  readonly thinkingAnimation: boolean;
}

export const DEFAULT_DISPLAY_PREFS: DisplayPrefs = { formatMessages: true, thinkingAnimation: true };

/** Per field: a record written by another build, or damaged, gives each field
 *  it does not hold as a boolean its default rather than discarding the one
 *  it does hold. */
function readDisplayPrefs(raw: unknown): DisplayPrefs {
  const r = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  return {
    formatMessages: typeof r.formatMessages === 'boolean' ? r.formatMessages : DEFAULT_DISPLAY_PREFS.formatMessages,
    thinkingAnimation: typeof r.thinkingAnimation === 'boolean' ? r.thinkingAnimation : DEFAULT_DISPLAY_PREFS.thinkingAnimation,
  };
}

export async function loadDisplayPrefs(): Promise<DisplayPrefs> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const r = db.transaction(STORE, 'readonly').objectStore(STORE).get(DISPLAY_KEY);
    r.onsuccess = () => resolve(readDisplayPrefs(r.result));
    r.onerror = () => reject(r.error);
  });
}

export async function saveDisplayPrefs(p: DisplayPrefs): Promise<void> {
  await putDurably(readDisplayPrefs(p), DISPLAY_KEY);
}
