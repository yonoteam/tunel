// @vitest-environment jsdom
import { afterEach, expect, test, vi } from 'vitest';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import type { Handlers } from '../src/views/types.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';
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
    subscribe(): void {}
    historyBounds(): undefined { return undefined; }
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    dispose(): void {}
  },
}));
vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.landing }));

let stop: (() => void) | undefined;
afterEach(() => { stop?.(); stop = undefined; vi.useRealTimers(); mocks.landing.mockClear(); });

// Keep app mode based on outer state even when native work is active. Native-only outer
// states project to stopped. Replacing mode with native liveness would fail the
// `data-mode` and settled-tail assertions for those rows.
test.each([
  ['independent', 'reconfiguring', undefined, 'running', 'reconfiguring', true, false, false],
  ['native', 'running', 'discovered', 'running', 'discovered', false, true, false],
  ['native', 'discovered', 'discovered', 'stopped', 'discovered', false, true, false],
  ['native', 'running', 'cancelling', 'running', 'cancelling', false, true, true],
  ['native', 'cancelling', 'cancelling', 'stopped', 'cancelling', false, true, true],
  ['native', 'running', 'unknown', 'running', 'unknown', false, false, false],
  ['native', 'unknown', 'unknown', 'stopped', 'unknown', false, false, false],
  ['native', 'stopped', 'discovered', 'stopped', 'discovered', false, true, false],
] as const)('renders %s outer=%s native=%s through run()', async (
  kind, outerState, nativeState, mode, word, stopOffered, cancelOffered, cancelDisabled,
) => {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  stop = (await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' },
    keys, new TraceCache(64), root)).stop;
  const handlers = mocks.landing.mock.calls.at(-1)![2] as Handlers;
  const parent = activityRow('parent');
  const row = activityRow('subject', {
    state: outerState, execution_kind: kind, native_state: nativeState,
    ...(kind === 'native' ? { parent_id: parent.id, origin: 'native',
      execution_owner_id: parent.id, authority_owner_id: parent.id } : {}),
    native_generation: 0, native_capabilities: allNativeCapabilities, execution_scope: 'owner-unit',
  });
  vi.useFakeTimers();
  mocks.onEvent!({ kind: 'status', state: 'live' });
  mocks.onEvent!({ kind: 'frame', frame: {
    v: 1, channel: 'control', seq: 1, ts: 1, type: 'models',
    content_type: 'application/json', body: { models: [parent, row].map((model) => ({
      ...model, capabilities: { ...model.capabilities, can_spawn: false },
    })) },
  } });
  vi.runAllTimers();
  handlers.onOpenModel(row.id);

  expect.soft(root.querySelector('[data-mode]')?.getAttribute('data-mode')).toBe(mode);
  expect.soft(root.querySelector('.trace-tail')?.classList.contains('trace-tail--settled')).toBe(mode === 'stopped');
  expect.soft(root.querySelector('.state-slot [data-state]')?.getAttribute('data-state')).toBe(word);
  expect.soft(root.querySelector<HTMLTextAreaElement>('[data-chat]')?.disabled).toBe(kind === 'native');
  expect.soft(root.querySelector('[data-stop]') !== null).toBe(stopOffered);
  expect.soft(root.querySelector('[data-pick-up]')).toBeNull();
  expect.soft(root.querySelector('[data-session-remove]')).toBeNull();
  const cancel = root.querySelector<HTMLElement>('[data-cancel-native]');
  expect.soft(cancel !== null).toBe(cancelOffered);
  if (cancel) expect.soft(cancel.getAttribute('aria-disabled') === 'true').toBe(cancelDisabled);
  expect.soft(root.querySelector('[data-native-owner-stop]') !== null).toBe(kind === 'native');
  expect.soft(root.querySelector('[data-native-read-only]') !== null).toBe(kind === 'native');
  expect.soft(root.querySelector('[data-context-gauge]') !== null).toBe(kind === 'independent' || nativeState === 'discovered');
  expect.soft(root.querySelector('[data-model-picker]') !== null).toBe(kind === 'independent');
  expect.soft(root.querySelector('[data-open-files]')).not.toBeNull();
});
