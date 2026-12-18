import type { ConnEvent } from '../connection/conn.js';
import { launchRefusalLine, launchStarting } from './server-words.js';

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
  openModel?: string;

  /** The line, and the server's words for the disclosure when the line
   * could not carry them. */
  notice?: { readonly text: string; readonly detail?: string };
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

/** A missing acknowledgement establishes neither success nor refusal. */
export const LAUNCH_UNANSWERED = 'No answer. Check the list.';

/** The closed launch-refusal words this build knows, each with the line it
 * shows when no name is known. Conformance vectors compare the keys with
 * the words `proto::payload::LaunchRefusal` mints, in both directions. */
export const LAUNCH_REFUSAL_SENTENCE: Record<'model_not_offered', string> = {
  model_not_offered: launchRefusalLine(null, 'model_not_offered').line,
};

/** The launch policy is pure so tests can check late success without
 * unrelated navigation, and refusals or timeouts after the browser closes. */
export function launchOutcome(ctx: LaunchContext, e: LaunchEvent): LaunchAction {
  // Ignore superseded launches and launches from other devices.
  if (e.nonce !== ctx.pendingNonce) return {};

  // Replace earlier feedback with browser progress. The landing
  // remains without a pending-launch line.
  if (e.state === 'pending') return { clearsNotice: true, progress: launchStarting(ctx.pendingName) };

  if (e.state === 'acknowledged' && e.result === 'started' && e.modelId) {
    // The new session’s list row and opened conversation provide success
    // feedback. Navigate only while the launching browser remains open.
    const action: LaunchAction = { clearsNotice: true, terminal: true };
    if (ctx.browsing) action.openModel = e.modelId;
    return action;
  }

  if (e.state === 'acknowledged') {
    // A refusal this build has no words for keeps the server's text off
    // the line: it goes behind the disclosure instead.
    const { line, detail } = launchRefusalLine(ctx.pendingName, e.reason);
    return { notice: detail === undefined ? { text: line } : { text: line, detail }, terminal: true };
  }

  // Report an unacknowledged launch as unknown, never success or refusal.
  return { notice: { text: LAUNCH_UNANSWERED }, terminal: true };
}
