import { test, expect } from 'vitest';
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { argon2idAsync } from '@vendor/@noble/hashes/argon2.js';
import {
  generateDeployKey, wrapDeployKey, unwrapDeployKey, deploySign, deployInnerString, rootInnerString,
  deployFingerprint, DEPLOY_ARGON2_OPTS, type WrappedKey,
} from '../src/deploy-identity.js';
import { hex, b64 } from '../src/identity.js';
import { readFileSync } from 'node:fs';
import path from 'node:path';

// Several tests derive Argon2id twice. The 20s bound allows those derivations
// to exceed Vitest’s 5s default while still bounding hangs.
const SLOW = 20_000;

/** AEAD authentication must reject a wrong PIN without throwing or returning
 * unauthenticated bytes. Replacing `chacha20poly1305` with an unauthenticated
 * stream cipher was shown to fail the wrong-PIN assertion: decryption returned
 * 32 invalid bytes instead of `null`. */
test('the right PIN recovers the key; the wrong PIN returns null, not garbage', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '1234');
  const right = await unwrapDeployKey(wrapped, '1234');
  expect(right).toEqual(signPriv);
  const wrong = await unwrapDeployKey(wrapped, '9999');
  expect(wrong).toBeNull();
}, SLOW);

/** A storage or transmission bit flip must invalidate the wrapped key even with
 * the correct PIN.
 * Mutation: drop the AEAD check. Run: flipping one ciphertext byte no longer
 * changed the outcome: decryption returned bytes either way, and this test's
 * `toBeNull()` failed. */
test('a corrupted wrapped blob does not unwrap, even with the right PIN', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '4242');
  const bytes = Uint8Array.from(atob(wrapped.ciphertext), (c) => c.charCodeAt(0));
  bytes[0] = (bytes[0]! ^ 0xff) & 0xff;
  const corrupted: WrappedKey = { ...wrapped, ciphertext: btoa(String.fromCharCode(...bytes)) };
  expect(await unwrapDeployKey(corrupted, '4242')).toBeNull();
}, SLOW);

/** Mutation: remove the `try`/`catch` around the AEAD decrypt in
 * `unwrapDeployKey`. Run: `chacha20poly1305(...).decrypt()` threw on a
 * ciphertext shorter than the tag length, and this test's `await` rejected
 * instead of resolving to `null`. The null assertion was never reached. */
test('a truncated wrapped blob returns null rather than throwing', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '0007');
  const bytes = Uint8Array.from(atob(wrapped.ciphertext), (c) => c.charCodeAt(0));
  const truncated: WrappedKey = { ...wrapped, ciphertext: btoa(String.fromCharCode(...bytes.slice(0, 8))) };
  await expect(unwrapDeployKey(truncated, '0007')).resolves.toBeNull();
}, SLOW);

/** Persistence belongs to `store.ts`. The serialized `WrappedKey` must contain
 * everything needed to unwrap after reload, with no reference to the wrapping
 * call. The JSON round trip creates a new object, so a `WeakMap` keyed by the
 * original result cannot supply the private key. A cache-only implementation
 * with invalid ciphertext would fail here. A cache with a correct AEAD
 * fallback would still pass.
 * Mutation: have `wrapDeployKey` store `signPriv` in a module-level
 * `WeakMap` keyed by the returned object, and have `unwrapDeployKey` read
 * from that map first, falling back to the real AEAD path only on a miss.
 * Run: the record reports that this test still passed. It also reports that
 * the JSON round trip created a fresh plain object, which missed the `WeakMap`
 * and fell through to a real AEAD decrypt of bytes the mutation had never
 * sealed correctly, and the recovered bytes stopped matching `signPriv`. */
test('a wrapped key handed across a JSON round trip (as a reload would produce) still unwraps', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '8675');
  const reloaded = JSON.parse(JSON.stringify(wrapped)) as WrappedKey;
  expect(await unwrapDeployKey(reloaded, '8675')).toEqual(signPriv);
}, SLOW);

/** Fresh salt and nonce prevent deterministic correlation between wraps of the
 * same key, including wraps under one PIN.
 * Mutation: hardcode the salt and nonce to a fixed value instead of drawing
 * them from `crypto.getRandomValues`. Run: the salt/nonce `.not.toBe`
 * assertions failed, since two wraps of the same key shared both. */
test('two different PINs (and two calls with the same PIN) produce different wrappings', async () => {
  const { signPriv } = generateDeployKey();
  const a = await wrapDeployKey(signPriv, '1111');
  const b = await wrapDeployKey(signPriv, '2222');
  const c = await wrapDeployKey(signPriv, '1111');
  expect(a.salt).not.toBe(b.salt);
  expect(a.nonce).not.toBe(b.nonce);
  expect(a.ciphertext).not.toBe(b.ciphertext);
  // Reusing a salt with the same PIN would repeat the derived key. Separate
  // wraps must still produce fresh salt and ciphertext.
  expect(a.salt).not.toBe(c.salt);
  expect(a.ciphertext).not.toBe(c.ciphertext);
  expect(await unwrapDeployKey(a, '1111')).toEqual(signPriv);
  expect(await unwrapDeployKey(b, '2222')).toEqual(signPriv);
}, SLOW * 3);

/** The server’s `fingerprint_of` in `crates/tunel-updated/src/store.rs` hashes
 * the public key’s 64-character lowercase hex text and takes the first 8 hex
 * characters of SHA-256. Python’s `hashlib.sha256` independently produced the
 * expected value for `deadbeef` repeated eight times, avoiding a shared
 * implementation error.
 * Mutation: hash the decoded 32 raw bytes instead of the hex text's UTF-8
 * bytes (`sha256(signPub)` instead of
 * `sha256(new TextEncoder().encode(hex(signPub)))`). Run: the fingerprint
 * changed, and the hardcoded expectation failed. */
test('deployFingerprint matches a known-good value the server would produce', () => {
  const bytes = new Uint8Array(32);
  for (let i = 0; i < 8; i++) bytes.set([0xde, 0xad, 0xbe, 0xef], i * 4);
  expect(hex(bytes)).toBe('deadbeef'.repeat(8));
  // Reproduce the independent value with Python:
  // `hashlib.sha256(('deadbeef' * 8).encode()).hexdigest()[:8]`.
  expect(deployFingerprint(bytes)).toBe('247d08f3');
});

/** Taking raw key bytes makes `hex()` the canonical encoding before hashing.
 * Callers cannot supply differently cased or padded hex text for the same key.
 * The runtime assertions check stability and distinct keys.
 * Mutation: change the parameter type back to `deployPubHex: string` and
 * hash it directly (no internal `hex()` call). Run: this test still
 * compiles and passes as written.
 * Changing the parameter to a hex string must fail TypeScript checking at these
 * byte-array call sites. The assertions alone cannot enforce the parameter type. */
test('deployFingerprint is a stable function of the key bytes alone', () => {
  const { signPub } = generateDeployKey();
  expect(deployFingerprint(signPub)).toBe(deployFingerprint(signPub));
  const { signPub: otherPub } = generateDeployKey();
  expect(deployFingerprint(signPub)).not.toBe(deployFingerprint(otherPub));
});

/** Verification uses plain Ed25519 over UTF-8 message bytes, matching
 * `identity.ts` signing and Rust’s `verify::verify_deploy`.
 * Mutation: sign `message.length` or some transformed form of the message
 * instead of its raw UTF-8 bytes. Run: `ed25519.verify` failed, because it
 * verified against the untransformed bytes. */
test('deploySign produces a signature ed25519 verifies over the raw message bytes', () => {
  const { signPriv, signPub } = generateDeployKey();
  const message = deployInnerString('req-abc123', 'ab'.repeat(32), 7);
  const sigB64 = deploySign(signPriv, message);
  const sig = Uint8Array.from(atob(sigB64), (c) => c.charCodeAt(0));
  expect(ed25519.verify(sig, new TextEncoder().encode(message), signPub)).toBe(true);
});

/** Rust’s `proto::update::deploy_inner_string` produced this exact string for
 * `("req1", "abc123", 5)`. The workspace does not enable serde_json’s
 * `preserve_order`, so keys serialize alphabetically.
 * Mutation: swap the field order to match the order the Rust source code
 * types them in some other module, or add whitespace after the colons.
 * Run: the assertion failed against the value actually observed from
 * `deploy_inner_string`, which the Rust verifier reconstructs the same way. */
test('deployInnerString matches proto::update::deploy_inner_string byte for byte', () => {
  expect(deployInnerString('req1', 'abc123', 5))
    .toBe('{"action":"tunel.deploy.inner/1","bundle_sha256":"abc123","request_id":"req1","serial":5}');
});

/** The phone side of the shared fixture the real updater verifies in
 * `crates/tunel-updated/tests/verify.rs`. The fixture was produced once with
 * this production code from a fixed test seed. Ed25519 is deterministic, so
 * the code must still reproduce the recorded message, signature and
 * fingerprint exactly; the Rust test verifies the same bytes through
 * `verify_deploy` with the recorded key pinned.
 * Mutations: `deploySign` signing `message + ' '`, and `deployInnerString`
 * writing `"serial": ` with a space. Run: each failed this test, the first at
 * the signature assertion and the second at the message assertion. Each also
 * failed the one existing test for the same function. */
test('deploySign reproduces the deploy signature the real updater verifies', () => {
  const fixturePath = path.resolve(__dirname, '../../crates/tunel-updated/tests/fixtures/phone-deploy-signature.json');
  const fixture = JSON.parse(readFileSync(fixturePath, 'utf8'));
  const seed = Uint8Array.from(Buffer.from(fixture.seed_hex, 'hex'));
  const signPub = ed25519.getPublicKey(seed);
  expect(hex(signPub)).toBe(fixture.public_hex);
  const inner = deployInnerString(fixture.request_id, fixture.bundle_sha256, fixture.serial);
  expect(inner).toBe(fixture.inner);
  expect(deploySign(seed, inner)).toBe(fixture.deploy_sig);
  expect(deployFingerprint(signPub)).toBe(fixture.fingerprint);
});

/** The signed JSON must match serde_json’s compact alphabetical key order and
 * keep argv as an array, including empty elements. The `root_inner` vectors in
 * `vectors.test.ts` cover escaping.
 * Mutation: put `request_id` first. Run: this assertion and every `root_inner`
 * vector failed. */
test('rootInnerString writes the signed four fields in serde_json order', () => {
  expect(rootInnerString('rr-1', ['apt-get', ''], '/x'))
    .toBe('{"action":"tunel.root.inner/1","argv":["apt-get",""],"cwd":"/x","request_id":"rr-1"}');
});

test('DEPLOY_ARGON2_OPTS is exported as a single constant, not inlined per call', () => {
  // Connection tests substitute a cheaper derivation. This assertion detects
  // changes to the production cost parameters.
  expect(DEPLOY_ARGON2_OPTS).toEqual({ t: 2, m: 19456, p: 1, dkLen: 32 });
});

test('DEPLOY_ARGON2_OPTS is frozen, so a caller cannot mutate the shared constant', () => {
  expect(Object.isFrozen(DEPLOY_ARGON2_OPTS)).toBe(true);
});

/** Each wrap must copy `DEPLOY_ARGON2_OPTS`: sharing a mutable `argon2` object
 * would let changes to one wrap alter other wraps’ reported parameters.
 * Mutation: change `wrapDeployKey`'s `const argon2 = { ...DEPLOY_ARGON2_OPTS };`
 * back to `const argon2 = DEPLOY_ARGON2_OPTS;`. Run: both `.not.toBe`
 * assertions failed, since `a.argon2`, `b.argon2` and `DEPLOY_ARGON2_OPTS`
 * were all the same object. */
test('each wrap gets its own argon2 object, not a shared reference to the constant', async () => {
  const { signPriv } = generateDeployKey();
  const a = await wrapDeployKey(signPriv, '1234');
  const b = await wrapDeployKey(signPriv, '1234');
  expect(a.argon2).not.toBe(b.argon2);
  expect(a.argon2).not.toBe(DEPLOY_ARGON2_OPTS);
  // Two full-cost wraps exceeded Vitest’s 5s default under load. Use this file’s
  // two-derivation bound.
}, SLOW);

/** Production wrapping intentionally offers no profile override. This helper
 * creates a blob under alternate stored parameters to test unwrapping keys
 * created before a cost change, without changing the frozen production
 * constant. */
async function wrapUnderProfile(signPriv: Uint8Array, pin: string, argon2: { t: number; m: number; p: number; dkLen: number }): Promise<WrappedKey> {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const derived = await argon2idAsync(pin, salt, argon2);
  const ciphertext = chacha20poly1305(derived, nonce).encrypt(signPriv);
  return { salt: hex(salt), nonce: hex(nonce), ciphertext: b64(ciphertext), argon2 };
}

/** Stored Argon2 parameters let existing keys unwrap after the default cost
 * changes. The alternate profile differs in `t`, `m` and `p`, so deriving with
 * `DEPLOY_ARGON2_OPTS` instead of `wrapped.argon2` produces the wrong key,
 * fails AEAD authentication and returns `null`. Tests that wrap and unwrap
 * with the default profile cannot detect that substitution: a recorded mutation
 * passed all 22 tests that preceded this alternate-profile test.
 * Against this test, the mutation derives with the default profile's `t`/`m`/`p`
 * while the blob was actually sealed under the alternate profile, decryption
 * fails, and `toEqual(signPriv)` fails against `null`. */
test('a blob wrapped under a different Argon2 profile than the current default still unwraps', async () => {
  const { signPriv } = generateDeployKey();
  expect({ t: 4, m: 9216, p: 2, dkLen: 32 }).not.toEqual(DEPLOY_ARGON2_OPTS);
  const wrapped = await wrapUnderProfile(signPriv, '5150', { t: 4, m: 9216, p: 2, dkLen: 32 });
  expect(await unwrapDeployKey(wrapped, '5150')).toEqual(signPriv);
}, SLOW);

/** An unsafe JavaScript number can serialize differently from the server’s
 * original `u64`, producing a signature over different bytes without
 * explaining the mismatch.
 * Mutation: remove the `Number.isSafeInteger`/negative check at the top of
 * `deployInnerString`. Run: both assertions below fail — the function
 * returns a string (using JavaScript's own, possibly-lossy formatting of
 * the number) instead of throwing. */
test('deployInnerString refuses an unsafe or negative serial rather than signing a lossy one', () => {
  expect(() => deployInnerString('req1', 'abc123', Number.MAX_SAFE_INTEGER + 1)).toThrow();
  expect(() => deployInnerString('req1', 'abc123', -1)).toThrow();
  expect(() => deployInnerString('req1', 'abc123', Number.MAX_SAFE_INTEGER)).not.toThrow();
});
