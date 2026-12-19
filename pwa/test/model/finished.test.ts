import { expect, test } from 'vitest';
import type { FinishedChildrenAnswer } from '../../src/frame-body.js';
import { apply, initialState } from '../../src/model/app-model.js';
import {
  generationChanged,
  initialFinished,
  linkLost,
  pageArrived,
  removed,
  retainUncertain,
  rowsById,
  rowsUnion,
  startIds,
  startWalk,
  timedOut,
  topLevelGone,
} from '../../src/model/finished.js';
import type { AppState } from '../../src/model/types.js';
import { activityRow } from '../helpers/activity-row.js';
import { headerTreeRequest } from '../helpers/tree-removal-state.js';

const listAnswer = (
  nonce: string, generation: string, rows = [activityRow('child', {
    parent_id: 'root', execution_kind: 'native', native_state: 'completed', state: 'stopped',
  })], next?: string,
): FinishedChildrenAnswer => ({
  nonce, finished_generation: generation, rows, total: rows.length,
  ...(next === undefined ? {} : { next }),
});

const idsAnswer = (
  nonce: string, generation: string,
  entries: Extract<FinishedChildrenAnswer, { entries: unknown }>['entries'],
): FinishedChildrenAnswer => ({ nonce, finished_generation: generation, entries });

function fetchedChild() {
  let finished = startWalk(initialFinished, 'root', 'list-1');
  finished = pageArrived(finished, 'list-1', listAnswer('list-1', 'g1')).state;
  return finished;
}

test('a_map_row_wins_over_a_fetched_copy', () => {
  const fetched = fetchedChild();
  const live = activityRow('child', { parent_id: 'root', state: 'running', native_state: 'running' });
  expect(rowsUnion([live], fetched).find((row) => row.id === 'child')).toBe(live);
});

test('a_generation_change_discards_the_trees_fetched_rows_and_retires_outstanding_nonces', () => {
  let finished = fetchedChild();
  finished = startWalk(finished, 'child', 'list-child');
  finished = startIds(finished, 'root', ['child'], 'ids-child');
  finished = generationChanged(finished, 'root', 'g2');
  expect(rowsUnion([], finished)).toEqual([]);
  expect(finished.requests.size).toBe(0);
  expect(pageArrived(finished, 'list-child', listAnswer('list-child', 'g1')).state).toBe(finished);
  expect(rowsById(finished, 'ids-child', idsAnswer('ids-child', 'g1', [
    { id: 'child', row: activityRow('child') },
  ])).state).toBe(finished);
});

test('a_late_answer_after_reconnect_is_ignored', () => {
  let walking = startWalk(initialFinished, 'root', 'old');
  walking = startIds(walking, 'root', ['child'], 'old-ids');
  const disconnected = linkLost(walking);
  expect(disconnected.requests.size).toBe(0);
  expect(pageArrived(disconnected, 'old', listAnswer('old', 'g1')).state).toBe(disconnected);
  expect(rowsById(disconnected, 'old-ids', idsAnswer('old-ids', 'g1', [
    { id: 'child', row: activityRow('child', { parent_id: 'root' }) },
  ])).state).toBe(disconnected);
  expect(rowsUnion([], disconnected)).toEqual([]);
});

test('a_late_ids_answer_after_removal_is_ignored', () => {
  let finished = startWalk(initialFinished, 'root', 'list');
  finished = pageArrived(finished, 'list', listAnswer('list', 'g1', [
    activityRow('child', { parent_id: 'root' }),
    activityRow('sibling', { parent_id: 'root' }),
  ])).state;
  finished = startIds(finished, 'root', ['child'], 'ids');
  const afterRemoval = removed(finished, ['child']);
  const late = rowsById(afterRemoval, 'ids', idsAnswer('ids', 'g1', [
    { id: 'child', row: activityRow('child', { parent_id: 'root' }) },
  ])).state;
  expect(late).toBe(afterRemoval);
  expect(rowsUnion([], late).map((row) => row.id)).toEqual(['sibling']);
});

test('successful_map_only_removals_retire_their_trees_requests_without_dropping_fetched_siblings', () => {
  const root = activityRow('root');
  const mapOnly = activityRow('map-only', { parent_id: 'root' });
  let finished = startWalk(initialFinished, 'root', 'list');
  finished = pageArrived(finished, 'list', listAnswer('list', 'g1', [
    activityRow('fetched-sibling', { parent_id: 'root' }),
  ])).state;

  const single: AppState = {
    ...initialState,
    activity: { models: [root, mapOnly] },
    finished: startIds(finished, 'root', ['map-only'], 'single-request'),
  };
  const singleRemoved = apply(single, {
    kind: 'forget', modelId: 'map-only', nonce: 'forget-one',
    state: 'acknowledged', result: 'forgotten',
  }).state;
  expect(singleRemoved.finished.requests.size).toBe(0);
  expect(singleRemoved.finished.rows.has('fetched-sibling')).toBe(true);

  const bulk: AppState = {
    ...single,
    finished: startIds(finished, 'root', ['map-only'], 'bulk-request'),
    pendingBulkRemovalIds: new Map([['forget-many', ['map-only']]]),
  };
  const bulkRemoved = apply(bulk, {
    kind: 'forget-many', modelIds: ['map-only'], nonce: 'forget-many', state: 'acknowledged',
    results: [{ model_id: 'map-only', result: 'forgotten' }],
  }).state;
  expect(bulkRemoved.finished.requests.size).toBe(0);
  expect(bulkRemoved.finished.rows.has('fetched-sibling')).toBe(true);
});

test('a_walk_restarts_when_pages_carry_different_generations', () => {
  const first = activityRow('first', { parent_id: 'root' });
  let finished = startWalk(initialFinished, 'root', 'page-1');
  let arrived = pageArrived(finished, 'page-1', listAnswer('page-1', 'g1', [first], '2:first'));
  finished = startWalk(arrived.state, 'root', 'page-2', '2:first');
  arrived = pageArrived(finished, 'page-2', listAnswer('page-2', 'g2', [
    activityRow('second', { parent_id: 'root' }),
  ]));
  expect(arrived.asks).toEqual([{ kind: 'list', parentId: 'root', topId: 'root' }]);
  expect(rowsUnion([], arrived.state)).toEqual([]);
});

test('only_a_complete_walk_at_one_generation_establishes_absence', () => {
  let finished = fetchedChild();
  const old = rowsUnion([], finished)[0]!;
  const newlyFetched = activityRow('new', { parent_id: 'root' });
  finished = startWalk(finished, 'root', 'partial');
  const partial = pageArrived(finished, 'partial', listAnswer('partial', 'g1', [newlyFetched], '2:more')).state;
  expect(rowsUnion([], partial)).toContain(old);
  expect(rowsUnion([], partial)).toContain(newlyFetched);
  const continued = startWalk(partial, 'root', 'complete', '2:more');
  const complete = pageArrived(continued, 'complete', listAnswer('complete', 'g1', [])).state;
  expect(rowsUnion([], complete)).toEqual([newlyFetched]);
});

test('a_partial_page_stores_its_cursor_and_waits_for_an_explicit_continuation', () => {
  const first = activityRow('first', { parent_id: 'root' });
  const walking = startWalk(initialFinished, 'root', 'page-1');
  const partial = pageArrived(walking, 'page-1', listAnswer(
    'page-1', 'g1', [first], '2:first',
  ));
  expect(partial.asks).toEqual([]);
  expect(partial.state.walks.get('root')).toMatchObject({
    phase: 'walking', next: '2:first', rows: [first],
  });
  expect(rowsUnion([], partial.state)).toContain(first);
});

test('an_open_child_that_leaves_the_map_shows_unknown_then_finished', () => {
  const root = activityRow('root', { finishedGeneration: 'g1' });
  const child = activityRow('child', {
    parent_id: 'root', execution_kind: 'native', native_state: 'running', native_generation: 7,
  });
  let state: AppState = {
    ...initialState,
    activity: { models: [root, child] },
    navigation: { ...initialState.navigation, openModel: 'child', spawnedStack: ['root'] },
  };
  let changed = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json',
    body: { models: [{ id: 'root', state: 'running', last_activity: 2,
      finished_generation: 'g1' }] },
  } });
  state = changed.state;
  expect(rowsUnion(state.activity.models, state.finished).find((row) => row.id === 'child'))
    .toMatchObject({ state: 'unknown', native_state: 'unknown' });
  expect(changed.effects).toEqual([{ kind: 'send-finished-ids', topId: 'root', ids: ['child'] }]);
  const nonce = 'ids-child';
  state = apply(state, { kind: 'finished-children-started', nonce, request: {
    kind: 'ids', topId: 'root', ids: ['child'],
  } }).state;
  state = apply(state, { kind: 'finished-children', answer: idsAnswer(nonce, 'g1', [
    { id: 'child', row: { ...child, state: 'stopped', native_state: 'completed' } },
  ]) }).state;
  expect(rowsUnion(state.activity.models, state.finished).find((row) => row.id === 'child'))
    .toMatchObject({ state: 'stopped', native_state: 'completed' });
});

test('back_from_that_child_returns_to_the_spawned_pane', () => {
  const root = activityRow('root', { finishedGeneration: 'g1' });
  const child = activityRow('child', { parent_id: 'root', execution_kind: 'native', native_state: 'running' });
  let state: AppState = {
    ...initialState,
    activity: { models: [root, child] },
    navigation: { ...initialState.navigation, openModel: 'child', spawnedStack: ['root'] },
  };
  state = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json', body: { models: [
      { id: 'root', state: 'running', last_activity: 2, finished_generation: 'g1' },
    ] },
  } }).state;
  expect(state.navigation.spawnedStack).toEqual(['root']);
  state = apply(state, { kind: 'ui-back' }).state;
  expect(state.navigation).toMatchObject({ openModel: 'root', conversationPane: 'spawned' });
});

test('a_models_refresh_keeps_a_counted_fetched_parent_on_its_spawned_pane_while_the_list_is_in_flight', () => {
  const root = activityRow('root', { finishedGeneration: 'g1', finished_children: 1 });
  const outer = activityRow('outer', {
    parent_id: 'root', execution_kind: 'native', native_state: 'completed', state: 'stopped',
    finished_children: 1,
  });
  const inner = activityRow('inner', {
    parent_id: 'outer', execution_kind: 'native', native_state: 'completed', state: 'stopped',
  });
  let finished = startWalk(initialFinished, 'root', 'outer-list');
  finished = pageArrived(finished, 'outer-list', listAnswer('outer-list', 'g1', [outer])).state;
  let state: AppState = { ...initialState, activity: { models: [root] }, finished };
  state = apply(state, { kind: 'ui-open-session', modelId: 'outer' }).state;
  state = apply(state, { kind: 'ui-open-spawned-pane', ownerId: 'outer' }).state;
  expect(state.navigation.conversationPane).toBe('spawned');
  state = apply(state, { kind: 'finished-children-started', nonce: 'inner-list', request: {
    kind: 'list', parentId: 'outer', topId: 'root',
  } }).state;

  state = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json', body: { models: [{
      id: 'root', state: 'running', last_activity: 2, finished_children: 1,
      finished_generation: 'g1',
    }] },
  } }).state;
  expect(state.navigation.conversationPane).toBe('spawned');
  expect(state.finished.requests.get('inner-list')).toMatchObject({
    kind: 'list', parentId: 'outer', topId: 'root',
  });

  state = apply(state, { kind: 'finished-children', answer: listAnswer(
    'inner-list', 'g1', [inner],
  ) }).state;
  expect(state.navigation.conversationPane).toBe('spawned');
  expect(rowsUnion(state.activity.models, state.finished)).toContainEqual(inner);
});

test('reconnect_discards_fetched_rows_and_refetches_the_open_child', () => {
  const root = activityRow('root', { finishedGeneration: 'g1' });
  const child = activityRow('child', { parent_id: 'root', execution_kind: 'native', native_state: 'completed' });
  let finished = fetchedChild();
  let state: AppState = {
    ...initialState, finished,
    activity: { models: [root] },
    navigation: { ...initialState.navigation, openModel: 'child', spawnedStack: ['root'] },
    link: { connState: 'live' },
  };
  state = apply(state, { kind: 'status', state: 'reconnecting' }).state;
  expect(rowsUnion(state.activity.models, state.finished).find((row) => row.id === 'child'))
    .toMatchObject({ state: 'unknown' });
  expect(rowsUnion([], state.finished)).not.toContain(child);
  const live = apply(state, { kind: 'status', state: 'live' });
  expect(live.effects).toContainEqual({ kind: 'send-finished-ids', topId: 'root', ids: ['child'] });
});

test('another_devices_removal_of_a_hidden_grandchild_reaches_this_phone_through_the_generation', () => {
  const root1 = activityRow('root', { finishedGeneration: 'g1' });
  const parent = activityRow('parent', { parent_id: 'root' });
  const grandchild = activityRow('grandchild', { parent_id: 'parent' });
  let finished = retainUncertain(initialFinished, [parent, grandchild], ['parent', 'grandchild'], 'root');
  finished = startIds(finished, 'root', ['parent', 'grandchild'], 'seed');
  finished = rowsById(finished, 'seed', idsAnswer('seed', 'g1', [
    { id: 'parent', row: parent }, { id: 'grandchild', row: grandchild },
  ])).state;
  let state: AppState = { ...initialState, finished, activity: { models: [root1] } };
  const changed = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json',
    body: { models: [{ id: 'root', state: 'running', last_activity: 2,
      finished_generation: 'g2' }] },
  } });
  expect(rowsUnion(changed.state.activity.models, changed.state.finished).map((row) => row.id))
    .toEqual(['root']);
});

test('retried_ids_are_asked_again_and_never_read_as_absent', () => {
  const a = activityRow('a', { parent_id: 'root-a', state: 'unknown' });
  const b = activityRow('b', { parent_id: 'root-b', state: 'unknown' });
  let finished = retainUncertain(initialFinished, [a], ['a'], 'root-a');
  finished = retainUncertain(finished, [b], ['b'], 'root-b');
  finished = startIds(finished, 'root-a', ['a', 'b'], 'ids-1');
  const retried = rowsById(finished, 'ids-1', idsAnswer('ids-1', 'g1', [
    { id: 'a', row: { ...a, state: 'stopped' } }, { id: 'b', retry: true },
  ]));
  expect(rowsUnion([], retried.state).map((row) => row.id)).toEqual(['a', 'b']);
  expect(retried.asks).toEqual([{ kind: 'ids', topId: 'root-b', ids: ['b'] }]);
  const second = startIds(retried.state, 'root-b', ['b'], 'ids-2');
  const answered = rowsById(second, 'ids-2', idsAnswer('ids-2', 'g2', [
    { id: 'b', row: { ...b, state: 'stopped' } },
  ])).state;
  expect(rowsUnion([], answered).map((row) => row.id)).toEqual(['a', 'b']);
  expect(answered.topById.get('a')).toBe('root-a');
  expect(answered.topById.get('b')).toBe('root-b');
});

test('a_new_generation_retry_keeps_each_ids_authoritative_tree_until_later_invalidation', () => {
  const a = activityRow('a', { parent_id: 'root-a', state: 'unknown' });
  const b = activityRow('b', { parent_id: 'root-b', state: 'unknown' });
  let finished = retainUncertain(initialFinished, [a], ['a'], 'root-a');
  finished = retainUncertain(finished, [b], ['b'], 'root-b');
  finished = generationChanged(finished, 'root-a', 'g1');
  finished = startIds(finished, 'root-a', ['a', 'b'], 'ids-1');

  const retried = rowsById(finished, 'ids-1', idsAnswer('ids-1', 'g2', [
    { id: 'a', retry: true }, { id: 'b', retry: true },
  ]));
  expect(retried.asks).toEqual([
    { kind: 'ids', topId: 'root-a', ids: ['a'] },
    { kind: 'ids', topId: 'root-b', ids: ['b'] },
  ]);
  expect(rowsUnion([], retried.state).map((row) => row.id)).toEqual(['b']);

  let answered = startIds(retried.state, 'root-a', ['a'], 'ids-2');
  answered = rowsById(answered, 'ids-2', idsAnswer('ids-2', 'g2', [
    { id: 'a', row: { ...a, state: 'stopped' } },
  ])).state;
  expect(rowsUnion([], answered).map((row) => row.id)).toEqual(['b', 'a']);
  expect(answered.topById.get('a')).toBe('root-a');
  expect(answered.topById.get('b')).toBe('root-b');

  const pending = startIds(answered, 'root-a', ['a'], 'later');
  const changed = generationChanged(pending, 'root-a', 'g3');
  expect(changed.rows.has('a')).toBe(false);
  expect(changed.requests.has('later')).toBe(false);
  const gone = topLevelGone(pending, 'root-a');
  expect(gone.rows.has('a')).toBe(false);
  expect(gone.requests.has('later')).toBe(false);
  expect(gone.rows.has('b')).toBe(true);
});

test('top_level_disappearance_never_recreates_or_refetches_an_open_descendant', () => {
  const root = activityRow('root', { finishedGeneration: 'g1' });
  const child = activityRow('child', { parent_id: 'root' });
  const finished = startIds(initialFinished, 'root', ['child'], 'old-tree-request');
  const state: AppState = {
    ...initialState,
    activity: { models: [root, child] },
    finished,
    navigation: { ...initialState.navigation, openModel: 'child', spawnedStack: ['root'] },
  };
  const changed = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json', body: { models: [] },
  } });
  expect(rowsUnion(changed.state.activity.models, changed.state.finished)).toEqual([]);
  expect(changed.state.finished.requests.has('old-tree-request')).toBe(false);
  expect(changed.effects.some((effect) => effect.kind === 'send-finished-ids')).toBe(false);
});

test('snapshot_cleanup_retires_a_tree_known_only_by_fetched_ancestry', () => {
  const root = activityRow('root');
  const child = activityRow('child', { parent_id: 'root' });
  const finished = retainUncertain(initialFinished, [child], ['child'], 'root');
  expect(finished.generations.size).toBe(0);
  expect(finished.requests.size).toBe(0);
  expect(finished.walks.size).toBe(0);
  const state: AppState = {
    ...initialState,
    activity: { models: [root] },
    finished,
    navigation: { ...initialState.navigation, openModel: 'child', spawnedStack: ['root'] },
  };
  const changed = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json', body: { models: [] },
  } });
  expect(rowsUnion(changed.state.activity.models, changed.state.finished)).toEqual([]);
  expect(changed.state.finished.topById.size).toBe(0);
  expect(changed.effects.some((effect) => effect.kind === 'send-finished-ids')).toBe(false);
});

test('snapshot_cleanup_retires_a_tree_known_only_by_a_timed_out_walk', () => {
  const root = activityRow('root');
  const finished = timedOut(startWalk(initialFinished, 'root', 'page-1'), 'page-1');
  expect(finished.generations.size).toBe(0);
  expect(finished.topById.size).toBe(0);
  expect(finished.requests.size).toBe(0);
  expect(finished.walks.get('root')).toMatchObject({ phase: 'idle', topId: 'root' });
  const state: AppState = {
    ...initialState,
    activity: { models: [root] },
    finished,
    navigation: { ...initialState.navigation, openModel: 'root' },
  };
  const changed = apply(state, { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2,
    content_type: 'application/json', body: { models: [] },
  } });
  expect(rowsUnion(changed.state.activity.models, changed.state.finished)).toEqual([]);
  expect(changed.state.finished.walks.size).toBe(0);
  expect(changed.effects.some((effect) => effect.kind === 'send-finished-list'
    || effect.kind === 'send-finished-ids')).toBe(false);
});

function nestedPane(): AppState {
  const parent = activityRow('parent', { parent_id: 'root', execution_kind: 'native', finished_children: 2 });
  const children = ['removed', 'sibling'].map((id) => activityRow(id, { parent_id: parent.id }));
  let finished = pageArrived(startWalk(initialFinished, 'root', 'parents'), 'parents',
    listAnswer('parents', 'g1', [parent])).state;
  finished = pageArrived(startWalk(finished, parent.id, 'kids', undefined, 'root'), 'kids',
    listAnswer('kids', 'g1', children)).state;
  return { ...initialState, finished: startIds(finished, 'root', [parent.id], 'lookup'),
    activity: { models: [activityRow('root', { finishedGeneration: 'g1' })] },
    navigation: { ...initialState.navigation, openModel: parent.id, spawnedStack: ['root'],
      conversationPane: 'spawned' } };
}

const lookup = (generation = 'g2') => ({
  kind: 'finished-children' as const, answer: idsAnswer('lookup', generation, [
    { id: 'parent', row: activityRow('parent', { parent_id: 'root', execution_kind: 'native', finished_children: 1 }) },
  ]),
});

test.each(['map', 'lookup'])('refresh the surviving sibling once with %s first', (order) => {
  const map = { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2, content_type: 'application/json',
    body: { models: [{ id: 'root', state: 'running', last_activity: 2, finished_generation: 'g2' }] },
  } } as const;
  const first = apply(nestedPane(), order === 'map' ? map : lookup());
  const second = apply(first.state, order === 'map' ? lookup() : map);
  expect([...first.effects, ...second.effects].filter((e) => e.kind === 'send-finished-list'))
    .toEqual([{ kind: 'send-finished-list', parentId: 'parent', topId: 'root' }]);
  const started = apply(second.state, { kind: 'finished-children-started', nonce: 'refresh',
    request: { kind: 'list', parentId: 'parent', topId: 'root' } });
  const sibling = activityRow('sibling', { parent_id: 'parent' });
  const result = apply(started.state, { kind: 'finished-children',
    answer: listAnswer('refresh', 'g2', [sibling]) });
  expect(result.state.finished.rows.get('sibling')).toEqual(sibling);
  expect(result.state.finished.rows.has('removed')).toBe(false);
});

test('only an accepted advance for the open Spawned tree refreshes the list', () => {
  const s = nestedPane();
  const lists = (state: AppState, event = lookup()) =>
    apply(state, event).effects.filter((e) => e.kind === 'send-finished-list');
  expect(lists(s, lookup('g1'))).toEqual([]);
  expect(lists({ ...s, finished: { ...s.finished, generations: new Map() } })).toEqual([]);
  expect(lists({ ...s, navigation: { ...s.navigation, conversationPane: 'conversation' } })).toEqual([]);
  expect(lists(s, { ...lookup(), answer: idsAnswer('lookup', 'g2', []) })).toEqual([]);
  expect(lists(s, { ...lookup(), answer: idsAnswer('lookup', 'g2', [
    { id: 'parent', absent: true },
  ]) })).toEqual([]);
  const other = startIds({ ...s.finished, generations: new Map([['other', 'g1']]) },
    'other', ['x'], 'another');
  expect(lists({ ...s, finished: other }, { ...lookup(), answer: idsAnswer('another', 'g2', [
    { id: 'x', absent: true },
  ]) })).toEqual([]);
});

test('a lookup invalidates unsigned header confirmation and landing collection on the changed tree', () => {
  const s = headerTreeRequest();
  const tree = { ...s.removal.tree, request: undefined, confirming: true };
  const state: AppState = { ...s, removal: { ...s.removal, tree, confirming: 'root' },
    bulkRemoval: { ...tree, confirming: false, tree: { ...tree.tree!,
      pending: [{ parentId: 'child', topId: 'root' }] } },
    finished: startIds({ ...initialFinished, generations: new Map([['root', 'g1']]) },
      'root', ['child'], 'lookup') };
  const answer = (generation: string) => apply(state, { kind: 'finished-children',
    answer: idsAnswer('lookup', generation, [{ id: 'child', row: s.activity.models[1]! }]) }).state;
  const unchanged = answer('g1');
  expect(unchanged.removal.confirming).toBe('root');
  expect(unchanged.bulkRemoval.tree).toBeDefined();
  const changed = answer('g2');
  expect(changed.removal.confirming).toBeNull();
  expect(changed.removal.tree.tree).toBeUndefined();
  expect(changed.bulkRemoval.tree).toBeUndefined();
});

test('a lookup cannot discard a signed tree when its root has disappeared', () => {
  const s = headerTreeRequest();
  const state = { ...s, activity: { models: [] },
    finished: startIds({ ...initialFinished, generations: new Map([['root', 'g1']]) },
      'root', ['child'], 'lookup') };
  const result = apply(state, { kind: 'finished-children',
    answer: idsAnswer('lookup', 'g2', [{ id: 'child', absent: true }]) });
  expect(result.state.removal.tree.tree).toEqual(s.removal.tree.tree);
  expect(result.state.removal.tree.request).toEqual(s.removal.tree.request);
  expect(result.state.pendingHeaderRemovalIds).toEqual(s.pendingHeaderRemovalIds);
});

test('a map followed by the last child count restores the outer conversation', () => {
  const change = apply(nestedPane(), { kind: 'frame', frame: {
    v: 1, channel: 'control', type: 'models', seq: 2, ts: 2, content_type: 'application/json',
    body: { models: [{ id: 'root', state: 'running', last_activity: 2, finished_generation: 'g2' }] },
  } });
  expect(change.state.navigation.conversationPane).toBe('spawned');
  const pending = apply(change.state, { kind: 'finished-children-started', nonce: 'retained',
    request: { kind: 'ids', topId: 'root', ids: ['parent'] } });
  const reply = (count: number) => apply(pending.state, { kind: 'finished-children',
    answer: idsAnswer('retained', 'g2', [{ id: 'parent',
      row: activityRow('parent', { parent_id: 'root', execution_kind: 'native', finished_children: count }) }]) });
  expect(reply(1).state.navigation.conversationPane).toBe('spawned');
  expect(reply(0).state.navigation).toMatchObject({
    openModel: 'parent', spawnedStack: ['root'], conversationPane: 'conversation',
  });
});

test('lookup fallback requires the open parent row and no remaining children', () => {
  const s = nestedPane();
  const answer = (entries: Parameters<typeof idsAnswer>[2]) => apply(s, {
    kind: 'finished-children', answer: idsAnswer('lookup', 'g1', entries),
  });
  const parent = activityRow('parent', { parent_id: 'root', execution_kind: 'native', finished_children: 0 });
  expect(answer([{ id: 'parent', row: parent }]).state.navigation).toEqual(s.navigation);
  expect(answer([{ id: 'parent', absent: true }]).state.navigation).toEqual(s.navigation);
  expect(answer([{ id: 'parent', retry: true }]).state.navigation).toEqual(s.navigation);
  const other = startIds(s.finished, 'root', ['other'], 'other');
  const result = apply({ ...s, finished: other }, { kind: 'finished-children',
    answer: idsAnswer('other', 'g2', [{ id: 'other', row: activityRow('other') }]) });
  expect(result.state.navigation).toEqual(s.navigation);
});

test('a new generation with only a retry asks for the open parent again before listing', () => {
  const s = nestedPane();
  const result = apply(s, { kind: 'finished-children',
    answer: idsAnswer('lookup', 'g2', [{ id: 'parent', retry: true }]) });
  expect(result.effects).toEqual([{ kind: 'send-finished-ids', topId: 'root', ids: ['parent'] }]);
  expect(result.state.navigation).toEqual(s.navigation);
});
