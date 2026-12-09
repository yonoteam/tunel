// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { renderForgetConfirmation, forgetStatusText, forgetBannerClass, forgetBannerIcon } from '../../src/views/list.js';
import { renderLanding } from '../helpers/landing.js';
import type { ListView, ModelRow } from '../../src/views/types.js';

const NOW = 1_700_000_000_000;
const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

const listView = (over: Partial<ListView> = {}): ListView =>
  ({ editing: false, confirming: null, notify: new Set(), ...over });
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

test('the_confirmation_names_the_finished_count', () => {
  const sheet = renderForgetConfirmation(rows[1]!, h as never, undefined, 158);
  expect(sheet.querySelector('[data-finished-removal-count]')?.textContent)
    .toBe('This also removes 158 finished sub-agents.');
});

// Mutation: drop the singular branch in views/list.ts; one sub-agent keeps the plural noun.
test('the confirmation counts one finished sub-agent in the singular', () => {
  const text = (n: number) => renderForgetConfirmation(rows[1]!, h as never, undefined, n)
    .querySelector('[data-finished-removal-count]')!.textContent!;
  expect(text(1)).toBe(text(158).replace('158', '1').replace('sub-agents', 'sub-agent'));
});

const rows: ModelRow[] = [
  { id: 'tunel-2f3a', state: 'running', last_activity: NOW - 8_000,
    dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 3_600_000,
    harness: 'claude-code' },
  { id: 'dotfiles-b70a', state: 'stopped', last_activity: NOW - 7_200_000,
    dir: '/home/op/dotfiles', created_at: NOW - 9_000_000,
    harness: 'claude-code' },
  { id: 'scratch-0e22', state: 'stopped', last_activity: NOW - 259_200_000,
    dir: '/home/op/Programs/scratch', created_at: NOW - 259_200_000,
    reason: 'the harness exited before its first record',
    harness: 'claude-code' },
];

const resident = (root: HTMLElement, id: string) =>
  root.querySelector(`[data-resident="${id}"]`) as HTMLElement;

test('a resident that failed to start explains itself instead of reading as a bare stop', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW);
  expect(root.querySelector('[data-resident-reason="scratch-0e22"]')).not.toBeNull();
  // Check the negative case so an unconditional reason line cannot pass.
  expect(root.querySelector('[data-resident-reason="dotfiles-b70a"]')).toBeNull();
});

test('marks a session that is waiting on the operator, and only that one', () => {
  const root = document.createElement('div');
  const waiting: ModelRow[] = [
    { id: 'tunel-abcd', state: 'running', last_activity: NOW, pending_approvals: 1,
      harness: 'claude-code' },
    { id: 'tunel-efgh', state: 'running', last_activity: NOW, harness: 'claude-code' },
  ];
  renderLanding(root, waiting, 'live', h, undefined, undefined, NOW);
  expect(resident(root, 'tunel-abcd').textContent).toContain('Waiting for you');
  // Check the negative case so an unconditional waiting badge cannot pass.
  expect(resident(root, 'tunel-efgh').textContent).not.toContain('Waiting for you');
});

test('tapping a resident opens it', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW);
  (root.querySelector('[data-resident-open="tunel-2f3a"]') as HTMLElement).click();
  expect(h.onOpenModel).toHaveBeenCalledWith('tunel-2f3a');
});

test('New resident is a labelled control that fires the handler', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW);
  const btn = root.querySelector('[data-new-resident]') as HTMLButtonElement;
  expect(btn.getAttribute('aria-label')).toBe('New resident');
  btn.click();
  expect(h.onOpenBrowser).toHaveBeenCalled();
});

test('the empty state offers the one action', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', h, undefined, undefined, NOW);
  expect(root.querySelector('.workspace-empty')).not.toBeNull();
  expect(root.querySelector('[data-resident]')).toBeNull();
  (root.querySelector('[data-new-resident]') as HTMLElement).click();
  expect(h.onOpenBrowser).toHaveBeenCalled();
});

test('a lost link is shown as lost, and blocks what needs it', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'kill switch may be down', h, undefined, undefined, NOW);
  expect(root.querySelector('[data-link-state].is-lost')).toBeTruthy();
  expect((root.querySelector('[data-new-resident]') as HTMLButtonElement).disabled).toBe(true);
});

// The sheet is drawn by the resident's own screen. The landing selects
// residents through bulk removal (see workspaces.test.ts).
test('the confirmation says what is deleted and what remains, under the name, with no question or path', () => {
  const sheet = renderForgetConfirmation(rows[1]!, h as never).querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet).toBeTruthy();
  const text = sheet.textContent ?? '';
  expect(text).toMatch(/conversation is deleted/);
  expect(text).toMatch(/files will remain/);
  expect(text).not.toContain('?');
  expect(text).not.toContain('/home/op/dotfiles');

  (sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).click();
  expect(h.onForget).toHaveBeenCalledWith('dotfiles-b70a');
});

test('the confirmation and the outcome copy name the selected resident, not its shared directory', () => {
  const selected = { ...rows[1]!, name: 'Build inspector' } as ModelRow;
  const wrap = renderForgetConfirmation(selected, h as never);
  expect(wrap.querySelector('[data-confirm-forget] h3')?.textContent).toBe('Build inspector');

  const root = document.createElement('div');
  renderLanding(root, [selected], 'live', h, undefined, undefined, NOW,
    listView({ confirming: null,
      forget: { modelId: selected.id, state: 'acknowledged', result: 'forgotten' } }));
  expect(root.querySelector('[data-forget-notice]')?.textContent)
    .toBe('Removed Build inspector. Its folder is untouched.');
});

test('the confirmation can be backed out of without removing anything', () => {
  const wrap = renderForgetConfirmation(rows[1]!, h as never);
  (wrap.querySelector('[data-confirm-no]') as HTMLElement).click();
  expect(h.onConfirmForget).toHaveBeenCalledWith(null);
  expect(h.onForget).not.toHaveBeenCalled();
});

test('a removal in flight refuses a second tap while still offering a way out', () => {
  const sheet = renderForgetConfirmation(rows[1]!, h as never,
    { modelId: 'dotfiles-b70a', state: 'pending' }).querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet.querySelector('[data-forget-status="pending"]')).toBeTruthy();
  // Disable duplicate signed removal requests while the first may
  // already have removed the session.
  expect((sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(true);
  // Allow leaving the sheet during `Conn.stopAckTimeoutMs`, which also
  // bounds removal acknowledgement in `conn.ts`.
  expect((sheet.querySelector('[data-confirm-no]') as HTMLButtonElement).disabled).toBe(false);
});

test('a refused removal is explained where the user is looking, not swallowed', () => {
  const sheet = renderForgetConfirmation(rows[0]!, h as never,
    { modelId: 'tunel-2f3a', state: 'acknowledged', result: 'running' }).querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet.querySelector('[data-forget-result="running"]')).toBeTruthy();
  // Allow retry after the operator has addressed the refusal.
  expect((sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(false);
});

test('each outcome the server can send is put into words of its own', () => {
  const say = (result: string) => {
    const root = document.createElement('div');
    renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result },
    }));
    return (root.querySelector('[data-forget-notice]') as HTMLElement).textContent ?? '';
  };
  expect(say('forgotten')).toContain('Removed');
  // The `busy` outcome means no control-plane worker was available,
  // so no removal was attempted. Distinguish it from a failed attempt.
  expect(say('busy')).toBe('Nothing removed. Busy. Try again.');
  expect(say('failed')).toBe('Couldn’t remove it. Try again.');
  expect(say('not-found')).toBe('Not found. Nothing to remove.');
  // Show unknown outcome words for compatibility with newer servers.
  expect(say('some-new-word')).toBe('Failed (some-new-word).');
});

// The `in-use` refusal identifies a terminal naming this session.
// The `maybe-in-use` refusal finds only an untargeted `codex resume`
// in the resident's folder, which may hold this session, another or none.
// Render through the list to check routing as well as wording.
test('a hedged terminal refusal does not claim the terminal has this session', () => {
  const say = (result: string) => {
    const root = document.createElement('div');
    renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result },
    }));
    return (root.querySelector('[data-forget-notice]') as HTMLElement).textContent ?? '';
  };
  expect(say('in-use')).toContain('A terminal still has this resident open.');
  const hedged = say('maybe-in-use');
  // An unknown outcome already has a fallback. Confirm this refusal
  // uses a dedicated sentence rather than that fallback.
  expect(hedged).not.toBe(forgetFallbackFor('maybe-in-use'));
  expect(hedged).not.toBe(say('in-use'));
  // Do not claim more than the process check established.
  expect(hedged).toMatch(/\bmay\b/);
  expect(hedged).not.toMatch(/still has this resident/i);
  expect(hedged).toContain('Close it');
});

// Derive fallback wording from an unrecognized outcome to avoid copying
// text that can change. Substring checks would reject valid sentences
// containing running for distinct removal and pick-up outcomes.
const forgetFallbackFor = (result: string): string =>
  forgetStatusText({ modelId: 'm1', state: 'acknowledged', result: ' x' }, 'alpha').replace(' x', result);

test('every removal outcome the server can send has a sentence of its own', () => {
  const outcomes = ['forgotten', 'not-found', 'running', 'starting',
    'handing-off', 'in-use', 'maybe-in-use', 'unreachable', 'busy', 'failed'];
  const said = new Set<string>();
  for (const result of outcomes) {
    const text = forgetStatusText({ modelId: 'm1', state: 'acknowledged', result }, 'alpha');
    expect(text, result).not.toBe(forgetFallbackFor(result));
    expect(said.has(text), `${result} repeats another outcome's sentence`).toBe(false);
    said.add(text);
  }
});

// On-screen wording must explain the outcome and next action
// without internal implementation vocabulary.
test('no removal sentence talks about the server or its records', () => {
  const asks: Parameters<typeof forgetStatusText>[0][] = [
    { modelId: 'm1', state: 'pending' },
    { modelId: 'm1', state: 'unacknowledged' },
    ...['forgotten', 'not-found', 'running', 'starting', 'handing-off', 'attached', 'in-use',
      'maybe-in-use', 'unreachable', 'busy', 'failed', 'some-new-word']
      .map((result) => ({ modelId: 'm1', state: 'acknowledged' as const, result })),
    { modelId: 'm1', state: 'acknowledged', result: 'not-found', repeat: true },
  ];
  for (const f of asks) {
    const text = forgetStatusText(f, 'alpha');
    expect(text, `${f.state} ${f.result ?? ''}`)
      .not.toMatch(/server|control plane|resident record|trace|acknowledged/i);
  }
});

// A Handed off row has no Stop action. Its refusal must not instruct
// the operator to stop a running session.
test('never tells the operator to stop a session that is not running', () => {
  for (const result of ['handing-off', 'in-use', 'maybe-in-use', 'unreachable']) {
    expect(forgetStatusText({ modelId: 'm1', state: 'acknowledged', result }, 'alpha')).not.toMatch(/still running/i);
  }
});

// Definitive refusals need halt styling, unlike `busy`. Compare refusal
// icons both with `failed` and against `busy`: matching only `failed`
// would pass if both branches accidentally used the same icon.
test('every definite refusal reads as a halt, not a wait', () => {
  const waitIcon = forgetBannerIcon({ modelId: 'm1', state: 'acknowledged', result: 'busy' }).innerHTML;
  for (const result of ['running', 'starting', 'handing-off', 'in-use', 'maybe-in-use',
    'unreachable', 'failed']) {
    expect(forgetBannerClass({ modelId: 'm1', state: 'acknowledged', result }), result).toBe('is-halt');
    const icon = forgetBannerIcon({ modelId: 'm1', state: 'acknowledged', result }).innerHTML;
    expect(icon, result)
      .toBe(forgetBannerIcon({ modelId: 'm1', state: 'acknowledged', result: 'failed' }).innerHTML);
    expect(icon, result).not.toBe(waitIcon);
  }
});

test('a not-found answering a second ask reads as gone, not as a refusal', () => {
  const shown = (repeat: boolean) => {
    const root = document.createElement('div');
    renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result: 'not-found', repeat },
    }));
    return root.querySelector('[data-forget-notice]') as HTMLElement;
  };
  // The first request has no earlier successful removal to account for.
  expect(shown(false).textContent).toContain('Not found');
  expect(shown(false).className).not.toContain('is-ok');
  // A repeated not-found may mean the earlier request removed the row.
  // Describe it as already gone rather than imply removal was refused.
  expect(shown(true).textContent).toContain('Already gone');
  expect(shown(true).textContent).not.toContain('nothing to remove');
  expect(shown(true).className).toContain('is-ok');
});

test('an outcome that arrives after its sheet closed lands on the list instead', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({
    forget: { modelId: 'dotfiles-b70a', state: 'unacknowledged' },
  }));
  const notice = root.querySelector('[data-forget-notice]') as HTMLElement;
  expect(notice).toBeTruthy();
  expect(notice.getAttribute('role')).toBe('status');
  expect(notice.textContent).toBe('No answer. Check the list.');
});

test('the landing does not narrate an outcome the open sheet is already showing', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({
    editing: true, confirming: 'dotfiles-b70a',
    forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result: 'failed' },
  }));
  expect(root.querySelector('[data-forget-notice]')).toBeNull();
});

test('the bell shows this session\'s own state and toggles it', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));

  const on = root.querySelector('[data-resident="tunel-2f3a"] [data-bell]') as HTMLButtonElement;
  const off = root.querySelector('[data-resident="dotfiles-b70a"] [data-bell]') as HTMLButtonElement;
  // Filled and outlined bells distinguish state without relying on color.
  expect(on.getAttribute('data-bell')).toBe('on');
  expect(off.getAttribute('data-bell')).toBe('off');
  expect(on.querySelector('svg')!.getAttribute('class')).toContain('is-filled');
  expect(off.querySelector('svg')!.getAttribute('class')).not.toContain('is-filled');
  expect(on.getAttribute('aria-pressed')).toBe('true');
  expect(off.getAttribute('aria-pressed')).toBe('false');
  // Rows without a resident name retain their directory-basename label.
  expect(on.getAttribute('aria-label')).toBe('Stop notifying me about tunel');
  expect(off.getAttribute('aria-label')).toBe('Notify me about dotfiles');

  off.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('dotfiles-b70a', true);
  on.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('tunel-2f3a', false);
});

// Default alerts off so every resident does not interrupt the phone
// without an explicit request.
test('a session nobody asked about has its bell off', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView());
  const bells = Array.from(root.querySelectorAll('[data-bell]'));
  expect(bells).toHaveLength(rows.length);
  expect(bells.map((b) => b.getAttribute('data-bell'))).toEqual(['off', 'off', 'off']);
});

// The server stores notification choices and the view displays its reply.
// Disable changes while disconnected because no request can be delivered.
test('the bell is withdrawn while the link is down', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'kill switch may be down', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  const bell = root.querySelector('[data-resident="tunel-2f3a"] [data-bell]') as HTMLButtonElement;
  expect(bell.disabled).toBe(true);
  // Retain the last reported state rather than falsely displaying off.
  expect(bell.getAttribute('data-bell')).toBe('on');
});

test('the permanent Enable notifications button is gone', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.textContent).not.toContain('Enable notifications');
});

// The bell reports server routing, not device subscription. Warn when
// the device cannot receive alerts so an enabled bell does not imply
// delivery that cannot occur.
test('a bell that cannot reach this phone says so, and says what to do', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']), canReceiveAlerts: false }));
  const line = root.querySelector('[data-alerts-blocked]') as HTMLElement;
  expect(line).toBeTruthy();
  expect(line.getAttribute('role')).toBe('status');
  // Keep the warning inline without a modal acknowledgement or scrim
  // that would obstruct the list on every redraw. Only its dismissal is a control.
  expect(line.querySelector('button:not([data-dismiss])')).toBeNull();
  expect(line.closest('.sheetwrap')).toBeNull();
});

test('nothing is said where nothing has been asked for', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ canReceiveAlerts: false }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

test('nothing is said where an alert can actually arrive', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']), canReceiveAlerts: true }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

// Warn only after an observed subscription failure, not before
// the app has attempted setup.
test('nothing is said before the app has tried', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

// An installed PWA does not expose console errors to the operator.
// Report rejected frames on screen as well as logging them.
test('a frame the app could not read is said on screen, not only logged', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: true }));
  const line = root.querySelector('[data-frame-error]') as HTMLElement;
  expect(line).toBeTruthy();
  expect(line.getAttribute('role')).toBe('status');
  expect(line.textContent).toBeTruthy();
  // Parser field names provide no operator action. Explain that an
  // update was skipped without printing the parser's internal reason.
  expect(line.textContent).not.toMatch(/must be|reason:/i);
});

test('nothing is said where nothing was skipped', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: false }));
  expect(root.querySelector('[data-frame-error]')).toBeNull();
});

// Refused commands may have no conversation in which to report failure.

const refusals = (over: Partial<{ command: string; because: string; at: number }>[] = [{}]) =>
  over.map((o) => ({ command: 'launch', because: 'wrong_type', at: NOW - 8_000, ...o }));

test('refused commands collect above the sessions, not below them', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{}, { command: 'stop' }]) }));
  const block = root.querySelector('[data-refusals]') as HTMLElement;
  expect(block).toBeTruthy();
  // Place refusals before sessions so the landing exposes the failure.
  const firstRow = root.querySelector('[data-resident]') as HTMLElement;
  expect(block.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test('the heading counts what is collected, and counts one as one', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-refusals-heading]')!.textContent).toBe('1 command refused');

  const many = document.createElement('div');
  renderLanding(many, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{}, {}, {}]) }));
  expect(many.querySelector('[data-refusals-heading]')!.textContent).toBe('3 commands refused');
});

test('an entry reads as the command and when, in the operator\'s words', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'resume', at: NOW - 8_000 }]) }));
  const entry = root.querySelector('[data-refusal="resume"] summary') as HTMLElement;
  expect(entry.textContent).toBe('Pick up refused · 8 seconds ago');
  expect(root.querySelector('[data-refusals]')!.textContent).not.toContain('approval_response');
});

test('the reason is behind a tap, and the tap actually reveals it', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'missing_field' }]) }));
  const entry = root.querySelector('[data-refusal="launch"]') as HTMLDetailsElement;
  // Keep explanations collapsed so multiple refusals do not obscure
  // the sessions on arrival.
  expect(entry.open).toBe(false);
  expect(entry.getAttribute('data-refusal-because')).toBe('missing_field');
  const why = entry.querySelector('[data-unfold-text]') as HTMLElement;
  expect(why.textContent).toBe('Launch was refused. It was not understood.\n\ncommand: launch\nreason: missing_field');

  // Exercise native disclosure activation. Merely finding the reason
  // would not prove that tapping reveals it.
  const summary = entry.querySelector('summary') as HTMLElement;
  expect(summary.tagName).toBe('SUMMARY');
  summary.click();
  expect(entry.open).toBe(true);
});

test('the landing refusal block uses the conversation\'s words behind a ▸', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'stop', because: 'unknown_field' }]) }));
  const entry = root.querySelector('[data-refusal="stop"]') as HTMLDetailsElement;
  expect(entry.classList.contains('unfold')).toBe(true);
  expect(entry.querySelector('summary .unfold-row')?.firstElementChild?.classList.contains('tri')).toBe(true);
  expect(entry.querySelector('summary')!.textContent!.startsWith('Stop refused · ')).toBe(true);
  expect(entry.querySelector('.unfold-text')!.textContent!.startsWith('Stop was refused. It was not understood.')).toBe(true);
  expect(root.querySelector('[data-refusals]')!.textContent).not.toContain('carried a field');
});

test('every reason the server can give is a sentence, not a machine word', () => {
  const root = document.createElement('div');
  const words = ['missing_field', 'wrong_type', 'unknown_field', 'unknown_action', 'malformed', 'unknown_model', 'stale', 'replayed'];
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: words.map((because, i) => ({ command: 'stop', because, at: NOW - i })) }));
  const shown = Array.from(root.querySelectorAll('[data-refusals] [data-unfold-text]')).map((e) => e.textContent!.split('\n')[0]);
  expect(shown).toEqual([
    'Stop was refused. It was not understood.',
    'Stop was refused. It was not understood.',
    'Stop was refused. It was not understood.',
    'Stop was refused. It was not understood.',
    'Stop was refused. It was not understood.',
    'Stop was refused. It named a resident this computer is not running. Start it again.',
    'Stop was refused. It was signed too long ago. Send it again.',
    'Stop was refused. It had already been carried out once.',
  ]);
});

test('an unknown reason is still not shown or counted', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'a_word_added_later' }, { because: 'constructor' }, { command: 'stop' }]) }));
  expect(root.querySelector('[data-refusals-heading]')!.textContent).toBe('1 command refused');
  expect(Array.from(root.querySelectorAll('[data-refusal]')).map((e) => e.getAttribute('data-refusal-because')))
    .toEqual(['wrong_type']);
  expect(root.querySelector('[data-refusals]')!.textContent).not.toContain('a_word_added_later');
});

test('nothing is drawn where nothing was refused', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: [] }));
  expect(root.querySelector('[data-refusals]')).toBeNull();
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.querySelector('[data-refusals]')).toBeNull();
});

// A malformed launch can occur with no sessions. Render refusals
// before the empty-list early return so that failure remains visible.
test('a refusal is shown even with no sessions at all', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-refusals]')).toBeTruthy();
  expect(root.querySelector('.workspace-empty')).toBeTruthy();
});

// Device stories locate sessions by their row selectors.
test('collecting refusals does not disturb how a row is found', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-resident="tunel-2f3a"]')).toBeTruthy();
  expect(root.querySelectorAll('[data-resident]').length).toBe(rows.length);
});

// WebKit measurement showed an opened refusal closing on activity-map
// redraws. Rebuilding `details` resets its open state while the operator
// is reading the explanation.
// With one working resident, those redraws occurred every few seconds.
test('a reason the operator opened survives the list being redrawn', () => {
  const root = document.createElement('div');
  const refused = refusals([{ because: 'malformed' }]);
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refused }));
  (root.querySelector('[data-refusal] summary') as HTMLElement).click();
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);

  renderLanding(root, rows, 'live', h, undefined, undefined, NOW + 65_000,
    listView({ refusals: refused }));
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);
  expect(root.querySelector('[data-refusal-when]')!.textContent).toBe('1 minute ago');
});

test('a refusal arriving redraws the block rather than reusing a stale one', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'stop' }]) }));
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'notify', at: NOW }, { command: 'stop' }]) }));
  expect(root.querySelector('[data-refusals-heading]')!.textContent).toBe('2 commands refused');
  expect(Array.from(root.querySelectorAll('[data-refusal] summary')).map((e) => e.textContent))
    .toEqual(['Alerts refused · just now', 'Stop refused · 8 seconds ago']);
});

// Include the refusal reason in the reuse key. Matching only its
// command and timestamp could display the earlier reason's sentence.
test('a block is only carried across when it is about the same refusals', () => {
  const root = document.createElement('div');
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'malformed' }]) }));
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'unknown_action' }]) }));
  expect(root.querySelector('[data-refusal]')!.getAttribute('data-refusal-because')).toBe('unknown_action');
  expect(root.querySelector('[data-unfold-text]')!.textContent).toContain('reason: unknown_action');
});
