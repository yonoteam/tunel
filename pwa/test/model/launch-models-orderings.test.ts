// Every ordering of a bounded set of launch-model asks and outcomes, folded
// through `apply` from the launch browser open with nothing asked yet. The
// rule under test is the one the wheel depends on: only the newest ask's
// answer, silence or refusal is the list on screen, so an outcome for an
// older ask never overwrites a newer one.
//
// What is inspected: the state either side of each step. Effects are never
// executed and no event is supplied in answer to one.
import { test, expect } from 'vitest';
import { initialState, type AppEvent } from '../../src/model/app-model.js';
import { openBrowser } from '../../src/model/navigation.js';
import type { AppState } from '../../src/model/types.js';
import { foldChecked, orderings } from '../helpers/orderings.js';

const START: AppState = { ...initialState, navigation: openBrowser(initialState.navigation).state };

const answer = (nonce: string): AppEvent => ({
  kind: 'launch-models', nonce,
  answer: { nonce, models: [{ id: `m-${nonce}`, label: `m-${nonce}` }], recent: [], unreachable: false },
});

type EventNo = 1 | 2 | 3 | 4 | 5 | 6 | 7;
const EVENTS: Record<EventNo, { label: string; event: AppEvent }> = {
  1: { label: '1 asked a', event: { kind: 'launch-models-asked', row: { harness: 'codex' }, nonce: 'a' } },
  2: { label: '2 asked b', event: { kind: 'launch-models-asked', row: { harness: 'claude-code' }, nonce: 'b' } },
  3: { label: '3 answer a', event: answer('a') },
  4: { label: '4 answer b', event: answer('b') },
  5: { label: '5 refused a', event: { kind: 'launch-models-refused', nonce: 'a', because: 'stale' } },
  6: { label: '6 unanswered a', event: { kind: 'launch-models-unanswered', nonce: 'a' } },
  7: { label: '7 unanswered b', event: { kind: 'launch-models-unanswered', nonce: 'b' } },
};
const NUMBERS: readonly EventNo[] = [1, 2, 3, 4, 5, 6, 7];
const OUTCOMES: readonly EventNo[] = [3, 4, 5, 6, 7];
const ASKS: readonly EventNo[] = [1, 2];
const SEQUENCES = orderings(NUMBERS, 4);

/** Folds every sequence, calling `check` only across steps whose event is one
 *  of `across`. Returns how many steps it checked, so a test whose guard is
 *  never met cannot pass by checking nothing. */
function everyOrdering(
  across: readonly EventNo[],
  check: (before: AppState, after: AppState, where: string, event: AppEvent) => void,
): number {
  let checked = 0;
  for (const sequence of SEQUENCES) {
    foldChecked(START, sequence.map((n) => EVENTS[n].event), (before, event, after, _effects, step) => {
      if (!across.includes(sequence[step]!)) return;
      checked += 1;
      const where = `after [${sequence.slice(0, step + 1).map((n) => EVENTS[n].label).join(', ')}]`;
      check(before, after, where, event);
    });
  }
  return checked;
}

test('the sequences are every ordering of four distinct events', () => {
  expect(SEQUENCES).toHaveLength(7 * 6 * 5 * 4);
  expect(new Set(SEQUENCES.map((s) => s.join(','))).size).toBe(7 * 6 * 5 * 4);
});

test('L1: an outcome for any ask but the newest leaves the list alone', () => {
  let guarded = 0;
  let superseded = 0;
  everyOrdering(OUTCOMES, (before, after, where, event) => {
    const nonce = (event as { nonce: string }).nonce;
    if (nonce === before.launchModels?.nonce) return;
    guarded += 1;
    // The case the rule is for: an older ask answering after a newer one.
    if (before.launchModels !== null && before.launchModels.nonce !== null) superseded += 1;
    expect(after.launchModels, where).toEqual(before.launchModels);
  });
  expect(guarded).toBeGreaterThan(0);
  expect(superseded).toBeGreaterThan(0);
});

test('L2: an ask always replaces the one before it', () => {
  let replaced = 0;
  const checked = everyOrdering(ASKS, (before, after, where, event) => {
    const asked = event as Extract<AppEvent, { kind: 'launch-models-asked' }>;
    if (before.launchModels !== null) replaced += 1;
    expect(after.launchModels?.nonce, where).toBe(asked.nonce);
    expect(after.launchModels?.view, where).toEqual({ row: asked.row, state: 'asking' });
  });
  expect(checked).toBeGreaterThan(0);
  expect(replaced).toBeGreaterThan(0);
});

test('L2: an ask made with no link reads as a silence at once', () => {
  let replaced = 0;
  const offline: AppEvent = { kind: 'launch-models-asked', row: { harness: 'codex' }, nonce: null };
  const checked = everyOrdering(NUMBERS, (_before, after, where) => {
    // From every state the fold reaches, an offline ask replaces what is there.
    const next = foldChecked(after, [offline], () => {});
    if (after.launchModels !== null) replaced += 1;
    expect(next.launchModels, where).toEqual({ nonce: null, view: { row: { harness: 'codex' }, state: 'unreachable' } });
  });
  expect(checked).toBeGreaterThan(0);
  expect(replaced).toBeGreaterThan(0);
});
