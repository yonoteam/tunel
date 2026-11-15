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
  // Reference equality, not deep equality: a copy that happens to look the
  // same would pass a deep check while proving nothing about preservation.
  expect(r.state.models).toBe(seeded.models);
});

// `applySnapshot` is the one place that has already parsed the body and knows
// why it was rejected, so its failure carries the report-error message
// byte-identical to what the app used to print — the composition point must
// not have to re-parse to recover it. Pinned here because `errors.test.ts`
// only exercises `raise`'s own passthrough of a message it is handed, which
// cannot catch the snapshot path losing the reason on its way there.
test('an invalid snapshot reports why it was rejected', () => {
  const r = applySnapshot(initialActivity, { models: 'not a list' });
  expect(r.effects).toEqual([
    { kind: 'report-error', message: 'the session list could not be read: models must be an array' },
  ]);
});
