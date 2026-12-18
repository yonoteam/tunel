// @vitest-environment jsdom
// A startup read can finish after app stop. Ignore that result to prevent redraws into
// torn-down jsdom globals, which can surface as unhandled errors in whichever test ran
// last.
import { test, expect, vi } from 'vitest';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';

const mocks = vi.hoisted(() => {
  let release: (v: null) => void = () => {};
  const read = new Promise<null>((resolve) => { release = resolve; });
  return {
    onCb: undefined as ((e: ConnEvent) => void) | undefined,
    deployKeyRead: read,
    releaseDeployKey: (): void => release(null),
  };
});

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

vi.mock('../src/store.js', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/store.js')>()),
  loadDeployKey: () => mocks.deployKeyRead,
}));

// Mutation: drop the `stopped` check in the `loadDeployKey().then` continuation.
// The emptied root is drawn into again, failing the final child-count assertion.
test('a deploy-key read settling after stop draws nothing', async () => {
  document.body.innerHTML = '<div id="app"></div>';
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  const app = await run(state, keys, new TraceCache(64), root);
  mocks.onCb!({ kind: 'status', state: 'live' });
  expect(root.childElementCount).toBeGreaterThan(0);

  app.stop();
  root.replaceChildren();
  mocks.releaseDeployKey();
  await mocks.deployKeyRead;
  await Promise.resolve();
  expect(root.childElementCount).toBe(0);
});

// A Stop with no link says so in red under its own nonce, is replaced by the next
// attempt, and is never timed as a green line is.
test('a not-sent Stop is red, replaces a completed result and ignores a late answer for the earlier Stop', async () => {
  const { apply, initialState } = await import('../src/model/app-model.js');
  const { renderSessionFixture: renderSession } = await import('./helpers/session-fixture.js');
  const { stopBannerClass } = await import('../src/views/session-status.js');
  const ev = (state: 'pending' | 'acknowledged' | 'not-sent', nonce: string, result?: string) =>
    ({ kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state, ...(result ? { result } : {}) }) as ConnEvent;
  let s = apply(initialState, ev('acknowledged', 'n1', 'stopped')).state;
  s = apply(s, ev('not-sent', 'local1')).state;
  const stop = s.lifecycle.stops.get('m1')!;
  expect(stop.state).toBe('not-sent');
  expect(stopBannerClass(stop), 'red, so the app never times it').toBe('is-halt');
  s = apply(s, ev('acknowledged', 'n1', 'stopped')).state;
  expect(s.lifecycle.stops.get('m1')?.state).toBe('not-sent');

  const root = document.createElement('div');
  const h = {
    onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
    onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
    onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(() => true),
    onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
    onDraftChanged: vi.fn(),
  } as never;
  renderSession(root, 'm1', {
    mode: 'running', stateWord: 'running', frames: [],
    stop: s.lifecycle.stops.get('m1') ?? null, resume: null, chat: null,
  } as never, h);
  const line = root.querySelector('[data-stop-status="not-sent"]');
  expect(line?.textContent).toContain('Not delivered. Try again.');
  (line!.querySelector('[data-dismiss]') as HTMLElement).click();
  s = apply(s, ev('not-sent', 'local2')).state;
  renderSession(root, 'm1', {
    mode: 'running', stateWord: 'running', frames: [],
    stop: s.lifecycle.stops.get('m1') ?? null, resume: null, chat: null,
  } as never, h);
  expect(root.querySelector('[data-stop-status="not-sent"]')).toBeTruthy();
});
