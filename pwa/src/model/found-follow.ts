// Keep found-transcript request correlation in pure model state.
// The screen’s `FoundFollow` in `views/found-conversation.ts` retains pages,
// the refresh timer and row presence.
//
// Allow one request at a time. Accept answers only for its found id and nonce.
// Reset, close and reopen invalidate previous answers.
import type { FoundCursorKind } from '../connection/conn.js';
import type { FoundTranscript } from './types.js';

export interface FoundAskState {
  readonly foundId: string;
  /** Null means no request is in flight. */
  readonly nonce: string | null;

  readonly inFlight?: FoundCursorKind;
  /** The flag records a successful tail page after open or reset. */
  readonly tailLanded: boolean;
}

export interface FoundAnswer {
  readonly foundId: string;
  readonly nonce: string;
  readonly cursor: FoundCursorKind;
  readonly page: FoundTranscript;
}

export function foundAskOpened(foundId: string): FoundAskState {
  return { foundId, nonce: null, tailLanded: false };
}

/** A null nonce means no request was sent, so preserve state. */
export function foundAsked(s: FoundAskState, cursorKind: FoundCursorKind, nonce: string | null): FoundAskState {
  if (nonce === null) return s;
  return { ...s, nonce, inFlight: cursorKind };
}

export interface FoundSettled {
  readonly state: FoundAskState;
}

export function foundAnswered(
  s: FoundAskState | null, foundId: string, nonce: string, cursorKind: FoundCursorKind, refused: boolean,
): FoundSettled | null {
  if (s === null || s.foundId !== foundId || s.nonce === null || s.nonce !== nonce) return null;
  const tailLanded = s.tailLanded || (cursorKind === 'tail' && !refused);
  return {
    state: { foundId: s.foundId, nonce: null, tailLanded },
  };
}

export function foundUnanswered(s: FoundAskState | null, foundId: string, nonce: string): FoundSettled | null {
  if (s === null || s.foundId !== foundId || s.nonce === null || s.nonce !== nonce) return null;
  return {
    state: { foundId: s.foundId, nonce: null, tailLanded: s.tailLanded },
  };
}
