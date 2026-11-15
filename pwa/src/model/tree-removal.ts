import type { BulkRemovalState } from './bulk-removal.js';
import { deepestFirst, removalClosure, terminalDescendant } from './bulk-removal.js';
import type { FinishedState } from './finished.js';
import { topLevelId } from './finished.js';
import type { ActivityRow, Effect } from './types.js';

export interface TreeRemovalParent {
  readonly parentId: string;
  readonly topId: string;
}

export interface TreeRemovalWalk {
  readonly roots: readonly string[];
  readonly pending: readonly TreeRemovalParent[];
  readonly visited: ReadonlySet<string>;
  readonly discovered: ReadonlySet<string>;
  readonly generations: ReadonlyMap<string, string>;
  readonly blocked: boolean;
}

export interface TreeRemovalChange {
  readonly state: BulkRemovalState;
  readonly effects: readonly Effect[];
}

export type TreeRootEligible = (
  root: ActivityRow, rows: readonly ActivityRow[],
) => boolean;

const listEffect = (parent: TreeRemovalParent, after?: string): Effect => ({
  kind: 'send-finished-list', parentId: parent.parentId, topId: parent.topId,
  ...(after !== undefined ? { after } : {}),
});

function candidates(rows: readonly ActivityRow[], selected: ReadonlySet<string>): TreeRemovalParent[] {
  return rows.filter((row) => selected.has(row.id) && (row.finished_children ?? 0) > 0)
    .map((row) => ({ parentId: row.id, topId: topLevelId(rows, row.id) ?? row.id }));
}

export function needsTreeRemoval(rows: readonly ActivityRow[], rootId: string): boolean {
  const root = rows.find((row) => row.id === rootId);
  return root !== undefined
    && ((root.finished_children ?? 0) > 0 || rows.some((row) => row.parent_id === rootId));
}

export function beginTreeRemoval(
  state: BulkRemovalState, roots: readonly string[], rows: readonly ActivityRow[],
): TreeRemovalChange {
  if (state.request?.state === 'pending' || roots.length === 0) return { state, effects: [] };
  const selected = new Set(state.selected);
  const pending = candidates(rows, selected);
  const tree: TreeRemovalWalk = {
    roots: [...roots], pending, visited: new Set(), discovered: new Set(),
    generations: new Map(), blocked: false,
  };
  if (pending.length === 0) {
    return { state: { ...state, confirming: true, finishedCount: 0, tree }, effects: [] };
  }
  return {
    state: { ...state, confirming: false, finishedCount: undefined, tree },
    effects: [listEffect(pending[0]!)],
  };
}

/** Rechecks the authority that existed before a list answer. Newly fetched
 * descendants are deliberately not compared with `selected` here: the
 * answer transition is what admits them. */
export function treeRemovalRootsStillEligible(
  state: BulkRemovalState, rows: readonly ActivityRow[], rootEligible: TreeRootEligible,
): boolean {
  const tree = state.tree;
  if (!tree || tree.roots.length === 0) return false;
  return tree.roots.every((rootId) => {
    const root = rows.find((row) => row.id === rootId);
    return state.selected.has(rootId) && root !== undefined && rootEligible(root, rows);
  });
}

/** Revalidates the complete known tree. A root or member disappearing, a
 * root changing state, or a newly visible member outside the frozen
 * selection withdraws the unsigned walk/confirmation. */
export function revalidateTreeRemoval(
  state: BulkRemovalState, rows: readonly ActivityRow[], rootEligible: TreeRootEligible,
): TreeRemovalChange {
  const tree = state.tree;
  if (!tree) return { state, effects: [] };
  // Projection changes can be the operation's own descendants disappearing
  // before its answer. Once signed, the captured request and tree root are
  // the correlation authority; only unsigned walks and confirmations may be
  // withdrawn by a newer map.
  if (state.request?.state === 'pending') return { state, effects: [] };
  if (!treeRemovalRootsStillEligible(state, rows, rootEligible)) return cancelTreeRemoval(state);
  const expected = new Set<string>();
  for (const rootId of tree.roots) {
    for (const row of removalClosure(rows, rootId)) expected.add(row.id);
  }
  const collecting = new Set(tree.pending.map((entry) => entry.parentId));
  const complete = [...state.selected].every((id) => expected.has(id))
    && [...expected].every((id) => {
      if (state.selected.has(id)) return true;
      const row = rows.find((candidate) => candidate.id === id);
      return row !== undefined && row.parent_id !== undefined
        && collecting.has(row.parent_id) && terminalDescendant(row);
    });
  return complete ? { state, effects: [] } : cancelTreeRemoval(state);
}

/** The final authority check immediately before signing. Returning no ids is
 * a withdrawal, never a descendant-only request. */
export function prepareTreeRemovalSend(
  state: BulkRemovalState, rows: readonly ActivityRow[], rootEligible: TreeRootEligible,
): { readonly state: BulkRemovalState; readonly modelIds: readonly string[] } {
  const checked = revalidateTreeRemoval(state, rows, rootEligible).state;
  if (!checked.tree || !checked.confirming || checked.request?.state === 'pending') {
    return { state: checked, modelIds: [] };
  }
  return { state: checked, modelIds: deepestFirst([...checked.selected], rows) };
}

export function advanceTreeRemoval(
  state: BulkRemovalState, finished: FinishedState, rows: readonly ActivityRow[],
): TreeRemovalChange {
  const tree = state.tree;
  const current = tree?.pending[0];
  if (!tree || !current) return { state, effects: [] };
  const walk = finished.walks.get(current.parentId);
  if (!walk || walk.phase === 'idle') return { state, effects: [] };
  if (walk.phase === 'walking') {
    return walk.next === undefined ? { state, effects: [] }
      : { state, effects: [listEffect(current, walk.next)] };
  }

  const generation = walk.generation ?? finished.generations.get(current.topId);
  if (generation === undefined) return cancelTreeRemoval(state);
  const known = tree.generations.get(current.topId);
  if (known !== undefined && known !== generation) return cancelTreeRemoval(state);

  const visited = new Set(tree.visited).add(current.parentId);
  const discovered = new Set(tree.discovered);
  const selected = new Set(state.selected);
  let blocked = tree.blocked;
  const nextParents: TreeRemovalParent[] = [];
  for (const row of walk.rows) {
    discovered.add(row.id);
    selected.add(row.id);
    if (!terminalDescendant(row)) blocked = true;
    if ((row.finished_children ?? 0) > 0 && !visited.has(row.id)) {
      nextParents.push({ parentId: row.id, topId: current.topId });
    }
  }
  const generations = new Map(tree.generations).set(current.topId, generation);
  const pending = [...tree.pending.slice(1), ...nextParents]
    .filter((entry, index, all) => !visited.has(entry.parentId)
      && all.findIndex((candidate) => candidate.parentId === entry.parentId) === index);
  const nextTree: TreeRemovalWalk = {
    roots: tree.roots, pending, visited, discovered, generations, blocked,
  };
  if (pending.length > 0) {
    return {
      state: { ...state, selected, tree: nextTree },
      effects: [listEffect(pending[0]!)],
    };
  }
  if (blocked || [...selected].some((id) => {
    const row = rows.find((candidate) => candidate.id === id) ?? finished.rows.get(id);
    return row !== undefined && !tree.roots.includes(id) && !terminalDescendant(row);
  })) return cancelTreeRemoval({ ...state, selected, tree: nextTree });
  return {
    state: { ...state, selected, tree: nextTree, confirming: true,
      finishedCount: discovered.size },
    effects: [],
  };
}

export function cancelTreeRemoval(state: BulkRemovalState): TreeRemovalChange {
  if (!state.tree && !state.confirming && state.finishedCount === undefined) {
    return { state, effects: [] };
  }
  return {
    state: { ...state, tree: undefined, confirming: false, finishedCount: undefined },
    effects: [],
  };
}

export function generationStillValid(
  state: BulkRemovalState, topId: string, generation: string,
): BulkRemovalState {
  // A signed operation is fenced by its captured ids and nonce. Its own
  // retirements can publish a new (or now absent) finished generation before
  // the acknowledgement that reports the root outcome; preserve correlation
  // until that answer. Unsigned walks and confirmations still withdraw below.
  if (state.request?.state === 'pending') return state;
  const expected = state.tree?.generations.get(topId);
  if (expected === undefined || expected === generation) return state;
  return cancelTreeRemoval(state).state;
}
