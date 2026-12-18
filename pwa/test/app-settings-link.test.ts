// @vitest-environment jsdom
// Settings must open while connecting without sending through a missing transport.
// Retain unsent device-list and usage requests and send them on the next `live` event.
// The connection double returns `false` or `null` for these sends until a link exists.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  linked: false,
  listCarried: 0,
  limitsCarried: 0,
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendListDevices(): boolean {
      if (!mocks.linked) return false;
      mocks.listCarried++;
      return true;
    }
    sendUsageLimits(): string | null {
      if (!mocks.linked) return null;
      mocks.limitsCarried++;
      return 'n';
    }
    sendRenameDevice(): boolean { return mocks.linked; }
    cancelUsageDeadline(): void {}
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
  mocks.linked = false;
  mocks.listCarried = 0;
  mocks.limitsCarried = 0;
});
afterEach(() => { stop?.(); stop = undefined; });

async function start(): Promise<HTMLElement> {
  const { run } = await import('../src/app.js');
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  stop = (await run(state, keys, new TraceCache(512), root)).stop;
  return root;
}

const row = {
  device_id: 'dev-1', name: 'iPad', fingerprint: '3f3dc58b5cfe4e06', enrolled_at: Date.UTC(2026, 7, 16),
  this_one: true, revocable: false, note: null, last_seen_at: 0,
};

test('Settings opens while connecting, and the device list is asked for and drawn once the link is live', async () => {
  const root = await start();
  mocks.onCb!({ kind: 'status', state: 'connecting' });
  const gear = root.querySelector('[data-open-settings]') as HTMLElement;
  expect(() => gear.click()).not.toThrow();
  expect(root.querySelector('[data-settings]')).not.toBeNull();
  expect(mocks.listCarried).toBe(0);

  mocks.linked = true;
  mocks.onCb!({ kind: 'status', state: 'live' });
  expect(mocks.listCarried).toBe(1);
  expect(mocks.limitsCarried).toBe(1);

  mocks.onCb!({ kind: 'devices-listed', devices: [row] });
  const drawn = root.querySelector('[data-device="dev-1"]');
  expect(drawn?.textContent).toContain('iPad');

  // Clear the retained request after sending so later reconnects do not repeat it.
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  mocks.onCb!({ kind: 'status', state: 'live' });
  expect(mocks.listCarried).toBe(1);
});

test('Settings opened with the link already up asks at once', async () => {
  const root = await start();
  mocks.linked = true;
  mocks.onCb!({ kind: 'status', state: 'live' });
  (root.querySelector('[data-open-settings]') as HTMLElement).click();
  expect(mocks.listCarried).toBe(1);
  expect(mocks.limitsCarried).toBe(1);
});

test('a list owed to a Settings screen that was closed is not asked for', async () => {
  const root = await start();
  mocks.onCb!({ kind: 'status', state: 'connecting' });
  (root.querySelector('[data-open-settings]') as HTMLElement).click();
  (root.querySelector('[data-settings-back]') as HTMLElement).click();
  expect(root.querySelector('[data-settings]')).toBeNull();
  mocks.linked = true;
  mocks.onCb!({ kind: 'status', state: 'live' });
  expect(mocks.listCarried).toBe(0);
});

// Mutation: return nothing from `onRenameDevice` in `app.ts` after a failed send.
// The editor closes, failing the editor-visibility assertion.
test('Save with no link keeps the rename field open with the typed name', async () => {
  const root = await start();
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  (root.querySelector('[data-open-settings]') as HTMLElement).click();
  mocks.onCb!({ kind: 'devices-listed', devices: [row] });
  (root.querySelector('[data-rename]') as HTMLElement).click();
  const input = root.querySelector('[data-rename-input]') as HTMLInputElement;
  input.value = 'Work iPad';
  (root.querySelector('[data-rename-save]') as HTMLElement).click();
  expect((root.querySelector('[data-rename-editor]') as HTMLElement).hidden).toBe(false);
  expect((root.querySelector('[data-rename-input]') as HTMLInputElement).value).toBe('Work iPad');
  expect(root.querySelector('[data-device="dev-1"] .name')!.textContent).toBe('iPad');
});
