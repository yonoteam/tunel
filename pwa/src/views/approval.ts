/**
 * The approval card: what a resident is blocked on, and the taps that answer
 * it.
 *
 * This is the one screen in the app where a tap grants authority a resident
 * does not otherwise have, which decides three things about how it is built:
 *
 * - **What it shows is the validated projection, never the harness's own
 *   markup.** A plan is model-authored text on a screen that talks a person
 *   into granting authority, so it goes into a `<pre>` as text. Nothing here
 *   ever sets `innerHTML`.
 * - **Every control is a real `<button>`.** `assertTargets` in `parts.ts`
 *   measures native controls, `[role="button"]`, and anything opted in with
 *   `[data-tap]`; a control built from something else entirely is silently
 *   exempt from the 44px rule that the layout gate measures.
 * - **They are tapped, not slid.** Send and Stop are slid because they sit
 *   under a composer where a stray touch is likely and costly; a card is
 *   deliberately opened and read, and a decision it does not offer clearly is
 *   worse than one that can be brushed.
 *
 * A card that cannot be answered does not draw the controls at all. A
 * resident that ends while it is waiting takes its pending questions with it
 * and *no resolved record is written for them*, so a card left offering Allow
 * would sit here forever, wired to a request the control plane has already
 * forgotten — present, wired and inert, which is the failure this repository
 * has paid for four times.
 */

import { clockTime, dismissible, el } from './parts.js';
import { canDecide } from '../state.js';
import type { ApprovalDecision, ApprovalStatus, Handlers } from './types.js';
import {
  detailOf, type ApprovalCardView, type ApprovalOutcome, type ApprovalQuestionView, type TraceItem,
} from '../trace.js';

/** The two trace items this module draws, named off the union that produces
 *  them so a change to `TraceItem` cannot leave this file describing a shape
 *  the parser no longer emits. */
export type ApprovalItem = Extract<TraceItem, { kind: 'approval' }>;
export type ApprovalResolvedItem = Extract<TraceItem, { kind: 'approvalResolved' }>;

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The disclosure triangle, built with the SVG namespace directly — `el()`
 *  calls `document.createElement`, which produces an unknown, non-rendering
 *  element for an SVG tag name. Every view module here does the same. */
function triIcon(): SVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', 'i tri');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const p = document.createElementNS(SVG_NS, 'path');
  p.setAttribute('d', 'M9 5l7 7-7 7');
  svg.appendChild(p);
  return svg;
}

/** Everything about this request that is not in the request itself.
 *
 *  `answerable` and `settled` are separate facts with the same effect on the
 *  buttons and different sentences beside them: one is "the resident is not
 *  there to receive this", the other "this already has an outcome". Reading
 *  one for the other would tell the operator something untrue about why they
 *  cannot answer. */
export interface ApprovalContext {
  modelId: string;
  /** The session's own lifecycle state word, as the server sent it.
   *
   *  Not a boolean, and that is the point: `canDecide` decides whether the
   *  buttons are offered at all, and the word itself decides which of several
   *  quite different things to say where they are not. "The resident ended and
   *  stopped waiting" and "the link to the resident is gone but it may still
   *  be waiting" are opposite facts, and only one of them is true at a time. */
  stateWord: string;
  /** The outcome the control plane has already recorded for this request, or
   *  `null` while it is still open.
   *
   *  Taken from the trace's own `approval_resolved` record rather than guessed
   *  from what this device sent: another phone, an expiry or a terminal can
   *  answer a request this one is still showing.
   *
   *  The outcome word and not a boolean, because every outcome closes the card
   *  and they do not all close it for the same reason. A withdrawal and an
   *  expiry are not decisions at all, and a card that reported them as one
   *  told the operator they had answered something nobody answered. */
  settled: ApprovalOutcome | null;
  /** What became of a decision this device sent for this request. */
  status?: ApprovalStatus;
  /** Options already chosen on a multi-select card, carried across a rebuild of
   *  the tail. A choice held only on the DOM node would be wiped by the next
   *  record the resident emits while the operator is still choosing.
   *
   *  Keyed by `optionKey`, never by the label alone: two questions on one card
   *  may offer the same words, and a label-keyed set makes the two `Yes`
   *  buttons one control — lighting up an answer to a question nobody
   *  answered, and sending it. */
  chosen?: Set<string>;
  /** Words already typed into this card's answer fields, by question
   *  position, carried across a rebuild of the tail. Same problem as `chosen`
   *  and same remedy — text held only on the input node is destroyed with it —
   *  and the more costly of the two to lose: a choice can be re-tapped from
   *  what is still on the screen, where a pasted token cannot be retyped from
   *  anything.
   *
   *  Keyed by position and never by the question's words, which are not unique
   *  across a card: two questions asking the same thing would otherwise put
   *  one operator's answer under both.
   *
   *  Held only for as long as the rebuild takes, and written to no attribute
   *  and no store: a secret question's answer is carried in exactly the same
   *  way as any other, and reaches nothing the input node itself did not
   *  already hold. */
  typed?: Map<number, string>;
}

/** How one option is identified within a card: its question's position, then
 *  its label. Two questions offering `Yes`/`No` are ordinary, and nothing
 *  about a label is unique on its own. */
export function optionKey(questionIndex: number, label: string): string {
  return `${questionIndex}:${label}`;
}

/** What the server said about a decision, in the same plain, specific
 *  register as `stopStatusText`.
 *
 *  `stale` and `undelivered` are the pair worth care: both are failures and
 *  they mean opposite things. Nothing here can be answered any more, versus
 *  the harness did not take this one and a second tap will try again. And
 *  `resolved` is not a receipt from the harness — it is also what comes back
 *  when no shim was listening — so it says the request is no longer pending
 *  rather than that the resident has it. */
export function approvalStatusText(s: ApprovalStatus, writeGrant = false): string {
  if (s.state === 'pending') return writeGrant ? 'Sending your write-grant decision…' : 'Sending your decision…';
  if (s.state === 'unacknowledged') {
    return writeGrant
      ? 'No answer — not known whether this grant was accepted.'
      : 'No answer — it may not have been decided. Tapping again is safe.';
  }
  if (writeGrant) {
    switch (s.result) {
      case 'pending':
        return 'Accepted. The session is reconfiguring; the grant takes effect once it reconnects.';
      case 'declined':
        return 'The write grant was declined. No authority changed.';
      case 'expired':
        return 'The write grant expired unanswered. No authority changed.';
      case 'stale':
        return 'The write grant is stale. No authority changed.';
      case 'busy':
        return 'Busy — no authority changed. Still waiting; try again.';
      case 'invalid':
        return 'Not accepted — no authority changed. Still waiting.';
      default:
        return `Failed (${s.result ?? 'unknown'}). No authority changed.`;
    }
  }
  switch (s.result) {
    case 'resolved':
      return 'Already answered.';
    case 'stale':
      return 'Nothing left to answer here.';
    case 'undelivered':
      return 'Not delivered — still waiting. Try again.';
    case 'busy':
      return 'Busy — still waiting. Try again.';
    case 'invalid':
      return 'Not accepted — still waiting.';
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** Which banner tone the outcome reads as. A decision that landed is the one
 *  success; anything that leaves the resident still blocked is a halt, not
 *  something to keep waiting on, because the operator has to act again. A
 *  write-grant `pending` ack is different: the server accepted the operation,
 *  and the resident is still reconfiguring, so it is neither terminal failure
 *  nor success. */
export function approvalBannerClass(s: ApprovalStatus, writeGrant = false): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (writeGrant && s.result === 'pending') return 'is-pending';
  if (s.result === 'resolved') return 'is-ok';
  if (s.result === 'stale') return 'is-pending';
  return 'is-halt';
}

/** Whether the card still has a decision to offer.
 *
 *  A decision in flight keeps its buttons — disabled, so a second tap cannot
 *  mint a second signed frame for a request the first is very likely
 *  resolving, but visible, so the card does not appear to have lost the
 *  controls it is about to need again if the answer comes back undelivered. */
function stillOpen(ctx: ApprovalContext, writeGrant = false): boolean {
  if (!canDecide(ctx.stateWord) || ctx.settled !== null) return false;
  const s = ctx.status;
  if (!s || s.state !== 'acknowledged') return true;
  if (writeGrant && ['pending', 'declined', 'expired', 'stale'].includes(s.result ?? '')) return false;
  return s.result !== 'resolved' && s.result !== 'stale';
}

/** A resident that ended stopped waiting: the control plane drops what it was
 *  blocked on without recording an outcome, so the card outlives the request
 *  it belongs to. True of `stopped` and `handed-off`, and of nothing else. */
const ENDED = 'Session ended — nothing left to answer.';

/** What a state that cannot take a decision means for this request.
 *
 *  `unreachable` is the one that must not borrow the sentence above. The
 *  request is *still pending* there — the control plane keeps a resident's
 *  pending set unless it has positively confirmed the resident is gone — and
 *  the harness may still be blocked on it. Answering from here is worse than
 *  useless: with no shim connected the decision is recorded as resolved
 *  without ever reaching the harness, which then has nothing left to release
 *  it. So the buttons go, and the sentence says what will settle it. It also
 *  says the card can come back, because a shim that reconnects takes the
 *  session from `unreachable` back to `running` on its own. */
const CLOSED_BY_STATE: Record<string, string> = {
  stopped: ENDED,
  'handed-off': ENDED,
  unreachable: 'Session unreachable. Stop it to cancel this question.',
  'handing-off': 'Handing off — can’t be answered from here.',
};

/** What a card says once the trace carries an outcome for it.
 *
 *  Not the same sentences as `OUTCOMES` at the foot of this file, and not a
 *  candidate to be merged with them: those are the footnote under the
 *  resolution row, written as a description of a past event, while these are
 *  addressed to a person looking at a card they cannot answer and explain why
 *  the controls are gone. The two happen to sit inches apart on the screen,
 *  which is exactly why saying the same thing twice in the same words would
 *  read as a stutter rather than as an account.
 *
 *  `expired` and `withdrawn` are the two this table exists for. Both used to
 *  read "this was already answered", which is untrue in opposite directions:
 *  nobody answered an expiry, and there was never anything there to answer in
 *  a withdrawal. The other three name the decision that was actually taken,
 *  in one word, so they do not repeat the status line's "Already answered."
 *  beside them.
 *
 *  A total record over the outcome union, so a word added to it fails to
 *  compile here rather than reaching a phone as a closed card with no
 *  explanation on it. */
const CLOSED_BY_OUTCOME: Record<ApprovalOutcome, string> = {
  answered: 'Answered.',
  allowed: 'Allowed.',
  declined: 'Declined.',
  // Short, and still the load-bearing half: the model was told the operator
  // was away, which is not a refusal.
  expired: 'Expired — the model was told you were away.',
  withdrawn: 'Withdrawn before anyone answered.',
};

/** Why there is nothing to tap, where the reason is not an answer the server
 *  gave — the status banner says those in its own words.
 *
 *  An outcome the trace already carries comes first: it is a fact about this
 *  request, where the state word is only a fact about the resident. */
function closedReason(ctx: ApprovalContext): string | null {
  if (ctx.settled !== null) return CLOSED_BY_OUTCOME[ctx.settled];
  if (!canDecide(ctx.stateWord)) {
    // A state word this build does not know is named rather than described:
    // guessing at what an unfamiliar state means is how the `unreachable`
    // sentence came to say something untrue in the first place.
    return CLOSED_BY_STATE[ctx.stateWord]
      ?? `Session ${ctx.stateWord} — can’t be answered from here.`;
  }
  return null;
}

function button(label: string, className: string, onTap: () => void, disabled: boolean): HTMLButtonElement {
  const b = el('button', { className: `btn ${className}` }, label) as HTMLButtonElement;
  b.disabled = disabled;
  b.addEventListener('click', onTap);
  return b;
}

/** One line of what the request is about, for the summary — the same job
 *  `toolSummary` does for an ordinary tool call, over a validated card rather
 *  than a raw tool input. The three card shapes read differently: a
 *  permission card wants its input's first string field, a plan its opening
 *  line, a question its own question text. */
export function approvalCardSummary(card: ApprovalCardView): string {
  if (card.card === 'plan') return (card.plan.split('\n')[0] ?? '').trim();
  if (card.card === 'question') return card.questions.map((q) => q.question).join('; ');
  if (card.card === 'write_grant') return card.requestedRoot;
  const input = card.input;
  if (input !== null && typeof input === 'object' && !Array.isArray(input)) {
    const val = Object.values(input as Record<string, unknown>).find((x) => typeof x === 'string');
    if (typeof val === 'string') return val;
  }
  return '';
}

/** The two decisions every permission and plan card offers, plus one button
 *  per offer the harness itself made. The words differ by card because
 *  "Allow" and "Deny" say nothing useful about a plan. */
function decisionButtons(
  item: ApprovalItem, send: (d: ApprovalDecision) => void, disabled: boolean,
): HTMLElement {
  const acts = el('div', { className: 'approval-acts' });
  const isPlan = item.card.card === 'plan';
  const isWriteGrant = item.card.card === 'write_grant';
  const allow = button(isWriteGrant ? 'Grant write access' : isPlan ? 'Approve plan' : 'Allow',
    'btn--accent', () => send({ decision: 'allow' }), disabled);
  allow.setAttribute('data-approve', '');
  const decline = button(
    isWriteGrant ? 'Decline request' : isPlan ? 'Keep planning' : 'Deny',
    'btn--halt-outline', () => send({ decision: 'decline' }), disabled,
  );
  decline.setAttribute('data-decline', '');
  acts.append(allow, decline);
  // The harness's own "don't ask again" offers. Each carries `raw` back
  // untouched: the control plane forwards only an offer byte-equal to one the
  // harness made, so a rebuilt object becomes an allow with no rule attached
  // and the same question is asked again next time.
  item.suggestions.forEach((s, i) => {
    const b = button(s.label, 'btn--accent-outline approval-suggest',
      () => send({ decision: 'allow', suggestion: s.raw }), disabled);
    b.setAttribute('data-suggest', String(i));
    acts.appendChild(b);
  });
  return acts;
}

function writeGrantDetails(card: Extract<ApprovalCardView, { card: 'write_grant' }>): HTMLElement {
  const block = el('section', { className: 'writegrant-details' });
  block.setAttribute('data-write-grant', '');
  const fact = (label: string, value: string, attr: string): HTMLElement => {
    const row = el('div', { className: 'writegrant-fact' });
    row.setAttribute(attr, '');
    row.append(el('div', { className: 'eyebrow' }, label), el('div', { className: 'writegrant-value' }, value));
    return row;
  };
  block.appendChild(el('div', { className: 'approval-ask' }, 'Filesystem access request'));
  block.appendChild(fact('Requested root', card.requestedRoot, 'data-write-grant-root'));
  block.appendChild(fact('Execution owner', `${card.ownerId} · ${card.ownerScope}`, 'data-write-grant-owner'));
  block.appendChild(fact('Reason', card.reason, 'data-write-grant-reason'));
  block.appendChild(fact('Current effective revision', card.effectiveRevision, 'data-write-grant-effective-revision'));
  block.appendChild(fact('Requested revision', card.desiredRevision, 'data-write-grant-desired-revision'));
  block.appendChild(fact('Consequence', card.consequence, 'data-write-grant-consequence'));

  const paths = (label: string, values: readonly string[], attr: string): HTMLElement => {
    const section = el('section', { className: 'writegrant-list' });
    section.setAttribute(attr, '');
    section.appendChild(el('div', { className: 'eyebrow' }, label));
    const list = el('ul');
    if (values.length === 0) list.appendChild(el('li', {}, 'None listed'));
    for (const value of values) {
      const entry = el('li');
      entry.appendChild(el('code', {}, value));
      list.appendChild(entry);
    }
    section.appendChild(list);
    return section;
  };
  block.append(
    paths('Approved read-only pins', card.approvedReadonlyPins, 'data-write-grant-pins'),
    paths('Permanent exclusions', card.permanentExclusions, 'data-write-grant-exclusions'),
  );

  if (card.warnings.length > 0) {
    const warnings = el('section', { className: 'writegrant-warnings' });
    warnings.appendChild(el('div', { className: 'eyebrow' }, 'Warnings'));
    const list = el('ul');
    for (const warning of card.warnings) {
      const item = el('li');
      item.setAttribute('data-write-grant-warning', warning.warning);
      switch (warning.warning) {
        case 'other-workspace':
          item.append('This root overlaps another workspace: ', el('code', {}, warning.details.root),
            ` (resident ${warning.details.residentId}).`);
          break;
        case 'sensitive-pins':
          item.append('This expansion includes sensitive read-only pins: ',
            warning.details.map((path) => path).join(', '));
          break;
        case 'home-or-root':
          item.textContent = 'The requested root is the user home or filesystem root.';
          break;
        case 'permanent-exclusions':
          item.textContent = 'Permanent exclusions remain outside the granted authority.';
          break;
        case 'general-expansion':
          item.textContent = 'This is a general expansion of filesystem write authority.';
          break;
      }
      list.appendChild(item);
    }
    warnings.appendChild(list);
    block.appendChild(warnings);
  }
  return block;
}

/** The line under a field that does not echo.
 *
 *  It says what is measured and no more. `answer_withheld` governs the
 *  tunnel's own resolution record — the reply is not written into it — and
 *  nothing beyond that: the harness is told the answer, so the model can
 *  repeat it, and whether a harness echoes it back inside a record the tunnel
 *  then traces verbatim is not measured. A wider promise would be made on the
 *  one screen written to keep a credential off the trace. */
const SECRET_NOTE = 'Hidden, and not saved in the conversation.';

/** What a question with no options is answered with.
 *
 *  A real `<input>` inside the same `.field` box the composer and the PIN
 *  fields use, so it is measured by `assertTargets` and inherits one set of
 *  rules for how a text box on this app is drawn rather than a second.
 *
 *  Nothing here takes focus on render. A card is one row in a trace that
 *  redraws as the resident works, so a field that claimed focus would claim it
 *  on whichever card happened to arrive rather than on the one the operator
 *  opened the session to answer. What that costs on a phone — a keyboard over
 *  the conversation, a scroll the operator did not ask for — is not measured
 *  here; jsdom has no keyboard and the layout gate never focuses anything. */
function answerField(
  q: ApprovalQuestionView, qi: number, carried: string | undefined, onInput: () => void,
): { block: HTMLElement; input: HTMLInputElement } {
  const block = el('div', { className: 'field approval-answer' });
  const input = el('input') as HTMLInputElement;
  // What the operator had already typed when the tail was last rebuilt under
  // them. Set before the field is placed, so the Send button's first
  // `refreshSend` sees the answer that is really in the card.
  if (carried !== undefined) input.value = carried;
  // The harness asked for something it does not want on the screen, so the
  // field does not echo it.
  input.type = q.isSecret ? 'password' : 'text';
  // An answer to a one-off question is not a value to complete, capitalise or
  // spell-check from: it is as likely to be a branch name or a token as a
  // sentence, and each of these is a place a platform can put something into
  // the field that the operator did not type.
  input.autocomplete = 'off';
  input.autocapitalize = 'off';
  input.spellcheck = false;
  input.placeholder = 'Your answer';
  input.setAttribute('data-answer-text', String(qi));
  // The question itself, so the field is not read out as an unlabelled box on
  // a card that may carry more than one of them.
  input.setAttribute('aria-label', q.question);
  input.addEventListener('input', onInput);
  block.appendChild(input);
  return { block, input };
}

/** The label above the card-level note box.
 *
 *  A question, so it reads as an invitation rather than as a required field:
 *  the card is answered by tapping, and this is the place to add something the
 *  options cannot say. */
const NOTE_LABEL = 'Anything to add?';

/** What the note box says on a card that also asks something secret.
 *
 *  Such a card makes two promises at once: the answer to a secret question is
 *  kept out of the trace — any one secret question withholds the whole reply,
 *  because the reply is a single string covering all of them — while the note
 *  beside it is written down every time. The operator chose that, and chose it
 *  knowing the reason: a note belongs to no question, so nothing about it can
 *  decide whether it was meant to be kept back.
 *
 *  Only on a card with a secret question. On an ordinary one every answer is
 *  written into the trace, and saying it of the note alone would suggest the
 *  answers are not. */
const NOTE_IS_WRITTEN = 'Saved in the conversation, unlike the answer above.';

/** The one box at the bottom of a card that asked more than one question.
 *
 *  Not a field per question, and that is the design rather than an economy. The
 *  answer travels back as one joined string with nothing in it saying which
 *  question a typed piece belongs to, so a per-question field would invite an
 *  answer that silently reached the wrong question. A note about the whole card
 *  belongs to no question, so there is nothing to misroute — and it rides its
 *  own field on the wire rather than inside the answer, so it is never matched
 *  against the option labels either.
 *
 *  A single-question card never draws this: it already has a field beside its
 *  own question, which is a better place to answer *that* question. */
function noteBox(
  onInput: () => void, saysItIsWritten: boolean,
): { block: HTMLElement; input: HTMLInputElement } {
  // Laid out as a question block is — one stylesheet, and this box has the same
  // shape as one: a line of words above a field. Its own class beside that one
  // says what it actually is, and nothing in the stylesheet reads it yet, so
  // the rule the sketch drew above this box (a divider separating it from the
  // questions) is not drawn here.
  const block = el('div', { className: 'approval-question approval-note' });
  const label = el('div', { className: 'eyebrow' }, NOTE_LABEL);
  const field = el('div', { className: 'field approval-answer' });
  const input = el('input') as HTMLInputElement;
  input.type = 'text';
  // The same three as an answer field, for the same reason: what a person
  // writes here is as likely to be a path or a branch name as a sentence, and
  // each of these is a place a platform can put words nobody typed.
  input.autocomplete = 'off';
  input.autocapitalize = 'off';
  input.spellcheck = false;
  input.placeholder = 'A note about this request';
  input.setAttribute('data-answer-note', '');
  // Named by the label above it, which is the only thing on the card that says
  // what this box is for.
  input.setAttribute('aria-label', NOTE_LABEL);
  input.addEventListener('input', onInput);
  field.appendChild(input);
  block.append(label, field);
  // Under the box rather than under the secret question, in the same register
  // as the promise it qualifies: the operator reads the two together only if
  // this one is where they are typing.
  if (saysItIsWritten) {
    const said = el('div', { className: 'approval-secret' }, NOTE_IS_WRITTEN);
    said.setAttribute('data-note-written', '');
    block.appendChild(said);
  }
  return { block, input };
}

/** A question card's options, and the answer they build.
 *
 *  One question that takes one answer sends on the tap: an extra confirmation
 *  step would be friction with nothing to prevent, since the answer is the
 *  tap. Anything else — a multi-select question, several questions on one
 *  card, or a question that offers nothing to tap at all — toggles or is typed
 *  into, and one Send joins the pieces with `, `, which is the only shape the
 *  answer channel carries (it is free text to the model, not a structured
 *  selection).
 *
 *  A question with no options is the shape a Codex `requestUserInput` takes
 *  when it wants words rather than a choice. Every control on this card used
 *  to be built from the option list, so such a card drew nothing at all and
 *  the operator had nothing to answer with. */
function questionButtons(
  questions: ApprovalQuestionView[], chosen: Set<string>, typed: Map<number, string>,
  send: (d: ApprovalDecision) => void, disabled: boolean,
): HTMLElement {
  const wrap = el('div', { className: 'approval-questions' });
  // Its own field per question, by position — the same identity the options
  // are keyed on, and for the same reason: nothing about a question's words
  // is unique across a card. `fields` holds the inputs this build made;
  // `typed` is what a previous build of this same card was holding when it
  // was destroyed.
  const fields = new Map<number, HTMLInputElement>();
  // The card-level note box, on a card that asks more than one question. One
  // per card, so it is a single node rather than a map.
  let noteInput: HTMLInputElement | null = null;

  /** Whether this question lets the operator answer in their own words.
   *
   *  A question with no options has to, or the card cannot be answered at all.
   *  Beyond that it is what the harness asked for — `isOther` — and **only on
   *  a card asking one thing**: the answer travels back as a single string,
   *  which cannot say which question a typed piece belongs to, so on a
   *  multi-question card the control plane would file it under the first one.
   *  Offering a field there would invite an answer that silently goes to the
   *  wrong question, which is worse than not offering it. */
  const takesTyped = (q: ApprovalQuestionView): boolean =>
    q.options.length === 0 || (q.isOther && questions.length === 1);
  // A question with nothing to tap cannot answer on a tap, so a card carrying
  // one always waits for Send.
  //
  // A question that has options AND takes typed words keeps answering on the
  // tap: tapping is the common case and making every card two taps to buy a
  // field almost nobody uses would be a poor trade. The field beside it gets
  // its own Send, so both routes work and neither waits on the other.
  const immediate = questions.length === 1 && !questions[0]!.multiSelect && questions[0]!.options.length > 0;
  let sendBtn: HTMLButtonElement | null = null;
  /** The answer as it stands, in card order: the questions as they were asked,
   *  and within each the options as they were offered — never the order things
   *  were tapped or filled in.
   *
   *  Typed words are trimmed, where an option's label is not. A label is the
   *  harness's own string and goes back as it came; what a person types has
   *  whatever the keyboard or a paste left around it, and the control plane
   *  trims before it looks at an answer anyway. */
  const pieces = (): string[] => questions.flatMap((q, qi) => {
    const labels = q.options.filter((o) => chosen.has(optionKey(qi, o.label))).map((o) => o.label);
    if (!takesTyped(q)) return labels;
    const words = fields.get(qi)?.value.trim() ?? '';
    return words ? [...labels, words] : labels;
  });
  /** What the operator has typed about the card as a whole, trimmed — blank by
   *  the control plane's own measure, which trims before it looks. */
  const noteWords = (): string => noteInput?.value.trim() ?? '';
  const refreshSend = (): void => {
    // A note counts on its own. Every question on a card may offer options,
    // and until it did the only way to say "none of these, do this instead"
    // was to tap one of them — an answer the operator does not mean, delivered
    // to the model as though they did. What stays refused is a card with
    // nothing in it at all, which the control plane refuses too: it is a
    // malfunction rather than a decision, and offering Send for it would spend
    // the operator's tap on a frame already known to come back `invalid`.
    if (sendBtn) sendBtn.disabled = disabled || (pieces().length === 0 && noteWords() === '');
  };
  questions.forEach((q, qi) => {
    const block = el('div', { className: 'approval-question' });
    if (q.header) block.appendChild(el('div', { className: 'eyebrow' }, q.header));
    block.appendChild(el('div', { className: 'approval-ask' }, q.question));
    const drawField = (): void => {
      const { block: field, input } = answerField(q, qi, typed.get(qi), refreshSend);
      fields.set(qi, input);
      block.appendChild(field);
      if (q.isSecret) {
        const note = el('div', { className: 'approval-secret' }, SECRET_NOTE);
        note.setAttribute('data-answer-secret', '');
        block.appendChild(note);
      }
    };
    if (q.options.length === 0) {
      drawField();
      wrap.appendChild(block);
      return;
    }
    const opts = el('div', { className: 'approval-acts' });
    for (const o of q.options) {
      // Its identity within the card, which the label alone is not: two
      // questions may offer the same words, and a set keyed on the label makes
      // both of their buttons one control.
      const key = optionKey(qi, o.label);
      const b = button(o.label, 'btn--accent-outline approval-option', () => {
        if (immediate) { send({ decision: 'answer', reply: o.label }); return; }
        if (chosen.has(key)) chosen.delete(key);
        else chosen.add(key);
        b.setAttribute('aria-pressed', String(chosen.has(key)));
        b.classList.toggle('is-chosen', chosen.has(key));
        refreshSend();
      }, disabled);
      // The label is what a person taps and what the tests and the layout gate
      // find it by; the key is what state is held against, and what the tail's
      // rescue reads back after a rebuild.
      b.setAttribute('data-option', o.label);
      b.setAttribute('data-option-key', key);
      if (!immediate) {
        b.setAttribute('aria-pressed', String(chosen.has(key)));
        b.classList.toggle('is-chosen', chosen.has(key));
      }
      if (o.description) b.appendChild(el('small', {}, o.description));
      opts.appendChild(b);
    }
    block.appendChild(opts);
    if (takesTyped(q)) drawField();
    wrap.appendChild(block);
  });
  // The operator's choice for a card asking more than one question: one shared
  // box at the bottom, below every question, about the card as a whole. A
  // single-question card is untouched — it has a field beside its own question
  // already, and that box is deployed and confirmed on a real device.
  //
  // Appended after the loop above, so it stands below every question rather
  // than beside any one of them — which is what makes it read as a note about
  // the card, and it is the only thing on the screen that says so.
  if (questions.length > 1) {
    // `refreshSend` as the listener for symmetry with the answer fields, and
    // because it is the one place that decides whether Send is offered — a
    // note is enough to make a card answerable on its own, so this box has to
    // reach that decision the same way the answer fields do.
    const box = noteBox(refreshSend, questions.some((q) => q.isSecret));
    noteInput = box.input;
    wrap.appendChild(box.block);
  }
  // A Send is needed whenever the card can be answered by something other than
  // a single tap — so also on an immediate card that offers a field, where the
  // tap sends a label and this sends what was typed.
  if (!immediate || questions.some(takesTyped)) {
    // Chosen by key, joined by bare label: the wire carries free text for the
    // model to read, so the question's position belongs to this screen and
    // nowhere else.
    sendBtn = button('Send answer', 'btn--accent', () => {
      const reply = pieces().join(', ');
      // Trimmed, and absent rather than empty when there is nothing in it: the
      // marking the shim puts in front of a note is a sentence the model
      // reads, and an empty note would tell it the operator remarked on the
      // card when they did not. The control plane normalises this too — both
      // sides, because neither is the only way an answer can arrive.
      const note = noteWords();
      // Blank by the control plane's own measure, which trims before it looks:
      // a card carrying neither an answer nor a note is refused there, the
      // request is left pending and the model told nothing, because that is a
      // malfunction and not a decision. Matching that measure here is what
      // keeps the card from spending the operator's tap on a frame it already
      // knows will come back refused — an untrimmed check would pass a
      // whitespace-only reply straight into that refusal.
      if (!reply.trim() && !note) return;
      // The answer absent rather than empty where nothing was tapped: an empty
      // string is not an answer the operator gave, and every side downstream
      // reads the absence for itself — the deny message says the questions
      // went unanswered instead of announcing an answer and stopping, the
      // Codex response files no entry for a question nobody chose from, and
      // the resolution record carries no reply to draw.
      send({ decision: 'answer', ...(reply ? { reply } : {}), ...(note ? { note } : {}) });
    }, true);
    sendBtn.setAttribute('data-answer', '');
    refreshSend();
    wrap.appendChild(sendBtn);
  }
  return wrap;
}

/**
 * One pending request, as the trace shows it.
 *
 * A `<details>`, open by default: a resident blocked on a question is not
 * something to go looking for, and the same disclosure lets a long plan or a
 * large tool input be folded away once it has been read.
 *
 * A fold the reader makes survives the next record because `refreshTail`
 * appends that record's row and leaves this node untouched — not because the
 * open state is carried across a rebuild, which is what used to happen and is
 * now the fallback. It still runs for the changes that redraw every row (a gap
 * opening, the session's state word changing), so the carry in `refreshTail`
 * is still load-bearing; it is no longer what an ordinary live session depends
 * on.
 */
export function approvalRow(
  item: ApprovalItem, ts: number, h: Handlers, ctx: ApprovalContext,
): HTMLElement {
  const d = el('details', { className: 'tool approval' }) as HTMLDetailsElement;
  d.setAttribute('data-line', '');
  d.setAttribute('data-approval', item.requestId);
  d.open = true;

  const summary = el('summary');
  const row = el('div', { className: 'toolrow' });
  row.appendChild(triIcon());
  row.appendChild(el('span', { className: 'toolname' }, `${item.displayName} (approval requested)`));
  const line = approvalCardSummary(item.card);
  // In an element rather than as a bare text node, so the stylesheet can hold
  // it to one line. A tool input is not written in short strings — a signed
  // URL or an artifact id has nothing in it to break on — and an unbreakable
  // run of text in a flex row pushes everything after it, the time this was
  // asked included, off the side of a phone. The whole input is in the `<pre>`
  // below, which is open by default, so nothing here is the only copy.
  if (line) row.appendChild(el('span', { className: 'toolline' }, `: ${line}`));
  // When it was asked, on a card whose whole point is that something has been
  // waiting on a person. A wall-clock time rather than "8 minutes ago": this
  // row is not redrawn on a timer, so a relative one would go stale while it
  // sat on the screen — the same rule the message rows follow.
  row.appendChild(el('span', { className: 'approval-when' }, clockTime(ts)));
  summary.appendChild(row);
  d.appendChild(summary);

  const body = el('div', { className: 'approval-body' });
  if (item.description) body.appendChild(el('div', { className: 'approval-why' }, item.description));
  // The harness's own word for why it is asking (`rule`,
  // `subcommandResults`): not a sentence, so it reads as a label rather than
  // as an explanation this app wrote.
  if (item.reason) body.appendChild(el('div', { className: 'eyebrow' }, `asked because: ${item.reason}`));

  if (item.card.card === 'write_grant') {
    body.appendChild(writeGrantDetails(item.card));
  } else if (item.card.card === 'plan') {
    const pre = el('pre', {}, item.card.plan);
    pre.setAttribute('data-approval-plan', '');
    body.appendChild(pre);
  } else if (item.card.card === 'permission') {
    body.appendChild(el('pre', {}, detailOf(item.card.input)));
  }

  const isWriteGrant = item.card.card === 'write_grant';
  const open = stillOpen(ctx, isWriteGrant);
  const disabled = ctx.status?.state === 'pending';
  const send = (decision: ApprovalDecision): void => {
    if (isWriteGrant) h.onApproval(ctx.modelId, item.requestId, decision, 'write_grant');
    else h.onApproval(ctx.modelId, item.requestId, decision);
  };
  if (open) {
    if (item.card.card === 'question') {
      body.appendChild(questionButtons(
        item.card.questions, ctx.chosen ?? new Set(), ctx.typed ?? new Map(), send, disabled,
      ));
    } else {
      body.appendChild(decisionButtons(item, send, disabled));
    }
  } else {
    const why = closedReason(ctx);
    if (why) {
      const note = el('div', { className: 'approval-closed' }, why);
      note.setAttribute('data-approval-closed', '');
      body.appendChild(note);
    }
  }

  if (ctx.status) {
    const banner = el('div', { className: `statusbanner ${approvalBannerClass(ctx.status, isWriteGrant)}` });
    banner.setAttribute('data-approval-status', ctx.status.state);
    if (ctx.status.result) banner.setAttribute('data-approval-result', ctx.status.result);
    banner.setAttribute('role', 'status');
    banner.appendChild(el('div', { className: 's-main' }, approvalStatusText(ctx.status, isWriteGrant)));
    // Only a red line can be put away, and only this attempt at this request:
    // tapping again signs a new nonce, and its outcome shows again.
    const red = approvalBannerClass(ctx.status, isWriteGrant) === 'is-halt';
    const key = `approval:${item.requestId}:${ctx.status.nonce ?? `${ctx.status.state}:${ctx.status.result ?? ''}`}`;
    if (!red || dismissible(banner, key)) body.appendChild(banner);
  }

  d.appendChild(body);
  return d;
}

/** What each outcome reads as. Two of them are spelled out because they are
 *  the two the operator did not choose, and they are not the same thing:
 *  `expired` means nobody answered inside the window and the model was told
 *  the person is away, which is not a refusal; `withdrawn` means the question
 *  itself was taken back — a turn ended or was interrupted — so there was
 *  never anything here to miss. Saying "expired" for a withdrawal would tell
 *  the operator they let something lapse when nothing was ever theirs to
 *  answer.
 *
 *  A total record over the outcome union, so a word added to it fails to
 *  compile here rather than reaching a phone as an outcome row with no words
 *  in it. */
const OUTCOMES: Record<ApprovalResolvedItem['outcome'], string> = {
  allowed: 'allowed from the phone',
  declined: 'declined from the phone',
  answered: 'answered from the phone',
  expired: 'expired unanswered — the model was told nobody was there, not that it was refused',
  withdrawn: 'the resident withdrew the question before it was answered',
};

/** What an allow that saved no rule reads as. The control plane forwards only
 *  an offer byte-equal to one the harness itself made, so a rebuilt object
 *  becomes an allow with no rule attached — and the only symptom the operator
 *  would otherwise get is the same "don't ask again" being asked again, with
 *  nothing anywhere saying why. */
const RULE_NOT_SAVED = 'the rule was not saved';

/** What an answer the tunnel deliberately did not write down reads as.
 *
 *  Without it the row says only "answered from the phone", which is exactly
 *  what an answer of no words says — so the operator, having been promised
 *  directly above the box they typed into that the answer would not be written
 *  down, got no confirmation that the promise is why the words are missing,
 *  only an absence to interpret.
 *
 *  It claims the trace and nothing else. The harness was told the answer, and
 *  whether a harness repeats it back in its own output is unmeasured on every
 *  version this project has run — so this says where the words are not, not
 *  where they never went. */
const ANSWER_WITHHELD = ' — answer not saved';

/** The outcome the control plane recorded, as a footnote in the trace rather
 *  than a card: there is nothing left to decide, and the card above it still
 *  shows what was being asked.
 *
 *  `offeredRule` says whether the request this resolves put a rule in front of
 *  the operator at all, and it is a separate argument because the resolution
 *  cannot answer it: `suggestion_applied` is `false` both for an allow whose
 *  rule was dropped and for a plain Allow on a card that never offered one.
 *  Both permission requests this project has seen from a real harness on a
 *  phone carried no offers at all, so reading the flag alone would put "the
 *  rule was not saved" under nearly every allow, naming a rule nobody asked
 *  for. */
export function approvalResolvedRow(
  item: ApprovalResolvedItem, ts: number, offeredRule: boolean,
): HTMLElement {
  const row = el('div', { className: 'tline is-note' });
  row.setAttribute('data-line', '');
  row.setAttribute('data-approval-resolved', item.requestId);
  row.setAttribute('data-approval-outcome', item.outcome);
  row.appendChild(el('div', { className: 'tlabel' }, clockTime(ts)));
  const text = OUTCOMES[item.outcome];
  const words = item.reply !== undefined && item.reply !== '';
  // The sentence explains an absence, so it is drawn only where there is one.
  // The control plane drops the reply and sets the flag in the same statement,
  // so the two cannot disagree in a record it wrote; a record carrying both
  // came from somewhere else, and there the words on screen are the truth and
  // the claim that they were withheld is not.
  const withheld = item.answerWithheld === true && !words;
  const body = words ? `${text}: ${item.reply}` : withheld ? `${text}${ANSWER_WITHHELD}` : text;
  if (withheld) row.setAttribute('data-answer-withheld', '');
  row.appendChild(el('div', { className: 'tbubble' }, body));
  // The operator's own words about the card, on their own line under the
  // answer. Not folded into the line above it: the note is about the request as
  // a whole and reading it as more of the answer to a question is exactly the
  // misfiling its own field on the wire exists to prevent.
  if (item.note !== undefined && item.note !== '') {
    const note = el('div', { className: 'tbubble' }, `note: ${item.note}`);
    note.setAttribute('data-resolved-note', '');
    row.appendChild(note);
  }
  if (offeredRule && item.suggestionApplied === false) {
    const note = el('div', { className: 'chat-fail' }, RULE_NOT_SAVED);
    note.setAttribute('data-suggestion-applied', 'false');
    row.appendChild(note);
  }
  return row;
}
