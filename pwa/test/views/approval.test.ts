// @vitest-environment jsdom
// Approval tests must invoke controls and check their arguments: a present
// button can still call an unreachable handler or send the wrong decision.
// The harness suggestion must be returned unchanged so rule matching succeeds.
// Cards for ended sessions must not offer decisions for removed requests.
import { test, expect, vi, beforeEach } from 'vitest';
import { traceRow } from '../../src/views/session-parts.js';
import { approvalRow, approvalResolvedRow, approvalStatusText, ANSWER_WITHHELD, OUTCOMES, type ApprovalContext } from '../../src/views/approval.js';
import type { ApprovalItem, ApprovalResolvedItem } from '../../src/views/approval.js';
import type { ApprovalQuestionView } from '../../src/model/trace-rows.js';
import type { ApprovalStatus } from '../../src/views/types.js';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

// The state word distinguishes why a session cannot accept an answer.
// A boolean would lose the explanation displayed on the card.
const ctx = (over: Partial<ApprovalContext> = {}): ApprovalContext => ({
  modelId: 'tunel-abcd', stateWord: 'running', settled: null, ...over,
});

// Keep one suggestion object so the test detects reconstruction by identity.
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
    consequence: 'The resident unit will stop and restart with this exact path writable. Interrupted work must be reevaluated.',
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

// Option labels need not be unique across questions in `AskUserQuestion`.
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
    'The resident unit will stop and restart with this exact path writable. Interrupted work must be reevaluated.',
    'independent-resident unit', 'effective-r4', 'desired-r5',
    '/home/op/.ssh', '/home/op/.config/secrets', '/var/lib/tunel', '/run/tunel/adapter.sock',
    '/work/other', 'tunel',
  ]) expect(visible).toContain(fact);
  expect(visible).not.toMatch(/native work|remote resident|local mount benefit/i);
  expect(row.querySelector('[data-write-grant]')?.getAttribute('data-write-grant')).toBe('grant-op-1');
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
    ['declined', 'Declined. Nothing changed.'],
    ['expired', 'Expired. Nothing changed. The model was told you were away.'],
    ['stale', 'Nothing left to answer here. Nothing changed.'],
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
  expect(banner.textContent).toBe('Accepted. It takes effect after the restart.');
});

// The control plane forwards only a suggestion equal to a harness offer.
// Reconstruction that changes it would allow once without saving the rule.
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

// The target checker measures buttons, inputs, links, summaries,
// `[role=button]` and `[data-tap]`. Other elements escape its 44px check,
// so approval actions must use measured controls.
test('every control on the card is a real button', () => {
  const item = permission({ suggestions: [{ label: 'Always allow Bash', raw: offer }] });
  const row = approvalRow(item, 0, h, ctx());
  const controls = Array.from(row.querySelectorAll('[data-approve], [data-decline], [data-suggest], [data-option], [data-answer]'));
  expect(controls.length).toBeGreaterThan(0);
  expect(controls.map((c) => c.tagName)).toEqual(controls.map(() => 'BUTTON'));
});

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

test('answers a single-select question with the option that was tapped', () => {
  const row = approvalRow(question(false), 0, h, ctx());
  tap(row, '[data-option="Spaces"]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Spaces' });
});

test('answers a multi-select question only when Send is tapped, joining the labels', () => {
  const row = approvalRow(question(true), 0, h, ctx());
  tap(row, '[data-option="Tabs"]');
  tap(row, '[data-option="Either"]');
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

// The control plane refuses blank answers, leaves the request pending, and
// sends nothing to the model. Disable Send until a choice exists.
test('a multi-select Send does nothing until something is chosen', () => {
  const row = approvalRow(question(true), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// The server trims answers. Selecting a whitespace-only label enables Send,
// but the submit guard must prevent a request the server would refuse.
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
  expect(send.disabled).toBe(false);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// Rebuilding the tail discards choices stored only on its DOM nodes.
// Restore them from `data-option-key` values shaped as `questionIndex:label`
// so identical labels on different questions remain independent.
test('choices already made are restored onto a rebuilt card', () => {
  const row = approvalRow(question(true), 0, h, ctx({ chosen: new Set(['0:Spaces']) }));
  expect(row.querySelector('[data-option="Spaces"]')!.getAttribute('aria-pressed')).toBe('true');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Spaces' });
});

// Keys containing only labels would select both Yes buttons and submit
// an answer for a question the operator did not answer.
test('two questions offering the same labels are answered independently', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Yes"]');
  tap(row, '[data-option-key="1:No"]');

  expect(row.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(row.querySelector('[data-option-key="1:No"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(row.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  expect(row.querySelector('[data-option-key="0:No"]')!.getAttribute('aria-pressed')).toBe('false');

  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r4', { decision: 'answer', reply: 'Yes, No' });
});

test('a card of several questions waits for Send even where no question is multi-select', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Yes"]');
  expect(h.onApproval).not.toHaveBeenCalled();
});

test('a restored choice belongs to the question it was made under', () => {
  const row = approvalRow(twoQuestions(), 0, h, ctx({ chosen: new Set(['1:Yes']) }));
  expect(row.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(row.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r4', { decision: 'answer', reply: 'Yes' });
});

// A Codex `requestUserInput` may have no options. Without a text field,
// the operator cannot answer and the request expires as unanswered after
// `APPROVAL_EXPIRY` in `crates/tunel-cp/src/daemon/mod.rs`, telling the model
// the operator is away.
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

// Setting `.value` does not emit the `input` event the card listens for.
const type = (row: HTMLElement, sel: string, text: string): HTMLInputElement => {
  const field = row.querySelector(sel) as HTMLInputElement | null;
  if (!field) throw new Error(`no text field matching ${sel} on the card`);
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  return field;
};

// Check the reported missing-control failure as well as answer submission.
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

// Use a password field to hide a secret answer on a screen held in public.
test('a secret question is typed into a field that does not echo', () => {
  const row = approvalRow(openQuestion({ isSecret: true, question: 'Paste the deploy token' }), 0, h, ctx());
  const field = row.querySelector('[data-answer-text="0"]') as HTMLInputElement;
  expect(field.type).toBe('password');
  // The secrecy notice covers omission from the resolution record only.
  expect(row.querySelector('[data-answer-secret]')!.textContent)
    .toBe('Hidden, and not saved in the conversation.');
  type(row, '[data-answer-text="0"]', 'hunter2');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r6', { decision: 'answer', reply: 'hunter2' });
});

// Ordinary answers are saved in full, so their fields must not display
// the secret-answer notice.
test('an ordinary question echoes, and says nothing about secrecy', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx());
  expect((row.querySelector('[data-answer-text="0"]') as HTMLInputElement).type).toBe('text');
  expect(row.querySelector('[data-answer-secret]')).toBeNull();
});

// Whitespace-only replies are refused after server-side trimming and leave
// the request pending. Disable Send before such a request can be submitted.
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
  // Typed answers are trimmed, unlike option labels. A pasted trailing space
  // would otherwise change a token supplied as an answer.
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r6', { decision: 'answer', reply: 'main' });
});

test('a question that offers options draws no field and still answers on the tap', () => {
  const row = approvalRow(question(false), 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
  tap(row, '[data-option="Tabs"]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Tabs' });
});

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
  expect(h.onApproval).not.toHaveBeenCalled();
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r7', {
    decision: 'answer', reply: 'Yes, closes the advisory, no API change',
  });
});

test('a mixed card sends on the typed half alone', () => {
  const row = approvalRow(mixedCard(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, '[data-answer-text="1"]', 'nothing to add');
  expect(send.disabled).toBe(false);
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r7', { decision: 'answer', reply: 'nothing to add' });
});

// A joined reply cannot associate arbitrary text with a question.
// Place one note field below all questions, applying to the whole card rather than
// implying an association with an individual question.

// The `requestUserInput` schema permits up to three questions.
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
  // Place the card-level note after all questions to avoid implying it
  // belongs to one question.
  const blocks = Array.from(row.querySelectorAll('.approval-questions > *'));
  expect(blocks.indexOf(notes[0]!.closest('.approval-note')!))
    .toBe(blocks.length - 2); // Send follows the note.
  // The note has no question-position key because it applies to the whole card.
  expect(row.querySelectorAll('input[data-answer-text]')).toHaveLength(0);
});

test('a card asking one question is left as it was, with no card-level box', () => {
  // A single question already has its own text field when needed.
  // A second field would offer two places for the same answer.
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

// The control plane splits replies at `", "` and matches option labels.
// Joining this note into the reply would select SQLite despite the
// operator choosing Postgres.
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
  // The shim prefixes notes with a sentence for the model. An empty note
  // would falsely imply the operator commented on the card.
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  tap(row, '[data-option-key="0:Postgres"]');
  type(row, 'input[data-answer-note]', '   ');
  tap(row, '[data-answer]');
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', reply: 'Postgres',
  });
});

// Secret answers are omitted from the trace, but card-level notes are saved.
// Explain that difference beside the note field before the operator types.
test('a card with a secret question says the note is written down', () => {
  const row = approvalRow(threeQuestions({ secretAt: 1 }), 0, h, ctx());
  const said = row.querySelector('[data-note-written]');
  expect(said?.textContent).toBe('Saved in the conversation, unlike the answer above.');
  expect(said!.closest('.approval-note')).not.toBeNull();
});

// Ordinary answers are saved too. A notice on only their note field
// could imply that the answers are excluded from the trace.
test('a card with no secret question says nothing about where the note goes', () => {
  expect(approvalRow(threeQuestions(), 0, h, ctx()).querySelector('[data-note-written]'))
    .toBeNull();
});

// A note must allow the operator to reject all offered choices without
// sending an option they did not intend to select.
test('a note alone makes the card answerable', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, 'input[data-answer-note]', 'none of these, please ask again');
  expect(send.disabled).toBe(false);
  send.click();
  // Omit `reply` when no answer was selected. The control plane, deny message
  // and Codex response distinguish its absence from an empty answer.
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r8', {
    decision: 'answer', note: 'none of these, please ask again',
  });
});

// An empty card is refused without resolving the request or notifying
// the model. A note alone is valid, but Send must reject a wholly empty card.
test('a card with nothing in it at all is still not answerable', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(true);
  type(row, 'input[data-answer-note]', '   ');
  expect(send.disabled, 'spaces are not a note').toBe(true);
  send.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// Disabling Send again after the final choice is removed prevents
// an empty request that the server would refuse.
test('Send goes back to refused when the last thing on the card is taken away', () => {
  const row = approvalRow(threeQuestions(), 0, h, ctx());
  const send = row.querySelector('[data-answer]') as HTMLButtonElement;
  tap(row, '[data-option-key="0:Postgres"]');
  expect(send.disabled).toBe(false);
  tap(row, '[data-option-key="0:Postgres"]');
  expect(send.disabled).toBe(true);
});

// Ending a resident removes its pending questions without writing resolution
// records. Close their controls locally to avoid offering removed requests.
test('a card whose session is not running offers nothing to tap', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-decline]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Resident ended. Nothing left to answer.');
});

test('a question card on a session that is not running offers no options', () => {
  const row = approvalRow(question(false), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-option="Spaces"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
});

// Remove text fields too when the session ends: the control plane no
// longer has the request to receive their contents.
test('a question with no options offers no field once the session has ended', () => {
  const row = approvalRow(openQuestion(), 0, h, ctx({ stateWord: 'stopped' }));
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Resident ended. Nothing left to answer.');
});

// An `unreachable` resident retains pending requests until its exit is
// confirmed. Without a connected shim, resolving a decision would not
// release the harness waiting for it. Hide the controls while explaining
// that Stop cancels the still-open question.
test('an unreachable session says the question is still open, not that it is gone', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'unreachable' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  const said = row.querySelector('[data-approval-closed]')!.textContent!;
  expect(said).toBe('Lost contact. Stop it to cancel this question.');
  expect(said).not.toMatch(/ended/i);
});

test('a handing-off session says the decision would not reach it', () => {
  const row = approvalRow(permission(), 0, h, ctx({ stateWord: 'handing-off' }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-closed]')!.textContent).toBe('Handed off. Can’t be answered from here.');
});

// Name unknown states without inferring whether their questions remain open.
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

test('a decision in flight cannot be sent a second time', () => {
  const row = approvalRow(permission(), 0, h, ctx({ status: { requestId: 'r1', state: 'pending' } }));
  const allow = row.querySelector('[data-approve]') as HTMLButtonElement;
  expect(allow.disabled).toBe(true);
  allow.click();
  expect(h.onApproval).not.toHaveBeenCalled();
});

// A `stale` result closes the controls because no request remains.
// An `undelivered` result permits retry because the harness did not receive it.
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

// A payload signed for another action receives no reply, so silence
// is a possible result of submitting a decision.
test('a server that never answered says so and leaves the buttons', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'unacknowledged' } }));
  expect((row.querySelector('[data-approve]') as HTMLButtonElement).disabled).toBe(false);
  expect(row.querySelector('[data-approval-status]')!.textContent)
    .toBe('No answer. It may not have been decided. Tapping again is safe.');
});

test('a decision the server carried out retires the buttons', () => {
  const row = approvalRow(permission(), 0, h,
    ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'resolved' } }));
  expect(row.querySelector('[data-approve]')).toBeNull();
  expect(row.querySelector('[data-approval-status]')!.textContent).toBe('Already answered.');
});

const resolved = (over: Partial<ApprovalResolvedItem> = {}): ApprovalResolvedItem =>
  ({ kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', ...over });

test('a resolved request reads as what happened to it, with the reply it carried', () => {
  const row = approvalResolvedRow(resolved({ reply: 'Spaces' }), 0, false);
  expect(row.getAttribute('data-approval-resolved')).toBe('r1');
  expect(row.textContent).toContain('Answered.');
  expect(row.textContent).toContain('Spaces');
});

// Mutation: draw the outcome beside the card
// too, or join the withheld note with the old dash.
test('a footnote without its card leads with the outcome, and beside the card carries only the rest', () => {
  const bubble = (row: HTMLElement) => row.querySelector('.tbubble')!.textContent;
  expect(bubble(approvalResolvedRow(resolved({ reply: 'Spaces' }), 0, false, false)))
    .toBe(`${OUTCOMES.answered} Spaces`);
  expect(bubble(approvalResolvedRow(resolved({ answerWithheld: true }), 0, false, false)))
    .toBe(`${OUTCOMES.answered} ${ANSWER_WITHHELD}`);
  expect(bubble(approvalResolvedRow(resolved({ reply: 'Spaces' }), 0, false, true))).toBe('Spaces');
  expect(bubble(approvalResolvedRow(resolved({ answerWithheld: true }), 0, false, true))).toBe(ANSWER_WITHHELD);
  expect(bubble(approvalResolvedRow(resolved({ outcome: 'declined' }), 0, false, false))).toBe(OUTCOMES.declined);
});

// Explain that the answer was withheld so omission cannot be mistaken
// for an empty reply. The guarantee covers the resolution record only:
// the harness receives the answer and may include it in later output.
// Whether the harness echoes the answer into its own output has not been
// measured on any harness version.
test('an answer kept out of the trace says so, and reads differently from one of no words', () => {
  const withheld = approvalResolvedRow(resolved({ answerWithheld: true }), 0, false);
  const silent = approvalResolvedRow(resolved(), 0, false);
  expect(withheld.textContent).toContain('Answer not saved.');
  expect(withheld.getAttribute('data-answer-withheld')).toBe('');
  expect(withheld.textContent).not.toBe(silent.textContent);
  expect(silent.textContent).not.toContain('not saved');
  expect(silent.getAttribute('data-answer-withheld')).toBeNull();
});

// Keep the card-level note separate from the question's reply so
// it cannot be interpreted as another part of that answer.
test('a resolved answer shows the note the operator left beside it', () => {
  const row = approvalResolvedRow(
    resolved({ reply: 'Postgres', note: 'neither — use the existing one' }), 0, false);
  expect(row.querySelector('[data-resolved-note]')?.textContent)
    .toBe('Note: neither — use the existing one');
  expect(row.querySelector('.tbubble')!.textContent).toBe('Answered. Postgres');
});

test('a note sent with no answer beside it is still drawn', () => {
  const row = approvalResolvedRow(resolved({ reply: '', note: 'none of these' }), 0, false);
  expect(row.querySelector('[data-resolved-note]')?.textContent).toBe('Note: none of these');
});

test('an answer with no note has no note line', () => {
  expect(approvalResolvedRow(resolved({ reply: 'Postgres' }), 0, false)
    .querySelector('[data-resolved-note]')).toBeNull();
});

test('says an expired request expired', () => {
  const row = approvalResolvedRow(resolved({ outcome: 'expired' }), 0, false);
  expect(row.textContent).toMatch(/expired/i);
  // Expiry reports operator absence to the model, rather than a decline.
  expect(row.textContent).not.toMatch(/declined/i);
});

test('an allowed request says it was allowed', () => {
  expect(approvalResolvedRow(resolved({ outcome: 'allowed' }), 0, false).textContent)
    .toMatch(/allowed/i);
});

// The control plane forwards only suggestions equal to harness offers.
// If an offer is dropped, the resolution must say its rule was not saved
// so the operator does not expect future requests to be allowed automatically.
const allowed = (over: Partial<ApprovalResolvedItem> = {}): ApprovalResolvedItem =>
  resolved({ outcome: 'allowed', ...over });

test('an allow that offered a rule and saved none says so', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')?.textContent).toBe(
    'Rule not saved.',
  );
  const note = row.querySelector('[data-suggestion-applied]') as HTMLElement;
  expect(note.classList.contains('chat-record')).toBe(true);
  expect(note.querySelector('svg, [data-dismiss]')).toBeNull();
});

test('an allow that saved the rule says nothing about it', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: true }), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
  expect(row.textContent).not.toMatch(/rule/i);
});

// A card with no offer also records `suggestion_applied: false`.
// Both permission requests observed from a real harness on a phone had
// empty suggestion lists. Warn only when an offer existed, or ordinary
// Allow decisions would imply the operator tried to save a rule.
test('an allow on a card that offered no rule says nothing about rules', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, false);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
  expect(row.textContent).not.toMatch(/rule/i);
});

// Older stored resolutions omit the suggestion field. Its absence
// is not evidence that a rule failed to save.
test('an allow that says nothing about a rule has nothing said about it', () => {
  const row = approvalResolvedRow(allowed(), 0, true);
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
});

// The rule notice must remain subordinate to the decision outcome.
test('the outcome is still what the row says first', () => {
  const row = approvalResolvedRow(allowed({ suggestionApplied: false }), 0, true);
  expect(row.textContent).toMatch(/allowed/i);
  expect(row.getAttribute('data-approval-outcome')).toBe('allowed');
});

test('a question that invites a typed answer offers one beside its options', () => {
  // Codex requests and Claude's `AskUserQuestion` can offer both options
  // and a free-text alternative.
  const item = question(false);
  item.card = { ...item.card, questions: [{ ...(item.card as { questions: ApprovalQuestionView[] }).questions[0]!, isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).not.toBeNull();
  expect(row.querySelector('[data-answer]')).not.toBeNull();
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
  const item = question(false);
  item.card = { ...item.card, questions: [{ ...(item.card as { questions: ApprovalQuestionView[] }).questions[0]!, isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  (row.querySelector('[data-option="Tabs"]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('tunel-abcd', 'r3', { decision: 'answer', reply: 'Tabs' });
});

test('a card asking more than one thing offers no typed answer at all', () => {
  // The joined reply cannot identify which question owns arbitrary text.
  // The control plane would assign it to the first question, so per-question
  // text fields here would silently misattribute an answer.
  const item = question(false);
  const q0 = (item.card as { questions: ApprovalQuestionView[] }).questions[0]!;
  item.card = { ...item.card, questions: [{ ...q0, isOther: true }, { ...q0, header: 'Quotes', question: 'Single or double?', isOther: true }] } as typeof item.card;
  const row = approvalRow(item, 0, h, ctx());
  expect(row.querySelector('[data-answer-text="0"]')).toBeNull();
  expect(row.querySelector('[data-answer-text="1"]')).toBeNull();
});

// Red outcomes need the common 44px dismiss control.
test('a red outcome carries a ×; a grey or green one does not', () => {
  const at = (status: ApprovalStatus) =>
    approvalRow(permission(), 0, h, ctx({ status })).querySelector('[data-approval-status] [data-dismiss]');
  expect(at({ requestId: 'rx1', nonce: 'a', state: 'acknowledged', result: 'undelivered' })).not.toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'b', state: 'unacknowledged' })).not.toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'c', state: 'pending' })).toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'd', state: 'acknowledged', result: 'resolved' })).toBeNull();
  expect(at({ requestId: 'rx1', nonce: 'e', state: 'acknowledged', result: 'stale' })).toBeNull();
});

// Dismissal is keyed by request and nonce so a redraw stays hidden
// while a new attempt can display its own outcome.
test('a dismissed outcome stays away for that attempt, and a new attempt shows again', () => {
  const status = { requestId: 'rx2', nonce: 'n1', state: 'acknowledged' as const, result: 'busy' };
  const row = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status }));
  (row.querySelector('[data-approval-status] [data-dismiss]') as HTMLElement).click();
  expect(row.querySelector('[data-approval-status]')).toBeNull();
  const again = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status }));
  expect(again.querySelector('[data-approval-status]')).toBeNull();
  expect(again.querySelector('[data-approve]')).not.toBeNull();
  const retried = approvalRow(permission({ requestId: 'rx2' }), 0, h, ctx({ status: { ...status, nonce: 'n2' } }));
  expect(retried.querySelector('[data-approval-status]')?.textContent).toBe('Busy. Still waiting. Try again.');
  const other = approvalRow(permission({ requestId: 'rx3' }), 0, h, ctx({ status: { ...status, requestId: 'rx3' } }));
  expect(other.querySelector('[data-approval-status]')).not.toBeNull();
});

// Write access statuses must state whether anything changed and avoid
// naming the server as the actor in on-screen wording.
test('a write access status reads in the operator\'s words', () => {
  const said = (status: ApprovalStatus) => approvalStatusText(status, true);
  const ack = (result: string) => said({ requestId: 'w', state: 'acknowledged', result });
  expect(said({ requestId: 'w', state: 'pending' })).toBe('Sending your decision…');
  expect(said({ requestId: 'w', state: 'unacknowledged' })).toBe('No answer. Not known whether write access was given.');
  expect(ack('pending')).toBe('Accepted. It takes effect after the restart.');
  expect(ack('declined')).toBe('Declined. Nothing changed.');
  expect(ack('expired')).toBe('Expired. Nothing changed. The model was told you were away.');
  expect(ack('stale')).toBe('Nothing left to answer here. Nothing changed.');
  expect(ack('busy')).toBe('Busy. Nothing changed. Try again.');
  expect(ack('invalid')).toBe('Not accepted. Nothing changed. Still waiting.');
  expect(ack('surprise')).toBe('Failed. Nothing changed.');
  expect(said({ requestId: 'w', state: 'acknowledged' })).toBe('Failed. Nothing changed.');
  for (const result of ['pending', 'declined', 'expired', 'stale', 'busy', 'invalid', 'surprise']) {
    expect(ack(result)).not.toMatch(/server/i);
  }
});

test('the asking reason is said in words for the two known reasons, unchanged for others', () => {
  const reasonOf = (item: ApprovalItem) =>
    [...approvalRow(item, 0, h, ctx()).querySelectorAll('.eyebrow')]
      .map((e) => e.textContent).find((t) => /asked|resident|rule|harness/i.test(t ?? ''));
  expect(reasonOf(writeGrant())).toBe('The resident asked for this.');
  expect(reasonOf(permission({ reason: 'rule' }))).toBe('Asked because a rule requires it.');
  expect(reasonOf(permission({ reason: 'harness-label' }))).toBe('asked because: harness-label');
});

test('the write access card is headed Write access request', () => {
  const row = approvalRow(writeGrant(), 0, h, ctx());
  expect(row.querySelector('[data-write-grant] .approval-ask')?.textContent).toBe('Write access request');
});

// Owner and revisions are for the resident, not the decision: they sit
// behind a ▸ on the heading, which starts closed.
// Mutation: draw the three facts as rows again, with no ▸ on the heading.
test('the write access card keeps owner and revisions behind a ▸', () => {
  const row = approvalRow(writeGrant(), 0, h, ctx());
  const d = row.querySelector('[data-write-grant] > details.unfold') as HTMLDetailsElement;
  expect(d).not.toBeNull();
  expect(d.open).toBe(false);
  expect(d.getAttribute('data-unfold')).toBe('grant-card:grant-request-1');
  expect(d.querySelector('summary .approval-ask')!.textContent).toBe('Write access request');
  expect(d.querySelector('[data-unfold-text]')!.textContent).toBe([
    'The write access request names its owner and revisions.',
    '',
    'owner: resident-1 · independent-resident unit',
    'current revision: effective-r4',
    'requested revision: desired-r5',
  ].join('\n'));
  const outside = Array.from(row.querySelectorAll('[data-write-grant] .eyebrow')).map((e) => e.textContent);
  expect(outside).not.toContain('Execution owner');
  expect(outside).not.toContain('Current effective revision');
  expect(outside).not.toContain('Requested revision');
  expect(outside).toEqual(expect.arrayContaining(['Requested root', 'Reason', 'Consequence']));
});

// Mutation: draw the status sentence alone for every result.
test('an unknown card result keeps its word behind the ▸', () => {
  const status = (result?: string): ApprovalStatus => ({ requestId: 'grant-request-1', nonce: `n-${result}`, state: 'acknowledged', ...(result ? { result } : {}) });
  const banner = approvalRow(writeGrant(), 0, h, ctx({ status: status('surprise') }))
    .querySelector('[data-approval-status]') as HTMLElement;
  const d = banner.querySelector('.s-main > details.unfold') as HTMLDetailsElement;
  expect(d).not.toBeNull();
  expect(d.open).toBe(false);
  expect(d.getAttribute('data-unfold')).toBe('grant-status:grant-request-1:surprise');
  expect(d.querySelector('summary')!.textContent).toBe('Failed. Nothing changed.');
  expect(d.querySelector('[data-unfold-text]')!.textContent)
    .toBe('The write access answer came back with this result.\n\nresult: surprise');
  expect(banner.lastElementChild!.hasAttribute('data-dismiss')).toBe(true);
  for (const known of ['declined', 'busy', 'invalid', undefined]) {
    const plain = approvalRow(writeGrant(), 0, h, ctx({ status: status(known) }))
      .querySelector('[data-approval-status]') as HTMLElement;
    expect(plain.querySelector('details'), `${known}`).toBeNull();
  }
  const other = approvalRow(permission(), 0, h, ctx({ status: { requestId: 'r1', state: 'acknowledged', result: 'surprise' } }))
    .querySelector('[data-approval-status]') as HTMLElement;
  expect(other.querySelector('details')).toBeNull();
});

test.each([
  ['busy', 'Busy. Nothing changed. Try again.'],
  ['invalid', 'Not accepted. Nothing changed. Still waiting.'],
] as const)('a %s write grant can still be declined', (result, message) => {
  const item = writeGrant();
  const row = approvalRow(item, 0, h, ctx({
    status: { requestId: item.requestId, state: 'acknowledged', result },
  }));
  expect(row.textContent).toContain(message);
  expect(row.querySelector<HTMLButtonElement>('[data-approve]')?.disabled).toBe(false);
  tap(row, '[data-decline]');
  expect(h.onApproval).toHaveBeenCalledWith(
    'tunel-abcd', item.requestId, { decision: 'decline' }, 'write_grant',
  );
});

test('a stale answer cannot close a new offer for the same operation', () => {
  const first = writeGrant();
  const status: ApprovalStatus = { requestId: first.requestId, state: 'acknowledged', result: 'stale' };
  const render = (requestId: string) => traceRow({ ...first, requestId }, 0, {
    h, modelId: 'tunel-abcd', stateWord: 'running', settled: new Map(), offeredRule: new Set(),
    approvals: new Map([[first.requestId, status]]), chosen: new Map(),
    display: { formatMessages: true, thinkingAnimation: true },
  });
  expect(render(first.requestId).querySelector('[data-approve]')).toBeNull();
  const fresh = render('grant-request-2');
  tap(fresh, '[data-approve]');
  expect(h.onApproval).toHaveBeenCalledWith(
    'tunel-abcd', 'grant-request-2', { decision: 'allow' }, 'write_grant',
  );
});
