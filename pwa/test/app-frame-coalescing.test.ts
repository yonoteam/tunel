// @vitest-environment jsdom
// Reopening a stopped session replays each trace frame as a separate WebSocket message.
// Rendering each message measured 2.75s for 512 frames in Chromium, compared with 13ms
// batched. Drive the real `run()` dispatcher with a burst and count workspace renders
// with no session open. Mock the connection to exclude transport and crypto timing.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import type { Frame } from '../src/wire.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';

const opened = stopsAppsAfterEach();

// Provide a root before importing `app.ts`: its module bootstrap looks up `#app`
// synchronously even though these tests drive `run()` separately.
document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

function traceFrame(seq: number): Frame {
  return {
    v: 1, channel: 'trace/m1', seq, ts: 1_700_000_000_000 + seq, type: 'trace',
    content_type: 'application/json', body: { text: `frame ${seq}` },
  };
}

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.renderWorkspaces.mockClear();
});

test('a burst of replayed frames collapses into far fewer renders than frames', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const cache = new TraceCache(512);
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };

  opened(await run(state, keys, cache, root));
  expect(mocks.onCb).toBeTypeOf('function');
  mocks.renderWorkspaces.mockClear();

  const N = 500;
  for (let seq = 1; seq <= N; seq++) {
    mocks.onCb!({ kind: 'frame', frame: traceFrame(seq) });
  }
  expect(mocks.renderWorkspaces).not.toHaveBeenCalled();

  vi.runAllTimers();

  expect(mocks.renderWorkspaces.mock.calls.length).toBeGreaterThan(0);
  expect(mocks.renderWorkspaces.mock.calls.length).toBeLessThan(N / 10);
  vi.useRealTimers();
});

test('a single frame on an otherwise idle session still renders', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const cache = new TraceCache(512);
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };

  opened(await run(state, keys, cache, root));
  mocks.renderWorkspaces.mockClear();

  mocks.onCb!({ kind: 'frame', frame: traceFrame(1) });
  vi.runAllTimers();

  expect(mocks.renderWorkspaces).toHaveBeenCalledTimes(1);
  vi.useRealTimers();
});

// An unrelated launch event must still redraw synchronously even when state identity is
// unchanged. A late listing for a closed browser instead skips redraw, avoiding a
// rebuild of the active view that could dismiss the iOS keyboard. Test this exception
// at the dispatcher because no single event owner defines the full redraw policy.
// The guard must name `listing`: unchanged state identity alone must not skip redraws.
test('a launch this device did not ask for still redraws the list', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), document.createElement('div')));
  mocks.renderWorkspaces.mockClear();

  // An unrelated launch nonce changes no state, but still requires the ordinary
  // non-frame redraw.
  mocks.onCb!({ kind: 'launch', nonce: 'not-this-device', state: 'pending' });

  expect(mocks.renderWorkspaces).toHaveBeenCalledTimes(1);
  vi.useRealTimers();
});

test('a listing for a browser that is already closed draws nothing', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), document.createElement('div')));
  mocks.renderWorkspaces.mockClear();

  mocks.onCb!({ kind: 'listing', path: '/a', parent: null, entries: [] });

  expect(mocks.renderWorkspaces).not.toHaveBeenCalled();
  vi.useRealTimers();
});
