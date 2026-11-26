import type { ConnEvent } from '../conn.js';
import type { ApprovalDecision } from '../views/types.js';
import type { ApprovalsState, Transition } from './types.js';

export const initialApprovals: ApprovalsState = {
  byModel: new Map(),
};

/** The transition stores outcomes per session and request because several cards may
 * be pending in one session. Copy both maps before updating so outcomes for
 * other cards and previous immutable snapshots remain unchanged. This
 * transition records state without performing effects. */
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

/** The send transition leaves state changes to `decided`. The connection emits `pending`
 * synchronously when sending, followed by the control plane’s outcome.
 * Recording a tap here would duplicate that request state and would not
 * establish what the harness did. */
export function send(
  s: ApprovalsState, modelId: string, requestId: string, decision: ApprovalDecision,
  targetKind?: 'write_grant',
): Transition<ApprovalsState> {
  return { state: s, effects: [{ kind: 'send-approval', modelId, requestId, decision, ...(targetKind ? { targetKind } : {}) }] };
}
