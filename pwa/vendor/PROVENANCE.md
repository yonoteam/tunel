# Vendored crypto provenance (pwa)

The Noise client crypto in `pwa/src/` is built on these `@noble` primitives,
installed from the public npm registry into `pwa/node_modules/` by `npm install`
and then copied verbatim into this `vendor/` tree (see `pwa/package.json` Step 2
comment). This copy is what the shipped bundle imports — never `node_modules`.

| package | version | source | integrity (SHA-512, subresource) |
|---|---|---|---|
| `@noble/ciphers` | 2.2.0 | https://registry.npmjs.org/@noble/ciphers/-/ciphers-2.2.0.tgz | `sha512-Z6pjIZ/8IJcCGzb2S/0Px5J81yij85xASuk1teLNeg75bfT07MV3a/O2Mtn1I2se43k3lkVEcFaR10N4cgQcZA==` |
| `@noble/curves` | 2.2.0 | https://registry.npmjs.org/@noble/curves/-/curves-2.2.0.tgz | `sha512-T/BoHgFXirb0ENSPBquzX0rcjXeM6Lo892a2jlYJkqk83LqZx0l1Of7DzlKJ6jkpvMrkHSnAcgb5JegL8SeIkQ==` |
| `@noble/hashes` | 2.2.0 | https://registry.npmjs.org/@noble/hashes/-/hashes-2.2.0.tgz | `sha512-IYqDGiTXab6FniAgnSdZwgWbomxpy9FtYvLKs7wCUs2a8RkITG+DFGO1DM9cr+E3/RgADRpFjrKVaJ1z6sjtEg==` |

## Primitive -> Noise-suite mapping used

Suite: `Noise_XX_25519_ChaChaPoly_BLAKE2s` (pair) / `Noise_IK_25519_ChaChaPoly_BLAKE2s` (resume).

- DH  = X25519  -> `x25519` from `@noble/curves/ed25519.js` (`getPublicKey`, `getSharedSecret`, `utils.randomSecretKey`).
- AEAD = ChaCha20-Poly1305 (IETF, 96-bit nonce) -> `chacha20poly1305` from `@noble/ciphers/chacha.js`.
- Hash = BLAKE2s (32-byte digest) -> `blake2s` from `@noble/hashes/blake2.js`.
- HMAC = HMAC-BLAKE2s -> `hmac` from `@noble/hashes/hmac.js`; Noise HKDF (2/3-output) implemented by hand (no generic hkdf helper used).

Note: in `@noble/hashes` v2 the BLAKE2 primitives live in `blake2.js` (not `blake2s.js`),
and `@noble` v2 packages use an `exports` map so subpaths must include the `.js` suffix
(e.g. `@noble/ciphers/chacha.js`, `@noble/curves/ed25519.js`, `@noble/hashes/blake2.js`).

## Status

Frozen. Reviewed once. Never auto-update. Imported via `@vendor/@noble/...` — the
shipped bundle contains no external requests.
