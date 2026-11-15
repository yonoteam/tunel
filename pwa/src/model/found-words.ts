import type { FoundTranscriptRefusal } from './types.js';

// pwa/src/model/found-words.ts — operator-directed copy (2026-10-27: "no semicolons and try to be less verbose", match the existing messages)
export const FOUND_LABEL = 'Claude Code · found running';
export const FOUND_HINT = 'Read-only';
export const FOUND_READ_ONLY = 'Started outside tunel. Read-only.';
export const FOUND_TOO_LARGE = (n: number) => `${n} ${n === 1 ? 'message' : 'messages'} too long to show.`;
export const FOUND_REFUSAL: Record<FoundTranscriptRefusal, string> = {
  no_session_id: 'No session id — can’t find its conversation.',
  no_transcript_yet: 'Nothing said yet.',
  gone: 'No longer running.',
  not_saved: 'Not saved where tunel can read it.',
  unreadable: 'Couldn’t read it. Try again.',
  busy: 'Busy — try again.',
};
