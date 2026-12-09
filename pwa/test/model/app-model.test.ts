// Test routing and effects across model slices here. Launch-result policy is
// tested beside `launch-outcome`. These tests check how `apply` composes it
// with the other slices.
import { test, expect } from 'vitest';
import { initialState, apply } from '../../src/model/app-model.js';
import type { AppState } from '../../src/model/types.js';
import { toggleEdit, confirm } from '../../src/model/removal.js';
import { openBrowser, openFiles, openFile } from '../../src/model/navigation.js';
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

test('a lost heartbeat disarms the removal mode, not only a dropped status', () => {
  let s = initialState;
  s = apply(s, { kind: 'status', state: 'live' }).state;
  s = { ...s, removal: confirm(toggleEdit(s.removal).state, 'm1').state };
  const r = apply(s, { kind: 'heartbeat-lost' });
  expect(r.state.removal.editing).toBe(false);
  expect(r.state.removal.confirming).toBeNull();
});

test('a launch that starts a resident navigates and settles its nonce', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, navigation: openBrowser(s.navigation).state };
  s = { ...s, lifecycle: launchRequested(s.lifecycle, 'n1', 'reporter') };
  const r = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged',
    result: 'started', modelId: 'm9' });
  expect(r.state.navigation.openModel).toBe('m9');
  expect(r.state.navigation.browsing).toBeNull();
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
  expect(r.state.activity.notice).toEqual({ text: 'reporter not started: folder missing.', key: 'n1' });
  expect(r.state.navigation.browsing?.notice).toBe('reporter not started: folder missing.');
  expect(r.state.navigation.browsing?.noticeTone, 'a refusal is the red message').toBe('refusal');
  expect(r.state.navigation.browsing?.noticeDetail).toBeUndefined();
  expect(r.state.lifecycle.pendingLaunchName).toBeNull();
});

test('a refused launch\'s detail reaches the landing notice', () => {
  const reason = 'reading /home/op/elsewhere: Permission denied';
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, navigation: openBrowser(s.navigation).state };
  s = apply(s, { kind: 'ui-launch', nonce: 'n1', name: 'reporter' }).state;
  const r = apply(s, { kind: 'launch', nonce: 'n1', state: 'acknowledged', result: 'refused', reason });
  expect(r.state.activity.notice).toEqual({ text: 'reporter not started.', key: 'n1', detail: reason });
  expect(r.state.navigation.browsing?.notice).toBe('reporter not started.');
  expect(r.state.navigation.browsing?.noticeDetail).toBe(reason);
});

test('an unanswered launch is reported once its deadline passes, keyed by its nonce', () => {
  let s = apply(initialState, { kind: 'ui-launch', nonce: 'n2', name: 'reporter' }).state;
  s = apply(s, { kind: 'launch', nonce: 'n2', state: 'unacknowledged' }).state;
  expect(s.activity.notice).toEqual({ text: 'No answer. Check the list.', key: 'n2' });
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
  expect(r.state.navigation.browsing?.notice).toBe('Starting reporter 2…');
  expect(r.state.navigation.browsing?.noticeTone, 'progress is neutral').toBe('progress');
  expect(r.state.navigation.browsing?.noticeDetail).toBeUndefined();
  expect(r.state.lifecycle.pendingLaunchName).toBe('reporter 2');
});

test('Back from a session clears the open model', () => {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  const r = apply(s, { kind: 'ui-back' });
  expect(r.state.navigation.openModel).toBeNull();
});

test('a valid snapshot retires a removal outcome whose row is gone', () => {
  let s = apply(initialState, { kind: 'status', state: 'live' }).state;
  s = { ...s, removal: { ...s.removal, forget: { modelId: 'm1', state: 'acknowledged', result: 'forgotten' } } };
  const r = apply(s, { kind: 'frame', frame: { channel: 'control', type: 'models',
    seq: 1, body: { models: [] } } } as never);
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
  return state;
}

test('the tab returns to Conversation from Spawned', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  expect(s.navigation.conversationPane).toBe('spawned');
  s = apply(s, { kind: 'ui-show-conversation-pane', ownerId: 'p' } as never).state;
  expect(s.navigation.conversationPane).toBe('conversation');
});

test('Back returns to Conversation from Spawned', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'conversation' });
});

test('Back from a child returns through Spawned to the owner conversation', () => {
  let s = spawnedPair();
  s = apply(s, { kind: 'ui-open-spawned-pane', ownerId: 'p' } as never).state;
  s = apply(s, { kind: 'ui-open-spawned-child', parentId: 'p', childId: 'c' } as never).state;
  expect(s.navigation.openModel).toBe('c');
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'spawned' });
  s = apply(s, { kind: 'ui-back' }).state;
  expect(s.navigation).toMatchObject({ openModel: 'p', conversationPane: 'conversation' });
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
  // The session trace renders this refusal. Collecting it on the list would
  // show the same refusal twice.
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
  // Changing the slice on a heartbeat would redraw the list every few seconds.
  const r = apply(initialState, {
    kind: 'frame', frame: { channel: 'control', type: 'heartbeat', seq: 1, ts: 1, body: { t: 1 } },
  } as never);
  expect(r.state.refusals).toBe(initialState.refusals);
});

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

// Record a staged build even while another screen is open, so the card can
// render when the operator returns to the session list.
// Mutation: guard the two `f.channel === 'update'` arms in `apply`'s `frame`
// case on `!s.navigation.openModel` (or any other navigation read) — this
// test opens a session first and then fails, because the card would be
// silently dropped while a conversation is open.
test('a deploy_card updates the deploy slice while a different screen is open', () => {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  expect(s.navigation.openModel).toBe('m1');
  const r = apply(s, deployCardFrame());
  expect(r.state.deploy.card?.request_id).toBe('req-1');
  expect(r.state.navigation.openModel).toBe('m1');
});

// A refused or unanswered decline resets the card's decline slider and the
// card continues; a cancelled one waits for the updater's `withdrawn`, which
// ends the card. Another request's answer changes nothing.
// Mutation: treat `cancelled` like a refusal; the declining card resets.
test('a decline answer resets the slider only when the decline did not take', () => {
  const declining = (requestId: string) => {
    const s = apply(initialState, deployCardFrame()).state;
    return { ...s, deploy: { ...s.deploy, declining: requestId } };
  };
  for (const result of ['refused', 'unanswered'] as const) {
    const r = apply(declining('req-1'), { kind: 'deploy-decline-answer', requestId: 'req-1', result });
    expect(r.state.deploy.declining, result).toBeNull();
    expect(r.state.deploy.card?.request_id, result).toBe('req-1');
  }
  const cancelled = apply(declining('req-1'), { kind: 'deploy-decline-answer', requestId: 'req-1', result: 'cancelled' });
  expect(cancelled.state.deploy.declining).toBe('req-1');
  const other = apply(declining('req-1'), { kind: 'deploy-decline-answer', requestId: 'req-2', result: 'refused' });
  expect(other.state.deploy.declining).toBe('req-1');
  const withdrawn = apply(cancelled.state, {
    kind: 'frame',
    frame: { channel: 'update', type: 'deploy_result', seq: 2, ts: 2,
      body: { request_id: 'req-1', serial: 1, outcome: 'withdrawn', message: '' } },
  } as never);
  expect(withdrawn.state.deploy.card).toBeNull();
  expect(withdrawn.state.deploy.declining).toBeNull();
});

test('a deploy_result on the update channel settles the deploy slice', () => {
  let s = apply(initialState, deployCardFrame()).state;
  const r = apply(s, {
    kind: 'frame',
    frame: { channel: 'update', type: 'deploy_result', seq: 2, ts: 2, body: { request_id: 'req-1', serial: 1, outcome: 'installed', message: 'ok' } },
  } as never);
  expect(r.state.deploy.result).toEqual({ request_id: 'req-1', serial: 1, outcome: 'installed', message: 'ok' });
});

// Check nonce forwarding through `apply`, beyond the reducer-only coverage in
// `model/deploy.test.ts`.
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

// Check rejection of a different nonce through `apply`, beyond reducer-only
// coverage.
test('a deploy-fingerprint event naming a different nonce is ignored', () => {
  const seeded = { ...initialState, deploy: { ...initialState.deploy, enrollBusy: true, pendingNonce: 'n1' } };
  const r = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: 'ab12cd34', nonce: 'n2' } as never);
  expect(r.state.deploy.fingerprint).toBeNull();
  expect(r.state.deploy.enrollBusy).toBe(true);
});

// A different echoed key must clear only the key this device sent, including
// storage, so reload cannot restore it.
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
  const ok = apply(seeded, { kind: 'deploy-fingerprint', fingerprint: '0a1b2c3d', nonce: 'n1' } as never);
  expect(ok.effects).toEqual([{ kind: 'mark-deploy-key-sent', publicHex: pub }]);
});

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
  // Check the effect kind: the event has identical fields, so ignoring kind
  // would accept a reducer that returned its input event unchanged.
  expect(effects).toContainEqual({ kind: 'send-read-window', modelId: 'm1', path: 'a.md', offset: 9000 });
});

// The preceding read's answer clears `loading`. Queue release sends directly,
// bypassing the effect that sets `loading`, so this event must restore the
// loading indication while the queued read is pending.
test('a read released from the queue leaves the reader waiting on it', () => {
  const s = stateWithSpan();
  expect(s.navigation.files!.file!.loading).toBe(false);
  const r = apply(s, { kind: 'read-queue-released', modelId: 'm1', path: 'a.md', offset: 9000 });
  expect(r.state.navigation.files!.file!.loading).toBe(true);
});

// Preview outcomes update navigation. There is no preview-specific refusal
// frame, so server failures reach the screen through `preview-unanswered`.
function stateAwaitingPreview() {
  let s = apply(initialState, { kind: 'ui-open-session', modelId: 'm1' }).state;
  s = { ...s, navigation: openFiles(s.navigation, 'm1', '').state };
  return { ...s, navigation: openFile(s.navigation, 'm1', 'page.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 4096 }).state };
}

test('a preview answer puts the document on the screen that asked for it', () => {
  const s = stateAwaitingPreview();
  expect(s.navigation.preview?.token).toBeUndefined();
  const r = apply(s, { kind: 'preview-ready', modelId: 'm1', token: 'tok', previewKind: 'pdf' });
  expect(r.state.navigation.preview?.token).toBe('tok');
  expect(r.state.navigation.preview?.kind).toBe('pdf');
});

test('a preview nobody answered reaches the screen as an outcome, not as silence', () => {
  const r = apply(stateAwaitingPreview(), { kind: 'preview-unanswered', modelId: 'm1', path: 'page.pdf' });
  expect(r.state.navigation.preview?.unanswered).toBe(true);
});

// Found sessions open read-only under their resident. Their conversations
// have no trace channel, so opening one must not subscribe.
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
  expect(apply(state, { kind: 'ui-open-found', ownerId: 'owner', foundId: 'child' }).state).toBe(state);
  expect(apply(state, { kind: 'ui-open-found', ownerId: 'other', foundId: found.id }).state).toBe(state);
  // The child route would subscribe to a trace channel the found row lacks.
  expect(apply(state, { kind: 'ui-open-spawned-child', parentId: 'owner', childId: found.id }).state).toBe(state);
  const opened = apply(state, { kind: 'ui-open-found', ownerId: 'owner', foundId: found.id });
  expect(opened.state.navigation.found).toEqual({ ownerId: 'owner', foundId: found.id });
  expect(opened.effects).toEqual([]);
  // Transcript pages remain in the screen's follow state. This fixture has
  // no `found-asked` request, so an unsolicited answer must not change state.
  const answered = apply(opened.state, {
    kind: 'found-transcript', foundId: found.id, nonce: 'n1', cursor: 'tail',
    page: { model_id: found.id, records: [], from: 0, end: 0, size: 0 },
  });
  expect(answered.state).toBe(opened.state);
  const back = apply(opened.state, { kind: 'ui-back' });
  expect(back.state.navigation).toMatchObject({ openModel: 'owner', conversationPane: 'spawned', found: null });
  expect(back.effects).toEqual([]);
});

// Link loss clears the header's confirmation and tree after a signed removal
// was sent. Preserve request correlation so a late outcome, including timeout,
// is reported. Read the root from the request because the tree is absent.
test("a header removal's outcome after the link dropped still reaches the sheet", () => {
  const signed = headerTreeRequest('n1');
  let s: AppState = { ...signed, link: { ...signed.link, connState: 'live' } };
  s = apply(s, { kind: 'status', state: 'reconnecting' }).state;
  expect(s.removal.tree.request?.nonce).toBe('n1');

  s = apply(s, { kind: 'forget-many', nonce: 'n1', state: 'unacknowledged',
    modelIds: ['root', 'child'] }).state;

  expect(s.removal.forget).toMatchObject({ modelId: 'root', state: 'unacknowledged' });
});

// A pending landing removal already includes this resident. Reopening its
// header sheet must show that request rather than start another tree walk.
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

/** Every chat-slice entry the phone keeps for one resident: a draft, a
 * delivery line, the latest send's nonce and a send still awaiting its
 * receipt. */
function chatFor(ids: readonly string[]): AppState['chat'] {
  return {
    outstanding: new Map(ids.map((id) => [`sent-${id}`, { modelId: id, text: `sent to ${id}` }])),
    latestNonce: new Map(ids.map((id) => [id, `sent-${id}`])),
    chats: new Map(ids.map((id) => [id, { text: `failed for ${id}`, reason: 'try again.', nonce: `old-${id}` }])),
    drafts: new Map(ids.map((id) => [id, `half typed for ${id}`])),
  };
}

function chatIdsOf(chat: AppState['chat']): Record<string, string[]> {
  return {
    outstanding: [...chat.outstanding.values()].map((sent) => sent.modelId).sort(),
    latestNonce: [...chat.latestNonce.keys()].sort(),
    chats: [...chat.chats.keys()].sort(),
    drafts: [...chat.drafts.keys()].sort(),
  };
}

const everyChatMap = (ids: string[]) => ({ outstanding: ids, latestNonce: ids, chats: ids, drafts: ids });

test('a forgotten resident leaves no draft, delivery line or message token behind', () => {
  const seeded: AppState = { ...initialState, chat: chatFor(['m1', 'm2']) };
  const pending = apply(seeded, { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'pending' } as never);
  expect(chatIdsOf(pending.state.chat)).toEqual(everyChatMap(['m1', 'm2']));
  const gone = apply(pending.state,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' } as never);
  expect(chatIdsOf(gone.state.chat)).toEqual(everyChatMap(['m2']));
});

test.each(['busy', 'running', 'not-found', 'failed'])(
  'a forget answered %s keeps the resident’s draft',
  (result) => {
    const seeded: AppState = { ...initialState, chat: chatFor(['m1']) };
    const refused = apply(seeded,
      { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result } as never);
    expect(refused.state.chat).toBe(seeded.chat);
  },
);

test('a forget that is refused at the boundary or never answered keeps the resident’s draft', () => {
  const seeded: AppState = { ...initialState, chat: chatFor(['m1']) };
  const t = apply(seeded, { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'unacknowledged' } as never);
  expect(t.state.chat).toBe(seeded.chat);
});

test('a bulk removal evicts the chat state of each requested resident it forgot, and only those', () => {
  let bulkRemoval = enterBulkSelection(initialState.bulkRemoval, { kind: 'all' });
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'one', [bulkResident('one')]);
  bulkRemoval = toggleBulkSelection(bulkRemoval, 'two', [bulkResident('two')]);
  bulkRemoval = beginBulkRequest(confirmBulkSelection(bulkRemoval), 'nonce-1');
  const seeded: AppState = { ...initialState, bulkRemoval, chat: chatFor(['one', 'two', 'foreign']) };

  const stale = apply(seeded, { kind: 'forget-many', nonce: 'nonce-old', state: 'acknowledged',
    modelIds: ['one', 'two'], results: [{ model_id: 'one', result: 'forgotten' }] } as never);
  expect(stale.state.chat).toBe(seeded.chat);

  const settled = apply(seeded, { kind: 'forget-many', nonce: 'nonce-1', state: 'acknowledged',
    modelIds: ['one', 'two'], results: [
      { model_id: 'two', result: 'running' },
      { model_id: 'foreign', result: 'forgotten' },
      { model_id: 'one', result: 'forgotten' },
    ] } as never);
  expect(chatIdsOf(settled.state.chat)).toEqual(everyChatMap(['foreign', 'two']));
});

test('a tree removal evicts the chat state of every resident it forgot and keeps a refused root’s draft', () => {
  const seeded: AppState = { ...headerTreeRequest(), chat: chatFor(['root', 'child']) };
  const refused = apply(seeded, { kind: 'forget-many', nonce: 'header-1', state: 'acknowledged',
    modelIds: ['root', 'child'], results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'has-children' },
    ] } as never);
  expect(chatIdsOf(refused.state.chat)).toEqual(everyChatMap(['root']));

  const removed = apply(seeded, { kind: 'forget-many', nonce: 'header-1', state: 'acknowledged',
    modelIds: ['root', 'child'], results: [
      { model_id: 'child', result: 'forgotten' }, { model_id: 'root', result: 'forgotten' },
    ] } as never);
  expect(chatIdsOf(removed.state.chat)).toEqual(everyChatMap([]));
});
