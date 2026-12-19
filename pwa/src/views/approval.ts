/**
 * Approval cards can grant authority, so render only the validated projection
 * as text. Model-authored plans belong in a `<pre>`, never `innerHTML`.
 * Use native controls so the 44px target gate measures them. Other interactive
 * elements require `role="button"` or `data-tap` to participate in that gate.
 *
 * Decisions use taps because cards are deliberately opened and read. Send and
 * Stop use slides under the composer, where a stray touch is likely and costly.
 * Deploy and root-command approvals have their own slide-and-PIN requirement.
 *
 * Hide controls when a card cannot be answered. Ending a resident drops its
 * pending questions without writing resolved records. Retaining Allow would
 * leave an inert control attached to a request that no longer exists.
 */

import { clockTime, dismissible, el, triIcon, unfold, withToneIcon } from './parts.js';
import { EXPLAIN_LEAD } from '../model/trace-words.js';
import { canDecide } from '../model/state.js';
import type { ApprovalDecision, ApprovalStatus, Handlers } from './types.js';
import {
  detailOf, type ApprovalCardView, type ApprovalOutcome, type ApprovalQuestionView, type TraceItem,
} from '../model/trace-rows.js';

/** Derive item types from `TraceItem` so they remain consistent with parser output. */
export type ApprovalItem = Extract<TraceItem, { kind: 'approval' }>;
export type ApprovalResolvedItem = Extract<TraceItem, { kind: 'approvalResolved' }>;

/** The approval context keeps resident state and request outcome separate. Both can disable answers,
 *  but require different explanations: an unavailable resident does not imply
 *  that the request already has an outcome. */
export interface ApprovalContext {
  modelId: string;
  /** The state field preserves the lifecycle word for both `canDecide` and the explanation.
   *  An ended resident differs from an unreachable one that may still be waiting. */
  stateWord: string;
  /** The settled field holds the recorded `approval_resolved` outcome, not this device's sent
   *  decision: another phone, expiry or terminal may resolve the request.
   *  Null means still open. Preserve the outcome word because expiry and
   *  withdrawal close the card without an operator decision. */
  settled: ApprovalOutcome | null;
  /** What became of a decision this device sent for this request. */
  status?: ApprovalStatus;
  /** The chosen set preserves choices across tail rebuilds. Key by `optionKey`, not labels:
   *  different questions can offer the same words and must not share selection. */
  chosen?: Set<string>;
  /** The typed map preserves typed answers across tail rebuilds, including pasted tokens
   *  the operator cannot reconstruct. Key by question position because question
   *  text need not be unique. Retain only during the rebuild, without attributes
   *  or persistent storage, including for secret answers. */
  typed?: Map<number, string>;
}

/** Labels need not be unique across questions. Include the question position. */
export function optionKey(questionIndex: number, label: string): string {
  return `${questionIndex}:${label}`;
}

/** Distinguish `stale` (no answer possible) from `undelivered` (retry allowed).
 *  The `resolved` result can occur without a listening shim and establishes
 *  only that the request is no longer pending, not harness receipt. */
export function approvalStatusText(s: ApprovalStatus, writeGrant = false): string {
  if (s.state === 'pending') return 'Sending your decision…';
  if (s.state === 'unacknowledged') {
    return writeGrant
      ? 'No answer. Not known whether write access was given.'
      : 'No answer. It may not have been decided. Tapping again is safe.';
  }
  if (writeGrant) {
    switch (s.result) {
      case 'pending':
        return 'Accepted. It takes effect after the restart.';
      case 'declined':
        return 'Declined. Nothing changed.';
      case 'expired':
        return 'Expired. Nothing changed. The model was told you were away.';
      case 'stale':
        return 'Nothing left to answer here. Nothing changed.';
      case 'busy':
        return 'Busy. Nothing changed. Try again.';
      case 'invalid':
        return 'Not accepted. Nothing changed. Still waiting.';
      default:
        return 'Failed. Nothing changed.';
    }
  }
  switch (s.result) {
    case 'resolved':
      return 'Already answered.';
    case 'stale':
      return 'Nothing left to answer here.';
    case 'undelivered':
      return 'Not delivered. Still waiting. Try again.';
    case 'busy':
      return 'Busy. Still waiting. Try again.';
    case 'invalid':
      return 'Not accepted. Still waiting.';
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** The write access results `approvalStatusText` has words for. */
const KNOWN_GRANT_RESULTS: ReadonlySet<string> = new Set(['pending', 'declined', 'expired', 'stale', 'busy', 'invalid']);

/** Unresolved failures require operator action and use halt styling.
 *  A write-grant `pending` ack means accepted but still reconfiguring, so use
 *  pending styling. Ordinary `resolved` confirms closure, not harness receipt. */
export function approvalBannerClass(s: ApprovalStatus, writeGrant = false): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (writeGrant && s.result === 'pending') return 'is-pending';
  if (s.result === 'resolved') return 'is-ok';
  if (s.result === 'stale') return 'is-pending';
  return 'is-halt';
}

/** The open-card check keeps buttons visible but disabled during a decision request. This prevents
 *  duplicate signed frames while retaining controls needed after `undelivered`. */
function stillOpen(ctx: ApprovalContext, writeGrant = false): boolean {
  if (!canDecide(ctx.stateWord) || ctx.settled !== null) return false;
  const s = ctx.status;
  if (!s || s.state !== 'acknowledged') return true;
  if (writeGrant && ['pending', 'declined', 'expired', 'stale'].includes(s.result ?? '')) return false;
  return s.result !== 'resolved' && s.result !== 'stale';
}

/** The control plane drops pending requests for `stopped` and `handed-off`
 *  residents without recording outcomes, so their cards remain in the trace. */
const ENDED = 'Resident ended. Nothing left to answer.';

/** An `unreachable` resident can still have pending questions. Answering without
 *  a connected shim could resolve the request without releasing the blocked
 *  harness. Hide controls and suggest Stop instead of claiming the session
 *  ended. A shim reconnect can restore `running` and make the card answerable. */
const CLOSED_BY_STATE: Record<string, string> = {
  stopped: ENDED,
  'handed-off': ENDED,
  unreachable: 'Lost contact. Stop it to cancel this question.',
  'handing-off': 'Handed off. Can’t be answered from here.',
};

/** Explain why card controls are absent. Keep these sentences separate from
 *  `OUTCOMES`, which describes past events in resolution footnotes, to avoid
 *  repeating adjacent text. Expiry and withdrawal do not mean someone answered.
 *  Use one-word decision labels for answered, allowed and declined so they do
 *  not repeat the status banner's "Already answered." sentence.
 *  Exhaust the outcome union so new outcomes cannot close a card without words. */
const CLOSED_BY_OUTCOME: Record<ApprovalOutcome, string> = {
  answered: 'Answered.',
  allowed: 'Allowed.',
  declined: 'Declined.',
  // Expiry tells the model the operator was away, not that they refused.
  expired: 'Expired. The model was told you were away.',
  withdrawn: 'Withdrawn before anyone answered.',
};

/** The closed-card explanation prefers the recorded request outcome to resident state. Request acknowledgments
 *  have their own status banner and do not supply this explanation. */
function closedReason(ctx: ApprovalContext): string | null {
  if (ctx.settled !== null) return CLOSED_BY_OUTCOME[ctx.settled];
  if (!canDecide(ctx.stateWord)) {
    // Name unknown states without inferring whether the resident is waiting.
    return CLOSED_BY_STATE[ctx.stateWord]
      ?? `Resident ${ctx.stateWord}. Can’t be answered from here.`;
  }
  return null;
}

function button(label: string, className: string, onTap: () => void, disabled: boolean): HTMLButtonElement {
  const b = el('button', { className: `btn ${className}` }, label) as HTMLButtonElement;
  b.disabled = disabled;
  b.addEventListener('click', onTap);
  return b;
}

/** Summarize the validated card rather than raw tool input. */
export function approvalCardSummary(card: ApprovalCardView): string {
  if (card.card === 'plan') return (card.plan.split('\n')[0] ?? '').trim();
  if (card.card === 'question') return card.questions.map((q) => q.question).join(' ');
  if (card.card === 'write_grant') return card.requestedRoot;
  const input = card.input;
  if (input !== null && typeof input === 'object' && !Array.isArray(input)) {
    const val = Object.values(input as Record<string, unknown>).find((x) => typeof x === 'string');
    if (typeof val === 'string') return val;
  }
  return '';
}

/** The decision buttons use card-specific labels: Allow and Decline do not describe plan choices. */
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
    isPlan ? 'Keep planning' : 'Decline',
    'btn--halt-outline', () => send({ decision: 'decline' }), disabled,
  );
  decline.setAttribute('data-decline', '');
  acts.append(allow, decline);
  // Return the raw harness offer unchanged. Only byte-equal suggestions are
  // forwarded. Rebuilding one can allow without saving the rule, causing repeats.
  item.suggestions.forEach((s, i) => {
    const b = button(s.label, 'btn--accent-outline approval-suggest',
      () => send({ decision: 'allow', suggestion: s.raw }), disabled);
    b.setAttribute('data-suggest', String(i));
    acts.appendChild(b);
  });
  return acts;
}

/** Two reasons are said in words. Any other is a harness's own label and is
 *  shown as it came. */
const ASKED_BECAUSE: Record<string, string> = {
  'resident-requested-access': 'The resident asked for this.',
  rule: 'Asked because a rule requires it.',
};

function askedBecause(reason: string): string {
  return Object.hasOwn(ASKED_BECAUSE, reason) ? ASKED_BECAUSE[reason]! : `asked because: ${reason}`;
}

/** The write access card's owner and revisions are for the resident, not
 *  the decision, so they sit behind the heading's disclosure. */
const GRANT_FACTS_LEAD = EXPLAIN_LEAD['write-access-card'];

function writeGrantDetails(requestId: string, card: Extract<ApprovalCardView, { card: 'write_grant' }>): HTMLElement {
  const block = el('section', { className: 'writegrant-details' });
  block.setAttribute('data-write-grant', card.operationId);
  const fact = (label: string, value: string, attr: string): HTMLElement => {
    const row = el('div', { className: 'writegrant-fact' });
    row.setAttribute(attr, '');
    row.append(el('div', { className: 'eyebrow' }, label), el('div', { className: 'writegrant-value' }, value));
    return row;
  };
  const heading = unfold({
    key: `grant-card:${requestId}`,
    message: el('span', { className: 'approval-ask' }, 'Write access request'),
    lead: GRANT_FACTS_LEAD,
    detail: `owner: ${card.ownerId} · ${card.ownerScope}\ncurrent revision: ${card.effectiveRevision}\nrequested revision: ${card.desiredRevision}`,
  });
  heading.setAttribute('data-write-grant-facts', '');
  block.appendChild(heading);
  block.appendChild(fact('Requested root', card.requestedRoot, 'data-write-grant-root'));
  block.appendChild(fact('Reason', card.reason, 'data-write-grant-reason'));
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

/** The `answer_withheld` flag omits the reply from the tunnel's resolution
 *  record only. The harness receives it and the model can repeat it. A
 *  2026-08-27 probe of Codex 0.149.1 found the sentinel absent from the item
 *  stream and resume reply, but present in its plaintext rollout. That
 *  observation does not guarantee withholding by other versions or harnesses. */
const SECRET_NOTE = 'Hidden, and not saved in the conversation.';

/** The answer field uses a native input and the shared field styling so target checks include
 *  it. Never focus on render: a newly arriving card must not move focus from
 *  the card the operator is answering. The resulting iOS keyboard and scroll
 *  behavior is outside jsdom and the layout gate, which does not focus inputs. */
function answerField(
  q: ApprovalQuestionView, qi: number, carried: string | undefined, onInput: () => void,
): { block: HTMLElement; input: HTMLInputElement } {
  const block = el('div', { className: 'field approval-answer' });
  const input = el('input') as HTMLInputElement;
  // Restore text before placement so the first `refreshSend` includes it.
  if (carried !== undefined) input.value = carried;
  input.type = q.isSecret ? 'password' : 'text';
  // Answers may be branch names or tokens. Prevent platform text corrections
  // from changing the operator's input.
  input.autocomplete = 'off';
  input.autocapitalize = 'off';
  input.spellcheck = false;
  input.placeholder = 'Your answer';
  input.setAttribute('data-answer-text', String(qi));
  input.setAttribute('aria-label', q.question);
  input.addEventListener('input', onInput);
  block.appendChild(input);
  return { block, input };
}

/** Phrase the note label as an invitation, not another required answer. */
const NOTE_LABEL = 'Anything to add?';

/** Any secret question withholds the whole joined reply from the resolution
 *  record. Record the card-level note separately because
 *  it belongs to no question and has no secrecy flag. Explain this beside notes
 *  on secret cards only. On ordinary cards, singling out note persistence
 *  would imply that answers are not also recorded. */
const NOTE_IS_WRITTEN = 'Saved in the conversation, unlike the answer above.';

/** Multi-question cards use one card-level note instead of per-question Other
 *  fields: joined free text cannot identify its question and could be assigned
 *  to the wrong one. Send the note in its own wire field so it is not matched
 *  against option labels. Single-question cards use their answer field instead. */
function noteBox(
  onInput: () => void, saysItIsWritten: boolean,
): { block: HTMLElement; input: HTMLInputElement } {
  // Reuse question styling for the label and field. The stylesheet has no rule
  // for `approval-note`, so that class identifies the block without a divider.
  const block = el('div', { className: 'approval-question approval-note' });
  const label = el('div', { className: 'eyebrow' }, NOTE_LABEL);
  const field = el('div', { className: 'field approval-answer' });
  const input = el('input') as HTMLInputElement;
  input.type = 'text';
  // Notes may contain paths or branch names. Prevent automatic text changes.
  input.autocomplete = 'off';
  input.autocapitalize = 'off';
  input.spellcheck = false;
  input.placeholder = 'A note about this request';
  input.setAttribute('data-answer-note', '');
  input.setAttribute('aria-label', NOTE_LABEL);
  input.addEventListener('input', onInput);
  field.appendChild(input);
  block.append(label, field);
  // Put the persistence explanation beside the note being typed, not under
  // the secret question whose answer follows a different recording rule.
  if (saysItIsWritten) {
    const said = el('div', { className: 'approval-secret' }, NOTE_IS_WRITTEN);
    said.setAttribute('data-note-written', '');
    block.appendChild(said);
  }
  return { block, input };
}

/** A single-choice question sends on tap without another confirmation.
 *  Multi-select, multi-question and optionless cards require Send. Join their
 *  answer pieces as free text with `, `, not as structured selections.
 *
 *  Optionless cards need an input to remain answerable. They are not Codex's
 *  measured free-text mechanism: on 2026-08-27, Codex 0.149.1 required nonempty
 *  options and supplied `isOther: true` to permit typed answers. */
function questionButtons(
  questions: ApprovalQuestionView[], chosen: Set<string>, typed: Map<number, string>,
  send: (d: ApprovalDecision) => void, disabled: boolean,
): HTMLElement {
  const wrap = el('div', { className: 'approval-questions' });
  // Key fields by position because question text need not be unique. The
  // `typed` map restores answers from the previous rendering of this card.
  const fields = new Map<number, HTMLInputElement>();
  let noteInput: HTMLInputElement | null = null;

  /** Optionless questions require typing. Restrict optional `isOther` fields
   *  to single-question cards: the joined answer has no question ids, so the
   *  control plane could assign typed text to the first question incorrectly. */
  const takesTyped = (q: ApprovalQuestionView): boolean =>
    q.options.length === 0 || (q.isOther && questions.length === 1);
  // Keep one-tap option answers on single-choice cards even when typing is
  // offered. Typed answers use Send without adding a step to option selection.
  const immediate = questions.length === 1 && !questions[0]!.multiSelect && questions[0]!.options.length > 0;
  let sendBtn: HTMLButtonElement | null = null;
  /** The answer pieces preserve question and option order, not interaction order. Keep harness
   *  labels verbatim, but trim typed text to match control-plane validation. */
  const pieces = (): string[] => questions.flatMap((q, qi) => {
    const labels = q.options.filter((o) => chosen.has(optionKey(qi, o.label))).map((o) => o.label);
    if (!takesTyped(q)) return labels;
    const words = fields.get(qi)?.value.trim() ?? '';
    return words ? [...labels, words] : labels;
  });
  const noteWords = (): string => noteInput?.value.trim() ?? '';
  const refreshSend = (): void => {
    // Allow note-only responses so the operator need not select an unwanted
    // option. Reject wholly empty responses, which the control plane marks invalid.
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
      const key = optionKey(qi, o.label);
      const b = button(o.label, 'btn--accent-outline approval-option', () => {
        if (immediate) { send({ decision: 'answer', reply: o.label }); return; }
        if (chosen.has(key)) chosen.delete(key);
        else chosen.add(key);
        b.setAttribute('aria-pressed', String(chosen.has(key)));
        b.classList.toggle('is-chosen', chosen.has(key));
        refreshSend();
      }, disabled);
      // Tests locate labels, while tail rebuilds restore selection by unique key.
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
  // Place the shared note after every question to identify it as card-level.
  // A shared note applies to the whole multi-question card. Single-question cards
  // retain their answer field, confirmed on a real device.
  if (questions.length > 1) {
    // Note-only input must enable Send through the same validation as answers.
    const box = noteBox(refreshSend, questions.some((q) => q.isSecret));
    noteInput = box.input;
    wrap.appendChild(box.block);
  }
  // Include Send for typed answers even when options also send immediately.
  if (!immediate || questions.some(takesTyped)) {
    // Question positions identify local selection only. Send bare labels as text.
    sendBtn = button('Send answer', 'btn--accent', () => {
      const reply = pieces().join(', ');
      // Omit empty notes so the shim does not announce a remark nobody made.
      // Match control-plane trimming because answers can arrive through either side.
      const note = noteWords();
      // Match trimmed server validation. Empty answers without notes are refused,
      // leaving the request pending and the model uninformed. Do not send one.
      if (!reply.trim() && !note) return;
      // Omit absent replies. The deny message then identifies unanswered
      // questions, Codex omits unselected question entries, and the resolution
      // record contains no reply instead of claiming an empty answer.
      send({ decision: 'answer', ...(reply ? { reply } : {}), ...(note ? { note } : {}) });
    }, true);
    sendBtn.setAttribute('data-answer', '');
    refreshSend();
    wrap.appendChild(sendBtn);
  }
  return wrap;
}

/**
 * Open requests by default so blocked questions are visible. Keep a disclosure
 * so long plans and inputs can be collapsed after reading.
 */
export function approvalRow(
  item: ApprovalItem, ts: number, h: Handlers, ctx: ApprovalContext,
): HTMLElement {
  const d = el('details', { className: 'tool approval' }) as HTMLDetailsElement;
  d.setAttribute('data-line', '');
  d.setAttribute('data-approval', item.requestId);
  d.setAttribute('data-approval-kind', item.card.card === 'question' ? 'question' : 'approval');
  if (item.card.card === 'question' && item.card.questions.some((question) => question.isSecret)) {
    d.setAttribute('data-diagnostics-secret-card', '');
  }
  // The recorded outcome, which the card's closed line says, for inspection
  // without parsing words. Its footnote is drawn only where it adds to that.
  if (ctx.settled !== null) d.setAttribute('data-approval-settled', ctx.settled);
  d.open = true;

  const summary = el('summary');
  const row = el('div', { className: 'toolrow' });
  row.appendChild(triIcon());
  row.appendChild(el('span', { className: 'toolname' }, `${item.displayName} (approval requested)`));
  const line = approvalCardSummary(item.card);
  // Put the summary in a styled element: unbroken URLs or ids in a bare flex
  // text node would push the timestamp offscreen. Full permission input and
  // plan text remain in the open body.
  if (line) row.appendChild(el('span', { className: 'toolline' }, `: ${line}`));
  // Use wall-clock time because this row has no timer to refresh relative age.
  row.appendChild(el('span', { className: 'approval-when' }, clockTime(ts)));
  summary.appendChild(row);
  d.appendChild(summary);

  const body = el('div', { className: 'approval-body' });
  if (item.description) body.appendChild(el('div', { className: 'approval-why' }, item.description));
  // Show raw harness reasons such as `rule` as labels, not app-authored explanations.
  if (item.reason) body.appendChild(el('div', { className: 'eyebrow' }, askedBecause(item.reason)));

  if (item.card.card === 'write_grant') {
    body.appendChild(writeGrantDetails(item.requestId, item.card));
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
    withToneIcon(banner);
    banner.setAttribute('data-approval-status', ctx.status.state);
    if (ctx.status.result) banner.setAttribute('data-approval-result', ctx.status.result);
    banner.setAttribute('role', 'status');
    const main = el('div', { className: 's-main' });
    const said = approvalStatusText(ctx.status, isWriteGrant);
    const unknown = isWriteGrant && ctx.status.state === 'acknowledged' && Boolean(ctx.status.result)
      && !KNOWN_GRANT_RESULTS.has(ctx.status.result!);
    // A result this build has no words for reads as a failure, and the
    // result itself goes behind the disclosure for the resident.
    if (unknown) {
      main.appendChild(unfold({
        key: `grant-status:${item.requestId}:${ctx.status.result}`, message: said,
        lead: EXPLAIN_LEAD['write-access-card-result'], detail: `result: ${ctx.status.result}`,
      }));
    } else {
      main.textContent = said;
    }
    banner.appendChild(main);
    // Key dismissal by attempt nonce so a retry shows its outcome again.
    const red = approvalBannerClass(ctx.status, isWriteGrant) === 'is-halt';
    const key = `approval:${item.requestId}:${ctx.status.nonce ?? `${ctx.status.state}:${ctx.status.result ?? ''}`}`;
    if (!red || dismissible(banner, key)) body.appendChild(banner);
  }

  d.appendChild(body);
  return d;
}

/** Explain non-decision outcomes separately: `expired` means no timely answer
 *  and tells the model the operator was away, not refusing. A withdrawn question
 *  was cancelled by the resident, for example when a turn ended or was interrupted.
 *  Calling withdrawal expiry would blame the operator for an unanswered request.
 *  Exhaust the union so new outcomes cannot render without an explanation. */
export const OUTCOMES: Record<ApprovalResolvedItem['outcome'], string> = {
  allowed: 'Allowed.',
  declined: 'Declined.',
  answered: 'Answered.',
  expired: 'Expired. The model was told you were away.',
  withdrawn: 'Withdrawn.',
};

/** Explain when an Allow did not save the offered rule. Nonmatching raw offers
 *  are not forwarded, so without this note only repeated prompts reveal failure. */
export const RULE_NOT_SAVED = 'Rule not saved.';

/** Confirm that the resolution omitted the answer deliberately, distinguishing
 *  withholding from an answer with no words. This describes only the resolution
 *  record. The harness receives the answer and may store or repeat it, as the
 *  2026-08-27 Codex 0.149.1 probe's plaintext rollout demonstrated. */
export const ANSWER_WITHHELD = 'Answer not saved.';

/** Whether the outcome's footnote says only what its card's closed line
 *  already says. A typed reply, a withheld answer, a card note and an
 *  unsaved rule are not on the card, so a footnote carrying any of them is
 *  still drawn. */
export function resolvedRepeatsCard(item: ApprovalResolvedItem, offeredRule: boolean): boolean {
  if (item.reply !== undefined && item.reply !== '') return false;
  if (item.answerWithheld === true) return false;
  if (item.note !== undefined && item.note !== '') return false;
  return !(offeredRule && item.suggestionApplied === false);
}

/** Display the recorded outcome as a footnote beside the original card.
 *  Supply `offeredRule` from the request: `suggestion_applied: false` alone
 *  cannot distinguish a dropped rule from a plain Allow with no offered rule.
 *  Two recorded real-harness permission requests on a phone had no rule offers.
 *  Checking the flag alone would report unsaved rules on both plain Allows. */
export function approvalResolvedRow(
  item: ApprovalResolvedItem, ts: number, offeredRule: boolean, cardShown = false,
): HTMLElement {
  const row = el('div', { className: 'tline is-note' });
  row.setAttribute('data-line', '');
  row.setAttribute('data-approval-resolved', item.requestId);
  row.setAttribute('data-approval-outcome', item.outcome);
  row.appendChild(el('div', { className: 'tlabel' }, clockTime(ts)));
  const text = OUTCOMES[item.outcome];
  const words = item.reply !== undefined && item.reply !== '';
  // Do not claim withholding when reply text is present. The control plane
  // sets the flag while dropping text, but other record sources may disagree.
  const withheld = item.answerWithheld === true && !words;
  const body = words ? `${text} ${item.reply}` : withheld ? `${text} ${ANSWER_WITHHELD}` : text;
  if (withheld) row.setAttribute('data-answer-withheld', '');
  // Beside its card, whose closed line says the outcome, the footnote carries
  // only what the card does not: the typed reply, or nothing but the lines
  // below it.
  if (!cardShown) row.appendChild(el('div', { className: 'tbubble' }, body));
  else if (words) row.appendChild(el('div', { className: 'tbubble' }, item.reply!));
  else if (withheld) row.appendChild(el('div', { className: 'tbubble' }, ANSWER_WITHHELD));
  // Keep the card-level note separate so it cannot be read as another answer
  // to an individual question.
  if (item.note !== undefined && item.note !== '') {
    const note = el('div', { className: 'tbubble' }, `Note: ${item.note}`);
    note.setAttribute('data-resolved-note', '');
    row.appendChild(note);
  }
  if (offeredRule && item.suggestionApplied === false) {
    const note = el('div', { className: 'chat-record' }, RULE_NOT_SAVED);
    note.setAttribute('data-suggestion-applied', 'false');
    row.appendChild(note);
  }
  return row;
}
