import type { ActivityRow } from './types.js';
import { descendants } from './workspaces.js';
import {
  independentClosureActive, nativeClosureActive, nativeClosureTerminal, nativeRemovalTerminal,
} from './lifecycle-facts.js';

/** Which surface a selection belongs to. `all` is the landing's one Edit over
 *  every workspace at once, and `children` is a parent's Spawned pane. */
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
  /** A destructive tree intent is walked through the finished-children API
   * before this reducer is allowed to confirm it. */
  readonly tree?: import('./tree-removal.js').TreeRemovalWalk;
  /** Hidden finished rows discovered by that complete walk. */
  readonly finishedCount?: number;
  /** One outstanding ask is fenced by its nonce and the ids captured when
   *  the confirmation was committed. A later selection inherits it only
   *  while it is still pending, and never its ids as a selection. */
  readonly request?: {
    readonly nonce: string;
    readonly modelIds: readonly string[];
    readonly state: BulkRemovalRequestState;
    /** The walk's roots when the request was signed. The walk can be
     *  dropped before the answer arrives (a lost link withdraws it), and the
     *  header's outcome is still read for its root. */
    readonly roots?: readonly string[];
  };
}

/** Mirrors `proto::action::MAX_FORGET_MANY`, which is as many ids as one
 *  signed frame can carry at the longest id the tunnel allows. It bounds one
 *  *request*, never a selection: the connection sends a larger selection as
 *  several requests (`Conn.sendForgetMany`). */
export const MAX_IDS_PER_REQUEST = 400;

// These are the control-plane's current refusal words that positively say a
// target is no longer eligible (or has no record) rather than merely still
// eligible-but-unremovable, such as `attached`, `in-use`, or `busy`.
const INELIGIBLE_RESULTS = new Set([
  'starting', 'running', 'handing-off', 'unreachable', 'reconfiguring',
  'discovered', 'cancelling', 'unknown', 'has-children', 'not-found', 'stale',
]);

export function isBulkRemovalResultIneligible(
  result: string | undefined,
  requestState?: BulkRemovalRequestState,
): boolean {
  if (result === 'forgotten') return true;
  // `unknown` from a timed-out request describes this device's lack of an
  // answer, not a server state; an acknowledged native `unknown` is a real
  // ineligibility result.
  if (result === 'unknown' && requestState === 'unacknowledged') return false;
  return result !== undefined && INELIGIBLE_RESULTS.has(result);
}

export const initialBulkRemoval: BulkRemovalState = {
  active: false, selected: new Set(), confirming: false, outcomes: new Map(),
};

/** Starts a selection on `scope`. A landing request still waiting
 *  for its answer is carried in, so the answer still settles it and its
 *  outcome is reported once this selection ends; while it waits, the toolbar
 *  holds Remove back as it does for any outstanding ask. A settled request is
 *  not carried, and a Spawned pane, which reports only in place, never takes
 *  one. */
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

/** Ends the selection. A landing selection keeps the request it
 *  sent and whatever came back, because confirming a removal leaves the
 *  selection at once and its outcome is still to be reported there. A
 *  Spawned pane reports in place while it is selecting, so leaving it keeps
 *  nothing. `enterBulkSelection` clears a kept request once it has settled. */
export function leaveBulkSelection(state: BulkRemovalState): BulkRemovalState {
  if (!isTopLevelScope(state.scope) || state.request === undefined) return initialBulkRemoval;
  return { ...initialBulkRemoval, scope: state.scope, outcomes: state.outcomes, request: state.request };
}

/** Whether a row, as a descendant, is safely over: stopped for an
 *  independent resident, a terminal native state for a native one. */
export function terminalDescendant(row: ActivityRow): boolean {
  if (row.execution_kind === 'independent') return row.state === 'stopped';
  if (row.execution_kind !== 'native') return false;
  return nativeClosureTerminal(row.native_state);
}

/** The rows a removal can ever name. A found Claude Code has no record to
 *  remove — it is a process seen running inside its owner, and it goes when
 *  the process does — so it is never selected, never sent, and never stands
 *  in the way of its owner's removal. Every entry point below reads the
 *  projection through this. */
function removable(rows: readonly ActivityRow[]): readonly ActivityRow[] {
  return rows.some((row) => row.origin === 'found') ? rows.filter((row) => row.origin !== 'found') : rows;
}

/** The exact ids one landing selection of `rootId` would send: the root
 *  first, then every descendant, breadth-first. A removal is of the whole
 *  tree or of nothing — the server retires the signed ids deepest first and
 *  refuses a parent whose child was left out, so sending a root alone would
 *  only ever be refused. */
export function removalClosure(all: readonly ActivityRow[], rootId: string): ActivityRow[] {
  const rows = removable(all);
  const root = rows.find((row) => row.id === rootId);
  if (!root) return [];
  return [root, ...descendants(rows, rootId)];
}

/** Why a stopped root cannot be selected on the landing, in a short sentence
 *  for the disabled box beside it — or `undefined` where it can. The first
 *  blocker found is the one reported; the subtree is never trimmed to find
 *  a removable part. There is no size blocker: a removal of any size is sent
 *  in batches. */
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

/** `ids` reordered deepest first, ties kept in their given order, so that
 *  when a removal is cut into batches every descendant goes in a batch no
 *  later than its ancestor's. An id with no row counts as top level. */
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

/** The top-level root a landing-scope row removes with — itself, or the
 *  ancestor at the top of its parent chain. */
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

/** Whether a row may be in a selection on `scope`. On the landing a
 *  row qualifies as part of a removable tree: a stopped top-level root whose
 *  every descendant is over, or a descendant of such a root (it travels with
 *  it). Only the root is a unit of choice — see `toggleBulkSelection`. The
 *  Spawned pane keeps its own rule: an immediate child with nothing below. */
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

/** The ids one tap on `modelId` moves: on the landing, its whole tree —
 *  and nothing at all for a descendant, which is not a unit of choice. */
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

/** Everything currently eligible, in activity order. On the landing that is
 *  tree by tree: a tree with any part that cannot go is left out whole. */
export function selectAllBulkSelection(
  state: BulkRemovalState, all: readonly ActivityRow[],
): BulkRemovalState {
  const rows = removable(all);
  if (!isTopLevelScope(state.scope)) {
    return { ...state, selected: eligibleIds(state, rows), confirming: false };
  }
  if (!state.active) return state;
  // Index ancestry once. Recomputing every row's eligibility for each root
  // makes a large landing cubic.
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

/** Keeps a keyed selection only while each id still belongs to this exact
 *  surface and remains eligible in the latest activity projection. When
 *  routing changes, no same-id row is allowed to inherit the old selection. */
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
  // A later authoritative activity projection may show that a transient
  // refusal is now eligible again (for example, a parent after its child was
  // removed). Let that newer projection supersede the old result.
  const outcomes = new Map([...state.outcomes].filter(([id, result]) => {
    if (!INELIGIBLE_RESULTS.has(result)) return true;
    const row = rows.find((candidate) => candidate.id === id);
    return row === undefined || !isBulkRemovalEligible(row, scope, rows);
  }));
  if (isTopLevelScope(scope)) {
    // A refresh must not silently expand the destructive selection, nor
    // leave a checked root sending only part of its newly visible tree.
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

/** Returns from the plural confirmation to the same selection unchanged. */
export function cancelBulkConfirmation(state: BulkRemovalState): BulkRemovalState {
  return state.confirming ? { ...state, confirming: false } : state;
}

/** Freezes the current ordered, deduplicated selection into the one request
 *  the server will answer. Empty or unconfirmed selections cannot be sent. */
export function beginBulkRequest(state: BulkRemovalState, nonce: string): BulkRemovalState {
  if (!state.active || !state.confirming || state.selected.size === 0 || nonce === '') return state;
  const modelIds = [...state.selected];
  const roots = state.tree?.roots;
  return {
    ...state, confirming: false, outcomes: new Map(),
    request: { nonce, modelIds, state: 'pending', ...(roots ? { roots } : {}) },
  };
}

/** Acknowledgement and timeout both settle only the exact still-pending
 *  nonce, whether or not the selection is still open. Refusals and silence
 *  remain selected while it is; only the server's explicit
 *  `forgotten` word clears a captured id. Duplicate/foreign result ids are
 *  ignored, retaining the first result in wire order. */
export function settleBulkRequest(
  state: BulkRemovalState,
  nonce: string,
  requestState: 'acknowledged' | 'unacknowledged',
  results: readonly { readonly model_id: string; readonly result: string }[] = [],
): BulkRemovalState {
  const request = state.request;
  // Not fenced on `active`: confirming leaves the selection before the
  // answer arrives, and the request it kept is what the answer settles.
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

/** Applies the correlated acknowledgement without turning a partial outcome
 *  into an all-or-nothing batch. Only explicit `forgotten` results remove a
 *  selection; refused, unknown, and unreturned ids remain selected so the
 *  operator can see and retry those specific residents. */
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
