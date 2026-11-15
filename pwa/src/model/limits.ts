import type { HarnessLimits, UsageLimits } from '../wire.js';
import type { Transition } from './types.js';

/**
 * What the Weekly limits group on Settings is showing.
 *
 * Asked for when Settings opens and on "Check again", and answered to this
 * phone alone — nothing is published or kept on the server, so nothing here
 * outlives the ask it answers.
 *
 * **A check in flight shows no number at all**, not the last one. The design's
 * rule is that a stale number is never presented as current, and a ring still
 * reading 86 while a new check runs is exactly that: it reads as the answer to
 * the check the operator has just asked for.
 */

/** What the group draws. Absent until something has been asked. The view
 *  takes this type as it is, so the two cannot drift. */
export type LimitsView =
  | { readonly state: 'checking' }
  | { readonly state: 'answered'; readonly at: number; readonly claude: HarnessLimits; readonly codex: HarnessLimits }
  | { readonly state: 'unanswered' }
  /** The server turned the check away. `sentence` is the app's own sentence
   *  for the server's reason word — the one the landing draws for it. */
  | { readonly state: 'refused'; readonly sentence: string };

export interface LimitsState {
  readonly view: LimitsView | undefined;
  /** A check Settings wanted and the link could not carry. Asked on the next
   *  `live` while Settings is still open, and forgotten when it closes. */
  readonly owed: boolean;
}

export const initialLimits: LimitsState = { view: undefined, owed: false };

/** A check has gone out. */
export function limitsAsked(s: LimitsState): Transition<LimitsState> {
  return { state: { ...s, view: { state: 'checking' }, owed: false }, effects: [] };
}

/** What became of a check Settings asked for: out, or owed for the next
 *  `live` because the link could not carry it. */
export function limitsAskSent(s: LimitsState, sent: boolean): Transition<LimitsState> {
  return sent ? limitsAsked(s) : { state: { ...s, owed: true }, effects: [] };
}

/** An answer landed. Drawn whatever was showing, a late one after the
 *  deadline included: it is a real reading, and newer than the silence. */
export function limitsAnswered(s: LimitsState, limits: UsageLimits): Transition<LimitsState> {
  return {
    state: {
      ...s,
      view: {
        state: 'answered',
        // The older of the two stamps — the server's own, so a reading it
        // answered from its short cache says how old it really is.
        at: Math.min(limits.claude.checked_at_ms, limits.codex.checked_at_ms),
        claude: limits.claude,
        codex: limits.codex,
      },
    },
    effects: [],
  };
}

/** The server refused the check. An answer, not silence, so it ends a check
 *  in flight; a refusal arriving when nothing is being waited on changes
 *  nothing here (the landing still collects it). */
export function limitsRefused(s: LimitsState, sentence: string): Transition<LimitsState> {
  if (s.view?.state !== 'checking') return { state: s, effects: [] };
  return {
    state: { ...s, view: { state: 'refused', sentence } },
    // Nothing more is coming for this ask, so the deadline must not later
    // report silence over the refusal.
    effects: [{ kind: 'cancel-usage-deadline' }],
  };
}

/** Nothing came back inside this phone's own deadline. Only a check still in
 *  flight is turned into silence; an answer that did land stays. */
export function limitsUnanswered(s: LimitsState): Transition<LimitsState> {
  if (s.view?.state !== 'checking') return { state: s, effects: [] };
  return { state: { ...s, view: { state: 'unanswered' } }, effects: [] };
}
