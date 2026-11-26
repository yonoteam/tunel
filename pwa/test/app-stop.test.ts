// @vitest-environment jsdom
// A startup read can finish after app stop. Ignore that result to prevent redraws into
// torn-down jsdom globals, which can surface as unhandled errors in whichever test ran
// last.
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
