// Every ordering of a small, explicit event set for one model, folded through
// each of the four lifecycle asks that keep one entry per model: stop, resume,
// compact and the harness-model switch. Two asks for one model can be out at
// once (a second tap, or a second device), so the earlier ask's answer or
// timeout can arrive after the newer ask was recorded, in any order.
//
// What is inspected: the four per-model entries either side of each step. The
// events are folded through the family's own event function, so a sequence is
// exactly the events listed in some order.
import { test, expect } from 'vitest';
import {
  initialLifecycle, stopEvent, resumeEvent, compactEvent, harnessModelEvent,
} from '../../src/model/lifecycle.js';
import type { LifecycleState } from '../../src/model/types.js';
import { orderings } from '../helpers/orderings.js';

const M = 'm1';
type State = 'pending' | 'acknowledged' | 'unacknowledged';
type Ask = { nonce: string; state: State };

/** The five events, as nonce and state. Each family turns them into its own
 *  event shape, with a result wherever the state is an answer. */
const ASKS: readonly Ask[] = [
  { nonce: 'a', state: 'pending' },
  { nonce: 'b', state: 'pending' },
  { nonce: 'a', state: 'acknowledged' },
  { nonce: 'b', state: 'acknowledged' },
  { nonce: 'a', state: 'unacknowledged' },
];
const label = (ask: Ask) => `${ask.state} ${ask.nonce}`;
const SEQUENCES = orderings(ASKS, 4);

type Family = {
  name: string;
  entry: (s: LifecycleState) => { nonce?: string } | undefined;
  apply: (s: LifecycleState, ask: Ask) => LifecycleState;
};

const FAMILIES: readonly Family[] = [
  {
    name: 'stop',
    entry: (s) => s.stops.get(M),
    apply: (s, { nonce, state }) => stopEvent(s, {
      kind: 'stop', modelId: M, nonce, mode: 'stop', state,
      ...(state === 'acknowledged' ? { result: 'stopped' } : {}),
    }),
  },
  {
    name: 'resume',
    entry: (s) => s.resumes.get(M),
    // `resumed`, the one answer that also clears the stop entry, so a stale
    // answer has the most it could wrongly change.
    apply: (s, { nonce, state }) => resumeEvent(s, {
      kind: 'resume', modelId: M, nonce, state,
      ...(state === 'acknowledged' ? { result: 'resumed' } : {}),
    }),
  },
  {
    name: 'compact',
    entry: (s) => s.compacts.get(M),
    apply: (s, { nonce, state }) => compactEvent(s, {
      kind: 'compact', modelId: M, nonce, state,
      ...(state === 'acknowledged' ? { result: 'compacted' } : {}),
    }),
  },
  {
    name: 'harness model',
    entry: (s) => s.harnessModelSwitches.get(M),
    apply: (s, { nonce, state }) => harnessModelEvent(s, {
      kind: 'harness-model', modelId: M, nonce, state,
      harnessModel: nonce === 'a' ? 'opus' : 'sonnet',
      ...(state === 'acknowledged' ? { result: 'switched' } : {}),
    }, 'haiku'),
  },
];

/** Every family's entry for the model: the asked family's own, and the ones a
 *  stop and a resume clear in each other. */
function entries(s: LifecycleState) {
  return {
    stop: s.stops.get(M),
    resume: s.resumes.get(M),
    compact: s.compacts.get(M),
    harnessModel: s.harnessModelSwitches.get(M),
  };
}

/** A start where every family holds a settled entry for the model under a
 *  nonce no event carries. With an empty start, a stop's clearing of the resume
 *  entry (and the reverse) would have nothing to clear. */
const SEEDED: LifecycleState = {
  ...initialLifecycle,
  stops: new Map([[M, { state: 'acknowledged', mode: 'stop', result: 'stopped', nonce: 'z' }]]),
  resumes: new Map([[M, { state: 'acknowledged', result: 'failed', nonce: 'z' }]]),
  compacts: new Map([[M, { state: 'acknowledged', result: 'compacted', nonce: 'z' }]]),
  harnessModelSwitches: new Map([[M, { state: 'acknowledged', nonce: 'z', asked: 'opus', result: 'switched' }]]),
};

const STARTS: readonly (readonly [string, LifecycleState])[] = [
  ['nothing recorded', initialLifecycle],
  ['every family settled under another nonce', SEEDED],
];

test('the event set gives 120 sequences of four', () => {
  expect(SEQUENCES).toHaveLength(120);
});

// I-own: an answer or a timeout whose nonce is not the one the family holds
// for the model belongs to an ask that entry no longer describes, so it
// changes nothing. A pending event is a new ask and always takes the entry,
// and an answer that finds no entry still applies: a stop and a resume clear
// each other's entries, so that answer can be the latest word on the model.
test.each(FAMILIES)('I-own: an answer changes only its own ask ($name)', ({ entry, apply }) => {
  let guarded = 0;
  for (const [name, start] of STARTS) {
    for (const sequence of SEQUENCES) {
      let s = start;
      sequence.forEach((ask, step) => {
        const before = s;
        s = apply(s, ask);
        const held = entry(before)?.nonce;
        if (ask.state === 'pending' || held === undefined || held === ask.nonce) return;
        guarded += 1;
        const where = `from "${name}" after [${sequence.slice(0, step + 1).map(label).join(', ')}]`;
        expect(entries(s), where).toEqual(entries(before));
      });
    }
  }
  expect(guarded).toBeGreaterThan(0);
});
