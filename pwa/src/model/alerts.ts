import { parseNotifyState } from '../frame-body.js';
import type { AlertsState, Effect, Transition } from './types.js';

export const initialAlerts: AlertsState = { notify: new Set(), push: 'unknown' };

/** Replace the complete notification set only after validation. Merging
 * would retain sessions the operator opted out of. On failure, preserve the
 * set by reference for change detection and return the parse reason in
 * `report-error`. The caller uses `ok` to clear or raise the error flag.
 *
 * Call only for live frames: `notify_state` has no usable sequence and a
 * cached copy cannot establish the latest set. The composition point must
 * enforce this because the pure transition cannot identify body provenance. */
export function applyNotifyState(
  s: AlertsState, body: unknown,
): Transition<AlertsState> & { ok: boolean } {
  const parsed = parseNotifyState(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `this device’s alerts could not be read: ${parsed.reason}` }],
      ok: false,
    };
  }
  return { state: { ...s, notify: new Set(parsed.value.models) }, effects: [], ok: true };
}

/** Enabling alerts also requests a device push subscription if one has
 * not been established. Later enables change routing only. Disabling must
 * not request push permission when the operator is withdrawing routing.
 *
 * Keep `notify` unchanged until `applyNotifyState` confirms the server’s
 * set. An optimistic update could show alerts enabled when delivery cannot
 * reach this phone. */
export function setNotify(s: AlertsState, modelId: string, on: boolean): Transition<AlertsState> {
  const effects: Effect[] = [{ kind: 'send-notify', modelId, on }];
  if (on && s.push !== 'on') effects.push({ kind: 'subscribe-push' });
  return { state: s, effects };
}

/** The transition applies the asynchronous push-subscription outcome as an event. The
 * composition point awaits the effect and calls this transition rather
 * than assigning state inside the promise. */
export function pushResult(s: AlertsState, ok: boolean): AlertsState {
  return { ...s, push: ok ? 'on' : 'failed' };
}

/** Only a setup that answered with failure means alerts cannot reach this
 * device. Before setup has answered, for instance while the link is not yet
 * live after a reopen, nothing is known to be wrong, and warning then would
 * tell an operator who allowed notifications that they are off. */
export function canReceiveAlerts(s: AlertsState): boolean {
  return s.push !== 'failed';
}
