// @vitest-environment jsdom
/** jsdom cannot measure the title's 44px target or sheet-row geometry. The
 * device layer measures those. */
import { modelSheetLine } from '../src/model/server-words.js';
import { test, expect, describe, vi, beforeEach } from 'vitest';
import { drawModelSheet, switchStatusText, NOTHING_REPORTED, switchStatusClass, type ModelSheetView } from '../src/views/model-sheet.js';
import { orderWheel } from '../src/model/launch-models.js';
import { WHEEL_ROW_PX } from '../src/views/model-wheel.js';
import { renderSessionFixture as renderSession } from './helpers/session-fixture.js';
import { pendingHarnessModel, reportedHarnessModel } from '../src/model/harness-model.js';
import type { HarnessModelSwitch } from '../src/model/types.js';
import type { ModelRow } from '../src/views/types.js';
import type { SessionState } from '../src/views/session.js';

function row(over: Partial<ModelRow> = {}): ModelRow {
  return { id: 'm1', state: 'running', last_activity: 0, harness: 'claude-code', ...over };
}

/** Claude offers aliases but reports full ids. Exact-match ticks cannot
 *  identify an alias, and switch completion must compare reported-id changes. */
const CLAUDE = row({
  harness_model: 'claude-opus-5',
  harness_models: ['opus', 'sonnet', 'haiku', 'fable'],
});

/** Codex offers and reports ids in the same vocabulary, allowing a tick
 *  when one offered id equals the reported id. */
const CODEX = row({
  harness: 'codex',
  harness_model: 'gpt-5.6-sol',
  harness_models: ['gpt-5.6-sol', 'gpt-5.6-terra'],
});

const sheetHandlers = { onSetHarnessModel: vi.fn(), onCloseModelPicker: vi.fn() };
beforeEach(() => { for (const f of Object.values(sheetHandlers)) f.mockClear(); });

/** Claude's catalogue by name: the moving `opus` resolves to the newest Opus,
 *  older models are offered by exact id. Order is Claude's, not the wheel's. */
const NAMED = row({
  harness_model: 'claude-opus-5-5',
  harness_models: ['opus', 'sonnet', 'haiku', 'claude-opus-4-8'],
  harness_model_entries: [
    { id: 'opus', label: 'Opus 5.5', resolved: 'claude-opus-5-5' },
    { id: 'sonnet', label: 'Sonnet 5.5', resolved: 'claude-sonnet-5-5' },
    { id: 'haiku', label: 'Haiku 5.5', resolved: 'claude-haiku-5-5' },
    { id: 'claude-opus-4-8', label: 'Opus 4.8' },
  ],
});

/** Draw into a host in the document, as the session screen does: the wheel
 *  centres through `scrollTop`, which browsers apply only to laid-out nodes. */
function attachedHost(): HTMLElement {
  const host = document.createElement('div');
  document.body.append(host);
  return host;
}
const sheet = (v: ModelSheetView, host: HTMLElement = attachedHost()): HTMLElement =>
  drawModelSheet(host, v, sheetHandlers);
const wheelRows = (s: HTMLElement) =>
  [...s.querySelectorAll<HTMLElement>('[data-wheel-row]')].map((r) => r.dataset.wheelRow);
const wheelLabels = (s: HTMLElement) =>
  [...s.querySelectorAll<HTMLElement>('[data-wheel-row]')].map((r) => r.textContent);
const centred = (s: HTMLElement) =>
  s.querySelector<HTMLElement>('[data-wheel-row][data-centred]')?.dataset.wheelRow;
const scroller = (s: HTMLElement) => s.querySelector('[data-model-wheel]') as HTMLElement;

describe('the sheet', () => {
  // Mutation: draw one button per offered model again. The wheel is missing.
  test('holds the launch wheel, one row per model, by name, in the launch order', () => {
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-opus-5-5' });
    expect(s.querySelector('[data-model-sheet] [data-model-wheel]')).not.toBeNull();
    const entries = NAMED.harness_model_entries!.map(({ id, label }) => ({ id, label }));
    expect(wheelRows(s)).toEqual(orderWheel(entries, []).rows.map((r) => r.id));
    expect(wheelLabels(s)).toEqual(['Haiku 5.5', 'Opus 4.8', 'Opus 5.5', 'Sonnet 5.5']);
    expect(s.querySelectorAll('[data-harness-model]')).toHaveLength(0);
    expect(s.querySelector('.model-tick')).toBeNull();
    expect(s.querySelector('[data-model-current]')).toBeNull();
  });

  // Mutation: send the first row instead of `centredId()`. The wrong id is sent.
  test('Switch sends the centred model, in the harness’s own words', () => {
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-opus-5-5' });
    const go = s.querySelector('[data-model-sheet] [data-model-sheet-switch]') as HTMLButtonElement;
    expect(go.tagName).toBe('BUTTON');
    expect(go.textContent).toBe('Switch');
    expect(go.classList.contains('btn--accent')).toBe(true);
    expect(go.classList.contains('btn--wide')).toBe(true);
    scroller(s).scrollTop = wheelRows(s).indexOf('sonnet') * WHEEL_ROW_PX;
    go.click();
    expect(sheetHandlers.onSetHarnessModel).toHaveBeenCalledWith('m1', 'sonnet');
    expect(sheetHandlers.onSetHarnessModel).toHaveBeenCalledTimes(1);
  });

  // Mutation: match only on `id`. The wheel opens on the first row.
  test('opens on the running model, found by the id it resolves to, and the now line names it', () => {
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-sonnet-5-5' });
    expect(centred(s)).toBe('sonnet');
    const now = s.querySelector('[data-model-now]');
    expect(now?.textContent).toBe('Sonnet 5.5');
    expect(now?.getAttribute('data-model-now')).toBe('claude-sonnet-5-5');
  });

  // Mutation: match only on `resolved`. An exact-id entry is never found.
  test('opens on a model offered by its exact id', () => {
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-opus-4-8' });
    expect(centred(s)).toBe('claude-opus-4-8');
    expect(s.querySelector('[data-model-now]')?.textContent).toBe('Opus 4.8');
    const codex = sheet({ modelId: 'm1', row: CODEX, reported: 'gpt-5.6-terra' });
    expect(centred(codex)).toBe('gpt-5.6-terra');
    expect(codex.querySelector('[data-model-now]')?.textContent).toBe('gpt-5.6-terra');
  });

  // Mutation: fall back to the first row's label. The now line claims a model
  // that may not be running.
  test('a reported model no row names is printed verbatim', () => {
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-mystery-9' });
    expect(s.querySelector('[data-model-now]')?.textContent).toBe('claude-mystery-9');
    expect(centred(s)).toBe(wheelRows(s)[0]);
  });

  // Mutation: read only `harness_model_entries`. A row from an older resident
  // draws an empty wheel.
  test('a row without names offers its ids, each as its own label', () => {
    const s = sheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' });
    expect(wheelRows(s)).toEqual(['fable', 'haiku', 'opus', 'sonnet']);
    expect(wheelLabels(s)).toEqual(['fable', 'haiku', 'opus', 'sonnet']);
    expect(s.querySelector('[data-model-now]')?.textContent).toBe('claude-opus-5');
  });

  // Mutation: draw the wheel and Switch for an empty list. An empty wheel and an
  // inert Switch appear.
  test('a resident that offered no list gets no wheel and no Switch, and still has a way out', () => {
    // The control plane refuses models when no offered list exists. Inventing
    // a list would send unvalidated model names to the harness.
    for (const r of [row({ harness_model: 'gpt-5.6-sol' }), row({ harness: 'codex', harness_models: [] })]) {
      const s = sheet({ modelId: 'm1', row: r, reported: 'gpt-5.6-sol' });
      expect(s.querySelector('[data-model-wheel]')).toBeNull();
      expect(s.querySelector('[data-model-sheet-switch]')).toBeNull();
      expect(s.querySelector('[data-model-now]')?.textContent).toBe('gpt-5.6-sol');
      expect(s.querySelector('[data-model-sheet-no]')).not.toBeNull();
    }
  });

  test('a resident that has never named its model says so, and shows no now line', () => {
    // Missing model reports need an explicit explanation and restart remedy,
    // rather than a blank that could be mistaken for a model value.
    const s = sheet({ modelId: 'm1', row: row({ harness_models: ['opus'] }) });
    expect(s.querySelector('[data-model-now]')).toBeNull();
    expect(s.querySelector('[data-model-none]')?.textContent).toBe(NOTHING_REPORTED);
  });

  // Mutation: build a new sheet on every draw. The scroll resets and the node changes.
  test('drawing the open sheet again keeps the wheel and the row the operator scrolled to', () => {
    const host = attachedHost();
    const s = sheet({ modelId: 'm1', row: NAMED, reported: 'claude-opus-5-5' }, host);
    const wheelNode = scroller(s);
    const haikuAt = wheelRows(s).indexOf('haiku') * WHEEL_ROW_PX;
    wheelNode.scrollTop = haikuAt;
    const again = sheet({
      modelId: 'm1', row: { ...NAMED }, reported: 'claude-opus-5-5',
      status: { state: 'acknowledged', asked: 'sonnet', result: 'busy', nonce: 'b' },
    }, host);
    expect(again).toBe(s);
    expect(host.querySelectorAll('[data-model-sheet-wrap]')).toHaveLength(1);
    expect(scroller(again)).toBe(wheelNode);
    expect(wheelNode.scrollTop).toBe(haikuAt);
    expect(again.querySelector('[data-model-status]')).not.toBeNull();
    (again.querySelector('[data-model-sheet-switch]') as HTMLButtonElement).click();
    expect(sheetHandlers.onSetHarnessModel).toHaveBeenCalledWith('m1', 'haiku');
  });

  // Mutation: patch only an already mounted wheel. The list Codex answers
  // later never appears on an open sheet.
  test('a list that arrives while the sheet is open draws the wheel, and Switch with it', () => {
    const host = attachedHost();
    const empty = row({ harness: 'codex', harness_model: 'gpt-5.6-sol', harness_models: [] });
    const s = sheet({ modelId: 'm1', row: empty, reported: 'gpt-5.6-sol' }, host);
    expect(s.querySelector('[data-model-wheel]')).toBeNull();
    sheet({ modelId: 'm1', row: CODEX, reported: 'gpt-5.6-sol' }, host);
    expect(centred(s)).toBe('gpt-5.6-sol');
    const order = [...s.querySelector('[data-model-sheet]')!.children]
      .filter((c) => c.querySelector('[data-model-wheel]') || c.matches('[data-model-sheet-switch], [data-model-sheet-no]'))
      .map((c) => (c.matches('[data-model-sheet-switch]') ? 'switch' : c.matches('[data-model-sheet-no]') ? 'cancel' : 'wheel'));
    expect(order).toEqual(['wheel', 'switch', 'cancel']);
  });

  test('a pending switch disables nothing and draws no line in the sheet', () => {
    const s = sheet({
      modelId: 'm1', row: NAMED, reported: 'claude-opus-5-5',
      status: { state: 'pending', asked: 'sonnet', nonce: 'p' },
    });
    expect(s.querySelector('[data-model-status]')).toBeNull();
    expect((s.querySelector('[data-model-sheet-switch]') as HTMLButtonElement).disabled).toBe(false);
    expect((s.querySelector('[data-model-sheet-no]') as HTMLButtonElement).disabled).toBe(false);
  });

  test('a tap on the dim dismisses; a tap inside the sheet does not', () => {
    const s = sheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' });
    (s.querySelector('[data-model-sheet]') as HTMLElement).click();
    expect(sheetHandlers.onCloseModelPicker).not.toHaveBeenCalled();
    s.click();
    expect(sheetHandlers.onCloseModelPicker).toHaveBeenCalled();
  });
});

describe('what the sheet says about an outcome', () => {
  const status = (over: Partial<HarnessModelSwitch> = {}): HarnessModelSwitch =>
    ({ state: 'acknowledged', asked: 'sonnet', ...over });

  test('a switch the server took says nothing here — the arrow is the whole of it', () => {
    expect(switchStatusText(status({ state: 'pending' }))).toBeNull();
    expect(switchStatusText(status({ result: 'accepted' }))).toBeNull();
    const s = sheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5', status: status({ result: 'accepted' }) });
    expect(s.querySelector('[data-model-status]')).toBeNull();
  });

  test('busy is drawn in the pending tone and never the halt one', () => {
    // Busy means no switch was attempted. Use a retryable pending tone
    // rather than imply a failed operation.
    const s = status({ result: 'busy' });
    expect(switchStatusText(s)).toBe(modelSheetLine('busy', ''));
    expect(switchStatusClass(s)).toBe('is-pending');
    expect(switchStatusClass(s)).not.toBe('is-halt');
  });

  test('a silence is answered by restarting the session, and says so', () => {
    const line = switchStatusText(status({ state: 'unacknowledged' }));
    expect(line).not.toBeNull();
    expect(switchStatusText(status({ result: 'unanswered' }))).toBe(line);
  });

  test('a refusal draws the line the server-words function gives for its result and detail', () => {
    const detail = 'That model is not one this session offers.';
    const s = sheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5', status: status({ result: 'refused', detail }) });
    const banner = s.querySelector('[data-model-status]');
    expect(banner?.getAttribute('data-model-result')).toBe('refused');
    expect(banner?.textContent).toBe(modelSheetLine('refused', detail));
    expect(banner?.textContent).not.toBe(detail);
  });
});

describe('the one source, and the rule the arrow follows', () => {
  test('the row answers, and the trace capture is only a fallback', () => {
    const captured = new Map([['m1', 'claude-haiku-5']]);
    expect(reportedHarnessModel(CLAUDE, captured, 'm1')).toBe('claude-opus-5');
    expect(reportedHarnessModel(row(), captured, 'm1')).toBe('claude-haiku-5');
    expect(reportedHarnessModel(undefined, new Map(), 'm1')).toBeUndefined();
  });

  test('the arrow clears when the reported model changes, not when it equals what was tapped', () => {
    // The requested alias cannot equal the full reported id. Confirm change
    // against the captured reported id instead of `asked`.
    const sw: HarnessModelSwitch = {
      state: 'acknowledged', result: 'accepted', asked: 'sonnet', wasReported: 'claude-opus-5',
    };
    expect(pendingHarnessModel(sw, 'claude-opus-5')).toBe('sonnet');
    expect(pendingHarnessModel(sw, 'claude-sonnet-5')).toBeNull();
    // The harness does not report aliases. Waiting for alias equality would
    // leave the pending arrow indefinitely.
    expect(pendingHarnessModel(sw, 'sonnet')).toBeNull();
  });

  test('a resident that reported nothing before the tap still gets an arrow', () => {
    const sw: HarnessModelSwitch = { state: 'pending', asked: 'sonnet' };
    expect(pendingHarnessModel(sw, undefined)).toBe('sonnet');
    expect(pendingHarnessModel(sw, 'claude-sonnet-5')).toBeNull();
  });

  test('nothing is owed for a switch that is not coming', () => {
    // Refused, busy, failed and unacknowledged outcomes provide no evidence
    // that a model change is pending. Show their status without a switch arrow.
    const base = { asked: 'sonnet', wasReported: 'claude-opus-5' } as const;
    for (const s of [
      { state: 'acknowledged', result: 'refused', ...base },
      { state: 'acknowledged', result: 'busy', ...base },
      { state: 'acknowledged', result: 'failed', ...base },
      { state: 'unacknowledged', ...base },
    ] as HarnessModelSwitch[]) {
      expect(pendingHarnessModel(s, 'claude-opus-5')).toBeNull();
    }
    expect(pendingHarnessModel(undefined, 'claude-opus-5')).toBeNull();
  });
});

describe('the banner', () => {
  const h = {
    onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
    onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
    onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
    onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
    onDraftChanged: vi.fn(),
    onOpenModelPicker: vi.fn(), onCloseModelPicker: vi.fn(), onSetHarnessModel: vi.fn(),
  };
  beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

  const session = (over: Partial<SessionState> = {}): SessionState => ({
    mode: 'running', stateWord: 'running', frames: [],
    stop: null, resume: null, chat: null, ...over,
  });

  test('the title names the folder, and the id where a resident has none', () => {
    const root = document.createElement('div');
    renderSession(root, 'tunel-f0dc', session({ dir: '/home/op/Programs/tunel' }), h);
    expect(root.querySelector('[data-session-title]')?.textContent).toBe('tunel');
    const bare = document.createElement('div');
    renderSession(bare, 'tunel-f0dc', session(), h);
    expect(bare.querySelector('[data-session-title]')?.textContent).toBe('tunel-f0dc');
  });

  test('the folder name arrives after the shell is built and the title follows it', () => {
    // The activity row can arrive after first paint. A creation-only title
    // would keep displaying the id instead of the folder name.
    const root = document.createElement('div');
    renderSession(root, 'tunel-f0dc', session(), h);
    const shell = root.firstElementChild;
    renderSession(root, 'tunel-f0dc', session({ dir: '/home/op/Programs/tunel' }), h);
    expect(root.firstElementChild).toBe(shell);
    expect(root.querySelector('[data-session-title]')?.textContent).toBe('tunel');
  });

  test('the control is nested inside the heading rather than replacing it', () => {
    // Keep a semantic heading and `.session-top h2` sizing/ellipsis styles.
    // Putting `h2` inside a button is invalid, while replacing it loses those
    // styles and its accessibility heading.
    const root = document.createElement('div');
    renderSession(root, 'm1', session({ dir: '/w/tunel' }), h);
    const heading = root.querySelector('[data-session-top] h2');
    expect(heading).not.toBeNull();
    expect(heading?.querySelector('[data-model-picker]')?.tagName).toBe('BUTTON');
    expect(root.querySelector('button h2')).toBeNull();
    // Long names must truncate without shrinking the chevron. `flex:none`
    // serializes to longhands, so assert its zero shrink factor.
    expect((root.querySelector('[data-title-chevron]') as unknown as HTMLElement).style.flexShrink)
      .toBe('0');
  });

  test('a build that has not wired the picker draws a heading, not an inert control', () => {
    const root = document.createElement('div');
    const { onOpenModelPicker, ...unwired } = h;
    expect(onOpenModelPicker).toBeDefined();
    renderSession(root, 'm1', session({ dir: '/w/tunel' }), unwired);
    expect(root.querySelector('[data-session-top] h2')?.textContent).toBe('tunel');
    expect(root.querySelector('[data-model-picker]')).toBeNull();
  });

  test('tapping the title opens the sheet, and the sheet is drawn over the conversation', () => {
    const root = document.createElement('div');
    renderSession(root, 'm1', session({ dir: '/w/tunel', row: CLAUDE }), h);
    (root.querySelector('[data-model-picker]') as HTMLButtonElement).click();
    expect(h.onOpenModelPicker).toHaveBeenCalledWith('m1');
    expect(root.querySelector('[data-model-sheet]')).toBeNull();
    renderSession(root, 'm1', session({
      dir: '/w/tunel', row: CLAUDE, harnessModel: 'claude-opus-5', modelPickerOpen: true,
    }), h);
    expect(root.querySelector('[data-model-sheet]')?.getAttribute('data-model-sheet')).toBe('m1');
    expect(root.querySelector('[data-model-now]')?.textContent).toBe('claude-opus-5');
  });

  // Mutation: replace the open sheet on every session render. The wheel
  // node changes and the scroll resets to the running model.
  test('a frame that redraws the session leaves the open wheel where the operator put it', () => {
    const root = document.createElement('div');
    document.body.append(root);
    const open = (over: Partial<SessionState> = {}) => renderSession(root, 'm1', session({
      row: NAMED, harnessModel: 'claude-opus-5-5', modelPickerOpen: true, ...over,
    }), h);
    open();
    const wheelNode = root.querySelector('[data-model-wheel]') as HTMLElement;
    expect(root.querySelector('[data-wheel-row][data-centred]')?.getAttribute('data-wheel-row')).toBe('opus');
    wheelNode.scrollTop = 0;
    open({ harnessModelSwitch: { state: 'pending', asked: 'sonnet', nonce: 'p' } });
    expect(root.querySelector('[data-model-wheel]')).toBe(wheelNode);
    expect(wheelNode.scrollTop).toBe(0);
    expect(root.querySelectorAll('[data-model-sheet-wrap]')).toHaveLength(1);
    root.remove();
  });

  test('the sheet is gone from the tree when it is shut, not merely hidden', () => {
    // The target gate skips controls under collapsed ancestors. A closed
    // sheet left at zero height could conceal undersized buttons from the gate.
    // Remove the closed sheet instead.
    const root = document.createElement('div');
    renderSession(root, 'm1', session({ row: CLAUDE, modelPickerOpen: true }), h);
    expect(root.querySelector('[data-model-sheet-wrap]')).not.toBeNull();
    renderSession(root, 'm1', session({ row: CLAUDE, modelPickerOpen: false }), h);
    expect(root.querySelector('[data-model-sheet-wrap]')).toBeNull();
  });

  test('the pending switch is an arrow in the line under the bar, and nothing else', () => {
    const root = document.createElement('div');
    renderSession(root, 'm1', session({
      dir: '/w/tunel', harnessModel: 'claude-opus-5', switchingTo: 'sonnet',
    }), h);
    const line = root.querySelector('[data-session-context]');
    expect(line?.textContent).toContain('claude-opus-5 → sonnet');
    expect(line?.getAttribute('data-harness-model-pending')).toBe('sonnet');
    // The switch applies on the next turn.
    expect(root.querySelector('[data-model-status]')).toBeNull();
  });

  test('the arrow goes when the harness names the new model', () => {
    const root = document.createElement('div');
    renderSession(root, 'm1', session({ harnessModel: 'claude-opus-5', switchingTo: 'sonnet' }), h);
    renderSession(root, 'm1', session({ harnessModel: 'claude-sonnet-5' }), h);
    const line = root.querySelector('[data-session-context]');
    expect(line?.textContent).toBe('claude-sonnet-5');
    expect(line?.getAttribute('data-harness-model-pending')).toBeNull();
  });
});

// Red switch outcomes have a 44px dismissal keyed by request.
describe('putting a red switch outcome away', () => {
  const outcome = (status: HarnessModelSwitch, modelId = 'mx1') =>
    sheet({ modelId, row: CLAUDE, reported: 'claude-opus-5', status });

  test('a red line has a ×, a grey one has none', () => {
    const x = (s: HarnessModelSwitch) => outcome(s).querySelector('[data-model-status] [data-dismiss]');
    expect(x({ state: 'unacknowledged', asked: 'sonnet', nonce: 'a' })).not.toBeNull();
    expect(x({ state: 'acknowledged', asked: 'sonnet', result: 'refused', detail: 'no', nonce: 'b' })).not.toBeNull();
    expect(x({ state: 'acknowledged', asked: 'sonnet', result: 'busy', nonce: 'c' })).toBeNull();
  });

  test('a dismissed line stays away for that switch, and the next tap shows again', () => {
    const status: HarnessModelSwitch = { state: 'unacknowledged', asked: 'sonnet', nonce: 'n1' };
    const first = outcome(status, 'mx2');
    (first.querySelector('[data-dismiss]') as HTMLElement).click();
    expect(first.querySelector('[data-model-status]')).toBeNull();
    expect(outcome(status, 'mx2').querySelector('[data-model-status]')).toBeNull();
    expect(outcome({ ...status, nonce: 'n2' }, 'mx2').querySelector('[data-model-status]')).not.toBeNull();
    expect(outcome(status, 'mx3').querySelector('[data-model-status]')).not.toBeNull();
  });
});

// The outcome of a switch is drawn on the session screen itself, so the
// operator sees it without reopening the sheet.
describe('a switch outcome on the session screen', () => {
  const h = {
    onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
    onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
    onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
    onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
    onDraftChanged: vi.fn(),
    onOpenModelPicker: vi.fn(), onCloseModelPicker: vi.fn(), onSetHarnessModel: vi.fn(),
  };
  const session = (over: Partial<SessionState> = {}): SessionState => ({
    mode: 'running', stateWord: 'running', frames: [],
    stop: null, resume: null, chat: null, row: CLAUDE, harnessModel: 'claude-opus-5', ...over,
  });
  const refused: HarnessModelSwitch = {
    state: 'acknowledged', asked: 'gpt-5-fake', result: 'refused',
    detail: 'That model is not one this session offers.', nonce: 'r1',
  };
  const busy: HarnessModelSwitch = { state: 'acknowledged', asked: 'sonnet', result: 'busy', nonce: 'b1' };

  test('a refusal is a red line with a x, with the sheet shut', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms1', session({ harnessModelSwitch: refused }), h);
    expect(root.querySelector('[data-model-sheet-wrap]')).toBeNull();
    const line = root.querySelector('[data-model-switch="acknowledged"]');
    expect(line?.textContent).toBe('This resident does not offer that model.');
    expect(line?.classList.contains('is-halt')).toBe(true);
    expect(line?.querySelector('[data-dismiss]')).not.toBeNull();
  });

  test('the line sits in its own slot below the resume slot', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms1', session({ harnessModelSwitch: refused }), h);
    const slot = root.querySelector('.model-switch-slot') as HTMLElement;
    expect(slot.contains(root.querySelector('[data-model-switch]'))).toBe(true);
    expect(root.querySelector('.resume-slot')?.nextElementSibling).toBe(slot);
  });

  test('its x shares the sheet\'s key, so dismissing one puts both away', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms2', session({ harnessModelSwitch: refused }), h);
    (root.querySelector('[data-model-switch] [data-dismiss]') as HTMLElement).click();
    expect(root.querySelector('[data-model-switch]')).toBeNull();
    const drawn = sheet({ modelId: 'ms2', row: CLAUDE, reported: 'claude-opus-5', status: refused });
    expect(drawn.querySelector('[data-model-status]')).toBeNull();
    const other = document.createElement('div');
    renderSession(other, 'ms2', session({ harnessModelSwitch: { ...refused, nonce: 'r2' } }), h);
    expect(other.querySelector('[data-model-switch]')).not.toBeNull();
  });

  test('busy is grey, has no x, and says the turn must end first', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms3', session({ harnessModelSwitch: busy }), h);
    const line = root.querySelector('[data-model-switch="acknowledged"]');
    expect(line?.textContent).toBe('Busy. Try again when the turn ends.');
    expect(line?.classList.contains('is-pending')).toBe(true);
    expect(line?.querySelector('[data-dismiss]')).toBeNull();
  });

  test('an accepted or pending switch draws nothing', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms4', session({ harnessModelSwitch: { ...busy, result: 'accepted' } }), h);
    expect(root.querySelector('[data-model-switch]')).toBeNull();
    renderSession(root, 'ms4', session({ harnessModelSwitch: { state: 'pending', asked: 'sonnet', nonce: 'p' } }), h);
    expect(root.querySelector('[data-model-switch]')).toBeNull();
  });

  test('a line that is gone from the state is gone from the screen', () => {
    const root = document.createElement('div');
    renderSession(root, 'ms5', session({ harnessModelSwitch: busy }), h);
    renderSession(root, 'ms5', session(), h);
    expect(root.querySelector('[data-model-switch]')).toBeNull();
  });
});
