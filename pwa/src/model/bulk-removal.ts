import type { ActivityRow } from './types.js';
import { descendants } from './workspaces.js';
import {
  independentClosureActive, nativeClosureActive, nativeClosureTerminal, nativeRemovalTerminal,
} from './lifecycle-facts.js';

/** The `all` scope selects across landing workspaces. The `children`
 * scope selects in a parent’s Spawned pane. */
export type BulkRemovalScope =
  | { readonly kind: 'all' }
  | { readonly kind: 'children'; readonly parentId: string };

export function sameBulkRemovalScope(a: BulkRemovalScope | undefined, b: BulkRemovalScope): boolean {
  if (!a || a.kind !== b.kind) return false;
  if (a.kind === 'all') return true;
  return a.parentId === (b as Extract<BulkRemovalScope, { kind: 'children' }>).parentId;
}

export type BulkRemovalRequestState = 'pending' | 'acknowledged' | 'unacknowledged';

export interface BulkRemovalState {
  readonly active: boolean;
  readonly scope?: BulkRemovalScope;
  readonly selected: ReadonlySet<string>;
  readonly confirming: boolean;
  readonly outcomes: ReadonlyMap<string, string>;
  /** Enumerate the tree through the finished-children API before
   * allowing confirmation. */
  readonly tree?: import('./tree-removal.js').TreeRemovalWalk;
  /** Hidden finished rows discovered by that complete walk. */
  readonly finishedCount?: number;
  /** Capture the nonce and ids at confirmation. Later selections retain
   * the request only while pending, without selecting its captured ids. */
  readonly request?: {
    readonly nonce: string;
    readonly modelIds: readonly string[];
    readonly state: BulkRemovalRequestState;
    /** The request retains signed roots after a lost link discards the walk so the
     * header can still display its root’s outcome. */
    readonly roots?: readonly string[];
  };
}

/** The request limit matches `proto::action::MAX_FORGET_MANY`, the number of ids that fit one signed
 * frame at the longest permitted id length. Bound requests, not selections:
 * `Conn.sendForgetMany` batches larger selections. */
export const MAX_IDS_PER_REQUEST = 400;

// These results mean the target is ineligible or absent. Results such
// as `attached`, `in-use` and `busy` instead leave it eligible for retry.
const INELIGIBLE_RESULTS = new Set([
  'starting', 'running', 'handing-off', 'unreachable', 'reconfiguring',
  'discovered', 'cancelling', 'unknown', 'has-children', 'not-found', 'stale',
]);

export function isBulkRemovalResultIneligible(
  result: string | undefined,
  requestState?: BulkRemovalRequestState,
): boolean {
  if (result === 'forgotten') return true;
  // An unacknowledged `unknown` means no answer arrived. An acknowledged
  // native `unknown` identifies an ineligible lifecycle state.
  if (result === 'unknown' && requestState === 'unacknowledged') return false;
  return result !== undefined && INELIGIBLE_RESULTS.has(result);
}

export const initialBulkRemoval: BulkRemovalState = {
  active: false, selected: new Set(), confirming: false, outcomes: new Map(),
};

/** The transition retains a pending landing request across landing selections so its
 * answer can settle and be reported after selection ends. Disable Remove
 * while it is pending. Drop settled requests. Spawned panes report only
 * in place and do not retain requests across selections. */
export function enterBulkSelection(
  state: BulkRemovalState, scope: BulkRemovalScope,
): BulkRemovalState {
  const pending = state.request?.state === 'pending' && isTopLevelScope(state.scope)
    && isTopLevelScope(scope) ? state.request : undefined;
  return {
    active: true, scope, selected: new Set(), confirming: false, outcomes: new Map(),
    ...(pending ? { request: pending } : {}),
  };
}

/** The transition keeps landing requests and outcomes after selection ends because
 * confirmation exits selection before the response arrives. Spawned panes
 * report only in selection and clear all state on exit. A later
 * `enterBulkSelection` drops a retained request after settlement. */
export function leaveBulkSelection(state: BulkRemovalState): BulkRemovalState {
  if (!isTopLevelScope(state.scope) || state.request === undefined) return initialBulkRemoval;
  return { ...initialBulkRemoval, scope: state.scope, outcomes: state.outcomes, request: state.request };
}

/** An independent descendant is terminal only when stopped. A native
 * descendant uses the terminal states in `nativeClosureTerminal`. */
export function terminalDescendant(row: ActivityRow): boolean {
  if (row.execution_kind === 'independent') return row.state === 'stopped';
  if (row.execution_kind !== 'native') return false;
  return nativeClosureTerminal(row.native_state);
}

/** Found Claude processes have no registry record to remove and
 * disappear when the process exits. Exclude them from selection, signed ids
 * and checks that could prevent owner removal. */
function removable(rows: readonly ActivityRow[]): readonly ActivityRow[] {
  return rows.some((row) => row.origin === 'found') ? rows.filter((row) => row.origin !== 'found') : rows;
}

/** The removal closure includes the root and every descendant, root first and breadth-first.
 * The server removes only signed ids in deepest-first order and refuses a
 * parent with remaining children, so a root-only request would fail. */
export function removalClosure(all: readonly ActivityRow[], rootId: string): ActivityRow[] {
  const rows = removable(all);
  const root = rows.find((row) => row.id === rootId);
  if (!root) return [];
  return [root, ...descendants(rows, rootId)];
}

/** The function reports the first descendant blocking a stopped root’s selection.
 * Do not trim the subtree to a removable subset. Size does not block a
 * selection because requests are batched. */
export function closureBlocker(
  all: readonly ActivityRow[], root: ActivityRow,
): string | undefined {
  const rows = removable(all);
  for (const descendant of descendants(rows, root.id)) {
    if (terminalDescendant(descendant)) continue;
    const native = descendant.execution_kind === 'native';
    const word = native ? descendant.native_state ?? '' : descendant.state;
    if (native ? nativeClosureActive(word) : independentClosureActive(word)) {
      return `${descendant.name} is still active`;
    }
    if (!native && word === 'handed-off') return `${descendant.name} is held at a keyboard`;
    return `${descendant.name} has an unknown status`;
  }
  return undefined;
}

/** Order ids deepest first, preserving input order for ties, so batches
 * never place an ancestor before its descendants. Missing rows count as
 * top-level ids. */
export function deepestFirst(ids: readonly string[], all: readonly ActivityRow[]): string[] {
  const parent = new Map(all.map((row) => [row.id, row.parent_id]));
  const depth = (id: string): number => {
    const seen = new Set<string>();
    let d = 0;
    for (let at = parent.get(id); at !== undefined && !seen.has(at); at = parent.get(at)) {
      seen.add(at);
      d += 1;
    }
    return d;
  };
  return ids.map((id, index) => ({ id, index, d: depth(id) }))
    .sort((a, b) => b.d - a.d || a.index - b.index)
    .map(({ id }) => id);
}

function rootOf(rows: readonly ActivityRow[], row: ActivityRow): ActivityRow | undefined {
  const seen = new Set<string>();
  let current: ActivityRow | undefined = row;
  while (current && current.parent_id !== undefined) {
    if (seen.has(current.id)) return undefined;
    seen.add(current.id);
    const parentId: string = current.parent_id;
    current = rows.find((candidate) => candidate.id === parentId);
  }
  return current;
}

function rootEligible(root: ActivityRow, scope: BulkRemovalScope, rows: readonly ActivityRow[]): boolean {
  return root.parent_id === undefined
    && scope.kind === 'all'
    && root.execution_kind === 'independent'
    && root.state === 'stopped'
    && descendants(rows, root.id).every(terminalDescendant);
}

/** On the landing, select only complete trees whose independent root
 * is stopped and whose descendants are terminal. The root is the selectable
 * unit. In Spawned panes, select only direct children with no descendants. */
export function isBulkRemovalEligible(
  row: ActivityRow, scope: BulkRemovalScope, all: readonly ActivityRow[],
): boolean {
  if (row.origin === 'found') return false;
  const rows = removable(all);
  if (scope.kind === 'all') {
    const root = rootOf(rows, row);
    return root !== undefined && rootEligible(root, scope, rows);
  }

  if ((row.finished_children ?? 0) !== 0 || descendants(rows, row.id).length !== 0) return false;
  if (row.parent_id !== scope.parentId) return false;
  if (row.execution_kind === 'independent') return row.state === 'stopped';
  if (row.execution_kind !== 'native') return false;
  const nativeState = row.native_state ?? row.state;
  return nativeRemovalTerminal(nativeState);
}

function eligibleIds(state: BulkRemovalState, rows: readonly ActivityRow[]): Set<string> {
  if (!state.active || !state.scope) return new Set();
  return new Set(rows.filter((row) => isBulkRemovalEligible(row, state.scope!, rows)
    && !isBulkRemovalResultIneligible(state.outcomes.get(row.id), state.request?.state)).map((row) => row.id));
}

const isTopLevelScope = (scope: BulkRemovalScope | undefined): boolean =>
  scope?.kind === 'all';

/** A landing tap changes the entire tree. Descendants cannot be
 * selected independently there. */
function unitOf(state: BulkRemovalState, modelId: string, rows: readonly ActivityRow[]): string[] | undefined {
  if (!isTopLevelScope(state.scope)) return eligibleIds(state, rows).has(modelId) ? [modelId] : undefined;
  const root = rows.find((row) => row.id === modelId);
  if (!root || root.parent_id !== undefined) return undefined;
  const closure = removalClosure(rows, modelId);
  const eligible = eligibleIds(state, rows);
  return closure.every((row) => eligible.has(row.id)) ? closure.map((row) => row.id) : undefined;
}

export function toggleBulkSelection(
  state: BulkRemovalState, modelId: string, all: readonly ActivityRow[],
): BulkRemovalState {
  const rows = removable(all);
  const unit = unitOf(state, modelId, rows);
  if (!unit) return state;
  const selected = new Set(state.selected);
  if (selected.has(modelId)) {
    for (const id of unit) selected.delete(id);
  } else {
    for (const id of unit) selected.add(id);
  }
  return { ...state, selected, confirming: false };
}

/** Select complete eligible trees in activity order on the landing.
 * Exclude an entire tree if any part is ineligible. */
export function selectAllBulkSelection(
  state: BulkRemovalState, all: readonly ActivityRow[],
): BulkRemovalState {
  const rows = removable(all);
  if (!isTopLevelScope(state.scope)) {
    return { ...state, selected: eligibleIds(state, rows), confirming: false };
  }
  if (!state.active) return state;
  // Index ancestry once to avoid cubic work from recomputing every row’s
  // eligibility for every root.
  const children = new Map<string, ActivityRow[]>();
  const roots: ActivityRow[] = [];
  for (const row of rows) {
    const parent = row.parent_id;
    if (parent === undefined) roots.push(row);
    else {
      const group = children.get(parent) ?? [];
      group.push(row);
      children.set(parent, group);
    }
  }
  const selected = new Set<string>();
  for (const root of roots) {
    if (selected.has(root.id) || root.execution_kind !== 'independent' || root.state !== 'stopped') continue;
    const unit = [root];
    const seen = new Set([root.id]);
    let eligible = true;
    for (let index = 0; index < unit.length; index += 1) {
      const row = unit[index]!;
      if ((index > 0 && !terminalDescendant(row))
        || isBulkRemovalResultIneligible(state.outcomes.get(row.id), state.request?.state)) {
        eligible = false;
        break;
      }
      for (const child of children.get(row.id) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        unit.push(child);
      }
    }
    if (eligible) for (const row of unit) selected.add(row.id);
  }
  return { ...state, selected, confirming: false };
}

/** The transition retains ids only while they remain eligible on the same surface.
 * A route change must not transfer selection to a same-id row elsewhere. */
export function reconcileBulkSelection(
  state: BulkRemovalState, all: readonly ActivityRow[], scope: BulkRemovalScope | undefined = state.scope,
): BulkRemovalState {
  const rows = removable(all);
  if (!state.active || !scope) return state;
  const sameScope = sameBulkRemovalScope(state.scope, scope);
  const selected = sameScope
    ? new Set([...state.selected].filter((id) => {
        const row = rows.find((candidate) => candidate.id === id);
        return row !== undefined && isBulkRemovalEligible(row, scope, rows)
          && !isBulkRemovalResultIneligible(state.outcomes.get(id), state.request?.state);
      }))
    : new Set<string>();
  // New activity can supersede a transient refusal, such as when
  // removing a child makes its parent eligible again.
  const outcomes = new Map([...state.outcomes].filter(([id, result]) => {
    if (!INELIGIBLE_RESULTS.has(result)) return true;
    const row = rows.find((candidate) => candidate.id === id);
    return row === undefined || !isBulkRemovalEligible(row, scope, rows);
  }));
  if (isTopLevelScope(scope)) {
    // Do not expand a destructive selection on refresh or retain a
    // checked root whose newly visible tree is only partly selected.
    for (const id of [...selected]) {
      const row = rows.find((candidate) => candidate.id === id)!;
      const root = rootOf(rows, row);
      const closure = root ? removalClosure(rows, root.id) : [];
      if (!root || !selected.has(root.id) || closure.some((member) => !selected.has(member.id))) {
        for (const member of closure) selected.delete(member.id);
        selected.delete(id);
      }
    }
  }
  const unchanged = selected.size === state.selected.size && [...selected].every((id) => state.selected.has(id));
  return { ...state, scope, selected, outcomes, confirming: sameScope && unchanged && state.confirming };
}

export function confirmBulkSelection(state: BulkRemovalState): BulkRemovalState {
  if (!state.active || state.selected.size === 0) return state;
  return { ...state, confirming: true };
}

export function cancelBulkConfirmation(state: BulkRemovalState): BulkRemovalState {
  return state.confirming ? { ...state, confirming: false } : state;
}

/** Capture ordered, deduplicated ids at confirmation so later selection
 * changes cannot alter the pending request. */
export function beginBulkRequest(state: BulkRemovalState, nonce: string): BulkRemovalState {
  if (!state.active || !state.confirming || state.selected.size === 0 || nonce === '') return state;
  const modelIds = [...state.selected];
  const roots = state.tree?.roots;
  return {
    ...state, confirming: false, outcomes: new Map(),
    request: { nonce, modelIds, state: 'pending', ...(roots ? { roots } : {}) },
  };
}

/** Settle only the matching pending nonce, even after selection closes.
 * Clear captured ids on `forgotten` or an ineligibility result. Retain other
 * refusals and unanswered ids for retry. For duplicate result ids, keep the
 * first in wire order and ignore ids outside the request. */
export function settleBulkRequest(
  state: BulkRemovalState,
  nonce: string,
  requestState: 'acknowledged' | 'unacknowledged',
  results: readonly { readonly model_id: string; readonly result: string }[] = [],
): BulkRemovalState {
  const request = state.request;
  // Do not require `active`: confirmation exits selection before
  // its retained request receives an answer.
  if (!request || request.nonce !== nonce || request.state !== 'pending') return state;
  const selected = new Set(state.selected);
  const outcomes = new Map<string, string>();
  if (requestState === 'unacknowledged') {
    for (const id of request.modelIds) outcomes.set(id, 'unknown');
  } else {
    const requested = new Set(request.modelIds);
    for (const { model_id, result } of results) {
      if (!requested.has(model_id) || outcomes.has(model_id)) continue;
      outcomes.set(model_id, result);
      if (result === 'forgotten' || INELIGIBLE_RESULTS.has(result)) selected.delete(model_id);
    }
  }
  return {
    ...state, selected, outcomes,
    request: { ...request, state: requestState },
    confirming: false,
  };
}

/** The transition applies each outcome independently. Clear only explicit `forgotten`
 * ids in the selected set. Retain refused, unknown and unreturned selections
 * so the operator can inspect and retry those residents. */
export function settleBulkSelection(
  state: BulkRemovalState,
  results: readonly { readonly model_id: string; readonly result: string }[],
): BulkRemovalState {
  if (!state.active) return state;
  const outcomes = new Map<string, string>();
  const selected = new Set(state.selected);
  for (const result of results) {
    if (!state.selected.has(result.model_id)) continue;
    outcomes.set(result.model_id, result.result);
    if (result.result === 'forgotten') selected.delete(result.model_id);
  }
  return { ...state, outcomes, selected, confirming: false };
}
