import { parseNotifyState } from '../frame-body.js';
import type { AlertsState, Effect, Transition } from './types.js';

export const initialAlerts: AlertsState = { notify: new Set(), pushed: false };

/** Validates the device's complete notify snapshot before replacing the bell
 *  set. Mirrors `applySnapshot` in `model/activity.ts`: `ok` reports which
 *  happened so the composition point can fan out to `errors.clear` /
 *  `errors.raise` without re-parsing the body, and a failure's `effects`
 *  already carries the ready-made `report-error` message with the
 *  parse-failure reason folded in.
 *
 *  Replaced wholesale, never merged: the frame is the whole set this device
 *  is opted into, so a session dropped from it has to disappear from the
 *  bells too — merging would make turning one off impossible.
 *
 *  An invalid frame preserves the previous set *by reference*, the same way
 *  `applySnapshot` preserves `models`, so the caller can tell "nothing
 *  changed" from "it changed back to the same thing" without a deep
 *  comparison.
 *
 *  Only ever called from a live frame — `notify_state` carries no usable
 *  sequence, so a cached copy cannot represent the latest authoritative set.
 *  The composition point enforces that by never calling this from the replay
 *  path; nothing here can enforce it from inside a pure function taking a
 *  body it has no way to know the provenance of. */
export function applyNotifyState(
  s: AlertsState, body: unknown,
): Transition<AlertsState> & { ok: boolean } {
  const parsed = parseNotifyState(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `this device's alerts could not be read: ${parsed.reason}` }],
      ok: false,
    };
  }
  return { state: { ...s, notify: new Set(parsed.value.models) }, effects: [], ok: true };
}

/** Asks the server to route (or stop routing) one session's alerts to this
 *  device. Enabling a bell also asks for the device-level push subscription
 *  — the transport an alert actually rides, as opposed to which sessions may
 *  use it — but only when one is not already established: the browser is
 *  asked once, and every later tap is only the routing question. Turning a
 *  bell off never reaches for a subscription; that would be the app asking
 *  for permission at the exact moment the user withdrew it.
 *
 *  Leaves `notify` untouched: the bell only moves once the server's own
 *  `notify_state` confirms it (`applyNotifyState`), never optimistically —
 *  a write that did not land must not leave a bell lit over an alert this
 *  phone will never get. */
export function setNotify(s: AlertsState, modelId: string, on: boolean): Transition<AlertsState> {
  const effects: Effect[] = [{ kind: 'send-notify', modelId, on }];
  if (on && !s.pushed) effects.push({ kind: 'subscribe-push' });
  return { state: s, effects };
}

/** What the `subscribe-push` effect's outcome means, once the promise it
 *  returns settles. Record-only, like `decided` in `model/approvals.ts` and
 *  `stopEvent`/`resumeEvent` in `model/lifecycle.ts`: the effect itself never
 *  writes state — that is the rule this owner exists to hold, `subscribe-push`
 *  being the one effect whose outcome is asynchronous — so the
 *  composition point awaits it and hands the answer back here as an event,
 *  rather than assigning `pushed` inside the promise the way `app.ts` used
 *  to. */
export function pushResult(s: AlertsState, ok: boolean): AlertsState {
  return { ...s, pushed: ok };
}
