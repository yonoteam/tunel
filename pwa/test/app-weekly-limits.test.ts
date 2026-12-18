// @vitest-environment jsdom
// Exercise the real Settings view through `run()` with a connection double.
// Settings shows weekly limits for both harnesses using rings like the compaction
// gauge, checking on open and through the Check again button.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Handlers } from '../src/views/types.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  sendUsageLimits: vi.fn(() => 'n'),
  cancelUsageDeadline: vi.fn(),
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendListDevices(): void {}
    sendUsageLimits(): string { return mocks.sendUsageLimits(); }
    cancelUsageDeadline(): void { mocks.cancelUsageDeadline(); }
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

vi.mock('../src/store.js', () => ({
  loadPairedState: vi.fn(),
  savePairedState: vi.fn(),
  parseBundle: vi.fn(),
  loadExplorerLocation: vi.fn(),
  saveExplorerLocation: vi.fn(),
  forgetExplorerLocation: vi.fn(),
  loadDisplayPrefs: () => Promise.resolve({ formatMessages: true, thinkingAnimation: true }),
  DEFAULT_DISPLAY_PREFS: { formatMessages: true, thinkingAnimation: true },
  saveDisplayPrefs: vi.fn(() => Promise.resolve()),
  loadDiagnostics: async () => null,
  saveDiagnostics: async () => {},
  loadDeployKey: vi.fn(async () => null),
  saveDeployKey: vi.fn(async () => {}),
}));

let stop: (() => void) | undefined;
beforeEach(() => {
  mocks.onCb = undefined;
  mocks.sendUsageLimits.mockClear();
  mocks.cancelUsageDeadline.mockClear();
  vi.useFakeTimers({ now: Date.UTC(2026, 9, 21, 10, 0, 0) });
});
afterEach(() => { stop?.(); stop = undefined; vi.useRealTimers(); });

async function openSettings(): Promise<HTMLElement> {
  const { run } = await import('../src/app.js');
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  stop = (await run(state, keys, new TraceCache(512), root)).stop;
  const gear = root.querySelector('[data-open-settings]') as HTMLElement;
  gear.click();
  return root;
}
const button = (root: HTMLElement) => root.querySelector('[data-limits-check]') as HTMLButtonElement;
/** The limits line as drawn: the grey text, and the Check again text button
 *  or null while it is hidden. */
const limitsLine = (root: HTMLElement): [string, string | null] => [
  root.querySelector('[data-limits-when]')!.textContent ?? '',
  button(root).hidden ? null : button(root).textContent,
];
const reading = (at: number) => ({
  claude: { weekly: { pct: 86, resets_at_ms: at + 86_400_000 }, checked_at_ms: at },
  codex: { weekly: { pct: 4, resets_at_ms: at + 86_400_000 }, checked_at_ms: at },
});

test('"Checked just now" becomes "Checked 1 min ago" as the minute passes, with nothing else happening', async () => {
  const root = await openSettings();
  expect(mocks.sendUsageLimits).toHaveBeenCalledTimes(1);
  expect(limitsLine(root)).toEqual(['Checking…', null]);
  mocks.onCb!({ kind: 'usage-limits', limits: reading(Date.now()) });
  expect(limitsLine(root)).toEqual(['Checked just now', 'Check again']);
  await vi.advanceTimersByTimeAsync(61_000);
  expect(limitsLine(root)).toEqual(['Checked 1 min ago', 'Check again']);
});

test('a refused check draws the refusal sentence, cancels the deadline, and never then says no answer came', async () => {
  const root = await openSettings();
  mocks.onCb!({
    kind: 'frame',
    frame: { v: 1, channel: 'control', seq: 0, ts: Date.now(), type: 'refused', content_type: 'application/json',
      body: { command: 'usage_limits', because: 'stale' } },
  } as never);
  await vi.advanceTimersByTimeAsync(100);
  const group = root.querySelector('[data-settings-group="weekly-limits"]') as HTMLElement;
  expect(group.textContent).toContain('Check limits was refused. It was signed too long ago. Send it again.');
  expect(mocks.cancelUsageDeadline).toHaveBeenCalledTimes(1);
  expect(limitsLine(root)).toEqual(['', 'Check again']);
  // A late deadline event must not replace an already displayed refusal.
  mocks.onCb!({ kind: 'usage-limits-unanswered' });
  expect(group.textContent).not.toContain('No answer came back');
  button(root).click();
  expect(mocks.sendUsageLimits).toHaveBeenCalledTimes(2);
  expect(limitsLine(root)).toEqual(['Checking…', null]);
});
