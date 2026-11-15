import type { ConnEvent } from '../conn.js';
import type { ApprovalDecision } from '../views/types.js';
import type { ApprovalsState, Transition } from './types.js';

export const initialApprovals: ApprovalsState = {
  byModel: new Map(),
};

/** What an `approval` event means: the outcome recorded against its own
 *  session and its own request. Per session and then per request, because
 *  one session can have several cards waiting at once and each one's outcome
 *  belongs to its own card, never to the session as a whole.
 *
 *  Both maps are rebuilt rather than mutated — `s.byModel.get(id)?.set(...)`
 *  does not compile against a `ReadonlyMap`, which is the point: the inner
 *  map for a session that already has entries is copied before the new one
 *  is added, so an earlier card's outcome for a different request survives
 *  untouched.
 *
 *  Record-only, like `stopEvent`/`resumeEvent` in `model/lifecycle.ts`: it
 *  says what the event means and hands back state alone. */
export function decided(s: ApprovalsState, e: Extract<ConnEvent, { kind: 'approval' }>): ApprovalsState {
  const forModel = new Map(s.byModel.get(e.modelId) ?? []);
  forModel.set(e.requestId, {
    requestId: e.requestId, nonce: e.nonce, state: e.state,
    ...(e.result !== undefined ? { result: e.result } : {}),
  });
  const byModel = new Map(s.byModel);
  byModel.set(e.modelId, forModel);
  return { ...s, byModel };
}

/** Starts sending a decision. Records nothing: the request stays pending
 *  until the control plane says otherwise, arriving back through `decided`
 *  via the `approval` `ConnEvent` `conn.sendApproval` emits synchronously
 *  (it emits `pending` before this even returns) — mirroring `requestStop`
 *  and `requestResume` in `model/lifecycle.ts`. Writing anything here would
 *  be a receipt for a tap, not for what the harness actually did with it. */
export function send(
  s: ApprovalsState, modelId: string, requestId: string, decision: ApprovalDecision,
  targetKind?: 'write_grant',
): Transition<ApprovalsState> {
  return { state: s, effects: [{ kind: 'send-approval', modelId, requestId, decision, ...(targetKind ? { targetKind } : {}) }] };
}
