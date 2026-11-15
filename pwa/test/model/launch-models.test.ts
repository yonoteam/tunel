// The order of the launch wheel, and the row it opens on.
//
// The operator's words, verbatim:
//   "shouldn't it be a spinning wheel (like the one shown when choosing a
//    time in a phone)"
//   "let's simplify it to just the wheel without the alphabet on the right
//    but with the models most recently used at the top"
//   "“this computer” could be replaced with “local” for simplicity"
import { test, expect } from 'vitest';
import { orderWheel, openingId, launchModelsView, type WheelEntry } from '../../src/model/launch-models.js';
import { apply, initialState } from '../../src/model/app-model.js';

const m = (id: string, label = id, place?: 'local' | 'cloud'): WheelEntry =>
  place ? { id, label, place } : { id, label };

test('orderWheel puts the recent models first, newest first, and the rest alphabetically by label', () => {
  const models = [m('c', 'zeta'), m('a', 'beta'), m('b', 'alpha'), m('d', 'gamma'), m('e', 'alpha')];
  const { rows, recentCount } = orderWheel(models, ['d', 'a']);
  expect(rows.map((r) => r.id)).toEqual(['d', 'a', 'b', 'e', 'c']);
  expect(recentCount).toBe(2);
  // Plain `<`, not a locale compare: upper case sorts before lower case.
  expect(orderWheel([m('x', 'b'), m('y', 'B')], []).rows.map((r) => r.id)).toEqual(['y', 'x']);
});

test('orderWheel leaves out a recent id that is not offered', () => {
  const { rows, recentCount } = orderWheel([m('a'), m('b')], ['gone', 'b', 'b']);
  expect(rows.map((r) => r.id)).toEqual(['b', 'a']);
  expect(recentCount).toBe(1);
});

test('openingId prefers the newest recent, then the fallback, then the first row', () => {
  const rows = [m('a'), m('b'), m('c')];
  expect(openingId(rows, ['gone', 'c', 'b'], 'a')).toBe('c');
  expect(openingId(rows, ['gone'], 'b')).toBe('b');
  expect(openingId(rows, [], 'gone')).toBe('a');
  expect(openingId(rows, [])).toBe('a');
  expect(openingId([], ['a'], 'a')).toBeUndefined();
});

test('a settled ask becomes the view: an answer, a silence, or a refusal in the landing’s words', () => {
  const row = { harness: 'codex' } as const;
  const answer = { nonce: 'n', models: [{ id: 'a', label: 'a' }], recent: ['a'], default: 'a', unreachable: false };
  expect(launchModelsView(row, { kind: 'launch-models', answer }))
    .toEqual({ row, state: 'models', models: answer.models, recent: ['a'], default: 'a' });
  expect(launchModelsView(row, { kind: 'launch-models', answer: { ...answer, unreachable: true } }))
    .toEqual({ row, state: 'unreachable' });
  expect(launchModelsView(row, { kind: 'launch-models-unanswered' })).toEqual({ row, state: 'unreachable' });
  expect(launchModelsView(row, { kind: 'launch-models-refused', because: 'stale' }))
    .toEqual({ row, state: 'refused', sentence: 'it was signed too long ago — send it again' });
  // A word this app has no sentence for reads as the silence it would become.
  expect(launchModelsView(row, { kind: 'launch-models-refused', because: 'no_such_word' }))
    .toEqual({ row, state: 'unreachable' });
});

// The ask in flight and what was last heard for its row are model state: a
// newer ask always replaces an older one, and only the newest ask's answer,
// silence or refusal becomes the list on screen.
const codex = { harness: 'codex' } as const;
const claude = { harness: 'claude-code' } as const;
const answerFor = (nonce: string) => ({
  nonce, models: [{ id: 'a', label: 'a' }], recent: [], unreachable: false,
});

test('an ask is recorded with its nonce, and an ask with no link reads as a silence', () => {
  const asked = apply(initialState, { kind: 'launch-models-asked', row: codex, nonce: 'n1' });
  expect(asked.effects).toEqual([]);
  expect(asked.state.launchModels).toEqual({ nonce: 'n1', view: { row: codex, state: 'asking' } });
  const offline = apply(asked.state, { kind: 'launch-models-asked', row: claude, nonce: null });
  expect(offline.state.launchModels).toEqual({ nonce: null, view: { row: claude, state: 'unreachable' } });
});

test('only the newest ask settles the list, and settling retires its nonce', () => {
  let s = apply(initialState, { kind: 'launch-models-asked', row: codex, nonce: 'old' }).state;
  s = apply(s, { kind: 'launch-models-asked', row: claude, nonce: 'new' }).state;
  const stale = apply(s, { kind: 'launch-models', nonce: 'old', answer: answerFor('old') });
  expect(stale.state).toBe(s);
  const settled = apply(s, { kind: 'launch-models', nonce: 'new', answer: answerFor('new') }).state;
  expect(settled.launchModels).toEqual({
    nonce: null, view: { row: claude, state: 'models', models: answerFor('new').models, recent: [] },
  });
  // Once settled, a second outcome under the same nonce changes nothing.
  expect(apply(settled, { kind: 'launch-models-unanswered', nonce: 'new' }).state).toBe(settled);
  const silent = apply(s, { kind: 'launch-models-unanswered', nonce: 'new' }).state;
  expect(silent.launchModels).toEqual({ nonce: null, view: { row: claude, state: 'unreachable' } });
  const refused = apply(s, { kind: 'launch-models-refused', nonce: 'new', because: 'stale' }).state;
  expect(refused.launchModels).toEqual({
    nonce: null, view: { row: claude, state: 'refused', sentence: 'it was signed too long ago — send it again' },
  });
});

test('an outcome with no ask on record changes nothing', () => {
  expect(initialState.launchModels).toBeNull();
  expect(apply(initialState, { kind: 'launch-models', nonce: 'n', answer: answerFor('n') }).state)
    .toBe(initialState);
});
