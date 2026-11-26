// Keep found-transcript request correlation in pure model state.
// The screen’s `FoundFollow` in `views/found-conversation.ts` retains pages,
// the refresh timer and row presence.
//
// Allow one request at a time. Accept answers only for its found id and nonce.
// Reset, close and reopen invalidate previous answers.
import type { FoundCursorKind } from '../conn.js';
import type { FoundTranscript } from './types.js';

export interface FoundAskState {
  readonly foundId: string;
  /** Null means no request is in flight. */
  readonly nonce: string | null;

  readonly inFlight?: FoundCursorKind;
  /** Defer a history request until the current request settles. */
  readonly historyWanted: boolean;
  /** The flag records a successful tail page after open or reset. */
  readonly tailLanded: boolean;
}

/** The answer retains the request’s cursor kind. */
export interface FoundAnswer {
  readonly foundId: string;
  readonly nonce: string;
  readonly cursor: FoundCursorKind;
  readonly page: FoundTranscript;
}

export function foundAskOpened(foundId: string): FoundAskState {
  return { foundId, nonce: null, historyWanted: false, tailLanded: false };
}

/** A null nonce means no request was sent, so preserve state. */
export function foundAsked(s: FoundAskState, cursorKind: FoundCursorKind, nonce: string | null): FoundAskState {
  if (nonce === null) return s;
  return { ...s, nonce, inFlight: cursorKind };
}

/** Defer history until the pending request settles, unless that request
 * already fetches history. Send immediately when no request is pending. */
export function foundHistoryWanted(s: FoundAskState): { state: FoundAskState; sendNow: boolean } {
  if (s.nonce === null) return { state: s, sendNow: true };
  if (s.inFlight === 'before' || s.historyWanted) return { state: s, sendNow: false };
  return { state: { ...s, historyWanted: true }, sendNow: false };
}

/** Invalidate the pending request on reset so its answer cannot mix
 * with the fresh tail. Clear deferred history too. */
export function foundReset(s: FoundAskState): FoundAskState {
  return { foundId: s.foundId, nonce: null, historyWanted: false, tailLanded: false };
}

/** Return settlement state and whether to send deferred history.
 * A rejected answer returns null. */
export interface FoundSettled {
  readonly state: FoundAskState;
  readonly historyWanted: boolean;
}

/** The transition accepts only the pending found id and nonce. Mark a tail as received
 * only when it is not a refusal. */
export function foundAnswered(
  s: FoundAskState | null, foundId: string, nonce: string, cursorKind: FoundCursorKind, refused: boolean,
): FoundSettled | null {
  if (s === null || s.foundId !== foundId || s.nonce === null || s.nonce !== nonce) return null;
  const tailLanded = s.tailLanded || (cursorKind === 'tail' && !refused);
  return {
    state: { foundId: s.foundId, nonce: null, historyWanted: false, tailLanded },
    historyWanted: s.historyWanted,
  };
}

/** The transition matches timeouts by found id and nonce, like transcript answers. */
export function foundUnanswered(s: FoundAskState | null, foundId: string, nonce: string): FoundSettled | null {
  if (s === null || s.foundId !== foundId || s.nonce === null || s.nonce !== nonce) return null;
  return {
    state: { foundId: s.foundId, nonce: null, historyWanted: false, tailLanded: s.tailLanded },
    historyWanted: s.historyWanted,
  };
}
