// @vitest-environment jsdom
//
// The enrolment ceremony after the app has stopped. `run()` hands back a
// `stop()` that disposes the connection and clears the app's own timers, and
// a stopped app draws nothing and sends nothing. The ceremony is a
// continuation that outlives the tap that started it: a wrap, then a save,
// then a send, then a deadline for the server's echo. Each of those can
// complete after `stop()`, and each must then change nothing.
//
// The harness is `app-deploy-enroll.test.ts`'s, with two differences. The
// wrap and the save are deferreds this file resolves by hand, so it can place
// `stop()` between any two steps of the ceremony; the real wrap is real
// Argon2id, which cannot be paused. And `run`'s return value is kept, because
// `stop()` is the subject.
//
// What holds them: each step of the continuation returns at once once the
// app has stopped, and the echo's deadline is one of the timers `stop()`
// clears.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Handlers } from '../src/views/types.js';
import { ENROLL_FINGERPRINT_TIMEOUT_MS } from '../src/model/deploy.js';

document.body.innerHTML = '<div id="app"></div>';

/** A promise and the hands that settle it. */
type Deferred<T> = { promise: Promise<T>; resolve: (value: T) => void; reject: (error: unknown) => void };
function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

/** Stands in for a wrapped key. The app only spreads it into what it saves,
 *  so its contents are never read here. */
const WRAPPED = { salt: 'aa', nonce: 'bb', ciphertext: 'cc', argon2: { t: 2, m: 19456, p: 1, dkLen: 32 } };

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSettings: vi.fn(),
  renderSession: vi.fn(),
  nonceCounter: 0,
  sendDeployEnroll: vi.fn((pub: string) => { void pub; return `nonce-${++mocks.nonceCounter}`; }),
  wrap: undefined as unknown as { promise: Promise<unknown>; resolve: (value: unknown) => void; reject: (error: unknown) => void },
  save: undefined as unknown as { promise: Promise<void>; resolve: (value: void) => void; reject: (error: unknown) => void },
  wrapDeployKey: vi.fn((...args: unknown[]) => { void args; return mocks.wrap.promise; }),
  loadDeployKey: vi.fn(async () => null as unknown),
  saveDeployKey: vi.fn((k: unknown) => { void k; return mocks.save.promise; }),
  markDeployKey: vi.fn(async (pub: string, marks: unknown) => { void pub; void marks; return true; }),
  forgetDeployKey: vi.fn(async (pub: string) => { void pub; return true; }),
}));

vi.mock('../src/deploy-identity.js', async (importActual) => ({
  ...(await importActual<typeof import('../src/deploy-identity.js')>()),
  wrapDeployKey: (...args: unknown[]) => mocks.wrapDeployKey(...args),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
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
    sendApproval(): string { return ''; }
    sendDeployEnroll(pub: string): string { return mocks.sendDeployEnroll(pub); }
    sendListDevices(): void {}
    sendUsageLimits(): string { return 'n'; }
    sendRevoke(): string { return ''; }
    expandGap(): void {}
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
  loadDeployKey: (...args: unknown[]) => mocks.loadDeployKey(...(args as [])),
  saveDeployKey: (...args: unknown[]) => mocks.saveDeployKey(...(args as [unknown])),
  markDeployKey: (...args: unknown[]) => mocks.markDeployKey(...(args as [string, unknown])),
  forgetDeployKey: (...args: unknown[]) => mocks.forgetDeployKey(...(args as [string])),
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/settings.js', () => ({ renderSettings: mocks.renderSettings }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.renderWorkspaces.mockClear();
  mocks.renderSettings.mockClear();
  mocks.renderSession.mockClear();
  mocks.nonceCounter = 0;
  mocks.sendDeployEnroll.mockClear();
  mocks.wrap = deferred<unknown>();
  mocks.save = deferred<void>();
  mocks.wrapDeployKey.mockClear();
  mocks.saveDeployKey.mockClear();
  mocks.loadDeployKey.mockReset().mockResolvedValue(null);
  mocks.markDeployKey.mockReset().mockResolvedValue(true);
  mocks.forgetDeployKey.mockReset().mockResolvedValue(true);
  // As in `app-deploy-enroll.test.ts`: only the timers the app arms are
  // faked, so `setImmediate` stays real for `flush` and `waitUntil`.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

/** Every screen the app drew, of the three this file can see. */
function renders(): number {
  return mocks.renderWorkspaces.mock.calls.length + mocks.renderSettings.mock.calls.length
    + mocks.renderSession.mock.calls.length;
}

function handlers(): Handlers {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

/** Runs every microtask already queued, and every one those queue, by
 *  waiting for one real macrotask. A settled deferred's continuation runs
 *  entirely on microtasks until it next awaits something unsettled, so this
 *  is the point by which it has done whatever it was going to do. */
function flush(): Promise<void> {
  return new Promise<void>((resolve) => setImmediate(resolve));
}

/** Polls a real macrotask until `cond` holds, as `app-deploy-enroll.test.ts`
 *  does, for the steps whose number of microtask hops is not this file's
 *  business. Bounded the same way, so a setup that never gets there fails
 *  with a message rather than hanging the run. */
async function waitUntil(cond: () => boolean, timeoutMs = 10_000): Promise<void> {
  const start = Date.now();
  while (!cond()) {
    if (Date.now() - start > timeoutMs) throw new Error('timed out waiting for a condition');
    await flush();
  }
}

async function boot(): Promise<{ h: Handlers; app: { stop(): void } }> {
  const { run } = await import('../src/app.js');
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  const app = await run(state, keys, cache, root);
  // The stored-key read `run()` does not await draws once when it settles.
  await waitUntil(() => mocks.loadDeployKey.mock.results.length > 0);
  await flush();
  return { h: handlers(), app };
}

test('a wrap that completes after stop changes nothing and sends nothing', async () => {
  const { h, app } = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.wrapDeployKey.mock.calls.length > 0);

  app.stop();
  const drawnAtStop = renders();
  mocks.wrap.resolve(WRAPPED);
  await flush();

  expect(mocks.saveDeployKey).not.toHaveBeenCalled();
  expect(mocks.sendDeployEnroll).not.toHaveBeenCalled();
  expect(renders()).toBe(drawnAtStop);
});

test('a save that completes after stop changes nothing and sends nothing', async () => {
  const { h, app } = await boot();
  h.onDeployEnroll!('1234');
  mocks.wrap.resolve(WRAPPED);
  await waitUntil(() => mocks.saveDeployKey.mock.calls.length > 0);

  app.stop();
  const drawnAtStop = renders();
  mocks.save.resolve();
  await flush();

  expect(mocks.sendDeployEnroll).not.toHaveBeenCalled();
  expect(renders()).toBe(drawnAtStop);
});

test('the enrolment deadline does not fire after stop', async () => {
  const { h, app } = await boot();
  h.onDeployEnroll!('1234');
  mocks.wrap.resolve(WRAPPED);
  mocks.save.resolve();
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);

  app.stop();
  const drawnAtStop = renders();
  await vi.advanceTimersByTimeAsync(ENROLL_FINGERPRINT_TIMEOUT_MS);

  expect(renders()).toBe(drawnAtStop);
});

// Mutation: delete the `if (stopped) return;` at the top of the progress
// callback `onDeployEnroll` passes to `wrapDeployKey`. Run: the progress is
// dispatched, its scheduled frame redraws, and `renders()` moves.
test('a wrap progress report that arrives after stop draws nothing', async () => {
  // The progress redraw is scheduled on the next animation frame. Frames are
  // queued here and run by hand, so the test needs no clock to see one.
  const frames: FrameRequestCallback[] = [];
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => { frames.push(cb); return frames.length; });
  const { h, app } = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.wrapDeployKey.mock.calls.length > 0);
  const onProgress = mocks.wrapDeployKey.mock.calls[0]![2] as (fraction: number) => void;

  app.stop();
  const drawnAtStop = renders();
  onProgress(0.5);
  await flush();
  for (const frame of frames.splice(0)) frame(0);

  expect(renders()).toBe(drawnAtStop);
});

// Mutation: delete the `if (stopped) return;` in the `catch` of
// `onDeployEnroll`. Run: `enroll-key-failed` is drawn on the stopped app and
// `renders()` moves.
test('a wrap that fails after stop draws nothing', async () => {
  const { h, app } = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.wrapDeployKey.mock.calls.length > 0);

  app.stop();
  const drawnAtStop = renders();
  mocks.wrap.reject(new Error('the wrap failed'));
  await flush();

  expect(mocks.saveDeployKey).not.toHaveBeenCalled();
  expect(mocks.sendDeployEnroll).not.toHaveBeenCalled();
  expect(renders()).toBe(drawnAtStop);
});
