import type { ConnEvent } from '../conn.js';
import type { ListView, ModelRow } from '../views/types.js';
import { isLive } from '../state.js';
import type { RemovalState, Transition } from './types.js';
import type { ActivityRow } from './types.js';
import { descendants } from './workspaces.js';
import { initialBulkRemoval, terminalDescendant } from './bulk-removal.js';
import { cancelTreeRemoval } from './tree-removal.js';
import { nativeRemovalTerminal, nativeTerminal } from './lifecycle-facts.js';

type Forget = NonNullable<ListView['forget']>;

/** Whether the authoritative row is a terminal record the control plane can
 *  retire without asserting liveness. Native rows use their own lifecycle and
 *  never inherit the independent owner's liveness or process semantics. */
export function canRetireResident(row: ActivityRow, hasExtantDescendants: boolean): boolean {
  if (hasExtantDescendants) return false;
  if (row.execution_kind === 'independent') return row.state === 'stopped';
  if (row.execution_kind !== 'native') return false;
  const state = row.native_state ?? row.state;
  return nativeTerminal(state);
}

/** Whether the conversation header may offer the existing single-resident
 *  forget flow. This deliberately differs from `canRetireResident`, which is
 *  the stricter stopped-only rule for bulk retirement: an independent,
 *  top-level leaf handed to a terminal remains individually askable, and the
 *  signed server outcome (`attached`/`maybe-in-use`) stays authoritative. */
export function canRemoveConversation(row: ActivityRow, rows: readonly ActivityRow[]): boolean {
  if (!descendants(rows, row.id).every(terminalDescendant)) return false;
  if (row.execution_kind === 'independent') {
    // A direct child can be removed only after positively stopping it. The
    // top-level conversation keeps its established stopped/handed-off path.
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

/** Arms or disarms the one destructive control in the list. Closes whatever
 *  confirmation is open and drops the last outcome shown — both belong to
 *  the mode being left, not the one being entered. */
export function toggleEdit(s: RemovalState): Transition<RemovalState> {
  return { state: { ...s, editing: !s.editing, confirming: null, forget: undefined,
    tree: initialBulkRemoval }, effects: [] };
}

/** Opens the sheet for `modelId`, or closes whatever is open when passed
 *  `null`. Drops the last outcome shown: a second session asked about while
 *  the first one's refusal is still on screen must not inherit it — it
 *  would read as this one's answer. */
export function confirm(s: RemovalState, modelId: string | null): Transition<RemovalState> {
  // A signed tree removal still out keeps its walked root: that root is how
  // its answer is read as this header's outcome when the sheet is reopened.
  const keepTree = modelId !== null || s.tree.request?.state === 'pending';
  return { state: { ...s, confirming: modelId, forget: undefined,
    ...(keepTree ? {} : { tree: cancelTreeRemoval(s.tree).state }) }, effects: [] };
}

/** Commits a forget, or reports the one already out.
 *
 *  `conn.hasPendingForget(modelId)` cannot be called from here — it reads
 *  authority `Conn` alone owns — so the composition point makes that call
 *  and hands back the answer as `alreadyPending`. With it true this returns
 *  a pending status and **no effect**: reopening a closed confirmation must
 *  not issue a second irreversible request, since a duplicate ask is not
 *  silently dropped by the daemon, it comes back `not-found` for a session
 *  that is actually being removed.
 *
 *  Otherwise it records this device having asked — `asks` is what lets
 *  `forgetEvent` tell a first `not-found` (there was never anything here)
 *  from a repeat (it is already gone, the earlier ask took) — and emits the
 *  effect that puts the request on the wire. */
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

/** What a `forget` event means: the outcome recorded for the sheet that
 *  asked, and — only on an authoritative success — the mode put away.
 *
 *  `repeat` says whether this device had already asked before the ask this
 *  outcome answers. It changes what one word means: a `not-found` on a
 *  first ask is "there was never anything here", while on a second it is
 *  "it is already gone" — the earlier ask took, and the daemon is refusing
 *  the duplicate rather than the removal. Only a *repeated* `not-found`
 *  therefore closes the confirmation the same way `forgotten` does; a first
 *  one is a refusal like any other and leaves the sheet up. */
export function forgetEvent(s: RemovalState, e: Extract<ConnEvent, { kind: 'forget' }>): RemovalState {
  const repeat = (s.asks.get(e.modelId) ?? 0) > 1;
  const forget: Forget = { modelId: e.modelId, state: e.state, result: e.result, repeat };
  const alreadyGone = e.result === 'not-found' && repeat;
  if (e.state === 'acknowledged' && (e.result === 'forgotten' || alreadyGone)) {
    return { ...s, forget, confirming: null, editing: false };
  }
  return { ...s, forget };
}

/** Whether a removal outcome still says something true about the list it is
 *  sitting over.
 *
 *  It has to be retired by something, or it is pinned there: "Removed. iota is
 *  gone from the server" survives navigating into a session and back out, and
 *  an app simply left open keeps it forever. A line that reads as news about
 *  something that just happened, over a list where it happened ten minutes
 *  ago, is the same defect as a notice that never arrives — the user cannot
 *  tell which of the two they are looking at.
 *
 *  Retired by the list catching up rather than by a timer, so the rule is
 *  causal and can be tested without waiting: the outcome exists to cover the
 *  gap between the server answering and the next activity map arriving, and it
 *  is precisely that map's arrival that closes the gap.
 */
export function forgetOutcomeStillStands(f: Forget, models: ModelRow[]): boolean {
  const row = models.find((m) => m.id === f.modelId);
  // The session is not on the list any more, so the list itself is now saying
  // what this line was saying. That covers the success it was written for and
  // an `unacknowledged` that turns out to have worked after all — which would
  // otherwise sit there insisting the outcome is unknown next to the evidence
  // that it is not.
  if (!row) return false;
  // A refusal about the session being up retires once it is not: the operator
  // went and stopped it, and the message has done its job. `unreachable`
  // belongs in this group too — `isLive` in state.ts counts it live, because
  // the server refuses a removal with that word precisely while the row is
  // still unreachable, so the same "the operator stopped it, and the row left
  // that state" logic applies. `attached`, `in-use` and `maybe-in-use` are the
  // three left out, for one reason that covers all of them: the server only
  // answers any of them under its needs-evidence arm, so the row behind them
  // is `handed-off` or `stopped` and was never live to begin with — retiring
  // them on liveness would erase the message a moment after it appeared. The
  // hedged word is no different here from the definite one; what it hedges is
  // which session a terminal holds, not whether this row is up.
  const aboutBeingUp = f.result === 'running' || f.result === 'starting'
    || f.result === 'handing-off' || f.result === 'unreachable';
  if (aboutBeingUp && !isLive(row.state)) return false;
  return true;
}

/** Retires the removal outcome once the authoritative activity map no
 *  longer supports it — see `forgetOutcomeStillStands`. A no-op when there
 *  is nothing shown, or when what is shown still stands. */
export function retireIfGone(s: RemovalState, models: ModelRow[]): RemovalState {
  if (s.forget && !forgetOutcomeStillStands(s.forget, models)) return { ...s, forget: undefined };
  return s;
}

/** A lost live link disarms irreversible controls so reconnecting cannot
 *  restore a confirmation without a new user action. Two triggers fan out to
 *  this in `app.ts`: a live-to-non-live status change, and `heartbeat-lost`
 *  — the same protection, applied from both places it can happen.
 *
 *  Leaves `forget` alone: a link drop does not retract what the server has
 *  already said about the last ask. */
export function onLinkLost(s: RemovalState): Transition<RemovalState> {
  return { state: { ...s, editing: false, confirming: null,
    tree: cancelTreeRemoval(s.tree).state }, effects: [] };
}

/** Clears the removal outcome shown over the list. Called on leaving the
 *  list for a session or the folder browser: that feedback belongs to the
 *  list visit that displayed it, not to whatever screen is opened next. */
export function retireFeedback(s: RemovalState): RemovalState {
  return { ...s, forget: undefined };
}
