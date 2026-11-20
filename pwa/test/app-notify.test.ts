// @vitest-environment jsdom
//
// Where the bells' state comes from, driven through run()'s own dispatcher and
// its own handlers rather than a copy of them.
//
// The view's tests can only be handed a ListView and asked what they draw. The
// other half is which ListView the app arrives at, and for notifications that
// half is the whole defect surface: the set is the server's, it arrives as a
// frame with no seq of its own, and taking it from the wrong place gives a
// screen that is confidently wrong about what this phone will be woken for.
//
// `Conn` is mocked so frames can be driven directly, with no transport or
// crypto in the way; the workspace landing is mocked so its projected list
// state and handlers can be read off the call. The `TraceCache` is real, because one of the
// tests below is about what the cache does to these frames.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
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

vi.mock('../src/conn.js', () => ({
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
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.notified = [];
  mocks.pushedToServer = [];
  mocks.renderWorkspaces.mockClear();
  // A frame does not redraw where it lands: app.ts coalesces renders onto a
  // scheduled tick, so that replaying a long trace paints once rather than
  // once per record. Faking the clock is how a test gets to that paint.
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  Reflect.deleteProperty(navigator, 'serviceWorker');
  Reflect.deleteProperty(window, 'PushManager');
});

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

/** A browser that will, or will not, hand this app a push subscription.
 *
 *  jsdom has neither `navigator.serviceWorker` nor `PushManager` — which is
 *  itself one of the cases this app has to survive, a browser with no push at
 *  all — so the rest are installed here. `refuse` is the iOS case that the
 *  gesture-time retry exists for: the permission prompt is only granted from a
 *  user gesture, so the same call that fails at startup succeeds on a tap. */
function pushEnv(): { attempts: number; refuse: boolean } {
  const env = { attempts: 0, refuse: false };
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
    value: { register: async () => { env.attempts++; return registration; } },
  });
  Object.defineProperty(window, 'PushManager', { configurable: true, value: class {} });
  return env;
}

/** Lets a promise chain with no timers in it run to the end. */
async function settle(ticks = 20): Promise<void> {
  for (let i = 0; i < ticks; i++) await Promise.resolve();
}

/** Hands a frame to the app the way the connection does — cached first, then
 *  emitted — and lets the coalesced render it schedules actually happen. */
function deliver(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

/** A device's own opt-ins, exactly as tunneld synthesises them: the whole set,
 *  sorted, and with no seq — it is per-device state rather than something read
 *  out of the channel's shared log, and a seq would let it advance that log's
 *  high-water mark and hide a real replay gap behind it. */
function notifyStateFrame(models: string[]): Frame {
  return {
    v: 1, channel: 'control', seq: 0, ts: 1_700_000_000_000, type: 'notify_state',
    content_type: 'application/json', body: { models },
  };
}

/** An ordinary control-channel frame, which does carry a seq. */
function heartbeat(seq: number): Frame {
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'heartbeat',
    content_type: 'application/json', body: {},
  };
}

/** The activity map. `body` is deliberately `unknown` rather than
 *  `ModelRow[]` — the malformed-body tests below need to hand it something
 *  that is not a valid list of rows at all. */
function modelsFrame(body: unknown, seq = 1): Frame {
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json', body: { models: body },
  };
}

/** The same rows as they reach the view, including additive metadata defaults
 *  supplied by the parser when an older server omitted them. */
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

/** The arguments of the last list render: what the app decided to show. */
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

// The default, and the point of the redesign: an app that has not been told
// anything is not opted into anything.
test('a phone that has heard nothing is opted into nothing', async () => {
  await openApp();
  expect([...lastRender().list.notify]).toEqual([]);
});

test('the set the server sends is the set the list draws from', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1', 'm3']));
  expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm3']);
});

// The frame carries the whole set, so a session dropped from it has to leave
// the bells too. Merging would make turning one off impossible.
test('a later set replaces the earlier one rather than adding to it', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1', 'm3']));
  deliver(cache, notifyStateFrame(['m3']));
  expect([...lastRender().list.notify]).toEqual(['m3']);
});

// The trap this test exists for: `notify_state` carries seq 0, and the cache is
// keyed on seq. It discards a frame whose neighbour already holds that seq —
// which every `notify_state` after the first one does — and it evicts from the
// front of the ring, exactly where seq 0 sorts, so how long the first one stays
// there depends on how much traffic has been through since. Built on the cache,
// this screen would show the first answer ever received, until some quantity of
// unrelated frames silently changed which answer it showed. So the app reads
// the live frame and keeps the set itself, and this drives the cache into the
// state that would get it wrong.
test('the newest set wins where the cache is still holding the oldest', async () => {
  const { cache } = await openApp();
  deliver(cache, notifyStateFrame(['m1']));
  deliver(cache, notifyStateFrame(['m1', 'm2']));
  // The cache kept the first and dropped the second: both are seq 0.
  expect(cache.frames('control').filter((f) => f.type === 'notify_state'))
    .toEqual([notifyStateFrame(['m1'])]);
  expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm2']);
});

// The last bell going off is the case a merge gets wrong and nothing else
// catches: every other set here has something left in it afterwards, so an app
// that added to the set instead of replacing it would still look right.
test('turning the last one off leaves no bell on', async () => {
  // A small ring, so ordinary control traffic pushes the front of it off —
  // which is where every `notify_state` sits. The app is indifferent to that,
  // and this says so: the set is its own, and nothing reads the cache back.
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
  // Not moved optimistically: the server answers with what it stored, and a
  // write that did not land must not leave a bell lit over an alert this phone
  // will never get.
  expect([...lastRender().list.notify]).toEqual([]);

  deliver(cache, notifyStateFrame(['m1']));
  expect([...lastRender().list.notify]).toEqual(['m1']);

  h.onSetNotify('m1', false);
  expect(mocks.notified.at(-1)).toEqual({ modelId: 'm1', on: false });
});

// The device-level subscription: the channel an alert is delivered over, as
// distinct from which sessions may use it. Establishing it needs a user gesture
// on iOS, and this app has exactly one moment that qualifies — a bell being
// turned on, which is also the only moment the user has said they want to be
// woken. Without this the whole feature is inert on a fresh install: every bell
// lights, and nothing ever rings.
test('a bell turned on establishes the subscription a first run could not', async () => {
  const push = pushEnv();
  push.refuse = true; // startup: nobody tapped anything, so the browser refuses
  const { h } = await openApp();
  expect(push.attempts).toBe(1);
  expect(mocks.pushedToServer).toEqual([]);

  push.refuse = false; // the tap is the gesture
  h.onSetNotify('m1', true);
  await settle();
  expect(push.attempts).toBe(2);
  expect(mocks.pushedToServer).toHaveLength(1);
});

// And only until it takes. A subscription is not re-established per bell: the
// browser is asked once, and every later tap is only the routing question.
test('a bell turned on again leaves a subscription that already took alone', async () => {
  const push = pushEnv();
  const { h } = await openApp();
  expect(push.attempts).toBe(1);
  h.onSetNotify('m1', true);
  h.onSetNotify('m2', true);
  await settle();
  expect(push.attempts).toBe(1);
});

// Turning one off is a request to be woken less. Reaching for a permission
// prompt on the way past would be the app asking for something at the exact
// moment the user withdrew it.
test('a bell turned off never reaches for a subscription', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h } = await openApp();
  expect(push.attempts).toBe(1);
  h.onSetNotify('m1', false);
  await settle();
  expect(push.attempts).toBe(1);
});

// What the list is told, so it can say the one thing a bell cannot: that the
// routing is on and this device still cannot receive the result.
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

// The browser answers a moment after the tap, on nobody's render. Waiting for
// the next frame to carry the news would leave the warning — or its removal —
// off the screen for as long as the server stayed quiet.
test('the browser answering the tap reaches the screen on its own', async () => {
  const push = pushEnv();
  push.refuse = true;
  const { h } = await openApp();
  expect(lastRender().list.canReceiveAlerts).toBe(false);

  push.refuse = false;
  const before = mocks.renderWorkspaces.mock.calls.length;
  h.onSetNotify('m1', true);
  await settle();
  expect(mocks.renderWorkspaces.mock.calls.length).toBeGreaterThan(before);
  expect(lastRender().list.canReceiveAlerts).toBe(true);
});

// The wiring behind `parseActivity`, driven through the app's real
// dispatcher rather than only through `frame-body.test.ts`'s direct calls —
// a rejection has to actually leave `models` untouched and say so on
// screen, not merely have a parser somewhere that would have caught it.
test('an activity map whose models is not a list of rows is ignored, and the list keeps what it had', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const { cache } = await openApp();
    const good = [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }];
    deliver(cache, modelsFrame(good, 1));
    expect(lastRender().models).toEqual(asRendered(good));
    expect(lastRender().list.frameError).toBeFalsy();

    deliver(cache, modelsFrame('not an array', 2));
    expect(lastRender().models).toEqual(asRendered(good)); // unchanged, not emptied
    expect(lastRender().list.frameError).toBe(true);

    // A later, valid map both updates the list and retires the notice — the
    // rejection does not stick around past the frame that actually failed.
    const updated = [{ id: 'm1', state: 'stopped', last_activity: 1_700_000_000_900 }];
    deliver(cache, modelsFrame(updated, 3));
    expect(lastRender().models).toEqual(asRendered(updated));
    expect(lastRender().list.frameError).toBeFalsy();
    expect(diagnostic.mock.calls).toEqual([["the session list could not be read: models must be an array"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// Same guarantee, for `parseNotifyState`: a `models` that is present but not
// a list of ids must leave the bells exactly as they were, not clear them or
// crash trying to build a `Set` out of them.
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
    expect([...lastRender().list.notify]).toEqual(['m1']); // unchanged
    expect(lastRender().list.frameError).toBe(true);

    deliver(cache, notifyStateFrame(['m1', 'm2']));
    expect([...lastRender().list.notify].sort()).toEqual(['m1', 'm2']);
    expect(lastRender().list.frameError).toBeFalsy();
    expect(diagnostic.mock.calls).toEqual([["this device's alerts could not be read: models must be a list of session ids"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// The third rejection, and the only one whose screen is not the list. `Conn`
// refuses a listing it cannot read and emits an `error`; for a while nothing
// in the app consumed that event, so a version-skewed server left the user
// tapping a folder and watching nothing happen — no listing, no error, no
// banner. `conn.test.ts` asserts the event is emitted, which is exactly what
// stayed true while the app threw it away, so the guarantee has to be
// asserted here: on the screen the user is actually looking at.
//
// `renderBrowser` is the real one — only the list is mocked in this file — so
// this reads the browse screen's own DOM rather than an argument passed to a
// spy.
test('a listing the app cannot read says so on the browse screen it was asked for from', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    const { h, root } = await openApp();
    h.onOpenBrowser();
    expect(root.querySelector('[data-browse-error]')).toBeNull();

    mocks.onCb!({ kind: 'error', message: 'a listing could not be read: entries must be an array', about: 'listing' });
    const shown = root.querySelector('[data-browse-error]');
    expect(shown?.textContent).toBe('This folder could not be read.');

    // And the list behind it carries the same news, for a rejection that
    // arrives while the browser is not open at all.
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
    // The server reports several things through this same event — a lagged
    // stream, a refused frame kind, an unsupported version — and none of them
    // says anything about the directory the user happens to be looking at.
    // Captioning them there accuses a folder that read perfectly well.
    const { h, root } = await openApp();
    h.onOpenBrowser();

    mocks.onCb!({ kind: 'error', message: 'live stream lagged; resubscribe' });

    expect(root.querySelector('[data-browse-error]')).toBeNull();
    expect(diagnostic.mock.calls).toEqual([["live stream lagged; resubscribe"]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// The boot's own race, and the reason the `subscribe-push` await is hoisted
// into a binding rather than left inside the object literal that stores its
// answer. A literal evaluates its properties in order, so a spread of the whole
// app state written to the left of an `await` is a snapshot of every slice
// taken before the suspension — and `control` is subscribed live one line
// earlier, so the first activity snapshot lands squarely inside the window
// while a real phone registers a worker, reads an existing subscription,
// fetches the VAPID key and subscribes. Everything written in that window would
// be overwritten on the far side of the await, and the session list would come
// up empty and stay empty, since the activity map is published only when it
// changes. Every other await in this app writes through a fresh read for the
// same reason.
test('an activity snapshot that lands while the push subscription is in flight is not overwritten by it', async () => {
  // A push subscription that does not settle until this test lets it, which is
  // the phone's real timing rather than jsdom's instant refusal.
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
  await settle(); // run() is now parked inside subscribePush

  const rows = [{ id: 'm1', state: 'running', last_activity: 1_700_000_000_000 }];
  deliver(cache, modelsFrame(rows, 1));
  expect(lastRender().models).toEqual(asRendered(rows));

  release();
  opened(await booted);
  vi.runAllTimers();
  expect(lastRender().models).toEqual(asRendered(rows));
});
