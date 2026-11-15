// @vitest-environment jsdom
//
// A phone set to "off" never flashes formatted text on open: the stored
// display preferences reach the very first session screen the app draws, not
// a later one after the store answers.
import { test, expect, vi } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers } from '../src/views/types.js';
import type { SettingsHandlers } from '../src/views/settings.js';
import type { SessionState } from '../src/views/session.js';

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  // The store's one value, as the mock holds it: what a load answers is what
  // the last save wrote.
  stored: { formatMessages: false, thinkingAnimation: false } as { formatMessages: boolean; thinkingAnimation: boolean },
  saveDisplayPrefs: vi.fn(),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendNotify(): void {}
    expandGap(): void {}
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

// The switch is kept on the phone: a flip goes to the store, and a later open
// of the app in the same page draws it, and keeps drawing it once the store's
// background re-read answers. Without the save, that re-read answers the old
// value and flips the screen back.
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

    // A second open in the same page, then the store's re-read answering.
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
