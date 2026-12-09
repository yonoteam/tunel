import type { StoredDiagnostics } from './diagnostics/recorder.js';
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
    // Request errors propagate before the default abort action sets
    // `tx.error`, so retain the request error as well.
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

// Persist each session's explorer path so reopening returns to the last
// directory or file, including after a deploy force-closes the app. Store
// paths only: cached listings and file contents could misrepresent the
// current filesystem, which must be read from the server.
const EXPLORER_KEY = 'explorer';

/** Map session ids to their last explorer paths. */
export type ExplorerLocations = Record<string, string>;

/** Validate persisted records across builds so non-string values cannot
 * reach browse requests. */
function readLocations(raw: unknown): ExplorerLocations {
  if (typeof raw !== 'object' || raw === null) return {};
  const out: ExplorerLocations = {};
  for (const [id, path] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof path === 'string') out[id] = path;
  }
  return out;
}

/** Separate read and write
 * transactions allow concurrent edits to overwrite each other's locations.
 * Returning `null` from `edit` skips an unchanged write. */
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

/** Fall back to the session root when no location is stored, never to
 * another session's path. */
export async function loadExplorerLocation(modelId: string): Promise<string | null> {
  return (await loadExplorerLocations())[modelId] ?? null;
}

export async function saveExplorerLocation(modelId: string, path: string): Promise<void> {
  await editLocations((m) => ({ ...m, [modelId]: path }));
}

/** Remove the persisted explorer reference when its session is forgotten. */
export async function forgetExplorerLocation(modelId: string): Promise<void> {
  await editLocations((m) => {
    if (!(modelId in m)) return null;
    const { [modelId]: _gone, ...rest } = m;
    return rest;
  });
}

// Store the PIN-wrapped deploy key (`deploy-identity.ts`) under a new key in
// the existing `keys` store. Adding a store would require a schema version
// change in both `store.ts` and `identity.ts`, whose separate `openDb`
// implementations would otherwise conflict with `VersionError`.
// Never persist the unwrapped private key. It exists only in memory while
// callers retain the `Uint8Array` returned by `unwrapDeployKey`.
const DEPLOY_KEY = 'deploy';

/** The validator bounds untrusted stored Argon2 costs before `argon2idAsync` or PIN checking.
 * A planted 1 GiB `m` measured 28.8 seconds and 1.18 GB resident memory.
 * Several-GiB `m` and maximum `dkLen` did not finish in 90 seconds. Maximum
 * `t` did not return during ten minutes and starved the app's event loop.
 * Such costs risk freezing or killing a phone tab.
 * Reject out-of-range profiles instead of clamping: a partial or altered
 * derivation cannot unwrap the key. The `t` and `m` bounds allow several
 * times the costs in `DEPLOY_ARGON2_OPTS`. Bound `p` even though that profile
 * uses no parallelism. Require `dkLen` 32 because `wrapDeployKey` seals a
 * 32-byte ed25519 private key. */
function boundedArgon2(a: Record<string, unknown>): ArgonOpts | null {
  const { t, m, p, dkLen } = a;
  if (typeof t !== 'number' || !Number.isInteger(t) || t < 1 || t > 10) return null;
  if (typeof m !== 'number' || !Number.isInteger(m) || m < 8192 || m > 262144) return null;
  if (typeof p !== 'number' || !Number.isInteger(p) || p < 1 || p > 4) return null;
  if (dkLen !== 32) return null;
  return { t, m, p, dkLen };
}

/** The reader treats malformed or out-of-bounds persisted keys as absent before calling
 * `unwrapDeployKey`. Reconstruct `argon2` from exactly the four validated
 * fields. Extra fields such as `version` are dropped, so any future profile
 * field that must persist requires extending this reader explicitly. */
function readWrappedKey(raw: unknown): WrappedKey | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.salt !== 'string' || typeof r.nonce !== 'string' || typeof r.ciphertext !== 'string') return null;
  if (typeof r.argon2 !== 'object' || r.argon2 === null) return null;
  const argon2 = boundedArgon2(r.argon2 as Record<string, unknown>);
  if (!argon2) return null;
  const key: WrappedKey = { salt: r.salt, nonce: r.nonce, ciphertext: r.ciphertext, argon2 };
  // Older keys have no public key or enrolment marks and need no migration.
  // Reject invalid public-key metadata and its marks together: `deploy_enroll`
  // could not have carried that public key. Retain the wrapped key itself.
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

/** The function marks the stored key as echoed by the server (`sent`) or confirmed at the
 * desk (`done`). Match `publicHex` and write within one transaction so a late
 * update cannot mark a replacement key. */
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

/** The function matches and deletes within one transaction so a concurrent key replacement
 * cannot be removed. */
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

// Display preferences belong to this device, not the server. Add a key in
// the existing store without a schema bump, as for `DEPLOY_KEY`.
const DISPLAY_KEY = 'display-prefs';
const DIAGNOSTICS_KEY = 'diagnostics';

export interface DisplayPrefs {
  readonly formatMessages: boolean;
  readonly thinkingAnimation: boolean;
}

export const DEFAULT_DISPLAY_PREFS: DisplayPrefs = { formatMessages: true, thinkingAnimation: true };

/** Default invalid fields independently so an older or damaged record
 * retains its valid boolean preferences. */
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

export async function loadDiagnostics(): Promise<StoredDiagnostics | null> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const request = db.transaction(STORE, 'readonly').objectStore(STORE).get(DIAGNOSTICS_KEY);
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const state = request.result as Partial<StoredDiagnostics> | null | undefined;
      if (!state || typeof state.recording !== 'string' || !/^[0-9a-f]{32}$/.test(state.recording)
        || typeof state.until !== 'number' || !Number.isSafeInteger(state.until)
        || typeof state.nextSegment !== 'number' || !Number.isInteger(state.nextSegment)
        || state.nextSegment < 0 || state.nextSegment >= 0xffff_ffff) {
        resolve(null);
        return;
      }
      resolve({ recording: state.recording, until: state.until, nextSegment: state.nextSegment });
    };
  });
}

export async function saveDiagnostics(state: StoredDiagnostics | null): Promise<void> {
  await putDurably(state, DIAGNOSTICS_KEY);
}
