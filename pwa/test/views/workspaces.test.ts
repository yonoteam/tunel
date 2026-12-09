// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { groupWorkspaces } from '../../src/model/workspaces.js';
import { enterBulkSelection, toggleBulkSelection } from '../../src/model/bulk-removal.js';
import type { ActivityRow, NativeCapabilities } from '../../src/model/types.js';
import type { Handlers } from '../../src/views/types.js';
import { renderWorkspaces } from '../../src/views/workspaces.js';
import { captureBulkSelectionFocus } from '../../src/views/bulk-removal.js';
import type { DeployOverlayView } from '../../src/views/deploy.js';
import { slide } from '../gesture.js';

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');
const native: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};
function row(id: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, name: id, state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws-a', workspace_label: 'tunel', dir: '/private/full/path/tunel',
    origin: 'operator', capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
    native_capabilities: native, ...fields,
  };
}
const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(), onOpenBrowser: vi.fn(), onBrowse: vi.fn(),
  onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(), onToggleEdit: vi.fn(),
  onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(), onDraftChanged: vi.fn(),
  onOpenSettings: vi.fn(), onDeployApprove: vi.fn(),
  onBulkEdit: vi.fn(), onBulkToggle: vi.fn(), onBulkSelectAll: vi.fn(),
  onBulkConfirm: vi.fn(), onBulkCancel: vi.fn(), onBulkExit: vi.fn(), onBulkSend: vi.fn(),
} as unknown as Handlers;
beforeEach(() => {
  document.body.replaceChildren();
  for (const value of Object.values(h)) if (typeof value === 'function') (value as ReturnType<typeof vi.fn>).mockClear();
});

const parts = (node: Element | null | undefined) =>
  Array.from(node?.querySelectorAll('.meta-part') ?? []).map((part) => part.textContent);
const editing = () => enterBulkSelection(
  { active: false, selected: new Set(), confirming: false, outcomes: new Map() }, { kind: 'all' },
);

test('a stopped resident\'s reason replaces its meta line, in place of the yellow box', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([
    row('mem', { state: 'stopped', reason: 'stopped at a memory limit' }),
  ]), h);
  expect(root.querySelector('[data-resident-meta]')).toBeNull();
  const line = root.querySelector('[data-resident-reason="mem"]') as HTMLElement;
  expect(line.textContent).toBe('Stopped at its memory limit.');
  expect(line.className).toBe('resident-meta is-reason');
  expect(root.querySelector('.reasonline')).toBeNull();
  expect(root.querySelector('[data-workspace]')!.classList.contains('has-reason')).toBe(true);
});

test('the disk stopping a resident reads as its sentence, never as the server prose', () => {
  const root = document.createElement('div');
  const reason = 'Tunel stopped this resident because a writable filesystem reached its emergency reserve.';
  renderWorkspaces(root, groupWorkspaces([
    row('emergency', { state: 'stopped', reason, workspace_id: 'ws-e' }),
    row('ordinary', { state: 'stopped' }),
  ]), h);
  expect(root.querySelector('[data-resident-reason="emergency"]')?.textContent).toBe('Stopped because the disk is almost full.');
  expect(root.textContent).not.toContain('emergency reserve');
  expect(root.querySelector('[data-resident-reason="ordinary"]')).toBeNull();
  expect(root.querySelectorAll('[data-resident-reason]')).toHaveLength(1);
  expect(root.querySelector('[data-workspace="ws-a"]')!.classList.contains('has-reason')).toBe(false);
});

test('in a card with several residents only the entry with a reason is tinted', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([
    row('mem', { state: 'stopped', reason: 'stopped at a memory limit' }),
    row('fine', { state: 'running' }),
  ]), h);
  expect(root.querySelector('[data-workspace]')!.classList.contains('has-reason')).toBe(false);
  expect(root.querySelector('[data-resident="mem"]')!.classList.contains('has-reason')).toBe(true);
  expect(root.querySelector('[data-resident="fine"]')!.classList.contains('has-reason')).toBe(false);
  expect(root.querySelector('[data-resident-meta="fine"]')?.textContent).toBe('Claude · Running');
});

test('while selecting, the selection facts follow the reason', () => {
  const rows = [
    row('mem', { state: 'stopped', reason: 'stopped at a memory limit' }),
    row('kid', { state: 'stopped', parent_id: 'mem', origin: 'tunel-spawned' }),
  ];
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h, { bulkRemoval: editing(), allModels: rows });
  expect(parts(root.querySelector('[data-resident-reason="mem"]')))
    .toEqual(['Stopped at its memory limit. ·', 'Removes 1 sub-agent too']);
});

test('while selecting, a tap on the name of a row with a reason is not taken by a disclosure', () => {
  const rows = [row('odd', { state: 'stopped', reason: 'a reason this build has never seen' })];
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h, { bulkRemoval: editing(), allModels: rows });
  const name = root.querySelector('[data-resident-open="odd"]') as HTMLElement;
  // The name sits outside the disclosure, so tapping it cannot open the
  // explanation; the checkbox stays the row's first child and selects it.
  expect(name.closest('details')).toBeNull();
  name.click();
  expect((root.querySelector('[data-resident-reason="odd"]') as HTMLDetailsElement).open).toBe(false);
  const entry = root.querySelector('[data-resident="odd"]') as HTMLElement;
  expect(entry.firstElementChild?.classList.contains('bulk-row-select')).toBe(true);
  (root.querySelector('[data-bulk-select="odd"]') as HTMLInputElement).click();
  expect(h.onBulkToggle).toHaveBeenCalledWith('odd');
});

test('an unreachable row with a pending question keeps Waiting for you after its reason', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([
    row('lost', { state: 'unreachable', reason: 'Lost contact — may still be running', pending_approvals: 1 }),
  ]), h);
  expect(parts(root.querySelector('[data-resident-reason="lost"]')))
    .toEqual(['Lost contact. It may still be running. ·', 'Waiting for you']);
});

test('an unreachable row without a reason says Lost contact in its meta line, untinted', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('lost', { state: 'unreachable' })]), h);
  expect(root.querySelector('[data-resident-meta="lost"]')?.textContent).toBe('Claude · Lost contact');
  expect(root.querySelector('[data-resident-reason]')).toBeNull();
  expect(root.querySelector('.has-reason')).toBeNull();
});

test('an unknown reason keeps the meta line as the ▸\'s message, the reason inside, the card tinted', () => {
  const root = document.createElement('div');
  const reason = 'a reason added to the server later';
  renderWorkspaces(root, groupWorkspaces([row('odd', { state: 'stopped', reason })]), h);
  const disclosure = root.querySelector('[data-resident-reason="odd"]') as HTMLDetailsElement;
  expect(disclosure.tagName).toBe('DETAILS');
  expect(disclosure.open).toBe(false);
  expect(disclosure.getAttribute('data-unfold')).toBe(`row-reason:odd:${reason}`);
  expect(disclosure.querySelector('summary [data-resident-meta="odd"]')?.textContent).toBe('Claude · Stopped');
  expect(disclosure.querySelector('summary')?.textContent).not.toContain(reason);
  expect(disclosure.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`Tunel gave this reason for the resident’s state.\n\n${reason}`);
  expect(root.querySelector('[data-workspace]')!.classList.contains('has-reason')).toBe(true);
});

test('a row reason opened stays open across renderWorkspaces with new rows', () => {
  const root = document.createElement('div');
  const odd = row('odd', { state: 'stopped', reason: 'a reason added to the server later' });
  renderWorkspaces(root, groupWorkspaces([odd]), h);
  const first = root.querySelector('[data-resident-reason="odd"]') as HTMLDetailsElement;
  first.open = true;
  first.dispatchEvent(new Event('toggle'));
  renderWorkspaces(root, groupWorkspaces([odd, row('new', { last_activity: 2 })]), h);
  const again = root.querySelector('[data-resident-reason="odd"]') as HTMLDetailsElement;
  expect(again).not.toBe(first);
  expect(again.open).toBe(true);
});

const GIB = 1024 ** 3;
const disk = (path: string, available: number, level: 'warning' | 'emergency' = 'warning') =>
  ({ kind: 'disk' as const, path, available_bytes: available * GIB, total_bytes: 100 * GIB, level });

test('two low filesystems give two banners, each with its own ▸ and ×; dismissing one leaves the other, and a level rising to emergency shows again', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, [], h, { warnings: [disk('/work', 15), disk('/scratch', 12)] });
  const banners = Array.from(root.querySelectorAll('[data-disk-warning]'));
  expect(banners.map((b) => b.getAttribute('data-disk-warning'))).toEqual(['/work', '/scratch']);
  for (const banner of banners) {
    expect(banner.querySelectorAll('.s-main details.unfold')).toHaveLength(1);
    expect(banner.querySelectorAll('[data-dismiss]')).toHaveLength(1);
  }
  (root.querySelector('[data-disk-warning="/work"] [data-dismiss]') as HTMLButtonElement).click();
  renderWorkspaces(root, [], h, { warnings: [disk('/work', 15), disk('/scratch', 12)] });
  expect(Array.from(root.querySelectorAll('[data-disk-warning]')).map((b) => b.getAttribute('data-disk-warning')))
    .toEqual(['/scratch']);
  renderWorkspaces(root, [], h, { warnings: [disk('/work', 4, 'emergency'), disk('/scratch', 12)] });
  expect(Array.from(root.querySelectorAll('[data-disk-warning]')).map((b) => b.getAttribute('data-disk-warning')))
    .toEqual(['/work', '/scratch']);
});

test('the disk warning\'s ▸ stays open across an activity update', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, [], h, { warnings: [disk('/stay', 15)] });
  const first = root.querySelector('[data-disk-warning="/stay"] details.unfold') as HTMLDetailsElement;
  first.open = true;
  first.dispatchEvent(new Event('toggle'));
  renderWorkspaces(root, groupWorkspaces([row('one')]), h, { warnings: [disk('/stay', 14)] });
  const again = root.querySelector('[data-disk-warning="/stay"] details.unfold') as HTMLDetailsElement;
  expect(again).not.toBe(first);
  expect(again.open).toBe(true);
  expect(again.querySelector('[data-unfold-text]')?.textContent).toContain('free: 14.0 GiB of 100.0 GiB (14.0%)');
});

test('a launch notice with a detail unfolds it in the red banner, with the × last', () => {
  const root = document.createElement('div');
  const reason = 'reading /home/op/elsewhere: Permission denied';
  renderWorkspaces(root, [], h, { notice: { text: 'reporter not started.', key: 'n7', detail: reason } });
  const banner = root.querySelector('[data-launch-notice]') as HTMLElement;
  expect(banner.classList.contains('is-halt')).toBe(true);
  const main = banner.querySelector('.s-main') as HTMLElement;
  const disclosure = main.querySelector('details.unfold') as HTMLDetailsElement;
  expect(disclosure.getAttribute('data-unfold')).toBe('launch:n7');
  expect(disclosure.querySelector('.unfold-msg')?.textContent).toBe('reporter not started.');
  expect(disclosure.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`The launch was refused with this reason.\n\n${reason}`);
  expect(banner.lastElementChild?.hasAttribute('data-dismiss')).toBe(true);
  // A listed refusal carries no detail and draws no ▸.
  renderWorkspaces(root, [], h, { notice: { text: 'reporter not started: folder missing.', key: 'n8' } });
  const plain = root.querySelector('[data-launch-notice] .s-main') as HTMLElement;
  expect(plain.textContent).toBe('reporter not started: folder missing.');
  expect(plain.querySelector('details.unfold')).toBeNull();
});

test('when the disk stopped a resident, the low-disk warning comes before its card', () => {
  const root = document.createElement('div');
  const reason = 'Tunel stopped this resident because a writable filesystem reached its emergency reserve.';
  renderWorkspaces(root, groupWorkspaces([row('emergency', { state: 'stopped', reason })]), h,
    { warnings: [disk('/order', 4, 'emergency')] });
  const warning = root.querySelector('[data-disk-warning]') as HTMLElement;
  const card = root.querySelector('[data-workspace]') as HTMLElement;
  expect(warning.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test('workspace landing is compact, path-free, and draws ordered rounded count indicators with isolated names', () => {
  const rows = [
    row('release', { name: 'Release lead', workspace_label: 'tunel', state: 'running', capabilities: { coordinator: true } }),
    row('stopped', { name: 'Old build', state: 'stopped' }),
    row('native-child', { parent_id: 'release', origin: 'native', execution_kind: 'native' }),
  ];
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h);
  const card = root.querySelector('[data-workspace="ws-a"]') as HTMLElement;
  expect(card).not.toBeNull();
  const indicators = Array.from(card.querySelectorAll('[data-indicator]')) as HTMLElement[];
  expect(indicators.map((node) => node.getAttribute('data-indicator'))).toEqual(['residents', 'spawned', 'stopped']);
  expect(indicators.map((node) => node.textContent?.replace(/\D/g, ''))).toEqual(['1', '1', '1']);
  expect(indicators.map((node) => node.getAttribute('data-tone'))).toEqual(['green', 'yellow', 'red']);
  expect(indicators.every((node) => node.classList.contains('workspace-indicator'))).toBe(true);
  expect(card.textContent).toContain('Release lead');
  expect(card.querySelector('[data-resident="release"] .resident-name')?.textContent).toBe('Release lead');
  expect(card.querySelector('[data-resident="release"] .resident-meta')?.textContent).toContain('Coordinator');
  expect(card.textContent).not.toContain('/private/full/path');
  const settings = root.querySelector('[data-open-settings]') as HTMLButtonElement;
  expect(settings).not.toBeNull();
  expect(settings.getAttribute('aria-label')).toBe('Settings');
  settings.click();
  expect(h.onOpenSettings).toHaveBeenCalledTimes(1);
  expect(root.textContent).not.toMatch(/\bNotes\b/);
  expect(APP_CSS).toMatch(/\.workspace-card\s*\{[^}]*border-radius/);
  expect(APP_CSS).toMatch(/\.workspace-indicator\s*\{[^}]*border-radius/);
  expect(root.querySelector('[data-workspaces-shell]')?.getAttribute('data-compact')).toBe('true');
});

test('one top-level resident opens directly; two or more are all listed on the landing, without descendants', () => {
  const one = document.createElement('div');
  renderWorkspaces(one, groupWorkspaces([row('one', { name: 'Only' })]), h);
  (one.querySelector('[data-resident-open="one"]') as HTMLButtonElement).click();
  expect(h.onOpenModel).toHaveBeenCalledWith('one');
  expect(one.querySelector('[data-open-workspace]')).toBeNull();

  const two = document.createElement('div');
  renderWorkspaces(two, groupWorkspaces([row('a'), row('b', { name: 'Second', state: 'stopped' })]), h);
  expect(two.querySelectorAll('[data-resident]')).toHaveLength(2);
  expect(two.querySelector('[data-open-workspace]')).toBeNull();

  // Keep all top-level residents visible rather than replacing a larger
  // workspace's rows with a count that requires another tap.
  const many = document.createElement('div');
  renderWorkspaces(many, groupWorkspaces([
    row('a', { name: 'Stats' }), row('b', { name: 'Measurisa' }), row('c', { name: 'Third' }),
    row('child', { parent_id: 'a', origin: 'native', execution_kind: 'native' }),
  ]), h);
  expect(many.querySelector('[data-open-workspace]')).toBeNull();
  expect([...many.querySelectorAll('[data-resident]')].map((e) => e.getAttribute('data-resident')))
    .toEqual(['a', 'b', 'c']);
  for (const name of ['Stats', 'Measurisa', 'Third']) expect(many.textContent).toContain(name);
  expect(many.querySelector('[data-indicator="residents"]')?.textContent).toBe('Residents3');
  (many.querySelector('[data-resident-open="c"]') as HTMLButtonElement).click();
  expect(h.onOpenModel).toHaveBeenLastCalledWith('c');
});

test('landing keeps launch above the cards and Settings as the accessible gear', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('one')]), h);
  const launch = root.querySelector('[data-new-resident]') as HTMLButtonElement;
  const list = root.querySelector('.workspace-list')!;
  expect(launch.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  launch.click();
  expect(h.onOpenBrowser).toHaveBeenCalledOnce();
  const settings = root.querySelector('[data-open-settings]') as HTMLButtonElement;
  expect(settings.getAttribute('aria-label')).toBe('Settings');
  expect(settings.textContent).toBe('');
  expect(settings.querySelector('svg[aria-hidden="true"]')).not.toBeNull();
  settings.click();
  expect(h.onOpenSettings).toHaveBeenCalledOnce();
});

test('whole-card routing is a named sibling button so notification and inline choices remain independent', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('one')]), h);
  const direct = root.querySelector('[data-workspace-direct]') as HTMLButtonElement;
  expect(direct.parentElement?.matches('[data-workspace]')).toBe(true);
  expect(direct.getAttribute('aria-label')).toBe('Open one in tunel');
  expect(direct.querySelector('button, a, input')).toBeNull();
  direct.click();
  expect(h.onOpenModel).toHaveBeenCalledExactlyOnceWith('one');
  (root.querySelector('[data-bell]') as HTMLButtonElement).click();
  expect(h.onSetNotify).toHaveBeenCalledExactlyOnceWith('one', true);
  expect(h.onOpenModel).toHaveBeenCalledOnce();

  renderWorkspaces(root, groupWorkspaces([row('a'), row('b')]), h);
  expect(root.querySelector('[data-workspace] > button')).toBeNull();
  (root.querySelector('[data-resident-open="b"]') as HTMLButtonElement).click();
  expect(h.onOpenModel).toHaveBeenLastCalledWith('b');

  renderWorkspaces(root, groupWorkspaces([row('a'), row('b'), row('c')]), h);
  expect(root.querySelector('[data-workspace] > button')).toBeNull();
});

test('a resident waiting on the operator keeps its existing workspace status affordance', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([
    row('waiting', { name: 'Needs a decision', pending_approvals: 1 }),
  ]), h);
  const entry = root.querySelector('[data-resident="waiting"]') as HTMLElement;
  expect(entry.textContent).toContain('Waiting for you');
  renderWorkspaces(root, groupWorkspaces([
    row('clear', { name: 'No decision', pending_approvals: 0 }),
  ]), h);
  expect(root.querySelector('[data-resident="clear"]')?.textContent).not.toContain('Waiting for you');
});

test('residents with the same directory get distinct notification labels from their normalized names', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([
    row('a', { name: 'Build reviewer', dir: '/work/shared' }),
    row('b', { name: 'Release reviewer', dir: '/work/shared' }),
  ]), h);
  expect(root.querySelector('[data-resident="a"] [data-bell]')?.getAttribute('aria-label'))
    .toBe('Notify me about Build reviewer');
  expect(root.querySelector('[data-resident="b"] [data-bell]')?.getAttribute('aria-label'))
    .toBe('Notify me about Release reviewer');
});

test('inline-two keeps ineligible rows visible under the landing Edit and confirms a plural selection honestly', () => {
  const stopped = row('stopped', { state: 'stopped', name: 'Stopped' });
  const running = row('running', { state: 'running', name: 'Running' });
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([stopped, running]), h, { allModels: [stopped, running] } as never);
  const edit = root.querySelector('[data-edit-residents]') as HTMLButtonElement;
  expect(edit?.textContent).toBe('Edit');
  edit.click();
  expect(h.onBulkEdit).toHaveBeenCalledWith({ kind: 'all' });

  let bulk = enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
    { kind: 'all' });
  bulk = toggleBulkSelection(bulk, stopped.id, [stopped, running]);
  renderWorkspaces(root, groupWorkspaces([stopped, running]), h, { bulkRemoval: bulk, allModels: [stopped, running] } as never);
  expect((root.querySelector('[data-bulk-select="stopped"]') as HTMLInputElement).checked).toBe(true);
  expect((root.querySelector('[data-bulk-select="running"]') as HTMLInputElement)?.disabled).toBe(true);
  expect(root.querySelector('[data-resident="running"]')).not.toBeNull();
  const selectAll = root.querySelector('[data-select-all]') as HTMLButtonElement;
  selectAll.click();
  expect(h.onBulkSelectAll).toHaveBeenCalled();
  const remove = root.querySelector('[data-forget-many]') as HTMLButtonElement;
  expect(remove?.textContent).toBe('Remove (1)');
  remove.click();
  expect(h.onBulkConfirm).toHaveBeenCalled();

  renderWorkspaces(root, groupWorkspaces([stopped, running]), h, {
    bulkRemoval: { ...bulk, confirming: true }, allModels: [stopped, running],
  } as never);
  const confirmation = root.querySelector('[data-bulk-confirmation]');
  expect(confirmation?.querySelector('p')).toBeNull();
  expect((root.querySelector('[data-bulk-cancel]') as HTMLButtonElement)?.textContent).toBe('Cancel');
  expect((root.querySelector('[data-bulk-confirm-send]') as HTMLButtonElement)?.textContent).toBe('Remove 1 resident');
  (root.querySelector('[data-bulk-cancel]') as HTMLButtonElement).click();
  expect(h.onBulkCancel).toHaveBeenCalled();
  (root.querySelector('[data-bulk-confirm-send]') as HTMLButtonElement).click();
  expect(h.onBulkSend).toHaveBeenCalled();
});

test('acknowledged successes and state-race refusals stay visible but cannot be selected again', () => {
  const succeeded = row('succeeded', { state: 'stopped' });
  const raced = row('raced', { state: 'stopped' });
  const bulk = {
    ...enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
      { kind: 'all' as const }),
    request: { nonce: 'bulk-1', modelIds: ['succeeded', 'raced'], state: 'acknowledged' as const },
    outcomes: new Map([['succeeded', 'forgotten'], ['raced', 'running']]),
  };
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([succeeded, raced]), h, {
    bulkRemoval: bulk, allModels: [succeeded, raced],
  });
  expect(root.querySelector('[data-resident="succeeded"]')).not.toBeNull();
  expect(root.querySelector('[data-resident="raced"]')).not.toBeNull();
  expect(root.querySelector('[data-bulk-status]')?.textContent)
    .toBe('1 not removed. raced is running.');
  expect((root.querySelector('[data-bulk-select="succeeded"]') as HTMLInputElement).disabled).toBe(true);
  expect((root.querySelector('[data-bulk-select="raced"]') as HTMLInputElement).disabled).toBe(true);
  expect((root.querySelector('[data-select-all]') as HTMLButtonElement).disabled).toBe(true);
});

test('an eligible refusal remains accurately described after the operator deselects it', () => {
  const stopped = row('still-eligible', { state: 'stopped', name: 'Build session' });
  const workspace = groupWorkspaces([
    stopped,
    row('other-a'),
    row('other-b'),
  ])[0]!;
  const bulk = {
    ...enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
      { kind: 'all' as const }),
    request: { nonce: 'bulk-eligible', modelIds: [stopped.id], state: 'acknowledged' as const },
    outcomes: new Map([[stopped.id, 'in-use']]),
  };
  const root = document.createElement('div');
  renderWorkspaces(root, [workspace], h, { bulkRemoval: bulk, allModels: workspace.residents });

  const status = root.querySelector('[data-bulk-status]')?.textContent ?? '';
  expect(status).toBe('1 not removed. Build session is open in a terminal.');
});

// Reuse landing outcome wording for selection status. Full success
// needs no status because its rows disappear. Refusals and unanswered
// requests need the same explanation in both locations.
test('the selection status line says nothing on success and the landing\'s words otherwise', () => {
  const a = row('alpha', { state: 'stopped', name: 'Alpha' });
  const b = row('beta', { state: 'stopped', name: 'Beta' });
  const armed = enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
    { kind: 'all' as const });
  const status = (bulk: object) => {
    const root = document.createElement('div');
    renderWorkspaces(root, groupWorkspaces([a, b]), h, { bulkRemoval: bulk, allModels: [a, b] } as never);
    return root.querySelector('[data-bulk-status]')?.textContent ?? null;
  };
  const request = (state: 'pending' | 'acknowledged' | 'unacknowledged') =>
    ({ nonce: 'bulk-words', modelIds: ['alpha', 'beta'], state });
  expect(status({ ...armed, request: request('pending') })).toBe('Removing…');
  expect(status({ ...armed, request: request('acknowledged'),
    outcomes: new Map([['alpha', 'forgotten'], ['beta', 'forgotten']]) })).toBeNull();
  expect(status({ ...armed, request: request('acknowledged'),
    outcomes: new Map([['alpha', 'forgotten']]) })).toBe('1 not removed. Beta got no answer.');
  expect(status({ ...armed, request: request('unacknowledged') })).toBe('No answer. Check the list.');
  for (const outcomes of [new Map([['alpha', 'forgotten'], ['beta', 'busy']]), new Map([['beta', 'failed']])]) {
    expect(status({ ...armed, request: request('acknowledged'), outcomes }))
      .not.toMatch(/server|resident record|trace|acknowledged|eligible|selected/i);
  }
});

test('selection rerender restores keyboard focus to the same resident checkbox', () => {
  const residents = [
    row('first', { state: 'stopped' }),
    row('second', { state: 'stopped' }),
  ];
  const root = document.createElement('div');
  const scope = { kind: 'all' as const };
  const active = {
    ...enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() }, scope),
    selected: new Set(['first']),
  };
  document.body.appendChild(root);
  renderWorkspaces(root, groupWorkspaces(residents), h, { bulkRemoval: active, allModels: residents });
  (root.querySelector('[data-bulk-select="first"]') as HTMLButtonElement).focus();
  expect(document.activeElement).toBe(root.querySelector('[data-bulk-select="first"]'));

  const deselected = { ...active, selected: new Set<string>() };
  renderWorkspaces(root, groupWorkspaces(residents), h, { bulkRemoval: deselected, allModels: residents });

  expect(document.activeElement).toBe(root.querySelector('[data-bulk-select="first"]'));
});

test('focus capture belongs to the container document, not a process-global constructor', () => {
  const root = document.createElement('div');
  const first = document.createElement('input');
  first.setAttribute('data-bulk-select', 'first');
  root.appendChild(first);
  document.body.appendChild(root);
  first.focus();

  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  Reflect.deleteProperty(globalThis, 'HTMLElement');
  try {
    const restore = captureBulkSelectionFocus(root);
    const replacement = document.createElement('input');
    replacement.setAttribute('data-bulk-select', 'first');
    root.replaceChildren(replacement);
    restore();
    expect(document.activeElement).toBe(replacement);
  } finally {
    if (descriptor !== undefined) Object.defineProperty(globalThis, 'HTMLElement', descriptor);
  }
});

test('selection controls use checkbox state without a redundant pressed state', () => {
  const residents = [row('first', { state: 'stopped' }), row('second', { state: 'stopped' })];
  const bulk = {
    ...enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
      { kind: 'all' as const }),
    selected: new Set(['first']),
  };
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(residents), h, { bulkRemoval: bulk, allModels: residents });

  // Use native checkbox state without redundant ARIA state.
  const control = root.querySelector('[data-bulk-select="first"]') as HTMLInputElement;
  expect(control.type).toBe('checkbox');
  expect(control.checked).toBe(true);
  expect(control.hasAttribute('role')).toBe(false);
  expect(control.hasAttribute('aria-checked')).toBe(false);
  expect(control.hasAttribute('aria-pressed')).toBe(false);
});

test('workspace home preserves deploy/status feedback and notification callbacks', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const workspace = groupWorkspaces([row('a', { dir: '/work/tunel', name: 'Build' })]);
  const deploy: DeployOverlayView = {
    card: {
      request_id: 'req-home', bundle_sha256: 'ab'.repeat(32), serial: 3,
      targets: [{ name: 'tunneld', bytes: 1024 }], staged_at: 1, expires_at: 100_000,
      provenance: 'test fixture',
    },
  };
  renderWorkspaces(root, workspace, h, {
    connState: 'live',
    list: {
      editing: false, confirming: null, notify: new Set(['a']), canReceiveAlerts: false,
      frameError: true, refusals: [{ command: 'launch', because: 'missing_field', at: 1 }],
      forget: { modelId: 'a', state: 'acknowledged', result: 'failed' },
    },
    deploy, now: 2,
  });
  expect(root.querySelector('[data-deploy-request="req-home"]')?.getAttribute('aria-label')).toBe('Deploy approval');
  expect(root.querySelector('[data-frame-error]')).not.toBeNull();
  expect(root.querySelector('[data-refusals]')).not.toBeNull();
  expect(root.querySelector('[data-forget-notice]')).not.toBeNull();
  expect(root.querySelector('[data-alerts-blocked]')).not.toBeNull();

  const bell = root.querySelector('[data-resident="a"] [data-bell]') as HTMLButtonElement;
  expect(bell.getAttribute('aria-label')).toBe('Stop notifying me about Build');
  bell.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('a', false);

  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.focus();
  pin.value = '1234';
  pin.dispatchEvent(new Event('input'));
  const previousDeploy = root.querySelector('[data-deploy-request="req-home"]');
  renderWorkspaces(root, workspace, h, { connState: 'live', deploy, now: 3 });
  expect(root.querySelector('[data-deploy-request="req-home"]')).toBe(previousDeploy);
  expect(root.querySelector('[data-deploy-pin]')).toBe(pin);
  expect(document.activeElement).toBe(pin);
  expect(pin.value).toBe('1234');
  (root.querySelector('[data-deploy-submit]') as HTMLButtonElement).click();
  expect(h.onDeployApprove).toHaveBeenCalledWith('req-home', '1234');
});

test('a three-resident card keeps each resident\'s notification label and callback', () => {
  const root = document.createElement('div');
  const workspace = groupWorkspaces([row('a', { dir: '/work/tunel', name: 'Build' }), row('b'), row('c')])[0]!;
  renderWorkspaces(root, [workspace], h, {
    connState: 'live', list: { editing: false, confirming: null, notify: new Set(), canReceiveAlerts: true },
  });
  const bell = root.querySelector('[data-resident="a"] [data-bell]') as HTMLButtonElement;
  expect(bell.getAttribute('aria-label')).toBe('Notify me about Build');
  bell.click();
  expect(h.onSetNotify).toHaveBeenCalledWith('a', true);
});

// Replace the new resident button text with a plus symbol.
test('launch is a compact + in the toolbar corner whose accessible name still says what it does', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('one')]), h);
  const launch = root.querySelector('[data-new-resident]') as HTMLButtonElement;
  expect(launch.textContent?.trim()).not.toMatch(/resident/i);
  expect(launch.getAttribute('aria-label')).toBe('New resident');
  expect(launch.title).toBe('New resident');
  expect(launch.querySelector('svg[aria-hidden="true"]')).not.toBeNull();
  // Check geometry through stylesheet rules, not inline sizing.
  expect(launch.getAttribute('style')).toBeNull();
  expect(launch.classList.contains('workspace-new')).toBe(true);
  expect(launch.closest('.workspaces-toolbar')).not.toBeNull();
  launch.click();
  expect(h.onOpenBrowser).toHaveBeenCalledOnce();
});

// Edit occupied a whole row like the old new-resident button and was repeated per
// workspace. Use one smaller button at the top right for all workspaces.
test('the landing has one compact Edit in the top-right action area and none inside any workspace card', () => {
  const rows = [
    row('a'), row('b', { name: 'Old build', state: 'stopped' }),
    row('c', { workspace_id: 'ws-b', workspace_label: 'other', state: 'stopped' }),
    row('d', { workspace_id: 'ws-c', workspace_label: 'crowded' }),
    row('e', { workspace_id: 'ws-c', workspace_label: 'crowded' }),
    row('f', { workspace_id: 'ws-c', workspace_label: 'crowded', state: 'stopped' }),
  ];
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h, { allModels: rows });
  const edits = root.querySelectorAll('[data-edit-residents]');
  expect(edits).toHaveLength(1);
  const edit = edits[0] as HTMLButtonElement;
  expect(edit.textContent).toBe('Edit');
  expect(edit.closest('.workspaces-top-actions')).not.toBeNull();
  expect(edit.nextElementSibling).toBe(root.querySelector('[data-open-settings]'));
  // Edit is the shared text button and the gear the shared icon button,
  // sized by their classes. Mutation: put back Edit's inline size.
  expect(edit.className).toBe('btn--text');
  expect(edit.getAttribute('style')).toBeNull();
  expect(root.querySelector('[data-open-settings]')?.classList.contains('icon-btn')).toBe(true);
  expect(root.querySelector('[data-workspace] [data-edit-residents]')).toBeNull();
  expect(root.querySelector('[data-workspace] .bulk-removal-controls')).toBeNull();
  edit.click();
  expect(h.onBulkEdit).toHaveBeenCalledWith({ kind: 'all' });

  const selecting = enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() }, { kind: 'all' });
  renderWorkspaces(root, groupWorkspaces(rows), h, { allModels: rows, bulkRemoval: selecting });
  const done = root.querySelector('[data-bulk-done]') as HTMLButtonElement;
  expect(done.textContent).toBe('Done');
  expect(done.closest('.workspaces-top-actions')).not.toBeNull();
  expect(root.querySelectorAll('[data-bulk-done]')).toHaveLength(1);
  expect(root.querySelector('[data-workspace] [data-bulk-done]')).toBeNull();
  // Selection applies across workspaces through one landing toolbar.
  expect(root.querySelectorAll('[data-select-all]')).toHaveLength(1);
  const selectable = Array.from(root.querySelectorAll('[data-bulk-select]'))
    .filter((control) => !(control as HTMLButtonElement).disabled)
    .map((control) => control.getAttribute('data-bulk-select'));
  expect(selectable.sort()).toEqual(['b', 'c', 'f']);
  (root.querySelector('[data-bulk-select="f"]') as HTMLButtonElement).click();
  expect(h.onBulkToggle).toHaveBeenCalledWith('f');
  done.click();
  expect(h.onBulkExit).toHaveBeenCalledOnce();
});

// After Edit, select residents with checkboxes instead of buttons with text.
test('a selection control is a real checkbox named for its resident, with no words of its own', () => {
  const stopped = row('stopped', { state: 'stopped', name: 'Old build' });
  const running = row('running', { state: 'running', name: 'Busy' });
  const rows = [stopped, running];
  const bulk = toggleBulkSelection(enterBulkSelection(
    { active: false, selected: new Set(), confirming: false, outcomes: new Map() }, { kind: 'all' },
  ), 'stopped', rows);
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h, { bulkRemoval: bulk, allModels: rows });
  const box = root.querySelector('[data-bulk-select="stopped"]') as HTMLInputElement;
  expect(box.tagName).toBe('INPUT');
  expect(box.type).toBe('checkbox');
  expect(box.checked).toBe(true);
  expect(box.getAttribute('aria-label')).toBe('Old build');
  expect(box.hasAttribute('role')).toBe(false);
  expect(box.hasAttribute('aria-checked')).toBe(false);
  const label = box.closest('label') as HTMLLabelElement;
  expect(label.classList.contains('bulk-row-select')).toBe(true);
  expect(label.textContent?.trim()).toBe('');
  expect(root.textContent).not.toMatch(/\bSelected\b|\bSelect\b(?! all)/);
  // This assertion checks the declared 44px square. The device gate
  // measures the actual hit area.
  expect(APP_CSS).toMatch(/\.bulk-row-select\{[^}]*width:44px;height:44px/);
  box.click();
  expect(h.onBulkToggle).toHaveBeenCalledWith('stopped');
  const busy = root.querySelector('[data-bulk-select="running"]') as HTMLInputElement;
  expect(busy.disabled).toBe(true);
  expect(busy.checked).toBe(false);
});

// Allow removal of all stopped residents. List sub-agents in Spawned rather than
// on the landing.
// Removing a stopped root includes finished descendants. Keep those
// rows in Spawned and explain the count in the root's metadata.
test('in Edit, a stopped root lists no subtree, says how many go with it, and a tick selects the whole tree', () => {
  const rows = [
    row('root', { state: 'stopped', name: 'Root' }),
    row('kid', { state: 'stopped', name: 'Kid', parent_id: 'root', origin: 'tunel-spawned' }),
    row('grandkid', { state: 'stopped', name: 'Grandkid', parent_id: 'kid', origin: 'tunel-spawned' }),
    row('task', { state: 'running', name: 'Task', parent_id: 'root', origin: 'native', execution_kind: 'native', native_state: 'detached' }),
    row('blocked', { state: 'stopped', name: 'Blocked root' }),
    row('busy', { state: 'running', name: 'Busy child', parent_id: 'blocked', origin: 'tunel-spawned' }),
  ];
  const groups = groupWorkspaces(rows);
  const root = document.createElement('div');
  const armed = enterBulkSelection(
    { active: false, selected: new Set(), confirming: false, outcomes: new Map() }, { kind: 'all' },
  );
  renderWorkspaces(root, groups, h, { bulkRemoval: armed, allModels: rows });
  expect(root.querySelector('[data-resident-tree]')).toBeNull();
  expect(root.querySelector('[data-resident-child]')).toBeNull();
  for (const id of ['kid', 'grandkid', 'task', 'busy']) {
    expect(root.querySelector(`[data-bulk-select="${id}"]`), `${id} has no box of its own`).toBeNull();
  }
  expect(root.querySelector('[data-resident-meta="root"]')?.textContent)
    .toBe('Claude · Stopped · Removes 3 sub-agents too');
  const rootBox = root.querySelector('[data-bulk-select="root"]') as HTMLInputElement;
  expect(rootBox.disabled).toBe(false);
  rootBox.click();
  expect(h.onBulkToggle).toHaveBeenCalledWith('root');

  const picked = toggleBulkSelection(armed, 'root', rows);
  renderWorkspaces(root, groups, h, { bulkRemoval: picked, allModels: rows });
  expect((root.querySelector('[data-bulk-select="root"]') as HTMLInputElement).checked).toBe(true);
  expect(root.querySelector('[data-forget-many]')?.textContent).toBe('Remove (1)');

  // A live descendant must disable removal with a visible, accessible reason.
  const blocked = root.querySelector('[data-bulk-select="blocked"]') as HTMLInputElement;
  expect(blocked.disabled).toBe(true);
  const reason = root.querySelector(`#${blocked.getAttribute('aria-describedby')}`);
  expect(reason?.textContent).toBe('Can’t remove: “Busy child” is still active');
  expect(reason?.matches('[data-bulk-blocker="blocked"]')).toBe(true);

  renderWorkspaces(root, groups, h, { bulkRemoval: { ...picked, confirming: true }, allModels: rows });
  expect(root.querySelector('[data-bulk-confirm-send]')?.textContent).toBe('Remove 1 resident');
});

// The new-resident plus button must be square with limited corner rounding.
test('the + is drawn from the stylesheet as a 44px square with an 8px corner', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('one')]), h);
  const launch = root.querySelector('[data-new-resident]') as HTMLButtonElement;
  expect(launch.getAttribute('style'), 'geometry lives in app.css, not inline').toBeNull();
  expect(launch.getAttribute('aria-label')).toBe('New resident');
  expect(APP_CSS).toMatch(/\.workspace-new\{[^}]*width:44px;height:44px;[^}]*border-radius:8px/);
});

test('a running root lists no subtree in Edit and says to stop it; its sub-agents belong to its Spawned pane', () => {
  const rows = [
    row('live', { state: 'running', name: 'Live root' }),
    row('live-kid', { state: 'stopped', name: 'Kid', parent_id: 'live', origin: 'tunel-spawned' }),
    row('done', { state: 'stopped', name: 'Done root' }),
    row('done-kid', { state: 'stopped', name: 'Done kid', parent_id: 'done', origin: 'tunel-spawned' }),
  ];
  const armed = enterBulkSelection(
    { active: false, selected: new Set(), confirming: false, outcomes: new Map() }, { kind: 'all' },
  );
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rows), h, { bulkRemoval: armed, allModels: rows });
  expect(root.querySelector('[data-resident-tree]')).toBeNull();
  expect(root.querySelector('[data-bulk-select="live-kid"]')).toBeNull();
  expect(root.querySelector('[data-resident-meta="live"]')?.textContent).toBe('Claude · Running · Stop it to remove');
  expect(root.querySelector('[data-resident-meta="done"]')?.textContent).toBe('Claude · Stopped · Removes 1 sub-agent too');
});

// A current resident's name sometimes wrapped vertically, and metadata left its
// final word `you` alone on a line. Keep names horizontal and metadata phrases intact.
// Group metadata into unbreakable parts so names and phrases such as
// Waiting for you cannot fragment into isolated words.
test('the grey line of a resident is drawn in whole parts on the landing', () => {
  const petunio = row('petunio', { name: 'Petunio', pending_approvals: 1, capabilities: { coordinator: true } });
  const landing = document.createElement('div');
  renderWorkspaces(landing, groupWorkspaces([petunio]), h, { connState: 'live' } as never);
  const meta = landing.querySelector('.resident-meta');
  expect(meta?.textContent).toBe('Claude \u00b7 Coordinator \u00b7 Running \u00b7 Waiting for you');
  expect(meta?.querySelectorAll('.meta-part').length).toBe(4);
});
