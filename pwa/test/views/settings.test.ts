// @vitest-environment jsdom
// Settings needs separate toggles for rendered Markdown versus plain text and for
// replacing content-free thinking messages with two rotating gears. The screen was
// too verbose, so each toggle needs a ? help control for optional explanations.
// Keep display preferences in two switches with optional help text,
// so explanations do not lengthen the settings screen by default.
import { test, expect, vi } from 'vitest';
import { renderSettings, type SettingsHandlers, type SettingsView } from '../../src/views/settings.js';
import { DEFAULT_DISPLAY_PREFS, type DisplayPrefs } from '../../src/store.js';

const noop = new Proxy({}, { get: () => () => {} }) as unknown as SettingsHandlers;
const view = (display: DisplayPrefs = DEFAULT_DISPLAY_PREFS): SettingsView => ({
  buildId: 'b', server: '10.7.0.1:8443', display,
});
const sw = (root: HTMLElement, key: string) =>
  root.querySelector(`input[role="switch"][data-display-pref="${key}"]`) as HTMLInputElement;

test('Conversation is the first group and carries two switches, on by default', () => {
  const root = document.createElement('div');
  renderSettings(root, view(), noop);
  const groups = Array.from(root.querySelectorAll('[data-settings-group]'));
  expect(groups[0]!.getAttribute('data-settings-group')).toBe('conversation');
  expect(groups[0]!.querySelector('.eyebrow')?.textContent).toBe('Conversation');
  const switches = Array.from(root.querySelectorAll('input[role="switch"][data-display-pref]')) as HTMLInputElement[];
  expect(switches.map((s) => s.getAttribute('data-display-pref'))).toEqual(['formatMessages', 'thinkingAnimation']);
  expect(switches.every((s) => s.checked)).toBe(true);
  expect(groups[0]!.textContent).toContain('Format messages');
  expect(groups[0]!.textContent).toContain('Thinking animation');
});

test('each switch is checked from the view, and a tap only asks', () => {
  const root = document.createElement('div');
  const onSetDisplayPref = vi.fn();
  renderSettings(root, view({ formatMessages: false, thinkingAnimation: true }), { ...noop, onSetDisplayPref });
  expect(sw(root, 'formatMessages').checked).toBe(false);
  expect(sw(root, 'thinkingAnimation').checked).toBe(true);
  const f = sw(root, 'formatMessages');
  f.checked = true;
  f.dispatchEvent(new Event('change'));
  expect(onSetDisplayPref).toHaveBeenCalledWith('formatMessages', true);
  // Revert the local toggle until the model provides the stored value.
  expect(f.checked).toBe(false);
});

test('each "?" is closed with its line hidden; a click opens and closes it', () => {
  const root = document.createElement('div');
  renderSettings(root, view(), noop);
  const helps = Array.from(root.querySelectorAll('button[data-display-help]')) as HTMLButtonElement[];
  expect(helps).toHaveLength(2);
  const lines = Array.from(root.querySelectorAll('[data-display-help-line]')) as HTMLElement[];
  expect(lines.map((l) => l.textContent)).toEqual([
    'Shows tables, lists and headings in the model’s messages.'.replace('’', "'"),
    'Turning gears above the message box while the model thinks.',
  ]);
  for (const [i, b] of helps.entries()) {
    expect(b.getAttribute('aria-expanded')).toBe('false');
    expect(lines[i]!.hidden).toBe(true);
    b.click();
    expect(b.getAttribute('aria-expanded')).toBe('true');
    expect(lines[i]!.hidden).toBe(false);
  }
  helps[0]!.click();
  expect(helps[0]!.getAttribute('aria-expanded')).toBe('false');
  expect(lines[0]!.hidden).toBe(true);
});

test('a redraw with different preferences keeps the same nodes and an open "?" stays open', () => {
  const root = document.createElement('div');
  renderSettings(root, view(), noop);
  const before = [sw(root, 'formatMessages'), sw(root, 'thinkingAnimation'),
    root.querySelector('[data-display-help]')!];
  (before[2] as HTMLElement).click();
  renderSettings(root, view({ formatMessages: false, thinkingAnimation: false }), noop);
  expect([sw(root, 'formatMessages'), sw(root, 'thinkingAnimation'),
    root.querySelector('[data-display-help]')!]).toEqual(before);
  expect(sw(root, 'formatMessages').checked).toBe(false);
  expect(sw(root, 'thinkingAnimation').checked).toBe(false);
  expect(before[2]!.getAttribute('aria-expanded')).toBe('true');
  expect((root.querySelector('[data-display-help-line]') as HTMLElement).hidden).toBe(false);
});

test('a build with no handler wired still draws the switches but asking does nothing harmful', () => {
  const root = document.createElement('div');
  renderSettings(root, view(), {} as SettingsHandlers);
  const f = sw(root, 'formatMessages');
  f.checked = false;
  f.dispatchEvent(new Event('change'));
  expect(f.checked).toBe(true);
});

// Settings tracks weekly limits for both harnesses with rings like the compaction
// gauge and a five-hour line, checking on open and through Check again.
// Show weekly limits as rings and five-hour limits as text, checking
// on entry to Settings or when the operator requests another check.

// Fix the zone to Madrid so reset wording is independent of the host.
// Madrid is UTC+2 on 21 October 2026 and UTC+1 on 30 October 2026,
// so the readings also check that offsets are calculated per date.
function inMadrid(body: () => void): void {
  const was = process.env.TZ;
  process.env.TZ = 'Europe/Madrid';
  try { body(); } finally {
    if (was === undefined) delete process.env.TZ; else process.env.TZ = was;
  }
}

const CHECKED = Date.UTC(2026, 9, 20, 15, 0, 0);
const answered = (over: { claude?: object; codex?: object } = {}): NonNullable<SettingsView['limits']> => ({
  state: 'answered',
  at: CHECKED,
  claude: {
    weekly: { pct: 86, resets_at_ms: Date.UTC(2026, 9, 21, 16, 59, 59, 556) },
    five_hour: { pct: 60, resets_at_ms: Date.UTC(2026, 9, 20, 17, 19, 59) },
    checked_at_ms: CHECKED,
    ...over.claude,
  },
  codex: {
    weekly: { pct: 4, resets_at_ms: Date.UTC(2026, 9, 30, 8, 4, 0) },
    checked_at_ms: CHECKED,
    ...over.codex,
  },
});
const withLimits = (limits: SettingsView['limits'], now = CHECKED): SettingsView => ({ ...view(), limits, now });
const limitRow = (root: HTMLElement, h: string) => root.querySelector(`[data-limit="${h}"]`) as HTMLElement;
const checkButton = (root: HTMLElement) => root.querySelector('[data-limits-check]') as HTMLButtonElement;

test('Weekly limits sits directly under Conversation, one row per harness', () => {
  const root = document.createElement('div');
  renderSettings(root, withLimits(answered()), noop);
  const groups = Array.from(root.querySelectorAll('[data-settings-group]')).map((g) => g.getAttribute('data-settings-group'));
  expect(groups.slice(0, 2)).toEqual(['conversation', 'weekly-limits']);
  const group = root.querySelector('[data-settings-group="weekly-limits"]')!;
  expect(group.querySelector('.eyebrow')?.textContent).toBe('Weekly limits');
  expect(Array.from(group.querySelectorAll('[data-limit]')).map((r) => r.getAttribute('data-limit')))
    .toEqual(['claude-code', 'codex']);
});

test('an answer draws the week as a ring, when it resets in the phone\'s zone, and the 5-hour line only where reported', () => {
  inMadrid(() => {
    const root = document.createElement('div');
    renderSettings(root, withLimits(answered()), noop);
    const claude = limitRow(root, 'claude-code');
    const codex = limitRow(root, 'codex');
    expect(claude.querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('86');
    expect(codex.querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('4');
    // Reuse the compaction ring presentation with the percentage inside.
    expect(claude.querySelector('svg text')?.textContent).toBe('86');
    expect(claude.querySelector('svg [stroke-dasharray]')).not.toBeNull();
    expect(claude.querySelector('.setting-word')?.textContent).toBe('Claude Code');
    expect(codex.querySelector('.setting-word')?.textContent).toBe('Codex');
    expect((claude.querySelector('[data-limit-resets]') as HTMLElement).textContent).toBe('Resets Wed 21 Oct, 18:59');
    expect((codex.querySelector('[data-limit-resets]') as HTMLElement).textContent).toBe('Resets Fri 30 Oct, 09:04');
    const fiveClaude = claude.querySelector('[data-limit-five-hour]') as HTMLElement;
    expect(fiveClaude.hidden).toBe(false);
    expect(fiveClaude.textContent).toBe('5-hour window: 60%');
    expect((codex.querySelector('[data-limit-five-hour]') as HTMLElement).hidden).toBe(true);
    expect(checkButton(root).textContent).toBe('Checked just now · Check again');
  });
});

test('while checking, both rings are dashed and the button says Checking…', () => {
  const root = document.createElement('div');
  renderSettings(root, withLimits({ state: 'checking' }), noop);
  for (const h of ['claude-code', 'codex']) {
    const row = limitRow(root, h);
    expect(row.querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('none');
    expect(row.querySelector('svg circle')!.getAttribute('stroke-dasharray')).toBe('3 4');
    expect(row.querySelector('svg text')?.textContent).toBe('–');
    // Hide reset and usage details until a reading exists.
    expect((row.querySelector('[data-limit-resets]') as HTMLElement).hidden).toBe(true);
    expect((row.querySelector('[data-limit-five-hour]') as HTMLElement).hidden).toBe(true);
  }
  expect(checkButton(root).textContent).toBe('Checking…');
  expect(checkButton(root).disabled).toBe(true);
});

test('a harness that gave no number draws a dash, never a zero, and the server\'s sentence verbatim', () => {
  const root = document.createElement('div');
  renderSettings(root, withLimits(answered({
    codex: { weekly: undefined, error: "Codex isn't installed." },
  })), noop);
  const codex = limitRow(root, 'codex');
  expect(codex.querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('none');
  expect(codex.querySelector('svg text')?.textContent).toBe('–');
  const err = codex.querySelector('[data-limit-error]') as HTMLElement;
  expect(err.hidden).toBe(false);
  expect(err.textContent).toBe("Codex isn't installed.");
  expect((codex.querySelector('[data-limit-resets]') as HTMLElement).hidden).toBe(true);
  // A failure for one harness must not suppress the other's reading.
  expect(limitRow(root, 'claude-code').querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('86');
});

test('the button is a real button saying how long ago, and a tap asks again', () => {
  const root = document.createElement('div');
  const onCheckLimits = vi.fn();
  renderSettings(root, withLimits(answered(), CHECKED + 3 * 60_000 + 20_000), { ...noop, onCheckLimits });
  const b = checkButton(root);
  expect(b.tagName).toBe('BUTTON');
  expect(b.getAttribute('type')).toBe('button');
  expect(b.textContent).toBe('Checked 3 min ago · Check again');
  expect(b.disabled).toBe(false);
  b.click();
  expect(onCheckLimits).toHaveBeenCalledTimes(1);
});

test('nothing came back: dashes, no number, and Check again', () => {
  const root = document.createElement('div');
  renderSettings(root, withLimits({ state: 'unanswered' }), noop);
  for (const h of ['claude-code', 'codex']) {
    expect(limitRow(root, h).querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('none');
  }
  // Use the existing button line for unanswered status, without another line.
  expect(checkButton(root).textContent).toBe('No answer came back. Check again');
  expect(checkButton(root).disabled).toBe(false);
});

test('redraws keep the rows and the button, from checking to an answer and back', () => {
  const root = document.createElement('div');
  renderSettings(root, withLimits({ state: 'checking' }), noop);
  const before = [limitRow(root, 'claude-code'), limitRow(root, 'codex'), checkButton(root)];
  renderSettings(root, withLimits(answered()), noop);
  expect([limitRow(root, 'claude-code'), limitRow(root, 'codex'), checkButton(root)]).toEqual(before);
  expect(limitRow(root, 'claude-code').querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('86');
  renderSettings(root, withLimits({ state: 'checking' }), noop);
  expect([limitRow(root, 'claude-code'), limitRow(root, 'codex'), checkButton(root)]).toEqual(before);
  expect(limitRow(root, 'claude-code').querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('none');
});

test('a screen that never asked draws no Weekly limits group at all', () => {
  const root = document.createElement('div');
  renderSettings(root, view(), noop);
  expect((root.querySelector('[data-settings-group="weekly-limits"]') as HTMLElement).hidden).toBe(true);
  renderSettings(root, withLimits({ state: 'checking' }), noop);
  expect((root.querySelector('[data-settings-group="weekly-limits"]') as HTMLElement).hidden).toBe(false);
});

test('a refused check draws the refusal sentence in the group, and Check again stays available', () => {
  const root = document.createElement('div');
  const onCheckLimits = vi.fn();
  renderSettings(root, withLimits({ state: 'refused', sentence: 'it was signed too long ago — send it again' }),
    { ...noop, onCheckLimits });
  const group = root.querySelector('[data-settings-group="weekly-limits"]') as HTMLElement;
  const line = group.querySelector('[data-limits-refused]') as HTMLElement;
  expect(line.hidden).toBe(false);
  expect(line.textContent).toBe('it was signed too long ago — send it again');
  expect(group.textContent).not.toContain('No answer came back');
  for (const h of ['claude-code', 'codex']) {
    expect(limitRow(root, h).querySelector('[data-limit-pct]')!.getAttribute('data-limit-pct')).toBe('none');
  }
  expect(checkButton(root).textContent).toBe('Check again');
  expect(checkButton(root).disabled).toBe(false);
  checkButton(root).click();
  expect(onCheckLimits).toHaveBeenCalledTimes(1);
  // A new check clears the refusal line.
  renderSettings(root, withLimits({ state: 'checking' }), noop);
  expect(line.hidden).toBe(true);
});
