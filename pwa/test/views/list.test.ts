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
  // The id stays — it is the real handle for the kill switch — but demoted.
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
  // A row with nothing to explain grows no reason banner at all — this is
  // the negative case: an unconditional `.reasonline` on every row must fail
  // this test even though the positive case above still passes.
  const plain = root.querySelector('[data-model="dotfiles-b70a"]') as HTMLElement;
  expect(plain.querySelector('.reasonline')).toBeNull();
});

// A resident blocked fifteen minutes on a person must not read the same as
// one that is only thinking.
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

  // The negative case: a row with nothing pending carries neither the
  // attribute nor the words — an unconditional badge on every row must fail
  // this even though the positive case above still passes.
  const clear = root.querySelector('[data-model="tunel-efgh"]') as HTMLElement;
  expect(clear.hasAttribute('data-pending-approvals')).toBe(false);
  expect(clear.textContent).not.toContain('waiting for you');
});

// The operator can be running one resident under each harness at once. Which
// one a row is has to be readable from the map, or telling them apart means
// opening each in turn.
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
  // A pill that differs only in colour says nothing to an operator who cannot
  // tell those two colours apart, and nothing at all in a screenshot.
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
  // The row already carries four lines on a phone. A fifth for one word pushes
  // the rows the operator is scanning for further apart.
  const root = document.createElement('div');
  const both: ModelRow[] = [
    { id: 'tunel-a', state: 'running', last_activity: NOW, harness: 'codex' },
  ];
  renderModelList(root, both, 'live', h, undefined, undefined, NOW);
  const row = root.querySelector('[data-model="tunel-a"]') as HTMLElement;
  expect(row.querySelector('.nameline [data-harness]')).not.toBeNull();
  // The folder is still what the row leads with, and the badge has not been
  // folded into the name itself.
  expect(row.querySelector('.name')!.textContent).toBe('tunel-a');
});

test('the harness badge is a label, not something the operator can tap', () => {
  // `assertTargets` measures `button, input, a[href], summary, [role="button"],
  // [data-tap]` for a 44px touch target. A badge that opted into any of those
  // would be measured as a control the operator can never usefully press.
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
  // Stale rows must not read as confidently live.
  expect(root.querySelector('[data-model="tunel-2f3a"]')!.textContent).toContain('Was running');
});

test('Remove appears on stopped rows in edit mode, and never on running ones', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ editing: true }));

  const stopped = root.querySelector('[data-model="dotfiles-b70a"] [data-remove]') as HTMLButtonElement;
  expect(stopped).toBeTruthy();
  expect(stopped.disabled).toBe(false);

  // Present but refused, and saying why: the rule is visible before it is
  // broken, rather than a control that is simply missing.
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
  // The reassurance is the point of the sheet: a user who fears for their
  // files will not use this, and one who does not read carefully must not
  // lose them.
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
  // Edit mode was already on when the link dropped, and the sheet already
  // open — both have to give way. The rows read "Was stopped" precisely
  // because the app cannot currently confirm that they are, and a removal is
  // refused by the server anyway once the state it was based on turns out to
  // be stale.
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
  // Asking twice would send a second signed forget for a session the first
  // one may already have taken.
  expect((sheet.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(true);
  // But the user is not held here: the ack has ten seconds to arrive, and the
  // outcome follows them out to the list if they leave before it does.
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
  // And the ask is live again, so the user can retry once they have.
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
  // busy is the control plane having no worker free — nothing was attempted,
  // which is a different fact from a removal that was tried and failed.
  expect(say('busy')).toBe('Busy — nothing removed. Try again.');
  expect(say('failed')).toBe('Couldn’t remove it. Try again.');
  expect(say('not-found')).toBe('Not found — nothing to remove.');
  // An outcome this build has never heard of is still shown, verbatim.
  expect(say('some-new-word')).toBe('Failed (some-new-word).');
});

// The server tells the two refusals apart, and the screen has to as well.
// `in-use` is answered only after a terminal was found naming this very
// session; `maybe-in-use` is answered when the only thing found was an
// untargeted `codex resume` running in the resident's folder, which may be
// holding this session, a different one, or nothing. Rendered through the
// list rather than through `forgetStatusText` alone, because the word has to
// reach the branch as well as have a branch.
test('a hedged terminal refusal does not claim the terminal has this session', () => {
  const say = (result: string) => {
    const root = document.createElement('div');
    renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({
      forget: { modelId: 'dotfiles-b70a', state: 'acknowledged', result },
    }));
    return (root.querySelector('[data-forget-notice]') as HTMLElement).textContent ?? '';
  };
  // The unhedged word keeps the exact sentence it had; softening it here
  // would have been the cheap fix and is the one thing not to do.
  expect(say('in-use')).toContain('A terminal still has this session open.');
  const hedged = say('maybe-in-use');
  // Not a word the branch has never heard of: an unclassified result is not
  // invisible, it draws `Failed (…)` under a pending tone.
  expect(hedged).not.toBe(forgetFallbackFor('maybe-in-use'));
  expect(hedged).not.toBe(say('in-use'));
  // What the check actually established, and no more.
  expect(hedged).toMatch(/\bmay\b/);
  expect(hedged).not.toMatch(/still has this session/i);
  // And it still tells the operator the one thing they can do about it.
  expect(hedged).toContain('Close it');
});

// A word that falls through to `forgetStatusText`'s default branch reads as
// whatever that branch currently renders for it — derived from the branch
// itself, via a result no case names, rather than a copy of its wording
// pasted into the test. A copy goes stale the moment the branch's wording
// changes; deriving it can't. (A substring check on the raw word is the
// wrong test here: the correct sentence for `running` naturally says "still
// running", and for `already-running` — a different question, "there was
// nothing to pick up" versus "go stop it first" — naturally says "running"
// too.)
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

// The round's wording rule: say what happened and what to do, with no words
// for the machinery behind it.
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

// The refusal that told the operator to stop a session the same screen
// labelled Handed off, on a row with no Stop to press.
test('never tells the operator to stop a session that is not running', () => {
  for (const result of ['handing-off', 'in-use', 'maybe-in-use', 'unreachable']) {
    expect(forgetStatusText({ modelId: 'm1', state: 'acknowledged', result }, 'alpha')).not.toMatch(/still running/i);
  }
});

// `handing-off`, `in-use` and `unreachable` are definitive refusals, not
// something still to wait on — the banner tone must say so rather than
// reading as a spinner, the same as `running`, `starting` and `failed`. The
// icon has to say the same thing: matching `failed`'s icon alone is not
// enough, since `failed`'s icon would also match an informational one if the
// two branches drew the same glyph — so this also checks the refusal icon
// against `busy`'s, an outcome nothing here treats as a halt.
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
  // A first ask: the server genuinely had nothing under that id.
  expect(shown(false).textContent).toContain('Not found');
  expect(shown(false).className).not.toContain('is-ok');
  // A second: the earlier ask is what took, and the daemon is turning down
  // the duplicate rather than the removal. Telling the user there was nothing
  // to remove — while the row leaves the list in front of them — would be a
  // refusal this app manufactured for itself.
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
  // Shape, not colour: the two states differ by a filled vs an outlined bell.
  expect(on.getAttribute('data-bell')).toBe('on');
  expect(off.getAttribute('data-bell')).toBe('off');
  expect(on.querySelector('svg')!.getAttribute('class')).toContain('is-filled');
  expect(off.querySelector('svg')!.getAttribute('class')).not.toContain('is-filled');
  // And said out loud, for anyone listening to this screen rather than
  // looking at it.
  expect(on.getAttribute('aria-pressed')).toBe('true');
  expect(off.getAttribute('aria-pressed')).toBe('false');
  // Rows without the additive resident-name field keep the safe legacy
  // directory-basename label.
  expect(on.getAttribute('aria-label')).toBe('Stop notifying me about tunel');
  expect(off.getAttribute('aria-label')).toBe('Notify me about dotfiles');

  off.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('dotfiles-b70a', true);
  on.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('tunel-2f3a', false);
});

// Off is the default and the whole point of the redesign: a phone that is woken
// for every resident on the server is a phone whose alerts mean nothing.
test('a session nobody asked about has its bell off', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  const bells = Array.from(root.querySelectorAll('[data-bell]'));
  expect(bells).toHaveLength(rows.length);
  expect(bells.map((b) => b.getAttribute('data-bell'))).toEqual(['off', 'off', 'off']);
});

// The trailing edge alternates the chevron and Remove; the bell is not part of
// that swap, because a session's alerts are worth reading and changing whether
// or not the list happens to be armed for removal.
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

// The choice is stored on the server and only shown once it has echoed back.
// A tap with nothing to send it over would move no bell at all, which is the
// inert control this app keeps rediscovering — so it is withdrawn instead.
test('the bell is withdrawn while the link is down', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'kill switch may be down', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  const bell = root.querySelector('[data-model="tunel-2f3a"] [data-bell]') as HTMLButtonElement;
  expect(bell.disabled).toBe(true);
  // Still reporting what it last knew, rather than reading as off.
  expect(bell.getAttribute('data-bell')).toBe('on');
});

test('the permanent Enable notifications button is gone', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  expect(root.textContent).not.toContain('Enable notifications');
});

// A bell reports what the server will route, which is all it can honestly
// report — and is no use whatever if nothing on this device can receive what
// is routed. A lit bell over a browser with no push subscription is the exact
// failure this app keeps rediscovering: a control that looks like it worked.
test('a bell that cannot reach this phone says so, and says what to do', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']), canReceiveAlerts: false }));
  const line = root.querySelector('[data-alerts-blocked]') as HTMLElement;
  expect(line).toBeTruthy();
  expect(line.getAttribute('role')).toBe('status');
  expect(line.textContent).toContain('cannot reach this phone');
  // Something to go and do about it, not just the bad news.
  expect(line.textContent).toContain('Home Screen');
  // Not a dialog: nothing to acknowledge, nothing over the list, and no
  // scrim to tap through. Something to dismiss on every render would be
  // worse than the silence it replaces.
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

// A build that has not tried yet knows nothing, and says nothing. The warning
// is for a failure that was watched happening, not for an absence of news.
test('nothing is said before the app has tried', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ notify: new Set(['tunel-2f3a']) }));
  expect(root.querySelector('[data-alerts-blocked]')).toBeNull();
});

// `console.error` reaches nobody on an installed PWA — a rejected frame has
// to say something on the screen itself, or ignoring it is silence with
// extra steps.
test('a frame the app could not read is said on screen, not only logged', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: true }));
  const line = root.querySelector('[data-frame-error]') as HTMLElement;
  expect(line).toBeTruthy();
  expect(line.getAttribute('role')).toBe('status');
  expect(line.textContent).toBeTruthy();
  // Not the parser's own reason — there is nothing here for the operator to
  // act on from a field name, only that something was skipped.
  expect(line.textContent).not.toMatch(/must be|reason:/i);
});

test('nothing is said where nothing was skipped', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ frameError: false }));
  expect(root.querySelector('[data-frame-error]')).toBeNull();
});

// --- refused commands, which have no conversation to appear in ---

const refusals = (over: Partial<{ command: string; because: string; at: number }>[] = [{}]) =>
  over.map((o) => ({ command: 'launch', because: 'wrong_type', at: NOW - 8_000, ...o }));

test('refused commands collect above the sessions, not below them', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{}, { command: 'stop' }]) }));
  const block = root.querySelector('[data-refusals]') as HTMLElement;
  expect(block).toBeTruthy();
  // Above the first session row in document order — this is a screen the
  // operator lands on and already looks at the top of.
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
  // Never the wire word: the record carries no prose precisely so a piece of
  // the protocol never lands in front of a person.
  expect(root.querySelector('[data-refusals]')!.textContent).not.toContain('approval_response');
});

test('the reason is behind a tap, and the tap actually reveals it', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'missing_field' }]) }));
  const entry = root.querySelector('[data-refusal="launch"]') as HTMLDetailsElement;
  // Closed to begin with: the list is the screen the operator lands on, and
  // five open explanations at the top of it would bury the sessions.
  expect(entry.open).toBe(false);
  const why = entry.querySelector('[data-refusal-why]') as HTMLElement;
  expect(why.textContent).toBe('something it needs was missing');

  // Not "the element exists" — that opening it is what shows the reason. A
  // native disclosure is what makes the tap work with no handler to be inert.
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

// The ordinary case is a malformed `launch`, which is exactly the command a
// server with no sessions on it gets. Drawn before the early return the empty
// screen takes, or the one refusal most likely to happen is the one that
// cannot be shown.
test('a refusal is shown even with no sessions at all', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-refusals]')).toBeTruthy();
  expect(root.querySelector('.empty')).toBeTruthy();
});

// The rows are what every device story finds a session by.
test('collecting refusals does not disturb how a row is found', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refusals() }));
  expect(root.querySelector('[data-model="tunel-2f3a"]')).toBeTruthy();
  expect(root.querySelectorAll('[data-model]').length).toBe(rows.length);
});

// Measured against a real WebKit phone before it was written here: the list is
// rebuilt on every activity map that changes, which with one resident working
// is every few seconds, and a rebuilt `details` is a closed one. The reason the
// operator had just opened shut itself while they were reading it.
test('a reason the operator opened survives the list being redrawn', () => {
  const root = document.createElement('div');
  const refused = refusals([{ because: 'malformed' }]);
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView({ refusals: refused }));
  (root.querySelector('[data-refusal] summary') as HTMLElement).click();
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);

  // The same refusals, a moment later — an activity map arriving is what
  // redraws this screen, and it says nothing about refusals at all.
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW + 65_000,
    listView({ refusals: refused }));
  expect((root.querySelector('[data-refusal]') as HTMLDetailsElement).open).toBe(true);
  // And the elapsed time is still the one slot that moves.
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

// Two refusals that differ only in why they happened are not the same refusal,
// and a block carried across on a key that ignored the reason would show the
// first one's sentence under the second one's line.
test('a block is only carried across when it is about the same refusals', () => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'malformed' }]) }));
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW,
    listView({ refusals: refusals([{ because: 'unknown_action' }]) }));
  expect(root.querySelector('[data-refusal-why]')!.textContent)
    .toBe('it named something this server cannot do');
});
