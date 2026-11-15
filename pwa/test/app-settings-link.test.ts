// @vitest-environment jsdom
//
// Settings opens whatever the link is doing. Tapping the gear while the app
// is still connecting used to throw out of the handler (the device-list ask
// went straight to a transport that did not exist yet), so the screen never
// opened. What it asks for on the way in is owed until the link is up, and
// asked on the next `live`.
//
// The connection is a double that, like the real `Conn`, answers `false` /
// `null` for a send it has no link to carry.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  linked: false,
  listCarried: 0,
  limitsCarried: 0,
}));

vi.mock('../src/conn.js', () => ({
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

  // Owed once: a later reconnect asks nothing more on its own.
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

// Rename with no link: Save keeps the field open with the typed text, and
// nothing reads as renamed. Mutation: have `onRenameDevice` in `app.ts`
// return nothing on a failed send; the editor closes.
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
