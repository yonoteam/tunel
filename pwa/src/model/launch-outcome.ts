import type { ConnEvent } from '../conn.js';
import { DISK_RESIDENT_EMERGENCY_SENTENCE, DISK_RESIDENT_UNAVAILABLE_SENTENCE, SANDBOX_UNAVAILABLE_SENTENCE } from './refusals.js';

// Derive launch decisions here without changing slices.
// The router in `model/app-model.ts` applies them across the four affected
// slices, keeping policy separate from event routing.

/** The launch event type reuses the connection’s event type so launch handling cannot
 * drift from emitted events. */
export type LaunchEvent = Extract<ConnEvent, { kind: 'launch' }>;

export interface LaunchContext {

  browsing: boolean;
  /** The nonce matches only this device’s most recently requested launch. */
  pendingNonce: string | null;
  /** The name is the typed name or the prediction from `model/default-name.ts`.
   * Null means neither is available. */
  pendingName?: string | null;
}

/** Several actions may be returned for one event. */
export interface LaunchAction {
  /** Open this resident’s chat only when supplied. */
  openModel?: string;

  notice?: string;
  /** This flag clears the previous attempt’s feedback when superseded without
   * a new notice. */
  clearsNotice?: boolean;
  /** Display progress only in the browser the launch started from.
   * The landing has no pending-launch line. */
  progress?: string;
  /** This flag clears the pending nonce only after a matching terminal outcome
   * so stale or other-device events cannot settle the current launch. */
  terminal?: boolean;
}

/** Log error chains contain absolute paths and repeated context.
 * Display the first clause within the phone’s text limit. */
export function phoneSized(reason: string): string {
  const first = (reason.split(':')[0] || '').trim();
  return first.length > 0 && first.length <= 120 ? first : reason.slice(0, 120);
}

/** Busy means no resident action was attempted and retrying is possible. */
export const LAUNCH_BUSY = 'Busy — try again.';

export const LAUNCH_STARTING = 'starting…';
/** A missing acknowledgement establishes neither success nor refusal. */
export const LAUNCH_UNANSWERED = 'No answer. Check the list before retrying.';

/** An unavailable model refusal tells the user to pick another model.
 * Show launch-refusal sentences whole, like disk refusals, rather
 * than after a "not started:" prefix. Conformance vectors check both
 * missing and extra words against `proto::payload::LaunchRefusal`. */
export const LAUNCH_REFUSAL_SENTENCE: Record<'model_not_offered', string> = {
  model_not_offered: 'That model is no longer available. Pick another.',
};

const isLaunchRefusalWord = (reason: string): reason is keyof typeof LAUNCH_REFUSAL_SENTENCE =>
  Object.prototype.hasOwnProperty.call(LAUNCH_REFUSAL_SENTENCE, reason);

/** For a clause after "<name> not started: ", lowercase its first
 * letter unless it starts an acronym, and omit its final period. */
function asClause(reason: string): string {
  const text = reason.trim().replace(/\.$/, '');
  const [first = '', second = ''] = [...text];
  const acronym = second !== '' && second === second.toUpperCase() && second !== second.toLowerCase();
  return acronym ? text : first.toLowerCase() + text.slice(first.length);
}

function refusalLine(name: string | null | undefined, reason: string | undefined): string {
  if (reason === DISK_RESIDENT_EMERGENCY_SENTENCE || reason === DISK_RESIDENT_UNAVAILABLE_SENTENCE
    || reason === SANDBOX_UNAVAILABLE_SENTENCE) return reason;
  if (reason !== undefined && isLaunchRefusalWord(reason)) return LAUNCH_REFUSAL_SENTENCE[reason];
  const said = reason !== undefined ? phoneSized(reason).trim() : '';
  if (said === LAUNCH_BUSY) return LAUNCH_BUSY;
  const who = name ? `${name} not started` : 'Not started';
  return said === '' ? `${who}.` : `${who}: ${asClause(said)}`;
}

/** The launch policy is pure so tests can check late success without
 * unrelated navigation, and refusals or timeouts after the browser closes. */
export function launchOutcome(ctx: LaunchContext, e: LaunchEvent): LaunchAction {
  // Ignore superseded launches and launches from other devices.
  if (e.nonce !== ctx.pendingNonce) return {};

  // Replace earlier feedback with browser progress. The landing
  // remains without a pending-launch line.
  if (e.state === 'pending') return { clearsNotice: true, progress: LAUNCH_STARTING };

  if (e.state === 'acknowledged' && e.result === 'started' && e.modelId) {
    // The new session’s list row and opened conversation provide success
    // feedback. Navigate only while the launching browser remains open.
    const action: LaunchAction = { clearsNotice: true, terminal: true };
    if (ctx.browsing) action.openModel = e.modelId;
    return action;
  }

  if (e.state === 'acknowledged') {
    // Limit log-oriented error chains to the first clause so paths
    // and stacked context do not overflow the phone.
    return { notice: refusalLine(ctx.pendingName, e.reason), terminal: true };
  }

  // Report an unacknowledged launch as unknown, never success or refusal.
  return { notice: LAUNCH_UNANSWERED, terminal: true };
}
