// @vitest-environment jsdom
//
// The shell's half of confirming a deploy: `run()` feeds each connection's
// frames to the deploy model's watch and does what it asks, and draws a
// result that arrived with no card as a status line on the landing.
//
// `Conn` is mocked so frames and link states can be driven directly. The
// views are real: the status line is asserted on the DOM.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { INSTALLED_VISIBLE_MS } from '../src/model/deploy.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  commits: [] as string[],
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendDeployCommit(requestId: string): boolean { mocks.commits.push(requestId); return true; }
    expandGap(): void {}
    dispose(): void {}
  },
}));

// `vitest.config.ts` defines `__BUILD_ID__` as this.
const OURS = 'tunel-shell-under-test';

beforeEach(() => {
  localStorage.removeItem('tunel-installed-seen');
  mocks.onCb = undefined;
  mocks.commits = [];
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  Reflect.deleteProperty(navigator, 'serviceWorker');
});

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

function deliver(frame: Frame): void {
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

// Without running every timer: a card's own expiry timer is one of them, and
// running it would take away the stale card this story needs on screen.
async function deliverNow(frame: Frame): Promise<void> {
  mocks.onCb!({ kind: 'frame', frame });
  await vi.advanceTimersByTimeAsync(1000);
}

function result(outcome: string, build: string): Frame {
  return {
    v: 1, channel: 'update', seq: 1, ts: 1, type: 'deploy_result', content_type: 'application/json',
    body: { request_id: 'req-1', serial: 3, outcome, message: '', candidate_build: build },
  };
}

const MODELS: Frame = {
  v: 1, channel: 'control', seq: 1, ts: 1, type: 'models', content_type: 'application/json', body: { models: [] },
};

async function openApp(): Promise<HTMLElement> {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(64), root));
  mocks.onCb!({ kind: 'status', state: 'live' });
  return root;
}

// Property: on the new build, awaiting plus a models frame sends one commit,
// and a reconnect with the request still awaiting sends it again. The result,
// arriving with no card, is drawn as a status line in the exact sentence.
// Mutation: drop the `commitSaw` call from `conn.on` in `app.ts` — no commit
// is sent. Mutation: drop the `drawDeployStatus` call — the status query
// finds nothing.
test('the new app confirms once per connection and draws the result with no card', async () => {
  const root = await openApp();
  deliver(result('awaiting_commit', OURS));
  expect(mocks.commits).toEqual([]);
  deliver(MODELS);
  deliver(MODELS);
  expect(mocks.commits).toEqual(['req-1']);
  const status = root.querySelector('[data-deploy-status]');
  expect(status?.textContent).toContain('Checking the new build…');

  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  mocks.onCb!({ kind: 'status', state: 'live' });
  deliver(MODELS);
  expect(mocks.commits).toEqual(['req-1']);
  deliver(result('awaiting_commit', OURS));
  expect(mocks.commits).toEqual(['req-1', 'req-1']);

  // Not through `deliver`: it runs every timer, which would run the one that
  // puts the installed line away before it could be looked at.
  mocks.onCb!({ kind: 'frame', frame: { ...result('installed', OURS), seq: 2 } });
  vi.advanceTimersByTime(100);
  expect(root.querySelector('[data-deploy-status]')?.textContent).toContain('Update installed.');

  // The fake clock reaches the delay: the line is gone on its own, and a
  // replay of the same result on a later connection does not bring it back.
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS);
  expect(root.querySelector('[data-deploy-status]')).toBeNull();
  deliver({ ...result('installed', OURS), seq: 3 });
  expect(root.querySelector('[data-deploy-status]')).toBeNull();
});

const ONE_RESIDENT: Frame = {
  v: 1, channel: 'control', seq: 1, ts: 1, type: 'models', content_type: 'application/json',
  body: { models: [{
    id: 'm1', name: 'Mine', state: 'running', origin: 'operator', workspace_id: 'ws-a',
    workspace_label: 'repo', last_activity: 1_700_000_000_000,
    capabilities: { coordinator: false, can_spawn: false },
    execution_kind: 'independent', execution_owner_id: 'm1', authority_owner_id: 'm1',
    execution_scope: 'owner-unit',
  }] },
};

function installedFrame(seq: number): Frame { return { ...result('installed', OURS), seq }; }

function visibility(state: 'visible' | 'hidden'): void {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
  document.dispatchEvent(new Event('visibilitychange'));
  vi.advanceTimersByTime(100);
}

// Property: the 5 s clock and the memory start when the line is drawn on a
// visible landing, not when the result arrives. Arriving inside a
// conversation or in a hidden page, nothing is remembered and nothing is
// timed; the line is drawn later and then lasts its full time.
// Mutation: start the clock in `resultReceived` again — the line is already
// gone when the operator returns.
test('an installed result that arrives out of sight is drawn later and expires 5 s after that', async () => {
  const root = await openApp();
  deliver(ONE_RESIDENT);
  (root.querySelector('[data-resident-open="m1"], [data-workspace-direct]') as HTMLElement).click();
  vi.advanceTimersByTime(100);
  expect(root.querySelector('[data-back]')).not.toBeNull();

  mocks.onCb!({ kind: 'frame', frame: installedFrame(2) });
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS * 2);
  (root.querySelector('[data-back]') as HTMLElement).click();
  vi.advanceTimersByTime(100);
  expect(root.querySelector('[data-deploy-result="installed"]')).not.toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS - 200);
  expect(root.querySelector('[data-deploy-result="installed"]')).not.toBeNull();
  vi.advanceTimersByTime(300);
  expect(root.querySelector('[data-deploy-result="installed"]')).toBeNull();
});

test('an installed result that arrives in a hidden page is drawn when the page is visible again', async () => {
  const root = await openApp();
  visibility('hidden');
  try {
    mocks.onCb!({ kind: 'frame', frame: installedFrame(2) });
    vi.advanceTimersByTime(INSTALLED_VISIBLE_MS * 2);
    visibility('visible');
    expect(root.querySelector('[data-deploy-result="installed"]')).not.toBeNull();
    vi.advanceTimersByTime(INSTALLED_VISIBLE_MS + 100);
    expect(root.querySelector('[data-deploy-result="installed"]')).toBeNull();
  } finally {
    Reflect.deleteProperty(document, 'visibilityState');
  }
});

// Property: an app on another build sends nothing, and with a worker in
// control asks it to update (the existing controllerchange listener reloads).
// Mutation: send the commit regardless of the build — `commits` is not empty.
test('an old build never confirms, and updates its worker', async () => {
  let updates = 0;
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: {
      controller: {},
      getRegistration: async () => ({ update: async () => { updates++; } }),
      register: async () => { throw new Error('not in this test'); },
      addEventListener: () => {},
    },
  });
  await openApp();
  deliver(MODELS);
  deliver(result('awaiting_commit', 'tunel-shell-bbbbbbbbbbbb'));
  for (let i = 0; i < 20; i++) await Promise.resolve(); // getRegistration().then(update)
  expect(mocks.commits).toEqual([]);
  expect(updates).toBe(1);
});

function card(requestId: string, serial: number): Frame {
  return {
    v: 1, channel: 'update', seq: 1, ts: 1, type: 'deploy_card', content_type: 'application/json',
    body: {
      request_id: requestId, bundle_sha256: 'a'.repeat(64), short_hash: 'aaaaaaa', serial,
      targets: [{ name: 'tunneld', bytes: 1 }], staged_at: 1, expires_at: Date.now() + 3_600_000, provenance: 'test', watchdog: true,
    },
  };
}

// Property: a device still holding an older card (expired, cancelled, or
// never approved here) draws another request's newer result as the status
// line, failed-rollback warning included, and the stale card goes. An older
// result leaves the card alone. Mutation: restore the unconditional drop of a
// result whose request differs from the card's — no status line, no warning,
// and the card stays.
test('a newer deploy\'s result supersedes a stale card, and its failure warning draws', async () => {
  const root = await openApp();
  await deliverNow(card('req-a', 3));
  expect(root.querySelector('[data-deploy-request="req-a"]')).toBeTruthy();

  await deliverNow({
    v: 1, channel: 'update', seq: 2, ts: 1, type: 'deploy_result', content_type: 'application/json',
    body: { request_id: 'req-old', serial: 2, outcome: 'installed', message: '' },
  });
  expect(root.querySelector('[data-deploy-request="req-a"]')).toBeTruthy();
  expect(root.querySelector('[data-deploy-status]')).toBeNull();

  await deliverNow({
    v: 1, channel: 'update', seq: 3, ts: 1, type: 'deploy_result', content_type: 'application/json',
    body: {
      request_id: 'req-b', serial: 4, outcome: 'rolled_back', reason: 'no_device_reached', message: '',
      outstanding_rollback_failure: true,
    },
  });
  expect(root.querySelector('[data-deploy-request="req-a"]')).toBeNull();
  const status = root.querySelector('[data-deploy-status="req-b"]');
  expect(status?.querySelector('[data-deploy-result="rolled_back"]')).toBeTruthy();
  expect(status?.querySelector('[data-deploy-rollback-warning]')?.textContent)
    .toBe('Rollback failed. The previous build could not be restored.');
});

// The card's life is counted from when it arrives, so a phone clock that
// disagrees with the server's, either way, neither takes a live card away nor
// keeps a dead one. Mutation: compare `expires_at` with the phone's clock
// (as the first version did): the card is gone at once with the server 10
// minutes behind.
for (const skewMs of [-600_000, 600_000]) {
  test(`a card lives its own lifetime with the phone clock ${skewMs / 60_000} minutes off the server's`, async () => {
    const root = await openApp();
    const stagedAt = Date.now() + skewMs;
    await deliverNow({
      v: 1, channel: 'update', seq: 1, ts: 1, type: 'deploy_card', content_type: 'application/json',
      body: {
        request_id: 'req-skew', bundle_sha256: 'a'.repeat(64), short_hash: 'aaaaaaa', serial: 3,
        targets: [{ name: 'tunneld', bytes: 1 }], staged_at: stagedAt, expires_at: stagedAt + 300_000,
        provenance: 'test', watchdog: true,
      },
    });
    expect(root.querySelector('[data-deploy-request="req-skew"]')).toBeTruthy();
    await vi.advanceTimersByTimeAsync(240_000);
    expect(root.querySelector('[data-deploy-request="req-skew"]')).toBeTruthy();
    await vi.advanceTimersByTimeAsync(70_000);
    expect(root.querySelector('[data-deploy-request="req-skew"]')).toBeNull();
  });
}
