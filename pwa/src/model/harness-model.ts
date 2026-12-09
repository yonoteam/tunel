/** The module shares reported-model precedence and switch-change detection between
 * the banner title, pending arrow and send-time baseline capture. */
import type { HarnessModelSwitch, LifecycleState } from './types.js';
import type { ModelRow } from '../views/types.js';

/** The function prefers the activity row to the trace capture everywhere. Row updates
 * pass through the shim, daemon slot and activity publication, whereas
 * Claude `init` records reach the trace capture directly. Their latencies
 * differ, so mixing sources could clear an arrow beside a stale title.
 *
 * Use trace capture only when an older shim omits the row field. This app
 * reads model reports from Claude records only, so Codex has no trace fallback. */
export function reportedHarnessModel(
  row: ModelRow | undefined,
  captured: ReadonlyMap<string, string>,
  modelId: string,
): string | undefined {
  return row?.harness_model ?? captured.get(modelId);
}

/** The function clears the pending arrow on a change from the send-time baseline,
 * not equality with the requested name. Claude accepts aliases such as
 * `sonnet` but reports ids such as `claude-sonnet-5`, which would never
 * compare equal. Two absent reports count as unchanged.
 *
 * Show the arrow only for `pending` or acknowledged `accepted` switches.
 * Refusal, busy and timeout have separate sheet feedback and must not
 * imply that a model change is still pending. */
export function pendingHarnessModel(
  sw: HarnessModelSwitch | undefined,
  reported: string | undefined,
): string | null {
  if (!sw) return null;
  const taken = sw.state === 'pending' || (sw.state === 'acknowledged' && sw.result === 'accepted');
  if (!taken) return null;
  if (reported !== sw.wasReported) return null;
  return sw.asked;
}

/** Remove the switch outcome carrying this nonce, so the line on the session
 * screen and the sheet's own line go together. A newer switch has another
 * nonce, so an older timer never removes it. */
export function expireModelSwitch(s: LifecycleState, nonce: string): LifecycleState {
  const switches = new Map(s.harnessModelSwitches);
  for (const [id, sw] of s.harnessModelSwitches) if (sw.nonce === nonce) switches.delete(id);
  return switches.size === s.harnessModelSwitches.size ? s : { ...s, harnessModelSwitches: switches };
}
