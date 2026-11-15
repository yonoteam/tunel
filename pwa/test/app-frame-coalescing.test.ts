// @vitest-environment jsdom
//
// Reopening a stopped session subscribes from the start of its trace, and
// the server answers with one `frame` event per record — hundreds to
// thousands of them for a long session, each its own WebSocket message.
// app.ts used to call rerender() on every single one, which measured at
// 2.75s for a 512-frame replay in real Chromium (13ms batched). This pins
// the fix at the level app.ts actually wires it: drive a burst of `frame`
// events through run()'s own conn.on(...) dispatcher — the real code path,
// not a copy of it — and check how many times the view actually redrew.
//
// `Conn` is mocked so the burst can be driven directly, with no real
// transport or crypto in the way; `renderWorkspaces` is mocked as the render
// this test counts, since with no model open every rerender lands there.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import type { Frame } from '../src/wire.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

// app.ts's own module-load side effect (`void main()`) runs `document.
// getElementById('app')` synchronously the moment it is imported below —
// before `main()`'s own pairing flow would otherwise render into it. This
// test never awaits main()'s own run; it drives `run()` directly instead,
// but main() still needs somewhere harmless to render so it does not throw
// on a null root.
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
  mocks.renderWorkspaces.mockClear(); // drop run()'s own initial render

  const N = 500;
  for (let seq = 1; seq <= N; seq++) {
    mocks.onCb!({ kind: 'frame', frame: traceFrame(seq) });
  }
  // Nothing has painted yet — the burst is still pending a scheduled tick.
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

  expect(mocks.renderWorkspaces).toHaveBeenCalledTimes(1); // not dropped, not delayed indefinitely
  vi.useRealTimers();
});

// Which non-frame events redraw, which is one rule with one exception and is
// asserted here because the exception is not visible from any single owner.
//
// Everything that is not a frame redraws synchronously; a listing is the sole
// exception, and it was the sole exception before the composition point
// existed. A late listing cannot reopen a browser the user has closed, so
// nothing about the screen changed and redrawing it would rebuild a view the
// user has moved on from — which on iOS takes the keyboard with it.
//
// The guard names `listing` rather than testing whether the state came back
// unchanged, because reference identity is not the rule: a `launch` event for
// a nonce this device never sent also leaves every slice alone, and it still
// has to redraw the way it always did.
test('a launch this device did not ask for still redraws the list', async () => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), document.createElement('div')));
  mocks.renderWorkspaces.mockClear();

  // Another device's launch, or a stale one: it settles nothing here and
  // changes no slice, but the list it lands over is still redrawn.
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

  // The browse screen was never opened, so this reply is about a screen that
  // is not on the phone.
  mocks.onCb!({ kind: 'listing', path: '/a', parent: null, entries: [] });

  expect(mocks.renderWorkspaces).not.toHaveBeenCalled();
  vi.useRealTimers();
});
