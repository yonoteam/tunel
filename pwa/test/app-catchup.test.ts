// @vitest-environment jsdom
// Apply `models` and `notify_state` only from live frames. History fetched for a gap
// precedes the live sequence that exposed the gap. Applying those snapshots could
// restore a removed session or re-enable a disabled notification. The activity map is
// published only on changes, so another snapshot may not correct the stale display.
//
// Mock the connection to deliver both paths directly and inspect `renderWorkspaces`
// calls.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers, ListView } from '../src/views/types.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    // Gap tracking is outside this connection mock.
    noteEvicted(): void {}
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return ''; }
    hasPendingForget(): boolean { return false; }
    sendNotify(): void {}
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.renderWorkspaces.mockClear();
  // Use the fake clock to execute the render scheduled by `render-schedule.ts`.
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

const opened = stopsAppsAfterEach();

function modelsFrame(seq: number, ids: string[]): Frame {
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json',
    body: { models: ids.map((id) => ({ id, state: 'running', last_activity: 1_700_000_000_000 })) },
  };
}

function notifyStateFrame(models: string[]): Frame {
  return {
    v: 1, channel: 'control', seq: 0, ts: 1_700_000_000_000, type: 'notify_state',
    content_type: 'application/json', body: { models },
  };
}

function deliverLive(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

/** Deliver a history event directly to test the gap catch-up path without a real
 * reconnect.
 */
function deliverAsCatchUp(frame: Frame): void {
  mocks.onCb!({ kind: 'history', channel: frame.channel, frames: [frame] });
  vi.runAllTimers();
}

function lastList(): { modelIds: string[]; list: ListView } {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  const groups = call[1] as { residents: { id: string }[] }[];
  const list = (call[3] as { list: ListView }).list;
  return { modelIds: groups.flatMap((group) => group.residents.map((r) => r.id)), list };
}

async function openApp(): Promise<{ cache: TraceCache }> {
  vi.useRealTimers(); // fake-indexeddb completes its startup read on a real task
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, cache, root));
  return { cache };
}

// A reconnect during removal can fetch a `models` snapshot from before the removal.
// That snapshot must not restore the removed session.
test('a stale models frame delivered through catch-up does not undo a removal', async () => {
  const { cache } = await openApp();
  deliverLive(cache, modelsFrame(1, ['iota', 'kappa']));
  expect(lastList().modelIds.sort()).toEqual(['iota', 'kappa']);

  deliverLive(cache, modelsFrame(2, ['kappa']));
  expect(lastList().modelIds).toEqual(['kappa']);

  // Gap history has no sequence newer than the live update already applied.
  deliverAsCatchUp(modelsFrame(1, ['iota', 'kappa']));
  expect(lastList().modelIds).toEqual(['kappa']);
});

test('a stale notify_state frame delivered through catch-up does not relight a bell', async () => {
  const { cache } = await openApp();
  deliverLive(cache, notifyStateFrame(['iota']));
  expect([...lastList().list.notify]).toEqual(['iota']);

  deliverLive(cache, notifyStateFrame([]));
  expect([...lastList().list.notify]).toEqual([]);

  deliverAsCatchUp(notifyStateFrame(['iota']));
  expect([...lastList().list.notify]).toEqual([]);
});
