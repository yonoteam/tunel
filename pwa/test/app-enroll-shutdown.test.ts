// @vitest-environment jsdom
// Enrolment continuations can complete after `stop()`: wrapping, saving, progress and
// failure callbacks must then return without state changes or sends. Stop must also
// clear the fingerprint deadline.
//
// Use deferred wrap and save promises to place stop between steps. Real Argon2id cannot
// be paused this way.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Handlers } from '../src/views/types.js';
import { ENROLL_FINGERPRINT_TIMEOUT_MS } from '../src/model/deploy.js';

document.body.innerHTML = '<div id="app"></div>';

type Deferred<T> = { promise: Promise<T>; resolve: (value: T) => void; reject: (error: unknown) => void };
function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

/** The app spreads this wrapped-key fixture into storage without reading its contents.
 */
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

vi.mock('../src/connection/conn.js', () => ({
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
  // Keep `setImmediate` real for `flush` and `waitUntil`. Fake only app timeouts.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

function renders(): number {
  return mocks.renderWorkspaces.mock.calls.length + mocks.renderSettings.mock.calls.length
    + mocks.renderSession.mock.calls.length;
}

function handlers(): Handlers {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

/** A real macrotask runs after queued microtasks and the microtasks they enqueue. This
 * lets a settled deferred's continuation complete up to its next unsettled await.
 */
function flush(): Promise<void> {
  return new Promise<void>((resolve) => setImmediate(resolve));
}

/** Poll real tasks without assuming how many microtask advances a continuation needs.
 * Bound the poll so incomplete setup fails rather than hangs.
 */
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
  // Wait for the startup stored-key read and its render before counting post-stop
  // renders.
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

// Mutation: delete `if (stopped) return;` at the start of the wrap progress callback.
// Run: progress was dispatched, its scheduled frame redrew, and `renders()` increased.
test('a wrap progress report that arrives after stop draws nothing', async () => {
  // Run queued animation-frame callbacks explicitly to detect a progress redraw without
  // advancing a clock.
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

// Mutation: delete `if (stopped) return;` in the `onDeployEnroll` catch block.
// Run: `enroll-key-failed` was drawn after stop and `renders()` increased.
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
