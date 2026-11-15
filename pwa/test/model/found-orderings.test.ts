// Every ordering of a bounded set of found-conversation asks and outcomes,
// folded through `apply` from the found conversation `F` open with its tail
// asked under `t1`. The rule under test is the one the found screen depends
// on: only the ask out may settle, and only for its own conversation, so an
// answer to any other ask (another row's, one forgotten by a reset, one from
// an earlier open of the same row) changes nothing and reaches no screen.
//
// What is inspected: the state either side of each step and the effects the
// step returned. Effects are never executed and no event is supplied in
// answer to one.
import { test, expect } from 'vitest';
import { apply, initialState, type AppEvent } from '../../src/model/app-model.js';
import type { AppState, FoundTranscript } from '../../src/model/types.js';
import { foldChecked, orderings } from '../helpers/orderings.js';

const F = 'found/owner-1/4242-1';
const G = 'found/owner-1/4343-2';

const page = (foundId: string, from: number, end: number): FoundTranscript => ({
  model_id: foundId, records: [{ type: 'assistant' }], from, end, size: 900,
});

const START: AppState = foldChecked(initialState, [
  { kind: 'found-opened', foundId: F },
  { kind: 'found-asked', foundId: F, cursorKind: 'tail', nonce: 't1' },
], () => {});

type EventNo = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8;
const EVENTS: Record<EventNo, { label: string; event: AppEvent }> = {
  1: { label: '1 answer t1 for F', event: { kind: 'found-transcript', foundId: F, nonce: 't1', cursor: 'tail', page: page(F, 500, 900) } },
  2: { label: '2 answer t1 for G', event: { kind: 'found-transcript', foundId: G, nonce: 't1', cursor: 'tail', page: page(G, 500, 900) } },
  3: { label: '3 reader at the top', event: { kind: 'ui-found-earlier', foundId: F } },
  4: { label: '4 asked before h1', event: { kind: 'found-asked', foundId: F, cursorKind: 'before', nonce: 'h1' } },
  5: { label: '5 answer h1', event: { kind: 'found-transcript', foundId: F, nonce: 'h1', cursor: 'before', page: page(F, 100, 500) } },
  6: { label: '6 reader at the bottom', event: { kind: 'ui-found-latest', foundId: F } },
  7: { label: '7 unanswered t1', event: { kind: 'found-transcript-unanswered', foundId: F, nonce: 't1' } },
  8: { label: '8 unanswered h1', event: { kind: 'found-transcript-unanswered', foundId: F, nonce: 'h1' } },
};
const NUMBERS: readonly EventNo[] = [1, 2, 3, 4, 5, 6, 7, 8];
const OUTCOMES: readonly EventNo[] = [1, 2, 5, 7, 8];
const SEQUENCES = orderings(NUMBERS, 4);

type Outcome = Extract<AppEvent, { kind: 'found-transcript' | 'found-transcript-unanswered' }>;

/** Folds every sequence, calling `check` only across steps whose event is one
 *  of `across`. Returns how many steps it checked, so a test whose guard is
 *  never met cannot pass by checking nothing. */
function everyOrdering(
  across: readonly EventNo[],
  check: (before: AppState, after: AppState, effects: readonly unknown[], where: string, event: AppEvent) => void,
): number {
  let checked = 0;
  for (const sequence of SEQUENCES) {
    foldChecked(START, sequence.map((n) => EVENTS[n].event), (before, event, after, effects, step) => {
      if (!across.includes(sequence[step]!)) return;
      checked += 1;
      const where = `after [${sequence.slice(0, step + 1).map((n) => EVENTS[n].label).join(', ')}]`;
      check(before, after, effects, where, event);
    });
  }
  return checked;
}

test('the sequences are every ordering of four distinct events', () => {
  expect(SEQUENCES).toHaveLength(8 * 7 * 6 * 5);
  expect(new Set(SEQUENCES.map((s) => s.join(','))).size).toBe(8 * 7 * 6 * 5);
});

test('F1: an answer for another found conversation changes nothing and emits nothing', () => {
  let guarded = 0;
  everyOrdering(OUTCOMES, (before, after, effects, where, event) => {
    if ((event as Outcome).foundId === F) return;
    guarded += 1;
    expect(after, where).toBe(before);
    expect(effects, where).toEqual([]);
  });
  expect(guarded).toBeGreaterThan(0);
});

test('F2: an answer or silence for any ask but the one out leaves the ask state alone and emits nothing', () => {
  let guarded = 0;
  let nothingOut = 0;
  let superseded = 0;
  let accepted = 0;
  everyOrdering(OUTCOMES, (before, after, effects, where, event) => {
    const outcome = event as Outcome;
    if (outcome.foundId === F && outcome.nonce === before.foundAsk?.nonce) {
      // The ask out settles, and its outcome alone reaches the screen.
      accepted += 1;
      expect(after.foundAsk?.nonce, where).toBeNull();
      expect(effects[0], where).toMatchObject(outcome.kind === 'found-transcript'
        ? { kind: 'found-page', answer: { nonce: outcome.nonce } } : { kind: 'found-silence', foundId: F });
      return;
    }
    guarded += 1;
    // The cases the rule is for: an answer with nothing out (a reset forgot it,
    // or it already settled), and an ask replaced
    // by a newer ask, answering late.
    if (before.foundAsk?.nonce === null) nothingOut += 1;
    if (before.foundAsk?.nonce !== null) superseded += 1;
    expect(after.foundAsk, where).toEqual(before.foundAsk);
    expect(effects, where).toEqual([]);
  });
  expect(guarded).toBeGreaterThan(0);
  expect(nothingOut).toBeGreaterThan(0);
  expect(superseded).toBeGreaterThan(0);
  expect(accepted).toBeGreaterThan(0);
});

test('a reopened found conversation ignores the first open\'s answer', () => {
  const answerT1: AppEvent = { kind: 'found-transcript', foundId: F, nonce: 't1', cursor: 'tail', page: page(F, 500, 900) };
  const opened: AppEvent = { kind: 'found-opened', foundId: F };
  const closed: AppEvent = { kind: 'found-closed' };
  // Reopened, with the second open's own ask out.
  const reopened = foldChecked(START, [closed, opened,
    { kind: 'found-asked', foundId: F, cursorKind: 'tail', nonce: 't2' }], () => {});
  const late = apply(reopened, answerT1);
  expect(late.effects).toEqual([]);
  expect(late.state.foundAsk).toEqual(reopened.foundAsk);
  // Reopened with no link, so the second open has nothing out yet.
  const offline = foldChecked(START, [closed, opened,
    { kind: 'found-asked', foundId: F, cursorKind: 'tail', nonce: null }], () => {});
  const lateOffline = apply(offline, answerT1);
  expect(lateOffline.effects).toEqual([]);
  expect(lateOffline.state.foundAsk).toEqual(offline.foundAsk);
  // The second open's own answer still lands.
  const own = apply(reopened, { ...answerT1, nonce: 't2' } as AppEvent);
  expect(own.effects).toEqual([{ kind: 'found-page', answer: expect.objectContaining({ nonce: 't2' }) }]);
});
