// The words the conversation and the cards draw for trace rows, and the lead
// sentence that opens each disclosure. Every table is pinned word for word by
// `pwa/test/model/trace-words.test.ts`. Pure: the model-purity gate keeps
// this module free of the DOM and of the views.
import { SANDBOX_UNAVAILABLE_SENTENCE } from './refusals.js';

/** The label on a record this build has no wording for. */
export const UNKNOWN_RECORD_LABEL = 'Unknown record';
/** A sub-agent's notification the app does not show as a row of its own. */
export const SUB_AGENT_NOTICE_LABEL = 'Sub-agent notice';
/** A sub-agent's error notification. */
export const SUB_AGENT_ERROR_LABEL = 'Sub-agent error';
/** Appended to a row reconstructed from the terminal's own transcript. */
export const IMPORTED_SUFFIX = ' · terminal';
/** The title of every write access phase and outcome bubble. */
export const WRITE_ACCESS_TITLE = 'Write access';
/** The title of a sub-agent launch's outcome bubble. */
export const SUB_AGENT_TITLE = 'Sub-agent';
/** The title of a note the computer adds to the conversation. */
export const RECORD_TITLE = 'Record';
/** The title of a harness's own kind of note: Codex reasoning reads as
 * Claude's thinking rows do, and a plan as "plan". */
export const NOTE_TITLE = { thinking: 'thinking', plan: 'plan' } as const;
export type NoteTitle = keyof typeof NOTE_TITLE;
/** The title of a harness's own start of a thread; the time is its preview. */
export const STARTED_TITLE = 'Started';
/** The title of a harness's end-of-turn result, the record's own type word,
 * as a tool's bubble is titled by the tool's own name. */
export const RESULT_TITLE = 'result';

/** The title of a compaction's one bubble, and of one that failed. */
export const COMPACTED_TITLE = 'Compacted';
export const NOT_COMPACTED_TITLE = 'Not compacted';
/** The facts a compaction's bubble opens to, one per line as "<name>: <value>",
 * before the summary. */
export const COMPACTION_FACT = { trigger: 'Trigger', before: 'Before', after: 'After', took: 'Took' } as const;

/** A token count as the compaction bubble writes it ("956,713 tokens"). */
export function tokenCount(n: number): string {
  return `${n.toLocaleString('en-US')} tokens`;
}

/** The preview beside "Compacted": the context's size before and after. */
export function compactedPreview(before: number, after: number): string {
  return `${before.toLocaleString('en-US')} → ${tokenCount(after)}`;
}

/** How long a compaction took, in seconds to a tenth ("58.5 s"). */
export function tookSeconds(ms: number): string {
  return `${(ms / 1000).toFixed(1)} s`;
}

/** The title and preview of a rejected usage limit; `time` is the clock time
 * the limit resets. */
export const USAGE_LIMIT_TITLE = 'Usage limit';
export function usageLimitPreview(time: string): string {
  return `Limit reached. Resets at ${time}.`;
}

/** A message whose parts could not be joined on the phone. Reopening the chat
 * asks the server for that record again. */
export const MESSAGE_TITLE = 'Message';
export const UNJOINED_PREVIEW = 'This message could not be shown. Leave the chat and come back to reload it.';

/** The bubble drawn in place of a Codex answer moderation withheld. Only
 * these words are shown, never the answer's own. */
export const WITHHELD_WORDS: Readonly<Record<'hide' | 'block', { title: string; preview: string }>> = {
  hide: { title: 'Answer withheld', preview: 'Replaced by a helpline notice.' },
  block: { title: 'Answer withheld', preview: 'Blocked by moderation.' },
};

/** The preview beside "Sub-agent" for each `spawn_outcome` result. */
export const SPAWN_OUTCOME_PREVIEW: Readonly<Record<'launched' | 'failed' | 'refused' | 'cancelled', string>> = {
  launched: 'Started.',
  failed: 'Not started.',
  refused: 'Not started.',
  cancelled: 'Not started.',
};

/** The preview beside "Write access" for each phase. The keys are the wire
 * words of `GRANT_PHASES` in `trace-rows.ts`; a test compares the two lists. */
export const GRANT_PHASE_PREVIEW: Readonly<Record<
  'approved-desired' | 'stopping-old' | 'starting-new' | 'awaiting-registration' | 'rolling-back' | 'failed',
  string
>> = {
  'approved-desired': 'Approved. Not in effect yet.',
  'stopping-old': 'Restarting the resident.',
  'starting-new': 'Restarting the resident.',
  'awaiting-registration': 'Unknown.',
  'rolling-back': 'Undoing the change.',
  failed: 'Failed.',
};

/** The preview beside "Write access" for each outcome. The keys are the wire
 * words of `GRANT_OUTCOMES` in `trace-rows.ts`. An expired outcome's server reason
 * is never drawn: the sentence already says what happened. */
export const GRANT_OUTCOME_PREVIEW: Readonly<Record<'effective' | 'rolled-back' | 'stopped' | 'expired', string>> = {
  effective: 'On.',
  expired: 'Expired. Nothing changed. The model was told you were away.',
  'rolled-back': 'Undone. Nothing changed.',
  stopped: 'Failed. The resident stopped.',
};

/** The preview beside a title, from the line that used to stand under it as
 * a mark: a first sentence that only restates the title goes ("No answer.
 * Try again." under "No answer" reads "Try again."; "Stop was refused. It
 * was not understood." under "Stop refused" reads "It was not understood.").
 * Undefined when nothing is left, so the bubble is the title alone. */
export function recordPreview(title: string, said: string | undefined): string | undefined {
  const text = (said ?? '').trim();
  if (text === '') return undefined;
  const m = /^([^.]*)\.\s*([\s\S]*)$/.exec(text);
  if (m && sameWords(m[1]!, title)) return m[2] === '' ? undefined : m[2];
  return text;
}

/** Compare a sentence with a title, ignoring case, a passive "was" and the
 * contraction of "not". */
function sameWords(sentence: string, title: string): boolean {
  const norm = (t: string) => t.toLowerCase().replace(/n[’']t\b/g, ' not').replace(/ was /g, ' ').trim();
  return norm(sentence) === norm(title);
}

/** A write access reason the app has a sentence for, keyed by the exact text
 * the server writes. Any other reason goes behind the disclosure. */
export const GRANT_REASON_SENTENCE: Readonly<Record<string, string>> = {
  'harness-configuration-changed': 'The resident restarts with new settings.',
  [SANDBOX_UNAVAILABLE_SENTENCE]:
    'The sandbox is missing or out of date. Run the installer again on the computer.',
};

// The disclosure leads live in their own module, which imports nothing, so
// `refusals.ts` can read them without an import cycle through this module.
export { EXPLAIN_LEAD, type ExplainLead } from './explain-lead.js';
