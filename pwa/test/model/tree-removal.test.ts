import { expect, test } from 'vitest';
import {
  initialBulkRemoval, beginBulkRequest, deepestFirst, isBulkRemovalEligible, terminalDescendant,
} from '../../src/model/bulk-removal.js';
import { canRemoveConversation } from '../../src/model/removal.js';
import { initialFinished, linkLost, pageArrived, startWalk } from '../../src/model/finished.js';
import {
  advanceTreeRemoval, beginTreeRemoval, cancelTreeRemoval, generationStillValid,
  needsTreeRemoval, prepareTreeRemovalSend, revalidateTreeRemoval,
} from '../../src/model/tree-removal.js';
import type { ActivityRow } from '../../src/model/types.js';

const row = (id: string, fields: Partial<ActivityRow> = {}): ActivityRow => ({
  id, name: id, state: 'stopped', last_activity: 1, harness: 'claude-code',
  workspace_id: 'w', workspace_label: 'w', origin: 'operator',
  capabilities: { coordinator: false }, execution_kind: 'independent',
  execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
  native_capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false },
  ...fields,
});
const native = (id: string, parent_id: string, native_state = 'completed', fields: Partial<ActivityRow> = {}) =>
  row(id, { parent_id, state: native_state, native_state, execution_kind: 'native', origin: 'native',
    execution_owner_id: parent_id, authority_owner_id: parent_id, ...fields });
const armed = (ids: string[]) => ({ ...initialBulkRemoval, active: true, scope: { kind: 'all' as const },
  selected: new Set(ids) });
const answer = (nonce: string, generation: string, rows: ActivityRow[], next?: string) => ({
  nonce, finished_generation: generation, rows, total: rows.length,
  ...(next !== undefined ? { next } : {}),
});

test('header_remove_is_offered_for_a_stopped_resident_whose_tree_is_all_finished', () => {
  const root = row('root', { finished_children: 1 });
  const child = native('child', root.id);
  expect(canRemoveConversation(root, [root, child])).toBe(true);
});

test('a_finished_native_child_with_finished_grandchildren_is_removable_from_its_header', () => {
  const owner = row('owner', { state: 'running' });
  const child = native('child', owner.id, 'completed', { finished_children: 1 });
  const grandchild = native('grandchild', child.id);
  expect(canRemoveConversation(child, [owner, child, grandchild])).toBe(true);
});

test('header_remove_is_not_offered_when_a_descendant_is_running_or_unknown', () => {
  const root = row('root');
  expect(canRemoveConversation(root, [root, row('running', { parent_id: root.id, state: 'running' })])).toBe(false);
  expect(canRemoveConversation(root, [root, native('unknown', root.id, 'future')])).toBe(false);
  expect(terminalDescendant(native('done', root.id))).toBe(true);
});

test('a_resident_without_descendants_keeps_the_single_forget', () => {
  const root = row('root');
  expect(needsTreeRemoval([root], root.id)).toBe(false);
  expect(beginTreeRemoval(armed([root.id]), [root.id], [root])).toMatchObject({
    state: { confirming: true, finishedCount: 0 }, effects: [],
  });
});

test('the_confirmation_comes_only_after_a_complete_walk', () => {
  const root = row('root', { finished_children: 2 });
  let removal = beginTreeRemoval(armed([root.id]), [root.id], [root]);
  expect(removal.state.confirming).toBe(false);
  let finished = startWalk(initialFinished, root.id, 'p1', undefined, root.id);
  finished = pageArrived(finished, 'p1', answer('p1', 'g1', [native('a', root.id)], 'next')).state;
  removal = advanceTreeRemoval(removal.state, finished, [root]);
  expect(removal.state.confirming).toBe(false);
  expect(removal.effects).toEqual([{ kind: 'send-finished-list', parentId: root.id, topId: root.id, after: 'next' }]);
  finished = startWalk(finished, root.id, 'p2', 'next', root.id);
  finished = pageArrived(finished, 'p2', answer('p2', 'g1', [native('b', root.id)])).state;
  removal = advanceTreeRemoval(removal.state, finished, [root]);
  expect(removal.state.confirming).toBe(true);
  expect(removal.state.finishedCount).toBe(2);
});

test('an_interrupted_walk_never_confirms_or_signs', () => {
  const root = row('root', { finished_children: 1 });
  const walking = beginTreeRemoval(armed([root.id]), [root.id], [root]).state;
  expect(cancelTreeRemoval(walking).state.confirming).toBe(false);
  expect(advanceTreeRemoval(walking, linkLost(initialFinished), [root]).state.confirming).toBe(false);
  expect(generationStillValid({ ...walking, tree: { ...walking.tree!, generations: new Map([[root.id, 'g1']]) } }, root.id, 'g2').confirming).toBe(false);
});

test('a_confirmation_open_when_the_generation_changes_is_withdrawn', () => {
  const confirmed = { ...armed(['root']), confirming: true, finishedCount: 1,
    tree: { roots: ['root'], pending: [], visited: new Set<string>(), discovered: new Set(['child']),
      generations: new Map([['root', 'g1']]), blocked: false } };
  expect(generationStillValid(confirmed, 'root', 'g2').confirming).toBe(false);
});

test('the_header_signs_every_descendant_deepest_first', () => {
  const rows = [row('root'), native('child', 'root'), native('grandchild', 'child')];
  expect(deepestFirst(['root', 'child', 'grandchild'], rows)).toEqual(['grandchild', 'child', 'root']);
});

test('beginning a header walk leaves a separate landing request value alone', () => {
  const landing = { ...armed(['landing']), confirming: true,
    request: { nonce: 'landing-nonce', modelIds: ['landing'], state: 'pending' as const } };
  const root = row('root', { finished_children: 1 });
  expect(beginTreeRemoval(armed(['root']), ['root'], [root]).state.request).toBeUndefined();
  expect(landing.request?.nonce).toBe('landing-nonce');
});

test('a_repeat_tap_sends_nothing_new', () => {
  const pending = beginBulkRequest({ ...armed(['root']), confirming: true }, 'one');
  expect(beginBulkRequest(pending, 'two')).toBe(pending);
  expect(pending.request?.nonce).toBe('one');
});

test('an_oversized_finished_child_with_hidden_grandchildren_lists_opens_and_is_removed_completely', () => {
  const root = row('root', { finished_children: 1 });
  const outer = native('outer', root.id, 'completed', { finished_children: 401 });
  let removal = beginTreeRemoval(armed([root.id]), [root.id], [root]).state;
  let finished = startWalk(initialFinished, root.id, 'outer-page', undefined, root.id);
  finished = pageArrived(finished, 'outer-page', answer('outer-page', 'g1', [outer])).state;
  let changed = advanceTreeRemoval(removal, finished, [root]);
  expect(changed.effects).toEqual([{ kind: 'send-finished-list', parentId: outer.id, topId: root.id }]);
  const grandchildren = Array.from({ length: 401 }, (_, i) => native(`g-${i}`, outer.id));
  finished = startWalk(finished, outer.id, 'inner-page', undefined, root.id);
  finished = pageArrived(finished, 'inner-page', answer('inner-page', 'g1', grandchildren)).state;
  changed = advanceTreeRemoval(changed.state, finished, [root, outer]);
  expect(changed.state.confirming).toBe(true);
  expect(changed.state.selected.size).toBe(403);
  expect(changed.state.finishedCount).toBe(402);
});

function confirmedTree() {
  return {
    ...armed(['root']), confirming: true, finishedCount: 1,
    tree: { roots: ['root'], pending: [], visited: new Set(['root']),
      discovered: new Set<string>(), generations: new Map([['root', 'g1']]), blocked: false },
  };
}

test.each([
  ['header', 'running'], ['header', 'missing'],
  ['landing', 'running'], ['landing', 'missing'],
] as const)('the before-send check refuses a %s tree whose root is %s', (surface, change) => {
  const rows = change === 'missing' ? [] : [row('root', { state: 'running', finished_children: 1 })];
  const eligible = surface === 'header'
    ? (root: ActivityRow, all: readonly ActivityRow[]) => canRemoveConversation(root, all)
    : (root: ActivityRow, all: readonly ActivityRow[]) => isBulkRemovalEligible(
        root, { kind: 'all' }, all,
      );
  const prepared = prepareTreeRemovalSend(confirmedTree(), rows, eligible);
  expect(prepared.modelIds).toEqual([]);
  expect(prepared.state.tree).toBeUndefined();
  expect(prepared.state.confirming).toBe(false);
});

test('the before-send check requires the root selection and every newly visible member', () => {
  const root = row('root', { finished_children: 1 });
  const child = native('child', root.id);
  const eligible = (candidate: ActivityRow, all: readonly ActivityRow[]) =>
    canRemoveConversation(candidate, all);
  const noRoot = { ...confirmedTree(), selected: new Set<string>() };
  expect(prepareTreeRemovalSend(noRoot, [root], eligible).modelIds).toEqual([]);
  expect(revalidateTreeRemoval(confirmedTree(), [root, child], eligible).state.tree).toBeUndefined();
});

test('partial-page rows remain unsigned while their parent walk is still collecting', () => {
  const root = row('root', { finished_children: 2 });
  const firstPage = [native('first', root.id), native('second', root.id)];
  const walking = beginTreeRemoval(armed([root.id]), [root.id], [root]).state;
  const checked = revalidateTreeRemoval(walking, [root, ...firstPage], canRemoveConversation).state;
  expect(checked.tree?.pending).toEqual([{ parentId: root.id, topId: root.id }]);
  expect(checked.selected).toEqual(new Set([root.id]));
  expect(checked.confirming).toBe(false);
});

test('a valid confirmation still signs its complete known tree deepest first', () => {
  const root = row('root', { finished_children: 1 });
  const child = native('child', root.id);
  const state = { ...confirmedTree(), selected: new Set([root.id, child.id]) };
  expect(prepareTreeRemovalSend(state, [root, child], canRemoveConversation).modelIds)
    .toEqual([child.id, root.id]);
});
