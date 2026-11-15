// The ask state of the found conversation on screen: which ask is out, under
// which cursor kind, whether a history ask is waiting for it, and whether a
// first tail has landed. The pages, the refresh timer and the row's presence
// stay with the screen's `FoundFollow` (`views/found-conversation.ts`); only
// what decides which answer may land lives here, so that rule is a pure
// function of the state and the event.
//
// One ask is out at a time, and an answer is accepted only under the found id
// and the nonce of that ask. An answer to an ask this state has since
// forgotten (a reset, a close, a reopen of the same row) changes nothing.
import type { FoundCursorKind } from '../conn.js';
import type { FoundTranscript } from './types.js';

export interface FoundAskState {
  readonly foundId: string;
  /** The ask out, or `null` when none is. */
  readonly nonce: string | null;
  /** The cursor kind that ask was sent under. */
  readonly inFlight?: FoundCursorKind;
  /** A history ask was made while another was out, and waits for its end. */
  readonly historyWanted: boolean;
  /** A tail page (not a refusal) has landed since the open or the last reset. */
  readonly tailLanded: boolean;
}

/** What one answer from the connection carries, with the cursor kind its own
 *  ask was sent under. */
export interface FoundAnswer {
  readonly foundId: string;
  readonly nonce: string;
  readonly cursor: FoundCursorKind;
  readonly page: FoundTranscript;
}

/** A found conversation just opened: nothing asked, nothing landed. */
export function foundAskOpened(foundId: string): FoundAskState {
  return { foundId, nonce: null, historyWanted: false, tailLanded: false };
}

/** An ask went out under `nonce`. A `null` nonce is an ask that never left
 *  (no link), and changes nothing. */
export function foundAsked(s: FoundAskState, cursorKind: FoundCursorKind, nonce: string | null): FoundAskState {
  if (nonce === null) return s;
  return { ...s, nonce, inFlight: cursorKind };
}

/** The reader reached the top. While an ask is out, a history ask waits for
 *  it, unless the one out is itself for history; with none out, it is sent
 *  now. */
export function foundHistoryWanted(s: FoundAskState): { state: FoundAskState; sendNow: boolean } {
  if (s.nonce === null) return { state: s, sendNow: true };
  if (s.inFlight === 'before' || s.historyWanted) return { state: s, sendNow: false };
  return { state: { ...s, historyWanted: true }, sendNow: false };
}

/** The screen resets to the end: the pending ask is forgotten, so its answer
 *  cannot land beside the fresh tail, and no history is waiting. */
export function foundReset(s: FoundAskState): FoundAskState {
  return { foundId: s.foundId, nonce: null, historyWanted: false, tailLanded: false };
}

/** What an accepted answer or silence leaves: the next state, and whether a
 *  waiting history ask is to be sent now. `null` when it was not accepted. */
export interface FoundSettled {
  readonly state: FoundAskState;
  readonly historyWanted: boolean;
}

/** An answer to the ask out. Accepted only under that ask's found id and
 *  nonce. A tail that is not a refusal marks the tail landed. */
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

/** The ask out went unanswered. Accepted only under its found id and nonce. */
export function foundUnanswered(s: FoundAskState | null, foundId: string, nonce: string): FoundSettled | null {
  if (s === null || s.foundId !== foundId || s.nonce === null || s.nonce !== nonce) return null;
  return {
    state: { foundId: s.foundId, nonce: null, historyWanted: false, tailLanded: s.tailLanded },
    historyWanted: s.historyWanted,
  };
}
