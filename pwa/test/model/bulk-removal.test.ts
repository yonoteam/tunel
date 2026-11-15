import { describe, expect, it } from 'vitest';
import {
  initialBulkRemoval, enterBulkSelection, leaveBulkSelection, toggleBulkSelection,
  selectAllBulkSelection, confirmBulkSelection, settleBulkSelection,
  reconcileBulkSelection, beginBulkRequest, settleBulkRequest,
  removalClosure, closureBlocker, deepestFirst, MAX_IDS_PER_REQUEST, isBulkRemovalEligible,
  type BulkRemovalScope,
} from '../../src/model/bulk-removal.js';
import type { ActivityRow } from '../../src/model/types.js';

function resident(
  id: string, state: string, fields: Partial<ActivityRow> = {},
): ActivityRow {
  return {
    id, state, last_activity: 1, harness: 'claude-code', name: id,
    workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
    ...fields,
  };
}

const landingScope: BulkRemovalScope = { kind: 'all' };
const childScope: BulkRemovalScope = { kind: 'children', parentId: 'owner' };

describe('bulk-removal selection', () => {
  it('a_row_with_finished_children_counts_as_having_descendants', () => {
    const row = resident('finished-parent', 'completed', {
      parent_id: 'owner', execution_kind: 'native', origin: 'native', native_state: 'completed',
      finished_children: 1,
    });
    expect(isBulkRemovalEligible(row, childScope, [row])).toBe(false);
  });

  it('keeps child eligibility stopped-or-terminal, with unknown native words and descendants blocked', () => {
    const stopped = resident('stopped-child', 'stopped', { parent_id: 'owner' });
    const native = resident('native', 'completed', {
      parent_id: 'owner', execution_kind: 'native', origin: 'native', native_state: 'completed',
    });
    const unknown = { ...native, id: 'unknown', native_state: 'future-state' };
    const nested = resident('nested', 'stopped', { parent_id: native.id });
    expect([
      isBulkRemovalEligible(stopped, childScope, [stopped]),
      isBulkRemovalEligible(native, childScope, [native]),
      isBulkRemovalEligible(unknown, childScope, [unknown]),
      isBulkRemovalEligible(native, childScope, [native, nested]),
    ]).toEqual([true, true, false, false]);
  });

  it('requires a native lifecycle word for landing closure even when the outer word is terminal', () => {
    const root = resident('root', 'stopped');
    const child = resident('child', 'completed', {
      parent_id: root.id, execution_kind: 'native', origin: 'native',
    });
    for (const native_state of [undefined, 'future-state']) {
      const native = { ...child, native_state };
      const rows = [root, native];
      expect(closureBlocker(rows, root)).toBe('child has an unknown status');
      expect(isBulkRemovalEligible(root, landingScope, rows)).toBe(false);
    }
    expect(isBulkRemovalEligible(child, { kind: 'children', parentId: root.id }, [root, child])).toBe(true);
  });

  it('selects from a large landing without repeatedly walking every parent relationship', () => {
    let parentReads = 0;
    const rows = Array.from({ length: 600 }, (_, index) => ({
      ...resident(`root-${index}`, 'stopped'),
      get parent_id(): undefined { parentReads += 1; return undefined; },
    }));
    const picked = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, { kind: 'all' }), rows);
    expect(picked.selected.size).toBe(rows.length);
    // Reading ancestry is linear in the input plus the selection,
    // not one whole-map eligibility scan per candidate resident.
    expect(parentReads).toBeLessThan(rows.length * 10);
  });

  it('a confirmed selection larger than one request is still one request to the app', () => {
    const ids = Array.from({ length: MAX_IDS_PER_REQUEST + 1 }, (_, i) => `id-${i}`);
    const state = confirmBulkSelection({
      ...enterBulkSelection(initialBulkRemoval, landingScope), selected: new Set(ids),
    });
    expect(beginBulkRequest(state, 'large').request?.modelIds).toEqual(ids);
  });

  it('clears a changed closure and its confirmation until the operator selects the new tree', () => {
    const root = resident('root', 'stopped');
    const child = resident('child', 'stopped', { parent_id: 'root' });
    const other = resident('other', 'stopped');
    const selected = confirmBulkSelection(selectAllBulkSelection(
      enterBulkSelection(initialBulkRemoval, landingScope), [root, child, other],
    ));
    const changed = reconcileBulkSelection(selected, [
      root, child, other, resident('new-child', 'stopped', { parent_id: 'root' }),
    ]);
    expect(changed.selected).toEqual(new Set(['other']));
    expect(changed.confirming).toBe(false);
  });

  it('selects stopped top-level independent residents, with a stopped descendant alongside its root', () => {
    const models = [
      resident('eligible', 'stopped'),
      resident('running', 'running'),
      resident('parent', 'stopped'),
      resident('child', 'stopped', { parent_id: 'parent' }),
      resident('other-workspace', 'stopped', { workspace_id: 'ws-b' }),
      resident('native-top', 'completed', { execution_kind: 'native', origin: 'native', native_state: 'completed' }),
    ];
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    // The landing's one Edit spans every workspace, so another workspace's
    // stopped row is taken too. A stopped root is taken with every terminal
    // descendant beneath it.
    expect(selectAllBulkSelection(armed, models).selected)
      .toEqual(new Set(['eligible', 'parent', 'child', 'other-workspace']));
  });

  it('keeps every top-level nonterminal, handed-off, native, and live-descendant parent ineligible', () => {
    const liveish = ['starting', 'running', 'reconfiguring', 'handing-off', 'handed-off', 'unreachable', 'unknown']
      .map((state) => resident(state, state));
    const parent = resident('parent', 'stopped');
    const child = resident('child', 'running', { parent_id: 'parent' });
    const native = resident('native', 'completed', {
      execution_kind: 'native', origin: 'native', native_state: 'completed',
    });
    expect(selectAllBulkSelection(
      enterBulkSelection(initialBulkRemoval, landingScope), [...liveish, parent, child, native],
    ).selected).toEqual(new Set());
  });

  it('selects only stopped independent and terminal/detached native direct children without descendants', () => {
    const models = [
      resident('owner', 'running'),
      resident('stopped-child', 'stopped', { parent_id: 'owner' }),
      resident('native-completed', 'completed', {
        parent_id: 'owner', origin: 'native', execution_kind: 'native', native_state: 'completed',
      }),
      resident('native-detached', 'detached', {
        parent_id: 'owner', origin: 'native', execution_kind: 'native', native_state: 'detached',
      }),
      resident('native-unknown', 'unknown', {
        parent_id: 'owner', origin: 'native', execution_kind: 'native', native_state: 'unknown',
      }),
      resident('nested', 'stopped', { parent_id: 'stopped-child' }),
      resident('stopped-with-child', 'stopped', { parent_id: 'owner' }),
      resident('nested-child', 'stopped', { parent_id: 'stopped-with-child' }),
      resident('wrong-parent', 'stopped', { parent_id: 'other-owner' }),
    ];
    const armed = enterBulkSelection(initialBulkRemoval, childScope);
    expect(selectAllBulkSelection(armed, models).selected).toEqual(
      new Set(['native-completed', 'native-detached']),
    );
  });

  it('makes a stopped parent eligible on the next projection after its live child disappears', () => {
    const parent = resident('parent', 'stopped');
    const child = resident('child', 'running', { parent_id: 'parent' });
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    expect(selectAllBulkSelection(armed, [parent, child]).selected).toEqual(new Set());
    expect(selectAllBulkSelection(armed, [parent]).selected).toEqual(new Set(['parent']));
  });

  it('ignores toggles for ineligible rows and preserves the prior state by reference', () => {
    const models = [resident('running', 'running')];
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    expect(toggleBulkSelection(armed, 'running', models)).toBe(armed);
  });

  it('copies selection state for valid toggles and selection mode exits cleanly', () => {
    const models = [resident('stopped', 'stopped')];
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    const selected = toggleBulkSelection(armed, 'stopped', models);
    expect(selected.selected).toEqual(new Set(['stopped']));
    expect(armed.selected.size).toBe(0);
    expect(leaveBulkSelection(selected)).toEqual(initialBulkRemoval);
  });

  it('leaving a landing selection keeps the request it sent, so its outcome can still be reported', () => {
    const rows = [resident('one', 'stopped'), resident('two', 'stopped')];
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, { kind: 'all' }), rows);
    state = beginBulkRequest(confirmBulkSelection(state), 'bulk-1');
    const left = leaveBulkSelection(state);
    expect(left.active).toBe(false);
    expect(left.selected).toEqual(new Set());
    expect(left.confirming).toBe(false);
    expect(left.request).toEqual({ nonce: 'bulk-1', modelIds: ['one', 'two'], state: 'pending' });
    // The answer arrives after the selection is gone and still settles it.
    const settled = settleBulkRequest(left, 'bulk-1', 'acknowledged', [
      { model_id: 'one', result: 'forgotten' }, { model_id: 'two', result: 'running' },
    ]);
    expect(settled.request?.state).toBe('acknowledged');
    expect([...settled.outcomes]).toEqual([['one', 'forgotten'], ['two', 'running']]);
    expect(settled.active).toBe(false);
    // Silence after leaving is reported the same way.
    expect(settleBulkRequest(left, 'bulk-1', 'unacknowledged').request?.state).toBe('unacknowledged');
    // Leaving again keeps the settled outcome; a new selection starts clean.
    expect(leaveBulkSelection(settled).outcomes).toBe(settled.outcomes);
    const fresh = enterBulkSelection(leaveBulkSelection(settled), { kind: 'all' });
    expect(fresh.request).toBeUndefined();
    expect(fresh.outcomes.size).toBe(0);
  });

  // Tapping Edit again before the answer arrived used to drop the request, so
  // its refusal or silence was never reported.
  it('a still-pending landing request survives a new selection, and its outcome is kept on leaving', () => {
    const rows = [resident('one', 'stopped'), resident('two', 'stopped')];
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, { kind: 'all' }), rows);
    state = leaveBulkSelection(beginBulkRequest(confirmBulkSelection(state), 'bulk-k'));
    const again = enterBulkSelection(state, landingScope);
    expect(again.active).toBe(true);
    expect(again.selected.size).toBe(0);
    expect(again.request).toEqual({ nonce: 'bulk-k', modelIds: ['one', 'two'], state: 'pending' });
    const settled = settleBulkRequest(again, 'bulk-k', 'acknowledged', [
      { model_id: 'one', result: 'forgotten' }, { model_id: 'two', result: 'running' },
    ]);
    const left = leaveBulkSelection(settled);
    expect(left.active).toBe(false);
    expect(left.request?.state).toBe('acknowledged');
    expect(left.outcomes.get('two')).toBe('running');
    // Silence is kept the same way.
    const silent = leaveBulkSelection(settleBulkRequest(again, 'bulk-k', 'unacknowledged'));
    expect(silent.request?.state).toBe('unacknowledged');
    // A settled request is not carried into a new selection, and a Spawned
    // pane, which reports only in place, never inherits one.
    expect(enterBulkSelection(left, { kind: 'all' }).request).toBeUndefined();
    expect(enterBulkSelection(state, childScope).request).toBeUndefined();
  });

  it('a Spawned pane selection leaves nothing behind, as it reports in place', () => {
    let state = toggleBulkSelection(enterBulkSelection(initialBulkRemoval, childScope), 'kid',
      [resident('kid', 'stopped', { parent_id: 'owner' })]);
    state = beginBulkRequest(confirmBulkSelection(state), 'bulk-3');
    expect(leaveBulkSelection(state)).toEqual(initialBulkRemoval);
  });

  it('Select all replaces manual selection with exactly the currently eligible ids', () => {
    const models = [resident('one', 'stopped'), resident('two', 'stopped')];
    let state = enterBulkSelection(initialBulkRemoval, landingScope);
    state = toggleBulkSelection(state, 'one', models);
    const selectedAll = selectAllBulkSelection(state, models);
    expect(selectedAll.selected).toEqual(new Set(['one', 'two']));
    expect(state.selected).toEqual(new Set(['one']));
  });

  it('requires a non-empty selection before confirmation', () => {
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    expect(confirmBulkSelection(armed).confirming).toBe(false);
    const selected = toggleBulkSelection(armed, 'stopped', [resident('stopped', 'stopped')]);
    expect(confirmBulkSelection(selected).confirming).toBe(true);
  });

  it('removes only explicit forgotten ids and preserves ordered partial outcomes', () => {
    let state = enterBulkSelection(initialBulkRemoval, landingScope);
    state = selectAllBulkSelection(state, [
      resident('first', 'stopped'), resident('second', 'stopped'),
      resident('third', 'stopped'), resident('unreturned', 'stopped'),
    ]);
    state = confirmBulkSelection(state);
    const settled = settleBulkSelection(state, [
      { model_id: 'first', result: 'forgotten' },
      { model_id: 'second', result: 'running' },
      { model_id: 'third', result: 'not-found' },
    ]);
    expect([...settled.outcomes.entries()]).toEqual([
      ['first', 'forgotten'], ['second', 'running'], ['third', 'not-found'],
    ]);
    expect(settled.selected).toEqual(new Set(['second', 'third', 'unreturned']));
    expect(settled.confirming).toBe(false);
    expect(state.selected).toEqual(new Set(['first', 'second', 'third', 'unreturned']));
    expect(state.confirming).toBe(true);
  });

  it('Select all takes every eligible row, past one request, in stable activity order', () => {
    const id = (index: number) => `m-${String(index).padStart(3, '0')}`;
    const models = [
      ...Array.from({ length: MAX_IDS_PER_REQUEST + 1 }, (_, index) => resident(id(index), 'stopped')),
      resident(id(0), 'stopped'),
    ];
    const armed = enterBulkSelection(initialBulkRemoval, landingScope);
    const selected = selectAllBulkSelection(armed, models);
    expect(selected.selected.size).toBe(MAX_IDS_PER_REQUEST + 1);
    expect([...selected.selected].slice(0, 3)).toEqual([id(0), id(1), id(2)]);
    expect([...selected.selected].at(-1)).toBe(id(MAX_IDS_PER_REQUEST));
  });

  it('a tree of seventy, the size the operator could not remove, is one selection', () => {
    const tree = [
      resident('my-projects', 'stopped'),
      ...Array.from({ length: 69 }, (_, index) =>
        resident(`kid-${index}`, 'stopped', { parent_id: 'my-projects', origin: 'tunel-spawned' })),
    ];
    const armed = enterBulkSelection(initialBulkRemoval, { kind: 'all' });
    expect(closureBlocker(tree, tree[0]!)).toBeUndefined();
    expect(toggleBulkSelection(armed, 'my-projects', tree).selected.size).toBe(70);
  });

  it('reconciles selected ids against the active scope and current eligibility after activity changes', () => {
    const first = resident('first', 'stopped');
    const second = resident('second', 'stopped');
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, landingScope), [first, second]);
    state = reconcileBulkSelection(state, [
      resident('first', 'running'),
      resident('second', 'stopped'),
      resident('same-id-other-workspace', 'stopped', { id: 'second', workspace_id: 'ws-b' }),
    ]);
    expect(state.selected).toEqual(new Set(['second']));
    expect(state.scope).toEqual(landingScope);
    expect(state.active).toBe(true);
  });

  it('drops selections when the route scope changes instead of moving an id into a new surface', () => {
    let state = toggleBulkSelection(
      enterBulkSelection(initialBulkRemoval, landingScope), 'same', [resident('same', 'stopped')],
    );
    state = reconcileBulkSelection(state, [resident('same', 'stopped', { parent_id: 'owner' })],
      { kind: 'children', parentId: 'owner' });
    expect(state.scope).toEqual({ kind: 'children', parentId: 'owner' });
    expect(state.selected).toEqual(new Set());
  });

  it('correlates acknowledgements to one bounded request and applies first in-scope outcomes in wire order', () => {
    const rows = [resident('one', 'stopped'), resident('two', 'stopped')];
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, landingScope), rows);
    state = confirmBulkSelection(state);
    const pending = beginBulkRequest(state, 'bulk-1');
    expect(pending.request).toEqual({ nonce: 'bulk-1', modelIds: ['one', 'two'], state: 'pending' });
    expect(settleBulkRequest(pending, 'stale', 'acknowledged', [
      { model_id: 'one', result: 'forgotten' },
    ])).toBe(pending);
    const settled = settleBulkRequest(pending, 'bulk-1', 'acknowledged', [
      { model_id: 'two', result: 'running' },
      { model_id: 'foreign', result: 'forgotten' },
      { model_id: 'two', result: 'forgotten' },
      { model_id: 'one', result: 'forgotten' },
    ]);
    expect([...settled.outcomes]).toEqual([['two', 'running'], ['one', 'forgotten']]);
    // `running` is a positively ineligible state-race result; no stale row
    // stays checked while the activity projection catches up.
    expect(settled.selected).toEqual(new Set());
    expect(settleBulkRequest(settled, 'bulk-1', 'acknowledged', [
      { model_id: 'two', result: 'forgotten' },
    ])).toBe(settled);
  });

  it('does not keep rows selected when the acknowledged state race made them ineligible', () => {
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, landingScope), [
      resident('became-running', 'stopped'), resident('has-children', 'stopped'),
    ]);
    state = beginBulkRequest(confirmBulkSelection(state), 'race-1');
    const settled = settleBulkRequest(state, 'race-1', 'acknowledged', [
      { model_id: 'became-running', result: 'running' },
      { model_id: 'has-children', result: 'has-children' },
    ]);
    expect(settled.selected).toEqual(new Set());
    expect([...settled.outcomes]).toEqual([
      ['became-running', 'running'], ['has-children', 'has-children'],
    ]);
    expect(selectAllBulkSelection(settled, [
      resident('became-running', 'stopped'), resident('has-children', 'stopped'),
    ]).selected).toEqual(new Set());
  });

  it('does not reselect an acknowledged success while its stale activity row remains visible', () => {
    const rows = [resident('forgotten', 'stopped'), resident('refused', 'stopped')];
    let state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, landingScope), rows);
    state = beginBulkRequest(confirmBulkSelection(state), 'success-1');
    const settled = settleBulkRequest(state, 'success-1', 'acknowledged', [
      { model_id: 'forgotten', result: 'forgotten' },
      { model_id: 'refused', result: 'in-use' },
    ]);
    expect(settled.selected).toEqual(new Set(['refused']));
    expect(selectAllBulkSelection(settled, rows).selected).toEqual(new Set(['refused']));
    expect(toggleBulkSelection(settled, 'forgotten', rows)).toBe(settled);
  });

  it('reopens a parent to selection after a later projection confirms its child is gone', () => {
    const parent = resident('parent', 'stopped');
    const child = resident('child', 'stopped', { parent_id: 'parent' });
    let state = enterBulkSelection(initialBulkRemoval, landingScope);
    state = toggleBulkSelection(state, parent.id, [parent]);
    state = beginBulkRequest(confirmBulkSelection(state), 'children-1');
    state = settleBulkRequest(state, 'children-1', 'acknowledged', [
      { model_id: 'parent', result: 'has-children' },
    ]);
    expect(state.selected).toEqual(new Set());
    const nextProjection = reconcileBulkSelection(state, [parent]);
    expect(nextProjection.outcomes.has('parent')).toBe(false);
    expect(selectAllBulkSelection(nextProjection, [parent]).selected).toEqual(new Set(['parent']));
    expect(child.parent_id).toBe(parent.id);
  });

  it('keeps unacknowledged bulk removals selected and marks the outcome unknown', () => {
    let withRequest = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, landingScope), [
        resident('one', 'stopped'), resident('two', 'stopped'),
      ]);
    withRequest = confirmBulkSelection(withRequest);
    withRequest = beginBulkRequest(withRequest, 'bulk-1');
    const next = settleBulkRequest(withRequest, 'bulk-1', 'unacknowledged');
    expect(next.request?.state).toBe('unacknowledged');
    expect(next.selected).toEqual(new Set(['one', 'two']));
    expect(toggleBulkSelection(next, 'one', [resident('one', 'stopped'), resident('two', 'stopped')]).selected)
      .toEqual(new Set(['two']));
    expect(selectAllBulkSelection(next, [resident('one', 'stopped'), resident('two', 'stopped')]).selected)
      .toEqual(new Set(['one', 'two']));
  });
});

// Operator, verbatim: "why 1 per workspace and not 1 for all as it was
// before?" The landing's one Edit covers every workspace at once.
describe('bulk-removal across all workspaces', () => {
  const allScope: BulkRemovalScope = { kind: 'all' };
  it('selects stopped top-level residents from every workspace, each with its terminal subtree', () => {
    const rows = [
      resident('a-stopped', 'stopped', { workspace_id: 'ws-a' }),
      resident('b-stopped', 'stopped', { workspace_id: 'ws-b' }),
      resident('b-running', 'running', { workspace_id: 'ws-b' }),
      resident('parent', 'stopped', { workspace_id: 'ws-c' }),
      resident('child', 'stopped', { workspace_id: 'ws-c', parent_id: 'parent', origin: 'tunel-spawned' }),
      resident('native', 'completed', { workspace_id: 'ws-a', execution_kind: 'native', origin: 'native' }),
    ];
    const state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, allScope), rows);
    expect(state.selected).toEqual(new Set(['a-stopped', 'b-stopped', 'parent', 'child']));
    // A descendant is never a unit of selection on the landing: it travels
    // with its root, and its own tap changes nothing.
    expect(toggleBulkSelection(state, 'child', rows)).toBe(state);
    expect(toggleBulkSelection(state, 'parent', rows).selected).toEqual(new Set(['a-stopped', 'b-stopped']));
  });

  it('selecting a root takes its whole terminal subtree and unselecting it clears the subtree', () => {
    const rows = [
      resident('root', 'stopped'),
      resident('kid', 'stopped', { parent_id: 'root', origin: 'tunel-spawned' }),
      resident('grandkid', 'stopped', { parent_id: 'kid', origin: 'tunel-spawned' }),
      resident('done', 'completed', { parent_id: 'root', origin: 'native', execution_kind: 'native', native_state: 'completed' }),
      resident('gone', 'detached', { parent_id: 'root', origin: 'native', execution_kind: 'native', native_state: 'detached' }),
      resident('halted', 'cancelled', { parent_id: 'kid', origin: 'native', execution_kind: 'native', native_state: 'cancelled' }),
      resident('broke', 'failed', { parent_id: 'root', origin: 'native', execution_kind: 'native', native_state: 'failed' }),
      resident('other-root', 'stopped'),
    ];
    expect(removalClosure(rows, 'root').map((row) => row.id))
      .toEqual(['root', 'kid', 'done', 'gone', 'broke', 'grandkid', 'halted']);
    expect(closureBlocker(rows, rows[0]!)).toBeUndefined();
    const armed = enterBulkSelection(initialBulkRemoval, allScope);
    const picked = toggleBulkSelection(armed, 'root', rows);
    expect(picked.selected).toEqual(new Set(['root', 'kid', 'grandkid', 'done', 'gone', 'halted', 'broke']));
    expect(toggleBulkSelection(picked, 'grandkid', rows)).toBe(picked);
    expect(toggleBulkSelection(picked, 'root', rows).selected).toEqual(new Set());
    // The request carries every exact id, never only the root.
    const sent = beginBulkRequest(confirmBulkSelection(picked), 'closure-1');
    expect(new Set(sent.request!.modelIds)).toEqual(picked.selected);
  });

  it('a live, held or unknown descendant blocks its root with a short reason and never truncates the subtree', () => {
    const blocked = (state: string, native = false, nativeState?: string) => {
      const rows = [
        resident('root', 'stopped'),
        resident('fine', 'stopped', { parent_id: 'root', origin: 'tunel-spawned' }),
        native
          ? resident('deep', state, { parent_id: 'fine', origin: 'native', execution_kind: 'native', native_state: nativeState ?? state })
          : resident('deep', state, { parent_id: 'fine', origin: 'tunel-spawned' }),
      ];
      const armed = enterBulkSelection(initialBulkRemoval, allScope);
      expect(toggleBulkSelection(armed, 'root', rows), `${state} must block`).toBe(armed);
      expect(selectAllBulkSelection(armed, rows).selected, `${state} must block Select all`).toEqual(new Set());
      return closureBlocker(rows, rows[0]!);
    };
    for (const state of ['starting', 'running', 'handing-off', 'reconfiguring']) {
      expect(blocked(state)).toMatch(/active/i);
    }
    for (const state of ['discovered', 'running', 'cancelling']) {
      expect(blocked(state, true)).toMatch(/active/i);
    }
    expect(blocked('handed-off')).toMatch(/keyboard/i);
    for (const state of ['unreachable', 'unknown', 'something-new']) {
      expect(blocked(state)).toMatch(/unknown/i);
    }
    expect(blocked('unknown', true)).toMatch(/unknown/i);
  });

  it('a subtree larger than one request is selectable whole, and orders deepest first', () => {
    const big = [
      resident('big', 'stopped'),
      ...Array.from({ length: MAX_IDS_PER_REQUEST }, (_, index) =>
        resident(`big-${index}`, 'stopped', { parent_id: 'big', origin: 'tunel-spawned' })),
      resident('grand', 'stopped', { parent_id: 'big-0', origin: 'tunel-spawned' }),
    ];
    const armed = enterBulkSelection(initialBulkRemoval, allScope);
    expect(closureBlocker(big, big[0]!)).toBeUndefined();
    const picked = toggleBulkSelection(armed, 'big', big);
    expect(picked.selected.size).toBe(big.length);
    expect(selectAllBulkSelection(armed, big).selected.size).toBe(big.length);
    const ordered = deepestFirst([...picked.selected], big);
    expect(ordered[0]).toBe('grand');
    expect(ordered.at(-1)).toBe('big');
    // Every descendant precedes its ancestor, so cutting the list anywhere
    // never puts a parent in an earlier batch than one of its children.
    const at = new Map(ordered.map((id, index) => [id, index]));
    for (const row of big) {
      if (row.parent_id !== undefined) expect(at.get(row.id)!).toBeLessThan(at.get(row.parent_id)!);
    }
    // Ties keep their given order, and an unknown id counts as top level.
    expect(deepestFirst(['x', 'big-2', 'y', 'big-1'], big)).toEqual(['big-2', 'big-1', 'x', 'y']);
  });

  it('a descendant that wakes up drops its whole subtree from the selection on reconcile', () => {
    const rows = [
      resident('root', 'stopped'),
      resident('kid', 'stopped', { parent_id: 'root', origin: 'tunel-spawned' }),
      resident('other', 'stopped'),
    ];
    const picked = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, allScope), rows);
    expect(picked.selected).toEqual(new Set(['root', 'kid', 'other']));
    const woke = reconcileBulkSelection(picked, [rows[0]!, { ...rows[1]!, state: 'running' }, rows[2]!]);
    expect(woke.selected).toEqual(new Set(['other']));
  });

  it('keeps an all-workspaces selection across an activity refresh and drops it when the scope changes', () => {
    const rows = [resident('a-stopped', 'stopped', { workspace_id: 'ws-a' }), resident('b-stopped', 'stopped', { workspace_id: 'ws-b' })];
    const state = selectAllBulkSelection(enterBulkSelection(initialBulkRemoval, allScope), rows);
    const same = reconcileBulkSelection(state, rows);
    expect(same.selected).toEqual(new Set(['a-stopped', 'b-stopped']));
    expect(same.scope).toEqual(allScope);
    const moved = reconcileBulkSelection(state, rows, childScope);
    expect(moved.selected.size).toBe(0);
  });
});
