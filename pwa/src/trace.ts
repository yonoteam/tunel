/**
 * Project stored records into conversation rows without modifying the stored
 * evidence. Preserve unfamiliar shapes as `raw` rows rather than silently
 * omitting records when a harness changes its output.
 * Claude record types and Codex thread-item types overlap, so the registry's
 * harness field selects their parser. Parse control-plane records identically
 * for either harness before applying harness-specific interpretation.
 */
import type { Harness } from './views/types.js';
import type { CoordinatorOrigin } from './model/types.js';
import {
  COMMAND_WORDS as REFUSED_COMMAND, REFUSAL_SENTENCE, own, refusalLabel, refusalLine,
  type RefusedCommand, type RefusalReason,
} from './model/refusals.js';
import { rowReasonSentence } from './model/server-words.js';
import { EXPLAIN_LEAD, SUB_AGENT_ERROR_LABEL, SUB_AGENT_NOTICE_LABEL, type NoteTitle } from './model/trace-words.js';

/** A record too large to draw, whether the control plane refused it or
 * stored it as an omission marker. */
const TOO_LARGE_TO_SHOW = 'Too large to show.';

/** The marker text an earlier build of the phone stored, in its own cache,
 * for a record whose parts it could not join. Matched, never drawn. */
const LEGACY_UNJOINED_TEXT = 'Part of this message went missing on the way, so it can’t be shown. It is kept in full.';

/** The request id prefix of the Claude shim's own context-usage requests
 * (`bin/harness/claude.rs`). */
const CONTEXT_REQUEST_PREFIX = 'tunel-ctx-';

export type { RefusedCommand, RefusalReason };

export type TraceItem =
  | {
      /** Compact parent link to delegated work. Prefer the sanitized item's
       * `status`, then `kind`. The tail sets `coalesced` to the number of earlier
       * consecutive links to this child represented by the row. */
      kind: 'nativeDelegation'; itemId: string; childIds: string[]; raw: unknown;
      status?: string; coalesced?: number;
    }
  | {
      /** Display prompt and result on the child's channel without a navigation
       * link, since the child conversation is already open. */
      kind: 'nativeActivity'; itemId: string; activity: string; status?: string;
      prompt?: string; result?: string; raw: unknown;
    }
  | { kind: 'nativeClaudeHistory'; items: TraceItem[]; source: unknown }
  | {
      /** Display a parent turn caused by this child's message as its answer
       * in the child pane. The `answered` text identifies that message, while
       * `itemUuid` identifies the parent record for row lookup. */
      kind: 'nativePeerTurn'; itemUuid: string; answered: string; items: TraceItem[]; source: unknown;
    }
  | {
      /** Set `author` only for inter-agent messages, using the agent path. */
      kind: 'text'; role: 'assistant' | 'user'; text: string; author?: string;
    }
  | {
      /** An answer moderation withheld. Carries no text: the operator chose
       * to show only that it was withheld, never the words. */
      kind: 'moderatedAnswer'; mode: WithheldMode;
    }
  | { kind: 'tool'; name: string; summary: string; detail: string }
  | { kind: 'result'; text: string }
  | {
      kind: 'spawnOutcome'; result: 'launched' | 'failed' | 'refused' | 'cancelled';
      eventId: string; operationId: string; childId?: string; reason?: string; raw: unknown;
    }
  | {
      /** The owner trace retains requests whose child source was unverified
       * even after attribution. Expose raw details without duplicating the
       * approval card in the child conversation. */
      kind: 'nativeSourceUnverified'; eventId: string; diagnostic: string; raw?: unknown;
    }
  | {
      /** `title` names a harness's own kind of note (Codex reasoning and
       * plans). `quoted` marks text the harness wrote (reasoning, plans,
       * warnings, config and deprecation notices); a note without it is
       * the app's own wording. */
      kind: 'note'; text: string; omittedBytes?: number; title?: NoteTitle; quoted?: true;
    }
  | {
      /** A compaction, drawn as one bubble. It comes only from Claude's
       * `compact_boundary`, Codex's `contextCompaction` item, or a
       * `compact_result` other than success (`failed`, with `record` the
       * status record). The rest of a compaction's records draw nothing, so
       * a compaction split across history pages can never draw two. The
       * summary record that follows a boundary is folded into it by
       * `foldCompactionSummaries`. */
      kind: 'compaction'; failed?: true; trigger?: string; preTokens?: number; postTokens?: number;
      durationMs?: number; at?: number; summary?: string; record?: unknown;
    }
  | {
      /** The summary a Claude compaction continues from. Never drawn on its
       * own: `foldCompactionSummaries` moves it into the compaction before it
       * and drops it when there is none. */
      kind: 'compactionSummary'; text: string;
    }
  | {
      /** A rejected Claude usage limit. `resetsAt` is in milliseconds. */
      kind: 'usageLimit'; resetsAt: number; record: unknown;
    }
  | {
      /** A record whose parts could not be joined on the phone. The server
       * still holds it whole, so returning to the chat asks for it again. */
      kind: 'unjoined'; omittedBytes: number;
    }
  | {
      /** The app-server's own thread-start boundary is distinct from a
       * control-plane lifecycle mark. Convert `createdAt` to milliseconds for
       * `at`, falling back to frame time when absent. */
      kind: 'sessionStarted'; at?: number;
    }
  | {
      /** Signal reasoning without readable text: Claude `thinking_tokens`,
       * empty thinking blocks, or Codex reasoning with empty summary and content.
       * The conversation's `drawnItems` in `session-tail.ts` selects a row or
       * gears animation from display preferences. Only Codex sets `phase` for
       * start and completion records. Preserve `raw` for unrecognized-row display. */
      kind: 'thinkingSignal';
      source: 'claude-tokens' | 'claude-block' | 'codex-reasoning';
      phase?: 'started' | 'completed';
      raw: unknown;
    }
  | {
      /** A record drawn as its JSON behind a disclosure. `label` names a
       * known kind of record (a sub-agent's notice or error) in place of the
       * unknown-record label; `lead` and `detail` replace the unknown-record
       * explanation for it. `text` is the record's compact JSON. */
      kind: 'raw'; text: string; label?: string; lead?: string; detail?: string;
    }
  | {
      kind: 'approval';
      requestId: string;
      toolName: string;
      displayName: string;
      description?: string;
      reason?: string;
      card: ApprovalCardView;
      suggestions: ApprovalSuggestion[];
    }
  | {
      kind: 'coordinatorMessage';
      messageId: string;
      text: string;
      direction: string;
      senderName: string;
      stage: string;
      coordinatorOrigin: CoordinatorOrigin;
    }
  | { kind: 'grantPhase'; operationId: string; phase: GrantPhase; reason?: string; raw: unknown }
  | {
      kind: 'grantOutcome'; operationId: string; outcome: GrantOutcome;
      generation?: string; revision?: string; reason?: string; raw: unknown;
    }
  | {
      kind: 'approvalResolved';
      requestId: string;
      outcome: ApprovalOutcome;
      reply?: string;
      /** Only allow outcomes carry this flag. False can mean no persistence
       * suggestion was offered, so the view must inspect the request's offers
       * before reporting whether a requested permission change was applied. */
      suggestionApplied?: boolean;
      /** Set true only when typed secret answers were omitted from this
       * resolution record. Otherwise the server omits the field. The harness
       * still receives the answer. On 27 August 2026, Codex 0.149.1 echoed no
       * answer into its item stream or resumed transcript, but stored it in
       * plaintext in its rollout. That measurement does not cover other versions
       * or harnesses. */
      answerWithheld?: boolean;
      /** Persist notes about the whole card even when a question's answer
       * is withheld. Notes belong to no individual question and cannot inherit
       * its secret flag. The operator chooses whether to include them. */
      note?: string;
    }
  | {
      kind: 'lifecycle';
      mark: MarkSubtype;
      /** Pair lifecycle tone with its label so both describe the same state:
       * live, ended, lost contact, or unchanged by a refusal. */
      tone: LifecycleTone;
      label: string;
      /** The field holds explanatory wording beside its subtype rather than in the view. */
      detail?: string;
      /** The control plane's reason for an unrequested lifecycle transition,
       * as the sentence the resident's row shows for the same prose. */
      reason?: string;
      /** A reason this build has no sentence for, verbatim. It never reaches
       * the mark's line; the view keeps it behind a disclosure. Exclusive with
       * `reason`. */
      unmapped?: string;
      /** The timestamp uses transition time from `state_since`, not record-write time.
       * Older records may omit it, requiring the frame timestamp as fallback. */
      at?: number;
    }
  | {
      /** Wrap transcript imports with provenance while reusing ordinary message
       * and tool rows. Imported tool calls must render like live calls with the
       * additional indication that Tunel reconstructed them afterwards. */
      kind: 'imported';
      item: TraceItem;
      /** The transcript's timestamp. The frame records import time, which
       * may be hours after the original event. */
      at?: number;
      /** The flag marks only the last row of a message stopped before a persisted reply.
       * Distinguish a missing reply from a reply merely awaiting delivery. */
      unanswered?: boolean;
    }
  | {
      /** Reconstruct a boundary of a terminal-held period from transcript evidence. */
      kind: 'importedBoundary';
      boundary: ImportedBoundary;
      label: string;
      detail?: string;
      /** A `keyboard_resume` boundary's count of lines that could not be
       * shown, as a sentence. The record's prose `reason` is never read: it
       * stays on the record and in the log. */
      reason?: string;
      at?: number;
    }
  | {
      /** Shim failures do not assert control-plane lifecycle transitions.
       * Keep them distinct from `lifecycle` while drawing a conversation boundary
       * to make resident problems, such as spool failures, visible. */
      kind: 'failure';
      subtype: ShimSubtype;
      label: string;
      /** The detail always explains the subtype in app prose, not only a label, so the
       * formatted boundary retains the information available in raw JSON. */
      detail: string;
      /** The field preserves occurrence-specific details such as binary, errno, or request,
       * when supplied by the record, verbatim, for the disclosure under the line. */
      reason?: string;
    };

/** Declare supported stored record types so `RECORD_READER` requires a reader
 * for every member. The control plane writes `tunel`, `imported`, and
 * `native_adapter_refused`. The shim forwards harness records. Preserve unknown
 * types as raw rows so later harness vocabulary remains visible. */
export type RecordType = 'system' | 'assistant' | 'user' | 'result' | 'rate_limit_event' | 'tool_progress' | 'tunel' | 'imported'
  | 'native_adapter_refused';

/** Mirror the `type: tunel` subtype namespace. Lifecycle and approval subtypes
 * use snake_case, unlike activity-map `ResidentState` words in kebab-case.
 * Preserve each wire spelling, including the kebab-case write-grant subtypes,
 * or durable records will not match their readers. */
export type TunelSubtype = MarkSubtype | ApprovalSubtype | ShimSubtype | WriteGrantSubtype
  | HiddenTunelSubtype | 'coordinator_message' | 'spawn_outcome' | 'native_delegation';

/** The type keeps hidden projection facts in `TUNEL_SUBTYPES` for conformance checks
 * even though they produce no conversation rows. */
type HiddenTunelSubtype = 'codex_turn_completed' | 'expiry_decline_delivered_to_codex' | 'expiry_correction_sent';

/** Each hidden subtype's test for drawing nothing. A record that fails it is
 * shown whole as a raw record. The Codex shim writes the two expiry records on
 * every expired approval; the card already says the approval expired. */
const HIDDEN_TUNEL_SUBTYPE: Record<HiddenTunelSubtype, (rec: Record<string, unknown>) => boolean> = {
  codex_turn_completed: (rec) => typeof rec.turn_id === 'string',
  expiry_decline_delivered_to_codex: () => true,
  expiry_correction_sent: () => true,
};

/** The type matches `request_record` and `resolved_record` in
 * `crates/tunel-cp/src/daemon/approvals.rs`. */
export type ApprovalSubtype = 'approval_request' | 'approval_resolved';

export type WriteGrantSubtype = 'write-grant-phase' | 'write-grant-outcome';
export const GRANT_PHASES = [
  'approved-desired', 'stopping-old', 'starting-new', 'awaiting-registration',
  'rolling-back', 'failed',
] as const;
export type GrantPhase = (typeof GRANT_PHASES)[number];
export const GRANT_OUTCOMES = ['effective', 'rolled-back', 'stopped', 'expired'] as const;
export type GrantOutcome = (typeof GRANT_OUTCOMES)[number];

/** Diagnostic subtypes written by the resident shim. */
export type ShimSubtype =
  | 'spool_overflow'
  | 'unknown_control_request'
  | 'harness_failed'
  | 'no_approval_channel'
  // App-server failures can leave a resident alive but unable to perform
  // requests. Keep diagnostics visible even when the session appears open.
  | 'harness_handshake_timeout'
  | 'harness_thread_unusable'
  | 'harness_request_timed_out'
  | 'harness_request_failed'
  | 'harness_request_not_sent'
  | 'harness_reply_unmatched'
  | 'harness_line_unreadable'
  | 'harness_history_unreadable'
  | 'message_undeliverable'
  | 'approval_answer_undeliverable'
  // Keep both adapters' stored spellings for failed approval delivery.
  // Their shared display wording describes the same failure without
  // changing either durable subtype.
  | 'approval_answer_not_addressable'
  | 'approval_answer_not_delivered'
  | 'steer_fell_back_to_turn_start'
  | 'unknown_server_request'
  | 'allowed_tools_not_applied'
  | 'harness_version_unmeasured'
  | 'harness_events_dropped'
  | 'harness_model_list_unreadable'
  | 'harness_history_items_unreadable'
  | 'coordinator_message_refused'
  | 'mcp_call_approval_not_delivered'
  | 'context_usage_unreadable'
  // The three ways a harness's output can end the resident.
  | 'harness_invalid_text'
  | 'harness_input_unavailable'
  | 'harness_line_too_large';

/** Provide labels, lines, occurrence details and leads for shim diagnostics.
 * These may be the only visible indication of a resident failing to start,
 * refusing gated calls without an approval channel, or losing spooled records.
 * The label is sentence case (the view draws it uppercase), `detail` is the
 * line under it, and `reason` names the record field kept verbatim behind the
 * disclosure, whose explanation opens with `lead`. `account` composes that
 * detail from several fields where no single field holds it. Requiring every
 * `ShimSubtype` in this table prevents newly added diagnostics from reaching
 * the phone without display wording. */
const SHIM_FAILURE: Record<
  ShimSubtype,
  {
    label: string;
    detail: string;
    lead: string;
    /** Select the record field containing occurrence-specific details. */
    reason?: string;
    /** Compose details from multiple fields only when `reason` is absent.
     * Return undefined for missing source values rather than inventing loss counts. */
    account?: (rec: Record<string, unknown>) => string | undefined;
  }
> = {
  harness_handshake_timeout: {
    label: 'Did not start',
    detail: 'Didn’t start. Try again.',
    lead: 'The harness did not answer its startup handshake.',
    reason: 'detail',
  },
  harness_thread_unusable: {
    label: 'No resident',
    detail: 'No resident to work in. Restart the resident.',
    lead: 'The harness started without a usable thread.',
    reason: 'detail',
  },
  harness_request_timed_out: {
    label: 'No answer',
    detail: 'No answer. Try again.',
    lead: 'The harness did not answer a request.',
    reason: 'detail',
  },
  harness_request_failed: {
    label: 'Request refused',
    detail: 'Request refused.',
    lead: 'The harness refused a request with this error.',
    reason: 'error',
  },
  harness_request_not_sent: {
    label: 'Not sent',
    detail: 'Couldn’t reach the harness.',
    lead: 'A request could not be written to the harness.',
    reason: 'error',
  },
  harness_reply_unmatched: {
    label: 'Unexpected answer',
    detail: 'Unexpected answer.',
    lead: 'The harness answered a request that was no longer waiting.',
    // The Codex shim names the unmatched reply by its request id.
    reason: 'id',
  },
  harness_history_unreadable: {
    // The same boundary as an unreadable imported transcript, so the same
    // words. Its `detail` names Codex internals the operator cannot act on and
    // is not drawn, so there is nothing to disclose and no lead.
    label: 'Picked up',
    detail: 'The terminal part could not be shown.',
    lead: '',
  },
  harness_line_unreadable: {
    label: 'Unreadable',
    detail: 'A message could not be read.',
    lead: 'The harness wrote a line that is not valid JSON.',
    reason: 'raw',
  },
  message_undeliverable: {
    // Attribute the failure to the operator's undelivered message rather
    // than describing it only as a harness problem.
    label: 'Message not delivered',
    detail: 'Send it again.',
    lead: 'A typed message could not be delivered to the harness.',
    reason: 'detail',
  },
  approval_answer_undeliverable: {
    label: 'Answer not delivered',
    detail: 'Your choice didn’t reach the question.',
    lead: 'An answer to a card could not be delivered to the harness.',
    reason: 'detail',
  },
  approval_answer_not_delivered: {
    // Match `approval_answer_undeliverable`: these adapter-specific subtypes
    // represent the same failure and must not imply different outcomes.
    label: 'Answer not delivered',
    detail: 'Your choice didn’t reach the question.',
    lead: 'An answer to a card could not be delivered to the harness.',
    reason: 'error',
  },
  approval_answer_not_addressable: {
    // Delivery succeeded, but a question without an id cannot be addressed in
    // the harness's question-id map. Substituting another id would misattribute
    // the answer. Report the partial loss explicitly because the control-plane
    // resolution alone would imply the whole answer arrived.
    label: 'Part not delivered',
    detail: 'One of your answers had nowhere to go.',
    lead: 'One answer named a question the harness had no id for.',
    reason: 'detail',
  },
  steer_fell_back_to_turn_start: {
    // The message arrived after the turn ended and started a new turn.
    // Distinguish this successful delivery from redirecting work still in progress.
    label: 'After the turn',
    detail: 'The turn had ended, so your message started a new one.',
    lead: 'Steering failed because the turn had ended. The message started a new turn.',
    reason: 'error',
  },
  unknown_server_request: {
    label: 'Question not shown',
    detail: 'A question could not be shown.',
    lead: 'The harness sent a request this app cannot show. It was refused.',
    reason: 'method',
  },
  allowed_tools_not_applied: {
    // Keep the durable subtype for conformance, although `RECORD_READER.tunel`
    // deliberately suppresses its stored records.
    label: 'Allowlist ignored',
    detail: 'This harness has no tool allowlist. The setting did nothing here.',
    lead: 'The harness does not support a tool allowlist.',
    reason: 'detail',
  },
  harness_version_unmeasured: {
    // Unknown harness versions still display children. This diagnostic helps
    // investigate incorrect display without hiding those children.
    label: 'Untested version',
    detail: 'Untested harness version. Sub-agents may be shown wrongly.',
    lead: 'This harness version has not been measured against this app.',
    reason: 'version',
  },
  harness_events_dropped: {
    label: 'Messages missing',
    detail: 'Some early messages from the harness are missing.',
    lead: 'Events that arrived before the thread existed were dropped.',
    reason: 'detail',
  },
  no_approval_channel: {
    label: 'Cannot ask you',
    detail: 'Questions are off. Tools that need approval are refused.',
    lead: 'The harness has no approval channel, so approval requests are refused.',
    reason: 'detail',
  },
  harness_failed: {
    label: 'Did not start',
    detail: 'Couldn’t start. Try again.',
    lead: 'The harness process could not be started.',
    reason: 'error',
  },
  spool_overflow: {
    label: 'Records lost',
    detail: 'Some messages were lost.',
    lead: 'The spool overflowed and dropped records.',
    // Preserve `report_drops`'s `dropped_records`, `dropped_bytes`, and
    // `spool_max_bytes`: they quantify loss and capacity, information that a
    // fixed explanation alone would omit.
    account: (rec) => {
      const records = count(rec.dropped_records);
      const bytes = count(rec.dropped_bytes);
      const held = count(rec.spool_max_bytes);
      if (records === undefined || bytes === undefined || held === undefined) return undefined;
      return (
        `${records} ${plural(records, 'record')} and ${bytes} ${plural(bytes, 'byte')} ` +
        `lost. At most ${held} ${plural(held, 'byte')} can wait.`
      );
    },
  },
  unknown_control_request: {
    label: 'Not understood',
    detail: 'Request not understood.',
    lead: 'The harness asked for something the adapter does not understand. It was refused.',
    reason: 'detail',
  },
  harness_model_list_unreadable: {
    label: 'Models not listed',
    detail: 'No model list.',
    lead: 'The harness answered the model list request without a list.',
    reason: 'detail',
  },
  harness_history_items_unreadable: {
    label: 'History incomplete',
    detail: 'Some earlier messages could not be shown.',
    lead: 'History rows without an item were skipped on resume.',
    reason: 'detail',
  },
  coordinator_message_refused: {
    label: 'Message refused',
    detail: 'A message to another resident was refused.',
    lead: 'The harness refused a message from a coordinator.',
    reason: 'detail',
  },
  mcp_call_approval_not_delivered: {
    label: 'Answer not delivered',
    detail: 'Your answer did not arrive.',
    lead: 'An answer to a tool approval could not be delivered to the harness.',
    reason: 'error',
  },
  context_usage_unreadable: {
    label: 'Context not read',
    detail: 'The context size could not be read.',
    lead: 'The harness answered the context poll in a shape that could not be read.',
    reason: 'detail',
  },
  harness_invalid_text: {
    label: 'Stopped',
    detail: 'A message could not be read.',
    lead: 'The resident stopped because the harness wrote invalid text.',
    reason: 'detail',
  },
  harness_input_unavailable: {
    label: 'Stopped',
    detail: 'Messages are no longer accepted.',
    lead: 'The resident stopped because the harness stopped reading its input.',
    reason: 'detail',
  },
  harness_line_too_large: {
    label: 'Stopped',
    detail: 'Something could not be read.',
    lead: 'The resident stopped because the harness output passed a limit.',
    reason: 'detail',
  },
};

/** The sentence that opens a failure's disclosure, before the record's own
 * detail. Empty for a failure that draws no disclosure. */
export function failureLead(subtype: ShimSubtype): string {
  return SHIM_FAILURE[subtype].lead;
}

const isShimSubtype = (v: unknown): v is ShimSubtype =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(SHIM_FAILURE, v);

/** Imported boundaries are not control-plane transitions. Infer
 * `keyboard_resume` from transcript timestamps. The `unreadable` boundary
 * describes reconstruction failure, not a change in the session's state. */
export type ImportedBoundary = 'keyboard_resume' | 'unreadable';

const IMPORTED_BOUNDARY: Record<ImportedBoundary, { label: string }> = {
  keyboard_resume: { label: 'Continued in the terminal' },
  // Explicitly mark unreadable history so the resumed conversation cannot
  // appear to contain the entire terminal-held period.
  unreadable: { label: 'Picked up' },
};

/** The line under an unreadable boundary, chosen by the server's closed
 * `cause` word. An absent cause (an older control plane), a word from a later
 * server, or a value that is not a word reads as the generic line. */
const UNREADABLE_CAUSE_LINE: Record<string, string> = {
  too_large: 'The terminal part is too long to show.',
};
const UNREADABLE_LINE = 'The terminal part could not be shown.';

const isImportedBoundary = (v: unknown): v is ImportedBoundary =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(IMPORTED_BOUNDARY, v);

/** Mirror transition subtypes from `MarkDetail::SUBTYPES` in
 * `crates/tunel-cp/src/lifecycle.rs`. Exclude `refused`, which changes no
 * session state and is rendered by `refusalItem` using `command` and `because`.
 * The full mark vocabulary is `MarkSubtype`, within `TunelSubtype`.
 * Mirror the flat wire representation, not the nested registry `MarkKind`
 * stored while a lifecycle marker is pending. Wire `command` and `because`
 * are beside `subtype`, not inside it. Keep paired Rust and TypeScript edits
 * until both derive from one schema. Unknown durable subtypes remain raw
 * and readable rather than disappearing. */
export type LifecycleMark =
  | 'handed_off'
  | 'picked_up'
  | 'resumed'
  | 'interrupted'
  | 'stopped'
  | 'exited'
  | 'unreachable';

/** Publish the server mark subtype in `data-lifecycle`, including refusals,
 * so tests and agents can inspect it independently of display prose. */
export type MarkSubtype = LifecycleMark | 'refused';

/** Distinguish uncertain death (`lost`) from confirmed termination (`ended`).
 * Refusals use `unchanged` because they perform no transition and must not
 * imply a stop. They use a neutral hollow dot. Reserve the alarm color for
 * lost contact so operators can identify sessions needing investigation. */
export type LifecycleTone = 'live' | 'ended' | 'lost' | 'unchanged';

/** Describe ordered operations accurately: `interrupted` is recorded even if
 * its kill fails, while `resumed` and `picked_up` are recorded when relaunch
 * is ordered, before harness output. Wording must not claim a completed
 * relaunch where only the instruction is recorded. */
const LIFECYCLE: Record<LifecycleMark, { tone: LifecycleTone; label: string; detail?: string }> = {
  // Explain the unrecorded terminal period, not only the handoff state change.
  handed_off: {
    tone: 'ended',
    label: 'Handed off',
    detail: 'Anything said there is not recorded here until it is picked back up.',
  },
  picked_up: { tone: 'live', label: 'Picked up' },
  resumed: { tone: 'live', label: 'Resumed' },
  interrupted: { tone: 'live', label: 'Relaunched' },
  stopped: { tone: 'ended', label: 'Stopped' },
  // Distinguish unrequested process exit from an operator-requested stop.
  exited: { tone: 'ended', label: 'Ended' },
  unreachable: { tone: 'lost', label: 'Lost contact' },
};

const isLifecycleMark = (v: unknown): v is LifecycleMark =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(LIFECYCLE, v);

/** Derive refusal vocabularies from their display tables so removed entries
 * cannot remain in a separate list. The test `pwa/test/vectors.test.ts`
 * compares them with Rust to detect cross-language drift. */
export const REFUSED_COMMANDS: readonly RefusedCommand[] =
  Object.keys(REFUSED_COMMAND) as RefusedCommand[];

export const REFUSAL_REASONS: readonly RefusalReason[] =
  Object.keys(REFUSAL_SENTENCE) as RefusalReason[];

/** The type matches `ApprovalCard` in `crates/tunel-cp/src/approval.rs`. The wire tag is
 * `card`, with snake_case variant names from serde. */
export type ApprovalCardView =
  | { card: 'permission'; input: unknown }
  | { card: 'plan'; plan: string }
  | { card: 'question'; questions: ApprovalQuestionView[] }
  | {
      card: 'write_grant'; operationId: string; ownerId: string; ownerGeneration: string;
      reason: string; requestedRoot: string; effectiveRevision: string; desiredRevision: string;
      approvedReadonlyPins: string[]; permanentExclusions: string[]; warnings: GrantWarningView[];
      harness: Harness; resumableSession: string; ownerScope: string; consequence: string;
    };

export type GrantWarningView =
  | { warning: 'other-workspace'; details: { residentId: string; root: string } }
  | { warning: 'sensitive-pins'; details: string[] }
  | { warning: 'home-or-root' }
  | { warning: 'permanent-exclusions' }
  | { warning: 'general-expansion' };

export interface ApprovalQuestionView {
  header: string;
  question: string;
  multiSelect: boolean;
  /** The client supplies free-text entry when requested. Codex marks this
   * per question, while Claude `AskUserQuestion` assumes the client provides
   * Other automatically. Dropping this flag would remove the offered input. */
  isOther: boolean;
  /** The client uses password input for secret free-text answers. Text entry is
   * available without options, or with `isOther` on a single-question card. */
  isSecret: boolean;
  options: { label: string; description: string }[];
}

/** Return `raw` unchanged: the server compares the whole suggestion with
 * the harness's original offer. Only the button's `label` is derived. */
export interface ApprovalSuggestion {
  label: string;
  raw: unknown;
}

const CLIP = 80;

/** Select identifying input fields for one-line tool summaries. */
const IDENTIFYING: Record<string, string> = {
  Read: 'file_path',
  Write: 'file_path',
  Edit: 'file_path',
  Bash: 'command',
  Grep: 'pattern',
  Glob: 'pattern',
  Task: 'description',
};

function raw(v: unknown): Extract<TraceItem, { kind: 'raw' }> {
  return { kind: 'raw', text: JSON.stringify(v) };
}

/** Claude sidechain records arrive in native attribution receipts. Require
 * the typed envelope and matching session and agent ids before Claude parsing.
 * Keep malformed or lookalike receipts visible as full raw JSON. */
function nativeClaudeHistory(body: unknown): TraceItem[] | undefined {
  if (!isObj(body) || !isObj(body.raw) || body.raw.method !== 'native/claude-history') return undefined;
  const params = body.raw.params;
  if (typeof body.event_id !== 'string' || body.event_id.trim() === '' || !isObj(params)) return [raw(body)];
  const sessionId = params.sessionId;
  const agentId = params.agentId;
  const item = params.item;
  if (typeof sessionId !== 'string' || sessionId.trim() === ''
    || typeof agentId !== 'string' || agentId.trim() === '' || !isObj(item)
    || (item.type !== 'assistant' && item.type !== 'user')
    || typeof item.uuid !== 'string' || item.uuid.trim() === ''
    || item.sessionId !== sessionId || item.agentId !== agentId || item.isSidechain !== true
    || !isObj(item.message) || !Array.isArray(item.message.content) || item.message.content.length === 0) {
    return [raw(body)];
  }
  const role = item.type;
  // As on the live Claude path, unmarked user records are harness context.
  // Only `tunel_origin: operator` attributes words to the operator.
  const items = blocks(item, role, role === 'user' && item.tunel_origin !== 'operator');
  if (items.length === 1 && items[0]?.kind === 'raw') return [raw(body)];
  return [{ kind: 'nativeClaudeHistory', items, source: body }];
}

/** Recognize `persist_native_projection` envelopes by `event_id` and
 * `raw: { method, params }`. The tail excludes every such receipt from parent
 * conversations regardless of method. */
export function isNativeReceipt(body: unknown): body is NativeReceipt {
  return isObj(body) && typeof body.event_id === 'string' && isObj(body.raw)
    && typeof body.raw.method === 'string' && isObj(body.raw.params);
}

interface NativeReceipt {
  event_id: string;
  raw: { method: string; params: Record<string, unknown> } & Record<string, unknown>;
}

function agentMessageText(content: unknown): string | undefined {
  if (!Array.isArray(content)) return undefined;
  const parts = content.filter((block): block is { text: string } =>
    isObj(block) && block.type === 'input_text' && typeof block.text === 'string');
  return parts.length > 0 ? parts.map((block) => block.text).join('\n') : undefined;
}

function peerNoticeBodies(notice: Record<string, unknown>): string | undefined {
  if (isObj(notice.origin) && typeof notice.origin.body === 'string') return notice.origin.body;
  const content = isObj(notice.message) ? notice.message.content : undefined;
  if (typeof content !== 'string') return undefined;
  const bodies: string[] = [];
  const tag = /<agent-message from="[^"]*">\n([\s\S]*?)\n<\/agent-message>/g;
  let found: RegExpExecArray | null;
  while ((found = tag.exec(content))) bodies.push(found[1] ?? '');
  return bodies.length > 0 ? bodies.join('\n') : undefined;
}

/** Parse `native/claude-peer-turn` only when its item is a root transcript
 * record for the named session and its notice is an `isMeta` user record
 * identifying the verified child. Other shapes remain raw rather than
 * acquiring a conversational author. */
function nativePeerTurn(body: NativeReceipt): TraceItem[] | undefined {
  const { params } = body.raw;
  const item = params.item;
  const notice = params.notice;
  if (!isObj(item) || !isObj(notice)) return [raw(body)];
  const sessionId = params.sessionId;
  const agentId = params.agentId;
  if (typeof sessionId !== 'string' || sessionId === '' || typeof agentId !== 'string' || agentId === '') return [raw(body)];
  if (typeof item.uuid !== 'string' || item.uuid === '' || item.isSidechain === true
    || (item.agentId !== undefined && item.agentId !== null)
    || (item.sessionId !== undefined && item.sessionId !== sessionId)
    || (item.session_id !== undefined && item.session_id !== sessionId)
    || (item.type !== 'assistant' && item.type !== 'user' && item.type !== 'result')) return [raw(body)];
  if (notice.isMeta !== true || notice.type !== 'user'
    || (isObj(notice.origin) && notice.origin.from !== undefined && notice.origin.from !== agentId)) return [raw(body)];
  const answered = peerNoticeBodies(notice);
  if (answered === undefined) return [raw(body)];
  // These user records supply tool results to the parent, not operator
  // input. Render them as context, as on the live path without an operator marker.
  const items = item.type === 'user' ? blocks(item, 'user', true) : toTraceItems(item);
  if (items.length === 1 && items[0]?.kind === 'raw') return [raw(body)];
  return [{ kind: 'nativePeerTurn', itemUuid: item.uuid, answered, items, source: body }];
}

// Child receipts display in the child's pane. For `native/collaboration`,
// hierarchical author and recipient paths distinguish the child's reply from
// its task. The `native/delegation-detail` method displays prompt and result
// here rather than in the parent. Receipts with `params.item`, including
// `native/history` and item start/completion, reuse the Codex item parser.
// Suppress validated bookkeeping only. Keep goal, usage, failure, unknown, and
// detail-bearing success notifications inspectable in labelled raw disclosures.
function nativeReceipt(body: NativeReceipt, harness: Harness): TraceItem[] {
  const { method, params } = body.raw;
  if (method === 'native/claude-peer-turn') return nativePeerTurn(body) ?? [raw(body)];
  if (method === 'native/collaboration') {
    const item = params.item;
    if (!isObj(item) || item.type !== 'agent_message'
      || typeof item.author !== 'string' || item.author === ''
      || typeof item.recipient !== 'string' || item.recipient === '') return [raw(body)];
    const text = agentMessageText(item.content);
    if (text === undefined) return [raw(body)];
    const depth = (path: string) => path.split('/').filter(Boolean).length;
    const role = depth(item.author) > depth(item.recipient) ? 'assistant' : 'user';
    return [{ kind: 'text', role, text, author: item.author }];
  }
  if (method === 'native/delegation-detail') {
    const item = params.item;
    if (!isObj(item) || typeof item.id !== 'string' || typeof item.type !== 'string') return [raw(body)];
    const states = isObj(item.agentsStates) ? Object.values(item.agentsStates) : [];
    const stateStatus = states.length === 1 && isObj(states[0]) && typeof states[0].status === 'string'
      ? states[0].status : undefined;
    const status = typeof item.status === 'string' ? item.status : stateStatus;
    return [{
      kind: 'nativeActivity', itemId: item.id, activity: item.type,
      ...(status !== undefined ? { status } : {}),
      ...(typeof item.prompt === 'string' ? { prompt: item.prompt } : {}),
      ...(typeof item.result === 'string' ? { result: item.result } : {}),
      raw: body,
    }];
  }
  if (isObj(params.item)) {
    if (harness === 'codex') return codexItem(params.item, body);
    return [raw(body)];
  }
  if (harmlessChildNotification(method, params)) return [];
  if (method === 'error') {
    const message = isObj(params.error) && typeof params.error.message === 'string'
      ? params.error.message : undefined;
    // The message is inside the record, behind the disclosure.
    return [{
      ...raw(body), label: SUB_AGENT_ERROR_LABEL, lead: EXPLAIN_LEAD['sub-agent-error'],
      detail: JSON.stringify(body, null, 2),
    }];
  }
  return [{
    ...raw(body), label: SUB_AGENT_NOTICE_LABEL, lead: EXPLAIN_LEAD['sub-agent-notice'],
    detail: `method: ${method}\n${JSON.stringify(body, null, 2)}`,
  }];
}

function onlyKeys(value: Record<string, unknown>, keys: readonly string[]): boolean {
  return Object.keys(value).every(key => keys.includes(key));
}

function harmlessThreadStatus(value: unknown): boolean {
  return isObj(value) && onlyKeys(value, ['type'])
    && (value.type === 'idle' || value.type === 'notLoaded');
}

function harmlessReadState(params: Record<string, unknown>): boolean {
  return onlyKeys(params, ['threadId', 'readState'])
    && typeof params.threadId === 'string' && params.threadId !== ''
    && isObj(params.readState);
}

/** The predicate identifies stored Codex warnings to hide for experimental features Tunel enables.
 * Codex repeats the warning in every thread, including children, but it
 * offers the operator no action for features Tunel requires.
 * Match the condition's opening words rather than a changing feature list.
 * The resident also suppresses new copies at harness startup. */
function isUnstableFeaturesWarning(method: string, params: Record<string, unknown>): boolean {
  return method === 'warning' && typeof params.message === 'string'
    && params.message.startsWith('Under-development features enabled');
}

/** A lifecycle method can still contain errors, transcript, or future fields.
 * Suppress only validated bookkeeping shapes and retain other details as raw
 * disclosures, except the explicitly suppressed experimental-feature warning. */
function harmlessChildNotification(method: string, params: Record<string, unknown>): boolean {
  if (isUnstableFeaturesWarning(method, params)) return true;
  if (method === 'thread/status/changed') {
    return onlyKeys(params, ['threadId', 'status'])
      && typeof params.threadId === 'string' && params.threadId !== ''
      && harmlessThreadStatus(params.status);
  }
  if (method === 'thread/readState/changed') return harmlessReadState(params);
  if (method === 'thread/goal/cleared') {
    return onlyKeys(params, ['threadId'])
      && typeof params.threadId === 'string' && params.threadId !== '';
  }
  if (method === 'turn/started') {
    const turn = params.turn;
    return onlyKeys(params, ['threadId', 'turn'])
      && typeof params.threadId === 'string' && params.threadId !== '' && isObj(turn)
      && onlyKeys(turn, ['id', 'items', 'itemsView', 'status', 'error', 'startedAt', 'completedAt', 'durationMs'])
      && typeof turn.id === 'string' && turn.id !== ''
      && (turn.status === undefined || turn.status === 'inProgress')
      && (turn.error === undefined || turn.error === null)
      && (turn.items === undefined || (Array.isArray(turn.items) && turn.items.length === 0))
      && (turn.itemsView === undefined || turn.itemsView === 'notLoaded' || turn.itemsView === 'summary' || turn.itemsView === 'full')
      && [turn.startedAt, turn.completedAt, turn.durationMs].every(value => value === undefined || value === null
        || (typeof value === 'number' && Number.isFinite(value) && value >= 0));
  }
  if (method === 'thread/started') {
    const thread = params.thread;
    return onlyKeys(params, ['threadId', 'thread']) && isObj(thread)
      && onlyKeys(thread, ['id', 'status', 'preview', 'turns'])
      && typeof thread.id === 'string' && thread.id !== ''
      && (params.threadId === undefined || params.threadId === thread.id)
      && (thread.status === undefined || harmlessThreadStatus(thread.status))
      && (thread.preview === undefined || thread.preview === '')
      && (thread.turns === undefined || (Array.isArray(thread.turns) && thread.turns.length === 0));
  }
  if (method === 'mcpServer/startupStatus/updated') {
    return Object.keys(params).every(key => ['threadId', 'name', 'status', 'error', 'failureReason'].includes(key))
      && (typeof params.threadId === 'string' || params.threadId === null)
      && typeof params.name === 'string'
      && (params.status === 'starting' || params.status === 'ready')
      && params.error === null && params.failureReason === null;
  }
  if (method === 'turn/completed') {
    const turn = params.turn;
    return Object.keys(params).every(key => key === 'threadId' || key === 'turn')
      && typeof params.threadId === 'string' && isObj(turn)
      && Object.keys(turn).every(key => ['id', 'items', 'itemsView', 'status', 'error', 'startedAt', 'completedAt', 'durationMs'].includes(key))
      && typeof turn.id === 'string' && turn.status === 'completed' && turn.error === null
      && Array.isArray(turn.items) && turn.items.length === 0
      && (turn.itemsView === 'notLoaded' || turn.itemsView === 'summary' || turn.itemsView === 'full')
      && [turn.startedAt, turn.completedAt, turn.durationMs].every(value => value === null
        || (typeof value === 'number' && Number.isFinite(value) && value >= 0));
  }
  return false;
}

function clip(s: string): string {
  const flat = s.replace(/\s+/g, ' ').trim();
  return flat.length <= CLIP ? flat : `${flat.slice(0, CLIP - 1)}…`;
}

function toolSummary(name: string, input: unknown): string {
  if (input === null || typeof input !== 'object') return name;
  const obj = input as Record<string, unknown>;
  // Check own properties on the tool table too, even though its string-only
  // caller already rejects prototype functions, keeping wire-key lookups
  // consistent as tables change.
  const named = own(IDENTIFYING, name);
  let v: unknown = named !== undefined ? obj[named] : undefined;
  // For unknown tools or missing identifying fields, use the first string
  // value in key order to retain context beyond the tool name.
  if (typeof v !== 'string') v = Object.values(obj).find((x) => typeof x === 'string');
  return typeof v === 'string' ? `${name}: ${clip(v)}` : name;
}

/**
 * Preserve multiline commands and file contents as text under their input
 * keys. JSON stringification would escape newlines and obscure inspection.
 * Share this rendering with approval cards so proposed and traced tool inputs
 * cannot acquire different presentations.
 */
export function detailOf(input: unknown): string {
  if (input === null || typeof input !== 'object') return JSON.stringify(input ?? null);
  const parts: string[] = [];
  for (const [k, v] of Object.entries(input as Record<string, unknown>)) {
    parts.push(typeof v === 'string' ? `${k}:\n${v}` : `${k}: ${JSON.stringify(v)}`);
  }
  return parts.join('\n\n');
}

function resultBlockText(content: unknown): string {
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content
      .map((c) => {
        const blk = (c ?? {}) as Record<string, unknown>;
        return typeof blk.text === 'string' ? blk.text : JSON.stringify(c);
      })
      .join('\n');
  }
  return JSON.stringify(content ?? null);
}

/**
 * Claude user-role blocks include both operator input and harness-injected
 * context, such as skills. The control plane marks operator records through
 * `deliver_chat` with `tunel_origin: operator`. Callers set `textAsContext`
 * for unmarked records so injected context displays collapsed rather than
 * being attributed to the operator.
 */
function blocks(
  rec: Record<string, unknown>,
  role: 'assistant' | 'user',
  textAsContext = false,
): TraceItem[] {
  const msg = rec.message as Record<string, unknown> | undefined;
  const content = msg?.content;
  if (!Array.isArray(content)) return [raw(rec)];
  const out: TraceItem[] = [];
  for (const b of content) {
    const blk = (b ?? {}) as Record<string, unknown>;
    if (blk.type === 'thinking' && typeof blk.thinking === 'string') {
      // Claude can send a thinking signature with no text. Emit a signal
      // instead of an empty reasoning disclosure.
      if (blk.thinking.trim() === '') out.push({ kind: 'thinkingSignal', source: 'claude-block', raw: b });
      else out.push({ kind: 'tool', name: 'thinking', summary: `thinking: ${clip(blk.thinking.split('\n')[0] ?? '')}`, detail: blk.thinking });
    } else if (blk.type === 'text' && typeof blk.text === 'string') {
      if (textAsContext) {
        const firstLine = blk.text.split('\n')[0] ?? '';
        out.push({
          kind: 'tool',
          name: 'context',
          summary: `context: ${clip(firstLine)}`,
          detail: blk.text,
        });
      } else {
        out.push({ kind: 'text', role, text: blk.text });
      }
    } else if (blk.type === 'tool_use') {
      const name = typeof blk.name === 'string' ? blk.name : 'tool';
      out.push({
        kind: 'tool',
        name,
        summary: toolSummary(name, blk.input),
        detail: detailOf(blk.input),
      });
    } else if (blk.type === 'tool_result') {
      const text = resultBlockText(blk.content);
      out.push({ kind: 'tool', name: 'result', summary: `result: ${clip(text)}`, detail: text });
    } else {
      out.push(raw(b));
    }
  }
  // Preserve empty or unknown content arrays as raw records instead of
  // silently removing the record.
  return out.length > 0 ? out : [raw(rec)];
}

const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

/** Through `serde_json::json!`,
 * an `Option<String>::None` becomes explicit null rather than an omitted key. */
function optionalString(v: unknown): string | undefined {
  return typeof v === 'string' ? v : undefined;
}

/** A failure's occurrence detail as text. Most fields are strings, but some
 * are numbers: the Codex shim names an unmatched reply by its JSON-RPC request
 * id, which it writes as an integer. */
function detailText(v: unknown): string | undefined {
  if (typeof v === 'string') return v;
  return typeof v === 'number' && Number.isFinite(v) ? String(v) : undefined;
}

/** The function uses only finite recorded numbers for loss reporting. Missing or invalid
 * source counts must not produce an invented quantity. */
function count(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}

function plural(n: number, noun: string): string {
  return n === 1 ? noun : `${noun}s`;
}

function validateOption(v: unknown): { label: string; description: string } | null {
  if (!isObj(v)) return null;
  if (typeof v.label !== 'string') return null;
  if (v.description !== undefined && typeof v.description !== 'string') return null;
  return { label: v.label, description: typeof v.description === 'string' ? v.description : '' };
}

function validateQuestion(v: unknown): ApprovalQuestionView | null {
  if (!isObj(v)) return null;
  if (typeof v.question !== 'string') return null;
  if (v.header !== undefined && typeof v.header !== 'string') return null;
  if (v.multi_select !== undefined && typeof v.multi_select !== 'boolean') return null;
  // Non-secret questions omit `is_secret`, as do older cards. Default
  // absence to false but reject an explicitly invalid type.
  if (v.is_secret !== undefined && typeof v.is_secret !== 'boolean') return null;
  // The same rule for `is_other`, which decides whether a typed answer is
  // offered: a mistyped flag read as false would hide that answer silently.
  if (v.is_other !== undefined && typeof v.is_other !== 'boolean') return null;
  if (v.options !== undefined && !Array.isArray(v.options)) return null;
  const options: { label: string; description: string }[] = [];
  for (const o of (v.options as unknown[] | undefined) ?? []) {
    const opt = validateOption(o);
    if (!opt) return null;
    options.push(opt);
  }
  return {
    header: typeof v.header === 'string' ? v.header : '',
    question: v.question,
    multiSelect: typeof v.multi_select === 'boolean' ? v.multi_select : false,
    // Older cards and false values can omit this flag.
    isOther: typeof v.is_other === 'boolean' ? v.is_other : false,
    isSecret: typeof v.is_secret === 'boolean' ? v.is_secret : false,
    options,
  };
}

function stringArray(v: unknown): string[] | null {
  return Array.isArray(v) && v.every((item) => typeof item === 'string') ? [...v] : null;
}

function validateGrantWarning(v: unknown): GrantWarningView | null {
  if (!isObj(v)) return null;
  switch (v.warning) {
    case 'other-workspace':
      if (!isObj(v.details) || typeof v.details.resident_id !== 'string'
        || typeof v.details.root !== 'string') return null;
      return { warning: 'other-workspace', details: {
        residentId: v.details.resident_id, root: v.details.root,
      } };
    case 'sensitive-pins': {
      const details = stringArray(v.details);
      return details ? { warning: 'sensitive-pins', details } : null;
    }
    case 'home-or-root':
    case 'permanent-exclusions':
    case 'general-expansion':
      return v.details === undefined ? { warning: v.warning } : null;
    default:
      return null;
  }
}

/** Validate every card field used in an authority decision. Return null for
 * incomplete shapes so the caller shows the whole record raw instead of
 * offering approval based on missing information. */
function validateCard(v: unknown): ApprovalCardView | null {
  if (!isObj(v)) return null;
  switch (v.card) {
    case 'permission':
      if (!('input' in v)) return null;
      return { card: 'permission', input: v.input };
    case 'plan':
      if (typeof v.plan !== 'string') return null;
      return { card: 'plan', plan: v.plan };
    case 'question': {
      if (!Array.isArray(v.questions)) return null;
      const questions: ApprovalQuestionView[] = [];
      for (const q of v.questions) {
        const qv = validateQuestion(q);
        if (!qv) return null;
        questions.push(qv);
      }
      return { card: 'question', questions };
    }
    case 'write_grant': {
      const strings = [
        'operation_id', 'owner_id', 'owner_generation', 'reason', 'requested_root',
        'effective_revision', 'desired_revision', 'resumable_session', 'owner_scope', 'consequence',
      ] as const;
      if (!strings.every((field) => typeof v[field] === 'string')) return null;
      if (v.harness !== 'claude-code' && v.harness !== 'codex') return null;
      const approvedReadonlyPins = stringArray(v.approved_readonly_pins);
      const permanentExclusions = stringArray(v.permanent_exclusions);
      if (!approvedReadonlyPins || !permanentExclusions || !Array.isArray(v.warnings)) return null;
      const warnings: GrantWarningView[] = [];
      for (const warning of v.warnings) {
        const parsed = validateGrantWarning(warning);
        if (!parsed) return null;
        warnings.push(parsed);
      }
      return {
        card: 'write_grant', operationId: v.operation_id as string,
        ownerId: v.owner_id as string, ownerGeneration: v.owner_generation as string,
        reason: v.reason as string, requestedRoot: v.requested_root as string,
        effectiveRevision: v.effective_revision as string, desiredRevision: v.desired_revision as string,
        approvedReadonlyPins, permanentExclusions, warnings,
        harness: v.harness, resumableSession: v.resumable_session as string,
        ownerScope: v.owner_scope as string, consequence: v.consequence as string,
      };
    }
    default:
      return null;
  }
}

function parseCoordinatorMessage(rec: Record<string, unknown>): TraceItem | null {
  const requiredStrings = [
    'message_id', 'exchange_id', 'sender_name', 'recipient_name', 'direction', 'text', 'stage',
  ] as const;
  if (!requiredStrings.every((field) => typeof rec[field] === 'string')) return null;
  if (typeof rec.timestamp_ms !== 'number' || !Number.isFinite(rec.timestamp_ms)) return null;
  if (rec.projection_id !== undefined && typeof rec.projection_id !== 'string') return null;
  if (rec.participant_id !== undefined && typeof rec.participant_id !== 'string') return null;
  if (typeof rec.sender_id !== 'string' || typeof rec.recipient_id !== 'string') return null;
  if (!isObj(rec.coordinator_origin) || rec.coordinator_origin.version !== 1
    || typeof rec.coordinator_origin.coordinator_id !== 'string'
    || typeof rec.coordinator_origin.coordinator_name !== 'string') return null;
  return {
    kind: 'coordinatorMessage', messageId: rec.message_id as string,
    text: rec.text as string, direction: rec.direction as string, senderName: rec.sender_name as string,
    stage: rec.stage as string,
    coordinatorOrigin: {
      coordinatorId: rec.coordinator_origin.coordinator_id,
      coordinatorName: rec.coordinator_origin.coordinator_name,
    },
  };
}

function parseGrantPhase(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.operation_id !== 'string'
    || typeof rec.phase !== 'string' || !(GRANT_PHASES as readonly string[]).includes(rec.phase)
    || (rec.reason !== undefined && typeof rec.reason !== 'string')) return null;
  return {
    kind: 'grantPhase', operationId: rec.operation_id, phase: rec.phase as GrantPhase,
    ...(typeof rec.reason === 'string' ? { reason: rec.reason } : {}),
    raw: rec,
  };
}

function parseGrantOutcome(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.operation_id !== 'string'
    || typeof rec.outcome !== 'string' || !(GRANT_OUTCOMES as readonly string[]).includes(rec.outcome)
    || (rec.generation !== undefined && typeof rec.generation !== 'string')
    || (rec.revision !== undefined && typeof rec.revision !== 'string')
    || (rec.reason !== undefined && typeof rec.reason !== 'string')) return null;
  // An `effective` outcome must name the registered generation and revision.
  // Otherwise retain raw evidence instead of implying the requested grant
  // became effective.
  if (rec.outcome === 'effective'
    && (typeof rec.generation !== 'string' || typeof rec.revision !== 'string')) return null;
  return {
    kind: 'grantOutcome', operationId: rec.operation_id, outcome: rec.outcome as GrantOutcome,
    ...(typeof rec.generation === 'string' ? { generation: rec.generation } : {}),
    ...(typeof rec.revision === 'string' ? { revision: rec.revision } : {}),
    ...(typeof rec.reason === 'string' ? { reason: rec.reason } : {}),
    raw: rec,
  };
}

/** Render open-string permission mode and destination values rather than
 * losing unfamiliar modes to a generic label. */
function describeSetMode(s: Record<string, unknown>): string {
  const mode = typeof s.mode === 'string' ? s.mode : undefined;
  if (!mode) return 'Change the permission mode';
  const label =
    mode === 'acceptEdits'
      ? 'Allow edits'
      : mode === 'bypassPermissions'
        ? 'Bypass permission checks'
        : mode === 'default'
          ? 'Ask before every tool call'
          : `Set mode to ${mode}`;
  const dest = typeof s.destination === 'string' ? s.destination : undefined;
  return dest === 'session' ? `${label} until it restarts` : dest ? `${label} (${dest})` : label;
}

/** Describe the tools and rules that would be allowed, not the `addRules` tag. */
function describeAddRules(s: Record<string, unknown>): string {
  const rules = Array.isArray(s.rules) ? s.rules : [];
  const parts: string[] = [];
  for (const r of rules) {
    if (!isObj(r)) continue;
    const tool = typeof r.toolName === 'string' ? r.toolName : undefined;
    const content = typeof r.ruleContent === 'string' ? r.ruleContent : undefined;
    if (tool && content) parts.push(`${tool}: ${content}`);
    else if (tool) parts.push(tool);
  }
  return parts.length > 0 ? `Always allow ${parts.join(', ')}` : 'Add a permission rule';
}

/** Their unmodified raw
 * offer still accompanies the button for server validation. */
export function suggestionLabel(s: unknown): string {
  if (isObj(s)) {
    if (s.type === 'setMode') return describeSetMode(s);
    if (s.type === 'addRules') return describeAddRules(s);
  }
  // Codex sends `acceptForSession` as a bare string, matched by whole-value
  // equality at the server. Keep it unchanged but label its permission scope
  // explicitly at the point where authority is granted.
  if (s === 'acceptForSession') return 'Don’t ask again until it restarts';
  return 'Apply the suggested permission change';
}

function validateSuggestions(v: unknown): ApprovalSuggestion[] | null {
  if (!Array.isArray(v)) return null;
  return v.map((s) => ({ label: suggestionLabel(s), raw: s }));
}

function parseApprovalRequest(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.request_id !== 'string') return null;
  if (typeof rec.tool_name !== 'string') return null;
  if (typeof rec.display_name !== 'string') return null;
  if (rec.description !== undefined && rec.description !== null && typeof rec.description !== 'string') {
    return null;
  }
  if (rec.reason !== undefined && rec.reason !== null && typeof rec.reason !== 'string') return null;
  const card = validateCard(rec.card);
  if (!card) return null;
  const suggestions = validateSuggestions(rec.suggestions);
  if (!suggestions) return null;
  const description = optionalString(rec.description);
  const reason = optionalString(rec.reason);
  return {
    kind: 'approval',
    requestId: rec.request_id,
    toolName: rec.tool_name,
    displayName: rec.display_name,
    ...(description !== undefined ? { description } : {}),
    ...(reason !== undefined ? { reason } : {}),
    card,
    suggestions,
  };
}

/** The list matches outcomes from `resolved_record` in
 * `crates/tunel-cp/src/daemon/approvals.rs`.
 * Omitting a valid outcome would render its resolution raw and leave a
 * settled question's approval controls enabled.
 * Distinguish `withdrawn`, when a turn ends, is interrupted, or has its request
 * cleared, from `expired`, when the answer window elapsed. Withdrawal must
 * not imply the operator missed the deadline. */
export const APPROVAL_OUTCOMES = ['allowed', 'declined', 'answered', 'expired', 'withdrawn'] as const;

export type ApprovalOutcome = (typeof APPROVAL_OUTCOMES)[number];

const isApprovalOutcome = (v: unknown): v is ApprovalOutcome =>
  typeof v === 'string' && (APPROVAL_OUTCOMES as readonly string[]).includes(v);

function parseApprovalResolved(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.request_id !== 'string') return null;
  if (!isApprovalOutcome(rec.outcome)) return null;
  if (rec.reply !== undefined && typeof rec.reply !== 'string') return null;
  const outcome = rec.outcome;
  return {
    kind: 'approvalResolved',
    requestId: rec.request_id,
    outcome,
    ...(typeof rec.reply === 'string' ? { reply: rec.reply } : {}),
    // Ignore malformed optional flags rather than losing the resolution
    // outcome and leaving the card unresolved. Unlike an invalid `reply`,
    // a missing suggestion flag only omits supplementary feedback.
    ...(typeof rec.suggestion_applied === 'boolean'
      ? { suggestionApplied: rec.suggestion_applied }
      : {}),
    // Preserve the withheld flag so omitted secret text is distinguishable
    // from an answer containing no words. Ignore invalid optional flag types.
    ...(typeof rec.answer_withheld === 'boolean'
      ? { answerWithheld: rec.answer_withheld }
      : {}),
    // A malformed optional note must not prevent the outcome from resolving
    // the card, unlike an invalid `reply`.
    ...(typeof rec.note === 'string' && rec.note !== '' ? { note: rec.note } : {}),
  };
}

/** The parser keeps recognized lifecycle subtypes even if optional time or reason fields
 * are malformed. Missing details must not remove the transition's display.
 * Approval requests need stricter validation because they grant authority.
 * Use `state_since` for transition time. The drain stamps the frame's `ts`
 * on writing, possibly after a restart if a one-shot process queued the
 * marker. Use frame time only when transition time is unavailable, including
 * records from older servers. */
function lifecycleItem(rec: Record<string, unknown>, mark: LifecycleMark): TraceItem {
  const spec = LIFECYCLE[mark];
  const at = rec.state_since;
  const prose = optionalString(rec.reason);
  // The mark reads the same sentences as the resident's row. Prose this build
  // has no sentence for never reaches the line.
  const reason = prose !== undefined ? rowReasonSentence(prose) : undefined;
  return {
    kind: 'lifecycle',
    mark,
    tone: spec.tone,
    label: spec.label,
    ...(spec.detail !== undefined ? { detail: spec.detail } : {}),
    ...(reason !== undefined ? { reason } : prose !== undefined ? { unmapped: prose } : {}),
    ...(typeof at === 'number' && Number.isFinite(at) ? { at } : {}),
  };
}

/** The parser keeps session refusals as durable boundaries so operators returning later
 * and agents inspecting history can find commands rejected before execution.
 * Require string `command` and `because` fields, since a REFUSED label alone
 * would omit their meaning. Invalid fields fall back to the full raw record.
 * Optional malformed time can be omitted without losing the refusal itself.
 * Compose app prose from closed tables, describing unknown values without
 * quoting them. Server records contain no prose `reason` for refusals, and this
 * parser reads none. New vocabulary entries require table entries at compile
 * time. */
function refusalItem(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.command !== 'string' || typeof rec.because !== 'string') return null;
  const at = rec.state_since;
  return {
    kind: 'lifecycle',
    mark: 'refused',
    // A refused command made no lifecycle transition.
    tone: 'unchanged',
    label: refusalLabel(rec.command),
    detail: refusalLine(rec.command, rec.because),
    ...(typeof at === 'number' && Number.isFinite(at) ? { at } : {}),
  };
}

/** The parser preserves recognized shim diagnostics even without optional details.
 * For example, a malformed `detail` must not hide `no_approval_channel`.
 * Select reason fields only from `SHIM_FAILURE`, never a sender-chosen key,
 * to prevent lookups outside the intended record fields. */
function failureItem(rec: Record<string, unknown>, subtype: ShimSubtype): TraceItem {
  const spec = SHIM_FAILURE[subtype];
  const reason =
    spec.reason !== undefined ? detailText(rec[spec.reason]) : spec.account?.(rec);
  return {
    kind: 'failure',
    subtype,
    label: spec.label,
    detail: spec.detail,
    ...(reason !== undefined ? { reason } : {}),
  };
}

/** Parse imported boundaries separately from imported content. The server
 * normalizes Claude string prompts into blocks, allowing reuse of the live
 * parser with provenance wrappers instead of a second message renderer.
 * Select the disjoint envelope shapes directly: Claude supplies `role` and
 * `message`, while Codex supplies a `ThreadItem` under `item`. Control-plane
 * imports are parsed before consulting the session harness.
 * Omit malformed timestamps but preserve strict role and content-shape checks:
 * missing time loses a timestamp, while a guessed role misattributes words. */
function importedItems(rec: Record<string, unknown>, body: unknown): TraceItem[] {
  const raw_at = rec.at;
  const at = typeof raw_at === 'number' && Number.isFinite(raw_at) ? raw_at : undefined;
  if (rec.subtype !== undefined) {
    if (!isImportedBoundary(rec.subtype)) return [raw(body)];
    const spec = IMPORTED_BOUNDARY[rec.subtype];
    // The prose `reason` names paths and sizes the operator cannot act on.
    // It stays on the record and in the log and is never read here.
    const detail = rec.subtype === 'unreadable' ? own(UNREADABLE_CAUSE_LINE, rec.cause) ?? UNREADABLE_LINE : undefined;
    // Report positive unreadable-line counts so partial reconstruction cannot
    // appear complete. The server omits zero counts. Do not invent a zero-loss
    // claim when the record provides no readable positive count.
    const lines = rec.subtype === 'keyboard_resume' ? count(rec.unreadable_lines) : undefined;
    const reason =
      lines !== undefined && lines > 0
        ? `${lines} ${plural(lines, 'line')} could not be shown.`
        : undefined;
    return [
      {
        kind: 'importedBoundary',
        boundary: rec.subtype,
        label: spec.label,
        ...(detail !== undefined ? { detail } : {}),
        ...(reason !== undefined ? { reason } : {}),
        ...(at !== undefined ? { at } : {}),
      },
    ];
  }
  // Reuse the live Codex mapper so imported commands render identically
  // with provenance added. Unknown items remain visible as wrapped raw records.
  if (isObj(rec.item)) return wrapImported(codexItem(rec.item, body), rec, at);
  if (rec.role !== 'user' && rec.role !== 'assistant') return [raw(body)];
  const role = rec.role;
  // Imported prompts use the same `deliver_chat` operator marker as live
  // records. Unmarked user content remains harness context.
  const items = blocks(rec, role, role === 'user' && rec.tunel_origin !== 'operator');
  return wrapImported(items, rec, at);
}

/** The function applies the same provenance and per-record unanswered rule to Claude and
 * Codex imports, regardless of how their content rows were parsed. */
function wrapImported(
  items: TraceItem[],
  rec: Record<string, unknown>,
  at: number | undefined,
): TraceItem[] {
  return items.map((item, i) => ({
    kind: 'imported' as const,
    item,
    ...(at !== undefined ? { at } : {}),
    // Mark the last row only: several rows from one record must not appear
    // to represent several unanswered messages.
    ...(rec.unanswered === true && i === items.length - 1 ? { unanswered: true as const } : {}),
  }));
}

function resultItem(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.result !== 'string') return null;
  const secs =
    typeof rec.duration_ms === 'number' ? ` (${(rec.duration_ms / 1000).toFixed(1)}s)` : '';
  const sub = rec.subtype === 'success' ? '' : `${String(rec.subtype ?? 'result')}: `;
  return { kind: 'result', text: `${sub}${rec.result}${secs}` };
}

/** A null reader result falls back to the complete raw record, whether its
 * fields are malformed or its subtype is unrecognized. */
type SubtypeReader = (rec: Record<string, unknown>) => TraceItem | null;

/** Dispatch remaining visible subtypes here. Lifecycle marks and shim
 * diagnostics use `LIFECYCLE` and `SHIM_FAILURE`. Hidden facts use
 * `HIDDEN_TUNEL_SUBTYPE`. Each table is exhaustive over its union. Derive
 * `TUNEL_SUBTYPES` from all tables so published vocabulary matches dispatch. */
const TUNEL_SUBTYPE: Record<
  Exclude<TunelSubtype, LifecycleMark | ShimSubtype | HiddenTunelSubtype>,
  SubtypeReader
> = {
  // Refusal text depends on `command` and `because`, not subtype alone.
  refused: refusalItem,
  approval_request: parseApprovalRequest,
  approval_resolved: parseApprovalResolved,
  'write-grant-phase': parseGrantPhase,
  'write-grant-outcome': parseGrantOutcome,
  coordinator_message: parseCoordinatorMessage,
  spawn_outcome: parseSpawnOutcome,
  native_delegation: (rec) => typeof rec.item_id === 'string' && Array.isArray(rec.child_ids)
    && rec.child_ids.every((id) => typeof id === 'string')
    ? {
      kind: 'nativeDelegation', itemId: rec.item_id, childIds: rec.child_ids as string[], raw: rec.raw,
      ...(delegationStatus(rec.raw) !== undefined ? { status: delegationStatus(rec.raw)! } : {}),
    }
    : null,
};

function parseSpawnOutcome(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.event_id !== 'string' || typeof rec.operation_id !== 'string'
    || !['launched', 'failed', 'refused', 'cancelled'].includes(rec.result as string)
    || (rec.child_id !== undefined && typeof rec.child_id !== 'string')
    || (rec.reason !== undefined && typeof rec.reason !== 'string')) return null;
  return {
    kind: 'spawnOutcome', result: rec.result as 'launched' | 'failed' | 'refused' | 'cancelled',
    eventId: rec.event_id, operationId: rec.operation_id,
    ...(typeof rec.child_id === 'string' ? { childId: rec.child_id } : {}),
    ...(typeof rec.reason === 'string' ? { reason: rec.reason } : {}), raw: rec,
  };
}

/** Dispatch control-plane diagnostics, approvals, and lifecycle records
 * independently of harness output. Lifecycle boundaries distinguish separate
 * processes and terminal-held periods that otherwise appear continuous.
 * Older `handed_off` and `picked_up` records use the same wire spelling but
 * may omit transition time, so their display remains compatible. */
function tunelItem(rec: Record<string, unknown>): TraceItem | null {
  if (isLifecycleMark(rec.subtype)) return lifecycleItem(rec, rec.subtype);
  if (isShimSubtype(rec.subtype)) return failureItem(rec, rec.subtype);
  const read = own(TUNEL_SUBTYPE, rec.subtype);
  return read ? read(rec) : null;
}

/** The parser shows Claude task starts and completion outcomes. Suppress per-turn init
 * headers, progress, task-list, and hook bookkeeping. Unknown system shapes
 * remain raw, while thinking ticks become signals. */
function systemItems(rec: Record<string, unknown>, body: unknown): TraceItem[] {
  switch (rec.subtype) {
    case 'init':
    case 'task_progress':
    case 'task_updated':
    case 'background_tasks_changed':
    case 'hook_started':
    case 'hook_response':
      return [];
    case 'thinking_tokens':
      return [{ kind: 'thinkingSignal', source: 'claude-tokens', raw: body }];
    // A compaction is one bubble, drawn from its boundary. The status records
    // around it draw nothing, except a result other than success, which is
    // the only record a failed compaction leaves.
    case 'status':
      if (typeof rec.compact_result === 'string') {
        return rec.compact_result === 'success' ? [] : [{ kind: 'compaction', failed: true, record: body }];
      }
      return rec.status === 'compacting' ? [] : [raw(body)];
    case 'compact_boundary':
      return [compactionItem(rec)];
    // The repository's state, which the conversation has no use for.
    case 'vcs_state_changed':
      return [];
    case 'task_started':
      if (rec.task_type !== undefined && rec.task_type !== 'local_agent') return [];
      return typeof rec.prompt === 'string' && rec.prompt !== ''
        // Attribute the prompt to the parent, never to the operator.
        ? [{ kind: 'text', role: 'user', text: rec.prompt, author: 'Task from parent' }] : [];
    case 'task_notification': {
      // On 1 November 2026, Claude 2.1.312 measurements found child task ids
      // starting with `a`, completed children with `usage`, and shell task ids
      // starting with `b` without `usage`. Failed children may omit `usage`.
      // The record lacks `task_type`, so classify using either child indicator.
      // Misclassification changes the label only, never visibility.
      if (typeof rec.status !== 'string') return [];
      const agent = rec.usage !== undefined || (typeof rec.task_id === 'string' && rec.task_id.startsWith('a'));
      // A status this build has no word for stays visible as the whole record.
      const ended = own(TASK_ENDED, rec.status);
      if (ended === undefined) return [raw(body)];
      return [{ kind: 'note', text: `${agent ? 'Sub-agent' : 'Background task'} ${ended}.` }];
    }
    default:
      return [raw(body)];
  }
}

/** A Claude compaction boundary's facts. The live stream writes
 * `compact_metadata` in snake case; a transcript read from the terminal
 * writes `compactMetadata` in camel case. */
function compactionItem(rec: Record<string, unknown>): TraceItem {
  const meta = isObj(rec.compact_metadata) ? rec.compact_metadata
    : isObj(rec.compactMetadata) ? rec.compactMetadata : {};
  const num = (snake: string, camel: string): number | undefined => {
    const v = meta[snake] ?? meta[camel];
    return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
  };
  const preTokens = num('pre_tokens', 'preTokens');
  const postTokens = num('post_tokens', 'postTokens');
  const durationMs = num('duration_ms', 'durationMs');
  return {
    kind: 'compaction',
    ...(typeof meta.trigger === 'string' && meta.trigger !== '' ? { trigger: meta.trigger } : {}),
    ...(preTokens !== undefined ? { preTokens } : {}),
    ...(postTokens !== undefined ? { postTokens } : {}),
    ...(durationMs !== undefined ? { durationMs } : {}),
  };
}

/** The opening of the summary Claude continues from after a compaction. The
 * live stream marks it only `isSynthetic`, which skill text also carries, so
 * its words tell it apart; a transcript marks it `isCompactSummary`. A
 * summary whose opening changes stays visible as an unknown record. */
const COMPACT_SUMMARY_OPENING = 'This session is being continued from a previous conversation';

/** The echo of the `/compact` command (`<local-command-stdout>Compacted
 * </local-command-stdout>`), which the compaction's bubble already says. */
const COMPACT_ECHO = /^<local-command-stdout>Compacted\b/;

/** A Claude user record that belongs to a compaction: its summary, its
 * command echo, or neither (`null`). */
function compactionUserItems(rec: Record<string, unknown>): TraceItem[] | null {
  if (rec.tunel_origin === 'operator') return null;
  const content = isObj(rec.message) ? rec.message.content : undefined;
  if (typeof content !== 'string') return null;
  if (rec.isCompactSummary === true
    || (rec.isSynthetic === true && content.startsWith(COMPACT_SUMMARY_OPENING))) {
    return [{ kind: 'compactionSummary', text: content }];
  }
  if (COMPACT_ECHO.test(content)) return [];
  return null;
}

/** How a Claude task notification's `status` reads after its noun. */
const TASK_ENDED: Record<string, string> = {
  completed: 'finished',
  failed: 'failed',
  stopped: 'stopped',
};

/** The reader retains the original `body` for raw display rather than stringifying a
 * narrowed or reconstructed record. */
type RecordReader = (rec: Record<string, unknown>, body: unknown) => TraceItem[];

const RECORD_READER: Record<RecordType, RecordReader> = {
  // Init is a per-turn context header containing cwd, model, and tool lists.
  // Displaying it in the conversation implies a restart on every turn. Put
  // cwd and model in the session header instead of repeating kilobytes of context.
  system: (rec, body) => systemItems(rec, body),
  assistant: (rec) => blocks(rec, 'assistant'),
  // Only records marked by `deliver_chat` represent operator input.
  // Other user-shaped records are harness context.
  user: (rec) => compactionUserItems(rec) ?? blocks(rec, 'user', rec.tunel_origin !== 'operator'),
  // The `/compact` command's own result says nothing the compaction's bubble
  // does not.
  result: (rec, body) => rec.local_command === 'compact' ? [] : [resultItem(rec) ?? raw(body)],
  // Suppress `allowed` and `allowed_warning` account bookkeeping. A rejection
  // that names its reset time is the usage limit; any other shape stays
  // visible as a raw record.
  rate_limit_event: (rec, body) => {
    const info = rec.rate_limit_info;
    if (isObj(info) && (info.status === 'allowed' || info.status === 'allowed_warning')) return [];
    if (isObj(info) && info.status === 'rejected' && typeof info.resetsAt === 'number' && Number.isFinite(info.resetsAt)) {
      return [{ kind: 'usageLimit', resetsAt: info.resetsAt * 1000, record: body }];
    }
    return [raw(body)];
  },
  // The Bash call row already represents running work. Suppress its
  // `tool_progress` heartbeats.
  tool_progress: () => [],
  // Keep `allowed_tools_not_applied` in the stored vocabulary but hide its
  // non-actionable legacy records. Validated `codex_turn_completed` facts
  // update projection state without creating conversation rows, and the
  // expiry bookkeeping of a Codex approval adds nothing the card has not said.
  tunel: (rec, body) =>
    rec.subtype === 'allowed_tools_not_applied' || own(HIDDEN_TUNEL_SUBTYPE, rec.subtype)?.(rec) === true
      ? [] : [tunelItem(rec) ?? raw(body)],
  // Preserve the distinct `imported` kind for transcript reconstruction
  // after terminal use. Agents must distinguish later file imports from
  // events observed by the control plane at the time.
  imported: (rec, body) => importedItems(rec, body),
  // Describe oversized native records in one line. Stored reason and hash
  // fields provide no operator action and do not need separate rows.
  native_adapter_refused: () => [{ kind: 'note', text: TOO_LARGE_TO_SHOW }],
};

/** Derive conformance vocabularies from dispatch keys so tests compare Rust
 * against the words this parser actually reads, not a separately maintained list. */
export const RECORD_TYPES: readonly RecordType[] = Object.keys(RECORD_READER) as RecordType[];

export const TUNEL_SUBTYPES: readonly TunelSubtype[] = [
  ...(Object.keys(LIFECYCLE) as LifecycleMark[]),
  ...(Object.keys(SHIM_FAILURE) as ShimSubtype[]),
  ...(Object.keys(HIDDEN_TUNEL_SUBTYPE) as HiddenTunelSubtype[]),
  ...(Object.keys(TUNEL_SUBTYPE) as Exclude<TunelSubtype, LifecycleMark | ShimSubtype | HiddenTunelSubtype>[]),
];

/** The moderation modes that withhold a Codex answer from the operator. */
export type WithheldMode = 'hide' | 'block';

/** `moderation.display.mode` of a Codex `agentMessage`, when it withholds
 * the answer. */
function withheldMode(moderation: unknown): WithheldMode | undefined {
  if (typeof moderation !== 'object' || moderation === null) return undefined;
  const display = (moderation as Record<string, unknown>).display;
  if (typeof display !== 'object' || display === null) return undefined;
  const mode = (display as Record<string, unknown>).mode;
  return mode === 'hide' || mode === 'block' ? mode : undefined;
}

/** Map recognized app-server `ThreadItem` fields to messages, tool calls,
 * reasoning, and plans. Require the fields used by each row: guessing a
 * changed shape could produce a misleading row. Retain other item types or
 * malformed shapes as inspectable raw records. */
function codexItem(item: Record<string, unknown>, body: unknown): TraceItem[] {
  switch (item.type) {
    case 'agentMessage': {
      // Collaboration envelopes are not assistant prose. Keep them inspectable
      // without creating parent message bubbles. Author and recipient identify
      // the envelope shape only, not a child thread to adopt or open.
      if (typeof item.author === 'string' && item.author.trim() !== ''
        && typeof item.recipient === 'string' && item.recipient.trim() !== '') {
        return [{
          kind: 'nativeDelegation',
          itemId: typeof item.id === 'string' ? item.id : '',
          childIds: [],
          raw: body,
        }];
      }
      // Checked before the text is read, so a withheld answer's words never
      // reach an item. `show`, or no `display`, is an ordinary message.
      const mode = withheldMode(item.moderation);
      if (mode !== undefined) return [{ kind: 'moderatedAnswer', mode }];
      const text = typeof item.text === 'string' ? item.text
        : typeof item.content === 'string' ? item.content : codexUserText(item.content);
      return text !== undefined
        ? [{ kind: 'text', role: 'assistant', text }]
        : [raw(body)];
    }
    case 'subAgentActivity':
    case 'collabAgentToolCall':
      return [{ kind: 'nativeDelegation', itemId: typeof item.id === 'string' ? item.id : '', childIds: [], raw: body }];
    // Codex echoes turn input sent by the shim, so render it as operator
    // text. Claude user records also contain injected context and need its
    // separate origin marker.
    case 'userMessage': {
      const text = codexUserText(item.content);
      return text !== undefined ? [{ kind: 'text', role: 'user', text }] : [raw(body)];
    }
    // Start and completion each produce a command row, as for Claude tools.
    // Include status so they cannot look like duplicate delivery of one record.
    case 'commandExecution':
      return typeof item.command === 'string'
        ? [{
            kind: 'tool',
            name: 'command',
            summary: `command: ${clip(item.command)}${codexOutcome(item)}`,
            detail: detailOf(item),
          }]
        : [raw(body)];
    case 'fileChange': {
      const paths = Array.isArray(item.changes)
        ? item.changes.map((c) => (isObj(c) && typeof c.path === 'string' ? c.path : null))
        : null;
      if (!paths || paths.length === 0 || paths.some((p) => p === null)) return [raw(body)];
      return [{
        kind: 'tool',
        name: 'edit',
        summary: `edit: ${clip(paths.join(', '))}${codexOutcome(item)}`,
        detail: detailOf(item),
      }];
    }
    case 'mcpToolCall':
      return typeof item.server === 'string' && typeof item.tool === 'string'
        ? [{
            kind: 'tool',
            name: 'mcp',
            summary: `mcp: ${clip(`${item.server}/${item.tool}`)}${codexOutcome(item)}`,
            detail: detailOf(item),
          }]
        : [raw(body)];
    // Reasoning and plans are notes rather than messages addressed to the
    // operator. Empty reasoning lists emit only a thinking signal.
    case 'reasoning': {
      const text = codexLines(item.summary) ?? codexLines(item.content);
      if (text !== undefined) return [{ kind: 'note', text, title: 'thinking', quoted: true }];
      if (!emptyList(item.summary) || !emptyList(item.content)) return [raw(body)];
      const phase = reasoningPhase(body);
      return [{ kind: 'thinkingSignal', source: 'codex-reasoning', ...(phase ? { phase } : {}), raw: body }];
    }
    case 'plan':
      return typeof item.text === 'string' ? [{ kind: 'note', text: item.text, title: 'plan', quoted: true }] : [raw(body)];
    // Codex reports a compaction as an item that starts and completes. Only
    // the completion (or an unstamped item) is drawn, so it is one bubble.
    case 'contextCompaction': {
      if (reasoningPhase(body) === 'started') return [];
      const params = isObj(body) && isObj(body.raw) && isObj(body.raw.params) ? body.raw.params : body;
      const done = isObj(params) && typeof params.completedAtMs === 'number' ? params.completedAtMs : undefined;
      return [{ kind: 'compaction', ...(done !== undefined ? { at: done } : {}) }];
    }
    default:
      return [raw(body)];
  }
}

/** Omit `inProgress` from summaries: absence of a final status indicates
 * running work. */
function codexOutcome(item: Record<string, unknown>): string {
  const status = typeof item.status === 'string' ? item.status : undefined;
  if (status === undefined || status === 'inProgress') return '';
  if (typeof item.exitCode === 'number') return ` (${status}, exit ${item.exitCode})`;
  return ` (${status})`;
}

/** Images, audio, and file mentions contribute
 * no words to this message row. */
function codexUserText(content: unknown): string | undefined {
  if (!Array.isArray(content)) return undefined;
  const said = content
    .filter((c): c is Record<string, unknown> => isObj(c) && c.type === 'text')
    .map((c) => c.text)
    .filter((t): t is string => typeof t === 'string');
  return said.length > 0 ? said.join('\n') : undefined;
}

function emptyList(v: unknown): boolean {
  return v === undefined || (Array.isArray(v) && v.every((s) => typeof s === 'string' && s.trim() === ''));
}

/** On 20 October 2026, Codex 0.162.1 and 0.163.0 measurements found
 * `startedAtMs` on started notifications and `completedAtMs` on completed
 * notifications, never both. Stored records contain notification `params`,
 * nested one level deeper in child receipts. Imports may have neither stamp,
 * in which case the phase is unknown. */
function reasoningPhase(body: unknown): 'started' | 'completed' | undefined {
  const params = isObj(body) && isObj(body.raw) && isObj(body.raw.params) ? body.raw.params : body;
  if (!isObj(params)) return undefined;
  if (typeof params.completedAtMs === 'number') return 'completed';
  if (typeof params.startedAtMs === 'number') return 'started';
  return undefined;
}

function codexLines(v: unknown): string | undefined {
  if (!Array.isArray(v)) return undefined;
  const lines = v.filter((s): s is string => typeof s === 'string' && s.trim() !== '');
  return lines.length > 0 ? lines.join('\n') : undefined;
}

/** The function prefers a sanitized delegation's `status`, otherwise its `kind`, such as
 * `interacted` or `started` on `subAgentActivity`. */
function delegationStatus(raw: unknown): string | undefined {
  if (!isObj(raw) || !isObj(raw.item)) return undefined;
  if (typeof raw.item.status === 'string') return raw.item.status;
  if (typeof raw.item.kind === 'string') return raw.item.kind;
  return undefined;
}

/** Read Codex app-server item notifications and recognized non-item messages.
 * Preserve unrecognized shapes as raw rows, including errors and warnings
 * without readable summary text. */
function codexItems(rec: Record<string, unknown>, body: unknown): TraceItem[] {
  // Unwrap the control plane's native-history envelope and the direct
  // `native/history` form only. Do not infer assistant authorship from
  // arbitrary raw evidence.
  if (typeof rec.event_id === 'string' && isObj(rec.raw)
    && rec.raw.method === 'native/history' && isObj(rec.raw.params) && isObj(rec.raw.params.item)) {
    return codexItem(rec.raw.params.item, body);
  }
  if (rec.method === 'native/history' && isObj(rec.params) && isObj(rec.params.item)) {
    return codexItem(rec.params.item, body);
  }
  // Suppress recognized app-server bookkeeping shapes. Keep failure
  // diagnostics and readable warnings visible.
  if (rec.method === 'turn/moderationMetadata') return [];
  if (isObj(rec.params)) {
    if (rec.method === 'thread/readState/changed' && harmlessReadState(rec.params)) return [];
    if (rec.method === 'account/updated' && onlyKeys(rec.params, ['authMode', 'planType', 'reason'])) return [];
    if (rec.method === 'account/rateLimits/updated' && onlyKeys(rec.params, ['rateLimits'])) return [];
    if (rec.method === 'remoteControl/status/changed'
      && onlyKeys(rec.params, ['environmentId', 'installationId', 'serverName', 'status'])) return [];
  }
  if (rec.method === 'mcpServer/startupStatus/updated' && isObj(rec.params)) {
    const failed = rec.params.error !== null && rec.params.error !== undefined
      || (typeof rec.params.status === 'string' && !['starting', 'ready'].includes(rec.params.status));
    if (!failed) return [];
  }
  // Only owner thread starts create session boundaries. Child starts
  // retain raw display.
  if (rec.method === 'thread/started' && isObj(rec.params) && isObj(rec.params.thread)
    && typeof rec.params.thread.id === 'string' && rec.params.thread.id !== ''
    && (rec.params.thread.parentThreadId === undefined || rec.params.thread.parentThreadId === null)) {
    const created = rec.params.thread.createdAt;
    return [{
      kind: 'sessionStarted',
      ...(typeof created === 'number' && Number.isFinite(created) ? { at: created * 1000 } : {}),
    }];
  }
  // Display only model and effort fields actually reported after a
  // settings-changing turn.
  if (rec.method === 'thread/settings/updated' && isObj(rec.params) && isObj(rec.params.threadSettings)) {
    const { model, effort } = rec.params.threadSettings;
    const named = (v: unknown): v is string => typeof v === 'string' && v !== '';
    if (named(model) && named(effort)) return [{ kind: 'note', text: `Model: ${model} · effort ${effort}` }];
    if (named(model)) return [{ kind: 'note', text: `Model: ${model}` }];
    if (named(effort)) return [{ kind: 'note', text: `Effort: ${effort}` }];
    return [];
  }
  if (rec.method === 'warning' && isObj(rec.params) && typeof rec.params.message === 'string') {
    if (isUnstableFeaturesWarning(rec.method, rec.params)) return [];
    return [{ kind: 'note', text: rec.params.message, quoted: true }];
  }
  // Display startup trust and deprecation summaries as notes. A shape
  // without a summary remains raw for inspection.
  if ((rec.method === 'configWarning' || rec.method === 'deprecationNotice')
    && isObj(rec.params) && typeof rec.params.summary === 'string') {
    return [{ kind: 'note', text: rec.params.summary, quoted: true }];
  }
  // Agent paths are hierarchical. Use their relative depth to distinguish
  // a child's reply from a message sent to that child.
  if (rec.method === 'rawResponseItem/completed' && isObj(rec.params) && isObj(rec.params.item)
    && rec.params.item.type === 'agent_message') {
    const item = rec.params.item;
    const text = agentMessageText(item.content);
    if (text !== undefined && typeof item.author === 'string' && typeof item.recipient === 'string') {
      const depth = (path: string) => path.split('/').filter(Boolean).length;
      const role = depth(item.author) > depth(item.recipient) ? 'assistant' : 'user';
      return [{ kind: 'text', role, text, author: item.author }];
    }
  }
  return isObj(rec.item) ? codexItem(rec.item, body) : [raw(body)];
}

/** Parse control-plane records identically for both harnesses before using
 * `harness` to interpret harness-specific records. Default to Claude because
 * older registry rows omit that field and contain Claude records. */
export function toTraceItems(body: unknown, harness: Harness = 'claude-code'): TraceItem[] {
  if (body === null || typeof body !== 'object') return [raw(body)];
  const rec = body as Record<string, unknown>;

  const childHistory = nativeClaudeHistory(body);
  if (childHistory) return childHistory;
  if (isNativeReceipt(body)) return nativeReceipt(body, harness);

  // A record whose parts could not be joined, in the marker the phone writes
  // now or in the sentence an earlier build stored in its cache. Check it
  // before the general omission marker, which it also carries.
  if (typeof rec.omitted_bytes === 'number'
    && (rec.unjoined === true || rec.text === LEGACY_UNJOINED_TEXT)) {
    return [{ kind: 'unjoined', omittedBytes: rec.omitted_bytes }];
  }

  // Check omission markers before `type`: they replace the original body
  // and carry no type field. Render a trace note at that position instead
  // of attributing it to the model.
  if (typeof rec.omitted_bytes === 'number') {
    return [
      {
        kind: 'note',
        // The server's own text names a byte count; the line says only
        // what happened. The count stays on the item for the view's marker.
        text: TOO_LARGE_TO_SHOW,
        omittedBytes: rec.omitted_bytes,
      },
    ];
  }

  // Dispatch recognized control-plane records before harness-specific parsing
  // so approvals, lifecycle markers, and imports render identically for all
  // residents. Unknown records remain raw and visible.
  const read = own(RECORD_READER, rec.type);
  if (read) return read(rec, body);
  // The answer to Tunel's own context-usage request feeds the gauge, not the
  // conversation.
  if (rec.type === 'control_response' && isObj(rec.response)
    && typeof rec.response.request_id === 'string' && rec.response.request_id.startsWith(CONTEXT_REQUEST_PREFIX)) {
    return [];
  }
  if (harness === 'codex') return codexItems(rec, body);
  return [raw(body)];
}

/** Fold each compaction summary into the compaction drawn before it, which
 * has none yet. A summary with no such compaction (its boundary is on a page
 * not loaded, or evicted) draws nothing: the compaction's bubble carries it
 * once that page lands. */
export function foldCompactionSummaries<T>(
  rows: readonly T[], itemOf: (row: T) => TraceItem, withItem: (row: T, item: TraceItem, summary: T) => T,
): T[] {
  const out: T[] = [];
  for (const row of rows) {
    const item = itemOf(row);
    if (item.kind !== 'compactionSummary') { out.push(row); continue; }
    for (let i = out.length - 1; i >= 0; i -= 1) {
      const earlier = itemOf(out[i]!);
      if (earlier.kind !== 'compaction') continue;
      if (earlier.failed !== true && earlier.summary === undefined) {
        out[i] = withItem(out[i]!, { ...earlier, summary: item.text }, row);
      }
      break;
    }
  }
  return out;
}
