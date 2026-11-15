import { describe, expect, test } from 'vitest';
import { deviceCanRun } from './prerequisites.js';

describe('device story prerequisites', () => {
  test('runs when everything is present', () => {
    expect(deviceCanRun(true, true)).toBe(true);
  });

  test('skips when something is missing and the gate is optional', () => {
    expect(deviceCanRun(false, false)).toBe(false);
  });

  test('fails loudly when something is missing and the gate is required', () => {
    expect(() => deviceCanRun(false, true)).toThrow(/required but their prerequisites are missing/i);
  });
});
