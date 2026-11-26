// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { renderModelList, renderForgetConfirmation, forgetStatusText, forgetBannerClass, forgetBannerIcon } from '../../src/views/list.js';
import type { ListView, ModelRow } from '../../src/views/types.js';

const NOW = 1_700_000_000_000;
const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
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

test('a row leads with the folder, not the generated id', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  const row = root.querySelector('[data-model="tunel-2f3a"]') as HTMLElement;
  expect(row.querySelector('.name')!.textContent).toBe('tunel');
  expect(row.querySelector('.path')!.textContent).toContain('Programs/my_projects/tunel');
  // Keep the resident id available because the kill switch addresses it.
  expect(row.querySelector('.idtag')!.textContent).toBe('tunel-2f3a');
});

test('a row shows the activity time the server already sends', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  const row = root.querySelector('[data-model="tunel-2f3a"]') as HTMLElement;
  expect(row.textContent).toContain('8 seconds ago');
});

test('rows group under Running and Stopped with counts', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  const heads = Array.from(root.querySelectorAll('[data-group]'));
  expect(heads.map((e) => e.getAttribute('data-group'))).toEqual(['running', 'stopped']);
  expect(heads[0]!.textContent).toContain('1');
  expect(heads[1]!.textContent).toContain('2');
});

test('a row that failed to start explains itself instead of reading as a bare stop', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  const row = root.querySelector('[data-model="scratch-0e22"]') as HTMLElement;
  expect(row.querySelector('.reasonline')!.textContent)
    .toContain('the harness exited before its first record');
  // Check the negative case so an unconditional reason line cannot pass.
  const plain = root.querySelector('[data-model="dotfiles-b70a"]') as HTMLElement;
  expect(plain.querySelector('.reasonline')).toBeNull();
});

// Distinguish a resident waiting for operator input from one still computing.
test('marks a session that is waiting on the operator, and only that one', () => {
  const root = document.createElement('div');
  const waiting: ModelRow[] = [
    { id: 'tunel-abcd', state: 'running', last_activity: NOW, pending_approvals: 1,
      harness: 'claude-code' },
    { id: 'tunel-efgh', state: 'running', last_activity: NOW, harness: 'claude-code' },
  ];
  renderModelList(root, waiting, 'live', h, undefined, undefined, NOW);

  const blocked = root.querySelector('[data-model="tunel-abcd"]') as HTMLElement;
  expect(blocked.getAttribute('data-pending-approvals')).toBe('1');
  expect(blocked.textContent).toContain('waiting for you');

  // Check the negative case so an unconditional waiting badge cannot pass.
  const clear = root.querySelector('[data-model="tunel-efgh"]') as HTMLElement;
  expect(clear.hasAttribute('data-pending-approvals')).toBe(false);
  expect(clear.textContent).not.toContain('waiting for you');
});

// Identify the harness from the list so the operator need not open
// each resident to distinguish simultaneous Claude and Codex sessions.
test('says which harness each row is without opening it', () => {
  const root = document.createElement('div');
  const both: ModelRow[] = [
    { id: 'tunel-a', state: 'running', last_activity: NOW, harness: 'codex' },
    { id: 'tunel-b', state: 'running', last_activity: NOW, harness: 'claude-code' },
  ];
  renderModelList(root, both, 'live', h, undefined, undefined, NOW);
  const badges = Array.from(root.querySelectorAll('[data-harness]'))
    .map((e) => e.getAttribute('data-harness'));
  expect(badges).toEqual(['codex', 'claude-code']);
});

test('names the harness in words, not by colour alone', () => {
  // Use text as well as color so harness identity is accessible
  // without distinguishing the badge colors.
  const root = document.createElement('div');
  const both: ModelRow[] = [
    { id: 'tunel-a', state: 'running', last_activity: NOW, harness: 'codex' },
    { id: 'tunel-b', state: 'running', last_activity: NOW, harness: 'claude-code' },
  ];
  renderModelList(root, both, 'live', h, undefined, undefined, NOW);
  expect(root.querySelector('[data-harness="codex"]')!.textContent!.trim())
    .toBe('Codex');
  expect(root.querySelector('[data-harness="claude-code"]')!.textContent!.trim())
    .toBe('Claude');
});

test('the harness badge rides the name line rather than a line of its own', () => {
  // Put the badge on the existing name line to avoid adding a fifth
  // line to every row and reducing the visible session count.
  const root = document.createElement('div');
  const both: ModelRow[] = [
    { id: 'tunel-a', state: 'running', last_activity: NOW, harness: 'codex' },
  ];
  renderModelList(root, both, 'live', h, undefined, undefined, NOW);
  const row = root.querySelector('[data-model="tunel-a"]') as HTMLElement;
  expect(row.querySelector('.nameline [data-harness]')).not.toBeNull();
  // Preserve the leading folder label independently of the harness badge.
  expect(row.querySelector('.name')!.textContent).toBe('tunel-a');
});

test('the harness badge is a label, not something the operator can tap', () => {
  // The target checker measures buttons, inputs, links, summaries,
  // `[role=button]` and `[data-tap]`. A harness label must not opt into
  // those selectors and appear to be an actionable 44px control.
  const root = document.createElement('div');
  const both: ModelRow[] = [
    { id: 'tunel-a', state: 'running', last_activity: NOW, harness: 'codex' },
  ];
  renderModelList(root, both, 'live', h, undefined, undefined, NOW);
  const badge = root.querySelector('[data-harness="codex"]') as HTMLElement;
  expect(badge.tagName).toBe('SPAN');
  expect(badge.hasAttribute('data-tap')).toBe(false);
  expect(badge.getAttribute('role')).toBeNull();
  expect(badge.closest('button')).toBeNull();
});

test('tapping a row opens it', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  (root.querySelector('[data-model="tunel-2f3a"] .rowhit') as HTMLElement).click();
  expect(h.onOpenModel).toHaveBeenCalledWith('tunel-2f3a');
});

test('New session is a labelled control that fires the handler', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW);
  const btn = root.querySelector('[data-new-session]') as HTMLElement;
  expect(btn.textContent).toContain('New session');
  btn.click();
  expect(h.onOpenBrowser).toHaveBeenCalled();
});

test('the empty state says what the app is for and offers the one action', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW);
  expect(root.textContent).not.toContain('No models advertised');
  expect(root.textContent).toContain('No sessions yet');
  (root.querySelector('[data-new-session]') as HTMLElement).click();
  expect(h.onOpenBrowser).toHaveBeenCalled();
});

test('a lost link is shown as lost, and blocks what needs it', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'kill switch may be down', h, undefined, undefined, NOW);
  expect(root.querySelector('[data-link-lost]')).toBeTruthy();
  expect((root.querySelector('[data-new-session]') as HTMLButtonElement).disabled).toBe(true);
  // Use past-tense state when the link cannot confirm current activity.
  expect(root.querySelector('[data-model="tunel-2f3a"]')!.textContent).toContain('Was running');
});

test('Remove appears on stopped rows in edit mode, and never on running ones', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ editing: true }));

  const stopped = root.querySelector('[data-model="dotfiles-b70a"] [data-remove]') as HTMLButtonElement;
  expect(stopped).toBeTruthy();
  expect(stopped.disabled).toBe(false);

  // Keep the unavailable action visible with its reason so the operator
  // can understand the prerequisite before trying removal.
  const runningRow = root.querySelector('[data-model="tunel-2f3a"] [data-remove]') as HTMLButtonElement;
  expect(runningRow).toBeTruthy();
  expect(runningRow.disabled).toBe(true);
  expect(runningRow.textContent).toContain('Stop first');
});

test('Remove is not offered at all outside edit mode', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.querySelector('[data-remove]')).toBeNull();
});

test('tapping Remove opens the confirmation rather than removing anything', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ editing: true }));
  (root.querySelector('[data-model="dotfiles-b70a"] [data-remove]') as HTMLButtonElement).click();
  expect(h.onConfirmForget).toHaveBeenCalledWith('dotfiles-b70a');
  expect(h.onForget).not.toHaveBeenCalled();
});

test('the confirmation says what is deleted, what is kept, and where', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ editing: true, confirming: 'dotfiles-b70a' }));

  const sheet = root.querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet).toBeTruthy();
  const text = sheet.textContent ?? '';
  expect(text).toContain('transcript');
  // Explain that removal preserves files so the operator can distinguish
  // transcript deletion from deletion of their working directory.
  expect(text).toContain('files are untouched');
  expect(text).toContain('/home/op/dotfiles');

  (sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).click();
  expect(h.onForget).toHaveBeenCalledWith('dotfiles-b70a');
});

test('single removal labels and outcome copy name the selected resident, not its shared directory', () => {
  const root = document.createElement('div');
  const selected = { ...rows[1]!, name: 'Build inspector' } as ModelRow;
  renderModelList(root, [selected], 'live', h, undefined, undefined, NOW,
    listView({ editing: true }));
  const remove = root.querySelector('[data-remove]') as HTMLButtonElement;
  expect(remove.getAttribute('aria-label')).toBe('Remove Build inspector');

  renderModelList(root, [selected], 'live', h, undefined, undefined, NOW,
    listView({ editing: true, confirming: selected.id }));
  expect(root.querySelector('[data-confirm-forget] h3')?.textContent).toBe('Remove Build inspector?');

  renderModelList(root, [selected], 'live', h, undefined, undefined, NOW,
    listView({ editing: true, confirming: null,
      forget: { modelId: selected.id, state: 'acknowledged', result: 'forgotten' } }));
  expect(root.querySelector('[data-forget-notice]')?.textContent)
    .toBe('Removed Build inspector. Its folder is untouched.');
});

test('the confirmation can be backed out of without removing anything', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ editing: true, confirming: 'dotfiles-b70a' }));
  (root.querySelector('[data-confirm-no]') as HTMLButtonElement).click();
  expect(h.onConfirmForget).toHaveBeenCalledWith(null);
  expect(h.onForget).not.toHaveBeenCalled();
});

test('the edit toggle says which state it is in, in words rather than colour', () => {
  const off = document.createElement('div');
  renderModelList(off, rows, 'live', h, undefined, undefined, NOW, listView());
  const armed = document.createElement('div');
  renderModelList(armed, rows, 'live', h, undefined, undefined, NOW, listView({ editing: true }));

  expect((off.querySelector('[data-edit]') as HTMLElement).textContent).toBe('Edit');
  expect((off.querySelector('[data-edit]') as HTMLElement).getAttribute('aria-pressed')).toBe('false');
  expect((armed.querySelector('[data-edit]') as HTMLElement).textContent).toBe('Done');
  expect((armed.querySelector('[data-edit]') as HTMLElement).getAttribute('aria-pressed')).toBe('true');

  (off.querySelector('[data-edit]') as HTMLElement).click();
  expect(h.onToggleEdit).toHaveBeenCalled();
});

test('there is nothing to edit on an empty list, and nothing offering to', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW, listView());
  expect(root.querySelector('[data-edit]')).toBeNull();
});

test('a lost link withdraws removal rather than acting on rows it cannot vouch for', () => {
  const root = document.createElement('div');
  // A link loss must withdraw already-open edit and confirmation controls.
  // The displayed stopped state is now stale, and the server would refuse
  // removal if the actual state had changed.
  renderModelList(root, rows, 'kill switch may be down', h, undefined, undefined, NOW,
    listView({ editing: true, confirming: 'dotfiles-b70a' }));
  expect((root.querySelector('[data-edit]') as HTMLButtonElement).disabled).toBe(true);
  expect(root.querySelector('[data-remove]')).toBeNull();
  expect(root.querySelector('[data-confirm-forget]')).toBeNull();
});

test('a removal in flight refuses a second tap while still offering a way out', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
    editing: true, confirming: 'dotfiles-b70a',
    forget: { modelId: 'dotfiles-b70a', state: 'pending' },
  }));
  const sheet = root.querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet.textContent).toContain('Removing…');
  // Disable duplicate signed removal requests while the first may
  // already have removed the session.
  expect((sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(true);
  // Allow leaving the sheet during `Conn.stopAckTimeoutMs`, which also
  // bounds removal acknowledgement in `conn.ts`.
  // The outcome must then appear on the list.
  expect((sheet.querySelector('[data-confirm-no]') as HTMLButtonElement).disabled).toBe(false);
});

test('a refused removal is explained where the user is looking, not swallowed', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
    editing: true, confirming: 'tunel-2f3a',
    forget: { modelId: 'tunel-2f3a', state: 'acknowledged', result: 'running' },
  }));
  const sheet = root.querySelector('[data-confirm-forget]') as HTMLElement;
  expect(sheet.querySelector('[data-forget-result="running"]')).toBeTruthy();
  expect(sheet.textContent).toContain('stop it first');
  // Allow retry after the operator has addressed the refusal.
  expect((sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(false);
});

test('each outcome the server can send is put into words of its own', () => {
  const say = (result: string) => {
    const root = document.createElement('div');
    renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result },
    }));
    return (root.querySelector('[data-forget-notice]') as HTMLElement).textContent ?? '';
  };
  expect(say('forgotten')).toContain('Removed');
  // The `busy` outcome means no control-plane worker was available,
  // so no removal was attempted. Distinguish it from a failed attempt.
  expect(say('busy')).toBe('Busy — nothing removed. Try again.');
  expect(say('failed')).toBe('Couldn’t remove it. Try again.');
  expect(say('not-found')).toBe('Not found — nothing to remove.');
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
    renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result },
    }));
    return (root.querySelector('[data-forget-notice]') as HTMLElement).textContent ?? '';
  };
  // Keep the definitive sentence for a positively identified session.
  expect(say('in-use')).toContain('A terminal still has this session open.');
  const hedged = say('maybe-in-use');
  // An unknown outcome already has a fallback. Confirm this refusal
  // uses a dedicated sentence rather than that fallback.
  expect(hedged).not.toBe(forgetFallbackFor('maybe-in-use'));
  expect(hedged).not.toBe(say('in-use'));
  // Do not claim more than the process check established.
  expect(hedged).toMatch(/\bmay\b/);
  expect(hedged).not.toMatch(/still has this session/i);
  // Retain the actionable instruction to close the terminal.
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
    renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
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
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
    forget: { modelId: 'dotfiles-b70a', state: 'unacknowledged' },
  }));
  const notice = root.querySelector('[data-forget-notice]') as HTMLElement;
  expect(notice).toBeTruthy();
  expect(notice.getAttribute('role')).toBe('status');
  expect(notice.textContent).toBe('No answer — check the list.');
});

test('the list does not narrate an outcome the open sheet is already showing', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
    editing: true, confirming: 'dotfiles-b70a',
    forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result: 'failed' },
  }));
  expect(root.querySelector('[data-confirm-forget] [data-forget-result="failed"]')).toBeTruthy();
  expect(root.querySelector('[data-forget-notice]')).toBeNull();
});

test('the bell shows this session\'s own state and toggles it', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));

  const on = root.querySelector('[data-model="tunel-2f3a"] [data-bell]') as HTMLButtonElement;
  const off = root.querySelector('[data-model="dotfiles-b70a"] [data-bell]') as HTMLButtonElement;
  // Filled and outlined bells distinguish state without relying on color.
  expect(on.getAttribute('data-bell')).toBe('on');
  expect(off.getAttribute('data-bell')).toBe('off');
  expect(on.querySelector('svg')!.getAttribute('class')).toContain('is-filled');
  expect(off.querySelector('svg')!.getAttribute('class')).not.toContain('is-filled');
  // Expose the same notification state to screen readers.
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
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  const bells = Array.from(root.querySelectorAll('[data-bell]'));
  expect(bells).toHaveLength(rows.length);
  expect(bells.map((b) => b.getAttribute('data-bell'))).toEqual(['off', 'off', 'off']);
});

// Edit mode swaps the chevron for Remove, but notification state
// and controls remain useful during either mode.
test('the bell survives edit mode, where Remove is also on the row', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ editing: true, notify: new Set(['dotfiles-b70a']) }));
  const row = root.querySelector('[data-model="dotfiles-b70a"]') as HTMLElement;
  expect(row.querySelector('[data-remove]')).toBeTruthy();
  const bell = row.querySelector('[data-bell]') as HTMLButtonElement;
  expect(bell.getAttribute('data-bell')).toBe('on');
  bell.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('dotfiles-b70a', false);
});

// The server stores notification choices and the view displays its reply.
// Disable changes while disconnected because no request can be delivered.
test('the bell is withdrawn while the link is down', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'kill switch may be down', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  const bell = root.querySelector('[data-model="tunel-2f3a"] [data-bell]') as HTMLButtonElement;
  expect(bell.disabled).toBe(true);
  // Retain the last reported state rather than falsely displaying off.
  expect(bell.getAttribute('data-bell')).toBe('on');
});

test('the permanent Enable notifications button is gone', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.textContent).not.toContain('Enable notifications');
});

// The bell reports server routing, not device subscription. Warn when
// the device cannot receive alerts so an enabled bell does not imply
// delivery that cannot occur.
test('a bell that cannot reach this phone says so, and says what to do', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']), canReceiveAlerts: false }));
  const line = root.querySelector('[data-alerts-blocked]') as HTMLElement;
  expect(line).toBeTruthy();
  expect(line.getAttribute('role')).toBe('status');
  expect(line.textContent).toContain('cannot reach this phone');
  // Explain the action that can enable reception.
  expect(line.textContent).toContain('Home Screen');
  // Keep the warning inline without a modal acknowledgement or scrim
  // that would obstruct the list on every redraw.
  expect(line.querySelector('button')).toBeNull();
  expect(line.closest('.sheetwrap')).toBeNull();
});

test('nothing is said where nothing has been asked for', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ canReceiveAlerts: false }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

test('nothing is said where an alert can actually arrive', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']), canReceiveAlerts: true }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

// Warn only after an observed subscription failure, not before
// the app has attempted setup.
test('nothing is said before the app has tried', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

// An installed PWA does not expose console errors to the operator.
// Report rejected frames on screen as well as logging them.
test('a frame the app could not read is said on screen, not only logged', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: true }));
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
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: false }));
  expect(root.querySelector('[data-frame-error]')).toBeNull();
});

// Refused commands may have no conversation in which to report failure.

const refusals = (over: Partial<{ command: string; because: string; at: number }>[] = [{}]) =>
  over.map((o) => ({ command: 'launch', because: 'wrong_type', at: NOW - 8_000, ...o }));

test('refused commands collect above the sessions, not below them', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{}, { command: 'stop' }]) }));
  const block = root.querySelector('[data-refusals]') as HTMLElement;
  expect(block).toBeTruthy();
  // Place refusals before sessions so the landing exposes the failure.
  const firstRow = root.querySelector('[data-model]') as HTMLElement;
  expect(block.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test('the heading counts what is collected, and counts one as one', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-refusals-heading]')!.textContent).toBe('1 command refused');

  const many = document.createElement('div');
  renderModelList(many, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{}, {}, {}]) }));
  expect(many.querySelector('[data-refusals-heading]')!.textContent).toBe('3 commands refused');
});

test('an entry reads as the command and when, in the operator\'s words', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'resume', at: NOW - 8_000 }]) }));
  const entry = root.querySelector('[data-refusal="resume"] summary') as HTMLElement;
  expect(entry.textContent).toBe('Pick up · 8 seconds ago');
  // Map protocol words to operator-facing labels.
  expect(root.querySelector('[data-refusals]')!.textContent).not.toContain('approval_response');
});

test('the reason is behind a tap, and the tap actually reveals it', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'missing_field' }]) }));
  const entry = root.querySelector('[data-refusal="launch"]') as HTMLDetailsElement;
  // Keep explanations collapsed so multiple refusals do not obscure
  // the sessions on arrival.
  expect(entry.open).toBe(false);
  const why = entry.querySelector('[data-refusal-why]') as HTMLElement;
  expect(why.textContent).toBe('something it needs was missing');

  // Exercise native disclosure activation. Merely finding the reason
  // would not prove that tapping reveals it.
  const summary = entry.querySelector('summary') as HTMLElement;
  expect(summary.tagName).toBe('SUMMARY');
  summary.click();
  expect(entry.open).toBe(true);
});

test('every reason the server can give is a sentence, not a machine word', () => {
  const root = document.createElement('div');
  const words = ['missing_field', 'wrong_type', 'unknown_field', 'unknown_action', 'malformed'];
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: words.map((because, i) => ({ command: 'stop', because, at: NOW - i })) }));
  const shown = Array.from(root.querySelectorAll('[data-refusal-why]')).map((e) => e.textContent);
  expect(shown).toEqual([
    'something it needs was missing',
    'a value was of the wrong kind',
    'it carried a field this server does not know',
    'it named something this server cannot do',
    'it could not be read at all',
  ]);
});

test('nothing is drawn where nothing was refused', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: [] }));
  expect(root.querySelector('[data-refusals]')).toBeNull();
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.querySelector('[data-refusals]')).toBeNull();
});

// A malformed launch can occur with no sessions. Render refusals
// before the empty-list early return so that failure remains visible.
test('a refusal is shown even with no sessions at all', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-refusals]')).toBeTruthy();
  expect(root.querySelector('.empty')).toBeTruthy();
});

// Device stories locate sessions by their row selectors.
test('collecting refusals does not disturb how a row is found', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-model="tunel-2f3a"]')).toBeTruthy();
  expect(root.querySelectorAll('[data-model]').length).toBe(rows.length);
});

// WebKit measurement showed an opened refusal closing on activity-map
// redraws. Rebuilding `details` resets its open state while the operator
// is reading the explanation.
// With one working resident, those redraws occurred every few seconds.
test('a reason the operator opened survives the list being redrawn', () => {
  const root = document.createElement('div');
  const refused = refusals([{ because: 'malformed' }]);
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refused }));
  (root.querySelector('[data-refusal] summary') as HTMLElement).click();
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);

  // Simulate an activity redraw with unchanged refusals.
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW + 65_000,
    listView({ refusals: refused }));
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);
  // Refresh elapsed time while preserving disclosure state.
  expect(root.querySelector('[data-refusal-when]')!.textContent).toBe('1 minute ago');
});

test('a refusal arriving redraws the block rather than reusing a stale one', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'stop' }]) }));
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ command: 'notify', at: NOW }, { command: 'stop' }]) }));
  expect(root.querySelector('[data-refusals-heading]')!.textContent).toBe('2 commands refused');
  expect(Array.from(root.querySelectorAll('[data-refusal] summary')).map((e) => e.textContent))
    .toEqual(['Alerts · just now', 'Stop · 8 seconds ago']);
});

// Include the refusal reason in the reuse key. Matching only its
// command and timestamp could display the earlier reason's sentence.
test('a block is only carried across when it is about the same refusals', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'malformed' }]) }));
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'unknown_action' }]) }));
  expect(root.querySelector('[data-refusal-why]')!.textContent)
    .toBe('it named something this server cannot do');
});
