// A fast stand-in for the vendored Argon2id, for test files whose subject is
// what happens around a deploy key (signing, refusing, sending) rather than
// the derivation itself. The real derivation is most of those files' CPU time.
//
// Use it at the top of a test file, with the same specifier the source imports
// so the alias resolves to the same module:
//
//   vi.mock('@vendor/@noble/hashes/argon2.js', async () =>
//     (await import('./helpers/fast-argon2.js')).fastArgon2Module());
//
// It keeps what those tests rely on: the output depends on the PIN and the
// salt, so a wrong PIN still fails the AEAD tag, and it has the requested
// length. It calls `onProgress` once, with 1, before resolving. The cost
// parameters are ignored, so production code still records
// DEPLOY_ARGON2_OPTS in the wrapped blob unchanged.
//
// `deploy-identity.test.ts` and `app-deploy-enroll.test.ts` test the
// derivation and its progress, and keep the real Argon2id.
import { sha256 } from '@vendor/@noble/hashes/sha2.js';
import type { argon2idAsync as RealArgon2idAsync } from '@vendor/@noble/hashes/argon2.js';

const textEnc = new TextEncoder();

function bytes(input: string | Uint8Array): Uint8Array {
  return typeof input === 'string' ? textEnc.encode(input) : input;
}

export function fastArgon2Module(): { argon2idAsync: typeof RealArgon2idAsync } {
  const argon2idAsync = (async (password, salt, opts) => {
    const pin = bytes(password as string | Uint8Array);
    const s = bytes(salt as string | Uint8Array);
    const input = new Uint8Array(pin.length + s.length);
    input.set(pin, 0);
    input.set(s, pin.length);
    const digest = sha256(input);
    const out = new Uint8Array(opts.dkLen ?? 32);
    out.set(digest.subarray(0, Math.min(out.length, digest.length)));
    opts.onProgress?.(1);
    return out;
  }) as typeof RealArgon2idAsync;
  return { argon2idAsync };
}
