// Deploy approval uses a keypair separate from the enrolment identity.
// Enrolment grants resident controls (chat, launch, stop, browse, approve),
// but installing software as root requires this additional key. This module
// must neither read nor write the enrolment key in IndexedDB or derive the
// deploy key from an unwrapped enrolment key.
//
// The private key is stored only as ciphertext under an operator PIN. The
// vendored pure-JS Argon2id derives the wrapping key because the served CSP
// excludes `wasm-unsafe-eval`. Encryption uses the chacha20poly1305 AEAD
// also used by `noise.ts`. Authentication failures, including a wrong PIN,
// must return `null` without throwing or returning unauthenticated key bytes.
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import { chacha20poly1305 } from '@vendor/@noble/ciphers/chacha.js';
import { sha256 } from '@vendor/@noble/hashes/sha2.js';
import { argon2idAsync, type ArgonOpts } from '@vendor/@noble/hashes/argon2.js';
import { hex, b64 } from './identity.js';

export interface DeployKeyPair {
  signPriv: Uint8Array;
  signPub: Uint8Array;
}

/** The PIN wrapping cost uses the OWASP memory-constrained Argon2id profile:
 * 19 MiB, two passes, one lane. A phone browser is memory-constrained and
 * the pure-JS hash allocates that memory in the browser, which is why this
 * profile was chosen over OWASP’s first choice. The vendored implementation
 * documents a 2–10x slowdown against native Argon2. Acceptable phone latency
 * has not been timed. With a short PIN, this derivation is the entire cost
 * of each offline guess against a stolen wrapped key. Reducing it weakens
 * that cost.
 *
 * Freeze this object and copy it at use sites so mutating a wrap cannot
 * change later wraps in the same session. Retuning affects new wraps only:
 * `wrapDeployKey` stores its parameters and `unwrapDeployKey` uses those.
 * The test in `deploy-identity.test.ts` unwraps a different stored profile.
 * Before derivation, `store.ts` bounds stored parameters in `readWrappedKey`:
 * `t` 1..=10, `m` 8192..=262144, `p` 1..=4, and `dkLen` exactly 32. Stored
 * blobs are untrusted before PIN validation. Unbounded costs could hang the
 * app or exhaust memory even with a wrong PIN. */
export const DEPLOY_ARGON2_OPTS: ArgonOpts = Object.freeze({ t: 2, m: 19456, p: 1, dkLen: 32 });

export interface WrappedKey {
  /** Hex-encoded Argon2 salt, fresh per wrap. Reuse would reveal when
   * two wraps use the same derived key (see `deploy-identity.test.ts`). */
  salt: string;
  /** Hex-encoded AEAD nonce, fresh per wrap and never reused under one key. */
  nonce: string;
  /** The sealed private key (ciphertext || AEAD tag), base64. */
  ciphertext: string;
  /** The parameters used for this wrap are stored so retuning
   * `DEPLOY_ARGON2_OPTS` does not prevent unwrapping existing keys. */
  argon2: ArgonOpts;
  /** The hex public key is stored beside the sealed private key so a reload can
   * resend `deploy_enroll` without a PIN. Older keys may omit it and are
   * loaded without migration. */
  public_hex?: string;
  /** Whether the server has echoed this key's fingerprint back. */
  sent?: boolean;
  /** Whether the operator has tapped Done after typing the fingerprint at
   *  the computer. */
  done?: boolean;
}

/** Decode hex before computing the fingerprint so differently cased
 * stored text hashes through the canonical `hex()` encoding. */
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

/** Persistence belongs to `saveDeployKey` in `store.ts`, which stores
 * only wrapped private keys. */
export function generateDeployKey(): DeployKeyPair {
  const signPriv = ed25519.utils.randomSecretKey();
  const signPub = ed25519.getPublicKey(signPriv);
  return { signPriv, signPub };
}

/** The UI enforces the digits-only PIN policy. This wrapping primitive
 * accepts any string.
 *
 * The optional `onProgress` reports an Argon2id completion fraction in
 * `0..1` during enrolment, which starts on the operator’s first visible tap.
 * Pass the callback only to `argon2idAsync`, never in `WrappedKey.argon2`:
 * `saveDeployKey` uses IndexedDB structured cloning, which rejects functions. */
export async function wrapDeployKey(
  signPriv: Uint8Array, pin: string, onProgress?: (fraction: number) => void,
  cost: ArgonOpts = DEPLOY_ARGON2_OPTS,
): Promise<WrappedKey> {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const nonce = crypto.getRandomValues(new Uint8Array(12));
  const argon2 = { ...cost };
  const derived = await argon2idAsync(pin, salt, onProgress ? { ...argon2, onProgress } : argon2);
  const ciphertext = chacha20poly1305(derived, nonce).encrypt(signPriv);
  return { salt: hex(salt), nonce: hex(nonce), ciphertext: b64(ciphertext), argon2 };
}

/** Return `null` for a wrong PIN, damaged ciphertext, a truncated blob,
 * or invalid hex/base64. Only bytes authenticated by the AEAD tag may return.
 *
 * Derive from `wrapped.argon2` so retuning `DEPLOY_ARGON2_OPTS` does not
 * invalidate stored keys. Storage callers must use `readWrappedKey` in
 * `store.ts` to bound the cost parameters. This function does not recheck them. */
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

/** Sign UTF-8 text with the deploy key, separately from enrolment signing
 * in `identity.ts`. The caller builds the message. Use `deployInnerString`
 * for the four fields bound by `proto::update::deploy_inner_string` so both
 * sides sign the same JSON representation. */
export function deploySign(signPriv: Uint8Array, message: string): string {
  const sig = ed25519.sign(new TextEncoder().encode(message), signPriv);
  return b64(sig);
}

/** The function matches `proto::update::deploy_inner_string` byte for byte. Rust has no
 * `preserve_order` feature, so serde_json sorts the keys as `action`,
 * `bundle_sha256`, `request_id`, `serial`. An explicit template fixes that
 * order and the compact whitespace. A direct comparison against Rust output
 * verified the encoding. Server-minted hex request ids and bundle hashes
 * require no JSON escapes.
 *
 * JavaScript numbers cannot represent every wire `u64`. Above
 * `Number.MAX_SAFE_INTEGER` (2^53-1), Rust can print `18446744073709551615`
 * where JavaScript prints `18446744073709552000`, producing different signed
 * bytes. Reject unsafe or negative serials instead of signing those bytes. */
export function deployInnerString(requestId: string, bundleSha256: string, serial: number): string {
  if (!Number.isSafeInteger(serial) || serial < 0) {
    throw new RangeError('serial must be a non-negative safe integer to match the wire\'s u64');
  }
  return `{"action":"tunel.deploy.inner/1","bundle_sha256":${JSON.stringify(bundleSha256)},"request_id":${JSON.stringify(requestId)},"serial":${serial}}`;
}

/** The root signature action equals `proto::update::ROOT_INNER_ACTION`. */
export const ROOT_INNER_ACTION = 'tunel.root.inner/1';

/** The function matches `proto::update::root_inner_string`, as checked by the
 * `root_inner` conformance vectors. Object insertion order (`action`, `argv`, `cwd`,
 * `request_id`) matches serde_json’s alphabetical order.
 *
 * Resident-chosen text can contain quotes, backslashes, control characters,
 * bidi and zero-width characters, and empty elements. The vectors put each
 * character in every position and verify agreement with serde_json:
 * control escapes use lowercase hex in `\uXXXX`, other text is verbatim.
 * Pass the card’s original `argv` and `cwd`, never their escaped display text. */
export function rootInnerString(requestId: string, argv: string[], cwd: string): string {
  return JSON.stringify({ action: ROOT_INNER_ACTION, argv, cwd, request_id: requestId });
}

/** The desk fingerprint is the first four SHA-256 bytes of the public
 * key’s hex text, matching `fingerprint_of` in
 * `crates/tunel-updated/src/store.rs`. It hashes text, not decoded key bytes.
 *
 * The server’s `trust_candidate` trims submitted text but does not lowercase
 * it. Case changes alter the fingerprint. Taking bytes here ensures only the
 * canonical `hex(signPub)` encoding is hashed. The `deploy_enroll` payload
 * must submit that exact string too. This function cannot enforce the send. */
export function deployFingerprint(signPub: Uint8Array): string {
  const digest = sha256(new TextEncoder().encode(hex(signPub)));
  return hex(digest.slice(0, 4));
}
