// @vitest-environment jsdom
// The grey busy line of a model switch lasts INSTALLED_VISIBLE_MS from its first draw on a
// visible page. A red refusal stays until dismissed.
import { afterEach, expect, test, vi } from 'vitest';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import type { Handlers } from '../src/views/types.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';
import { INSTALLED_VISIBLE_MS } from '../src/model/deploy.js';
import { activityRow, allNativeCapabilities } from './helpers/activity-row.js';

document.body.innerHTML = '<div id="app"></div>';
const mocks = vi.hoisted(() => ({
  onEvent: undefined as ((event: ConnEvent) => void) | undefined,
  landing: vi.fn(),
}));
vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (event: ConnEvent) => void): void { mocks.onEvent = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    retryNow(): void {}
    subscribe(): void {}
    historyBounds(): undefined { return undefined; }
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    dispose(): void {}
  },
}));
vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.landing }));

let stopApp: (() => void) | undefined;
let visibility: 'visible' | 'hidden' = 'visible';
Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => visibility });
afterEach(() => {
  stopApp?.(); stopApp = undefined; vi.useRealTimers(); mocks.landing.mockClear(); visibility = 'visible';
});

async function open(openChild: boolean): Promise<{ root: HTMLElement; ownerId: string }> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  stopApp = (await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' },
    keys, new TraceCache(64), root)).stop;
  const handlers = mocks.landing.mock.calls.at(-1)![2] as Handlers;
  const parent = activityRow('parent');
  const child = activityRow('child', {
    state: 'running', execution_kind: 'native', native_state: 'discovered',
    parent_id: parent.id, origin: 'native', execution_owner_id: parent.id, authority_owner_id: parent.id,
    native_generation: 0, native_capabilities: allNativeCapabilities, execution_scope: 'owner-unit',
  });
  vi.useFakeTimers();
  mocks.onEvent!({ kind: 'status', state: 'live' });
  mocks.onEvent!({ kind: 'frame', frame: {
    v: 1, channel: 'control', seq: 1, ts: 1, type: 'models',
    content_type: 'application/json', body: { models: [parent, child].map((m) => ({
      ...m, capabilities: { ...m.capabilities, can_spawn: false },
    })) },
  } });
  vi.runAllTimers();
  handlers.onOpenModel(openChild ? child.id : parent.id);
  return { root, ownerId: parent.id };
}

function sw(modelId: string, nonce: string, result: string): void {
  mocks.onEvent!({ kind: 'harness-model', modelId, nonce, harnessModel: 'sonnet', state: 'pending' } as ConnEvent);
  mocks.onEvent!({ kind: 'harness-model', modelId, nonce, harnessModel: 'sonnet', state: 'acknowledged', result } as ConnEvent);
}
const line = (root: HTMLElement, result?: string): Element | null =>
  root.querySelector(result ? `[data-model-switch-result="${result}"]` : '[data-model-switch]');

// Mutation: never start the timer in app.ts. The busy line outlives its lifetime.
test('a busy line goes after its lifetime once drawn, and a refusal stays', async () => {
  const { root, ownerId } = await open(false);
  sw(ownerId, 'n1', 'busy');
  expect(line(root, 'busy')).not.toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS - 1);
  expect(line(root, 'busy')).not.toBeNull();
  vi.advanceTimersByTime(2);
  expect(line(root)).toBeNull();

  sw(ownerId, 'n2', 'refused');
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS * 12);
  expect(line(root, 'refused')).not.toBeNull();
});

// Mutation: expire by resident id instead of nonce. The first timer removes the second line early.
test('an older timer does not remove a newer busy line', async () => {
  const { root, ownerId } = await open(false);
  sw(ownerId, 'n1', 'busy');
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS - 1000);
  sw(ownerId, 'n2', 'busy');
  vi.advanceTimersByTime(1500);
  expect(line(root, 'busy')).not.toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS);
  expect(line(root)).toBeNull();
});

// Mutation: leave busy model-switch lines out of the unlock check. A line first drawn
// while the page was hidden then waits for an unrelated redraw before its timer starts.
test('a busy line first drawn while hidden goes its lifetime after the page becomes visible', async () => {
  const { root, ownerId } = await open(false);
  visibility = 'hidden';
  document.dispatchEvent(new Event('visibilitychange'));
  sw(ownerId, 'n1', 'busy');
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS * 3);
  expect(line(root, 'busy')).not.toBeNull();
  visibility = 'visible';
  document.dispatchEvent(new Event('visibilitychange'));
  expect(line(root, 'busy')).not.toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS - 1);
  expect(line(root, 'busy')).not.toBeNull();
  vi.advanceTimersByTime(2);
  expect(line(root)).toBeNull();
});
