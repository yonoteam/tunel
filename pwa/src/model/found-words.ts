import type { FoundTranscriptRefusal } from './types.js';

// Keep messages concise and free of semicolons, consistent with the existing
// interface messages.
export const FOUND_LABEL = 'Claude · found running';
export const FOUND_HINT = 'Read-only';
export const FOUND_READ_ONLY = 'Started outside Tunel. Read-only.';
export const FOUND_TOO_LARGE = (n: number) => `${n} ${n === 1 ? 'message' : 'messages'} too large to show.`;
export const FOUND_REFUSAL: Record<FoundTranscriptRefusal, string> = {
  no_session_id: 'No session id. Its conversation can’t be found.',
  no_transcript_yet: 'Nothing said yet.',
  gone: 'No longer running.',
  not_saved: 'Not saved where Tunel can read it.',
  unreadable: 'Couldn’t read it. Try again.',
  busy: 'Busy. Try again.',
};
