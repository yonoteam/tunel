// @vitest-environment jsdom
/** jsdom cannot measure the title's 44px target or sheet-row geometry. The
 * device layer measures those. Test reported model text, exact-match ticks,
 * change-based pending indicators, tap behaviour and busy presentation here. */
import { test, expect, describe, vi, beforeEach } from 'vitest';
import { renderModelSheet, switchStatusText, switchStatusClass } from '../src/views/model-sheet.js';
import { renderSession } from '../src/views/session.js';
import { renderModelList } from '../src/views/list.js';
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

describe('the sheet', () => {
  test('offers one button per model the resident said it offers', () => {
    const s = renderModelSheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' }, sheetHandlers);
    const offered = [...s.querySelectorAll('[data-harness-model]')].map((b) => b.getAttribute('data-harness-model'));
    expect(offered).toEqual(['opus', 'sonnet', 'haiku', 'fable']);
    // Native buttons participate in `assertTargets`; unmarked div controls
    // could escape the 44px target check.
    for (const b of s.querySelectorAll('[data-harness-model]')) expect(b.tagName).toBe('BUTTON');
  });

  test('a resident that offered no list gets no rows, and still has a way out', () => {
    // The control plane refuses models when no offered list exists. Inventing
    // a list would send unvalidated model names to the harness.
    const s = renderModelSheet({ modelId: 'm1', row: row({ harness_model: 'claude-opus-5' }) }, sheetHandlers);
    expect(s.querySelectorAll('[data-harness-model]').length).toBe(0);
    expect(s.querySelector('[data-model-sheet-no]')).not.toBeNull();
  });

  test('the now line prints exactly what the harness reported', () => {
    const s = renderModelSheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' }, sheetHandlers);
    const now = s.querySelector('[data-model-now]');
    expect(now?.getAttribute('data-model-now')).toBe('claude-opus-5');
    expect(now?.textContent).toBe('claude-opus-5');
  });

  test('a resident that has never named its model says so, and shows no now line', () => {
    // Missing model reports need an explicit explanation and restart remedy,
    // rather than a blank that could be mistaken for a model value.
    const s = renderModelSheet({ modelId: 'm1', row: row({ harness_models: ['opus'] }) }, sheetHandlers);
    expect(s.querySelector('[data-model-now]')).toBeNull();
    expect(s.querySelector('[data-model-none]')?.textContent)
      .toBe('Unknown. Restart the session to see it.');
  });

  test('the tick appears where the offered string equals the reported one', () => {
    const s = renderModelSheet({ modelId: 'm1', row: CODEX, reported: 'gpt-5.6-sol' }, sheetHandlers);
    const ticked = [...s.querySelectorAll('[data-model-current]')]
      .map((b) => b.getAttribute('data-harness-model'));
    expect(ticked).toEqual(['gpt-5.6-sol']);
    // A data attribute alone does not tell the operator which model is current.
    // Require a rendered tick as well.
    expect(s.querySelector('[data-model-current] .model-tick')).not.toBeNull();
  });

  test('no Claude row is ever ticked, because an alias is not the id it reports', () => {
    // Prefix matching an alias such as `opus` to a full id would infer the
    // active model. Show the reported id without claiming a matching offer.
    const s = renderModelSheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' }, sheetHandlers);
    expect(s.querySelectorAll('[data-model-current]').length).toBe(0);
    expect(s.querySelector('[data-model-now]')?.textContent).toBe('claude-opus-5');
  });

  test('the tap that picks is the tap that asks, in the harness’s own words', () => {
    const s = renderModelSheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' }, sheetHandlers);
    (s.querySelector('[data-harness-model="sonnet"]') as HTMLButtonElement).click();
    expect(sheetHandlers.onSetHarnessModel).toHaveBeenCalledWith('m1', 'sonnet');
  });

  test('a tap on the dim dismisses; a tap inside the sheet does not', () => {
    const s = renderModelSheet({ modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5' }, sheetHandlers);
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
    const s = renderModelSheet(
      { modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5', status: status({ result: 'accepted' }) },
      sheetHandlers,
    );
    expect(s.querySelector('[data-model-status]')).toBeNull();
  });

  test('busy is drawn in the pending tone and never the halt one', () => {
    // Busy means no switch was attempted. Use a retryable pending tone
    // rather than imply a failed operation.
    const s = status({ result: 'busy' });
    expect(switchStatusText(s)).toBe('Busy mid-turn — try again in a moment.');
    expect(switchStatusClass(s)).toBe('is-pending');
    expect(switchStatusClass(s)).not.toBe('is-halt');
  });

  test('a silence is answered by restarting the session, and says so', () => {
    const sentence = 'The session didn’t answer. Restart it, then try again.';
    expect(switchStatusText(status({ state: 'unacknowledged' }))).toBe(sentence);
    expect(switchStatusText(status({ result: 'unanswered' }))).toBe(sentence);
  });

  test('a refusal prints the server’s own sentence, and does not compose one', () => {
    // Refusal remedies differ: only the control plane can distinguish cases
    // requiring restart, so preserve its detail sentence.
    const detail = 'That model is not one this session offers.';
    const s = renderModelSheet(
      { modelId: 'm1', row: CLAUDE, reported: 'claude-opus-5', status: status({ result: 'refused', detail }) },
      sheetHandlers,
    );
    const banner = s.querySelector('[data-model-status]');
    expect(banner?.getAttribute('data-model-result')).toBe('refused');
    expect(banner?.textContent).toBe(detail);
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
    onExpandGap: vi.fn(), onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
    onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
    onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
    onDraftChanged: vi.fn(),
    onOpenModelPicker: vi.fn(), onCloseModelPicker: vi.fn(), onSetHarnessModel: vi.fn(),
  };
  beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

  const session = (over: Partial<SessionState> = {}): SessionState => ({
    mode: 'running', stateWord: 'running', frames: [], gap: null,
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
    // The switch applies on the next turn. Use the pending arrow without a
    // spinner or separate in-flight status banner.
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

describe('the session list', () => {
  const h = {
    onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
    onExpandGap: vi.fn(), onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
    onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
    onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
    onDraftChanged: vi.fn(),
  };

  test('a row names the model beside the harness badge, in the case it was reported', () => {
    const root = document.createElement('div');
    renderModelList(root, [CODEX], 'live', h);
    const tag = root.querySelector('[data-row-harness-model]');
    expect(tag?.getAttribute('data-row-harness-model')).toBe('gpt-5.6-sol');
    expect(tag?.textContent).toBe('gpt-5.6-sol');
    // Only the folder name should shrink, so place the model after the badge.
    expect(tag?.previousElementSibling?.getAttribute('data-harness')).toBe('codex');
  });

  test('a row that reported no model shows nothing extra', () => {
    // Older shims omit model reports. Omit the extra element instead of
    // reserving an empty name slot.
    const root = document.createElement('div');
    renderModelList(root, [row()], 'live', h);
    expect(root.querySelector('[data-row-harness-model]')).toBeNull();
  });
});

// Red switch outcomes have a 44px dismissal keyed by request. Busy has none.
describe('putting a red switch outcome away', () => {
  const sheet = (status: HarnessModelSwitch, modelId = 'mx1') =>
    renderModelSheet({ modelId, row: CLAUDE, reported: 'claude-opus-5', status }, sheetHandlers);

  test('a red line has a ×, a grey one has none', () => {
    const x = (s: HarnessModelSwitch) => sheet(s).querySelector('[data-model-status] [data-dismiss]');
    expect(x({ state: 'unacknowledged', asked: 'sonnet', nonce: 'a' })).not.toBeNull();
    expect(x({ state: 'acknowledged', asked: 'sonnet', result: 'refused', detail: 'no', nonce: 'b' })).not.toBeNull();
    expect(x({ state: 'acknowledged', asked: 'sonnet', result: 'busy', nonce: 'c' })).toBeNull();
  });

  test('a dismissed line stays away for that switch, and the next tap shows again', () => {
    const status: HarnessModelSwitch = { state: 'unacknowledged', asked: 'sonnet', nonce: 'n1' };
    const first = sheet(status, 'mx2');
    (first.querySelector('[data-dismiss]') as HTMLElement).click();
    expect(first.querySelector('[data-model-status]')).toBeNull();
    expect(sheet(status, 'mx2').querySelector('[data-model-status]')).toBeNull();
    expect(sheet({ ...status, nonce: 'n2' }, 'mx2').querySelector('[data-model-status]')).not.toBeNull();
    expect(sheet(status, 'mx3').querySelector('[data-model-status]')).not.toBeNull();
  });
});
