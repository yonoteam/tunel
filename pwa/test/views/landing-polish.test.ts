// @vitest-environment jsdom
// In landing edit mode, place checkboxes first, stack names above metadata,
// omit descendant lists and count ticked roots in the single-row toolbar and
// short confirmation. Use shared state words, hide zero-count indicators,
// show the linked state as a dot and allow dismissal of red and yellow messages.
import { test, expect, vi, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { groupWorkspaces } from '../../src/model/workspaces.js';
import {
  enterBulkSelection, toggleBulkSelection, initialBulkRemoval, type BulkRemovalState,
} from '../../src/model/bulk-removal.js';
import type { ActivityRow, NativeCapabilities } from '../../src/model/types.js';
import type { Handlers } from '../../src/views/types.js';
import { renderWorkspaces } from '../../src/views/workspaces.js';
import { LINK_WORDS } from '../../src/views/parts.js';
import { renderBulkRemovalControls } from '../../src/views/bulk-removal.js';

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');
const native: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};
function row(id: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, name: id, state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws-a', workspace_label: 'tunel', dir: '/work/tunel',
    origin: 'operator', capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
    native_capabilities: native, ...fields,
  };
}
const nativeChild = (id: string, parent: string, nativeState: string): ActivityRow => row(id, {
  origin: 'native', parent_id: parent, execution_kind: 'native', execution_owner_id: parent,
  authority_owner_id: parent, native_state: nativeState,
});
const h = new Proxy({}, { get: () => vi.fn() }) as unknown as Handlers;
beforeEach(() => document.body.replaceChildren());

const rows: ActivityRow[] = [
  row('reporter', { state: 'stopped', capabilities: { coordinator: true } }),
  nativeChild('explore', 'reporter', 'completed'),
  nativeChild('review', 'reporter', 'completed'),
  row('writer', { state: 'stopped', parent_id: 'reporter', origin: 'tunel-spawned' }),
  row('archivist', { state: 'stopped', harness: 'codex' }),
  row('builder', { state: 'stopped' }),
  nativeChild('lint', 'builder', 'running'),
  row('planner', { state: 'running' }),
  row('solo', { state: 'stopped' }),
  nativeChild('only', 'solo', 'completed'),
];
const armed = (scope: Parameters<typeof enterBulkSelection>[1] = { kind: 'all' }) =>
  enterBulkSelection(initialBulkRemoval, scope);
function landing(bulk?: BulkRemovalState, extra: object = {}): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderWorkspaces(root, groupWorkspaces(rows), h, { allModels: rows, bulkRemoval: bulk, connState: 'live', ...extra });
  return root;
}
const meta = (root: HTMLElement, id: string) =>
  root.querySelector(`[data-resident-meta="${id}"]`)?.textContent;

test('while selecting, the box is the row\'s first child and the bell is not drawn', () => {
  const root = landing(armed());
  for (const entry of Array.from(root.querySelectorAll('[data-resident]'))) {
    expect(entry.firstElementChild?.classList.contains('bulk-row-select'), entry.getAttribute('data-resident')!).toBe(true);
    expect(entry.querySelector('[data-bell]')).toBeNull();
  }
  expect(landing().querySelector('[data-resident="archivist"] [data-bell]')).not.toBeNull();
});

test('while selecting, name and meta are stacked in one column', () => {
  const root = landing(armed());
  const entry = root.querySelector('[data-resident="archivist"]') as HTMLElement;
  expect(entry.classList.contains('is-selecting')).toBe(true);
  const main = entry.querySelector('.workspace-resident-main') as HTMLElement;
  expect(Array.from(main.children).map((c) => c.className)).toEqual(['resident-name', 'resident-meta']);
  expect(APP_CSS).toMatch(/\.is-selecting \.workspace-resident-main[^{]*\{[^}]*flex-direction:column/);
  expect(APP_CSS).toMatch(/\.workspace-resident\.is-selecting[^{]*\{[^}]*flex-wrap:nowrap/);
});

test('a stopped root lists no descendants; its meta says how many go with it', () => {
  const root = landing(armed());
  expect(root.querySelector('[data-resident-tree]')).toBeNull();
  expect(root.querySelector('[data-resident-child]')).toBeNull();
  expect(root.querySelector('[data-bulk-select="explore"]')).toBeNull();
  expect(meta(root, 'reporter')).toBe('Claude · Coordinator · Stopped · Removes 3 sub-agents too');
  expect(meta(root, 'solo')).toBe('Claude · Stopped · Removes 1 sub-agent too');
  // Use a nonbreaking hyphen so sub-agent cannot wrap after sub-.
  expect(meta(root, 'solo')).toContain('sub-agent');
  expect(meta(root, 'archivist')).toBe('Codex · Stopped');
  expect(meta(landing(), 'reporter')).toBe('Claude · Coordinator · Stopped');
});

test('a blocked root says why in visible warn-coloured text', () => {
  const root = landing(armed());
  const entry = root.querySelector('[data-resident="builder"]') as HTMLElement;
  const line = entry.querySelector('[data-bulk-blocker]') as HTMLElement;
  expect(line.textContent).toBe('Can’t remove: “lint” is still active');
  expect(line.classList.contains('resident-blocked')).toBe(true);
  expect(APP_CSS).toMatch(/\.resident-blocked\{[^}]*color:var\(--warn\)/);
  expect(meta(root, 'builder')).toBe('Claude · Stopped');
  const box = root.querySelector('[data-bulk-select="builder"]') as HTMLInputElement;
  expect(box.type).toBe('checkbox');
  expect(box.disabled).toBe(true);
  expect(box.getAttribute('aria-label')).toBe('builder');
  expect(root.querySelector(`#${box.getAttribute('aria-describedby')}`)).toBe(line);
  expect(entry.querySelector('.vh')).toBeNull();
});

test('a blocked root whose name holds a space is quoted whole', () => {
  const rs = [row('root', { state: 'stopped' }), nativeChild('kid', 'root', 'running')];
  rs[1] = { ...rs[1]!, name: 'tunel 2' };
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces(rs), h, { allModels: rs, bulkRemoval: armed() });
  expect(root.querySelector('[data-bulk-blocker]')?.textContent).toBe('Can’t remove: “tunel 2” is still active');
});

test('a running root\'s meta says to stop it first', () => {
  const root = landing(armed());
  expect(meta(root, 'planner')).toBe('Claude · Running · Stop it to remove');
  expect(meta(landing(), 'planner')).toBe('Claude · Running');
});

test('the toolbar reads Select all and Remove (N), N counting the ticked residents, with no separate count', () => {
  // The selected set includes descendants, but the toolbar counts ticked roots.
  const two = toggleBulkSelection(toggleBulkSelection(armed(), 'reporter', rows), 'archivist', rows);
  expect(two.selected.size).toBe(5);
  const root = landing(two);
  const bar = root.querySelector('.bulk-removal-toolbar') as HTMLElement;
  expect(bar.querySelector('[data-select-all]')?.textContent).toBe('Select all');
  expect(bar.querySelector('[data-forget-many]')?.textContent).toBe('Remove (2)');
  expect(bar.querySelector('.bulk-selection-count')).toBeNull();
  expect(bar.textContent).not.toMatch(/selected/);
  expect(APP_CSS).toMatch(/\.bulk-removal-toolbar\{[^}]*flex-wrap:nowrap/);
  const scope = { kind: 'children' as const, parentId: 'reporter' };
  const pane = renderBulkRemovalControls(scope, rows, rows, armed(scope), h);
  expect(pane.querySelector('[data-select-all]')?.textContent).toBe('Select all');
  // Reuse Remove as Cancel while selection is empty so the operator
  // can exit without another button.
  expect(pane.querySelector('[data-forget-many]')?.textContent).toBe('Cancel');
  const ticked = renderBulkRemovalControls(scope, rows, rows, { ...armed(scope), selected: new Set(['writer']) }, h);
  expect(ticked.querySelector('[data-forget-many]')?.textContent).toBe('Remove (1)');
});

test('with nothing ticked the Remove button is Cancel and leaves the selection; a tick turns it back into Remove', () => {
  const onBulkExit = vi.fn();
  const onBulkConfirm = vi.fn();
  const handlers = { ...h, onBulkExit, onBulkConfirm } as unknown as Handlers;
  for (const scope of [{ kind: 'all' as const }, { kind: 'children' as const, parentId: 'reporter' }]) {
    onBulkExit.mockClear(); onBulkConfirm.mockClear();
    const empty = renderBulkRemovalControls(scope, rows, rows, armed(scope), handlers);
    const cancel = empty.querySelector('[data-forget-many]') as HTMLButtonElement;
    expect(cancel.textContent).toBe('Cancel');
    expect(cancel.disabled).toBe(false);
    expect(cancel.classList.contains('btn--halt-outline')).toBe(false);
    cancel.click();
    expect(onBulkExit).toHaveBeenCalledTimes(1);
    expect(onBulkConfirm).not.toHaveBeenCalled();
    expect(empty.querySelectorAll('.bulk-removal-toolbar button')).toHaveLength(3);
  }
  const ticked = renderBulkRemovalControls({ kind: 'children', parentId: 'reporter' }, rows, rows,
    { ...armed({ kind: 'children', parentId: 'reporter' }), selected: new Set(['writer']) }, handlers);
  const remove = ticked.querySelector('[data-forget-many]') as HTMLButtonElement;
  expect(remove.textContent).toBe('Remove (1)');
  expect(remove.classList.contains('btn--halt-outline')).toBe(true);
  expect(remove.getAttribute('style')).toBeNull();
  expect(remove.hasAttribute('data-bulk-exit')).toBe(false);
  remove.click();
  expect(onBulkConfirm).toHaveBeenCalledTimes(1);
});

// The red button already says what happens, so the panel asks no question.
// Mutation: put the question line back; the panel holds a paragraph.
test('the confirmation asks no question, and its button counts the ticked residents', () => {
  const picked = toggleBulkSelection(toggleBulkSelection(armed(), 'reporter', rows), 'archivist', rows);
  const root = landing({ ...picked, confirming: true });
  const panel = root.querySelector('[data-bulk-confirmation]') as HTMLElement;
  expect(panel.querySelectorAll('p')).toHaveLength(0);
  expect(panel.querySelector('[data-bulk-confirm-send]')?.textContent).toBe('Remove 2 residents');
  expect(panel.querySelector('[data-bulk-cancel]')?.textContent).toBe('Cancel');
  // The final confirm is the filled red button; Edit mode's Remove is the
  // red outline. Mutation: give the commit the outline class.
  expect(panel.querySelector('[data-bulk-confirm-send]')?.classList.contains('btn--halt')).toBe(true);

  // Count a selected root once even when its descendants will also be removed.
  const one = toggleBulkSelection(armed(), 'reporter', rows);
  const single = landing({ ...one, confirming: true });
  expect(single.querySelector('[data-bulk-confirmation] p')).toBeNull();
  expect(single.querySelector('[data-bulk-confirm-send]')?.textContent).toBe('Remove 1 resident');
});

test('the meta line uses the shared state words on the landing', () => {
  const rs = [
    row('a', { state: 'handed-off' }), row('b', { state: 'running' }),
    row('c', { state: 'starting' }), row('d', { state: 'stopped' }),
  ];
  const four = document.createElement('div');
  renderWorkspaces(four, groupWorkspaces(rs), h, {});
  expect(['a', 'b', 'c', 'd'].map((id) => meta(four, id)?.split(' · ')[1]))
    .toEqual(['Handed off', 'Running', 'Starting', 'Stopped']);
  const two = document.createElement('div');
  renderWorkspaces(two, groupWorkspaces(rs.slice(0, 2)), h, {});
  expect(meta(two, 'a')).toBe('Claude · Handed off');
  expect(meta(two, 'b')).toBe('Claude · Running');
});

test('an indicator whose count is zero is not drawn', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, groupWorkspaces([row('a'), row('b', { state: 'stopped' })]), h, {});
  const pills = Array.from(root.querySelectorAll('[data-indicator]')).map((p) => p.getAttribute('data-indicator'));
  expect(pills).toEqual(['residents', 'stopped']);
});

test('while linked the chip is a dot named Linked; a lost link keeps the red chip', () => {
  const root = landing();
  const link = root.querySelector('[data-link-state]') as HTMLElement;
  expect(link.textContent).toBe('');
  expect(link.getAttribute('aria-label')).toBe('Linked');
  expect(link.querySelector('.dot')).not.toBeNull();
  expect(link.classList.contains('is-linked')).toBe(true);
  expect(APP_CSS).toMatch(/\.workspaces-link\.is-linked\{[^}]*min-height:44px/);

  const lost = landing(undefined, { connState: 'reconnecting' });
  const chip = lost.querySelector('[data-link-state]') as HTMLElement;
  expect(chip.textContent).toBe('Reconnecting…');
  expect(chip.classList.contains('is-lost')).toBe(true);
  expect(chip.querySelector('.dot')).toBeNull();
  expect(chip.hasAttribute('aria-label')).toBe(false);
});

// Mutation: make `linkWord` return the state unchanged; the chip reads the raw state.
test('a link that is not paired reads as the table word, not the raw state', () => {
  const chip = landing(undefined, { connState: 'unpaired' }).querySelector('[data-link-state]') as HTMLElement;
  expect(chip.textContent).toBe(LINK_WORDS.unpaired);
  expect(chip.textContent).not.toBe('unpaired');
  expect(LINK_WORDS.unpaired).not.toBe(LINK_WORDS.reconnecting);
});

// Mutation: drop the singular branch in views/bulk-removal.ts; the count line
// for one sub-agent keeps the plural noun.
test('the bulk confirmation counts one finished sub-agent in the singular', () => {
  const picked = toggleBulkSelection(armed(), 'reporter', rows);
  const line = (n: number) => landing({ ...picked, confirming: true, finishedCount: n })
    .querySelector('[data-finished-removal-count]')!.textContent!;
  expect(line(1)).toBe(line(2).replace('2', '1').replace('sub-agents', 'sub-agent'));
});

function dismissOf(root: HTMLElement, sel: string): HTMLButtonElement {
  return root.querySelector(`${sel} [data-dismiss]`) as HTMLButtonElement;
}

test('the frame-error and alerts banners read short and can be dismissed', () => {
  const list = { editing: false, confirming: null, notify: new Set(['planner']), frameError: true, canReceiveAlerts: false };
  const root = landing(undefined, { list });
  expect(root.querySelector('[data-frame-error] .s-main')?.textContent).toBe('Couldn’t load some updates. Retrying.');
  expect(root.querySelector('[data-alerts-blocked] .s-main')?.textContent).toBe('Alerts are off. To turn them on allow notifications.');
  dismissOf(root, '[data-frame-error]').click();
  expect(root.querySelector('[data-frame-error]')).toBeNull();
  dismissOf(root, '[data-alerts-blocked]').click();
  // Uncorrelated conditions stay dismissed for the page lifetime.
  const again = landing(undefined, { list });
  expect(again.querySelector('[data-frame-error]')).toBeNull();
  expect(again.querySelector('[data-alerts-blocked]')).toBeNull();
});

test('the removal outcome and the refusals block can be dismissed', () => {
  const list = {
    editing: false, confirming: null, notify: new Set<string>(),
    forget: { modelId: 'archivist', state: 'acknowledged' as const, result: 'failed', nonce: 'f-1' },
    refusals: [{ command: 'launch', because: 'missing_field', at: 1 }],
  };
  const root = landing(undefined, { list, now: 2 });
  expect(root.querySelector('[data-forget-notice] .s-main')?.textContent).toBe('Couldn’t remove it. Try again.');
  dismissOf(root, '[data-forget-notice]').click();
  expect(root.querySelector('[data-forget-notice]')).toBeNull();
  const block = root.querySelector('[data-refusals]') as HTMLElement;
  expect(block.querySelectorAll('[data-dismiss]')).toHaveLength(1);
  renderWorkspaces(root, groupWorkspaces(rows), h, { allModels: rows, list, now: 3 });
  expect(root.querySelector('[data-refusals]')).toBe(block);
  expect(block.querySelectorAll('[data-dismiss]')).toHaveLength(1);
  dismissOf(root, '[data-refusals]').click();
  expect(root.querySelector('[data-refusals]')).toBeNull();
  renderWorkspaces(root, groupWorkspaces(rows), h, { allModels: rows, list, now: 4 });
  expect(root.querySelector('[data-refusals]')).toBeNull();
  renderWorkspaces(root, groupWorkspaces(rows), h, {
    allModels: rows, now: 5,
    list: { ...list, refusals: [...list.refusals, { command: 'launch', because: 'missing_field', at: 4 }] },
  });
  expect(root.querySelector('[data-refusals]')).not.toBeNull();
});

// Pending status and its later refusal share a nonce. A dismiss control
// on the pending line could hide that refusal, so informational lines
// must have no dismiss control.
test('a pending or informational single removal draws no dismiss control, and cannot hide the refusal after it', () => {
  const base = { editing: false, confirming: null, notify: new Set<string>() };
  for (const forget of [
    { modelId: 'archivist', state: 'pending' as const, nonce: 'f-2' },
    { modelId: 'archivist', state: 'acknowledged' as const, result: 'busy', nonce: 'f-2' },
  ]) {
    const root = landing(undefined, { list: { ...base, forget } });
    expect(root.querySelector('[data-forget-notice]'), forget.state).not.toBeNull();
    expect(root.querySelector('[data-forget-notice] [data-dismiss]'), forget.result ?? forget.state).toBeNull();
  }
  const refused = landing(undefined, { list: { ...base,
    forget: { modelId: 'archivist', state: 'acknowledged' as const, result: 'running', nonce: 'f-2' } } });
  expect(refused.querySelector('[data-forget-notice] .s-main')?.textContent)
    .toBe('It is running. Stop it first, then remove it.');
  expect(refused.querySelector('[data-forget-notice] [data-dismiss]')).not.toBeNull();
});

test('a dismissed removal refusal stays hidden, and the next ask\'s refusal shows again', () => {
  const base = { editing: false, confirming: null, notify: new Set<string>() };
  const refusal = (nonce: string) => ({ ...base,
    forget: { modelId: 'archivist', state: 'acknowledged' as const, result: 'unreachable', nonce } });
  const root = landing(undefined, { list: refusal('f-3') });
  dismissOf(root, '[data-forget-notice]').click();
  expect(landing(undefined, { list: refusal('f-3') }).querySelector('[data-forget-notice]')).toBeNull();
  expect(landing(undefined, { list: refusal('f-4') }).querySelector('[data-forget-notice]')).not.toBeNull();
});

test('a successful single removal draws no dismiss control', () => {
  const list = {
    editing: false, confirming: null, notify: new Set<string>(),
    forget: { modelId: 'archivist', state: 'acknowledged' as const, result: 'forgotten' },
  };
  const root = landing(undefined, { list });
  expect(root.querySelector('[data-forget-notice]')).not.toBeNull();
  expect(root.querySelector('[data-forget-notice] [data-dismiss]')).toBeNull();
});

test('the empty landing says how to start', () => {
  const root = document.createElement('div');
  renderWorkspaces(root, [], h, {});
  expect(root.querySelector('.workspace-empty')?.textContent).toBe('No residents yet. Tap + to start one.');
});

test('a launch notice is a red dismissible banner with the warn icon, keyed by its nonce', () => {
  const root = landing(undefined, { notice: { text: 'reporter not started: folder missing', key: 'n-1' } });
  const banner = root.querySelector('[data-launch-notice]') as HTMLElement;
  expect(banner.className).toBe('statusbanner is-halt');
  expect(banner.getAttribute('role')).toBe('status');
  expect(banner.querySelector('svg.i')).not.toBeNull();
  expect(banner.querySelector('.s-main')?.textContent).toBe('reporter not started: folder missing');
  dismissOf(root, '[data-launch-notice]').click();
  expect(landing(undefined, { notice: { text: 'reporter not started: folder missing', key: 'n-1' } })
    .querySelector('[data-launch-notice]')).toBeNull();
  expect(landing(undefined, { notice: { text: 'reporter not started: folder missing', key: 'n-2' } })
    .querySelector('[data-launch-notice]')).not.toBeNull();
});

test('a plain-string launch notice is keyed by its text', () => {
  const root = landing(undefined, { notice: 'plain words' });
  expect(root.querySelector('[data-launch-notice] .s-main')?.textContent).toBe('plain words');
  dismissOf(root, '[data-launch-notice]').click();
  expect(landing(undefined, { notice: 'plain words' }).querySelector('[data-launch-notice]')).toBeNull();
});

function settled(
  nonce: string, modelIds: string[], state: 'pending' | 'acknowledged' | 'unacknowledged',
  outcomes: [string, string][] = [], active = false,
): BulkRemovalState {
  return {
    ...initialBulkRemoval, active, scope: active ? { kind: 'all' } : undefined,
    request: { nonce, modelIds, state }, outcomes: new Map(outcomes),
  };
}

test('a refused bulk removal draws one dismissible banner once edit mode is left', () => {
  const root = landing(settled('b-1', ['archivist', 'planner'], 'acknowledged',
    [['archivist', 'forgotten'], ['planner', 'running']]));
  const banners = root.querySelectorAll('[data-bulk-outcome]');
  expect(banners).toHaveLength(1);
  const banner = banners[0] as HTMLElement;
  expect(banner.className).toBe('statusbanner is-halt');
  expect(banner.querySelector('.s-main')?.textContent).toBe('1 not removed. planner is running.');
  dismissOf(root, '[data-bulk-outcome]').click();
  expect(landing(settled('b-1', ['archivist', 'planner'], 'acknowledged',
    [['archivist', 'forgotten'], ['planner', 'running']])).querySelector('[data-bulk-outcome]')).toBeNull();
});

test('an unanswered bulk removal says so; success, pending and an active selection draw nothing', () => {
  expect(landing(settled('b-2', ['archivist'], 'unacknowledged')).querySelector('[data-bulk-outcome] .s-main')?.textContent)
    .toBe('No answer. Check the list.');
  expect(landing(settled('b-3', ['archivist'], 'acknowledged', [['archivist', 'forgotten']]))
    .querySelector('[data-bulk-outcome]')).toBeNull();
  expect(landing(settled('b-4', ['archivist'], 'pending')).querySelector('[data-bulk-outcome]')).toBeNull();
  expect(landing(settled('b-5', ['planner'], 'acknowledged', [['planner', 'running']], true))
    .querySelector('[data-bulk-outcome]')).toBeNull();
});

test('a bulk removal that was all busy reads as busy, and a missing answer is counted', () => {
  expect(landing(settled('b-6', ['archivist', 'solo'], 'acknowledged', [['archivist', 'busy'], ['solo', 'busy']]))
    .querySelector('[data-bulk-outcome] .s-main')?.textContent).toBe('Nothing removed. Busy. Try again.');
  expect(landing(settled('b-7', ['archivist', 'solo'], 'acknowledged', [['archivist', 'in-use']]))
    .querySelector('[data-bulk-outcome] .s-main')?.textContent)
    .toBe('2 not removed. archivist is open in a terminal. solo got no answer.');
});

test('a refused tree is reported once, by its root', () => {
  const tree = ['reporter', 'explore', 'review', 'writer'];
  expect(landing(settled('b-9', [...tree, 'archivist'], 'acknowledged',
    [...tree.map((id): [string, string] => [id, 'in-use']), ['archivist', 'forgotten']]))
    .querySelector('[data-bulk-outcome] .s-main')?.textContent)
    .toBe('1 not removed. reporter is open in a terminal.');
  expect(landing(settled('b-10', tree, 'acknowledged', [['explore', 'forgotten']]))
    .querySelector('[data-bulk-outcome] .s-main')?.textContent)
    .toBe('1 not removed. reporter got no answer.');
});

