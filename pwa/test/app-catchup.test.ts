// @vitest-environment jsdom
//
// `models` and `notify_state` are only ever applied from a frame arriving
// live — never from a gap's catch-up (`'history'`). `cache.ts` states why:
// a catch-up frame's seq is always lower than whatever the live frame was
// that triggered the gap being noticed in the first place, so any
// `models`/`notify_state` frame reaching the app through `'history'` is
// guaranteed to describe a moment *before* whatever is already on screen.
// Applying it anyway would let a stale snapshot silently overwrite a newer,
// deliberate one once the gap it belonged to finally got filled in — a
// forgotten session reappearing, or a bell the user just turned off
// re-lighting, and neither retracted afterwards, since the activity map is
// only published when it changes.
//
// `Conn` is mocked so both the live and catch-up paths can be driven
// directly; `renderModelList` is mocked so what the app decided to show can
// be read off the call, the same pattern `app-notify.test.ts` uses.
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
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.renderWorkspaces.mockClear();
  // app.ts coalesces a `frame` event's render onto a scheduled tick (see
  // render-schedule.ts) — faking the clock is how a test gets past that.
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

// Every app a test opens is stopped after it (see the helper).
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

/** A frame arriving live, the way most of the control channel does. */
function deliverLive(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

/** A frame arriving as part of a gap's catch-up instead — driven directly,
 *  the way the connection would deliver it once a missed span is fetched
 *  back, rather than by reproducing a real reconnect. */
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

// The concrete scenario: a session is forgotten (the live activity map no
// longer carries it), and a brief reconnect around the same moment opens a
// gap. The catch-up then delivers an earlier `models` frame — from before
// the removal — still carrying the forgotten session. It must not reappear.
test('a stale models frame delivered through catch-up does not undo a removal', async () => {
  const { cache } = await openApp();
  deliverLive(cache, modelsFrame(1, ['iota', 'kappa']));
  expect(lastList().modelIds.sort()).toEqual(['iota', 'kappa']);

  // The server confirms the removal: a fresh, live activity map without it.
  deliverLive(cache, modelsFrame(2, ['kappa']));
  expect(lastList().modelIds).toEqual(['kappa']);

  // A gap closes and hands back the *earlier* snapshot — seq 1, from before
  // the removal — the way a reconnect that briefly missed the live update
  // would. `cache.ts`'s invariant is exactly this: a catch-up frame's seq
  // never exceeds what has already been applied live.
  deliverAsCatchUp(modelsFrame(1, ['iota', 'kappa']));
  expect(lastList().modelIds).toEqual(['kappa']);
});

// The same mechanism, for the other piece of state a stale catch-up frame
// could silently revive: a bell the user has since turned off.
test('a stale notify_state frame delivered through catch-up does not relight a bell', async () => {
  const { cache } = await openApp();
  deliverLive(cache, notifyStateFrame(['iota']));
  expect([...lastList().list.notify]).toEqual(['iota']);

  deliverLive(cache, notifyStateFrame([]));
  expect([...lastList().list.notify]).toEqual([]);

  deliverAsCatchUp(notifyStateFrame(['iota']));
  expect([...lastList().list.notify]).toEqual([]);
});
