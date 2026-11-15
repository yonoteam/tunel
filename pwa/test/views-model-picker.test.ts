// @vitest-environment jsdom
/**
 * Choosing which model a resident's harness runs.
 *
 * jsdom reports zero for every geometric measurement, so nothing here asserts
 * what anything *looks* like — the 44px box on the banner's title and the
 * sheet's rows belong to the device layer. What is tested here is what the
 * drawing says and what a tap does: the `now` line prints the harness's own
 * string, a tick appears only where two strings are genuinely equal, the arrow
 * clears on change rather than on equality, and `busy` is not a failure.
 */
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

/** What a Claude resident's row looks like: aliases offered, a full id
 *  reported. The two vocabularies never meet, which is the whole reason the
 *  tick rule and the arrow rule are written the way they are. */
const CLAUDE = row({
  harness_model: 'claude-opus-5',
  harness_models: ['opus', 'sonnet', 'haiku', 'fable'],
});

/** And a Codex one, where the offered ids and the reported id are the same
 *  vocabulary, so one row genuinely matches. */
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
    // Real `<button>`s: `assertTargets` selects native controls and measures
    // nothing else, so a sheet of divs would be exempt from the 44px rule.
    for (const b of s.querySelectorAll('[data-harness-model]')) expect(b.tagName).toBe('BUTTON');
  });

  test('a resident that offered no list gets no rows, and still has a way out', () => {
    // An absent list refuses everything at the control plane, the way an empty
    // set of pinned signers refuses every deploy. Guessing a list for it would
    // send a string to a harness nothing has checked.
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
    // "Not reported" is a different fact from any value, and it is answered by
    // restarting the session — so it is a sentence, not a blank.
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
    // Visible as well as readable: a `data-` attribute is only ever seen by a
    // test, and the operator is the one being told which row is current.
    expect(s.querySelector('[data-model-current] .model-tick')).not.toBeNull();
  });

  test('no Claude row is ever ticked, because an alias is not the id it reports', () => {
    // `opus` and `claude-opus-5` are different strings. Matching them by prefix
    // would be a guess rendered as a confident claim about what the operator is
    // paying for — the `now` line above is what carries this on that harness.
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
    // Nothing was attempted and asking again in a moment works. A failure tone
    // would tell the operator something went wrong when nothing did.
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
    // The control plane knows which of the two refusals this is, and they are
    // answered differently — one by restarting the session and one not.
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
    // The tapped string is an alias and the reported one an id, so an equality
    // check against `asked` never fires on this harness at all.
    const sw: HarnessModelSwitch = {
      state: 'acknowledged', result: 'accepted', asked: 'sonnet', wasReported: 'claude-opus-5',
    };
    expect(pendingHarnessModel(sw, 'claude-opus-5')).toBe('sonnet');
    expect(pendingHarnessModel(sw, 'claude-sonnet-5')).toBeNull();
    // And the harness never reports the alias, so a rule written that way would
    // leave the arrow up for the life of the session.
    expect(pendingHarnessModel(sw, 'sonnet')).toBeNull();
  });

  test('a resident that reported nothing before the tap still gets an arrow', () => {
    const sw: HarnessModelSwitch = { state: 'pending', asked: 'sonnet' };
    expect(pendingHarnessModel(sw, undefined)).toBe('sonnet');
    expect(pendingHarnessModel(sw, 'claude-sonnet-5')).toBeNull();
  });

  test('nothing is owed for a switch that is not coming', () => {
    // A refusal moved nothing, `busy` attempted nothing, and a silence has its
    // own sentence. Drawing any of them as an arrow would say the model is
    // about to change when it is not.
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
    // The activity row lands later than the first paint, so a title written
    // once at creation would stay the id for the life of the session.
    const root = document.createElement('div');
    renderSession(root, 'tunel-f0dc', session(), h);
    const shell = root.firstElementChild;
    renderSession(root, 'tunel-f0dc', session({ dir: '/home/op/Programs/tunel' }), h);
    expect(root.firstElementChild).toBe(shell);
    expect(root.querySelector('[data-session-title]')?.textContent).toBe('tunel');
  });

  test('the control is nested inside the heading rather than replacing it', () => {
    // An `h2` inside a `button` is invalid, and swapping the tag would drop
    // `.session-top h2` in app.css — the ellipsis and the shrink with it — and
    // take the heading out of the accessibility tree.
    const root = document.createElement('div');
    renderSession(root, 'm1', session({ dir: '/w/tunel' }), h);
    const heading = root.querySelector('[data-session-top] h2');
    expect(heading).not.toBeNull();
    expect(heading?.querySelector('[data-model-picker]')?.tagName).toBe('BUTTON');
    expect(root.querySelector('button h2')).toBeNull();
    // The glyph never absorbs the squeeze a long folder name puts on the bar:
    // truncation eats the text, and the chevron stays whole. `flex:none`
    // serializes as its three longhands, and the one that carries this is the
    // shrink factor.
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
    // `assertTargets` skips a control inside a collapsed ancestor, so a sheet
    // left standing with no height takes its buttons out of the one
    // measurement that catches a mis-sized one.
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
    // No spinner and no banner: the switch takes effect on the next turn and
    // there is nothing in flight to watch.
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
    // After the badge, so the folder name is still the only thing on the line
    // that gives way.
    expect(tag?.previousElementSibling?.getAttribute('data-harness')).toBe('codex');
  });

  test('a row that reported no model shows nothing extra', () => {
    // Absent is "not reported", which is what a shim older than the field looks
    // like — not a blank where a name goes.
    const root = document.createElement('div');
    renderModelList(root, [row()], 'live', h);
    expect(root.querySelector('[data-row-harness-model]')).toBeNull();
  });
});

// The operator's (a): a red outcome on this sheet carries the 44px ×, keyed by
// the switch it belongs to; a grey busy carries none.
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
