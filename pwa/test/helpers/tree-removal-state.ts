// Prepared states for the header's tree removal: a root and its finished
// native child, the removal signed and still pending. Shared by the
// composition tests in `model/app-model.test.ts` and the ordering pilot in
// `model/tree-removal-orderings.test.ts`.
import { initialState } from '../../src/model/app-model.js';
import { beginBulkRequest } from '../../src/model/bulk-removal.js';
import type { ActivityRow, AppState } from '../../src/model/types.js';

export function bulkResident(id: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, name: id, state: 'stopped', last_activity: 1, harness: 'claude-code',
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

export function headerTreeRequest(resultNonce = 'header-1'): AppState {
  const root = bulkResident('root');
  const child = bulkResident('child', { parent_id: root.id, execution_kind: 'native',
    origin: 'native', native_state: 'completed' });
  const tree = beginBulkRequest({ ...initialState.removal.tree, active: true,
    scope: { kind: 'all' }, selected: new Set([root.id, child.id]), confirming: true,
    tree: { roots: [root.id], pending: [], visited: new Set([root.id]),
      discovered: new Set([child.id]), generations: new Map([[root.id, 'g1']]), blocked: false },
    finishedCount: 1 }, resultNonce);
  return { ...initialState, activity: { ...initialState.activity, models: [root, child] },
    removal: { ...initialState.removal, editing: true, confirming: root.id, tree },
    pendingHeaderRemovalIds: new Map([[resultNonce, [root.id, child.id]]]) };
}

/** `headerTreeRequest(nonce)` plus a third resident `other` whose removal
 *  confirmation is the open sheet. */
export function headerTreeRequestWithOtherSheet(resultNonce = 'header-1'): AppState {
  const state = headerTreeRequest(resultNonce);
  return { ...state,
    activity: { ...state.activity, models: [...state.activity.models, bulkResident('other')] },
    removal: { ...state.removal, confirming: 'other' } };
}
