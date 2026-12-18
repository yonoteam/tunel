// @vitest-environment jsdom
// Read notification opt-ins from live per-device state through `run()` and inspect the
// workspace renderer's projected list. The frame uses `seq: 0`, so cache reads can
// return a stale set. Keep `TraceCache` real to reproduce that failure while mocking
// transport and the workspace view.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers, ListView, ModelRow } from '../src/views/types.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  notified: [] as { modelId: string; on: boolean }[],
  pushedToServer: [] as string[],
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(sub: string): void { mocks.pushedToServer.push(sub); }
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return ''; }
    hasPendingForget(): boolean { return false; }
    sendNotify(modelId: string, on: boolean): void { mocks.notified.push({ modelId, on }); }
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.notified = [];
  mocks.pushedToServer = [];
  mocks.renderWorkspaces.mockClear();
  // Advance the fake clock to run the coalesced frame render.
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  Reflect.deleteProperty(navigator, 'serviceWorker');
  Reflect.deleteProperty(window, 'PushManager');
});

const opened = stopsAppsAfterEach();

/** Install service-worker and push APIs absent from jsdom. The refusal mode models iOS
 * permission failure at startup followed by success during a user gesture.
 * Without these APIs, jsdom also covers browsers with no push support.
 */
function pushEnv(): { attempts: number; refuse: boolean; gate: Promise<void> } {
  const env = { attempts: 0, refuse: false, gate: Promise.resolve() };
  const registration = {
    pushManager: {
      getSubscription: async () => {
        if (env.refuse) throw new Error('no permission without a user gesture');
        return { endpoint: 'https://push.example/abc' };
      },
      subscribe: async () => ({ endpoint: 'https://push.example/abc' }),
    },
  };
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: { register: async () => { env.attempts++; await env.gate; return registration; } },
  });
  Object.defineProperty(window, 'PushManager', { configurable: true, value: class {} });
  return env;
}

async function settle(ticks = 20): Promise<void> {
  for (let i = 0; i < ticks; i++) await Promise.resolve();
}

/** The connection reports a state change, then the scheduled render runs. */
function linkIs(state: 'live' | 'reconnecting'): void {
  mocks.onCb!({ kind: 'status', state });
  vi.runAllTimers();
}

/** Draw the last projected landing with the real renderer, which owns the alerts
 * message, and say whether that message is on screen. */
async function alertsMessageShown(): Promise<boolean> {
  const actual = await vi.importActual<typeof import('../src/views/workspaces.js')>('../src/views/workspaces.js');
  const call = mocks.renderWorkspaces.mock.calls.at(-1)!;
  const root = document.createElement('div');
  actual.renderWorkspaces(root, call[1], call[2], call[3]);
  return root.querySelector('[data-alerts-blocked]') !== null;
}

/** Cache before emitting, matching connection order, then run the scheduled render.
 */
function deliver(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

/** The server sends the complete, sorted per-device opt-in set with sequence zero. A
 * shared-log sequence would advance replay progress and could hide a real gap.
 */
function notifyStateFrame(models: string[]): Frame {
  return {
    v: 1, channel: 'control', seq: 0, ts: 1_700_000_000_000, type: 'notify_state',
    content_type: 'application/json', body: { models },
  };
}

function heartbeat(seq: number): Frame {
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'heartbeat',
    content_type: 'application/json', body: {},
  };
}

/** The frame builder accepts `unknown` so invalid activity bodies can reach the app parser
 * in rejection tests.
 */
function modelsFrame(body: unknown, seq = 1): Frame {
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json', body: { models: body },
  };
}

/** Expected view rows include parser defaults for metadata omitted by older servers.
 */
function asRendered(rows: Array<Record<string, unknown>>): Array<Record<string, unknown>> {
  return rows.map((r) => ({
    ...r,
    harness: 'claude-code',
    finished_children: typeof r.finished_children === 'number' ? r.finished_children : 0,
    failed_children: typeof r.failed_children === 'number' ? r.failed_children : 0,
    name: typeof r.name === 'string' ? r.name : r.id,
    workspace_id: typeof r.workspace_id === 'string' ? r.workspace_id : `legacy-model:${r.id}`,
    workspace_label: typeof r.workspace_label === 'string'
      ? r.workspace_label : (typeof r.name === 'string' ? r.name : r.id),
    origin: typeof r.origin === 'string' ? r.origin : 'operator',
    capabilities: { coordinator: (r.capabilities as { coordinator?: unknown } | undefined)?.coordinator === true },
    execution_kind: typeof r.execution_kind === 'string' ? r.execution_kind : 'independent',
    execution_owner_id: typeof r.execution_owner_id === 'string' ? r.execution_owner_id : r.id,
    authority_owner_id: typeof r.authority_owner_id === 'string' ? r.authority_owner_id : r.id,
    execution_scope: typeof r.execution_scope === 'string' ? r.execution_scope : 'unknown',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
      ...(r.native_capabilities as Record<string, unknown> | undefined),
    },
  }));
}

function lastRender(): { h: Handlers; list: ListView; models: ModelRow[] } {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  const groups = call[1] as { residents: ModelRow[] }[];
  const options = call[3] as { list: ListView };
  return { h: call[2] as Handlers, list: options.list, models: groups.flatMap((group) => group.residents) };
}

async function openApp(
  cache = new TraceCache(512),
): Promise<{ h: Handlers; cache: TraceCache; root: HTMLElement }> {
  vi.useRealTimers(); // fake-indexeddb completes its startup read on a real task
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, cache, root));
  return { h: lastRender().h, cache, root };
}

test('a phone that has heard nothing is opted into nothing', async () => {
  await openApp();
  expect([...lastRender().list.notify]).toEqual([]);
});

test('the set the server sends is the set the list draws from', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1', 'm3']));
  expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm3']);
});

// Merging would make notification removal ineffective.
test('a later set replaces the earlier one rather than adding to it', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1', 'm3']));
  deliver(cache, notifyStateFrame(['m3']));
  expect([...lastRender().list.notify]).toEqual(['m3']);
});

// All `notify_state` frames use sequence zero. The cache deduplicates by sequence,
// retaining the first until front eviction removes it. Deriving notification state from
// that cache would display stale opt-ins until unrelated traffic caused eviction. Read
// live frames into model state instead.
test('the newest set wins where the cache is still holding the oldest', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1']));
  deliver(cache, notifyStateFrame(['m1', 'm2']));
  expect(cache.frames('control').filter((f) => f.type === 'notify_state'))
    .toEqual([notifyStateFrame(['m1'])]);
  expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm2']);
});

// An empty final set exposes a merge that fails to remove the last notification opt-in.
test('turning the last one off leaves no bell on', async () => {
  // Use a small cache to evict sequence zero and verify model notification state is
  // independent of cached frames.
  const { cache } = await openApp(new TraceCache(4));
  deliver(cache, notifyStateFrame(['m1']));
  for (let seq = 1; seq <= 6; seq++) deliver(cache, heartbeat(seq));
  expect(cache.frames('control').some((f) => f.type === 'notify_state')).toBe(false);
  expect([...lastRender().list.notify]).toEqual(['m1']);

  deliver(cache, notifyStateFrame([]));
  expect([...lastRender().list.notify]).toEqual([]);
});

test('tapping a bell asks the server, and claims nothing until it answers', async () => {
  const { h, cache } = await openApp();
  h.onSetNotify('m1', true);
  expect(mocks.notified).toEqual([{ modelId: 'm1', on: true }]);
  // Do not show an opt-in until the server confirms storage. A failed write must not
  // suggest this phone will receive alerts.
  expect([...lastRender().list.notify]).toEqual([]);

  deliver(cache, notifyStateFrame(['m1']));
  expect([...lastRender().list.notify]).toEqual(['m1']);

  h.onSetNotify('m1', false);
  expect(mocks.notified.at(-1)).toEqual({ modelId: 'm1', on: false });
});

// iOS requires a user gesture to establish push permission. Enabling a bell supplies
// that gesture and retries startup subscription failure. Without retry, stored opt-ins
// could appear enabled while no alerts can reach the phone.
test('a bell turned on establishes the subscription a first run could not', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h } = await openApp();
  linkIs('live');
  await settle();
  expect(push.attempts).toBe(1);
  expect(mocks.pushedToServer).toEqual([]);

  push.refuse = false;
  h.onSetNotify('m1', true);
  await settle();
  expect(push.attempts).toBe(2);
  expect(mocks.pushedToServer).toHaveLength(1);
});

test('a bell turned on again leaves a subscription that already took alone', async () => {
  const push = pushEnv();
  const { h } = await openApp();
  linkIs('live');
  await settle();
  expect(push.attempts).toBe(1);
  h.onSetNotify('m1', true);
  h.onSetNotify('m2', true);
  await settle();
  expect(push.attempts).toBe(1);
});

// Disabling notifications must not trigger a permission prompt to enable them.
test('a bell turned off never reaches for a subscription', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h } = await openApp();
  linkIs('live');
  await settle();
  expect(push.attempts).toBe(1);
  h.onSetNotify('m1', false);
  await settle();
  expect(push.attempts).toBe(1);
});

// Report delivery capability separately from notification routing so the list can warn
// when opt-ins exist but alerts cannot arrive.
test('a phone that cannot receive an alert is a phone the list is told about', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h, cache } = await openApp();
  h.onSetNotify('m1', true);
  await settle();
  deliver(cache, notifyStateFrame(['m1']));
  expect(lastRender().list.canReceiveAlerts).toBe(false);
  expect([...lastRender().list.notify]).toEqual(['m1']);
});

test('a phone that can receive one is not warned about anything', async () => {
  pushEnv();
  const { h, cache } = await openApp();
  h.onSetNotify('m1', true);
  await settle();
  deliver(cache, notifyStateFrame(['m1']));
  expect(lastRender().list.canReceiveAlerts).toBe(true);
});

// Subscription completion is asynchronous and must trigger its own render. Waiting for
// another server frame could leave delivery warnings stale indefinitely.
test('the browser answering the tap reaches the screen on its own', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h } = await openApp();
  linkIs('live');
  await settle();
  expect(lastRender().list.canReceiveAlerts).toBe(false);

  push.refuse = false;
  const before = mocks.renderWorkspaces.mock.calls.length;
  h.onSetNotify('m1', true);
  await settle();
  expect(mocks.renderWorkspaces.mock.calls.length).toBeGreaterThan(before);
  expect(lastRender().list.canReceiveAlerts).toBe(true);
});

// Reopening the app runs before the link is live. Setting push up then could not reach
// the server and used to leave "Alerts are off" on screen with notifications allowed.
test('push setup waits for the link and no alerts message shows meanwhile', async () => {
  const push = pushEnv();
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1']));
  await settle();
  expect([...lastRender().list.notify]).toEqual(['m1']);
  expect(await alertsMessageShown()).toBe(false);
  expect(mocks.pushedToServer).toEqual([]);
  expect(push.attempts).toBe(0);

  linkIs('live');
  await settle();
  expect(mocks.pushedToServer).toHaveLength(1);
  expect(await alertsMessageShown()).toBe(false);
});

test('a failed setup shows the message and a later live link retries it', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1']));
  linkIs('live');
  await settle();
  expect(push.attempts).toBe(1);
  expect(await alertsMessageShown()).toBe(true);

  push.refuse = false;
  linkIs('reconnecting');
  linkIs('live');
  await settle();
  expect(push.attempts).toBe(2);
  expect(mocks.pushedToServer).toHaveLength(1);
  expect(await alertsMessageShown()).toBe(false);
});

// The link going live and a bell tap can both ask for setup before either finishes.
// One setup serves both, and its answer lands on the state as it is when the answer
// comes, so a set the server sent meanwhile is not rolled back.
test('a bell tap and a live link at once run push setup once', async () => {
  const push = pushEnv();
  let release!: () => void;
  push.gate = new Promise<void>((resolve) => { release = resolve; });
  const { h, cache } = await openApp();
  linkIs('live');
  h.onSetNotify('m1', true);
  await settle();
  deliver(cache, notifyStateFrame(['m1']));
  expect([...lastRender().list.notify]).toEqual(['m1']);

  release();
  await settle();
  expect(push.attempts).toBe(1);
  expect(mocks.pushedToServer).toHaveLength(1);
  expect([...lastRender().list.notify]).toEqual(['m1']);
  expect(lastRender().list.canReceiveAlerts).toBe(true);
});

// Exercise `parseActivity` through the app dispatcher. A parser-only test cannot detect
// rejected frames still replacing models or failing to display an error.
test('an activity map whose models is not a list of rows is ignored, and the list keeps what it had', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const { cache } = await openApp();
    const good = [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }];
    deliver(cache, modelsFrame(good, 1));
    expect(lastRender().models).toEqual(asRendered(good));
    expect(lastRender().list.frameError).toBeFalsy();

    deliver(cache, modelsFrame('not an array', 2));
    expect(lastRender().models).toEqual(asRendered(good));
    expect(lastRender().list.frameError).toBe(true);

    const updated = [{ id: 'm1', state: 'stopped', last_activity: 1_700_000_000_900 }];
    deliver(cache, modelsFrame(updated, 3));
    expect(lastRender().models).toEqual(asRendered(updated));
    expect(lastRender().list.frameError).toBeFalsy();
    expect(diagnostic.mock.calls).toEqual([["the resident list could not be read: models must be an array"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// An invalid notification id list must preserve the previous set and display an error,
// rather than clear opt-ins or throw while constructing a set.
test('a notify_state whose models is not a list of ids is ignored, and the bells keep what they had', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const { cache } = await openApp();
    deliver(cache, notifyStateFrame(['m1']));
    expect([...lastRender().list.notify]).toEqual(['m1']);
    expect(lastRender().list.frameError).toBeFalsy();

    deliver(cache, {
      v: 1, channel: 'control', seq: 0, ts: 1_700_000_000_001, type: 'notify_state',
      content_type: 'application/json', body: { models: [1, 2] },
    });
    expect([...lastRender().list.notify]).toEqual(['m1']);
    expect(lastRender().list.frameError).toBe(true);

    deliver(cache, notifyStateFrame(['m1', 'm2']));
    expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm2']);
    expect(lastRender().list.frameError).toBeFalsy();
    expect(diagnostic.mock.calls).toEqual([["this device’s alerts could not be read: models must be a list of session ids"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// A listing parse error must reach the browse screen. Emitting an error from `Conn`
// alone cannot detect the app discarding it and leaving a folder tap with no response.
// Keep the browser view real and inspect its DOM.
test('a listing the app cannot read says so on the browse screen it was asked for from', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const { h, root } = await openApp();
    h.onOpenBrowser();
    expect(root.querySelector('[data-browse-error]')).toBeNull();

    mocks.onCb!({ kind: 'error', message: 'a listing could not be read: entries must be an array', about: 'listing' });
    const shown = root.querySelector('[data-browse-error]');
    expect(shown?.textContent).toBe('This folder could not be read.');

    // Retain the error for the workspace list too, including when a listing fails while
    // browsing is closed.
    h.onCloseBrowser();
    expect(lastRender().list.frameError).toBe(true);
    expect(diagnostic.mock.calls).toEqual([["a listing could not be read: entries must be an array"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

test('a server error that is not about a listing does not blame the folder', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    // Transport errors also report lag and protocol refusals. Those errors do not imply
    // a directory read failed and must not be displayed as folder errors.
    const { h, root } = await openApp();
    h.onOpenBrowser();

    mocks.onCb!({ kind: 'error', message: 'live stream lagged; resubscribe' });

    expect(root.querySelector('[data-browse-error]')).toBeNull();
    expect(diagnostic.mock.calls).toEqual([["live stream lagged; resubscribe"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// Read current app state after awaiting push subscription. Spreading state before the
// await would capture an older snapshot and overwrite activity received during worker
// registration, subscription lookup and VAPID setup. Control is already subscribed
// then. Since activity publishes only on changes, the resulting empty list could
// persist.
// Async state updates must read the current state after completion rather than spread
// a snapshot captured before the await.
test('an activity snapshot that lands while the push subscription is in flight is not overwritten by it', async () => {
  // Hold subscription completion to reproduce activity arriving during startup. jsdom's
  // immediate push refusal cannot expose that ordering.
  let release!: () => void;
  const held = new Promise<void>((r) => { release = r; });
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: {
      register: async () => ({
        pushManager: {
          getSubscription: async () => { await held; return { endpoint: 'https://push.example/abc' }; },
          subscribe: async () => ({ endpoint: 'https://push.example/abc' }),
        },
      }),
    },
  });
  Object.defineProperty(window, 'PushManager', { configurable: true, value: class {} });

  const cache = new TraceCache(512);
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  const booted = run(state, keys, cache, document.createElement('div'));
  await settle();

  const rows = [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }];
  deliver(cache, modelsFrame(rows, 1));
  expect(lastRender().models).toEqual(asRendered(rows));

  release();
  opened(await booted);
  vi.runAllTimers();
  expect(lastRender().models).toEqual(asRendered(rows));
});
