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
  // The kill freezes, signals, thaws and polls until the unit is positively
  // gone, so the phone can be looking at this row for the whole of it. A row
  // that still says `Running` through a kill the server already accepted is
  // the kill switch appearing not to have worked, which is the failure this
  // system fears most.
  const root = render([row({ stopping: true })]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.getAttribute('data-state')).toBe('stopping');
  expect(p.textContent).toBe('Stopping…');
});

test('a stopping row keeps the filled dot, because it has not stopped yet', () => {
  // The dot is filled for a live state and a hollow ring otherwise, so the
  // two differ by shape as well as by colour. A resident being killed is
  // still up: a hollow dot would claim the death this side cannot confirm.
  const root = render([row({ stopping: true })]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.className).toContain('is-live');
  expect(p.querySelector('.dot')!.className).not.toContain('is-hollow');
});

test('a stopping row stays under Running, wherever the record has got to', () => {
  // The mark outlives the record's own move: the kill confirms, the state is
  // written, and the clear follows. A publish landing in between carries
  // `stopped` and a stop still in flight, and filing that under Stopped would
  // drop the row out from under the operator's finger mid-kill.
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
  // Without it, a kill that is working slowly and a kill switch that is
  // broken look identical from the phone. The sentence is passed through
  // rather than mapped to one chosen here: the server is the only side that
  // looked at the unit.
  const root = render([row({ stopping: true, stopping_note: 'waiting for a child process to exit' })]);
  const note = root.querySelector('[data-model="tunel-2f3a"] [data-stopping-note]') as HTMLElement;
  expect(note.textContent).toContain('waiting for a child process to exit');
});

test('a row with nothing holding it up grows no note at all', () => {
  // The negative half of the test above: an unconditional line would pass it
  // while putting a blank sentence under every session on the screen.
  const root = render([row({ stopping: true }), row({ id: 'quiet-1', state: 'stopped' })]);
  expect(root.querySelector('[data-model="tunel-2f3a"] [data-stopping-note]')).toBeNull();
  expect(root.querySelector('[data-model="quiet-1"] [data-stopping-note]')).toBeNull();
});

test('a row nobody is stopping is untouched by any of this', () => {
  // The field is absent on every server that predates it, and absent must be
  // exactly what every build before this one drew.
  const root = render([row()]);
  const p = pill(root, 'tunel-2f3a');
  expect(p.getAttribute('data-state')).toBe('running');
  expect(p.textContent).toBe('Running');
});

test('a lost link still refuses to make a live claim about a stopping row', () => {
  // What this device last heard may be stale, so the pill reads as history.
  // `Stopping…` is a claim about right now and must not survive the link
  // that would have carried its outcome.
  const root = document.createElement('div');
  renderModelList(root, [row({ stopping: true })], 'reconnecting', h,
    undefined, undefined, NOW, listView());
  expect(pill(root, 'tunel-2f3a').textContent).toBe('Was running');
});

test('a removal refused by an attached process does not tell the operator to stop it', () => {
  // The record already says `stopped`; the refusal comes from a shim still
  // connected to it. Answering with the sentence for a running session sends
  // the operator to a Stop they have already used, and contradicts the label
  // on the row beside it.
  const f = { modelId: 'm1', state: 'acknowledged' as const, result: 'attached' };
  const text = forgetStatusText(f, 'tunel');
  expect(text).toBe('A process is still attached. Wait for it to stop.');
  expect(text).not.toContain('Stop it first');
  // A halt, not a pending state: nothing more is coming to change it.
  expect(forgetBannerClass(f)).toBe('is-halt');
});

// ## The other screen: the conversation's own header
//
// Everything above is the list row, which has drawn `Stopping…` since the flag
// existed. The complaint the tests below answer is that the header did not, so
// the row and the header disagreed for as long as the kill took.
//
// **This is the shallow half of that claim, and it is not the instrument.** The
// header's state is composed from the activity row up in `app.ts`, and every
// assertion here hands `renderSession` a flag by hand — so a build where
// `app.ts` never reads `row.stopping` passes every line below with the
// operator's screen unchanged. What these check is that the pill is drawn from
// the flag rather than from the state word, which no walkthrough can isolate
// because a real stop moves both at once. The end-to-end half is the
// `stopping-in-the-header` story in
// `pwa/test/walkthrough/stories-stop.test.ts`.

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null,
  resume: null, chat: null, ...over,
});

/** The pill in the session header, or null where the header draws none. */
const headerPill = (root: HTMLElement) =>
  root.querySelector('.state-slot .statepill') as HTMLElement | null;

test('a running session being killed says Stopping… in its own header', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);

  const p = headerPill(root);
  expect(p, 'a kill was in flight and the header drew no pill at all').not.toBeNull();
  // The word as well as the attribute: `data-state` is what a machine reads
  // and the label is what the operator does, and a pill carrying the right
  // attribute over the wrong text is the same disagreement one layer down.
  expect(p!.getAttribute('data-state')).toBe('stopping');
  expect(p!.textContent).toBe('Stopping…');
  // Filled, not hollow — the resident is still up, and the row beside it is
  // drawn the same way. The two screens agreeing is the whole point.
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
  // `stopping` absent means *no row to read it from*, not a kill. A default of
  // true would put `Stopping…` over every freshly launched resident for as
  // long as the map took to catch up.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: undefined }), h);
  expect(headerPill(root)).toBeNull();
});

test('the header pill is drawn from the flag, not from the state word', () => {
  // The two move together in a real stop, so this is the only layer that can
  // say which one the header reads. `handing-off` already drew a pill without
  // the flag; with the flag it must say `Stopping…`, the way the row does.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'handing-off' }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('handing-off');

  renderSession(root, 'm1', session({ stateWord: 'handing-off', stopping: true }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('stopping');
});

test('the header pill clears when the kill is over', () => {
  // Same shell, two renders: the header is refreshed in place rather than
  // rebuilt, so a pill appended once and never removed would pass a test that
  // only ever rendered the stopping state.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);
  expect(headerPill(root)).not.toBeNull();

  renderSession(root, 'm1', session({ stateWord: 'stopped', stopping: false }), h);
  expect(
    headerPill(root),
    'the header went on saying a kill was in flight after the resident was down',
  ).toBeNull();
});
