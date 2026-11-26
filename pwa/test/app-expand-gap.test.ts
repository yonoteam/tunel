// @vitest-environment jsdom
// Verify the app passes the selected gap limit to the connection and reserves cache
// capacity for that limit. Without a reservation, front eviction can discard fetched
// pages as subsequent pages arrive. Reserving the whole gap for a bounded request would
// instead permanently raise capacity beyond the requested amount. Mock connection and
// view calls to inspect both effects.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers } from '../src/views/types.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  expanded: [] as { channel: string; limit?: number }[],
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
    expandGap(channel: string, limit?: number): void {
      mocks.expanded.push(limit === undefined ? { channel } : { channel, limit });
    }
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.expanded = [];
  mocks.renderWorkspaces.mockClear();
  mocks.renderSession.mockClear();
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

const opened = stopsAppsAfterEach();

function modelsFrame(id: string): Frame {
  return {
    v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models',
    content_type: 'application/json',
    body: { models: [{ id, state: 'running', last_activity: 1_700_000_000_000 }] },
  };
}

function traceFrame(seq: number): Frame {
  return {
    v: 1, channel: 'trace/m1', seq, ts: 1_700_000_000_000 + seq, type: 'trace',
    content_type: 'application/json', body: { text: `record ${seq}` },
  };
}

function handlers(): Handlers {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

/** Keep per-channel capacity small so the test can detect eviction and distinguish a
 * bounded reservation from one for the whole gap.
 */
async function openWithGap(count: number, capacity: number): Promise<{ h: Handlers; cache: TraceCache }> {
  vi.useRealTimers(); // fake-indexeddb completes its startup read on a real task
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(capacity);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, cache, root));
  cache.append(modelsFrame('m1'));
  mocks.onCb!({ kind: 'frame', frame: modelsFrame('m1') });
  vi.runAllTimers();
  const h = handlers();
  h.onOpenModel('m1');
  mocks.onCb!({ kind: 'gap', channel: 'trace/m1', from: 1, to: count, count });
  vi.runAllTimers();
  return { h, cache };
}

function deliverHistory(from: number, to: number): void {
  const frames: Frame[] = [];
  for (let s = from; s <= to; s += 1) frames.push(traceFrame(s));
  mocks.onCb!({ kind: 'history', channel: 'trace/m1', frames });
  vi.runAllTimers();
}

test('the marker\'s choice reaches the connection as a limit, or as no limit at all', async () => {
  const { h } = await openWithGap(1000, 512);

  h.onExpandGap('trace/m1', 100);
  expect(mocks.expanded).toEqual([{ channel: 'trace/m1', limit: 100 }]);

  h.onExpandGap('trace/m1');
  expect(mocks.expanded[1]).toEqual({ channel: 'trace/m1' });
});

test('a bounded ask makes room for the page it asked for, not for the whole conversation', async () => {
  // Deliver more records than requested to expose the reservation size. Reserving the
  // full gap would retain all six instead of evicting two.
  const { h, cache } = await openWithGap(1000, 2);
  h.onExpandGap('trace/m1', 4);
  deliverHistory(1, 6);
  expect(cache.frames('trace/m1').map((f) => f.seq)).toEqual([3, 4, 5, 6]);
});

test('an ask for everything makes room for everything', async () => {
  const { h, cache } = await openWithGap(1000, 2);
  h.onExpandGap('trace/m1');
  deliverHistory(1, 6);
  expect(cache.frames('trace/m1').map((f) => f.seq)).toEqual([1, 2, 3, 4, 5, 6]);
});
