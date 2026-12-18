// @vitest-environment jsdom
// Load stored display preferences before the first session render so a disabled
// preference cannot briefly display enabled content.
import { test, expect, vi } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers } from '../src/views/types.js';
import type { SettingsHandlers } from '../src/views/settings.js';
import type { SessionState } from '../src/views/session.js';

const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  stored: { formatMessages: false, thinkingAnimation: false } as { formatMessages: boolean; thinkingAnimation: boolean },
  saveDisplayPrefs: vi.fn(),
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendNotify(): void {}
    historyBounds(): undefined { return undefined; }
    hasPendingForget(): boolean { return false; }
    dispose(): void {}
  },
}));

vi.mock('../src/store.js', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/store.js')>()),
  loadDisplayPrefs: () => Promise.resolve({ ...mocks.stored }),
  saveDisplayPrefs: (p: { formatMessages: boolean; thinkingAnimation: boolean }) => {
    mocks.saveDisplayPrefs(p);
    mocks.stored = { ...p };
    return Promise.resolve();
  },
}));
vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

test('the first session screen carries the stored display preferences', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  try {
    const root = document.createElement('div');
    const keys = generateDeviceKeys();
    const cache = new TraceCache(512);
    opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));
    const frame: Frame = {
      v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models', content_type: 'application/json',
      body: { models: [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }] },
    };
    cache.append(frame);
    mocks.onCb!({ kind: 'frame', frame });
    vi.runAllTimers();
    const h = mocks.renderWorkspaces.mock.calls.at(-1)![2] as Handlers;
    h.onOpenModel('m1');
    const first = mocks.renderSession.mock.calls[0]![2] as SessionState;
    expect(first.display).toEqual({ formatMessages: false, thinkingAnimation: false });
  } finally {
    vi.useRealTimers();
  }
});

// Persist switch changes so a later app open and its background store read retain the
// selection. Without the save, that read would restore the old value.
test('flipping a switch saves the new preferences, and a later open keeps them after the store answers', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const open = async () => {
    const root = document.createElement('div');
    const keys = generateDeviceKeys();
    const cache = new TraceCache(512);
    opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));
    const frame: Frame = {
      v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models', content_type: 'application/json',
      body: { models: [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }] },
    };
    cache.append(frame);
    mocks.onCb!({ kind: 'frame', frame });
    vi.runAllTimers();
    return mocks.renderWorkspaces.mock.calls.at(-1)![2] as SettingsHandlers;
  };
  vi.useFakeTimers();
  try {
    const h = await open();
    mocks.saveDisplayPrefs.mockClear();
    h.onSetDisplayPref!('formatMessages', true);
    expect(mocks.saveDisplayPrefs).toHaveBeenCalledWith({ formatMessages: true, thinkingAnimation: false });

    const again = await open();
    await Promise.resolve(); await Promise.resolve();
    vi.runAllTimers();
    again.onOpenModel('m1');
    const state = mocks.renderSession.mock.calls.at(-1)![2] as SessionState;
    expect(state.display).toEqual({ formatMessages: true, thinkingAnimation: false });
  } finally {
    vi.useRealTimers();
  }
});
