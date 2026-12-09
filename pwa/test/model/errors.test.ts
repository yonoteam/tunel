import { test, expect } from 'vitest';
import { initialErrors, raise, clear } from '../../src/model/errors.js';

test('raising sets the visible flag and reports the message once', () => {
  const r = raise(initialErrors, 'the resident list could not be read: bad shape');
  expect(r.state.frameError).toBe(true);
  expect(r.effects).toEqual([
    { kind: 'report-error', message: 'the resident list could not be read: bad shape' },
  ]);
});

test('clearing retires the flag and reports nothing', () => {
  const r = clear(raise(initialErrors, 'x').state);
  expect(r.state.frameError).toBe(false);
  expect(r.effects).toEqual([]);
});
