// @vitest-environment jsdom
// An opened ▸ is remembered only while its message is on screen. The app
// forgets it after a render that no longer draws that message, so the same
// message appearing again later starts closed.
import { test, expect, vi, afterEach } from 'vitest';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { unfold } from '../src/views/parts.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

vi.mock('../src/store.js', () => ({
  loadPairedState: vi.fn(),
  savePairedState: vi.fn(),
  parseBundle: vi.fn(),
  loadExplorerLocation: vi.fn(),
  saveExplorerLocation: vi.fn(),
  forgetExplorerLocation: vi.fn(),
  loadDisplayPrefs: () => Promise.resolve({ formatMessages: true, thinkingAnimation: true }),
  DEFAULT_DISPLAY_PREFS: { formatMessages: true, thinkingAnimation: true },
  saveDisplayPrefs: vi.fn(() => Promise.resolve()),
  loadDiagnostics: async () => null,
  saveDiagnostics: async () => {},
  loadDeployKey: vi.fn(async () => null),
  saveDeployKey: vi.fn(async () => {}),
}));

let stop: (() => void) | undefined;
afterEach(() => { stop?.(); stop = undefined; });

async function start(): Promise<HTMLElement> {
  const { run } = await import('../src/app.js');
  const root = document.createElement('div');
  document.body.appendChild(root);
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  stop = (await run(state, keys, new TraceCache(64), root)).stop;
  return root;
}

// Mutation: remove the `pruneUnfolded` call from `rerender` in `app.ts`. The
// key outlives its message and the final ▸ comes back open.
test('the app forgets an opened ▸ after a render without its message', async () => {
  const root = await start();
  mocks.onCb!({ kind: 'status', state: 'live' });
  // The landing's top slot is replaced on every render of the landing.
  const slot = root.querySelector('[data-home-top]') as HTMLElement;
  expect(slot).not.toBeNull();
  const d = unfold({ key: 'app-prune', message: 'm', lead: 'L.', detail: 'd' });
  slot.appendChild(d);
  d.open = true;
  d.dispatchEvent(new Event('toggle'));
  expect(unfold({ key: 'app-prune', message: 'm', lead: 'L.', detail: 'd' }).open).toBe(true);

  // A status change redraws the landing, replacing the slot's children.
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  expect(root.querySelector('[data-unfold="app-prune"]')).toBeNull();
  expect(unfold({ key: 'app-prune', message: 'm', lead: 'L.', detail: 'd' }).open).toBe(false);
});
