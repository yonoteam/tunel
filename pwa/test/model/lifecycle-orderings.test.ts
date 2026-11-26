// Enumerate overlapping requests for stop, resume, compact and model switch.
// Each family stores one entry per model, so an older answer or timeout can
// arrive after a newer request from another tap or device. Inspect all four
// entries after each event using the family's own reducer.
import { test, expect } from 'vitest';
import {
  initialLifecycle, stopEvent, resumeEvent, compactEvent, harnessModelEvent,
} from '../../src/model/lifecycle.js';
import type { LifecycleState } from '../../src/model/types.js';
import { orderings } from '../helpers/orderings.js';

const M = 'm1';
type State = 'pending' | 'acknowledged' | 'unacknowledged';
type Ask = { nonce: string; state: State };

/** Each family converts these nonce/state pairs to its own events, adding
 *  a result for acknowledged outcomes. */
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
    // Use `resumed` because it also clears the stop entry, exposing stale
    // answers that incorrectly change another family's state.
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

/** Inspect all families to catch stop/resume clearing each other's entries. */
function entries(s: LifecycleState) {
  return {
    stop: s.stops.get(M),
    resume: s.resumes.get(M),
    compact: s.compacts.get(M),
    harnessModel: s.harnessModelSwitches.get(M),
  };
}

/** Seed unrelated settled entries so stop/resume clearing is observable.
 *  An empty start would leave nothing for those reducers to clear. */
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

// Reject an answer or timeout only when the family entry has a different
// nonce. Pending events replace the entry. Answers without an entry still
// apply because stop and resume clear each other's entries. Such an answer
// may be the most recent outcome for the model.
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
