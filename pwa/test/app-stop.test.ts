// @vitest-environment jsdom
//
// `stop()` means stop: a startup read `run()` did not await, settling after
// the app stopped, draws nothing. Before this, such a read redrew into a
// document the test runner had already torn down, and a loaded machine
// reported it as an unhandled error against whichever file ran last.
import { test, expect, vi } from 'vitest';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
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

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/store.js', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/store.js')>()),
  loadDeployKey: () => mocks.deployKeyRead,
}));

// Property: the deploy-key read that settles after `stop()` does not redraw.
// Mutation: drop the `stopped` check in the `loadDeployKey().then`
// continuation — the emptied root is drawn into again and the last
// expectation fails.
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
