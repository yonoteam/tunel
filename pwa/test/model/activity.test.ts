import { test, expect } from 'vitest';
import { initialActivity, applySnapshot } from '../../src/model/activity.js';

const good = { models: [{ id: 'm1', state: 'running', last_activity: 5 }] };

test('a valid snapshot replaces the rows and reports ok', () => {
  const r = applySnapshot(initialActivity, good);
  expect(r.ok).toBe(true);
  expect(r.state.models.map((m) => m.id)).toEqual(['m1']);
});

test('an invalid snapshot preserves the previous rows by reference', () => {
  const seeded = applySnapshot(initialActivity, good).state;
  const r = applySnapshot(seeded, { models: 'not a list' });
  expect(r.ok).toBe(false);
  // Deep equality would also accept a copy and miss loss of array identity.
  expect(r.state.models).toBe(seeded.models);
});

// Snapshot parsing must return the exact report-error message so composition
// need not parse again. Tests of `raise` passing through a supplied message
// cannot detect loss of the rejection reason in this path.
test('an invalid snapshot reports why it was rejected', () => {
  const r = applySnapshot(initialActivity, { models: 'not a list' });
  expect(r.effects).toEqual([
    { kind: 'report-error', message: 'the resident list could not be read: models must be an array' },
  ]);
});
