// The composition point: one `apply` routes an event to its owner, and the
// cross-slice fan-outs — the rules that are nobody's single slice — live here
// and are asserted here. What a launch event *means* is a decision the
// `launch-outcome` owner makes and this one acts on; its own tests sit beside
// it.
import { test, expect } from 'vitest';
import { initialState, apply } from '../../src/model/app-model.js';
import type { AppState } from '../../src/model/types.js';
import { toggleEdit, confirm } from '../../src/model/removal.js';
import { openBrowser, openFiles, openPreview } from '../../src/model/navigation.js';
import { gapFor } from '../../src/model/trace.js';
import { launchRequested } from '../../src/model/lifecycle.js';
import {
  enterBulkSelection, toggleBulkSelection, confirmBulkSelection, beginBulkRequest,
} from '../../src/model/bulk-removal.js';
import { initialFinished, startWalk } from '../../src/model/finished.js';
import { bulkResident, headerTreeRequest } from '../helpers/tree-removal-state.js';

test('disk warnings survive ordinary activity refreshes, navigation and launch feedback until the map clears them', () => {
  const warnings = [{ kind: 'disk', path: '/work', available_bytes: 15 * 1024 ** 3, total_bytes: 100 * 1024 ** 3, level: 'warning' }];
  const frame = (body: unknown) => ({ kind: 'frame', frame: { channel: 'control', type: 'models', seq: 1, body } } as never);
  let s = apply(initialState, frame({ models: [], warnings })).state;
  s = apply(s, frame({ models: [{ id: 'cleanup', state: 'running', last_activity: 1 }], warnings })).state;
  s = apply(s, { kind: 'ui-launch', nonce: 'cleanup', name: 'cleanup' }).state;
  expect(s.activity.warnings).toEqual(warnings);
  s = apply(s, frame({ models: 'invalid' })).state;
  expect(s.activity.warnings).toEqual(warnings);
  s = apply(s, frame({ models: [] })).state;
  expect(s.activity.warnings).toEqual([]);
});

// --- the cross-slice fan-outs: the rules no single owner can hold. ---

test('a lost heartbeat disarms the removal mode, not only a dropped status', () => {
  let s = initialState;
  s = apply(s, { kind: 'status', state: 'live' }).state;
  s = { ...s, removal: confirm(toggleEdit(s.removal).state, 'm1').state };
  const r = apply(s, { kind: 'heartbeat-lost' });
  expect(r.state.removal.editing).toBe(false);
  expect(r.state.removal.confirming).toBeNull();
});

test('a launch that starts a resident navigates, clears the gap, and settles its nonce', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, navigation: openBrowser(s.navigation).state };
  s = { ...s, lifecycle: launchRequested(s.lifecycle, 'n1', 'reporter') };
  const r = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged',
    result: 'started', modelId: 'm9' });
  expect(r.state.navigation.openModel).toBe('m9');
  expect(r.state.navigation.browsing).toBeNull();
  expect(r.state.trace.gaps.size).toBe(0);
  expect(r.state.lifecycle.pendingLaunchNonce).toBeNull();
  expect(r.effects).toContainEqual({ kind: 'subscribe', channel: 'trace/m9', mode: 'from-zero' });
});

test('a started launch leaves no line behind on the list', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = apply(s, { kind: 'ui-launch', nonce: 'n1', name: 'reporter' }).state;
  expect(s.activity.notice).toBeUndefined();
  const r = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged', result: 'started', modelId: 'm9' });
  expect(r.state.activity.notice).toBeUndefined();
});

test('a refused launch names the resident it was asked for, keyed by its nonce', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, navigation: openBrowser(s.navigation).state };
  s = apply(s, { kind: 'ui-launch', nonce: 'n1', name: 'reporter' }).state;
  const r = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged', result: 'refused',
    reason: 'folder missing' });
  expect(r.state.activity.notice).toEqual({ text: 'reporter not started: folder missing', key: 'n1' });
  expect(r.state.navigation.browsing?.notice).toBe('reporter not started: folder missing');
  expect(r.state.lifecycle.pendingLaunchName).toBeNull();
});

test('an unanswered launch is reported once its deadline passes, keyed by its nonce', () => {
  let s = apply(initialState, { kind: 'ui-launch', nonce: 'n2', name: 'reporter' }).state;
  s = apply(s, { kind: 'launch', nonce: 'n2', state: 'unacknowledged' }).state;
  expect(s.activity.notice).toEqual({ text: 'No answer. Check the list before retrying.', key: 'n2' });
});

test('a new launch retires the last attempt\'s line on the list and over the browser', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, navigation: openBrowser(s.navigation).state };
  s = apply(s, { kind: 'ui-launch', nonce: 'n1', name: 'reporter' }).state;
  s = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged', result: 'refused',
    reason: 'name already in use' }).state;
  expect(s.activity.notice).toBeDefined();
  const r = apply(s, { kind: 'ui-launch', nonce: 'n2', name: 'reporter 2' });
  expect(r.state.activity.notice).toBeUndefined();
  // The browse screen trades the old refusal for the new attempt's progress.
  expect(r.state.navigation.browsing?.notice).toBe('starting…');
  expect(r.state.lifecycle.pendingLaunchName).toBe('reporter 2');
});

test('leaving a session clears the gap that belonged to its trace, not only the open model', () => {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  s = apply(s, { kind: 'gap', channel: 'trace/m1', from: 1, to: 9, count: 8 }).state;
  const r = apply(s, { kind: 'ui-back' });
  expect(r.state.navigation.openModel).toBeNull();
  // A marker left behind is offered over a trace it is no longer about.
  expect(r.state.trace.gaps.size).toBe(0);
});

test('a valid snapshot retires a removal outcome whose row is gone', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, removal: { ...s.removal, forget: { modelId: 'm1', state: 'acknowledged', result: 'forgotten' } } };
  const r = apply(s, { kind: 'frame', frame: { channel: 'control', type: 'models',
    seq: 1, body: { models: [] } } } as never);
  // The row is gone from the authoritative map, so the outcome describing its
  // removal has nothing left to say.
  expect(r.state.removal.forget).toBeUndefined();
});

type TreeSurface = 'header' | 'landing';
type TreePhase = 'walking' | 'confirmed';

function removalTreeState(surface: TreeSurface, phase: TreePhase, rootPresent = true): AppState {
  const root = bulkResident('root', { finished_children: 1, finishedGeneration: 'g1' });
  const tree = {
    roots: [root.id],
    pending: phase === 'walking' ? [{ parentId: root.id, topId: root.id }] : [],
    visited: new Set<string>(), discovered: new Set<string>(),
    generations: new Map([[root.id, 'g1']]), blocked: false,
  };
  const reducer = {
    ...initialState.bulkRemoval, active: true, scope: { kind: 'all' as const },
    selected: new Set([root.id]), confirming: phase === 'confirmed', tree,
    ...(phase === 'confirmed' ? { finishedCount: 1 } : {}),
  };
  return {
    ...initialState,
    activity: { ...initialState.activity, models: rootPresent ? [root] : [] },
    finished: phase === 'walking'
      ? startWalk(initialFinished, root.id, 'tree-walk', undefined, root.id)
      : initialFinished,
    ...(surface === 'header'
      ? { removal: { ...initialState.removal, editing: true,
          confirming: phase === 'confirmed' ? root.id : null, tree: reducer } }
      : { bulkRemoval: reducer }),
  };
}

function modelsTreeRefresh(change: 'running' | 'missing') {
  const models = change === 'missing' ? [] : [{
    id: 'root', name: 'root', state: 'running', last_activity: 2,
    workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
    finished_children: 1, finished_generation: 'g1',
  }];
  return { kind: 'frame', frame: { channel: 'control', type: 'models', seq: 2,
    body: { models } } } as never;
}

test.each([
  ['header', 'walking', 'running'], ['header', 'walking', 'missing'],
  ['header', 'confirmed', 'running'], ['header', 'confirmed', 'missing'],
  ['landing', 'walking', 'running'], ['landing', 'walking', 'missing'],
  ['landing', 'confirmed', 'running'], ['landing', 'confirmed', 'missing'],
] as const)('a same-generation refresh withdraws a %s tree %s when its root is %s',
  (surface, phase, change) => {
    const changed = apply(removalTreeState(surface, phase), modelsTreeRefresh(change));
    const reducer = surface === 'header' ? changed.state.removal.tree : changed.state.bulkRemoval;
    expect(reducer.tree).toBeUndefined();
    expect(reducer.confirming).toBe(false);
    if (surface === 'header') expect(changed.state.removal.confirming).toBeNull();
  });

test.each([
  ['header', 'running'], ['header', 'missing'],
  ['landing', 'running'], ['landing', 'missing'],
] as const)('a finished-list answer cannot confirm a %s tree whose root is %s',
  (surface, change) => {
    let state = removalTreeState(surface, 'walking', change !== 'missing');
    if (change === 'running') {
      state = { ...state, activity: { ...state.activity,
        models: [bulkResident('root', { state: 'running', finished_children: 1,
          finishedGeneration: 'g1' })] } };
    }
    const changed = apply(state, { kind: 'finished-children', answer: {
      nonce: 'tree-walk', finished_generation: 'g1', rows: [], total: 0,
    } } as never);
    const reducer = surface === 'header' ? changed.state.removal.tree : changed.state.bulkRemoval;
    expect(reducer.tree).toBeUndefined();
    expect(reducer.confirming).toBe(false);
    expect(changed.effects).not.toContainEqual(expect.objectContaining({ kind: 'send-forget-many' }));
    if (surface === 'header') expect(changed.state.removal.confirming).toBeNull();
  });

test('bulk acknowledgement is nonce-fenced and only forgets explorer state for requested successes', () => {
  let bulkRemoval = enterBulkSelection(initialState.bulkRemoval, { kind: 'all' });
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'one', [bulkResident('one')]);
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'two', [bulkResident('two')]);
  bulkRemoval = beginBulkRequest(confirmBulkSelection(bulkRemoval), 'nonce-1');
  const seeded = { ...initialState, bulkRemoval };

  const stale = apply(seeded, { kind: 'forget-many', nonce: 'nonce-old', state: 'acknowledged',
    modelIds: ['one', 'two'], results: [{ model_id: 'one', result: 'forgotten' }] } as never);
  expect(stale.state.bulkRemoval).toBe(bulkRemoval);
  expect(stale.effects).toEqual([]);

  const settled = apply(seeded, { kind: 'forget-many', nonce: 'nonce-1', state: 'acknowledged',
    modelIds: ['one', 'two'], results: [
      { model_id: 'two', result: 'running' },
      { model_id: 'foreign', result: 'forgotten' },
      { model_id: 'two', result: 'forgotten' },
      { model_id: 'one', result: 'forgotten' },
    ] } as never);
  expect([...settled.state.bulkRemoval.outcomes]).toEqual([['two', 'running'], ['one', 'forgotten']]);
  expect(settled.state.bulkRemoval.selected).toEqual(new Set());
  expect(settled.effects).toEqual([{ kind: 'forget-explorer-location', modelId: 'one' }]);
});

test('a late bulk acknowledgement still clears explorer locations after leaving Edit', () => {
  let bulkRemoval = enterBulkSelection(initialState.bulkRemoval, { kind: 'all' });
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'one', [bulkResident('one')]);
  bulkRemoval = confirmBulkSelection(bulkRemoval);

  const pending = apply({ ...initialState, bulkRemoval }, {
    kind: 'forget-many', nonce: 'late-bulk', state: 'pending',
  } as never);
  const navigated = apply(pending.state, { kind: 'ui-open-session', modelId: 'one' });
  expect(navigated.state.bulkRemoval.active).toBe(false);

  const stale = apply(navigated.state, {
    kind: 'forget-many', nonce: 'foreign-bulk', state: 'acknowledged',
    modelIds: ['one'], results: [{ model_id: 'one', result: 'forgotten' }],
  } as never);
  expect(stale.effects).toEqual([]);

  const acknowledged = apply(stale.state, {
    kind: 'forget-many', nonce: 'late-bulk', state: 'acknowledged',
    modelIds: ['one'], results: [{ model_id: 'one', result: 'forgotten' }],
  } as never);
  expect(acknowledged.effects).toContainEqual({ kind: 'forget-explorer-location', modelId: 'one' });
});

test('the_header_hears_its_own_result_and_closes_on_success', () => {
  const state = headerTreeRequest();
  const changed = apply(state, { kind: 'forget-many', nonce: 'header-1', state: 'acknowledged',
    modelIds: ['root', 'child'], results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'forgotten' },
    ] } as never);
  expect(changed.state.removal.confirming).toBeNull();
  expect(changed.state.removal.editing).toBe(false);
  expect(changed.state.removal.forget?.result).toBe('forgotten');
  expect(changed.state.bulkRemoval).toBe(initialState.bulkRemoval);
});

test('a_root_refused_after_its_subagents_were_removed_shows_the_refusal_in_the_header', () => {
  const state = headerTreeRequest();
  const changed = apply(state, { kind: 'forget-many', nonce: 'header-1', state: 'acknowledged',
    modelIds: ['root', 'child'], results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'has-children' },
    ] } as never);
  expect(changed.state.removal.confirming).toBe('root');
  expect(changed.state.removal.tree.confirming).toBe(true);
  expect(changed.state.removal.forget?.result).toBe('has-children');
  expect(changed.state.finished.rows.has('child')).toBe(false);
});

test.each(['header', 'landing'] as const)(
  'a signed %s tree survives an intermediate map projection until its answer',
  (surface) => {
    const pending = headerTreeRequest('tree-1');
    const state: AppState = surface === 'header' ? pending : {
      ...initialState,
      activity: pending.activity,
      bulkRemoval: pending.removal.tree,
      pendingBulkRemovalIds: new Map([['tree-1', ['root', 'child']]]),
    };
    const rootOnly = surface === 'header' ? [{
      id: 'root', name: 'root', state: 'stopped', last_activity: 2,
      workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
      capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
    }] : [];
    const refreshed = apply(state, { kind: 'frame', frame: {
      channel: 'control', type: 'models', seq: 2, body: { models: rootOnly },
    } } as never);
    const reducer = surface === 'header' ? refreshed.state.removal.tree : refreshed.state.bulkRemoval;
    expect(reducer.tree?.roots).toEqual(['root']);
    expect(reducer.request).toEqual({ nonce: 'tree-1', modelIds: ['root', 'child'], state: 'pending',
      roots: ['root'] });

    const results = surface === 'header'
      ? [{ model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'in-use' }]
      : [{ model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'forgotten' }];
    const answered = apply(refreshed.state, { kind: 'forget-many', nonce: 'tree-1',
      state: 'acknowledged', modelIds: ['root', 'child'], results } as never);
    if (surface === 'header') {
      expect(answered.state.removal.forget?.result).toBe('in-use');
      expect(answered.state.removal.confirming).toBe('root');
    } else {
      expect(answered.state.bulkRemoval.request?.state).toBe('acknowledged');
      expect(answered.state.bulkRemoval.outcomes).toEqual(new Map([
        ['child', 'forgotten'], ['root', 'forgotten'],
      ]));
    }
  },
);

test.each([
  ['header', 'different'], ['header', 'absent'],
  ['landing', 'different'], ['landing', 'absent'],
] as const)(
  'a signed %s tree keeps its g1 correlation when the intermediate projection generation is %s',
  (surface, projectedGeneration) => {
    const pending = headerTreeRequest('generation-tree');
    const finished = { ...initialFinished, generations: new Map([['root', 'g1']]) };
    const state: AppState = surface === 'header' ? { ...pending, finished } : {
      ...initialState,
      activity: pending.activity,
      finished,
      bulkRemoval: pending.removal.tree,
      pendingBulkRemovalIds: new Map([['generation-tree', ['root', 'child']]]),
    };
    const generationFields = projectedGeneration === 'different'
      ? { finished_children: 0, finished_generation: 'g2' } : {};
    const refreshed = apply(state, { kind: 'frame', frame: {
      channel: 'control', type: 'models', seq: 2, body: { models: [{
        id: 'root', name: 'root', state: 'stopped', last_activity: 2,
        workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
        capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
        ...generationFields,
      }] },
    } } as never);
    const reducer = surface === 'header' ? refreshed.state.removal.tree : refreshed.state.bulkRemoval;
    expect(reducer.tree?.roots).toEqual(['root']);
    expect(reducer.request).toEqual({
      nonce: 'generation-tree', modelIds: ['root', 'child'], state: 'pending', roots: ['root'],
    });

    const results = [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'in-use' },
    ];
    const answered = apply(refreshed.state, { kind: 'forget-many', nonce: 'generation-tree',
      state: 'acknowledged', modelIds: ['root', 'child'], results } as never);
    if (surface === 'header') {
      expect(answered.state.removal.forget?.result).toBe('in-use');
      expect(answered.state.removal.confirming).toBe('root');
    } else {
      expect(answered.state.bulkRemoval.request?.state).toBe('acknowledged');
      expect(answered.state.bulkRemoval.outcomes).toEqual(new Map([
        ['child', 'forgotten'], ['root', 'in-use'],
      ]));
    }
  },
);

test('the_header_never_touches_the_bulk_request', () => {
  const header = headerTreeRequest();
  const landing = beginBulkRequest({ ...initialState.bulkRemoval, active: true,
    scope: { kind: 'all' }, selected: new Set(['landing']), confirming: true }, 'landing-1');
  const state = { ...header, bulkRemoval: landing };
  const changed = apply(state, { kind: 'forget-many', nonce: 'header-1', state: 'acknowledged',
    modelIds: ['root', 'child'], results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'forgotten' },
    ] } as never);
  expect(changed.state.bulkRemoval).toBe(landing);
  expect(changed.state.bulkRemoval.request?.nonce).toBe('landing-1');
  expect(changed.state.bulkRemoval.selected).toEqual(new Set(['landing']));
});

test('navigating away from bulk selection retires the mode without sending a request', () => {
  let bulkRemoval = enterBulkSelection(initialState.bulkRemoval, { kind: 'all' });
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'one', [bulkResident('one')]);
  const routed = apply({ ...initialState, bulkRemoval }, { kind: 'ui-open-session', modelId: 'one' });
  expect(routed.state.bulkRemoval.active).toBe(false);
  expect(routed.state.bulkRemoval.selected).toEqual(new Set());
  expect(routed.effects).toContainEqual({ kind: 'subscribe', channel: 'trace/one', mode: 'from-zero' });
  expect(routed.effects).not.toContainEqual(expect.objectContaining({ kind: 'send-forget' }));
});

test('every valid activity projection reconciles bulk selection against the same ids’ new state', () => {
  const one = bulkResident('one');
  const two = bulkResident('two');
  let bulkRemoval = enterBulkSelection(initialState.bulkRemoval, { kind: 'all' });
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'one', [one, two]);
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'two', [one, two]);
  const seeded: AppState = {
    ...initialState, activity: { ...initialState.activity, models: [one, two] }, bulkRemoval,
  };
  const refreshed = apply(seeded, {
    kind: 'frame', frame: { channel: 'control', type: 'models', seq: 1, body: { models: [
      { id: 'one', state: 'running', last_activity: 2, name: 'one', workspace_id: 'ws-a',
        workspace_label: 'repo', origin: 'operator', capabilities: { coordinator: false, can_spawn: false },
        execution_kind: 'independent' },
      { id: 'two', state: 'stopped', last_activity: 2, name: 'two', workspace_id: 'ws-a',
        workspace_label: 'repo', origin: 'operator', capabilities: { coordinator: false, can_spawn: false },
        execution_kind: 'independent' },
    ] } },
  } as never);
  expect(refreshed.state.bulkRemoval.selected).toEqual(new Set(['two']));
});

test('activity refresh keeps the open conversation while publishing its native projection', () => {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'owner-1' }).state;
  const openConversation = s.navigation;
  const r = apply(s, {
    kind: 'frame',
    frame: {
      channel: 'control', type: 'models', seq: 8, ts: 10,
      body: { models: [{
        id: 'child-1', state: 'running', last_activity: 10, name: 'Review',
        workspace_id: 'ws-a', workspace_label: 'repo', parent_id: 'owner-1', origin: 'native',
        capabilities: { coordinator: false, can_spawn: true }, execution_kind: 'native',
        execution_owner_id: 'owner-1', authority_owner_id: 'owner-1', execution_scope: 'owner-unit',
        native_state: 'running', native_generation: 2,
        native_capabilities: {
          direct_input: true, cooperative_cancel: true, context_usage: false,
          model_selection: false, compaction: false, file_root: false,
        },
      }] },
    },
  } as never);
  expect(r.state.navigation).toBe(openConversation);
  expect(r.state.navigation.openModel).toBe('owner-1');
  expect(r.state.activity.models[0]).toMatchObject({
    id: 'child-1', execution_kind: 'native', native_generation: 2,
  });
});

test('spawned navigation is routed through the app model and subscribes only to the selected resident channel', () => {
  const owner = {
    id: 'owner', name: 'Coordinator', state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  const child = { ...owner, id: 'child', name: 'Review', parent_id: 'owner', origin: 'tunel-spawned' };
  let state: AppState = { ...initialState, activity: { models: [owner, child] as never } };
  state = apply(state, { kind: 'ui-open-session', modelId: 'owner' }).state;
  const pane = apply(state, { kind: 'ui-open-spawned-pane', ownerId: 'owner' } as never);
  expect(pane.state.navigation.conversationPane).toBe('spawned');
  expect(pane.effects).toEqual([{
    kind: 'subscribe', channel: 'native-unattributed/owner', mode: 'from-zero',
  }]);

  const opened = apply(pane.state, {
    kind: 'ui-open-spawned-child', parentId: 'owner', childId: 'child',
  } as never);
  expect(opened.state.navigation.openModel).toBe('child');
  expect(opened.effects).toEqual([{ kind: 'subscribe', channel: 'trace/child', mode: 'from-zero' }]);
  const returned = apply(opened.state, { kind: 'ui-back' });
  expect(returned.state.navigation).toMatchObject({
    openModel: 'owner', conversationPane: 'spawned', spawnedStack: [],
  });
  expect(returned.effects).toEqual([{
    kind: 'subscribe', channel: 'native-unattributed/owner', mode: 'from-zero',
  }]);
});

test('a row whose only descendants are counted can open its Spawned pane', () => {
  const child = {
    id: 'finished-parent', name: 'Finished parent', state: 'stopped', last_activity: 1,
    harness: 'claude-code', workspace_id: 'ws', workspace_label: 'repo', origin: 'native',
    parent_id: 'owner', finished_children: 1, failed_finished_children: 0,
    execution_kind: 'native', execution_scope: 'owner-unit', execution_owner_id: 'owner',
    authority_owner_id: 'owner', native_state: 'completed',
    capabilities: { coordinator: false },
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  let state: AppState = { ...initialState, activity: { models: [child] as never } };
  state = apply(state, { kind: 'ui-open-session', modelId: child.id }).state;
  const opened = apply(state, { kind: 'ui-open-spawned-pane', ownerId: child.id });
  expect(opened.state.navigation.conversationPane).toBe('spawned');
});

// relayed from the operator: Petunio's conversation "shows only recent messages, and there is no 'Load 100 more' or 'Show N earlier' button."
// The quantity is the gap the model still tracks for the parent's channel
// after the route, which is what draws that button.
function spawnedPair(): AppState {
  const owner = {
    id: 'p', name: 'Coordinator', state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  const child = { ...owner, id: 'c', name: 'Review', parent_id: 'p', origin: 'tunel-spawned' };
  let state: AppState = { ...initialState, activity: { models: [owner, child] as never } };
  state = apply(state, { kind: 'ui-open-session', modelId: 'p' }).state;
  state = apply(state, { kind: 'gap', channel: 'trace/p', from: 1, to: 400, count: 400 }).state;
  return state;
}
const PARENT_GAP = { channel: 'trace/p', from: 1, to: 400, count: 400 };

test('a gap survives Conversation → Spawned → Conversation by the tab', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  expect(s.navigation.conversationPane).toBe('spawned');
  s = apply(s, { kind: 'ui-show-conversation-pane', ownerId: 'p' } as never).state;
  expect(s.navigation.conversationPane).toBe('conversation');
  expect(gapFor(s.trace, 'trace/p')).toEqual(PARENT_GAP);
});

test('a gap survives Conversation → Spawned → Conversation by Back', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'conversation' });
  expect(gapFor(s.trace, 'trace/p')).toEqual(PARENT_GAP);
});

test('a gap survives Conversation → Spawned → child → Back → Back, and the child never takes the parent\'s', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  s = apply(s, { kind: 'ui-open-spawned-child', parentId: 'p', childId: 'c' } as never).state;
  expect(s.navigation.openModel).toBe('c');
  s = apply(s, { kind: 'gap', channel: 'trace/c', from: 1, to: 50, count: 50 }).state;
  expect(gapFor(s.trace, 'trace/p')).toEqual(PARENT_GAP);
  expect(gapFor(s.trace, 'trace/c')).toEqual({ channel: 'trace/c', from: 1, to: 50, count: 50 });
  expect(gapFor(s.trace, 'trace/c')).not.toEqual(gapFor(s.trace, 'trace/p'));
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'spawned' });
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'conversation' });
  expect(gapFor(s.trace, 'trace/p')).toEqual(PARENT_GAP);
  expect(gapFor(s.trace, 'trace/c')).not.toEqual(gapFor(s.trace, 'trace/p'));
});

test('a gap-closed for one channel leaves the other channel\'s gap', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  s = apply(s, { kind: 'ui-open-spawned-child', parentId: 'p', childId: 'c' } as never).state;
  s = apply(s, { kind: 'gap', channel: 'trace/c', from: 1, to: 50, count: 50 }).state;
  s = apply(s, { kind: 'gap-closed', channel: 'trace/c' } as never).state;
  expect(gapFor(s.trace, 'trace/c')).toBeNull();
  expect(gapFor(s.trace, 'trace/p')).toEqual(PARENT_GAP);
});

test('Back to the session list still clears the gap', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation.openModel).toBeNull();
  expect(gapFor(s.trace, 'trace/p')).toBeNull();
});

test('valid activity refresh retains an empty Spawned pane for a corroborated independent owner', () => {
  const owner = {
    id: 'owner', name: 'Coordinator', state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_scope: 'owner-unit',
    execution_owner_id: 'owner', authority_owner_id: 'owner',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  let state: AppState = { ...initialState, activity: { models: [owner] as never } };
  state = apply(state, { kind: 'ui-open-session', modelId: 'owner' }).state;
  state = apply(state, { kind: 'ui-open-spawned-pane', ownerId: 'owner' } as never).state;
  expect(state.navigation.conversationPane).toBe('spawned');

  const snapshotOwner = {
    ...owner, state: 'stopped', capabilities: { coordinator: false, can_spawn: false },
  };
  const refreshed = apply(state, {
    kind: 'frame', frame: { channel: 'control', type: 'models', seq: 1, body: { models: [snapshotOwner] } },
  } as never);

  expect(refreshed.state.activity.models[0]?.state).toBe('stopped');
  expect(refreshed.state.navigation).toMatchObject({
    openModel: 'owner', conversationPane: 'spawned', spawnedStack: [],
  });
});

test('a frame on an owner\'s unidentified channel marks that owner, and an owner trace does not', () => {
  const frame = (channel: string) => ({
    kind: 'frame' as const,
    frame: { channel, type: 'trace', seq: 1, ts: 1, body: { type: 'assistant', text: 'x' } },
  } as never);
  let state = apply(initialState, frame('native-unattributed/owner-a')).state;
  state = apply(state, frame('trace/owner-x')).state;
  expect([...state.trace.unidentifiedOwners]).toEqual(['owner-a']);
});

test('native cancellation outcomes are activation-fenced by the current row generation', () => {
  const native = {
    id: 'native-1', name: 'Review', state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner', origin: 'native',
    capabilities: { coordinator: false }, execution_kind: 'native', execution_owner_id: 'owner',
    authority_owner_id: 'owner', execution_scope: 'owner-unit', native_state: 'running',
    native_generation: 4,
    native_capabilities: {
      direct_input: true, cooperative_cancel: true, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  let state: AppState = { ...initialState, activity: { models: [native] as never } };
  state = apply(state, {
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 4,
    nonce: 'n4', state: 'pending',
  } as never).state;
  expect((state.lifecycle as never as { nativeCancellations: Map<string, unknown> })
    .nativeCancellations.get('native-1')).toMatchObject({ state: 'pending', nativeGeneration: 4, nonce: 'n4' });

  const nextGeneration = { ...native, native_generation: 5 };
  state = { ...state, activity: { models: [nextGeneration] as never } };
  const stale = apply(state, {
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 4,
    nonce: 'n4', state: 'acknowledged', result: 'cancelled',
  } as never).state;
  expect((stale.lifecycle as never as { nativeCancellations: Map<string, unknown> })
    .nativeCancellations.get('native-1')).toMatchObject({ state: 'pending', nativeGeneration: 4, nonce: 'n4' });

  state = apply(stale, {
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 5,
    nonce: 'n5', state: 'pending',
  } as never).state;
  state = apply(state, {
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 4,
    nonce: 'n4', state: 'acknowledged', result: 'cancelled',
  } as never).state;
  expect((state.lifecycle as never as { nativeCancellations: Map<string, unknown> })
    .nativeCancellations.get('native-1')).toMatchObject({ state: 'pending', nativeGeneration: 5, nonce: 'n5' });
  state = apply(state, {
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 5,
    nonce: 'n5', state: 'acknowledged', result: 'cancelled',
  } as never).state;
  expect((state.lifecycle as never as { nativeCancellations: Map<string, unknown> })
    .nativeCancellations.get('native-1')).toMatchObject({ state: 'acknowledged', nativeGeneration: 5 });
});

// --- a refused command with no conversation to appear in. ---

const refusalFrame = (body: unknown, ts = 1_700_000_000_000) => ({
  kind: 'frame' as const,
  frame: { channel: 'control', type: 'refused', seq: 1, ts, body },
} as never);

test('a refusal on the control channel lands where the operator will see it', () => {
  const r = apply(initialState, refusalFrame({ command: 'launch', because: 'wrong_type' }));
  expect(r.state.refusals.refused).toEqual([
    { command: 'launch', because: 'wrong_type', at: 1_700_000_000_000 },
  ]);
});

test('a refusal that named a session is not collected here', () => {
  // It rides that session's trace and is drawn as a record there. Collecting
  // it on the list as well would show one refusal in two places.
  const r = apply(initialState, {
    kind: 'frame',
    frame: { channel: 'trace/m1', type: 'refused', seq: 1, ts: 1, body: { command: 'stop', because: 'malformed' } },
  } as never);
  expect(r.state.refusals.refused).toEqual([]);
});

test('an unreadable refusal raises the visible frame error rather than vanishing', () => {
  const r = apply(initialState, refusalFrame({ command: 'launch' }));
  expect(r.state.refusals.refused).toEqual([]);
  expect(r.state.errors.frameError).toBe(true);
  expect(r.effects.some((e) => e.kind === 'report-error')).toBe(true);
});

test('a readable refusal clears a frame error a previous one raised', () => {
  let s = apply(initialState, refusalFrame({ command: 'launch' })).state;
  expect(s.errors.frameError).toBe(true);
  s = apply(s, refusalFrame({ command: 'stop', because: 'missing_field' })).state;
  expect(s.errors.frameError).toBe(false);
  expect(s.refusals.refused.length).toBe(1);
});

test('a heartbeat is not a refusal and collects nothing', () => {
  // The list is rendered on every control frame that changes it, and a
  // heartbeat deliberately changes nothing — a slice that grew on one would
  // redraw the screen every few seconds.
  const r = apply(initialState, {
    kind: 'frame', frame: { channel: 'control', type: 'heartbeat', seq: 1, ts: 1, body: { t: 1 } },
  } as never);
  expect(r.state.refusals).toBe(initialState.refusals);
});

// --- the deploy overlay's own two published kinds. ---

const deployCardFrame = (requestId = 'req-1') => ({
  kind: 'frame' as const,
  frame: {
    channel: 'update', type: 'deploy_card', seq: 1, ts: 1,
    body: {
      request_id: requestId, bundle_sha256: 'a'.repeat(64), short_hash: 'a1b2c3d4', serial: 1,
      targets: [{ name: 'tunel-cp', bytes: 10 }], staged_at: 1, expires_at: 4_000_000_000_000, provenance: 'ci',
    },
  },
} as never);

// Property: a staged build is recorded in the model regardless of which
// screen `navigation` says is open — the overlay only ever *draws* over the
// session list, but the fact that a build is staged must survive the
// operator having a conversation open when it arrives, so it is there the
// next time the list is on screen. This is the adversarial "card arrives
// while the app is on another screen" case at the model layer: `apply` never
// consults `navigation` before writing `deploy`.
// Mutation: guard the two `f.channel === 'update'` arms in `apply`'s `frame`
// case on `!s.navigation.openModel` (or any other navigation read) — this
// test opens a session first and then fails, because the card would be
// silently dropped exactly when the from-bed scenario needs it kept.
test('a deploy_card updates the deploy slice while a different screen is open', () => {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  expect(s.navigation.openModel).toBe('m1');
  const r = apply(s, deployCardFrame());
  expect(r.state.deploy.card?.request_id).toBe('req-1');
  // The screen itself is untouched — this is not a navigation event.
  expect(r.state.navigation.openModel).toBe('m1');
});

test('a deploy_result on the update channel settles the deploy slice', () => {
  let s = apply(initialState, deployCardFrame()).state;
  const r = apply(s, {
    kind: 'frame',
    frame: { channel: 'update', type: 'deploy_result', seq: 2, ts: 2, body: { request_id: 'req-1', serial: 1, outcome: 'installed', message: 'ok' } },
  } as never);
  expect(r.state.deploy.result).toEqual({ request_id: 'req-1', serial: 1, outcome: 'installed', message: 'ok' });
});

// Property: `apply` threads a `deploy-fingerprint` event's own `nonce`
// through to `fingerprintReceived` (`model/deploy.ts`), which requires it
// to match the nonce the currently pending attempt sent — pinned directly
// at the reducer level in `test/model/deploy.test.ts`; this is the
// end-to-end wiring check that `app-model.ts`'s own case actually passes
// `e.nonce` through rather than, say, only `e.fingerprint`.
// Mutation: drop `e.nonce` from the `deploy-fingerprint` case in
// `app-model.ts` (passing only `e.fingerprint`, as it did before this
// fix) — `fingerprintReceived` then receives `undefined` where it expects
// a string, which can never equal the seeded `pendingNonce`, and the
// assertion below fails.
test('a deploy-fingerprint event records the fingerprint when it names the pending nonce', () => {
  const seeded = { ...initialState, deploy: { ...initialState.deploy, enrollBusy: true, pendingNonce: 'n1' } };
  const r = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: 'ab12cd34', nonce: 'n1' } as never);
  expect(r.state.deploy.fingerprint).toBe('ab12cd34');
});

// Property: the other half of the same wiring — a fingerprint naming a
// nonce that is *not* the one currently pending is ignored, end to end
// through `apply`, not merely at the reducer in isolation.
test('a deploy-fingerprint event naming a different nonce is ignored', () => {
  const seeded = { ...initialState, deploy: { ...initialState.deploy, enrollBusy: true, pendingNonce: 'n1' } };
  const r = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: 'ab12cd34', nonce: 'n2' } as never);
  expect(r.state.deploy.fingerprint).toBeNull();
  expect(r.state.deploy.enrollBusy).toBe(true);
});

// K6: an echo naming another key clears the stored key too, and only the key
// this device sent, so the session and the storage agree after a reload.
// Mutation: drop the `forget-deploy-key` branch in `app-model.ts`; the
// effect list is empty.
test('a deploy-fingerprint that differs from the own key forgets the stored key', () => {
  const pub = 'ab'.repeat(32);
  const seeded = {
    ...initialState,
    deploy: {
      ...initialState.deploy, enrollBusy: true, pendingNonce: 'n1', hasKey: true, keyStage: 'unsent' as const,
      keyPublicHex: pub, ownFingerprint: '0a1b2c3d',
    },
  };
  const r = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: 'feedf00d', nonce: 'n1' } as never);
  expect(r.effects).toEqual([{ kind: 'forget-deploy-key', publicHex: pub }]);
  expect(r.state.deploy.keyPublicHex).toBeNull();
  // A matching echo forgets nothing.
  const ok = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: '0a1b2c3d', nonce: 'n1' } as never);
  expect(ok.effects).toEqual([{ kind: 'mark-deploy-key-sent', publicHex: pub }]);
});

/* ---------------------------------------------------------------------------
 * The reader's own asks: another window of the file it is already holding.
 * ------------------------------------------------------------------------- */

/** A session open, its explorer open, and one window of a file on screen. */
function stateWithSpan() {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  s = { ...s, navigation: openFiles(s.navigation, 'm1', '').state };
  return apply(s, {
    kind: 'file-window', modelId: 'm1', path: 'a.md',
    total: 100_000, offset: 0, length: 9000, text: 'one',
  }).state;
}

test('turns a request for the next window into a read effect', () => {
  const { effects } = apply(stateWithSpan(),
    { kind: 'read-window', modelId: 'm1', path: 'a.md', offset: 9000 });
  // The effect's kind, not the event's: they carry the same three fields, and
  // an assertion that could not tell them apart would pass on an arm that
  // handed its own argument back untouched.
  expect(effects).toContainEqual({ kind: 'send-read-window', modelId: 'm1', path: 'a.md', offset: 9000 });
});

// The answer to the read it was queued behind has already cleared `loading`,
// and a queue release puts its frame on the wire without going through the
// effect that arms one. Nothing else re-arms it, so without this the reader
// waits on a window with no sign it was ever asked for.
test('a read released from the queue leaves the reader waiting on it', () => {
  const s = stateWithSpan();
  expect(s.navigation.files!.file!.loading).toBe(false);
  const r = apply(s, { kind: 'read-queue-released', modelId: 'm1', path: 'a.md', offset: 9000 });
  expect(r.state.navigation.files!.file!.loading).toBe(true);
});

/* ---------------------------------------------------------------------------
 * The preview's two answers, which arrive on the connection and belong to the
 * navigation slice. Both arms were no-ops until this screen existed, and the
 * second one is the more consequential: there is no refusal shape for a
 * preview on the wire, so this single event is the whole of what four
 * server-side failures produce.
 * ------------------------------------------------------------------------- */

/** A session open, its explorer open, and a preview of one page asked for. */
function stateAwaitingPreview() {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  s = { ...s, navigation: openFiles(s.navigation, 'm1', '').state };
  return { ...s, navigation: openPreview(s.navigation, 'm1', 'page.html', 4096).state };
}

test('a preview answer puts the document on the screen that asked for it', () => {
  const s = stateAwaitingPreview();
  expect(s.navigation.preview?.token).toBeUndefined();
  const r = apply(s, { kind: 'preview-ready', modelId: 'm1', token: 'tok', previewKind: 'pdf' });
  expect(r.state.navigation.preview?.token).toBe('tok');
  expect(r.state.navigation.preview?.kind).toBe('pdf');
});

test('a preview nobody answered reaches the screen as an outcome, not as silence', () => {
  const r = apply(stateAwaitingPreview(), { kind: 'preview-unanswered', modelId: 'm1', path: 'page.html' });
  expect(r.state.navigation.preview?.unanswered).toBe(true);
});

// Operator, 2026-10-27: found sessions show under their resident, read-only,
// and open to their conversation. Quantity: the route state and the effects —
// the conversation is not a trace channel, so nothing is subscribed.
test('a found row opens over its owner with no subscribe, and Back returns to the Spawned pane', () => {
  const owner = {
    id: 'owner', name: 'Coordinator', state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  const found = { ...owner, id: 'found/owner/42-7', name: 'exp', parent_id: 'owner', origin: 'found',
    execution_kind: 'native', native_state: 'running', execution_scope: 'unknown' };
  const spawned = { ...found, id: 'child', origin: 'tunel-spawned' };
  let state: AppState = { ...initialState, activity: { models: [owner, found, spawned] as never } };
  state = apply(state, { kind: 'ui-open-session', modelId: 'owner' }).state;
  state = apply(state, { kind: 'ui-open-spawned-pane', ownerId: 'owner' }).state;
  // Only a listed found row, under the owner on screen.
  expect(apply(state, { kind: 'ui-open-found', ownerId: 'owner', foundId: 'child' }).state).toBe(state);
  expect(apply(state, { kind: 'ui-open-found', ownerId: 'other', foundId: found.id }).state).toBe(state);
  // Never through the child route, which would subscribe to a trace it has not got.
  expect(apply(state, { kind: 'ui-open-spawned-child', parentId: 'owner', childId: found.id }).state).toBe(state);
  const opened = apply(state, { kind: 'ui-open-found', ownerId: 'owner', foundId: found.id });
  expect(opened.state.navigation.found).toEqual({ ownerId: 'owner', foundId: found.id });
  expect(opened.effects).toEqual([]);
  // Its answers change nothing in the model; the screen holds them.
  const answered = apply(opened.state, {
    kind: 'found-transcript', foundId: found.id, nonce: 'n1', cursor: 'tail',
    page: { model_id: found.id, records: [], from: 0, end: 0, size: 0 },
  });
  expect(answered.state).toBe(opened.state);
  const back = apply(opened.state, { kind: 'ui-back' });
  expect(back.state.navigation).toMatchObject({ openModel: 'owner', conversationPane: 'spawned', found: null });
  expect(back.effects).toEqual([]);
});

// A header tree removal is signed and sent; the link drops before its answer.
// Losing the link disarms the sheet and drops the tree, but the request itself
// stays correlated, so its eventual outcome (here the device's own timeout) is
// still this removal's outcome and the operator has to be told it. The root
// it is read for comes from the request, since the tree is gone.
test("a header removal's outcome after the link dropped still reaches the sheet", () => {
  const signed = headerTreeRequest('n1');
  let s: AppState = { ...signed, link: { ...signed.link, connState: 'live' } };
  s = apply(s, { kind: 'status', state: 'reconnecting' }).state;
  // The drop leaves the request outstanding: that is what makes the late
  // outcome this removal's and not a stranger's.
  expect(s.removal.tree.request?.nonce).toBe('n1');

  s = apply(s, { kind: 'forget-many', nonce: 'n1', state: 'unacknowledged',
    modelIds: ['root', 'child'] }).state;

  expect(s.removal.forget).toMatchObject({ modelId: 'root', state: 'unacknowledged' });
});

// A landing removal naming a resident is the same irreversible request as the
// header's own, so the header sheet reopened for it shows that request as
// pending and walks nothing.
test('the header sheet for a resident a landing removal still has out shows it pending', () => {
  const root = bulkResident('root');
  const child = bulkResident('child', { parent_id: root.id, execution_kind: 'native',
    origin: 'native', native_state: 'completed' });
  const s: AppState = { ...initialState,
    activity: { ...initialState.activity, models: [root, child] },
    removal: { ...initialState.removal, editing: true },
    pendingBulkRemovalIds: new Map([['landing-1', ['child', 'root']]]) };
  const opened = apply(s, { kind: 'ui-confirm-forget', modelId: 'root' });
  expect(opened.state.removal.confirming).toBe('root');
  expect(opened.state.removal.forget).toEqual({ modelId: 'root', state: 'pending' });
  expect(opened.state.removal.tree.tree).toBeUndefined();
  expect(opened.effects).toEqual([]);
});
