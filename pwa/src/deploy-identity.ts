// The deploy-approval keypair: a second identity, deliberately separate from
// the enrolment keypair in identity.ts. Enrolment already grants full
// authority over residents (chat, launch, stop, browse, approve); this key
// exists so that installing software as root needs something more than that.
// Nothing in this module reads or writes identity.ts's IndexedDB key, and
// nothing here should ever be reachable from an unwrapped enrolment key.
//
// The private half never sits in IndexedDB in the clear. It is sealed with a
// key derived from an operator-chosen PIN via Argon2id (vendored, pure JS —
// see pwa/vendor/@noble/hashes/argon2.js; the served CSP has no
// 'wasm-unsafe-eval', so a wasm KDF was never an option) and a noble AEAD,
// the same chacha20poly1305 primitive noise.ts already uses. A wrong PIN must
// come back as `null`, never as a thrown exception and never as the wrong
// bytes silently accepted — the AEAD tag is what stands between a mistyped
// PIN and a caller mistaking someone else's garbage for a private key.
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { sha256 } from '@vendor/@noble/hashes/sha2.js';
import { argon2idAsync, type ArgonOpts } from '@vendor/@noble/hashes/argon2.js';
import { hex, b64 } from './identity.js';

export interface DeployKeyPair {
  signPriv: Uint8Array;
  signPub: Uint8Array;
}

/** Argon2id cost parameters for wrapping the deploy key under a PIN.
 *
 *  A conservative default, not a measured one: this pure-JS implementation
 *  runs 2-10x slower than native Argon2 (see argon2.js's own module comment),
 *  and how slow is tolerable on a real phone has not been measured against
 *  real hardware yet. `t: 2, m: 19456, p: 1` is OWASP's second-choice
 *  Argon2id profile for a memory-constrained caller (19 MiB, two passes, no
 *  parallelism) — chosen over the first-choice profile because a phone's
 *  browser tab is exactly the constrained case that profile is for, and
 *  because a pure-JS hash pays the memory cost in real allocated bytes, not
 *  silicon.
 *
 *  With a PIN this short, this constant is the *entire* margin against
 *  offline brute force of a stolen wrapped blob — there is no other cost
 *  standing between an attacker and a guess. Retuning it down for
 *  responsiveness spends that margin directly, not just user-perceived
 *  speed.
 *
 *  Frozen, and copied (`{ ...DEPLOY_ARGON2_OPTS }`) rather than referenced
 *  directly wherever it is used, so a caller that mutates a value it read
 *  from a wrap cannot reach back into this shared object and silently
 *  re-tune every later wrap in the same session.
 *
 *  Single exported constant so re-tuning after a real measurement is a
 *  one-line change. Changing it does **not** break unwrapping a key sealed
 *  under the old parameters: `wrapDeployKey` records the params it actually
 *  used inside the wrapped blob, and `unwrapDeployKey` derives against
 *  those, never against this constant — pinned by a test in
 *  deploy-identity.test.ts that wraps under a profile different from this
 *  constant and confirms it still unwraps. `store.ts`'s `readWrappedKey`
 *  bounds whatever profile a stored blob claims (`t` 1..=10, `m` 8192..=
 *  262144, `p` 1..=4, `dkLen` exactly 32) before it ever reaches
 *  `argon2idAsync` — a blob is untrusted, on-disk data read before any PIN
 *  is checked, and an unbounded cost parameter there is a hang or an OOM a
 *  wrong PIN should never be able to cause. */
export const DEPLOY_ARGON2_OPTS: ArgonOpts = Object.freeze({ t: 2, m: 19456, p: 1, dkLen: 32 });

export interface WrappedKey {
  /** Argon2 salt, hex. Fresh per wrap — see the salt/nonce test in
   *  deploy-identity.test.ts for why reusing one across two PINs would
   *  leak that two wraps share a derived key. */
  salt: string;
  /** AEAD nonce, hex. Fresh per wrap for the same reason as `salt`, and
   *  never reused for two different wraps under one key. */
  nonce: string;
  /** The sealed private key (ciphertext || AEAD tag), base64. */
  ciphertext: string;
  /** The exact Argon2id params used for this wrap, carried in the blob
   *  rather than assumed from DEPLOY_ARGON2_OPTS — see that constant's own
   *  doc comment. */
  argon2: ArgonOpts;
  /** The public key as the hex text sent in `deploy_enroll`, kept beside the
   *  sealed private half so a reload can send the same key again without the
   *  PIN. Absent on a key stored by an older build, which is loaded as it is
   *  and never migrated. */
  public_hex?: string;
  /** Whether the server has echoed this key's fingerprint back. */
  sent?: boolean;
  /** Whether the operator has tapped Done after typing the fingerprint at
   *  the computer. */
  done?: boolean;
}

/** The fingerprint of a public key held as hex text, as `deployFingerprint`
 *  computes it from the bytes. Decoded and re-encoded, so a stored text in
 *  another case still hashes as this module's own `hex()` would. */
export function deployFingerprintOfHex(publicHex: string): string {
  return deployFingerprint(fromHex(publicHex));
}

function fromHex(s: string): Uint8Array {
  if (s.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(s)) throw new Error('not hex');
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}
function fromB64(s: string): Uint8Array {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** A fresh ed25519 deploy-signing keypair, generated the same way
 *  identity.ts's enrolment key is (noble ed25519, `randomSecretKey`) but
 *  never persisted here — persistence is `saveDeployKey` in store.ts, and
 *  only ever in wrapped form. */
export function generateDeployKey(): DeployKeyPair {
  const signPriv = ed25519.utils.randomSecretKey();
  const signPub = ed25519.getPublicKey(signPriv);
  return { signPriv, signPub };
}

/** Seals `signPriv` under a key derived from `pin`. The PIN is digits-only by
 *  product decision (2026-08-20, operator's own call with the offline
 *  brute-force argument in front of them) but this function does not itself
 *  enforce that — it takes any string, and the digits-only rule belongs to
 *  whatever UI collects the PIN, not to the primitive that wraps it.
 *
 *  `onProgress`, when given, is called with a `0..1` completion fraction
 *  while the Argon2id derivation runs — the enrolment ceremony's own reason
 *  for wrapping a *fresh* key rather than unwrapping an existing one is that
 *  it happens on the operator's first visible tap, so it is the one wrap in
 *  this app worth reporting progress for; nothing here changes what gets
 *  stored. It is never part of the returned `WrappedKey.argon2` — that object
 *  is written to IndexedDB by `saveDeployKey` via the structured-clone
 *  algorithm, which throws on a function value, so `onProgress` is merged
 *  only into the object handed to `argon2idAsync` and never into the one
 *  returned. */
export async function wrapDeployKey(
  signPriv: Uint8Array, pin: string, onProgress?: (fraction: number) => void,
): Promise<WrappedKey> {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const argon2 = { ...DEPLOY_ARGON2_OPTS };
  const derived = await argon2idAsync(pin, salt, onProgress ? { ...argon2, onProgress } : argon2);
  const ciphertext = chacha20poly1305(derived, nonce).encrypt(signPriv);
  return { salt: hex(salt), nonce: hex(nonce), ciphertext: b64(ciphertext), argon2 };
}

/** Reverses `wrapDeployKey`. A wrong PIN, a corrupted ciphertext, or a
 *  truncated blob all come back as `null` — the AEAD tag check is what
 *  decides "wrong," and this function never returns bytes it has not
 *  verified. Malformed hex/base64 in the blob itself is treated the same
 *  way, since a caller handed a damaged `WrappedKey` cannot tell that apart
 *  from a wrong PIN either.
 *
 *  Derives against `wrapped.argon2`, always — never against
 *  `DEPLOY_ARGON2_OPTS`. That is what makes retuning the constant safe for
 *  every wrap already sitting in someone's IndexedDB; see the constant's own
 *  doc comment. This function does **not** itself bound `wrapped.argon2` —
 *  a value read from storage is bounded once, at the read boundary
 *  (`store.ts`'s `readWrappedKey`), not re-checked on every call that
 *  happens to receive one. */
export async function unwrapDeployKey(wrapped: WrappedKey, pin: string): Promise<Uint8Array | null> {
  try {
    const salt = fromHex(wrapped.salt);
    const nonce = fromHex(wrapped.nonce);
    const ciphertext = fromB64(wrapped.ciphertext);
    const derived = await argon2idAsync(pin, salt, wrapped.argon2);
    return chacha20poly1305(derived, nonce).decrypt(ciphertext);
  } catch {
    return null;
  }
}

/** The inner deploy signature over `message`, base64 — the same primitive
 *  `identity.ts`'s `signedBody` uses (raw ed25519 over the UTF-8 bytes of a
 *  string), kept separate here because it signs with the deploy key, never
 *  the enrolment key. `message` is the caller's job to build; for the four
 *  fields `proto::update::deploy_inner_string` actually binds a signature
 *  to, use `deployInnerString` below so the two sides can never drift into
 *  signing differently-shaped JSON. */
export function deploySign(signPriv: Uint8Array, message: string): string {
  const sig = ed25519.sign(new TextEncoder().encode(message), signPriv);
  return b64(sig);
}

/** The exact bytes `proto::update::deploy_inner_string` produces, matched
 *  field-for-field and byte-for-byte (no preserve_order feature is enabled
 *  on the Rust side, so serde_json::Value serializes its object keys in
 *  sorted order — "action" < "bundle_sha256" < "request_id" < "serial",
 *  which is also the field order the Rust source writes them in). Built by
 *  template rather than `JSON.stringify` on an object so the field order and
 *  the compact (no-whitespace) formatting can never drift from what the
 *  server reconstructs and verifies against — confirmed by running the Rust
 *  function directly and comparing its output byte for byte, not assumed
 *  from reading the macro. `request_id` and `bundle_sha256` are always
 *  server-minted hex, so `JSON.stringify` on them never needs to escape
 *  anything a hand-built version would have to match.
 *
 *  `serial` is the wire's `u64`, and JavaScript's `number` cannot represent
 *  every `u64` exactly: past `Number.MAX_SAFE_INTEGER` (2^53-1), Rust and
 *  JavaScript can print the same value two different ways (e.g.
 *  `18446744073709551615` vs. `18446744073709552000`), which would sign a
 *  string the server does not reconstruct — a mismatched signature with no
 *  visible cause. Refused rather than risking that: an unsafe or negative
 *  `serial` throws instead of producing a string nothing would verify. */
export function deployInnerString(requestId: string, bundleSha256: string, serial: number): string {
  if (!Number.isSafeInteger(serial) || serial < 0) {
    throw new RangeError('serial must be a non-negative safe integer to match the wire\'s u64');
  }
  return `{"action":"tunel.deploy.inner/1","bundle_sha256":${JSON.stringify(bundleSha256)},"request_id":${JSON.stringify(requestId)},"serial":${serial}}`;
}

/** `proto::update::ROOT_INNER_ACTION`. */
export const ROOT_INNER_ACTION = 'tunel.root.inner/1';

/** The canonical bytes an inner root-command signature covers:
 *  `proto::update::root_inner_string`, rebuilt here independently and held to
 *  the same bytes by the `root_inner` conformance vectors.
 *
 *  `JSON.stringify` on an object literal keeps insertion order for string
 *  keys, so the order written here (`action, argv, cwd, request_id`) is the
 *  alphabetical order `serde_json` emits on the Rust side. Unlike the deploy
 *  string, every value here is text a resident chose: quotes, backslashes,
 *  control characters, bidi and zero-width characters and empty elements all
 *  occur, and `JSON.stringify` and `serde_json` agree on every one of them
 *  (control characters as lowercase `\uXXXX`, everything else verbatim). The
 *  vectors carry each such character in every position, which is what makes
 *  that agreement a measurement rather than an assumption.
 *
 *  The caller passes the card's own `argv` and `cwd` exactly as they arrived,
 *  never the escaped text drawn on screen. */
export function rootInnerString(requestId: string, argv: string[], cwd: string): string {
  return JSON.stringify({ action: ROOT_INNER_ACTION, argv, cwd, request_id: requestId });
}

/** The eight-hex-character fingerprint an operator compares by eye at the
 *  desk: the first four bytes of SHA-256 over the key's hex text, matching
 *  `tunel-updated`'s `fingerprint_of` (`crates/tunel-updated/src/store.rs`,
 *  `Sha256::digest(public_key.as_bytes())` where `public_key: &str`).
 *
 *  **Hashes hex text, not decoded bytes, and takes the raw public key bytes
 *  rather than a caller-supplied hex string so that text is always this
 *  module's own `hex()` encoding.** The two hashing choices — text vs.
 *  bytes, and which text — are independent, and both have to match the
 *  server exactly or the desk's displayed fingerprint disagrees with the
 *  one `tunel-updated` computes over whatever gets submitted as
 *  `deploy_pub`. The server's `trust_candidate` trims the submitted text but
 *  does **not** lowercase it, so the fingerprint is representation-sensitive
 *  by construction (uppercase hex, or a stray trailing newline, hashes to a
 *  different value) — matching the server exactly required removing that
 *  degree of freedom on this side rather than guarding it with a runtime
 *  check: this function takes `Uint8Array`, not `string`, so it can only
 *  ever hash `hex(signPub)`, never some other caller's reformatting of the
 *  same key. Whatever later builds the `deploy_enroll` payload must submit
 *  that same `hex(signPub)` string, unmodified, for the two sides to keep
 *  agreeing — this function cannot enforce that half on its own, only its
 *  own half of the match. */
export function deployFingerprint(signPub: Uint8Array): string {
  const digest = sha256(new TextEncoder().encode(hex(signPub)));
  return hex(digest.slice(0, 4));
}
