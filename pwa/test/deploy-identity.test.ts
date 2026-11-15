import { test, expect } from 'vitest';
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { argon2idAsync } from '@vendor/@noble/hashes/argon2.js';
import {
  generateDeployKey, wrapDeployKey, unwrapDeployKey, deploySign, deployInnerString, rootInnerString,
  deployFingerprint, DEPLOY_ARGON2_OPTS, type WrappedKey,
} from '../src/deploy-identity.js';
import { hex, b64 } from '../src/identity.js';

// Argon2id, even at this round's conservative parameters, costs real
// wall-clock time per derivation — several of these tests derive twice.
// 20s keeps this file well clear of vitest's 5s default without hiding a
// hang.
const SLOW = 20_000;

/** Property: a key wrapped under one PIN unwraps to the exact original bytes
 *  under the same PIN, and returns `null` — never throws, never returns the
 *  wrong bytes — under a different PIN.
 *
 *  Mutation: make `unwrapDeployKey` ignore the AEAD tag, i.e. decrypt with
 *  a stream cipher that has no authentication step at all instead of
 *  `chacha20poly1305`. Run: the wrong-PIN assertion below fails, because
 *  decrypting nonsense-keyed ciphertext with an unauthenticated cipher still
 *  produces 32 bytes — garbage, but not `null`. Reverted after confirming
 *  the failure. */
test('the right PIN recovers the key; the wrong PIN returns null, not garbage', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '1234');
  const right = await unwrapDeployKey(wrapped, '1234');
  expect(right).toEqual(signPriv);
  const wrong = await unwrapDeployKey(wrapped, '9999');
  expect(wrong).toBeNull();
}, SLOW);

/** Property: a corrupted ciphertext byte breaks the AEAD tag and unwraps to
 *  `null`, under the *correct* PIN — a bit flip in transit or in storage
 *  must not be silently accepted as if it were the real key.
 *
 *  Mutation: same as above (drop the AEAD check). Run: flipping one
 *  ciphertext byte no longer changes the outcome — decryption "succeeds"
 *  either way — and this test's `toBeNull()` fails. */
test('a corrupted wrapped blob does not unwrap, even with the right PIN', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '4242');
  const bytes = Uint8Array.from(atob(wrapped.ciphertext), (c) => c.charCodeAt(0));
  bytes[0] = (bytes[0]! ^ 0xff) & 0xff;
  const corrupted: WrappedKey = { ...wrapped, ciphertext: btoa(String.fromCharCode(...bytes)) };
  expect(await unwrapDeployKey(corrupted, '4242')).toBeNull();
}, SLOW);

/** Property: a truncated blob (the tag or trailing ciphertext bytes cut off)
 *  fails closed the same way a corrupted one does, rather than throwing an
 *  uncaught exception past `unwrapDeployKey`'s boundary.
 *
 *  Mutation: remove the `try`/`catch` around the AEAD decrypt in
 *  `unwrapDeployKey`. Run: `chacha20poly1305(...).decrypt()` throws on a
 *  ciphertext shorter than the tag length, and this test's `await` rejects
 *  instead of resolving to `null` — `expect(...).toBeNull()` never runs. */
test('a truncated wrapped blob returns null rather than throwing', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '0007');
  const bytes = Uint8Array.from(atob(wrapped.ciphertext), (c) => c.charCodeAt(0));
  const truncated: WrappedKey = { ...wrapped, ciphertext: btoa(String.fromCharCode(...bytes.slice(0, 8))) };
  await expect(unwrapDeployKey(truncated, '0007')).resolves.toBeNull();
}, SLOW);

/** Property: the wrapped blob is what survives a reload — a module-level
 *  variable would not. This module never persists anything itself
 *  (persistence is store.ts's job), so this test pins the shape a caller
 *  must be able to round-trip through storage: a `WrappedKey` built from one
 *  `wrapDeployKey` call, handed to `unwrapDeployKey` as plain data with no
 *  reference back to the call that produced it, still recovers the key.
 *
 *  Mutation: have `wrapDeployKey` stash `signPriv` in a module-level
 *  `WeakMap` keyed by the returned object, and have `unwrapDeployKey` read
 *  from that map first, falling back to the real AEAD path only on a miss.
 *  Run: this test still passes (the object reference survives a
 *  `JSON.parse(JSON.stringify(...))` round trip in the same process only by
 *  accident of identity) — which is exactly why the assertion below rebuilds
 *  the wrapped key as a fresh plain object via a JSON round trip first,
 *  severing any reference the original return value carried. Against the
 *  mutation, that severed copy misses the `WeakMap` and falls through to a
 *  real AEAD decrypt of bytes the mutation never actually sealed correctly,
 *  and the recovered bytes stop matching `signPriv`. */
test('a wrapped key handed across a JSON round trip (as a reload would produce) still unwraps', async () => {
  const { signPriv } = generateDeployKey();
  const wrapped = await wrapDeployKey(signPriv, '8675');
  const reloaded = JSON.parse(JSON.stringify(wrapped)) as WrappedKey;
  expect(await unwrapDeployKey(reloaded, '8675')).toEqual(signPriv);
}, SLOW);

/** Property: two different PINs wrapping the *same* key produce different
 *  salt, different nonce, and different ciphertext — nothing here is
 *  deterministic in a way that would let two wraps be compared or correlated
 *  without knowing the PIN.
 *
 *  Mutation: hardcode the salt and nonce to a fixed value instead of drawing
 *  them from `crypto.getRandomValues`. Run: the salt/nonce equality
 *  assertions below (`.not.toBe`) fail, since two wraps of the same key
 *  would then share both. */
test('two different PINs (and two calls with the same PIN) produce different wrappings', async () => {
  const { signPriv } = generateDeployKey();
  const a = await wrapDeployKey(signPriv, '1111');
  const b = await wrapDeployKey(signPriv, '2222');
  const c = await wrapDeployKey(signPriv, '1111');
  expect(a.salt).not.toBe(b.salt);
  expect(a.nonce).not.toBe(b.nonce);
  expect(a.ciphertext).not.toBe(b.ciphertext);
  // Same PIN, called twice: still fresh salt/nonce per call, so the
  // ciphertext differs even though the derived key material would collide
  // if the salt did.
  expect(a.salt).not.toBe(c.salt);
  expect(a.ciphertext).not.toBe(c.ciphertext);
  // Both still unwrap correctly under their own PIN.
  expect(await unwrapDeployKey(a, '1111')).toEqual(signPriv);
  expect(await unwrapDeployKey(b, '2222')).toEqual(signPriv);
}, SLOW * 3);

/** Property: `deployFingerprint` matches what the server's `fingerprint_of`
 *  (`crates/tunel-updated/src/store.rs`) actually computes — the first 8 hex
 *  characters of SHA-256 over the key's *hex text*, not its decoded bytes.
 *  The expected value below was produced by `Sha256::digest(public_key.
 *  as_bytes())` where `public_key` is the 64-character lowercase hex string
 *  `"dead...beef"` (32 bytes of `0xde 0xad ... 0xbe 0xef` repeated), computed
 *  independently of this module (Python's `hashlib.sha256` over the same
 *  ASCII text) so this test cannot pass merely because both sides share a
 *  bug. The input here is the raw 32 key bytes, since `deployFingerprint`
 *  takes `Uint8Array` and encodes them itself — see the next test for why.
 *
 *  Mutation: hash the *decoded* 32 raw bytes instead of the hex text's UTF-8
 *  bytes (`sha256(signPub)` instead of
 *  `sha256(new TextEncoder().encode(hex(signPub)))`). Run: the fingerprint
 *  changes (hashing 32 bytes is a different SHA-256 input than hashing 64
 *  ASCII characters), and the hardcoded expectation below fails. */
test('deployFingerprint matches a known-good value the server would produce', () => {
  // The exact 32 bytes that hex-encode to 'deadbeef' repeated 8 times.
  const bytes = new Uint8Array(32);
  for (let i = 0; i < 8; i++) bytes.set([0xde, 0xad, 0xbe, 0xef], i * 4);
  expect(hex(bytes)).toBe('deadbeef'.repeat(8));
  // python3 -c "import hashlib; print(hashlib.sha256(('deadbeef'*8).encode()).hexdigest()[:8])"
  expect(deployFingerprint(bytes)).toBe('247d08f3');
});

/** Property: `deployFingerprint` takes the key's raw bytes, not a
 *  caller-supplied hex string, so its own encoding of them (this module's
 *  `hex()`) is the only text that can ever be hashed — a caller cannot pass
 *  an uppercase, whitespace-padded, or otherwise reformatted rendering of
 *  the same key and get a different fingerprint out, the way it could if
 *  this function accepted a string. Confirms that property directly:
 *  fingerprinting the same 32 bytes twice, and fingerprinting two different
 *  keys, behaves exactly as `deployFingerprint`'s own contract says.
 *
 *  Mutation: change the parameter type back to `deployPubHex: string` and
 *  hash it directly (no internal `hex()` call). Run: this test still
 *  compiles and passes as written, which is exactly the gap — the type-level
 *  guarantee is what closed the representation-sensitivity finding, and a
 *  test written against the narrower `Uint8Array` signature cannot exercise
 *  a caller passing a differently-cased string once that signature is
 *  reverted; the reversion has to be caught by `tsc`, not by this test, and
 *  the two together are what make it not silently recur. */
test('deployFingerprint is a stable function of the key bytes alone', () => {
  const { signPub } = generateDeployKey();
  expect(deployFingerprint(signPub)).toBe(deployFingerprint(signPub));
  const { signPub: otherPub } = generateDeployKey();
  expect(deployFingerprint(signPub)).not.toBe(deployFingerprint(otherPub));
});

/** Property: `deploySign` produces a signature that verifies with plain
 *  ed25519 over the exact UTF-8 bytes of the message, matching the way
 *  `identity.ts`'s `signedBody` signs — the format `verify::verify_deploy`
 *  (Rust) checks against.
 *
 *  Mutation: sign `message.length` or some transformed form of the message
 *  instead of its raw UTF-8 bytes. Run: `ed25519.verify` below fails,
 *  because it verifies against the untransformed bytes. */
test('deploySign produces a signature ed25519 verifies over the raw message bytes', () => {
  const { signPriv, signPub } = generateDeployKey();
  const message = deployInnerString('req-abc123', 'ab'.repeat(32), 7);
  const sigB64 = deploySign(signPriv, message);
  const sig = Uint8Array.from(atob(sigB64), (c) => c.charCodeAt(0));
  expect(ed25519.verify(sig, new TextEncoder().encode(message), signPub)).toBe(true);
});

/** Property: `deployInnerString` produces the exact bytes
 *  `proto::update::deploy_inner_string` produces — no preserve_order feature
 *  is enabled anywhere in this workspace's serde_json dependency, so the
 *  `serde_json::json!` object serializes its keys in sorted order, and a
 *  direct run of that function against `("req1", "abc123", 5)` printed
 *  exactly the string below.
 *
 *  Mutation: swap the field order to match the order the Rust source code
 *  types them in some other module, or add whitespace after the colons.
 *  Run: the assertion fails against the value actually observed from
 *  `deploy_inner_string`, which a verifier on the Rust side reconstructs
 *  the same way and would then sign/verify a different message than this
 *  string. */
test('deployInnerString matches proto::update::deploy_inner_string byte for byte', () => {
  expect(deployInnerString('req1', 'abc123', 5))
    .toBe('{"action":"tunel.deploy.inner/1","bundle_sha256":"abc123","request_id":"req1","serial":5}');
});

/** Property: `rootInnerString` writes the four keys in the alphabetical order
 *  `serde_json` emits, compactly, with argv kept a list and an empty element
 *  kept an element. The awkward-character bytes are held by the `root_inner`
 *  conformance vectors (`vectors.test.ts`). Mutation: putting `request_id`
 *  first fails this and every `root_inner` vector. */
test('rootInnerString writes the signed four fields in serde_json order', () => {
  expect(rootInnerString('rr-1', ['apt-get', ''], '/x'))
    .toBe('{"action":"tunel.root.inner/1","argv":["apt-get",""],"cwd":"/x","request_id":"rr-1"}');
});

test('DEPLOY_ARGON2_OPTS is exported as a single constant, not inlined per call', () => {
  // Pinned: the connection tests derive with a stand-in, so this is where a
  // change to the production cost parameters is seen.
  expect(DEPLOY_ARGON2_OPTS).toEqual({ t: 2, m: 19456, p: 1, dkLen: 32 });
});

test('DEPLOY_ARGON2_OPTS is frozen, so a caller cannot mutate the shared constant', () => {
  expect(Object.isFrozen(DEPLOY_ARGON2_OPTS)).toBe(true);
});

/** Property: two different wraps' `argon2` objects are distinct object
 *  identities, both distinct from `DEPLOY_ARGON2_OPTS` itself. Not about
 *  correctness of the values (`toEqual` on the earlier tests already covers
 *  that) — about aliasing: if `wrapDeployKey` stored `DEPLOY_ARGON2_OPTS`
 *  by reference instead of `{ ...DEPLOY_ARGON2_OPTS }`, every wrap taken in
 *  one session would carry a pointer to the exact same object, and a caller
 *  mutating one wrap's `argon2` field (say, before freezing was added) would
 *  reach back and change every other wrap's reported params too.
 *
 *  Mutation: change `wrapDeployKey`'s `const argon2 = { ...DEPLOY_ARGON2_OPTS
 *  };` back to `const argon2 = DEPLOY_ARGON2_OPTS;`. Run: both `.not.toBe`
 *  assertions below fail, since `a.argon2`, `b.argon2` and
 *  `DEPLOY_ARGON2_OPTS` would then all be the same object. */
test('each wrap gets its own argon2 object, not a shared reference to the constant', async () => {
  const { signPriv } = generateDeployKey();
  const a = await wrapDeployKey(signPriv, '1234');
  const b = await wrapDeployKey(signPriv, '1234');
  expect(a.argon2).not.toBe(b.argon2);
  expect(a.argon2).not.toBe(DEPLOY_ARGON2_OPTS);
  // Two full-cost wraps: under a loaded machine they outran vitest's 5 s
  // default once. `SLOW` is this file's bound for two derivations.
}, SLOW);

/** Builds a `WrappedKey` the way `wrapDeployKey` does, but under a
 *  caller-chosen Argon2 profile instead of `DEPLOY_ARGON2_OPTS` — duplicated
 *  here rather than calling `wrapDeployKey` because that function has no way
 *  to take an explicit profile, on purpose (only one constant is exported
 *  for production callers to use). Standing in for "a blob sealed under
 *  `DEPLOY_ARGON2_OPTS` as it existed on some earlier build," which the test
 *  below needs without being able to actually roll a frozen, module-scoped
 *  export back in time. */
async function wrapUnderProfile(signPriv: Uint8Array, pin: string, argon2: { t: number; m: number; p: number; dkLen: number }): Promise<WrappedKey> {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const derived = await argon2idAsync(pin, salt, argon2);
  const ciphertext = chacha20poly1305(derived, nonce).encrypt(signPriv);
  return { salt: hex(salt), nonce: hex(nonce), ciphertext: b64(ciphertext), argon2 };
}

/** Property: `unwrapDeployKey` derives against the Argon2 profile carried
 *  *inside* the wrapped blob, never against the current `DEPLOY_ARGON2_OPTS`
 *  — which is the whole point of storing the profile per blob rather than
 *  assuming it (see that constant's own doc comment). This is what makes
 *  retuning `DEPLOY_ARGON2_OPTS` on a later build safe for every key already
 *  wrapped under an older profile.
 *
 *  The profile used here (`t: 4, m: 9216, p: 2`) is deliberately different
 *  from `DEPLOY_ARGON2_OPTS` in every field, so deriving against the wrong
 *  one produces a different key and a failed AEAD tag rather than an
 *  accidental match.
 *
 *  Mutation: change `unwrapDeployKey` to derive against `DEPLOY_ARGON2_OPTS`
 *  instead of `wrapped.argon2`. Run: this is exactly the mutation the
 *  reviewer applied and reported passing all 22 tests that existed before
 *  this one — every prior test wraps and unwraps under the same (default)
 *  profile, so nothing could tell the two code paths apart. Against this
 *  test, the mutation derives with the default profile's `t`/`m`/`p` while
 *  the blob was actually sealed under the alternate profile, decryption
 *  fails, and `toEqual(signPriv)` fails against `null`. */
test('a blob wrapped under a different Argon2 profile than the current default still unwraps', async () => {
  const { signPriv } = generateDeployKey();
  expect({ t: 4, m: 9216, p: 2, dkLen: 32 }).not.toEqual(DEPLOY_ARGON2_OPTS);
  const wrapped = await wrapUnderProfile(signPriv, '5150', { t: 4, m: 9216, p: 2, dkLen: 32 });
  expect(await unwrapDeployKey(wrapped, '5150')).toEqual(signPriv);
}, SLOW);

/** Property: `deployInnerString` refuses a `serial` that cannot round-trip
 *  through JavaScript's `number` the way the wire's `u64` would through
 *  Rust's own formatting — signing a string built from a value that already
 *  lost precision would produce a signature the server's own reconstruction
 *  (built from the real `u64`) does not match, with nothing in the failure
 *  to say why.
 *
 *  Mutation: remove the `Number.isSafeInteger`/negative check at the top of
 *  `deployInnerString`. Run: both assertions below fail — the function
 *  returns a string (using JavaScript's own, possibly-lossy formatting of
 *  the number) instead of throwing. */
test('deployInnerString refuses an unsafe or negative serial rather than signing a lossy one', () => {
  expect(() => deployInnerString('req1', 'abc123', Number.MAX_SAFE_INTEGER + 1)).toThrow();
  expect(() => deployInnerString('req1', 'abc123', -1)).toThrow();
  // A safe, non-negative serial is unaffected.
  expect(() => deployInnerString('req1', 'abc123', Number.MAX_SAFE_INTEGER)).not.toThrow();
});
