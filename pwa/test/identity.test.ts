import { test, expect } from 'vitest';
import 'fake-indexeddb/auto';
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import {
  generateDeviceKeys, signPop, signedBody, loadOrCreateDeviceKeys, hex,
} from '../src/identity.js';

test('device_id is the hex ed25519 public key and PoP verifies over the hash', () => {
  const keys = generateDeviceKeys();
  expect(keys.deviceId).toBe(hex(keys.signPub));
  const h = new Uint8Array(32).fill(7);
  const pop = signPop(keys, h);
  const sig = Uint8Array.from(atob(pop), (c) => c.charCodeAt(0));
  expect(ed25519.verify(sig, h, keys.signPub)).toBe(true);
});

test('signedBody signs the exact JSON string and re-verifies', () => {
  const keys = generateDeviceKeys();
  const body = signedBody(keys, { action: 'stop', model_id: 'm1', nonce: 'ab' });
  const sig = Uint8Array.from(atob(body.sig), (c) => c.charCodeAt(0));
  const msg = new TextEncoder().encode(body.payload);
  expect(ed25519.verify(sig, msg, keys.signPub)).toBe(true);
  expect(JSON.parse(body.payload)).toEqual({ action: 'stop', model_id: 'm1', nonce: 'ab' });
});

test('loadOrCreateDeviceKeys persists across calls', async () => {
  const a = await loadOrCreateDeviceKeys();
  const b = await loadOrCreateDeviceKeys();
  expect(b.deviceId).toBe(a.deviceId);
  expect(hex(b.signPriv)).toBe(hex(a.signPriv));
});
