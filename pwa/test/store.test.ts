import { test, expect, vi, afterEach } from 'vitest';
import 'fake-indexeddb/auto';
import {
  parseBundle, savePairedState, loadPairedState,
  saveExplorerLocation, loadExplorerLocation, loadExplorerLocations, forgetExplorerLocation,
  saveDeployKey, loadDeployKey, markDeployKey, forgetDeployKey, loadDisplayPrefs, saveDisplayPrefs, DEFAULT_DISPLAY_PREFS,
} from '../src/store.js';
import { generateDeployKey, wrapDeployKey, unwrapDeployKey } from '../src/deploy-identity.js';

afterEach(() => vi.unstubAllGlobals());

const bundle = {
  token: 'tok', server_pub_hex: 'ab'.repeat(32),   ws_url: 'wss://10.7.0.1/ws', wg_endpoint: 'vpn:51820', wg_subnet_base: '10.7.0',
};

test('parseBundle accepts raw JSON', () => {
  expect(parseBundle(JSON.stringify(bundle))).toEqual(bundle);
});

test('parseBundle accepts a #pair= base64url fragment and a full URL', () => {
  const b64url = btoa(JSON.stringify(bundle)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  expect(parseBundle(`#pair=${b64url}`)).toEqual(bundle);
  expect(parseBundle(`https://10.7.0.1/#pair=${b64url}`)).toEqual(bundle);
});

test('parseBundle rejects junk and a bad server key', () => {
  expect(() => parseBundle('not json')).toThrow('invalid pairing bundle');
  expect(() => parseBundle(JSON.stringify({ ...bundle, server_pub_hex: 'xy' }))).toThrow();
});

test('parseBundle rejects a malformed #pair= fragment with the standard error, not a raw DOMException', () => {
  expect(() => parseBundle('#pair=!!!not-base64!!!')).toThrow('invalid pairing bundle');
});

test('paired state round-trips through IndexedDB', async () => {
  await savePairedState({ serverPubHex: 'ab'.repeat(32), deviceId: 'de'.repeat(32), wsUrl: 'wss://h/ws' });
  const s = await loadPairedState();
  expect(s?.wsUrl).toBe('wss://h/ws');
});

type DurableSaveControl = {
  readonly opened: Promise<void>;
  readonly request: IDBRequest;
  readonly transaction: IDBTransaction;
  setRequestError(error: DOMException): void;
  setTransactionError(error: DOMException): void;
};

/** A small controllable IndexedDB boundary: opening succeeds immediately,
 * while request success and transaction completion remain independent. Real
 * IndexedDB fires them in that order, but only the latter makes a write safe
 * to follow with reload/close. */
function controlDurableSave(): DurableSaveControl {
  let opened!: () => void;
  const openedPromise = new Promise<void>((resolve) => { opened = resolve; });
  let requestError: DOMException | null = null;
  let transactionError: DOMException | null = null;
  const request = { get error() { return requestError; } } as IDBRequest;
  const transaction = {
    get error() { return transactionError; },
    objectStore: () => ({ put: () => request }),
  } as unknown as IDBTransaction;
  const db = {
    transaction: () => {
      opened();
      return transaction;
    },
  } as unknown as IDBDatabase;
  const openRequest = { result: db } as IDBOpenDBRequest;
  vi.stubGlobal('indexedDB', {
    open: () => {
      queueMicrotask(() => {
        const handler = openRequest.onsuccess;
        if (typeof handler === 'function') handler.call(openRequest, new Event('success'));
      });
      return openRequest;
    },
  });
  return {
    opened: openedPromise,
    request,
    transaction,
    setRequestError: (error) => { requestError = error; },
    setTransactionError: (error) => { transactionError = error; },
  };
}

function fire(target: IDBRequest | IDBTransaction, event: 'success' | 'complete' | 'error' | 'abort'): void {
  const handler = (target as unknown as Record<string, unknown>)[`on${event}`];
  if (typeof handler === 'function') handler.call(target, new Event(event));
}

/** Yields one event-loop task, after promise continuations already queued by
 * an IndexedDB event have drained. The message is the signal; no clock or
 * duration decides when the assertion runs. */
function afterMicrotasks(): Promise<void> {
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    channel.port1.onmessage = () => {
      channel.port1.close();
      channel.port2.close();
      resolve();
    };
    channel.port2.postMessage(null);
  });
}

const durableSaves = [
  ['pairing state', () => savePairedState({ serverPubHex: 'ab'.repeat(32), deviceId: 'de'.repeat(32), wsUrl: 'wss://h/ws' })],
  ['deploy key', () => saveDeployKey({
    salt: '00'.repeat(16), nonce: '11'.repeat(12), ciphertext: 'AAAA',
    argon2: { t: 2, m: 19456, p: 1, dkLen: 32 },
  })],
  ['display preferences', () => saveDisplayPrefs({ formatMessages: false, thinkingAnimation: true })],
] as const;

test.each(durableSaves)('%s save resolves only when its write transaction completes', async (_label, save) => {
  const control = controlDurableSave();
  let settled = false;
  const saving = save().then(() => { settled = true; });
  await control.opened;

  fire(control.request, 'success');
  await afterMicrotasks();
  expect(settled).toBe(false);

  fire(control.transaction, 'complete');
  await saving;
  expect(settled).toBe(true);
});

test.each(durableSaves)('%s save rejects with the request error before transaction error is populated', async (_label, save) => {
  const failure = new DOMException('request failure', 'UnknownError');
  const control = controlDurableSave();
  const saving = save();
  const rejected = expect(saving).rejects.toBe(failure);
  await control.opened;

  expect(control.request.error).toBeNull();
  expect(control.transaction.error).toBeNull();
  control.setRequestError(failure);
  fire(control.transaction, 'error');
  await rejected;
});

test.each(durableSaves)('%s save rejects with the transaction error when its write transaction aborts', async (_label, save) => {
  const failure = new DOMException('abort failure', 'AbortError');
  const control = controlDurableSave();
  const saving = save();
  const rejected = expect(saving).rejects.toBe(failure);
  await control.opened;

  control.setTransactionError(failure);
  fire(control.transaction, 'abort');
  await rejected;
});

test.each(durableSaves)('%s save rejects with a meaningful error when an explicit abort has no stored error', async (_label, save) => {
  const control = controlDurableSave();
  const saving = save();
  const rejected = expect(saving).rejects.toThrow('IndexedDB write transaction failed');
  await control.opened;

  fire(control.transaction, 'abort');
  await rejected;
});

/** Reopens the store the way a force-close does: the module instance and
 *  anything it held in memory are gone, the browser's IndexedDB is not.
 *
 *  Every read below goes through the *reopened* module. Asserting through the
 *  module that performed the write would pass against an implementation with
 *  no persistence whatsoever, which is the whole failure this covers — the
 *  operator force-closes the app during a deploy, and the location is wanted
 *  precisely on the reopen. */
async function reopenStore() {
  vi.resetModules();
  return import('../src/store.js');
}

test('an explorer location survives the app being force-closed', async () => {
  await saveExplorerLocation('m-alpha', '/srv/work/alpha/notes');
  const reopened = await reopenStore();
  expect(await reopened.loadExplorerLocation('m-alpha')).toBe('/srv/work/alpha/notes');
});

test('the location kept for a session is the last one written, not the first', async () => {
  await saveExplorerLocation('m-beta', '/srv/work/beta');
  await saveExplorerLocation('m-beta', '/srv/work/beta/src/deep/file.rs');
  const reopened = await reopenStore();
  expect(await reopened.loadExplorerLocation('m-beta')).toBe('/srv/work/beta/src/deep/file.rs');
});

test('a session with no stored location reads as nothing, never as another session\'s path', async () => {
  await saveExplorerLocation('m-gamma', '/srv/work/gamma');
  const reopened = await reopenStore();
  expect(await reopened.loadExplorerLocation('m-never-opened')).toBeNull();
});

test('a forgotten session leaves no location behind to resurrect it', async () => {
  await saveExplorerLocation('m-gone', '/srv/work/gone');
  await saveExplorerLocation('m-kept', '/srv/work/kept');
  await forgetExplorerLocation('m-gone');
  const reopened = await reopenStore();
  expect(await reopened.loadExplorerLocation('m-gone')).toBeNull();
  expect('m-gone' in (await reopened.loadExplorerLocations())).toBe(false);
  expect(await reopened.loadExplorerLocation('m-kept')).toBe('/srv/work/kept');
});

// -------------------------------------------------------------- deploy key

/** Deletes the `'deploy'` entry directly against the shared fake-IndexedDB
 *  `tunel` database, bypassing store.ts entirely (there is no exported
 *  `forgetDeployKey`). Exists so `no deploy key saved reads back as null`
 *  below is correct regardless of what any other test in this file has
 *  already written under that key — this file's `tunel` database is shared
 *  across every test, the same way it is for `explorer`/`pairing` above, so
 *  a test asserting "nothing saved" cannot rely on running before whichever
 *  test happens to save one first without becoming a silent no-op the
 *  moment someone reorders these. */
async function deleteDeployKeyForTest(): Promise<void> {
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const req = indexedDB.open('tunel', 1);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains('keys')) req.result.createObjectStore('keys');
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  await new Promise<void>((resolve, reject) => {
    const r = db.transaction('keys', 'readwrite').objectStore('keys').delete('deploy');
    r.onsuccess = () => resolve(); r.onerror = () => reject(r.error);
  });
  db.close();
}

test('no deploy key saved reads back as null, not as some other stored value', async () => {
  await deleteDeployKeyForTest();
  await saveExplorerLocation('m-unrelated', '/srv/unrelated');
  await savePairedState({ serverPubHex: 'ab'.repeat(32), deviceId: 'cd'.repeat(32), wsUrl: 'wss://h/ws' });
  expect(await loadDeployKey()).toBeNull();
});

/** Property: a wrapped deploy key put into IndexedDB by `saveDeployKey`
 *  survives the app being force-closed and reopened — the same property
 *  `saveExplorerLocation` is measured against above, and for the same
 *  reason: a deploy is exactly when the app gets force-closed.
 *
 *  Reads back through a *reopened* module (`reopenStore`), never through
 *  the object this test itself wrote — asserting `wrapped === (await
 *  loadDeployKey())` would pass even if `saveDeployKey` held its argument in
 *  a module-level variable and never touched IndexedDB at all, since the
 *  reference would still be `wrapped` either way. Reopening severs that: a
 *  fresh module instance holds nothing in memory, so a value it can still
 *  produce came from IndexedDB.
 *
 *  Mutation: change `saveDeployKey`/`loadDeployKey` to hold the wrapped key
 *  in a module-level variable instead of writing/reading the `keys` object
 *  store. Run: `reopened.loadDeployKey()` returns `null` (a fresh module
 *  instance's variable starts empty), and the `toEqual(wrapped)` assertion
 *  below fails. Reverted after confirming the failure. */
// Two real Argon2id derivations (wrap, then unwrap) in one test — the
// vitest default 5s timeout is tight for that under a full parallel run
// alongside every other test file's own CPU, `deploy-identity.test.ts`'s
// own `SLOW` constant exists for the identical reason.
test('a wrapped deploy key survives the app being force-closed, and still unwraps', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '3141');
  await saveDeployKey(wrapped);
  const reopened = await reopenStore();
  const reloaded = await reopened.loadDeployKey();
  expect(reloaded).toEqual(wrapped);
  expect(await unwrapDeployKey(reloaded!, '3141')).toEqual(signPriv);
}, 20_000);

/** Property: a value under the `deploy` key that is not a well-formed
 *  `WrappedKey` is read back as `null` rather than handed to a caller as if
 *  it were real ciphertext — the same validate-on-read posture
 *  `readLocations` takes for the explorer record, applied here because a
 *  malformed blob handed straight to `unwrapDeployKey` should fail there
 *  too, but failing earlier, at the store boundary, is the cheaper and
 *  clearer place to catch a build that wrote some other shape under this
 *  key by mistake.
 *
 *  Mutation: remove the shape validation in `readWrappedKey` and return
 *  `raw as WrappedKey` unconditionally. Run: this test's `toBeNull()` fails,
 *  since the malformed object below (missing `nonce` and `argon2`) would be
 *  returned as-is. */
/** Plants an arbitrary value under the `'deploy'` key directly against the
 *  shared fake-IndexedDB `tunel` database, bypassing `saveDeployKey`'s
 *  `WrappedKey` type entirely. This is the only way to get a value onto
 *  that key that `readWrappedKey` was never guaranteed to have produced
 *  itself — a build error, a corrupted database, or (the case the bounds
 *  test below cares about) a planted Argon2 profile nothing legitimate
 *  would ever write. */
async function plantRawDeployValue(raw: unknown): Promise<void> {
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const req = indexedDB.open('tunel', 1);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  await new Promise<void>((resolve, reject) => {
    const r = db.transaction('keys', 'readwrite').objectStore('keys').put(raw, 'deploy');
    r.onsuccess = () => resolve(); r.onerror = () => reject(r.error);
  });
  db.close();
}

test('a malformed value under the deploy key reads back as null', async () => {
  await plantRawDeployValue({ salt: 'ab' });
  const reopened = await reopenStore();
  expect(await reopened.loadDeployKey()).toBeNull();
});

/** Property: an out-of-bounds or wrongly-typed Argon2 profile on a stored
 *  blob is refused at the read boundary, before it ever reaches
 *  `argon2idAsync` — see `boundedArgon2`'s own doc comment in store.ts for
 *  what an unbounded value there actually costs, measured directly: a
 *  planted `m` of 1 GiB ran 28.8 seconds and 1.18 GB of resident memory
 *  before returning; a several-GiB `m` and a maxed-out `dkLen` did not
 *  finish in 90 seconds; a maxed-out `t` never returned at all and starved
 *  this app's own event loop for the ten minutes it was left running. A
 *  wrong PIN, or no PIN at all, must never even reach a derivation that
 *  expensive — every profile below has to read back as `null`.
 *
 *  This test does not itself run `argon2idAsync` against these values — it
 *  only has to prove `readWrappedKey` refuses them before that would
 *  happen, which is a cheap, synchronous check.
 *
 *  Mutation: delete the `t > 10` upper bound in `boundedArgon2` (or any one
 *  of the other range checks). Run: the corresponding row below stops
 *  returning `null` — accepted as in-bounds when it should not be. */
test.each([
  ['m of 1 GiB', { t: 2, m: 1_048_576, p: 1, dkLen: 32 }],
  ['m of ~4 GiB', { t: 2, m: 4_194_304, p: 1, dkLen: 32 }],
  ['dkLen maxed out (u32::MAX)', { t: 2, m: 19456, p: 1, dkLen: 4_294_967_295 }],
  ['t maxed out (u32::MAX)', { t: 4_294_967_295, m: 19456, p: 1, dkLen: 32 }],
  ['t of 0', { t: 0, m: 19456, p: 1, dkLen: 32 }],
  ['p of 5', { t: 2, m: 19456, p: 5, dkLen: 32 }],
  ['m below the floor', { t: 2, m: 4096, p: 1, dkLen: 32 }],
  ['dkLen of 16, not this module\'s own 32-byte output', { t: 2, m: 19456, p: 1, dkLen: 16 }],
  ['non-integer t', { t: 2.5, m: 19456, p: 1, dkLen: 32 }],
  ['NaN m', { t: 2, m: Number.NaN, p: 1, dkLen: 32 }],
  ['negative m', { t: 2, m: -19456, p: 1, dkLen: 32 }],
])('an out-of-bounds or malformed Argon2 profile (%s) reads back as null', async (_label, argon2) => {
  await plantRawDeployValue({ salt: 'ab'.repeat(16), nonce: 'cd'.repeat(12), ciphertext: 'ZmFrZQ==', argon2 });
  const reopened = await reopenStore();
  expect(await reopened.loadDeployKey()).toBeNull();
});

test('Argon2 profiles at the exact edges of the bounds are accepted, not rejected as out-of-range', async () => {
  await plantRawDeployValue({
    salt: 'ab'.repeat(16), nonce: 'cd'.repeat(12), ciphertext: 'ZmFrZQ==',
    argon2: { t: 1, m: 8192, p: 1, dkLen: 32 },
  });
  expect(await (await reopenStore()).loadDeployKey()).not.toBeNull();

  await plantRawDeployValue({
    salt: 'ab'.repeat(16), nonce: 'cd'.repeat(12), ciphertext: 'ZmFrZQ==',
    argon2: { t: 10, m: 262144, p: 4, dkLen: 32 },
  });
  expect(await (await reopenStore()).loadDeployKey()).not.toBeNull();
});

describe('a pairing bundle without a CA fingerprint', () => {
  // The server stopped emitting `ca_fingerprint` because nothing ever checked
  // it: what authenticates a pairing is the pinned server Noise static key,
  // compared against `server_pub_hex` before msg3. Both shapes have to work —
  // a new QR does not carry it, and a QR already printed on paper does.
  const base = {
    token: 'tok',
    server_pub_hex: 'ab'.repeat(32),
    ws_url: 'wss://10.7.0.1/ws',
    wg_endpoint: 'vpn.example.com:51820',
    wg_subnet_base: '10.7.0',
  };

  it('parses when the field is absent', () => {
    const b = parseBundle(JSON.stringify(base));
    expect(b.token).toBe('tok');
    expect(b.ws_url).toBe('wss://10.7.0.1/ws');
    expect(b.ca_fingerprint).toBeUndefined();
  });

  it('still parses a QR printed before the field went away', () => {
    const b = parseBundle(JSON.stringify({ ...base, ca_fingerprint: 'cd'.repeat(32) }));
    expect(b.token).toBe('tok');
    expect(b.wg_subnet_base).toBe('10.7.0');
  });

  it('still refuses a bundle missing something that is actually checked', () => {
    // Without this the two above would pass against a `parseBundle` that
    // validated nothing at all.
    expect(() => parseBundle(JSON.stringify({ ...base, server_pub_hex: 'nope' }))).toThrow();
    expect(() => parseBundle(JSON.stringify({ ...base, token: '' }))).toThrow();
  });
});

// Operator: "a toggle ... to see the messages nicely formatted (as intended) or
// plainly". Kept on this phone, so it must outlive a force-close.
test('display preferences default on, and survive the app being force-closed', async () => {
  expect(await loadDisplayPrefs()).toEqual({ formatMessages: true, thinkingAnimation: true });
  expect(DEFAULT_DISPLAY_PREFS).toEqual({ formatMessages: true, thinkingAnimation: true });
  await saveDisplayPrefs({ formatMessages: false, thinkingAnimation: true });
  const reopened = await reopenStore();
  expect(await reopened.loadDisplayPrefs()).toEqual({ formatMessages: false, thinkingAnimation: true });
});

test('a stored record missing a field, or malformed, loads per field as the default', async () => {
  const db = await new Promise<IDBDatabase>((res, rej) => {
    const r = indexedDB.open('tunel', 1); r.onsuccess = () => res(r.result); r.onerror = () => rej(r.error);
  });
  const put = (v: unknown) => new Promise<void>((res, rej) => {
    const r = db.transaction('keys', 'readwrite').objectStore('keys').put(v, 'display-prefs');
    r.onsuccess = () => res(); r.onerror = () => rej(r.error);
  });
  await put({ formatMessages: false });
  expect(await loadDisplayPrefs()).toEqual({ formatMessages: false, thinkingAnimation: true });
  await put({ formatMessages: 'no', thinkingAnimation: false });
  expect(await loadDisplayPrefs()).toEqual({ formatMessages: true, thinkingAnimation: false });
  await put('garbage');
  expect(await loadDisplayPrefs()).toEqual({ formatMessages: true, thinkingAnimation: true });
});

// ---------------------------------------- the deploy key's public half and marks

const LEGACY = {
  salt: '00'.repeat(16), nonce: '11'.repeat(12), ciphertext: 'AAAA',
  argon2: { t: 2, m: 19456, p: 1, dkLen: 32 },
};
const PUB = 'ab'.repeat(32);

/** An older build stored the wrapped secret alone. It loads exactly as it was
 *  stored, with no field added, and reading it writes nothing back.
 *  Mutation: default `public_hex`/`sent`/`done` onto every key in
 *  `readWrappedKey`. Run: `toEqual(LEGACY)` fails on the added fields. */
test('a key stored by an older build loads unchanged and is not migrated', async () => {
  await plantRawDeployValue(LEGACY);
  const reopened = await reopenStore();
  expect(await reopened.loadDeployKey()).toEqual(LEGACY);
  const raw = await readRawDeployValue();
  expect(raw).toEqual(LEGACY);
});

/** Mutation: drop the three fields from `readWrappedKey`'s return (the
 *  decoder as it was). Run: `public_hex` reads back undefined. */
test('a new key keeps its public half and its marks across a reload', async () => {
  await plantRawDeployValue({ ...LEGACY, public_hex: PUB, sent: true, done: false });
  const reopened = await reopenStore();
  expect(await reopened.loadDeployKey()).toEqual({ ...LEGACY, public_hex: PUB, sent: true, done: false });
});

test('a public half that is not 64 hex characters is dropped with its marks', async () => {
  await plantRawDeployValue({ ...LEGACY, public_hex: 'zz', sent: true, done: true });
  expect(await loadDeployKey()).toEqual(LEGACY);
});

/** Mutation: drop the `public_hex !== publicHex` guard in `markDeployKey`.
 *  Run: the mark lands on the replacing key and `sent` reads true. */
test('a mark is written only onto the key it names', async () => {
  await plantRawDeployValue({ ...LEGACY, public_hex: PUB, sent: false, done: false });
  expect(await markDeployKey(PUB, { sent: true })).toBe(true);
  expect((await loadDeployKey())?.sent).toBe(true);
  expect(await markDeployKey('cd'.repeat(32), { done: true })).toBe(false);
  expect((await loadDeployKey())?.done).toBe(false);
  // A legacy key carries no public half, so nothing can name it.
  await plantRawDeployValue(LEGACY);
  expect(await markDeployKey(PUB, { sent: true })).toBe(false);
  expect(await readRawDeployValue()).toEqual(LEGACY);
});

/** K6 clears the stored key, and only the key it names. Mutation: drop the
 *  `public_hex !== publicHex` guard in `forgetDeployKey`; a forget naming
 *  another key removes this one and the first load reads nothing. */
test('a key is forgotten only when it is the key named', async () => {
  await plantRawDeployValue({ ...LEGACY, public_hex: PUB, sent: false, done: false });
  expect(await forgetDeployKey('cd'.repeat(32))).toBe(false);
  expect((await loadDeployKey())?.public_hex).toBe(PUB);
  expect(await forgetDeployKey(PUB)).toBe(true);
  expect(await loadDeployKey()).toBeNull();
});

async function readRawDeployValue(): Promise<unknown> {
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const req = indexedDB.open('tunel', 1);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  const v = await new Promise<unknown>((resolve, reject) => {
    const r = db.transaction('keys', 'readonly').objectStore('keys').get('deploy');
    r.onsuccess = () => resolve(r.result); r.onerror = () => reject(r.error);
  });
  db.close();
  return v;
}
