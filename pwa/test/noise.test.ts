import { test, expect } from 'vitest';
import { XXInitiator } from '../src/noise.js';
import { x25519 } from '@vendor/@noble/curves/ed25519.js';

test('XX initiator emits msg1 = 32-byte ephemeral (+ empty payload) and exposes a 32-byte hash', () => {
  const priv = x25519.utils.randomSecretKey();
  const hs = new XXInitiator(priv);
  const m1 = hs.writeMsg1();
  expect(m1.length).toBe(32); // e.pub, empty (no-key) payload appends nothing
  expect(hs.handshakeHash().length).toBe(32);
});

test('two XX initializations of the same key start from the same prologue-mixed hash', () => {
  // Locks the MixHash(empty prologue) step: the hash after construction must
  // be deterministic for a fixed protocol name. A prologue that varied per
  // instance would still handshake against itself and fail against the daemon.
  const a = new XXInitiator(x25519.utils.randomSecretKey()).handshakeHash();
  const b = new XXInitiator(x25519.utils.randomSecretKey()).handshakeHash();
  expect(a).toEqual(b); // hash before any ephemeral is mixed depends only on name+prologue
});
