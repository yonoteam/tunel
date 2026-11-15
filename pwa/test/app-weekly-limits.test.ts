// @vitest-environment jsdom
//
// The Weekly limits group, driven through the app's own `run()`.
//
// Operator: "Can we make tunel track the weekly session limits for both
// harnesses in the settings page? With a similar circle that we use for
// compaction?" — checked "When Settings opens", with a "Check again" button.
//
// The connection is a double (its own tests live in conn.test.ts); the real
// settings view draws, so what is asserted is the operator's screen.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Handlers } from '../src/views/types.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  sendUsageLimits: vi.fn(() => 'n'),
  cancelUsageDeadline: vi.fn(),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendListDevices(): void {}
    sendUsageLimits(): string { return mocks.sendUsageLimits(); }
    cancelUsageDeadline(): void { mocks.cancelUsageDeadline(); }
    expandGap(): void {}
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
const reading = (at: number) => ({
  claude: { weekly: { pct: 86, resets_at_ms: at + 86_400_000 }, checked_at_ms: at },
  codex: { weekly: { pct: 4, resets_at_ms: at + 86_400_000 }, checked_at_ms: at },
});

test('"Checked just now" becomes "Checked 1 min ago" as the minute passes, with nothing else happening', async () => {
  const root = await openSettings();
  expect(mocks.sendUsageLimits).toHaveBeenCalledTimes(1);
  expect(button(root).textContent).toBe('Checking…');
  mocks.onCb!({ kind: 'usage-limits', limits: reading(Date.now()) });
  expect(button(root).textContent).toBe('Checked just now · Check again');
  await vi.advanceTimersByTimeAsync(61_000);
  expect(button(root).textContent).toBe('Checked 1 min ago · Check again');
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
  expect(group.textContent).toContain('it was signed too long ago — send it again');
  expect(mocks.cancelUsageDeadline).toHaveBeenCalledTimes(1);
  expect(button(root).textContent).toBe('Check again');
  // Had the connection's deadline fired anyway, the refusal stays.
  mocks.onCb!({ kind: 'usage-limits-unanswered' });
  expect(group.textContent).not.toContain('No answer came back');
  // Check again asks again.
  button(root).click();
  expect(mocks.sendUsageLimits).toHaveBeenCalledTimes(2);
  expect(button(root).textContent).toBe('Checking…');
});
