import type { ConnEvent } from '../connection/conn.js';
import type { ListView, ModelRow } from '../views/types.js';
import { isLive } from './state.js';
import type { RemovalState, Transition } from './types.js';
import type { ActivityRow } from './types.js';
import { descendants } from './workspaces.js';
import { initialBulkRemoval, terminalDescendant } from './bulk-removal.js';
import { cancelTreeRemoval } from './tree-removal.js';
import { nativeRemovalTerminal, nativeTerminal } from './lifecycle-facts.js';

type Forget = NonNullable<ListView['forget']>;

/** Retirement requires terminal lifecycle evidence without probing process
 * liveness. Native retirement uses the child's lifecycle, never the independent
 * owner's liveness or process semantics. */
export function canRetireResident(row: ActivityRow, hasExtantDescendants: boolean): boolean {
  if (hasExtantDescendants) return false;
  if (row.execution_kind === 'independent') return row.state === 'stopped';
  if (row.execution_kind !== 'native') return false;
  const state = row.native_state ?? row.state;
  return nativeTerminal(state);
}

/** Unlike bulk retirement's stopped-only rule for independent residents, the
 * header can request removal of a top-level `handed-off` conversation whose
 * descendants are terminal. The server's `attached` or `maybe-in-use` result
 * remains authoritative. */
export function canRemoveConversation(row: ActivityRow, rows: readonly ActivityRow[]): boolean {
  if (!descendants(rows, row.id).every(terminalDescendant)) return false;
  if (row.execution_kind === 'independent') {
    // Independent children require a confirmed stop before removal. Top-level
    // conversations also allow `handed-off`, subject to the server's checks.
    return row.parent_id !== undefined
      ? row.state === 'stopped'
      : row.state === 'stopped' || row.state === 'handed-off';
  }
  if (row.execution_kind !== 'native' || row.parent_id === undefined) return false;
  const nativeState = row.native_state ?? row.state;
  return nativeRemovalTerminal(nativeState);
}

export const initialRemoval: RemovalState = {
  editing: false,
  confirming: null,
  forget: undefined,
  asks: new Map(),
  tree: initialBulkRemoval,
};

/** The transition clears confirmations and previous outcomes when changing edit mode so
 * feedback from the mode being left cannot appear in the new mode. */
export function toggleEdit(s: RemovalState): Transition<RemovalState> {
  return { state: { ...s, editing: !s.editing, confirming: null, forget: undefined,
    tree: initialBulkRemoval }, effects: [] };
}

/** The transition clears the previous outcome when changing confirmation targets so one
 * session's refusal cannot appear to answer another session's request. */
export function confirm(s: RemovalState, modelId: string | null): Transition<RemovalState> {
  // Retain a pending signed request's root to correlate its outcome with
  // this header if the confirmation sheet reopens.
  const keepTree = modelId !== null || s.tree.request?.state === 'pending';
  return { state: { ...s, confirming: modelId, forget: undefined,
    ...(keepTree ? {} : { tree: cancelTreeRemoval(s.tree).state }) }, effects: [] };
}

/** The shell supplies `alreadyPending` from `Conn.hasPendingForget` to keep
 * transport reads outside the pure model. Reopening a pending confirmation
 * must not send a duplicate irreversible request: the daemon can answer it
 * with `not-found` while the original removal succeeds.
 * Count requests from this device so `forgetEvent` can distinguish a first
 * `not-found` from a repeated request for an already removed session. */
export function requestForget(
  s: RemovalState, modelId: string, opts: { alreadyPending: boolean },
): Transition<RemovalState> {
  if (opts.alreadyPending) {
    return { state: { ...s, forget: { modelId, state: 'pending' } }, effects: [] };
  }
  const asks = new Map(s.asks);
  asks.set(modelId, (asks.get(modelId) ?? 0) + 1);
  return { state: { ...s, asks }, effects: [{ kind: 'send-forget', modelId }] };
}

/** Close the confirmation only on acknowledged success. A repeated
 * `not-found` is treated as an already completed removal: the earlier request
 * succeeded and the daemon is refusing the duplicate. A first `not-found`
 * is a refusal and leaves the sheet open. */
export function forgetEvent(s: RemovalState, e: Extract<ConnEvent, { kind: 'forget' }>): RemovalState {
  const repeat = (s.asks.get(e.modelId) ?? 0) > 1;
  const forget: Forget = { modelId: e.modelId, state: e.state, result: e.result, repeat };
  const alreadyGone = e.result === 'not-found' && repeat;
  if (e.state === 'acknowledged' && (e.result === 'forgotten' || alreadyGone)) {
    return { ...s, forget, confirming: null, editing: false };
  }
  return { ...s, forget };
}

/** Removal feedback remains until the activity map reflects the outcome.
 * Map updates, rather than a timer, prevent completed removals from remaining
 * as stale notices across navigation or while the app stays open. */
export function forgetOutcomeStillStands(f: Forget, models: ModelRow[]): boolean {
  const row = models.find((m) => m.id === f.modelId);
  // An absent row makes both success feedback and an earlier
  // `unacknowledged` outcome obsolete.
  if (!row) return false;
  // Clear liveness refusals after the resident stops. This includes
  // `unreachable`, which `isLive` treats as possibly running.
  // Keep `attached`, `in-use`, and `maybe-in-use`: the server returns these
  // for `handed-off` or `stopped` rows requiring transcript-use evidence.
  // Clearing them on liveness would erase them immediately. The uncertainty
  // in `maybe-in-use` concerns the terminal's session identity, not liveness.
  const aboutBeingUp = f.result === 'running' || f.result === 'starting'
    || f.result === 'handing-off' || f.result === 'unreachable';
  if (aboutBeingUp && !isLive(row.state)) return false;
  return true;
}

export function retireIfGone(s: RemovalState, models: ModelRow[]): RemovalState {
  if (s.forget && !forgetOutcomeStillStands(s.forget, models)) return { ...s, forget: undefined };
  return s;
}

/** Disarm irreversible controls on a live-to-non-live status change or
 * `heartbeat-lost`, so reconnecting requires a new confirmation. Preserve
 * `forget`: disconnecting does not invalidate the server's previous outcome. */
export function onLinkLost(s: RemovalState): Transition<RemovalState> {
  return { state: { ...s, editing: false, confirming: null,
    tree: cancelTreeRemoval(s.tree).state }, effects: [] };
}

/** Feedback belongs to one list visit. Clear it when opening a session or
 * the folder browser. */
export function retireFeedback(s: RemovalState): RemovalState {
  return { ...s, forget: undefined };
}
