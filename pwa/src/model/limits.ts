import type { HarnessLimits, UsageLimits } from '../wire.js';
import type { Transition } from './types.js';

/**
 * Settings requests weekly limits on opening and on Check again. Replies are
 * device-specific, not published or persisted on the server.
 * A pending check hides the previous numbers so stale readings cannot appear
 * to answer the new check.
 */

/** Absent before the first check. The view consumes this type directly. */
export type LimitsView =
  | { readonly state: 'checking' }
  | { readonly state: 'answered'; readonly at: number; readonly claude: HarnessLimits; readonly codex: HarnessLimits }
  | { readonly state: 'unanswered' }
  /** The app's sentence for the refusal reason, shared with the landing. */
  | { readonly state: 'refused'; readonly sentence: string };

export interface LimitsState {
  readonly view: LimitsView | undefined;
  /** A check deferred while disconnected. Retry on `live` only while Settings
   * is open, and clear the flag when Settings closes. */
  readonly owed: boolean;
}

export const initialLimits: LimitsState = { view: undefined, owed: false };

export function limitsAsked(s: LimitsState): Transition<LimitsState> {
  return { state: { ...s, view: { state: 'checking' }, owed: false }, effects: [] };
}

/** The transition retains an unsent check for the next `live` event. */
export function limitsAskSent(s: LimitsState, sent: boolean): Transition<LimitsState> {
  return sent ? limitsAsked(s) : { state: { ...s, owed: true }, effects: [] };
}

/** The transition accepts late readings even after the check was marked `unanswered`. */
export function limitsAnswered(s: LimitsState, limits: UsageLimits): Transition<LimitsState> {
  return {
    state: {
      ...s,
      view: {
        state: 'answered',
        // Use the older server timestamp so cached readings retain their actual age.
        at: Math.min(limits.claude.checked_at_ms, limits.codex.checked_at_ms),
        claude: limits.claude,
        codex: limits.codex,
      },
    },
    effects: [],
  };
}

/** Only a pending check can become refused. Other refusals still appear on
 * the landing without replacing an existing reading. */
export function limitsRefused(s: LimitsState, sentence: string): Transition<LimitsState> {
  if (s.view?.state !== 'checking') return { state: s, effects: [] };
  return {
    state: { ...s, view: { state: 'refused', sentence } },
    // Prevent the deadline from replacing the refusal with `unanswered`.
    effects: [{ kind: 'cancel-usage-deadline' }],
  };
}

/** A deadline must not replace a reading that already arrived. */
export function limitsUnanswered(s: LimitsState): Transition<LimitsState> {
  if (s.view?.state !== 'checking') return { state: s, effects: [] };
  return { state: { ...s, view: { state: 'unanswered' } }, effects: [] };
}
