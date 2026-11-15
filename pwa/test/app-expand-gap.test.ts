// @vitest-environment jsdom
//
// The marker offers two choices, and the difference between them is one
// argument: how many records the tap means. Two things in `app.ts` sit between
// the button and the wire, and neither is visible from a view test — the limit
// has to reach the connection, and the cache has to be given room for that
// many records rather than for the whole span.
//
// The room matters because the cache evicts from the front and a walk fetches
// oldest-first: without a reservation a full ring throws away each fetched page
// as the next lands. Reserving the *whole* gap for a bounded tap is the
// opposite error and just as real — a hundred-record tap on a conversation of a
// thousand would raise this channel's ceiling by a thousand, which is a ceiling
// nothing lowers again.
//
// `Conn` is mocked so the ask can be read off directly with no transport in the
// way, and the views are mocked so the state the app hands them can be read off
// the call — the same pattern `app-chat.test.ts` uses.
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
    // What the cache pushed off a channel's front; nothing here tracks gaps.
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

// Every app a test opens is stopped after it (see the helper).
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

/** The app, open on one session, with a gap of `count` records announced on
 *  its trace — the state the marker is drawn from. `capacity` is the cache's
 *  own per-channel bound, kept small so an eviction is observable. */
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

/** What the walk brings back, the way the connection delivers it. */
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
  // Four asked for, six delivered: the two beyond the reservation are evicted,
  // which is what a ceiling of four means. Reserve the whole thousand-record
  // span instead and all six stay.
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
