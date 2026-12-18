// @vitest-environment jsdom
// The deploy card's red decline slider reaches the connection through `run()`:
// a slide sends the decline and holds the slider; a refusal, silence or a
// link that could not send resets it and the card continues; a cancelled
// stage waits for the updater's `withdrawn`, which ends the card.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { slide } from './gesture.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  declines: [] as string[],
  sent: true,
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    sendDeployDecline(requestId: string): Promise<boolean> {
      mocks.declines.push(requestId);
      return Promise.resolve(mocks.sent);
    }
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.declines = [];
  mocks.sent = true;
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  Reflect.deleteProperty(navigator, 'serviceWorker');
});

const opened = stopsAppsAfterEach();

const CARD: Frame = {
  v: 1, channel: 'update', seq: 1, ts: 1, type: 'deploy_card', content_type: 'application/json',
  body: {
    request_id: 'req-1', bundle_sha256: 'a'.repeat(64), short_hash: 'a1b2c3d4', serial: 1,
    targets: [{ name: 'tunel-cp', bytes: 10 }], staged_at: Date.now(), expires_at: Date.now() + 30 * 60_000,
    provenance: 'ci',
  },
};
const MODELS: Frame = {
  v: 1, channel: 'control', seq: 1, ts: 1, type: 'models', content_type: 'application/json', body: { models: [] },
};

async function openApp(): Promise<HTMLElement> {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(64), root));
  mocks.onCb!({ kind: 'status', state: 'live' });
  return root;
}

async function emit(e: ConnEvent): Promise<void> {
  mocks.onCb!(e);
  await vi.advanceTimersByTimeAsync(100);
}

const decline = (root: HTMLElement) => root.querySelector('[data-deploy-decline]') as HTMLElement | null;

// Mutations: drop `onDeployDecline` from the handlers and the card draws no
// decline slider; ignore a false send and the slider stays held.
test('a slide declines the staged deploy, and only a cancelled stage keeps the slider held', async () => {
  const root = await openApp();
  await emit({ kind: 'frame', frame: MODELS });
  await emit({ kind: 'frame', frame: CARD });
  expect(decline(root)).not.toBeNull();

  slide(decline(root)!);
  await vi.advanceTimersByTimeAsync(100);
  expect(mocks.declines).toEqual(['req-1']);
  expect(decline(root)!.getAttribute('aria-disabled')).toBe('true');

  await emit({ kind: 'deploy-decline-answer', requestId: 'req-1', result: 'refused' });
  expect(decline(root)!.getAttribute('aria-disabled')).toBe('false');

  mocks.sent = false;
  slide(decline(root)!);
  await vi.advanceTimersByTimeAsync(100);
  expect(mocks.declines).toEqual(['req-1', 'req-1']);
  expect(decline(root)!.getAttribute('aria-disabled')).toBe('false');

  mocks.sent = true;
  slide(decline(root)!);
  await vi.advanceTimersByTimeAsync(100);
  await emit({ kind: 'deploy-decline-answer', requestId: 'req-1', result: 'cancelled' });
  expect(decline(root)!.getAttribute('aria-disabled')).toBe('true');
  await emit({ kind: 'frame', frame: {
    v: 1, channel: 'update', seq: 2, ts: 2, type: 'deploy_result', content_type: 'application/json',
    body: { request_id: 'req-1', serial: 1, outcome: 'withdrawn', message: '' },
  } });
  expect(root.querySelector('[data-deploy-request]')).toBeNull();
});
