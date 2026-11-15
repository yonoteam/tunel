/**
 * Turns one harness record into what the chat view shows.
 *
 * The trace store keeps records exactly as the harness emitted them, so this
 * mapping is the only thing that decides how a trace reads — and a bug here
 * cannot corrupt the evidence, only the view of it.
 *
 * The `raw` arm is the point of the design rather than its fallback. If a
 * record shape changes, an unstyled line appears; the failure being avoided is
 * a line that quietly vanishes from a view whose whole job is to be complete.
 *
 * Two harnesses write records here and they share no vocabulary at all: `type`
 * names a Claude record kind and, one level down, a Codex thread item. Which
 * one a record is cannot be read off the record — the two overlap — so the
 * harness is passed in from the resident's own registry row, and is only ever
 * consulted for records the control plane did not write itself.
 */
import type { Harness } from './views/types.js';
import type { CoordinatorOrigin } from './model/types.js';
import { COMMAND_WORDS as REFUSED_COMMAND, REASON_WORDS as REFUSAL_REASON, type RefusedCommand, type RefusalReason } from './model/refusals.js';

export type { RefusedCommand, RefusalReason };

export type TraceItem =
  | {
      /** The parent's compact link to a delegation. `status` is the lifecycle
       *  word the control plane kept on the sanitized item (`status`, else
       *  `kind`); `coalesced` counts earlier consecutive links to the same
       *  child this row stands for, set by the tail and never by the parser. */
      kind: 'nativeDelegation'; itemId: string; childIds: string[]; raw: unknown;
      status?: string; coalesced?: number;
    }
  | {
      /** A delegation's own detail, on the child's channel: the task it was
       *  given and what it answered. No navigation — the reader is already in
       *  the child. */
      kind: 'nativeActivity'; itemId: string; activity: string; status?: string;
      prompt?: string; result?: string; raw: unknown;
    }
  | { kind: 'nativeClaudeHistory'; items: TraceItem[]; source: unknown }
  | {
      /** A turn the parent took because this child messaged it, drawn in
       *  the child's own pane as the parent's answer. `answered` is the
       *  child's message the turn was in reply to; `itemUuid` names the
       *  parent record so a row is findable by it. */
      kind: 'nativePeerTurn'; itemUuid: string; answered: string; items: TraceItem[]; source: unknown;
    }
  | {
      /** `author` is set only for an inter-agent message, where the speaker
       *  is an agent path rather than the operator or this resident. */
      kind: 'text'; role: 'assistant' | 'user'; text: string; author?: string;
    }
  | { kind: 'tool'; name: string; summary: string; detail: string }
  | { kind: 'result'; text: string }
  | {
      kind: 'spawnOutcome'; result: 'launched' | 'failed' | 'refused' | 'cancelled';
      eventId: string; operationId: string; childId?: string; reason?: string; raw: unknown;
    }
  | {
      /** A blocking native request surfaced before its source could be
       *  authenticated to one child. It remains an owner-conversation record
       *  after later attribution; the raw request is inspectable without
       *  drawing a second approval card in the child. */
      kind: 'nativeSourceUnverified'; eventId: string; diagnostic: string; raw?: unknown;
    }
  | { kind: 'note'; text: string; omittedBytes?: number }
  | {
      /** A Codex resident's own thread starting, as the app-server announced
       *  it. Drawn as a session boundary, the way a lifecycle mark is, but its
       *  own kind rather than a `lifecycle` item: a lifecycle mark's subtype is
       *  the control plane's word, and this boundary is the harness's. `at` is
       *  the thread's `createdAt` in milliseconds; absent, the view uses the
       *  frame's time. */
      kind: 'sessionStarted'; at?: number;
    }
  | {
      /** A record that says the model is thinking and has nothing to read:
       *  Claude's `thinking_tokens` tick, a Claude thinking block with empty
       *  text, a Codex reasoning item with no summary and no content. Named here
       *  and decided nowhere here — whether it draws a row or turns the gears is
       *  the conversation's choice (`drawnItems`, `session-tail.ts`), because it
       *  follows a switch this file knows nothing of. `phase` is set only for
       *  Codex, whose item is recorded when it starts and again when it ends;
       *  `raw` is what an unrecognised row would show. */
      kind: 'thinkingSignal';
      source: 'claude-tokens' | 'claude-block' | 'codex-reasoning';
      phase?: 'started' | 'completed';
      raw: unknown;
    }
  | {
      /** `label` names what an unrecognised record is where that is known —
       *  a child notification's method, a child error's message — so the
       *  folded disclosure says more than "unrecognised". */
      kind: 'raw'; text: string; label?: string;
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
      /** Whether the harness's own "don't ask again" offer travelled with the
       *  allow. Only an allow carries it, and an allow that carried no offer at
       *  all carries `false` — so it says nothing on its own about whether
       *  anything was *meant* to be saved, and the row that draws it needs the
       *  request's own offers to know. */
      suggestionApplied?: boolean;
      /** Whether the words the operator typed were kept out of this record
       *  because the question they answered was marked secret.
       *
       *  Set only where there were words to withhold, so it is never `false`:
       *  the control plane omits the field entirely where nothing was kept
       *  back. It says what happened to the *trace* and nothing more — the
       *  harness was told the answer either way, and whether a harness echoes
       *  it back into its own output is unmeasured on every version. */
      answerWithheld?: boolean;
      /** The operator's own words about the card as a whole, where they wrote
       *  any.
       *
       *  Always written by the control plane, including on a card whose answer
       *  was withheld: a note belongs to no question, so nothing about it can
       *  say whether it was meant to be secret. That is the operator's own
       *  choice, made with the consequence in front of them. */
      note?: string;
    }
  | {
      kind: 'lifecycle';
      mark: MarkSubtype;
      /** Whether the session was up, down, unaccounted for — or exactly as it
       *  was — after this boundary. The one thing the drawing varies with,
       *  decided here beside the words rather than at the view: a mark and the
       *  register it is drawn in are the same statement about the session. */
      tone: LifecycleTone;
      label: string;
      /** What the mark means where the label alone cannot say it — carried
       *  here rather than written at the view, so the words and the subtype
       *  they belong to are decided in one place. */
      detail?: string;
      /** The control plane's own account of a transition nobody chose. */
      reason?: string;
      /** The boundary's own time (`state_since`), which is when the thing
       *  happened rather than when the record was written. Absent on records
       *  stored before the control plane carried it, and only then does the
       *  view fall back to the frame's timestamp. */
      at?: number;
    }
  | {
      /** A record this tunnel did not witness, read back afterwards out of the
       *  harness's own transcript. The words themselves are drawn by whatever
       *  ordinary item they turned into — a message, a tool call — and this
       *  wraps it rather than duplicating it, so an imported tool call reads
       *  exactly like a witnessed one with one thing added: the claim about
       *  where it came from. */
      kind: 'imported';
      item: TraceItem;
      /** When it was said, from the transcript's own record, never from the
       *  frame that carried it — the frame was written at import time, which
       *  can be hours later. */
      at?: number;
      /** Set on the last item of a message the session was stopped before it
       *  could answer. The model's reply was never persisted anywhere, so this
       *  is not a reply that failed to arrive; it is a turn that has no reply
       *  and never will. */
      unanswered?: boolean;
    }
  | {
      /** The edge of a held period, reconstructed rather than witnessed. */
      kind: 'importedBoundary';
      boundary: ImportedBoundary;
      label: string;
      detail?: string;
      /** What this account of the period is missing: why the words could not be
       *  read at all, or — on a period that *was* read — how much of the
       *  transcript would not parse. One field because they are one statement
       *  to a reader, and the two boundaries can never both make it: the server
       *  expresses `reason` on `unreadable` alone and `unreadable_lines` on
       *  `keyboard_resume` alone, structurally, so a boundary claiming both
       *  would be claiming the transcript was and was not read. */
      reason?: string;
      at?: number;
    }
  | {
      /** Something went wrong with the resident itself, said by the shim about
       *  its own troubles rather than by the harness or by the control plane.
       *
       *  Its own kind and not a lifecycle mark, on the same grounds
       *  `importedBoundary` is its own kind: nothing about the session's state
       *  changed, and a query for what the control plane recorded about a
       *  session's life must not be answered with the shim's account of its own
       *  spool. It is *drawn* like one — a rule across the conversation — since
       *  that is what it is to a reader. */
      kind: 'failure';
      subtype: ShimSubtype;
      label: string;
      /** What went wrong, in the app's words. Always present: the record's
       *  whole content is its subtype, and a rule carrying a label and nothing
       *  else would tell the operator less than the JSON used to. */
      detail: string;
      /** The record's own account of the particular occurrence — which binary,
       *  which errno, which request the harness asked about. Absent where the
       *  record carries none. */
      reason?: string;
    };

/** Every `type` a stored trace record carries.
 *
 *  All but three are the harness's own, forwarded by the shim exactly as it
 *  emitted them; `tunel`, `imported` and `native_adapter_refused` are this
 *  tunnel's, minted in
 *  `crates/tunel-cp/src/daemon/`. A `type` outside this list is drawn raw, and
 *  that is the design rather than a gap — a later harness may invent one, and a
 *  record whose shape nothing here understands must still be readable.
 *
 *  Declared as a union rather than left as literals in a `switch` so that
 *  `RECORD_READER` below is a total function of it: a word cannot be added to
 *  the vocabulary without a reader, and a reader cannot exist for a word the
 *  vocabulary does not name. */
export type RecordType = 'system' | 'assistant' | 'user' | 'result' | 'rate_limit_event' | 'tool_progress' | 'tunel' | 'imported'
  | 'native_adapter_refused';

/** Every subtype the `{"type":"tunel","subtype":…}` namespace holds — the
 *  control plane's marks, the approval pair, and the four the shim mints about
 *  its own troubles.
 *
 *  The namespace is snake_case throughout. `ResidentState`'s wire words, which
 *  ride the activity map and not the trace, are kebab-case; the two have been
 *  confused before, and a mark written in the wrong spelling is a word in a
 *  durable trace that no reader is looking for. */
export type TunelSubtype = MarkSubtype | ApprovalSubtype | ShimSubtype | WriteGrantSubtype
  | HiddenTunelSubtype | 'coordinator_message' | 'spawn_outcome' | 'native_delegation';

/** Control-plane facts consumed by the conversation projection but never
 *  drawn as rows. Their keys still participate in `TUNEL_SUBTYPES`, so a new
 *  durable word cannot be minted without the reader declaring it. */
type HiddenTunelSubtype = 'codex_turn_completed';

const HIDDEN_TUNEL_SUBTYPE: Record<HiddenTunelSubtype, true> = {
  codex_turn_completed: true,
};

/** The approval pair, from `request_record`/`resolved_record` in
 *  `crates/tunel-cp/src/daemon/approvals.rs`. */
export type ApprovalSubtype = 'approval_request' | 'approval_resolved';

export type WriteGrantSubtype = 'write-grant-phase' | 'write-grant-outcome';
export const GRANT_PHASES = [
  'approved-desired', 'stopping-old', 'starting-new', 'awaiting-registration',
  'rolling-back', 'failed',
] as const;
export type GrantPhase = (typeof GRANT_PHASES)[number];
export const GRANT_OUTCOMES = ['effective', 'rolled-back', 'stopped', 'expired'] as const;
export type GrantOutcome = (typeof GRANT_OUTCOMES)[number];

/** What the shim says about itself, from
 *  `crates/tunel-cp/src/bin/tunel-resident.rs`. */
export type ShimSubtype =
  | 'spool_overflow'
  | 'unknown_control_request'
  | 'harness_failed'
  | 'no_approval_channel'
  // What a Codex resident says about its own link to the app-server it drives.
  // Every one of these is a way for a resident to be alive and unable to do
  // what was asked of it, which is the state that is hardest to see from a
  // phone: the session looks open and nothing is happening.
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
  // What a Codex resident says about the operator's own answer to a card.
  // `approval_answer_not_delivered` is that adapter's own word for the trouble
  // `approval_answer_undeliverable` names above, on the other path; the two
  // are drawn in the same words below rather than renamed, because a rename
  // changes what an operator reads on a path that already ships.
  | 'approval_answer_not_addressable'
  | 'approval_answer_not_delivered'
  | 'steer_fell_back_to_turn_start'
  | 'unknown_server_request'
  | 'allowed_tools_not_applied'
  // A Codex resident's notes about its own sub-agents.
  | 'harness_version_unmeasured'
  | 'harness_events_dropped';

/** The words each of the shim's four troubles is drawn with, and the field its
 *  own account of the occurrence arrives in.
 *
 *  **Every one of these is the only account the operator gets of the thing it
 *  names** — not a friendlier restatement of a log line, and not a duplicate of
 *  some other signal. A resident with no approval channel refuses every gated
 *  call for its whole life without ever asking; a spool overflow is work that
 *  happened and will never be seen; `harness_failed` is why a session that
 *  looks like it is starting never starts. They reached the screen as
 *  `JSON.stringify` output until this build: complete, and unreadable.
 *
 *  `label` is upper case for the reason `REFUSED` is — it is a verdict rather
 *  than a description of something the session did — and `detail` is the
 *  sentence under it. `reason` names the record's own field, because the four
 *  do not agree on one: the two that carry server prose call it `detail`, the
 *  spawn failure calls it `error`, and the spool carries no sentence at all,
 *  only counts — so it says how to compose one out of them instead.
 *
 *  A table for the reason `LIFECYCLE` is one: a subtype added to `ShimSubtype`
 *  with nothing saying how it reads fails to compile here rather than reaching
 *  a phone as an unlabelled rule. */
const SHIM_FAILURE: Record<
  ShimSubtype,
  {
    label: string;
    detail: string;
    /** The record's own field to read the account out of. */
    reason?: string;
    /** Or, where the account is not a field but several, how to say it. Read
     *  only when `reason` names nothing; returns `undefined` where the record
     *  does not carry what the sentence needs, because a figure for how much
     *  was lost must be the record's and never this build's. */
    account?: (rec: Record<string, unknown>) => string | undefined;
  }
> = {
  harness_handshake_timeout: {
    label: 'NEVER STARTED TALKING',
    detail: 'Didn’t start. Try again.',
    reason: 'detail',
  },
  harness_thread_unusable: {
    label: 'NO SESSION',
    detail: 'No session to work in. Restart the session.',
    reason: 'detail',
  },
  harness_request_timed_out: {
    label: 'NO ANSWER',
    detail: 'The harness didn’t answer.',
    reason: 'detail',
  },
  harness_request_failed: {
    label: 'REFUSED BY THE HARNESS',
    detail: 'The harness refused a request.',
    reason: 'error',
  },
  harness_request_not_sent: {
    label: 'NOT SENT',
    detail: 'Couldn’t reach the harness.',
    reason: 'error',
  },
  harness_reply_unmatched: {
    label: 'ANSWER TO NOTHING',
    detail: 'The harness answered a question tunel didn’t ask.',
    reason: 'detail',
  },
  harness_history_unreadable: {
    // Not a failure of the session in front of the operator: this one is about
    // a period they are not looking at and cannot ask for again. It says the
    // consequence rather than the protocol defect, like the two above it.
    label: 'THE KEYBOARD PERIOD IS MISSING',
    detail: 'What was done at the keyboard can’t be shown here.',
    reason: 'detail',
  },
  harness_line_unreadable: {
    label: 'UNREADABLE',
    detail: 'Unreadable message (raw text below)',
    reason: 'raw',
  },
  message_undeliverable: {
    // The one on this list the operator is most likely to meet, and the only
    // one that is about words they typed themselves. It must not read as a
    // harness problem: their message did not arrive.
    label: 'YOUR MESSAGE DID NOT ARRIVE',
    detail: 'Send it again.',
    reason: 'detail',
  },
  approval_answer_undeliverable: {
    label: 'YOUR ANSWER DID NOT ARRIVE',
    detail: 'Your choice didn’t reach the question.',
    reason: 'detail',
  },
  approval_answer_not_delivered: {
    // The same event as the one above, reached down the Codex adapter's own
    // path and minted with its own word. Drawn identically on purpose: two
    // sentences for one trouble would tell the operator they had met two.
    label: 'YOUR ANSWER DID NOT ARRIVE',
    detail: 'Your choice didn’t reach the question.',
    reason: 'error',
  },
  approval_answer_not_addressable: {
    // Not the same as the two above: the answer reached the harness, and part
    // of what the operator sent had nowhere in it to go. The response shape is
    // a map keyed by question id, so an answer chosen from a question carrying
    // no id has no address — and delivering it under some other question's id
    // would be a choice the operator never made. Nothing else says this
    // happened: the control plane's own record says the request resolved,
    // which on its own reads as an answer that landed whole.
    label: 'PART OF WHAT YOU SENT DID NOT ARRIVE',
    detail: 'One of your answers had nowhere to go.',
    reason: 'detail',
  },
  steer_fell_back_to_turn_start: {
    // Not a failure: the words arrived. It is here because which path carried
    // them is the difference between redirecting work in flight and starting
    // fresh after it finished, and only the trace can say which happened.
    label: 'ARRIVED AFTER THE TURN',
    detail: 'The turn had ended, so your message started a new one.',
    reason: 'error',
  },
  unknown_server_request: {
    label: 'COULD NOT ASK YOU',
    detail: 'The harness asked something the phone can’t show, so it was refused.',
    reason: 'method',
  },
  allowed_tools_not_applied: {
    // Never drawn: `RECORD_READER.tunel` returns nothing for this subtype. The
    // entry remains so the subtype stays part of the vocabulary stored records
    // are checked against.
    label: 'ALLOWLIST IGNORED',
    detail: 'this harness has no tool allowlist, so that setting did nothing here',
    reason: 'detail',
  },
  harness_version_unmeasured: {
    // Sub-agents are still shown under an unmeasured version; this is what
    // to suspect first if they look wrong.
    label: 'VERSION NOT MEASURED',
    detail: 'Untested harness version — sub-agents may be shown wrongly.',
    reason: 'version',
  },
  harness_events_dropped: {
    label: 'EVENTS DROPPED',
    detail: 'Some early messages from the harness are missing.',
    reason: 'detail',
  },
  no_approval_channel: {
    label: 'CANNOT ASK YOU',
    detail: 'It can’t ask you, so it will refuse instead.',
    reason: 'detail',
  },
  harness_failed: {
    label: 'DID NOT START',
    detail: 'Couldn’t start. Try again.',
    reason: 'error',
  },
  spool_overflow: {
    label: 'RECORDS LOST',
    detail: 'Some messages were lost on the way.',
    // `report_drops` writes `dropped_records`, `dropped_bytes` and
    // `spool_max_bytes`, and they are the only quantification of the loss that
    // exists anywhere in this system. They were legible while the record was
    // drawn raw and nowhere at all once it had a sentence — a readable line
    // that says less than the JSON it replaced.
    account: (rec) => {
      const records = count(rec.dropped_records);
      const bytes = count(rec.dropped_bytes);
      const held = count(rec.spool_max_bytes);
      if (records === undefined || bytes === undefined || held === undefined) return undefined;
      return (
        `${records} ${plural(records, 'record')} and ${bytes} ${plural(bytes, 'byte')} ` +
        `lost; at most ${held} bytes can wait`
      );
    },
  },
  unknown_control_request: {
    label: 'NOT UNDERSTOOD',
    detail: 'The harness asked for something tunel can’t answer.',
    reason: 'detail',
  },
};

const isShimSubtype = (v: unknown): v is ShimSubtype =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(SHIM_FAILURE, v);

/** The boundaries an imported record can be.
 *
 *  Deliberately its own list rather than two more `LifecycleMark`s. That type
 *  is one word per transition the control plane actually performed and
 *  recorded, out of the server's own `MarkKind`; neither of these is one.
 *  Nothing witnessed a keyboard resume — it is inferred from the transcript's own
 *  timestamps — and "we could not read it" is not something that happened to
 *  the session at all. Folding them in would make that type stop meaning what
 *  its comment says it means. */
export type ImportedBoundary = 'keyboard_resume' | 'unreadable';

/** The words each imported boundary is drawn with. A table for the same reason
 *  `LIFECYCLE` is one: adding a boundary without saying what it reads as fails
 *  to compile here rather than reaching a phone unlabelled. */
const IMPORTED_BOUNDARY: Record<ImportedBoundary, { label: string; detail?: string }> = {
  keyboard_resume: {
    label: 'Carried on at a keyboard',
    detail:
      'Read back afterwards from the terminal’s own transcript. Nothing here saw it happen.',
  },
  unreadable: {
    // The honest failure, and the reason it is a record at all: a conversation
    // that resumed with a hole in it and no mark over the hole would read as
    // though nothing had been missed.
    label: 'What was said at the keyboard could not be read',
    detail: 'Nothing has been reconstructed from it.',
  },
};

const isImportedBoundary = (v: unknown): v is ImportedBoundary =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(IMPORTED_BOUNDARY, v);

/** The subtypes that are *transitions*: the session was up and now is not, or
 *  was held at a terminal and now is not.
 *
 *  Once one per mark in `crates/tunel-cp/src/lifecycle.rs`, and no longer —
 *  that enum grew an eighth kind, `Refused`, which is not a transition at all:
 *  nothing about the session changed, a command aimed at it was turned away
 *  before it ran. It is a mark on the session and is drawn as one, but it
 *  belongs to neither this list nor the table below, both of which say what the
 *  session *became*. `MarkSubtype` is the full mirror of the marks — and only
 *  of those; `TunelSubtype` above is the mirror of the whole subtype namespace,
 *  of which the marks are one part. `refused` is composed by `refusalItem`,
 *  since its words come from two more fields and not from the subtype alone.
 *
 *  The server's own authority for these eight words is `MarkDetail::SUBTYPES`,
 *  a list something can walk — not `MarkKind`, which is the shape the
 *  **registry file** holds while an obligation waits and is nested where the
 *  wire is flat. Mirror the wire: `command` and `because` arrive beside
 *  `subtype`, not under it.
 *
 *  These words go into a durable trace and are read back months later, so the
 *  list is a mirror of the server's and not a restatement of it: a subtype
 *  missing here renders as an unrecognised record, visible and unstyled, rather
 *  than vanishing.
 *
 *  Mirrored by hand, and knowingly so — this file and `lifecycle.rs` agree
 *  because two people kept them in step, which is why the comment above went
 *  stale the moment an eighth kind landed. It is extended once more here
 *  because the operator has to be able to see a refusal, not because hand
 *  mirroring is the intended end state: generating both sides from one schema
 *  is what removes this, and until then every addition costs a paired edit. */
export type LifecycleMark =
  | 'handed_off'
  | 'picked_up'
  | 'resumed'
  | 'interrupted'
  | 'stopped'
  | 'exited'
  | 'unreachable';

/** Every subtype a control-plane mark record can carry — the transitions, plus
 *  the refusal. What `data-lifecycle` on the row says, so a test or an agent
 *  asking "what did the control plane record here?" reads the server's own word
 *  rather than the prose beside it. */
export type MarkSubtype = LifecycleMark | 'refused';

/** What the session was after the boundary. `lost` is its own value and not a
 *  shade of `ended`, for the same reason `Unreachable` is its own state on the
 *  server: absence of evidence is not death, and a reader deciding whether to
 *  go and look at the machine needs to see the difference.
 *
 *  `unchanged` is the refusal's, and is not a shade of `ended` either: a
 *  refused command left the session exactly as it was, and drawing it in the
 *  register that means "and it is down" would report a stop that never
 *  happened. It draws the hollow dot every non-live mark draws and takes no
 *  colour of its own — the alarm register belongs to `lost`, which is the one
 *  mark that asks the operator to go and look at the machine. */
export type LifecycleTone = 'live' | 'ended' | 'lost' | 'unchanged';

/** The words each mark is drawn with, and the register it is drawn in.
 *
 *  A table rather than a `switch`, so that adding a subtype to `LifecycleMark`
 *  without saying what it reads as fails to compile here rather than reaching
 *  a phone as an unlabelled rule across the conversation.
 *
 *  Two of these say what was *ordered* rather than what was witnessed, matching
 *  what the server's own table asserts: `interrupted` stands even where the
 *  interrupt's kill failed, and `resumed`/`picked_up` are written when the
 *  relaunch is ordered, not when the harness speaks again. The labels are
 *  worded to survive that — "interrupted to be relaunched" is true of an
 *  interrupt that did not complete, "relaunched" would not be. */
const LIFECYCLE: Record<LifecycleMark, { tone: LifecycleTone; label: string; detail?: string }> = {
  // The wording that shipped before this round, kept: it is the one mark whose
  // meaning is a *hole* in the record rather than a change of state, and the
  // sentence explaining that is the whole reason the marker exists.
  handed_off: {
    tone: 'ended',
    label: 'Handed off to a terminal',
    detail: 'Anything said there is not recorded here until it is picked back up.',
  },
  picked_up: { tone: 'live', label: 'Picked back up from the terminal' },
  resumed: { tone: 'live', label: 'Resumed' },
  interrupted: { tone: 'live', label: 'Interrupted to be relaunched' },
  stopped: { tone: 'ended', label: 'Stopped' },
  // Distinguished from `stopped` in words, because they are different news: a
  // stop is something a person did, and this is the session reaching its own
  // end with nobody asking.
  exited: { tone: 'ended', label: 'Ended on its own' },
  unreachable: { tone: 'lost', label: 'Contact lost' },
};

const isLifecycleMark = (v: unknown): v is LifecycleMark =>
  typeof v === 'string' && Object.prototype.hasOwnProperty.call(LIFECYCLE, v);

/** The two vocabularies this build has words for, published for the
 *  conformance gate that holds them against the Rust that mints them.
 *
 *  Derived from the tables rather than written out again, the way
 *  `RECORD_TYPES` and `TUNEL_SUBTYPES` below are: a second list would be one
 *  more thing agreeing by description, and a word deleted from a table would
 *  go on being claimed by the list nobody updated.
 *
 *  Nothing in this file consults them — the lookups above fall back on the
 *  table itself — so their only reader is `pwa/test/vectors.test.ts`. That is
 *  deliberate: the drift these catch is between languages, and only a test
 *  reading both sides can see it. */
export const REFUSED_COMMANDS: readonly RefusedCommand[] =
  Object.keys(REFUSED_COMMAND) as RefusedCommand[];

export const REFUSAL_REASONS: readonly RefusalReason[] =
  Object.keys(REFUSAL_REASON) as RefusalReason[];

/** The rule's own word. Upper case because it is a label on a rule rather than
 *  a sentence — the other marks read as prose because they describe something
 *  that happened to the session, and this one is a verdict on a command. */
const REFUSAL_LABEL = 'REFUSED';

/** What a word this build has never heard of reads as.
 *
 *  A later server may refuse a command, or refuse for a reason, that did not
 *  exist when this bundle was built. Rendering the word it sent would put an
 *  unvetted string on the screen, which is the one thing the record's shape
 *  exists to prevent — so the row says honestly that it does not know, and the
 *  record itself is still in the trace for anyone who needs the word. */
const UNKNOWN_COMMAND = 'A command this build does not know';
const UNKNOWN_REASON = 'it was refused for a reason this build does not know';

/** A table lookup that cannot be walked off its own table: `hasOwnProperty`
 *  rather than a truthiness test, so a `subtype` of `"toString"` reads as a
 *  word nobody knows and not as a function off the prototype chain.
 *
 *  Every lookup in this file on a word that arrived over the wire goes through
 *  here. One of them — the tool table — is provably safe without it today,
 *  because nothing on `Object.prototype` is a string and the caller falls back
 *  on anything that is not one; it goes through here anyway, so that a reader
 *  does not have to re-derive that, and so the next table added does not have
 *  to be argued about. */
function own<T>(table: Record<string, T>, v: unknown): T | undefined {
  return typeof v === 'string' && Object.prototype.hasOwnProperty.call(table, v)
    ? table[v]
    : undefined;
}

/** The same lookup where a miss has a word of its own to fall back to. */
function wordFrom(table: Record<string, string>, v: string, unknown: string): string {
  return own(table, v) ?? unknown;
}

/** The card the phone draws, projected from `crates/tunel-cp/src/approval.rs`'s
 *  `ApprovalCard`. `card` is the tag on the wire (`#[serde(tag = "card",
 *  rename_all = "snake_case")]`). */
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
  /** Whether the operator may answer in their own words rather than only by
   *  tapping. Both harnesses expect the *client* to offer that: Codex marks it
   *  per question, and Claude's `AskUserQuestion` tells the model not to write
   *  an "Other" option because one is provided automatically. This app is that
   *  client, so without this the model's invitation to type is dropped. */
  isOther: boolean;
  /** Whether the harness asked for an answer it does not want echoed on the
   *  screen. Only a question with no options can be typed into at all, so this
   *  reaches the card as the field's `type`; on a question that offers options
   *  it has nothing to act on. */
  isSecret: boolean;
  options: { label: string; description: string }[];
}

/** The harness's own offer, carried opaquely. `label` is what the button says;
 *  `raw` goes back to the server untouched — the server requires byte-equality
 *  with what the harness offered, so `raw` must never be reshaped. */
export interface ApprovalSuggestion {
  label: string;
  raw: unknown;
}

const CLIP = 80;

/** The input field that identifies a call of each tool, for the one-line summary. */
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

/** A Claude sidechain transcript arrives as a durable native attribution
 *  receipt, not as an ordinary Claude record. Only the exact typed envelope
 *  and its repeated session/agent identity fields authorize using the Claude
 *  parser; every malformed or lookalike shape stays visible as the receipt's
 *  full raw JSON. */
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
  // Use the same role distinction as the ordinary Claude trace. A user record
  // without the tunnel's explicit operator marker is harness context, not a
  // claim that the owner typed those words.
  const items = blocks(item, role, role === 'user' && item.tunel_origin !== 'operator');
  if (items.length === 1 && items[0]?.kind === 'raw') return [raw(body)];
  return [{ kind: 'nativeClaudeHistory', items, source: body }];
}

/** Whether a stored record is one of the control plane's native child
 *  receipts: the envelope `persist_native_projection` writes on a child's
 *  channel — `event_id` beside `raw: { method, params }`. Read by the tail to
 *  keep every such record out of a parent conversation, whatever its method. */
export function isNativeReceipt(body: unknown): body is NativeReceipt {
  return isObj(body) && typeof body.event_id === 'string' && isObj(body.raw)
    && typeof body.raw.method === 'string' && isObj(body.raw.params);
}

interface NativeReceipt {
  event_id: string;
  raw: { method: string; params: Record<string, unknown> } & Record<string, unknown>;
}

/** The text of an inter-agent message's content blocks, or nothing where no
 *  block is text. */
function agentMessageText(content: unknown): string | undefined {
  if (!Array.isArray(content)) return undefined;
  const parts = content.filter((block): block is { text: string } =>
    isObj(block) && block.type === 'input_text' && typeof block.text === 'string');
  return parts.length > 0 ? parts.map((block) => block.text).join('\n') : undefined;
}

/** One native child receipt, read in the child's own pane.
 *
 *  - `native/collaboration` is an inter-agent message the harness wrote as a
 *    raw `agent_message`: author and recipient are agent paths. Drawn as an
 *    authored text row, and which side of the conversation it sits on is
 *    decided by path depth — agent paths are hierarchical, so the deeper of
 *    the two is the child and a message it authored is the child's reply;
 *    one authored by the shallower path is the task it was given.
 *  - `native/delegation-detail` is the delegation's own payload, kept off the
 *    parent: drawn as an activity row with the prompt and result in words.
 *  - A receipt carrying `params.item` (`native/history`, `item/completed`,
 *    `item/started`) draws that item the way the harness's own records do.
 *  - Proven harmless lifecycle bookkeeping is suppressed. Other notifications,
 *    including goal/usage evidence and failures, keep a closed labelled raw
 *    disclosure. Unknown or detail-bearing success payloads stay inspectable. */
/** The message a peer notice carried, from the structured `origin` the
 *  harness writes beside the prose, or from the prose's own tag where a
 *  record carries only that. One body or several, joined by a line. */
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

/** `native/claude-peer-turn`: the control plane's receipt for a root record
 *  of the owner's transcript that a verified child's `SendMessage` caused.
 *  Read only when the item is a root record of the named session and the
 *  notice is the harness's own `isMeta` user record naming this child;
 *  anything else stays raw rather than being drawn as a conversation. */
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
  // A `user` record here is the harness feeding tool results back to the
  // parent, never the operator; it reads as context, as the ordinary tail
  // reads one without the operator's marker.
  const items = item.type === 'user' ? blocks(item, 'user', true) : toTraceItems(item);
  if (items.length === 1 && items[0]?.kind === 'raw') return [raw(body)];
  return [{ kind: 'nativePeerTurn', itemUuid: item.uuid, answered, items, source: body }];
}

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
    return [{ ...raw(body), label: message !== undefined ? `Child error · ${message}` : 'Child error' }];
  }
  return [{ ...raw(body), label: `Child notification · ${method}` }];
}

function onlyKeys(value: Record<string, unknown>, keys: readonly string[]): boolean {
  return Object.keys(value).every(key => keys.includes(key));
}

function harmlessThreadStatus(value: unknown): boolean {
  return isObj(value) && onlyKeys(value, ['type'])
    && (value.type === 'idle' || value.type === 'notLoaded');
}

/** A thread's unread marker moving: bookkeeping on the owner's thread and, in
 *  principle, a child's. Folded only when it carries nothing but the thread id
 *  and the marker. */
function harmlessReadState(params: Record<string, unknown>): boolean {
  return onlyKeys(params, ['threadId', 'readState'])
    && typeof params.threadId === 'string' && params.threadId !== ''
    && isObj(params.readState);
}

/** Codex's start-up note that the features tunel switches on are unfinished.
 *  Every thread printed it, children included, and it says nothing the
 *  operator can act on; the resident now asks Codex not to send it, and this
 *  hides the copies already stored. Matched on the sentence's opening words,
 *  which name the condition, rather than on the feature list after them. */
function isUnstableFeaturesWarning(method: string, params: Record<string, unknown>): boolean {
  return method === 'warning' && typeof params.message === 'string'
    && params.message.startsWith('Under-development features enabled');
}

/** A method name alone cannot prove harmlessness: even lifecycle notifications
 *  may carry system errors, transcript or future detail. Fold only validated
 *  empty bookkeeping shells; preserve everything else in a raw disclosure. */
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

/** One line, whitespace collapsed, clipped to a character count so a test can assert it. */
function clip(s: string): string {
  const flat = s.replace(/\s+/g, ' ').trim();
  return flat.length <= CLIP ? flat : `${flat.slice(0, CLIP - 1)}…`;
}

function toolSummary(name: string, input: unknown): string {
  if (input === null || typeof input !== 'object') return name;
  const obj = input as Record<string, unknown>;
  const named = own(IDENTIFYING, name);
  let v: unknown = named !== undefined ? obj[named] : undefined;
  // An unlisted tool, or one whose identifying field is missing: the first
  // string field in key order is the best guess available and beats showing
  // nothing but a tool name.
  if (typeof v !== 'string') v = Object.values(obj).find((x) => typeof x === 'string');
  return typeof v === 'string' ? `${name}: ${clip(v)}` : name;
}

/**
 * The full input, readable. `JSON.stringify` would render a shell command or a
 * written file body as one line littered with `\n` — unreadable exactly when
 * someone is inspecting it — so string values print raw under their key.
 *
 * Exported because the approval card shows the same thing for the same reason:
 * the input a tool call *would* run, in the form a person can check. Two
 * spellings of it would let the card and the trace disagree about what a
 * request contains.
 */
export function detailOf(input: unknown): string {
  if (input === null || typeof input !== 'object') return JSON.stringify(input ?? null);
  const parts: string[] = [];
  for (const [k, v] of Object.entries(input as Record<string, unknown>)) {
    parts.push(typeof v === 'string' ? `${k}:\n${v}` : `${k}: ${JSON.stringify(v)}`);
  }
  return parts.join('\n\n');
}

/** A tool result's content is either a string or a list of blocks. */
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
 * `role: 'user'` text blocks come from two sources indistinguishable on the
 * wire: something the operator typed, and something the harness injected into
 * its own conversation mid-turn — a skill's body, say. Only the control plane
 * knows which, because it writes the operator's own records itself
 * (`deliver_chat`, marked `tunel_origin: "operator"`). `textAsContext` is that
 * verdict, decided once by the caller: true renders a text block as collapsed
 * context, like a tool call, rather than as though the operator sent it.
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
      // The model's reasoning, closed like a tool call. Claude often sends
      // only a signature with empty text, which has nothing to show: that is
      // the model thinking, said without words.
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
  // A content array that produced nothing would make the record disappear.
  // Keeping it raw is the same rule as an unknown shape: visible, unstyled.
  return out.length > 0 ? out : [raw(rec)];
}

const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

/** A string field the server sends as `null` when absent — `Option<String>`
 *  through `serde_json::json!` renders `None` as an explicit `null`, not a
 *  missing key, so both have to read as "not present." */
function optionalString(v: unknown): string | undefined {
  return typeof v === 'string' ? v : undefined;
}

/** A count the record carries, or `undefined` where it carries nothing this
 *  build can read as one. The counts this is used on are the only measure of a
 *  loss that exists anywhere, so a record that does not carry them leaves the
 *  sentence unsaid rather than having a figure supplied for it. */
function count(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}

/** The noun for a count. One is the count every sentence with a number in it
 *  reads wrong on, and it is never the rare case: a spool reports its first
 *  drop as readily as its thousandth, and a transcript with one truncated write
 *  loses exactly one line. */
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
  // Absent on every card written before the field existed, and absent on the
  // wire for every question that is not secret — the control plane skips it
  // when false. So a missing field is `false`, and only a value of the wrong
  // type refuses the card.
  if (v.is_secret !== undefined && typeof v.is_secret !== 'boolean') return null;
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
    // Absent on every card stored before the field existed, and absent on the
    // wire whenever false, so absence means false rather than unknown.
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

/** The one place that turns the wire's internally-tagged `card` object into a
 *  typed view. Anything short of the exact shape returns `null` — the caller
 *  falls the whole record to `raw` rather than render a card missing a field
 *  this screen uses to talk a person into granting authority. */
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
  // An effective claim is trusted only when the typed outcome names its
  // registered generation and effective revision, both of which the daemon
  // includes on this record. A thinner record remains raw rather than making
  // the requested revision look effective by implication.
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

/** `setMode` describes itself with a mode name and where it applies; neither
 *  is a closed set on this side, so an unfamiliar mode still reads rather than
 *  vanishing into the generic fallback. */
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
  return dest === 'session' ? `${label} for this session` : dest ? `${label} (${dest})` : label;
}

/** `addRules` carries one or more `{toolName, ruleContent}` pairs; the label
 *  names what would be allowed rather than the suggestion's own type tag. */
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

/** Every suggestion the harness offers gets a label, however unfamiliar its
 *  shape — dropping an offer nobody recognises is worse than showing a
 *  generic button for it, since the raw object it applies rides along
 *  regardless of what the label says. */
export function suggestionLabel(s: unknown): string {
  if (isObj(s)) {
    if (s.type === 'setMode') return describeSetMode(s);
    if (s.type === 'addRules') return describeAddRules(s);
  }
  // Codex's own offer, and a bare string rather than an object: the control
  // plane matches a returned offer against the stored request by whole-value
  // equality, so the shim forwards the wire word exactly as the harness said
  // it. Its own branch because the generic label below says nothing at all,
  // and this button appears on the screen where authority is granted — the
  // one place a label that does not say what it does is worst.
  if (s === 'acceptForSession') return "Don't ask again for this session";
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

/** Every outcome `resolved_record` (`crates/tunel-cp/src/daemon/approvals.rs`)
 *  can write, and the whole of what this build will read.
 *
 *  One list, with the item type derived from it, because two spellings of it
 *  is a defect this file has already produced: a record whose outcome is not
 *  named here is refused outright, draws as a raw line, and — because the card
 *  above it folds its buttons on the *presence* of a resolution — leaves the
 *  operator a live card for a question that has already been settled. So a
 *  word the server can write and this list does not name is not a cosmetic
 *  gap; it is a control that still asks.
 *
 *  `withdrawn` is the harness taking a question back — a turn ended, was
 *  interrupted, or the server cleared the request. Deliberately not folded
 *  into `expired`, which says the operator let a window close on them: nobody
 *  missed anything here, and telling them they did is telling them something
 *  untrue about their own attention. */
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
    // Read only where it is a boolean, unlike `reply` above which falls the
    // whole record to `raw`. A malformed flag is no information about the rule,
    // and no information is the safe answer: it draws nothing. Refusing the
    // record over it would cost the outcome — which is the record's content —
    // to save a footnote.
    ...(typeof rec.suggestion_applied === 'boolean'
      ? { suggestionApplied: rec.suggestion_applied }
      : {}),
    // Read on the same terms and for the same reason. This one was written by
    // the control plane, stored, and then thrown away here — leaving the row
    // that draws the resolution unable to say the answer had been kept back,
    // and a withheld answer indistinguishable from an answer of no words.
    ...(typeof rec.answer_withheld === 'boolean'
      ? { answerWithheld: rec.answer_withheld }
      : {}),
    // Lenient like the two above and unlike `reply`, which falls the whole
    // record to `raw`: the outcome is the record's content, and a malformed
    // note is not worth costing it.
    ...(typeof rec.note === 'string' && rec.note !== '' ? { note: rec.note } : {}),
  };
}

/** One lifecycle marker, from a record whose subtype is already known to be
 *  one. Deliberately lenient about everything except the subtype, which is the
 *  opposite of `parseApprovalRequest` above and for the opposite reason: an
 *  approval card talks a person into granting authority and must not be drawn
 *  from a record missing a field, whereas this record's whole content *is* its
 *  subtype. A malformed `state_since` or a `reason` that is not a string costs
 *  the time or the explanation; falling the record to `raw` over either would
 *  cost the account of the boundary itself, which is the thing worth having.
 *
 *  `state_since` is read as the time, never `frame.ts` — the drain stamps `ts`
 *  when the record is written, and an obligation queued by a one-shot process
 *  can be discharged a daemon restart later. The frame's own time is the
 *  fallback and only that: records written before the control plane carried
 *  `state_since` have no other answer, and "when we wrote it down" is nearer
 *  the truth than nothing. */
function lifecycleItem(rec: Record<string, unknown>, mark: LifecycleMark): TraceItem {
  const spec = LIFECYCLE[mark];
  const at = rec.state_since;
  const reason = optionalString(rec.reason);
  return {
    kind: 'lifecycle',
    mark,
    tone: spec.tone,
    label: spec.label,
    ...(spec.detail !== undefined ? { detail: spec.detail } : {}),
    ...(reason !== undefined ? { reason } : {}),
    ...(typeof at === 'number' && Number.isFinite(at) ? { at } : {}),
  };
}

/** One refusal: a command aimed at this session was turned away at the wire and
 *  never acted on.
 *
 *  A mark on the session and drawn as one, because that is what it is — the
 *  trace is the account of a session's life, and a command that was refused is
 *  something that happened to it. A banner would fade, and be invisible both to
 *  an operator who was not holding the phone and to an agent reading the trace
 *  afterwards.
 *
 *  **Every word here is the app's.** The record carries `command` and `because`
 *  and no prose at all, so the sentence is composed from two tables that fail
 *  to build when a word arrives with nothing saying how to read it. Both tables
 *  fall back rather than quote: an unrecognised word is described, never
 *  rendered.
 *
 *  Strict about the two words and lenient about the time, which is the opposite
 *  balance to `lifecycleItem` and follows from the same rule. A lifecycle
 *  mark's whole content is its subtype, so a bad `state_since` costs only a
 *  clock reading; a refusal's content *is* the two words, and a rule across the
 *  conversation saying nothing but `REFUSED` tells the operator less than the
 *  record does. With either word unreadable the caller falls the record to
 *  `raw`, where it is visible, unstyled and complete.
 *
 *  The record never carries a `reason`: the server writes none for a refusal,
 *  deliberately, because a sentence beside the two words would be server prose
 *  a phone renders as it stands. Nothing here reads one. */
function refusalItem(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.command !== 'string' || typeof rec.because !== 'string') return null;
  const command = wordFrom(REFUSED_COMMAND, rec.command, UNKNOWN_COMMAND);
  const because = wordFrom(REFUSAL_REASON, rec.because, UNKNOWN_REASON);
  const at = rec.state_since;
  return {
    kind: 'lifecycle',
    mark: 'refused',
    // Nothing about the session changed; see `LifecycleTone`.
    tone: 'unchanged',
    label: REFUSAL_LABEL,
    detail: `${command} — ${because}`,
    ...(typeof at === 'number' && Number.isFinite(at) ? { at } : {}),
  };
}

/** One of the shim's four troubles, from a record whose subtype is already
 *  known to be one.
 *
 *  Lenient about everything except the subtype, which is `lifecycleItem`'s
 *  balance and follows from the same rule: this record's whole content *is* its
 *  subtype, and a shim that stopped writing its `detail` — or wrote a number
 *  where a sentence was — must still reach the operator with the news that its
 *  resident cannot ask them anything. Losing the explanation costs the
 *  explanation; falling the record to `raw` would cost the account itself,
 *  which is the thing worth having.
 *
 *  The reason is read from a field this table names, never from one the record
 *  names: a key chosen by the sender is how a lookup comes to walk somewhere
 *  nobody intended. */
function failureItem(rec: Record<string, unknown>, subtype: ShimSubtype): TraceItem {
  const spec = SHIM_FAILURE[subtype];
  const reason =
    spec.reason !== undefined ? optionalString(rec[spec.reason]) : spec.account?.(rec);
  return {
    kind: 'failure',
    subtype,
    label: spec.label,
    detail: spec.detail,
    ...(reason !== undefined ? { reason } : {}),
  };
}

/** One imported record.
 *
 *  A boundary record carries a `subtype` and no words; anything else is
 *  something that was said, and is turned into ordinary items by exactly the
 *  code that renders a witnessed message — the server normalises a typed
 *  prompt's plain-string content into the block shape before it ever reaches
 *  here, so there is one parser rather than two. Each item is then wrapped, so
 *  what a reader sees is the record it would have seen with the one extra
 *  claim that nothing here witnessed it.
 *
 *  Two forms of the same envelope, one per harness. Claude's carries a `role`
 *  and the harness's own `message`; a Codex thread has neither, and what a held
 *  period carries back is the app-server's own `ThreadItem` under `item`. They
 *  are told apart by which of the two the record carries and not by the
 *  session's harness — an `imported` record is this control plane's own and is
 *  settled before the harness is consulted at all — and the shapes are
 *  disjoint, so nothing here has to guess.
 *
 *  Lenient about the time and strict about the shape, the same split
 *  `lifecycleItem` makes: a missing `at` costs a clock reading, whereas a
 *  record whose role this build does not recognise could be drawn as the wrong
 *  person's words, which is the one failure this whole path exists to avoid. */
function importedItems(rec: Record<string, unknown>, body: unknown): TraceItem[] {
  const raw_at = rec.at;
  const at = typeof raw_at === 'number' && Number.isFinite(raw_at) ? raw_at : undefined;
  if (rec.subtype !== undefined) {
    if (!isImportedBoundary(rec.subtype)) return [raw(body)];
    const spec = IMPORTED_BOUNDARY[rec.subtype];
    // A transcript this control plane could only partly read has to say so, or
    // the period reads as reconstructed whole. The server omits the count when
    // it read every line — "a zero written out reads as a claim rather than as
    // silence" — so anything that is not a positive number is silence here
    // too, and a phone must not manufacture the claim the server withheld.
    const lines = count(rec.unreadable_lines);
    const partly =
      lines !== undefined && lines > 0
        ? `${lines} ${plural(lines, 'line')} could not be read`
        : undefined;
    const reason = optionalString(rec.reason) ?? partly;
    return [
      {
        kind: 'importedBoundary',
        boundary: rec.subtype,
        label: spec.label,
        ...(spec.detail !== undefined ? { detail: spec.detail } : {}),
        ...(reason !== undefined ? { reason } : {}),
        ...(at !== undefined ? { at } : {}),
      },
    ];
  }
  // A held Codex item, through the same mapper a witnessed Codex record goes
  // through: an imported command has to read exactly like a live one with the
  // one claim added, and a second mapper is how the two come to disagree about
  // a record the server writes identically for both. An item kind this build
  // does not know reaches `raw` there and is wrapped like any other, so a
  // changed shape is a visible line rather than an absent one.
  if (isObj(rec.item)) return wrapImported(codexItem(rec.item, body), rec, at);
  if (rec.role !== 'user' && rec.role !== 'assistant') return [raw(body)];
  const role = rec.role;
  // The same verdict the live path makes on a `user` record, and for the same
  // reason: only what the operator actually typed reads as theirs. The server
  // marks a typed prompt with the marker `deliver_chat` uses, so one rule
  // covers both paths.
  const items = blocks(rec, role, role === 'user' && rec.tunel_origin !== 'operator');
  return wrapImported(items, rec, at);
}

/** The rows one imported record turned into, each carrying the claim about
 *  where it came from.
 *
 *  One wrapper for both forms of the envelope, because the wrapper is the same
 *  statement however the rows underneath it were produced — and because the
 *  `unanswered` rule below is about a *record*, not about a harness. */
function wrapImported(
  items: TraceItem[],
  rec: Record<string, unknown>,
  at: number | undefined,
): TraceItem[] {
  return items.map((item, i) => ({
    kind: 'imported' as const,
    item,
    ...(at !== undefined ? { at } : {}),
    // On the last item only. A record can produce several rows, and a mark
    // repeated under each of them would read as several unanswered messages
    // where there is one.
    ...(rec.unanswered === true && i === items.length - 1 ? { unanswered: true as const } : {}),
  }));
}

/** One result record. No result text means this is not the shape we know. */
function resultItem(rec: Record<string, unknown>): TraceItem | null {
  if (typeof rec.result !== 'string') return null;
  const secs =
    typeof rec.duration_ms === 'number' ? ` (${(rec.duration_ms / 1000).toFixed(1)}s)` : '';
  const sub = rec.subtype === 'success' ? '' : `${String(rec.subtype ?? 'result')}: `;
  return { kind: 'result', text: `${sub}${rec.result}${secs}` };
}

/** How one `tunel` subtype is read. `null` means "no item" and the caller draws
 *  the record raw — either because the record was the wrong shape for the
 *  subtype it claims, or because this build has no words for the subtype at
 *  all. Both are the same answer on the screen and deliberately so: a record
 *  the app could not turn into a row is shown as itself. */
type SubtypeReader = (rec: Record<string, unknown>) => TraceItem | null;

/** Every `tunel` subtype that is neither a lifecycle mark nor one of the shim's
 *  troubles, and how each is read.
 *
 *  The other two thirds are dispatched by `isLifecycleMark` against `LIFECYCLE`
 *  and by `isShimSubtype` against `SHIM_FAILURE`, each keyed by its own union
 *  and therefore just as total; splitting them keeps eleven words from being
 *  restated here. `TUNEL_SUBTYPES` below is the union of the three tables'
 *  keys, so the vocabulary this file publishes is the one its dispatch actually
 *  consults and cannot drift from it. */
const TUNEL_SUBTYPE: Record<
  Exclude<TunelSubtype, LifecycleMark | ShimSubtype | HiddenTunelSubtype>,
  SubtypeReader
> = {
  // Its words come from two more fields rather than from the subtype alone,
  // which is why it is not one of the marks in `LIFECYCLE`.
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

/** The control plane's own record of the session's life, not something the
 *  harness said. Nothing else marks a stop, a resume, an exit or the period a
 *  terminal holds a session, so without these the trace reads as one unbroken
 *  conversation across boundaries where it is nothing of the kind — the words
 *  either side of a stop were said to two different processes, hours apart.
 *
 *  `handed_off` and `picked_up` were the only two of these once, written by an
 *  inference in the daemon rather than by the transition itself. They are the
 *  same words on the wire, so records stored by that older server still land
 *  here and still read; what changed is who writes them and that they now carry
 *  their own time. */
function tunelItem(rec: Record<string, unknown>): TraceItem | null {
  if (isLifecycleMark(rec.subtype)) return lifecycleItem(rec, rec.subtype);
  if (isShimSubtype(rec.subtype)) return failureItem(rec, rec.subtype);
  const read = own(TUNEL_SUBTYPE, rec.subtype);
  return read ? read(rec) : null;
}

/** The harness's own system records. `init` is a per-turn header (see below).
 *  The sub-agent bookkeeping Claude emits is drawn only where it says
 *  something: a child's task as its first message, how it ended, and nothing
 *  for progress ticks, task lists or hook lifecycle. Anything else stays raw. */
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
    case 'task_started':
      if (rec.task_type !== undefined && rec.task_type !== 'local_agent') return [];
      return typeof rec.prompt === 'string' && rec.prompt !== ''
        // The parent wrote it, not the operator: never labelled "You".
        ? [{ kind: 'text', role: 'user', text: rec.prompt, author: 'Task from parent' }] : [];
    case 'task_notification': {
      // Every task ends with one of these, a shell command's as well as a
      // sub-agent's, and the record does not say which. Measured on 2.1.312:
      // a sub-agent's id starts "a" and a completed one carries `usage`; a
      // shell's id starts "b" and carries none. Either mark reads as a
      // sub-agent; a misjudgement changes only the word, never hides the line.
      if (typeof rec.status !== 'string') return [];
      const agent = rec.usage !== undefined || (typeof rec.task_id === 'string' && rec.task_id.startsWith('a'));
      return [{ kind: 'note', text: `${agent ? 'Sub-agent' : 'Background task'} ${rec.status}` }];
    }
    default:
      return [raw(body)];
  }
}

/** How one record of one `type` is read. `body` rides alongside `rec` because
 *  the raw fallback stringifies the record as it arrived, not as this file
 *  narrowed it. */
type RecordReader = (rec: Record<string, unknown>, body: unknown) => TraceItem[];

/** How one record of each `type` is read. Total over `RecordType`, so a word
 *  cannot join that vocabulary without something here that reads it. */
const RECORD_READER: Record<RecordType, RecordReader> = {
  // The harness emits an init record at the start of every turn, carrying the
  // working directory, the model and its whole tool list. It is a per-turn
  // context header, not news that a session began — rendered in the
  // conversation it reads as though the session restarted on every message,
  // and it is several kilobytes of lists nobody reads. The folder and the
  // model it carries belong to the session, and the header shows them there.
  system: (rec, body) => systemItems(rec, body),
  assistant: (rec) => blocks(rec, 'assistant'),
  // Only `deliver_chat`'s own records carry the marker; everything else
  // shaped like a user message is something the harness said on its own.
  user: (rec) => blocks(rec, 'user', rec.tunel_origin !== 'operator'),
  result: (rec, body) => [resultItem(rec) ?? raw(body)],
  // The harness's account bookkeeping, sent as often as every turn. Nothing to
  // read while the account is allowed; anything else (a rejection) is a
  // sentence the operator needs, so it is drawn raw rather than hidden.
  rate_limit_event: (rec, body) => {
    const info = rec.rate_limit_info;
    return isObj(info) && (info.status === 'allowed' || info.status === 'allowed_warning')
      ? [] : [raw(body)];
  },
  // Claude Code's heartbeat while a Bash command runs. Nothing to draw: the
  // Bash row already shows the call is running.
  tool_progress: () => [],
  // `allowed_tools_not_applied` stays in the vocabulary because records of it
  // are already in the store, but it draws nothing: the resident no longer
  // writes it, and it told the operator nothing they could act on.
  tunel: (rec, body) =>
    rec.subtype === 'allowed_tools_not_applied'
      || (own(HIDDEN_TUNEL_SUBTYPE, rec.subtype)
        && rec.subtype === 'codex_turn_completed' && typeof rec.turn_id === 'string')
      ? [] : [tunelItem(rec) ?? raw(body)],
  // Words the tunnel never saw. A session stopped from the phone and carried
  // on at a keyboard is written to the harness's own transcript and nowhere
  // else, and the control plane reads that file when the session is picked
  // back up. Its own record kind, not a witnessed kind with a label in the
  // text: an agent reading a trace has to be able to tell what this control
  // plane observed from what it read afterwards out of another program's
  // file, and it does that by looking at this field.
  imported: (rec, body) => importedItems(rec, body),
  // The control plane's record that a sub-agent's line was too large to keep.
  // Records of it are already in the store; its reason and hash tell the
  // operator nothing they can act on, so it reads as one plain line.
  native_adapter_refused: () => [{ kind: 'note', text: 'A record was too large to show.' }],
};

/** The vocabulary this build reads, published for the tests that hold it
 *  against the Rust that mints it. Derived from the dispatch tables rather than
 *  written out again: a second list would be one more thing agreeing by
 *  description, which is the failure this whole file is an instance of. */
export const RECORD_TYPES: readonly RecordType[] = Object.keys(RECORD_READER) as RecordType[];

export const TUNEL_SUBTYPES: readonly TunelSubtype[] = [
  ...(Object.keys(LIFECYCLE) as LifecycleMark[]),
  ...(Object.keys(SHIM_FAILURE) as ShimSubtype[]),
  ...(Object.keys(HIDDEN_TUNEL_SUBTYPE) as HiddenTunelSubtype[]),
  ...(Object.keys(TUNEL_SUBTYPE) as Exclude<TunelSubtype, LifecycleMark | ShimSubtype | HiddenTunelSubtype>[]),
];

/** One Codex thread item, drawn as the row it is nearest to.
 *
 *  The vocabulary is `ThreadItem` from the app-server's own generated types:
 *  `agentMessage` and `userMessage` are things said, `commandExecution`,
 *  `fileChange` and `mcpToolCall` are work done, and `reasoning` and `plan` are
 *  the model's own account of what it is doing. Everything else — and there is
 *  a great deal else, growing — falls to `raw`.
 *
 *  Kept deliberately thin. Codex is experimental and moving, and a mapper that
 *  guesses at a shape it half-recognises turns a changed record into a *wrong*
 *  row, which is worse than an unstyled one: an unstyled row says "this build
 *  does not know what this is", and a wrong row says nothing at all. So every
 *  branch here demands the exact fields it draws and falls to `raw` otherwise. */
function codexItem(item: Record<string, unknown>, body: unknown): TraceItem[] {
  switch (item.type) {
    case 'agentMessage': {
      // Codex collaboration delivery envelopes are structured records, not
      // assistant prose. Keep them inspectable but never turn them into a
      // parent conversation bubble. `author`/`recipient` identify only this
      // envelope shape: neither field is correlated to a thread or used to
      // adopt/open a particular child.
      if (typeof item.author === 'string' && item.author.trim() !== ''
        && typeof item.recipient === 'string' && item.recipient.trim() !== '') {
        return [{
          kind: 'nativeDelegation',
          itemId: typeof item.id === 'string' ? item.id : '',
          childIds: [],
          raw: body,
        }];
      }
      const text = typeof item.text === 'string' ? item.text
        : typeof item.content === 'string' ? item.content : codexUserText(item.content);
      return text !== undefined
        ? [{ kind: 'text', role: 'assistant', text }]
        : [raw(body)];
    }
    case 'subAgentActivity':
    case 'collabAgentToolCall':
      return [{ kind: 'nativeDelegation', itemId: typeof item.id === 'string' ? item.id : '', childIds: [], raw: body }];
    // The operator's own words, echoed back by the server as a thread item.
    // Drawn as a message and not as collapsed context — unlike Claude's `user`
    // records, which arrive from two indistinguishable sources; a Codex thread
    // carries the turn input the shim itself sent.
    case 'userMessage': {
      const text = codexUserText(item.content);
      return text !== undefined ? [{ kind: 'text', role: 'user', text }] : [raw(body)];
    }
    // Two rows per command, by design: a command is traced when it starts and
    // again when it finishes, which is the same shape a Claude tool call
    // already draws in. The status therefore has to reach the summary — two
    // rows reading identically would be indistinguishable from the record
    // having arrived twice.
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
    // The model's account of its own working. A note and not a message: it is
    // not addressed to the operator, and putting it in the column of things
    // that were said reads as the model talking to them.
    // With nothing in either, it is the model thinking and nothing more.
    case 'reasoning': {
      const text = codexLines(item.summary) ?? codexLines(item.content);
      if (text !== undefined) return [{ kind: 'note', text }];
      if (!emptyList(item.summary) || !emptyList(item.content)) return [raw(body)];
      const phase = reasoningPhase(body);
      return [{ kind: 'thinkingSignal', source: 'codex-reasoning', ...(phase ? { phase } : {}), raw: body }];
    }
    case 'plan':
      return typeof item.text === 'string' ? [{ kind: 'note', text: item.text }] : [raw(body)];
    default:
      return [raw(body)];
  }
}

/** How a piece of work ended, appended to its summary — or nothing at all
 *  while it is still running. `inProgress` says nothing on purpose: the row is
 *  there, and the absence of an ending is what "still going" looks like. */
function codexOutcome(item: Record<string, unknown>): string {
  const status = typeof item.status === 'string' ? item.status : undefined;
  if (status === undefined || status === 'inProgress') return '';
  if (typeof item.exitCode === 'number') return ` — ${status}, exit ${item.exitCode}`;
  return ` — ${status}`;
}

/** The text of a user turn's input. Images, audio and file mentions carry no
 *  words and are left to the detail nobody drew — this row is what was said. */
function codexUserText(content: unknown): string | undefined {
  if (!Array.isArray(content)) return undefined;
  const said = content
    .filter((c): c is Record<string, unknown> => isObj(c) && c.type === 'text')
    .map((c) => c.text)
    .filter((t): t is string => typeof t === 'string');
  return said.length > 0 ? said.join('\n') : undefined;
}

/** An absent list or one holding only blank strings: nothing to read. */
function emptyList(v: unknown): boolean {
  return v === undefined || (Array.isArray(v) && v.every((s) => typeof s === 'string' && s.trim() === ''));
}

/** Whether a stored reasoning record is the item starting or ending. The
 *  stored body is the notification's `params`, and the app-server stamps the
 *  one `startedAtMs` and the other `completedAtMs`, never both (measured on
 *  0.162.1 and 0.163.0). A child's receipt carries the same params one level
 *  down. Neither stamp, as on an imported item, says nothing. */
function reasoningPhase(body: unknown): 'started' | 'completed' | undefined {
  const params = isObj(body) && isObj(body.raw) && isObj(body.raw.params) ? body.raw.params : body;
  if (!isObj(params)) return undefined;
  if (typeof params.completedAtMs === 'number') return 'completed';
  if (typeof params.startedAtMs === 'number') return 'started';
  return undefined;
}

/** A list of strings as one block, or nothing where there is nothing to say. */
function codexLines(v: unknown): string | undefined {
  if (!Array.isArray(v)) return undefined;
  const lines = v.filter((s): s is string => typeof s === 'string' && s.trim() !== '');
  return lines.length > 0 ? lines.join('\n') : undefined;
}

/** The lifecycle word on a sanitized parent delegation: the item's `status`,
 *  else its `kind` (a `subAgentActivity` says `interacted`, `started`…). */
function delegationStatus(raw: unknown): string | undefined {
  if (!isObj(raw) || !isObj(raw.item)) return undefined;
  if (typeof raw.item.status === 'string') return raw.item.status;
  if (typeof raw.item.kind === 'string') return raw.item.kind;
  return undefined;
}

/** A record from a Codex resident. The envelope is the app-server's own
 *  `item/started`/`item/completed` notification body, forwarded verbatim, so
 *  `item` is what this build reads first; the notifications it recognises
 *  without one are read below. Any other shape (an `error`, a
 *  `configWarning` with no sentence, a method nothing here has heard of) is a
 *  visible unstyled line rather than nothing. */
function codexItems(rec: Record<string, unknown>, body: unknown): TraceItem[] {
  // Only the CP's durable, generation-checked history receipt is unwrapped;
  // arbitrary raw evidence stays evidence, not guessed assistant authorship.
  if (typeof rec.event_id === 'string' && isObj(rec.raw)
    && rec.raw.method === 'native/history' && isObj(rec.raw.params) && isObj(rec.raw.params.item)) {
    return codexItem(rec.raw.params.item, body);
  }
  if (rec.method === 'native/history' && isObj(rec.params) && isObj(rec.params.item)) {
    return codexItem(rec.params.item, body);
  }
  // App-server bookkeeping that every thread emits on start and each turn:
  // nothing to read unless it reports a failure. A warning is a sentence.
  if (rec.method === 'turn/moderationMetadata') return [];
  if (isObj(rec.params)) {
    if (rec.method === 'thread/readState/changed' && harmlessReadState(rec.params)) return [];
    if (rec.method === 'account/updated' && onlyKeys(rec.params, ['authMode', 'planType'])) return [];
    if (rec.method === 'account/rateLimits/updated' && onlyKeys(rec.params, ['rateLimits'])) return [];
    if (rec.method === 'remoteControl/status/changed'
      && onlyKeys(rec.params, ['environmentId', 'installationId', 'serverName', 'status'])) return [];
  }
  if (rec.method === 'mcpServer/startupStatus/updated' && isObj(rec.params)) {
    const failed = rec.params.error !== null && rec.params.error !== undefined
      || (typeof rec.params.status === 'string' && !['starting', 'ready'].includes(rec.params.status));
    if (!failed) return [];
  }
  // The owner's own thread starting. A thread naming a parent is a child's,
  // and keeps the unstyled reading it has always had.
  if (rec.method === 'thread/started' && isObj(rec.params) && isObj(rec.params.thread)
    && typeof rec.params.thread.id === 'string' && rec.params.thread.id !== ''
    && (rec.params.thread.parentThreadId === undefined || rec.params.thread.parentThreadId === null)) {
    const created = rec.params.thread.createdAt;
    return [{
      kind: 'sessionStarted',
      ...(typeof created === 'number' && Number.isFinite(created) ? { at: created * 1000 } : {}),
    }];
  }
  // A turn that changed a thread setting is followed by the settings it left.
  // One quiet line, the model and the effort, each only where the harness said it.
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
    return [{ kind: 'note', text: rec.params.message }];
  }
  // Start-up bookkeeping Codex sends with only a sentence: the folder is not
  // trusted yet, or something it has deprecated. One quiet line; a shape
  // without a sentence stays visible as an unrecognised record.
  if ((rec.method === 'configWarning' || rec.method === 'deprecationNotice')
    && isObj(rec.params) && typeof rec.params.summary === 'string') {
    return [{ kind: 'note', text: rec.params.summary }];
  }
  // An inter-agent message the harness wrote on the owner's thread: author
  // and recipient are agent paths, and the deeper of the two is the child.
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

/** Read one stored record as the rows it draws.
 *
 *  `harness` decides only how a *harness* record is read. The control plane's
 *  own records — `tunel` marks, the approval pair, an `imported` transcript —
 *  are written by the same code whatever the resident is running, so they are
 *  dispatched first and read identically for both: a resolved approval that
 *  drew differently on a Codex session would be this build inventing a
 *  difference the server does not have.
 *
 *  Defaulted rather than required, and the default is the one every record
 *  written before this field existed came from. The wire omits `harness` for a
 *  Claude row for the same reason. */
export function toTraceItems(body: unknown, harness: Harness = 'claude-code'): TraceItem[] {
  if (body === null || typeof body !== 'object') return [raw(body)];
  const rec = body as Record<string, unknown>;

  const childHistory = nativeClaudeHistory(body);
  if (childHistory) return childHistory;
  if (isNativeReceipt(body)) return nativeReceipt(body, harness);

  // A record the control plane could not send whole. It stands in the trace at
  // its own position, marked so it reads as a footnote about the trace rather
  // than as something the model said. Read before the `type` because the
  // marker replaces the body outright and carries none.
  if (typeof rec.omitted_bytes === 'number') {
    return [
      {
        kind: 'note',
        text:
          typeof rec.text === 'string'
            ? rec.text
            : `Too large to show here (${rec.omitted_bytes} bytes). It is kept in full.`,
        omittedBytes: rec.omitted_bytes,
      },
    ];
  }

  // One lookup, own-property only, so a `type` of `"toString"` is a word nobody
  // knows rather than a function. A record with no reader is drawn raw, which
  // is the point of the design and not its fallback.
  //
  // The record's own kind is asked first, before the harness is consulted at
  // all: `tunel` and `imported` records are this control plane's and read the
  // same way for every resident, and a Codex session's approval cards,
  // lifecycle marks and imported transcript are all of them.
  const read = own(RECORD_READER, rec.type);
  if (read) return read(rec, body);
  if (harness === 'codex') return codexItems(rec, body);
  return [raw(body)];
}
