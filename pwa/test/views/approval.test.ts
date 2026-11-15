// @vitest-environment jsdom
//
// The approval card: the one screen in this app where a tap grants a resident
// authority it does not otherwise have. Everything here asserts what a tap
// *does* — the four inert controls this repository has paid for were all
// asserted present and correctly wired to a handler that was never reached,
// or reached with the wrong argument.
//
// Two properties are load-bearing beyond "the button calls the handler":
// the harness's own suggestion object goes back by identity (the control
// plane forwards only an offer it can find in what the harness made, so a
// rebuilt object silently becomes an allow with no rule), and a card whose
// resident is gone offers nothing to tap at all.
import { test, expect, vi, beforeEach } from 'vitest';
import { approvalRow, approvalResolvedRow, approvalStatusText, type ApprovalContext } from '../../src/views/approval.js';
import type { ApprovalItem, ApprovalResolvedItem } from '../../src/views/approval.js';
import type { ApprovalQuestionView } from '../../src/trace.js';
import type { ApprovalStatus } from '../../src/views/types.js';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

/** A live session with nothing decided yet — the state every card starts in.
 *  `stateWord` is carried rather than a boolean because the card says
 *  different things about the different ways a session can stop being able to
 *  take an answer. */
const ctx = (over: Partial<ApprovalContext> = {}): ApprovalContext => ({
  modelId: 'tunel-abcd', stateWord: 'running', settled: null, ...over,
});

/** The harness's own "don't ask again" offer. Held as one object so a test can
 *  assert the card hands back *this* object rather than one that merely looks
 *  like it. */
const offer = { type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] };

const permission = (over: Partial<ApprovalItem> = {}): ApprovalItem => ({
  kind: 'approval', requestId: 'r1', toolName: 'Bash', displayName: 'Bash',
  description: 'Run a shell command', reason: 'rule',
  card: { card: 'permission', input: { command: 'echo hi' } },
  suggestions: [],
  ...over,
});

const writeGrant = (): ApprovalItem => ({
  kind: 'approval', requestId: 'grant-request-1', toolName: 'request_access',
  displayName: 'Write access request', description: 'Update shared fixtures.',
  reason: 'resident-requested-access',
  card: {
    card: 'write_grant', operationId: 'grant-op-1', ownerId: 'resident-1',
    ownerGeneration: 'generation-3', reason: 'Update shared fixtures.',
    requestedRoot: '/home/op/Programs/my_projects/tunel/fixtures',
    effectiveRevision: 'effective-r4', desiredRevision: 'desired-r5',
    approvedReadonlyPins: ['/home/op/.ssh', '/home/op/.config/secrets'],
    permanentExclusions: ['/var/lib/tunel', '/run/tunel/adapter.sock'],
    warnings: [
      { warning: 'sensitive-pins', details: ['/home/op/.ssh', '/home/op/.config/secrets'] },
      { warning: 'other-workspace', details: { residentId: 'other', root: '/work/other' } },
      { warning: 'home-or-root' }, { warning: 'permanent-exclusions' },
      { warning: 'general-expansion' },
    ],
    harness: 'claude-code', resumableSession: 'session-7',
    ownerScope: 'independent-resident unit',
    consequence: 'The resident unit will stop and restart with this exact path writable; interrupted work must be reevaluated.',
  },
  suggestions: [],
} as unknown as ApprovalItem);

const plan = (text: string): ApprovalItem => ({
  kind: 'approval', requestId: 'r2', toolName: 'ExitPlanMode', displayName: 'Plan',
  card: { card: 'plan', plan: text }, suggestions: [],
});

const question = (multiSelect: boolean): ApprovalItem => ({
  kind: 'approval', requestId: 'r3', toolName: 'AskUserQuestion', displayName: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Formatting', question: 'Tabs or spaces?', multiSelect, isOther: false, isSecret: false,
      options: [
        { label: 'Tabs', description: 'one tab per level' },
        { label: 'Spaces', description: 'two spaces per level' },
        { label: 'Either', description: '' },
      ],
    }],
  },
  suggestions: [],
});

// Two questions offering the same words, which is an ordinary
// `AskUserQuestion` shape — `questions` is an array, and nothing makes a label
// unique across it.
const twoQuestions = (): ApprovalItem => ({
  kind: 'approval', requestId: 'r4', toolName: 'AskUserQuestion', displayName: 'Question',
  card: {
    card: 'question',
    questions: [
      {
        header: 'Deploy', question: 'Ship the binaries?', multiSelect: false, isOther: false, isSecret: false,
        options: [{ label: 'Yes', description: '' }, { label: 'No', description: '' }],
      },
      {
        header: 'App', question: 'Ship the app bundle?', multiSelect: false, isOther: false, isSecret: false,
        options: [{ label: 'Yes', description: '' }, { label: 'No', description: '' }],
      },
    ],
  },
  suggestions: [],
});

const tap = (row: HTMLElement, sel: string): void => {
  const btn = row.querySelector(sel) as HTMLButtonElement | null;
  if (!btn) throw new Error(`no control matching ${sel} on the card`);
  btn.click();
};

// ---------- permission ----------

test('sends the decision the operator tapped', () => {
  const row = approvalRow(permission(), 0, h, ctx());
  tap(row, '[data-approve]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r1', { decision: 'allow' });
});

test('a decline is its own decision, not an absent allow', () => {
  const row = approvalRow(permission(), 0, h, ctx());
  tap(row, '[data-decline]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r1', { decision: 'decline' });
});

test('a write-grant card shows all typed authority facts and sends the distinct signed target', () => {
  const item = writeGrant();
  const row = approvalRow(item, 0, h, ctx());
  const visible = row.textContent ?? '';
  for (const fact of [
    '/home/op/Programs/my_projects/tunel/fixtures',
    'The resident unit will stop and restart with this exact path writable; interrupted work must be reevaluated.',
    'independent-resident unit', 'effective-r4', 'desired-r5',
    '/home/op/.ssh', '/home/op/.config/secrets', '/var/lib/tunel', '/run/tunel/adapter.sock',
    '/work/other', 'tunel',
  ]) expect(visible).toContain(fact);
  expect(visible).not.toMatch(/native work|remote resident|local mount benefit/i);
  expect(row.querySelector('[data-write-grant]')).not.toBeNull();
  expect(row.querySelector('[data-write-grant-warning="sensitive-pins"]')).not.toBeNull();
  expect(row.querySelector('[data-write-grant-warning="other-workspace"]')).not.toBeNull();
  expect(row.querySelector('[data-write-grant-warning="home-or-root"]')).not.toBeNull();
  expect(row.querySelector('[data-write-grant-warning="permanent-exclusions"]')).not.toBeNull();
  expect(row.querySelector('[data-write-grant-warning="general-expansion"]')).not.toBeNull();
  tap(row, '[data-approve]');
  expect(h.onApproval).toHaveBeenCalledWith(
    'tunel-abcd', 'grant-request-1', { decision: 'allow' }, 'write_grant',
  );
});

test('a declined, expired, or stale write grant explicitly grants no authority', () => {
  for (const [result, expected] of [
    ['declined', 'The write grant was declined. No authority changed.'],
    ['expired', 'The write grant expired unanswered. No authority changed.'],
    ['stale', 'The write grant is stale. No authority changed.'],
  ] as const) {
    const row = approvalRow(writeGrant(), 0, h, ctx({
      status: { requestId: 'grant-request-1', state: 'acknowledged', result },
    }));
    expect(row.textContent).toContain(expected);
    expect(row.querySelector('[data-approve]')).toBeNull();
  }
});

test('an accepted write-grant ack waiting for reconfiguration uses pending tone, not halt or success', () => {
  const row = approvalRow(writeGrant(), 0, h, ctx({
    status: { requestId: 'grant-request-1', state: 'acknowledged', result: 'pending' },
  }));
  const banner = row.querySelector('[data-approval-status]')!;
  expect(banner.classList.contains('is-pending')).toBe(true);
  expect(banner.classList.contains('is-halt')).toBe(false);
  expect(banner.classList.contains('is-ok')).toBe(false);
  expect(banner.textContent).toMatch(/^Accepted\..*reconfiguring/);
  // Still says the grant is not in force yet.
  expect(banner.textContent).toMatch(/takes effect once it reconnects/);
});

// The control plane forwards a suggestion only if it equals one the harness
// itself offered, so a rebuilt object is dropped and the allow carries no
// rule at all — visible only as a "don't ask again" that keeps asking.
test('returns the harness suggestion untouched', () => {
  const item = permission({ suggestions: [{ label: 'Always allow Bash', raw: offer }] });
  const row = approvalRow(item, 0, h, ctx());
  tap(row, '[data-suggest="0"]');
  const [, , decision] = h.onApproval.mock.calls[0] as [string, string, { suggestion: unknown }];
  expect(decision.suggestion).toBe(offer);
});

test('shows the tool and the input it would run', () => {
  const row = approvalRow(permission(), 0, h, ctx());
  expect(row.querySelector('summary')!.textContent).toContain('Bash');
  expect(row.querySelector('pre')!.textContent).toContain('echo hi');
});

// `assertTargets` (parts.ts) only measures `button, input, a[href], summary,
// [role=button]`; a control built from anything else is silently exempt from
// the 44px rule, which is how two sliders nearly escaped it.
test('every control on the card is a real button', () => {
  const item = permission({ suggestions: [{ label: 'Always allow Bash', raw: offer }] });
  const row = approvalRow(item, 0, h, ctx());
  const controls = Array.from(row.querySelectorAll('[data-approve], [data-decline], [data-suggest], [data-option], [data-answer]'));
  expect(controls.length).toBeGreaterThan(0);
  expect(controls.map((c) => c.tagName)).toEqual(controls.map(() => 'BUTTON'));
});

// ---------- plan ----------

test('a plan is text on the screen, never markup', () => {
  const row = approvalRow(plan('# Step one\n<img src=x onerror=alert(1)>'), 0, h, ctx());
  const pre = row.querySelector('[data-approval-plan]') as HTMLElement;
  expect(pre.tagName).toBe('PRE');
  expect(pre.textContent).toContain('<img src=x onerror=alert(1)>');
  expect(row.querySelector('img')).toBeNull();
});

test('approving a plan allows it and keeping planning declines it', () => {
  const row = approvalRow(plan('do the thing'), 0, h, ctx());
  tap(row, '[data-approve]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r2', { decision: 'allow' });
  tap(row, '[data-decline]');
  expect(h.onApproval).toHaveBeenLastCalledWith('tunel-abcd', 'r2', { decision: 'decline' });
});

// ---------- questions ----------

test('answers a single-select question with the option that was tapped', () => {
  const row = approvalRow(question(false), 0, h, ctx());
  tap(row, '[data-option="Spaces"]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Spaces' });
});

test('answers a multi-select question only when Send is tapped, joining the labels', () => {
  const row = approvalRow(question(true), 0, h, ctx());
  tap(row, '[data-option="Tabs"]');
  tap(row, '[data-option="Either"]');
  // Choosing is not answering: nothing has gone to the resident yet.
  expect(h.onApproval).not.toHaveBeenCalled();
  expect(row.querySelector('[data-option="Tabs"]')!.getAttribute('aria-pressed')).toBe('true');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Tabs, Either' });
});

test('a multi-select choice can be taken back before it is sent', () => {
  const row = approvalRow(question(true), 0, h, ctx());
  tap(row, '[data-option="Tabs"]');
  tap(row, '[data-option="Spaces"]');
  tap(row, '[data-option="Tabs"]');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Spaces' });
});

// A blank answer is refused by the control plane — it is a malfunction rather
// than a decision, so the request stays pending and the model is told nothing.
// The card does not send one at all.
test('a multi-select Send does nothing until something is chosen', () => {
  const row = approvalRow(question(true), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// Blank by the *server's* measure, which trims. An option whose label is only
// whitespace is a chosen option — so Send is enabled and the operator taps it
// — and the reply it builds is one the control plane refuses. Sending it costs
// a tap and returns a refusal the card could see coming.
const blankLabels = (): ApprovalItem => ({
  kind: 'approval', requestId: 'r5', toolName: 'AskUserQuestion', displayName: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: '', question: 'Which?', multiSelect: true, isOther: false, isSecret: false,
      options: [{ label: '   ', description: 'nothing but spaces' }],
    }],
  },
  suggestions: [],
});

test('an answer that is only whitespace is not sent', () => {
  const row = approvalRow(blankLabels(), 0, h, ctx());
  tap(row, '[data-option-key="0:   "]');
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  // Chosen, so the card offers to send it: the guard is the only thing between
  // that tap and a frame the server will refuse.
  expect(send.disabled).toBe(false);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// The tail is rebuilt from scratch on every incoming frame, so a choice held
// only on the DOM node would be wiped by an unrelated activity map arriving
// while the operator was still choosing.
// Carried as `questionIndex:label`, which is what the tail reads back off
// `data-option-key` — a label on its own does not say which question it
// answers.
test('choices already made are restored onto a rebuilt card', () => {
  const row = approvalRow(question(true), 0, h, ctx({ chosen: new Set(['0:Spaces']) }));
  expect(row.querySelector('[data-option="Spaces"]')!.getAttribute('aria-pressed')).toBe('true');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Spaces' });
});

// Two questions on one card each offering `Yes`/`No`: keyed on the label
// alone, both `Yes` buttons are one control — tapping one lights the other,
// and the reply carries an answer to a question nobody answered.
test('two questions offering the same labels are answered independently', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Yes"]');
  tap(row, '[data-option-key="1:No"]');

  expect(row.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(row.querySelector('[data-option-key="1:No"]')!.getAttribute('aria-pressed')).toBe('true');
  // The words that were not chosen, under the question they were offered for.
  expect(row.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  expect(row.querySelector('[data-option-key="0:No"]')!.getAttribute('aria-pressed')).toBe('false');

  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r4', { decision: 'answer', reply: 'Yes, No' });
});

// Several questions on one card never answer on the tap, however few options
// each of them offers: an answer to one question is not the card's answer.
test('a card of several questions waits for Send even where no question is multi-select', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Yes"]');
  expect(h.onApproval).not.toHaveBeenCalled();
});

// The rescue's key, not its label: the same words under a different question
// must not come back as a choice the operator never made.
test('a restored choice belongs to the question it was made under', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx({ chosen: new Set(['1:Yes']) }));
  expect(row.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(row.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r4', { decision: 'answer', reply: 'Yes' });
});

// ---------- a question that offers nothing to tap ----------

// A Codex `requestUserInput` may carry no options at all: the harness is
// asking for words, not a choice. Every control on this card is built from
// the option list, so a card with no options drew nothing whatsoever — the
// operator read the question, had nothing to tap, and the request expired
// fifteen minutes later telling the model they were away.
const openQuestion = (over: Partial<ApprovalQuestionView> = {}): ApprovalItem => ({
  kind: 'approval', requestId: 'r6', toolName: 'requestUserInput', displayName: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Release', question: 'Which branch should this go out on?',
      multiSelect: false, isOther: false, isSecret: false, options: [], ...over,
    }],
  },
  suggestions: [],
});

/** Types into a text answer field the way a person does — the `input` event is
 *  what the card listens on, and setting `.value` alone fires nothing. */
const type = (row: HTMLElement, sel: string, text: string): HTMLInputElement => {
  const field = row.querySelector(sel) as HTMLInputElement | null;
  if (!field) throw new Error(`no text field matching ${sel} on the card`);
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  return field;
};

// The defect stated the way the operator meets it: the card arrives, the
// question is legible, and there is nothing on it that takes an answer. An
// existence check rather than a behavioural one, kept beside the behavioural
// test below because this is the sentence the defect was reported in.
test('a question with no options offers something to answer with', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx());
  const body = row.querySelector('.approval-body') as HTMLElement;
  expect(Array.from(body.querySelectorAll('input, button')).map((c) => c.tagName))
    .toEqual(['INPUT', 'BUTTON']);
});

test('a question with no options is answered with typed words', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx());
  type(row, '[data-answer-text="0"]', 'the release branch, then main');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r6', {
    decision: 'answer', reply: 'the release branch, then main',
  });
});

// A question the harness wants a hidden answer to. `type="password"` is what
// stops the words being echoed on a screen someone may be holding in public.
test('a secret question is typed into a field that does not echo', () => {
  const row = approvalRow(openQuestion({ isSecret: true, question: 'Paste the deploy token' }), 0, h, ctx());
  const field = row.querySelector('[data-answer-text="0"]') as HTMLInputElement;
  expect(field.type).toBe('password');
  // The operator's copy, and the widest promise the tunnel can keep: the
  // resolution record withholds the reply, and nothing beyond that is
  // measured.
  expect(row.querySelector('[data-answer-secret]')!.textContent)
    .toBe('Hidden, and not saved in the conversation.');
  type(row, '[data-answer-text="0"]', 'hunter2');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r6', { decision: 'answer', reply: 'hunter2' });
});

// The line belongs to the field that does not echo, and to no other. On an
// ordinary question it would be a promise about an answer that is written into
// the trace in full.
test('an ordinary question echoes, and says nothing about secrecy', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx());
  expect((row.querySelector('[data-answer-text="0"]') as HTMLInputElement).type).toBe('text');
  expect(row.querySelector('[data-answer-secret]')).toBeNull();
});

// Blank by the control plane's own measure, which trims before it looks: a
// reply of nothing but whitespace is refused there and the request left
// pending, so the card does not spend a tap on it.
test('Send stays refused while the typed answer trims to nothing', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, '[data-answer-text="0"]', '   ');
  expect(send.disabled).toBe(true);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
  type(row, '[data-answer-text="0"]', '  main  ');
  expect(send.disabled).toBe(false);
  tap(row, '[data-answer]');
  // What the keyboard or a paste left around the words is not part of the
  // answer: an option's label goes back as the harness wrote it, but a typed
  // answer is trimmed, and a token with a trailing space is not the token.
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r6', { decision: 'answer', reply: 'main' });
});

// A question that offers options is unchanged by any of this: it draws its
// buttons and nothing else, and the single-question case still answers on the
// tap rather than waiting for a Send that is not there.
test('a question that offers options draws no field and still answers on the tap', () => {
  const row = approvalRow(question(false), 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
  tap(row, '[data-option="Tabs"]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Tabs' });
});

// One question with options and one without. This is the existing rule for a
// card of several questions, not a new one: nothing sends on a tap, there is
// one Send at the bottom, and the answer is built in card order.
const mixedCard = (): ApprovalItem => ({
  kind: 'approval', requestId: 'r7', toolName: 'requestUserInput', displayName: 'Question',
  card: {
    card: 'question',
    questions: [
      {
        header: 'Deploy', question: 'Ship the binaries?', multiSelect: false, isOther: false, isSecret: false,
        options: [{ label: 'Yes', description: '' }, { label: 'No', description: '' }],
      },
      {
        header: 'Why', question: 'Anything the log should say?', multiSelect: false, isOther: false, isSecret: false,
        options: [],
      },
    ],
  },
  suggestions: [],
});

test('a card mixing options and a text answer sends both, in card order', () => {
  const row = approvalRow(mixedCard(), 0, h, ctx());
  expect(row.querySelectorAll('[data-answer]')).toHaveLength(1);
  tap(row, '[data-option-key="0:Yes"]');
  type(row, '[data-answer-text="1"]', 'closes the advisory, no API change');
  // A tap on a card of several questions is a choice, not an answer.
  expect(h.onApproval).not.toHaveBeenCalled();
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r7', {
    decision: 'answer', reply: 'Yes, closes the advisory, no API change',
  });
});

// Either half of a mixed card is an answer on its own: the operator may have
// only words to give, or only a choice.
test('a mixed card sends on the typed half alone', () => {
  const row = approvalRow(mixedCard(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, '[data-answer-text="1"]', 'nothing to add');
  expect(send.disabled).toBe(false);
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r7', { decision: 'answer', reply: 'nothing to add' });
});

// ---------- the note box on a card that asks more than one question ----------
//
// A card asking two or three things offered no way to type anything at all: a
// per-question field would have been worse than none, because the answer
// travels back as one joined string with nothing in it saying which question a
// typed piece belongs to. One box at the bottom, about the card rather than
// about any question on it, is what the operator chose.

/** Three questions with options, which is the shape a real `requestUserInput`
 *  produces — its own schema says "prefer 1 and do not exceed 3". */
const threeQuestions = (over: { secretAt?: number } = {}): ApprovalItem => ({
  kind: 'approval', requestId: 'r8', toolName: 'requestUserInput', displayName: 'Question',
  card: {
    card: 'question',
    questions: [
      {
        header: 'Store', question: 'Which database?', multiSelect: false, isOther: false, isSecret: false,
        options: [{ label: 'Postgres', description: '' }, { label: 'SQLite', description: '' }],
      },
      {
        header: 'Timing', question: 'Migrate now?', multiSelect: false, isOther: false,
        isSecret: over.secretAt === 1,
        options: [{ label: 'Yes', description: '' }, { label: 'Later', description: '' }],
      },
      {
        header: 'Pool', question: 'Connection pooling?', multiSelect: false, isOther: false, isSecret: false,
        options: [{ label: 'On', description: '' }, { label: 'Off', description: '' }],
      },
    ],
  },
  suggestions: [],
});

test('a card of several questions offers one box for the card, below them all', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const notes = row.querySelectorAll('input[data-answer-note]');
  expect(notes, 'one box for the card, not one per question').toHaveLength(1);
  // Below every question: the operator reads down the card and writes at the
  // bottom, and a box above a question it is not about would read as that
  // question's field.
  const blocks = Array.from(row.querySelectorAll('.approval-questions > *'));
  expect(blocks.indexOf(notes[0]!.closest('.approval-note')!))
    .toBe(blocks.length - 2); // the Send button is last
  // And it is not one of the per-question answer fields, which are keyed by
  // question position — a note belongs to no question.
  expect(row.querySelectorAll('input[data-answer-text]')).toHaveLength(0);
});

test('a card asking one question is left as it was, with no card-level box', () => {
  // It already has a field beside its own question where one is wanted, and
  // that box is deployed. A second box on the same card would ask the operator
  // to choose between two places to write the same thing.
  expect(approvalRow(question(false), 0, h, ctx())
    .querySelector('input[data-answer-note]')).toBeNull();
  expect(approvalRow(openQuestion(), 0, h, ctx())
    .querySelector('input[data-answer-note]')).toBeNull();
});

test('the note travels in its own field and never inside the answer', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Postgres"]');
  tap(row, '[data-option-key="1:Later"]');
  type(row, 'input[data-answer-note]', 'after the freeze, not before');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', reply: 'Postgres, Later', note: 'after the freeze, not before',
  });
});

// The requirement the separate field exists for, at its hardest. Joined into
// the reply, this note is indistinguishable from a tap: the control plane
// splits the reply at `", "` and matches every piece against the option
// labels, so `SQLite` would be filed as a choice the operator did not make —
// on the same card where they chose `Postgres`.
test('a note reading exactly like an option is not sent as a choice', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Postgres"]');
  type(row, 'input[data-answer-note]', 'SQLite');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', reply: 'Postgres', note: 'SQLite',
  });
});

test('a note of nothing but spaces is not sent as a note', () => {
  // The marking the shim puts in front of a note is a sentence the model
  // reads. An empty one would tell it the operator remarked on the card.
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Postgres"]');
  type(row, 'input[data-answer-note]', '   ');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', reply: 'Postgres',
  });
});

// The card now makes two promises at once wherever a question on it is
// secret: the line under that question says the tunnel does not write the
// answer into the trace, and the note box beside it always is written. The
// operator chose that, and the box is where they can be told before they type
// — afterwards is a record that already exists.
test('a card with a secret question says the note is written down', () => {
  const row = approvalRow(threeQuestions({ secretAt: 1 }), 0, h, ctx());
  const said = row.querySelector('[data-note-written]');
  expect(said?.textContent).toBe('Saved in the conversation, unlike the answer above.');
  // Beside the box it is about, not somewhere else on the card.
  expect(said!.closest('.approval-note')).not.toBeNull();
});

// Clutter on the card where nothing was promised. Every answer on an ordinary
// card is written into the trace, so saying it of the note alone would suggest
// the others are not.
test('a card with no secret question says nothing about where the note goes', () => {
  expect(approvalRow(threeQuestions(), 0, h, ctx()).querySelector('[data-note-written]'))
    .toBeNull();
});

// Every question on this card offers options, so the only way to say "none of
// these, do this instead" used to be tapping one of them — an answer the
// operator does not mean, sent to the model as though they did.
test('a note alone makes the card answerable', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, 'input[data-answer-note]', 'none of these, please ask again');
  expect(send.disabled).toBe(false);
  send.click();
  // No `reply`: nothing was chosen, and an empty one is not an answer the
  // operator gave. The control plane, the deny message and the Codex response
  // each read the absence for themselves.
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', note: 'none of these, please ask again',
  });
});

// The rule that was narrowed rather than removed. A card sent back with
// nothing in it at all is a malfunction, not a decision: the control plane
// refuses it, leaves the card pending and tells the model nothing, so a Send
// offered here would spend the operator's tap on a frame already known to come
// back refused.
test('a card with nothing in it at all is still not answerable', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, 'input[data-answer-note]', '   ');
  expect(send.disabled, 'spaces are not a note').toBe(true);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// Untapping the last option on a card whose note is empty takes the card back
// to having nothing in it, and Send has to follow it back down — a control
// that only ever enables is one that spends a tap on a refusal.
test('Send goes back to refused when the last thing on the card is taken away', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  tap(row, '[data-option-key="0:Postgres"]');
  expect(send.disabled).toBe(false);
  tap(row, '[data-option-key="0:Postgres"]');
  expect(send.disabled).toBe(true);
});

// ---------- when there is nothing left to decide ----------

// A resident that ends while it is waiting takes its questions with it, and
// nothing writes a resolved record for them: the card would sit pending on
// this screen forever, with buttons that reach a request that no longer
// exists.
test('a card whose session is not running offers nothing to tap', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-decline]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Session ended — nothing left to answer.');
});

test('a question card on a session that is not running offers no options', () => {
  const row = approvalRow(question(false), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-option="Spaces"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
});

// The same for the card that is answered with words. A resident that ended
// took the question with it, and a field left on screen would invite an answer
// into a request the control plane has already forgotten.
test('a question with no options offers no field once the session has ended', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Session ended — nothing left to answer.');
});

// `unreachable` is not a resident that ended. The control plane keeps a
// resident's pending requests unless it has positively confirmed the resident
// is gone, so the question is most likely still open and the harness still
// blocked on it — and with no shim connected, a decision would be recorded as
// resolved without ever reaching the harness, which then has nothing left to
// release it. The buttons go; the sentence must not say the question has.
test('an unreachable session says the question is still open, not that it is gone', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'unreachable' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  const said = row.querySelector('[data-approval-closed]')!.textContent!;
  // The question is still open, and stopping is what settles it.
  expect(said).toBe('Session unreachable. Stop it to cancel this question.');
  // The claim that belongs to a resident that ended, and is false here.
  expect(said).not.toMatch(/ended/i);
});

test('a handing-off session says the decision would not reach it', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'handing-off' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Handing off — can’t be answered from here.');
});

// A state word from a newer server is named rather than described. Guessing at
// what an unfamiliar state means is how the `unreachable` sentence came to say
// something untrue in the first place.
test('a state word this build does not know is named rather than explained', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'quiescing' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  const said = row.querySelector('[data-approval-closed]')!.textContent!;
  expect(said).toContain('quiescing');
  expect(said).not.toMatch(/stops waiting/i);
});

test('a request the server has already recorded an outcome for offers nothing to tap', () => {
  const row = approvalRow(permission(), 0, h, ctx({ settled: 'allowed' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Allowed.');
});

// ---------- what the server said about a decision ----------

test('a decision in flight cannot be sent a second time', () => {
  const row = approvalRow(permission(), 0, h, ctx({ status: { requestId: 'r1', state: 'pending' } }));
  const allow = row.querySelector('[data-approve]') as HTMLButtonElement;
  expect(allow.disabled).toBe(true);
  allow.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// `stale` and `undelivered` are the pair that matter: both are failures and
// they mean opposite things — nothing here can be answered any more, versus
// the harness did not take this one and a second tap will try again.
test('a stale answer takes the buttons away', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'stale' } }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-status]')!.textContent).toBe('Nothing left to answer here.');
});

test('an undelivered answer keeps the buttons and says to try again', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'undelivered' } }));
  const allow = row.querySelector('[data-approve]') as HTMLButtonElement;
  expect(allow.disabled).toBe(false);
  expect(row.querySelector('[data-approval-status]')!.textContent).toMatch(/again/i);
  allow.click();
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r1', { decision: 'allow' });
});

test('a busy answer keeps the buttons and says to try again', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'busy' } }));
  expect((row.querySelector('[data-approve]') as HTMLButtonElement).disabled).toBe(false);
  expect(row.querySelector('[data-approval-status]')!.textContent).toMatch(/again/i);
});

// A payload signed for another action is answered with nothing at all, so
// silence is a real outcome of tapping one of these buttons.
test('a server that never answered says so and leaves the buttons', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'unacknowledged' } }));
  expect((row.querySelector('[data-approve]') as HTMLButtonElement).disabled).toBe(false);
  expect(row.querySelector('[data-approval-status]')!.textContent)
    .toBe('No answer — it may not have been decided. Tapping again is safe.');
});

test('a decision the server carried out retires the buttons', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'resolved' } }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-status]')!.textContent).toBe('Already answered.');
});

// ---------- the outcome, once it is recorded ----------

const resolved = (over: Partial<ApprovalResolvedItem> = {}): ApprovalResolvedItem =>
  ({ kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', ...over });

test('a resolved request reads as what happened to it, with the reply it carried', () => {
  const row = approvalResolvedRow(resolved({ reply: 'Spaces' }), 0, false);
  expect(row.getAttribute('data-approval-resolved')).toBe('r1');
  expect(row.textContent).toContain('answered');
  expect(row.textContent).toContain('Spaces');
});

// The promise the operator was given directly above the box they typed into
// said the tunnel would not write the answer down. It did not — and the row
// then said nothing about why, so the only confirmation available was an
// absence to interpret, byte-identical to an answer of no words.
//
// The sentence claims the trace and nothing else. The harness was told the
// answer; whether it echoes it back into its own output is unmeasured on every
// version, so nothing here says the words went nowhere.
test('an answer kept out of the trace says so, and reads differently from one of no words', () => {
  const withheld = approvalResolvedRow(resolved({ answerWithheld: true }), 0, false);
  const silent = approvalResolvedRow(resolved(), 0, false);
  expect(withheld.textContent).toContain('answer not saved');
  expect(withheld.getAttribute('data-answer-withheld')).toBe('');
  expect(withheld.textContent).not.toBe(silent.textContent);
  expect(silent.textContent).not.toContain('not saved');
  expect(silent.getAttribute('data-answer-withheld')).toBeNull();
});

// The note is beside the answer, not folded into it: it is about the card as a
// whole, and reading it as more of the answer to a question is the misfiling
// its own field exists to prevent.
test('a resolved answer shows the note the operator left beside it', () => {
  const row = approvalResolvedRow(
    resolved({ reply: 'Postgres', note: 'neither — use the existing one' }), 0, false);
  expect(row.querySelector('[data-resolved-note]')?.textContent)
    .toBe('note: neither — use the existing one');
  // Still the answer that the row says first.
  expect(row.querySelector('.tbubble')!.textContent).toBe('answered from the phone: Postgres');
});

// The shape the operator can now send: a note and nothing tapped. The row must
// still say a note is what arrived rather than leaving a bare outcome line.
test('a note sent with no answer beside it is still drawn', () => {
  const row = approvalResolvedRow(resolved({ reply: '', note: 'none of these' }), 0, false);
  expect(row.querySelector('[data-resolved-note]')?.textContent).toBe('note: none of these');
});

test('an answer with no note has no note line', () => {
  expect(approvalResolvedRow(resolved({ reply: 'Postgres' }), 0, false)
    .querySelector('[data-resolved-note]')).toBeNull();
});

test('says an expired request expired', () => {
  const row = approvalResolvedRow(resolved({ outcome: 'expired' }), 0, false);
  expect(row.textContent).toMatch(/expired/i);
  // Not a refusal: the operator was away, and the model is told so.
  expect(row.textContent).not.toMatch(/declined/i);
});

test('an allowed request says it was allowed', () => {
  expect(approvalResolvedRow(resolved({ outcome: 'allowed' }), 0, false).textContent)
    .toMatch(/allowed/i);
});

// ---------- the rule the operator thinks they saved ----------
//
// The harness offers "don't ask again" as an object the phone hands back
// untouched, and the control plane forwards only an offer byte-equal to one the
// harness actually made. Anything else becomes an allow with no rule attached —
// and `resolved_record` says the transcript "must show that it was not applied
// rather than leave the operator believing a rule was written". It said
// nothing, and the same question was then asked again next time with no
// explanation anywhere.
const allowed = (over: Partial<ApprovalResolvedItem> = {}): ApprovalResolvedItem =>
  resolved({ outcome: 'allowed', ...over });

test('an allow that offered a rule and saved none says so', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')?.textContent).toBe(
    'the rule was not saved',
  );
});

test('an allow that saved the rule says nothing about it', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: true }), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
  expect(row.textContent).not.toMatch(/rule/i);
});

// The card that offered nothing is the common case — both permission requests
// this project has seen from a real harness on a phone carried an empty
// `suggestions` list — and a plain Allow on one of those records
// `suggestion_applied: false` exactly as a dropped offer does. Saying "the rule
// was not saved" there would be a line on nearly every allowed card, naming a
// rule the operator never asked for; a signal that is always on is not one.
test('an allow on a card that offered no rule says nothing about rules', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, false);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
  expect(row.textContent).not.toMatch(/rule/i);
});

// A record from a server that does not send the field at all — every stored
// resolution written before this field existed — must not read as a failure.
test('an allow that says nothing about a rule has nothing said about it', () => {
  const row = approvalResolvedRow(allowed(), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
});

// The outcome is still the row's subject; the note about the rule is a
// footnote under it and must not displace it.
test('the outcome is still what the row says first', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, true);
  expect(row.textContent).toMatch(/allowed/i);
  expect(row.getAttribute('data-approval-outcome')).toBe('allowed');
});

test('a question that invites a typed answer offers one beside its options', () => {
  // The shape a real Codex request carries and Claude's AskUserQuestion
  // implies: options, and permission to say something else.
  const item = question(false);
  item.card = { ...item.card, questions: [{ ...(item.card as { questions: ApprovalQuestionView[] }).questions[0]!, isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).not.toBeNull();
  expect(row.querySelector('[data-answer]')).not.toBeNull();
  // and the options are still there to tap
  expect(row.querySelectorAll('[data-option]').length).toBe(3);
});

test('typed words on an options question reach the decision', () => {
  const item = question(false);
  item.card = { ...item.card, questions: [{ ...(item.card as { questions: ApprovalQuestionView[] }).questions[0]!, isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  type(row, '[data-answer-text="0"]', 'neither, keep whatever the file uses');
  (row.querySelector('[data-answer]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3',
    { decision: 'answer', reply: 'neither, keep whatever the file uses' });
});

test('tapping an option still answers on the tap', () => {
  // The field must not cost the common case its single tap.
  const item = question(false);
  item.card = { ...item.card, questions: [{ ...(item.card as { questions: ApprovalQuestionView[] }).questions[0]!, isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  (row.querySelector('[data-option="Tabs"]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Tabs' });
});

test('a card asking more than one thing offers no typed answer at all', () => {
  // One string comes back, and it cannot say which question a typed piece
  // belongs to — the control plane would file it under the first. Offering a
  // field here would invite an answer that silently goes to the wrong place.
  const item = question(false);
  const q0 = (item.card as { questions: ApprovalQuestionView[] }).questions[0]!;
  item.card = { ...item.card, questions: [{ ...q0, isOther: true }, { ...q0, header: 'Quotes', question: 'Single or double?', isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer-text="1"]')).toBeNull();
});

// ---------- putting a red line away ----------

// The operator's (a): one 44px × on every red and yellow message. Only the red
// outcome lines here; a grey "Sending…" or a green "Already answered." gets
// none.
test('a red outcome carries a ×; a grey or green one does not', () => {
  const at = (status: ApprovalStatus) =>
    approvalRow(permission(), 0, h, ctx({ status })).querySelector('[data-approval-status] [data-dismiss]');
  expect(at({ requestId: 'rx1', nonce: 'a', state: 'acknowledged', result: 'undelivered' })).not.toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'b', state: 'unacknowledged' })).not.toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'c', state: 'pending' })).toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'd', state: 'acknowledged', result: 'resolved' })).toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'e', state: 'acknowledged', result: 'stale' })).toBeNull();
});

// Keyed by the request and by this attempt at it: a redraw of the same failure
// stays away, and tapping again — a new nonce — shows its outcome again.
test('a dismissed outcome stays away for that attempt, and a new attempt shows again', () => {
  const status = { requestId: 'rx2', nonce: 'n1', state: 'acknowledged' as const, result: 'busy' };
  const row = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status }));
  (row.querySelector('[data-approval-status] [data-dismiss]') as HTMLElement).click();
  expect(row.querySelector('[data-approval-status]')).toBeNull();
  const again = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status }));
  expect(again.querySelector('[data-approval-status]')).toBeNull();
  // The buttons stay: putting the line away is not answering the card.
  expect(again.querySelector('[data-approve]')).not.toBeNull();
  const retried = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status: { ...status, nonce: 'n2' } }));
  expect(retried.querySelector('[data-approval-status]')?.textContent).toBe('Busy — still waiting. Try again.');
  // Another request's failure is its own line.
  const other = approvalRow(permission({ requestId: 'rx3' }), 0, h, ctx({ status: { ...status, requestId: 'rx3' } }));
  expect(other.querySelector('[data-approval-status]')).not.toBeNull();
});

// The write-grant outcomes, by the wording rule: no "the server" as the actor,
// and "No authority changed" kept wherever nothing changed.
test('write-grant outcomes say what happened without the server in them', () => {
  const said = (status: ApprovalStatus) => approvalStatusText(status, true);
  expect(said({ requestId: 'w', state: 'unacknowledged' })).toBe('No answer — not known whether this grant was accepted.');
  expect(said({ requestId: 'w', state: 'acknowledged', result: 'pending' }))
    .toBe('Accepted. The session is reconfiguring; the grant takes effect once it reconnects.');
  expect(said({ requestId: 'w', state: 'acknowledged', result: 'busy' })).toBe('Busy — no authority changed. Still waiting; try again.');
  expect(said({ requestId: 'w', state: 'acknowledged', result: 'invalid' })).toBe('Not accepted — no authority changed. Still waiting.');
  expect(said({ requestId: 'w', state: 'acknowledged', result: 'surprise' })).toBe('Failed (surprise). No authority changed.');
  for (const result of ['pending', 'declined', 'expired', 'stale', 'busy', 'invalid', 'surprise']) {
    expect(said({ requestId: 'w', state: 'acknowledged', result })).not.toMatch(/server/i);
  }
});
