import { test, expect } from 'vitest';
import { blake2s } from '@vendor/@noble/hashes/blake2.js';

test('vendored blake2s produces a 32-byte digest', () => {
  const d = blake2s(new Uint8Array([1, 2, 3]));
  expect(d.length).toBe(32);
});
