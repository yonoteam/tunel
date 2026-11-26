// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { renderModelList, forgetStatusText, forgetBannerClass } from '../src/views/list.js';
import { renderSession, type SessionState } from '../src/views/session.js';
import type { ListView, ModelRow } from '../src/views/types.js';

const NOW = 1_700_000_000_000;

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(),
  onResume: vi.fn(), onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(),
  onApproval: vi.fn(), onDraftChanged: vi.fn(),
};

beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

const listView = (over: Partial<ListView> = {}): ListView =>
  ({ editing: false, confirming: null, notify: new Set(), ...over });

const row = (over: Partial<ModelRow> = {}): ModelRow => ({
  id: 'tunel-2f3a', state: 'running', last_activity: NOW - 8_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 3_600_000,
  harness: 'claude-code', ...over,
});

const render = (rows: ModelRow[]): HTMLElement => {
  const root = document.createElement('div');
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView());
  return root;
};

const pill = (root: HTMLElement, id: string) =>
  root.querySelector(`[data-model="${id}"] .statepill`) as HTMLElement;

test('a resident with a stop in flight says so, rather than reading as running', () => {
  // Freeze, signal, thaw and exit polling can take time. Show Stopping
  // after acceptance so the operator does not mistake the delay for a failed
  // kill switch while the server confirms termination.
  const root = render([row({ stopping: true })]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.getAttribute('data-state')).toBe('stopping');
  expect(p.textContent).toBe('Stopping…');
});

test('a stopping row keeps the filled dot, because it has not stopped yet', () => {
  // Shape must distinguish live from ended as well as colour. Until
  // termination is confirmed, a hollow dot would make an unsupported claim.
  const root = render([row({ stopping: true })]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.className).toContain('is-live');
  expect(p.querySelector('.dot')!.className).not.toContain('is-hollow');
});

test('a stopping row stays under Running, wherever the record has got to', () => {
  // A snapshot can arrive after stopped state is written but before the
  // stopping flag clears. Keep that row in Running until completion so it
  // cannot move beneath the operator's finger during the stop.
  const root = render([
    row({ id: 'live-1', state: 'running', stopping: true }),
    row({ id: 'settling-1', state: 'stopped', stopping: true }),
    row({ id: 'gone-1', state: 'stopped' }),
  ]);
  const heads = Array.from(root.querySelectorAll('[data-group]'));
  expect(heads.map((e) => e.getAttribute('data-group'))).toEqual(['running', 'stopped']);
  expect(heads[0]!.textContent).toContain('2');
  expect(heads[1]!.textContent).toContain('1');
  const running = root.querySelectorAll('[data-group="running"] + .rows [data-model]');
  expect(Array.from(running).map((e) => e.getAttribute('data-model')))
    .toEqual(['live-1', 'settling-1']);
});

test('a stop that will not finish says what is holding it, in the server’s words', () => {
  // A slow stop otherwise looks identical to a broken kill switch. Preserve
  // the server's note because only the server inspected the unit.
  const root = render([row({ stopping: true, stopping_note: 'waiting for a child process to exit' })]);
  const note = root.querySelector('[data-model="tunel-2f3a"] [data-stopping-note]') as HTMLElement;
  expect(note.textContent).toContain('waiting for a child process to exit');
});

test('a row with nothing holding it up grows no note at all', () => {
  // Positive-only coverage would accept an unconditional empty note under
  // every session. Check absence when no explanation is supplied.
  const root = render([row({ stopping: true }), row({ id: 'quiet-1', state: 'stopped' })]);
  expect(root.querySelector('[data-model="tunel-2f3a"] [data-stopping-note]')).toBeNull();
  expect(root.querySelector('[data-model="quiet-1"] [data-stopping-note]')).toBeNull();
});

test('a row nobody is stopping is untouched by any of this', () => {
  // Older servers omit the flag. Absence must preserve ordinary rendering.
  const root = render([row()]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.getAttribute('data-state')).toBe('running');
  expect(p.textContent).toBe('Running');
});

test('a lost link still refuses to make a live claim about a stopping row', () => {
  // After link loss, the last state may be stale. Do not present Stopping
  // as current without the connection that would report its outcome.
  const root = document.createElement('div');
  renderModelList(root, [row({ stopping: true })], 'reconnecting', h,
    undefined, undefined, NOW, listView());
  expect(pill(root, 'tunel-2f3a').textContent).toBe('Was running');
});

test('a removal refused by an attached process does not tell the operator to stop it', () => {
  // An attached shim can block removal of an already stopped resident.
  // Telling the operator to stop it again would contradict the row and offer
  // an action already completed.
  const f = { modelId: 'm1', state: 'acknowledged' as const, result: 'attached' };
  const text = forgetStatusText(f, 'tunel');
  expect(text).toBe('A process is still attached. Wait for it to stop.');
  expect(text).not.toContain('Stop it first');
  // This response ends the request; no pending outcome will replace it.
  expect(forgetBannerClass(f)).toBe('is-halt');
});

// The header must agree with the list's stopping state. These tests supply
// `stopping` directly, so they isolate rendering but cannot detect a missing
// activity-row projection in the app. A real stop changes both flag and state
// together, which cannot isolate flag precedence. The `stopping-in-the-header`
// story in `walkthrough/stories-stop.test.ts` checks the full path.

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null,
  resume: null, chat: null, ...over,
});

const headerPill = (root: HTMLElement) =>
  root.querySelector('.state-slot .statepill') as HTMLElement | null;

test('a running session being killed says Stopping… in its own header', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);

  const p = headerPill(root);
  expect(p, 'a kill was in flight and the header drew no pill at all').not.toBeNull();
  // Check visible text as well as `data-state`; a correct attribute can
  // coexist with a stale operator-facing label.
  expect(p!.getAttribute('data-state')).toBe('stopping');
  expect(p!.textContent).toBe('Stopping…');
  // Keep the live dot until termination, matching the list row.
  expect(p!.className).toContain('is-live');
  expect(p!.querySelector('.dot')!.className).not.toContain('is-hollow');
});

test('the header is silent for a running session with no kill in flight', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running' }), h);
  expect(
    headerPill(root),
    'an ordinary running session grew a pill; the action slot already says it is live',
  ).toBeNull();
});

test('a session with no activity row yet is not drawn as stopping', () => {
  // A missing activity row leaves `stopping` absent. Defaulting to true
  // would label every new resident Stopping until its map arrives.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: undefined }), h);
  expect(headerPill(root)).toBeNull();
});

test('the header pill is drawn from the flag, not from the state word', () => {
  // Real stops change state and flag together. Supply them independently
  // here to prove `stopping` overrides a state that already displays a pill.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'handing-off' }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('handing-off');

  renderSession(root, 'm1', session({ stateWord: 'handing-off', stopping: true }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('stopping');
});

test('the header pill clears when the kill is over', () => {
  // Render twice in the reused shell. Testing only stopping would accept
  // an implementation that appends the pill but never clears it.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);
  expect(headerPill(root)).not.toBeNull();

  renderSession(root, 'm1', session({ stateWord: 'stopped', stopping: false }), h);
  expect(
    headerPill(root),
    'the header went on saying a kill was in flight after the resident was down',
  ).toBeNull();
});
