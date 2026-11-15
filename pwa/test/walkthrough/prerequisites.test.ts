import { describe, expect, test } from 'vitest';
import { walkthroughCanRun } from './prerequisites.js';

describe('walkthrough prerequisites', () => {
  test('runs when the debug binaries are built', () => {
    expect(walkthroughCanRun(true, true)).toBe(true);
  });

  test('skips when the debug binaries are missing and the walkthrough is optional', () => {
    expect(walkthroughCanRun(false, false)).toBe(false);
  });

  test('fails when the debug binaries are missing and the walkthrough is required', () => {
    expect(() => walkthroughCanRun(false, true)).toThrow(/debug binaries.*required/i);
  });
});
