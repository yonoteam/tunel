import type { ConnEvent } from '../conn.js';
import { DISK_RESIDENT_EMERGENCY_SENTENCE, DISK_RESIDENT_UNAVAILABLE_SENTENCE, SANDBOX_UNAVAILABLE_SENTENCE } from './refusals.js';

// What a `launch` event means for the app, given what it currently knows.
// A decision function, not a fan-out: it reads context and returns what the
// event says. `model/app-model.ts` is what acts on the answer, reaching the
// four slices a launch touches. Kept beside the other owners rather than
// inside the composition point, so the router holds routing and every
// decision lives in a module that owns it.

/** The `launch` arm of `ConnEvent`, reused rather than redeclared so this
 *  module cannot drift from what the connection actually emits. */
export type LaunchEvent = Extract<ConnEvent, { kind: 'launch' }>;

/** What the app knows when a launch outcome arrives. */
export interface LaunchContext {
  /** The browser screen is open. */
  browsing: boolean;
  /** The nonce of the launch this user most recently asked for, if any. */
  pendingNonce: string | null;
  /** The name that launch goes by: the one typed, or the one predicted for an
   *  empty field (`model/default-name.ts`). `null` where neither is known. */
  pendingName?: string | null;
}

/** What the app should do about it. Any of these fields may be set. */
export interface LaunchAction {
  /** Open this model's chat. Absent means do not navigate. */
  openModel?: string;
  /** Show this sentence to the user. Absent means say nothing. */
  notice?: string;
  /** Retire whatever the last attempt said. Set where this attempt has a
   *  newer answer than that line and nothing of its own to say. */
  clearsNotice?: boolean;
  /** A progress word for the browse screen the launch was asked from, and
   *  only there: the landing carries no line for a launch under way. */
  progress?: string;
  /** This event settles the launch it names: the app's pending nonce should
   *  be cleared so a later event cannot match it again. Only ever true when
   *  the event's nonce was the pending one — a mismatched nonce settles
   *  nothing, because it is not this launch to settle (it may belong to a
   *  newer launch that has since superseded it). */
  terminal?: boolean;
}

/** A server error chain is written for a log, not a phone: it stacks context
 *  clauses and names absolute paths. The first clause is the part a person
 *  needs, and the rest is what runs off the screen. */
export function phoneSized(reason: string): string {
  const first = (reason.split(':')[0] || '').trim();
  return first.length > 0 && first.length <= 120 ? first : reason.slice(0, 120);
}

/** The busy refusal, said on its own: there is nothing about the resident in
 *  it, and asking again in a moment is the whole answer. */
export const LAUNCH_BUSY = 'Busy — try again.';
/** The browse screen's word while a launch it asked for is under way. */
export const LAUNCH_STARTING = 'starting…';
/** No answer arrived, so nothing is known either way. */
export const LAUNCH_UNANSWERED = 'No answer. Check the list before retrying.';

/** The sentence for each closed word a launch is refused with
 *  (`proto::payload::LaunchRefusal`). Shown whole, never as a clause after
 *  "not started:", like the disk sentences. The conformance vectors hold this
 *  table against the words the server mints, in both directions.
 *
 *  Operator (second card, 11 November): "That model is no longer available.
 *  Pick another." */
export const LAUNCH_REFUSAL_SENTENCE: Record<'model_not_offered', string> = {
  model_not_offered: 'That model is no longer available. Pick another.',
};

const isLaunchRefusalWord = (reason: string): reason is keyof typeof LAUNCH_REFUSAL_SENTENCE =>
  Object.prototype.hasOwnProperty.call(LAUNCH_REFUSAL_SENTENCE, reason);

/** A server clause made to read after "<name> not started: ": first letter
 *  lower-cased unless it opens an acronym, closing period dropped. */
function asClause(reason: string): string {
  const text = reason.trim().replace(/\.$/, '');
  const [first = '', second = ''] = [...text];
  const acronym = second !== '' && second === second.toUpperCase() && second !== second.toLowerCase();
  return acronym ? text : first.toLowerCase() + text.slice(first.length);
}

/** The line a refused launch reads as. */
function refusalLine(name: string | null | undefined, reason: string | undefined): string {
  if (reason === DISK_RESIDENT_EMERGENCY_SENTENCE || reason === DISK_RESIDENT_UNAVAILABLE_SENTENCE
    || reason === SANDBOX_UNAVAILABLE_SENTENCE) return reason;
  if (reason !== undefined && isLaunchRefusalWord(reason)) return LAUNCH_REFUSAL_SENTENCE[reason];
  const said = reason !== undefined ? phoneSized(reason).trim() : '';
  if (said === LAUNCH_BUSY) return LAUNCH_BUSY;
  const who = name ? `${name} not started` : 'Not started';
  return said === '' ? `${who}.` : `${who}: ${asClause(said)}`;
}

/**
 * Decides what a `launch` event means for the app, given what it currently
 * knows. Pure: no DOM, no connection — so the two ways this used to go wrong
 * (a late success yanking the user out of an unrelated chat, a refusal or
 * timeout vanishing because the browser had been closed) can be pinned down
 * with plain unit tests instead of only discovered by using the app.
 */
export function launchOutcome(ctx: LaunchContext, e: LaunchEvent): LaunchAction {
  // Not this user's current launch — another device's, or a stale one whose
  // nonce has already been superseded. Nothing to say about it.
  if (e.nonce !== ctx.pendingNonce) return {};

  // Under way: whatever the last attempt said is no longer the news. The
  // browse screen, where the tap happened, says it is starting; the landing
  // says nothing.
  if (e.state === 'pending') return { clearsNotice: true, progress: LAUNCH_STARTING };

  if (e.state === 'acknowledged' && e.result === 'started' && e.modelId) {
    // A success says nothing: the new session is on the list, and opening it
    // is the answer. Navigating is only safe while the browser the user
    // launched from is still the screen they're on.
    const action: LaunchAction = { clearsNotice: true, terminal: true };
    if (ctx.browsing) action.openModel = e.modelId;
    return action;
  }

  if (e.state === 'acknowledged') {
    // A refusal names the resident and gives the server's reason, cut to its
    // first clause: server errors are written for logs and stack context with
    // absolute paths, and the rest runs off the phone screen.
    return { notice: refusalLine(ctx.pendingName, e.reason), terminal: true };
  }

  // Unacknowledged: genuinely unknown. Must not read as either a success or a
  // refusal.
  return { notice: LAUNCH_UNANSWERED, terminal: true };
}
