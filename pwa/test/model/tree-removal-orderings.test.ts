// Enumerate events from a pending signed header-tree removal. Check each
// invariant only on its relevant transition. Include navigation and link loss
// with their own cancellation rules so projections and outcomes can arrive
// before or after either. Inspect effects without executing them or adding
// response events. A repeated Remove tap and reopened sheet must reuse the
// pending request rather than sign another.
import { test, expect } from 'vitest';
import type { AppEvent } from '../../src/model/app-model.js';
import type { AppState } from '../../src/model/types.js';
import { everyOrdering, orderings } from '../helpers/orderings.js';
import { headerTreeRequest, headerTreeRequestWithOtherSheet } from '../helpers/tree-removal-state.js';

const TREE_IDS = ['root', 'child'];

/** The helper matches the walk's captured generation to the last published map generation
 *  so projection tests reach `generationStillValid`. */
function seeded(state: AppState): AppState {
  return { ...state, finished: { ...state.finished, generations: new Map([['root', 'g1']]) } };
}

const STARTS: readonly (readonly [string, AppState])[] = [
  ['header sheet open', seeded(headerTreeRequest('n1'))],
  ['other resident sheet open', seeded(headerTreeRequestWithOtherSheet('n1'))],
];

function rootFrame(generationFields: object): AppEvent {
  return { kind: 'frame', frame: {
    channel: 'control', type: 'models', seq: 2, body: { models: [{
      id: 'root', name: 'root', state: 'stopped', last_activity: 2,
      workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
      capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
      ...generationFields,
    }] },
  } } as never;
}

function answer(nonce: string, rootResult: string): AppEvent {
  return { kind: 'forget-many', nonce, state: 'acknowledged', modelIds: ['root', 'child'],
    results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: rootResult },
      { model_id: 'other', result: 'forgotten' },
    ] } as never;
}

type EventNo = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11;
const EVENTS: Record<EventNo, { label: string; event: AppEvent }> = {
  1: { label: '1 forget-many n1 root:forgotten', event: answer('n1', 'forgotten') },
  2: { label: '2 forget-many n1 root:running', event: answer('n1', 'running') },
  3: { label: '3 forget-many stale root:forgotten', event: answer('stale', 'forgotten') },
  4: { label: '4 frame root generation g2', event: rootFrame({ finished_children: 0, finished_generation: 'g2' }) },
  5: { label: '5 frame root generation absent', event: rootFrame({}) },
  6: { label: '6 status reconnecting', event: { kind: 'status', state: 'reconnecting' } },
  7: { label: '7 status live', event: { kind: 'status', state: 'live' } },
  8: { label: '8 ui-back', event: { kind: 'ui-back' } },
  9: { label: '9 ui-forget root (a second Remove tap)',
    event: { kind: 'ui-forget', modelId: 'root', forgetPending: false } },
  10: { label: '10 ui-confirm-forget root (the sheet reopened)',
    event: { kind: 'ui-confirm-forget', modelId: 'root' } },
  // After reconnecting, this can represent the pending request's deadline.
  11: { label: '11 forget-many n1 unacknowledged',
    event: { kind: 'forget-many', nonce: 'n1', state: 'unacknowledged', modelIds: ['root', 'child'] } },
};
const NUMBERS: readonly EventNo[] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const SEQUENCES = orderings(NUMBERS, 4);

const eventOf = (n: EventNo): AppEvent => EVENTS[n].event;
const labelOf = (n: EventNo): string => EVENTS[n].label;

test('orderings enumerates every sequence of distinct items, in every order', () => {
  const small = orderings([1, 2, 3], 2);
  expect(small).toHaveLength(6);
  expect(new Set(small.map((s) => s.join(','))).size).toBe(6);
  expect(SEQUENCES).toHaveLength(11 * 10 * 9 * 8);
  expect(new Set(SEQUENCES.map((s) => s.join(','))).size).toBe(11 * 10 * 9 * 8);
});

test('I1: an answer leaves another resident\'s sheet alone', () => {
  let guarded = 0;
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [1, 2, 3], (before, after, _effects, where) => {
    const sheet = before.removal.confirming;
    if (sheet === null || TREE_IDS.includes(sheet)) return;
    guarded += 1;
    expect(after.removal.confirming, where).toBe(sheet);
  });
  expect(guarded).toBeGreaterThan(0);
});

test('I2: a withdrawn tree closes only its own sheet', () => {
  let guarded = 0;
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [1, 2, 3, 4, 5], (before, after, _effects, where) => {
    const walk = before.removal.tree.tree;
    if (walk === undefined || after.removal.tree.tree !== undefined) return;
    const sheet = before.removal.confirming;
    // Only an open sheet outside the walk can expose incorrect closure.
    if (sheet === null || walk.roots.includes(sheet)) return;
    guarded += 1;
    expect(after.removal.confirming, where).toBe(sheet);
  });
  expect(guarded).toBeGreaterThan(0);
});

test('I3: a pending signed request keeps its correlation across a generation change', () => {
  let guarded = 0;
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [4, 5], (before, after, _effects, where) => {
    const request = before.removal.tree.request;
    if (request?.state !== 'pending') return;
    guarded += 1;
    expect(after.removal.tree.request?.nonce, where).toBe(request.nonce);
    expect(after.removal.tree.request?.modelIds, where).toEqual(request.modelIds);
    expect(after.removal.tree.tree?.generations, where).toEqual(before.removal.tree.tree?.generations);
    expect(after.pendingHeaderRemovalIds.get('n1'), where).toEqual(before.pendingHeaderRemovalIds.get('n1'));
  });
  expect(guarded).toBeGreaterThan(0);
});

test('I4: an answer under an unknown nonce changes nothing it could show', () => {
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [3], (before, after, effects, where) => {
    expect(effects, where).toEqual([]);
    expect(after.removal, where).toEqual(before.removal);
    expect(after.bulkRemoval, where).toEqual(before.bulkRemoval);
    expect(after.finished, where).toEqual(before.finished);
  });
});

// Activity-row preservation cannot be checked by this event set:
// `forget-many` does not update activity, so removing every result's finished
// row still passed that assertion. Checking that all effects name `root` or
// `child` detects the erroneous removal without a redundant `other` check.
test('I5: an answer\'s effects stay within its operation', () => {
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [1, 2], (_before, _after, effects, where) => {
    for (const effect of effects) {
      expect(effect.kind, where).toBe('forget-explorer-location');
      expect(TREE_IDS, where).toContain((effect as { modelId?: string }).modelId);
    }
  });
});

function namesRoot(ids: ReadonlyMap<string, readonly string[]>): boolean {
  return [...ids.values()].some((list) => list.includes('root'));
}

test('I6: no second signed removal leaves while one naming the root is out', () => {
  let guarded = 0;
  let tapAfterWalkGone = 0;
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, NUMBERS, (before, _after, effects, where, event) => {
    if (!namesRoot(before.pendingHeaderRemovalIds)) return;
    guarded += 1;
    if (event.kind === 'ui-forget' && before.removal.tree.tree === undefined) tapAfterWalkGone += 1;
    for (const effect of effects) {
      if (effect.kind === 'send-forget-many') expect(effect.modelIds, where).not.toContain('root');
      if (effect.kind === 'send-forget') expect(effect.modelId, where).not.toBe('root');
    }
  });
  expect(guarded).toBeGreaterThan(0);
  // Require a tap after the tree is cleared to exercise the model's pending
  // ids guard independently of the walk.
  expect(tapAfterWalkGone).toBeGreaterThan(0);
});

test('I7: the answer to a header removal reaches its sheet, whatever happened to the walk', () => {
  let guarded = 0;
  let walkGone = 0;
  everyOrdering(STARTS, SEQUENCES, eventOf, labelOf, [1, 2, 11], (before, after, _effects, where, event) => {
    if (!before.pendingHeaderRemovalIds.has('n1')) return;
    const sheet = before.removal.confirming;
    if (sheet !== null && sheet !== 'root') return;
    guarded += 1;
    if (before.removal.tree.tree === undefined) walkGone += 1;
    const state = (event as Extract<AppEvent, { kind: 'forget-many' }>).state;
    expect(after.removal.forget, where).toMatchObject({ modelId: 'root', state });
  });
  expect(guarded).toBeGreaterThan(0);
  // Require the link-loss case where the tree has already been cleared.
  expect(walkGone).toBeGreaterThan(0);
});
