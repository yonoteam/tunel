// @vitest-environment jsdom
// Exercise generation, wrapping, saving, sending and fingerprint confirmation with real
// Argon2id. Concurrent submissions must not create competing keys, and an unanswered
// enrolment must stop showing pending state.
//
// Mock the connection and key store to control sends and deadlines. Real IndexedDB
// needs a macrotask to settle, which conflicts with the fake timeout clock.
// Promise-based store mocks let crypto finish without advancing the enrolment deadline.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import type { Handlers } from '../src/views/types.js';
import type { DeployEnrollView } from '../src/views/deploy-enroll.js';
import { deployFingerprintOfHex } from '../src/deploy-identity.js';
import { ENROLL_FINGERPRINT_TIMEOUT_MS } from '../src/model/deploy.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSettings: vi.fn(),
  renderSession: vi.fn(),
  // Use a fresh nonce for each attempt. A fixed nonce would let stale fingerprints
  // match unrelated attempts and conceal correlation failures.
  nonceCounter: 0,
  sendDeployEnroll: vi.fn((pub: string) => { void pub; return `nonce-${++mocks.nonceCounter}`; }),
  loadDeployKey: vi.fn(async () => null as unknown),
  saveDeployKey: vi.fn(async (k: unknown) => { void k; }),
  markDeployKey: vi.fn(async (pub: string, marks: unknown) => { void pub; void marks; return true; }),
  forgetDeployKey: vi.fn(async (pub: string) => { void pub; return true; }),
  subscribe: vi.fn(),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(channel: string, mode: string): void { mocks.subscribe(channel, mode); }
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
    // Opening Settings invokes both device-list and weekly-limit requests, so the
    // connection mock must provide both methods.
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
  mocks.sendDeployEnroll.mockClear();
  mocks.sendDeployEnroll.mockImplementation((pub: string) => { void pub; return `nonce-${++mocks.nonceCounter}`; });
  mocks.subscribe.mockClear();
  mocks.nonceCounter = 0;
  mocks.loadDeployKey.mockReset().mockResolvedValue(null);
  mocks.saveDeployKey.mockReset().mockResolvedValue(undefined);
  mocks.markDeployKey.mockReset().mockResolvedValue(true);
  mocks.forgetDeployKey.mockReset().mockResolvedValue(true);
  // Fake only enrolment timeouts. Argon2id yields through microtasks using `nextTick`,
  // a bare async function. Keep `Date` and `setImmediate` real so computation and
  // Promise-based store calls settle without advancing the fake clock.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
});
afterEach(() => { vi.useRealTimers(); });

const opened = stopsAppsAfterEach();

function handlers(): Handlers {
  const settings = mocks.renderSettings.mock.calls.at(-1);
  if (settings) return settings[2] as Handlers;
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

/** Open Settings before reading enrolment state. The workspace renderer does not receive
 * this view, so reading its call could silently return `undefined`.
 */
function deployCtx(): DeployEnrollView {
  if (mocks.renderSettings.mock.calls.length === 0) handlers().onOpenSettings!();
  const call = mocks.renderSettings.mock.calls.at(-1);
  if (!call) throw new Error('the settings screen never rendered');
  return (call[1] as { deployEnroll: DeployEnrollView }).deployEnroll;
}

/** Yield through real `setImmediate` tasks so Argon2id and Promise-based store calls can
 * settle without a fixed number of microtask advances.
 */
async function waitUntil(cond: () => boolean, timeoutMs = 10_000): Promise<void> {
  const start = Date.now();
  while (!cond()) {
    if (Date.now() - start > timeoutMs) throw new Error('timed out waiting for a condition');
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
}

async function boot(): Promise<Handlers> {
  const { run } = await import('../src/app.js');
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, cache, root));
  return handlers();
}

test('a device with no stored key starts with hasKey false', async () => {
  const h = await boot();
  void h;
  expect(deployCtx().hasKey).toBe(false);
});

// The key load is deliberately not awaited before `run()` returns. Verify its later
// result updates the enrolment view.
// Mutation: drop the `deployKeyLoaded` application in `app.ts`'s startup sequence —
// this test then fails because `hasKey` stays `false` regardless of what storage held.
test('a device with a stored key starts with hasKey true', async () => {
  mocks.loadDeployKey.mockResolvedValue({ salt: 'aa', nonce: 'bb', ciphertext: 'cc', argon2: { t: 2, m: 19456, p: 1, dkLen: 32 } });
  await boot();
  await waitUntil(() => deployCtx().hasKey === true);
  expect(deployCtx().hasKey).toBe(true);
});

// The saved key must be available while enrolment is still awaiting a fingerprint.
// Verify the public key sent belongs to that generated key, and that busy state starts
// before wrapping completes.
// Mutation: omit the `enroll-key-saved` event after saving. The send is never requested,
// so the send-count wait expires. The `hasKey` update belongs to `enrollKeySaved`.
// Recorded mutation: skip the `enrollSent` application after `saveDeployKey` resolves —
// `hasKey` would stay `false` and the third assertion fails.
test('a submitted PIN wraps a fresh key, saves it, and sends its public key', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  expect(deployCtx().busy).toBe(true);

  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  expect(mocks.saveDeployKey).toHaveBeenCalledTimes(1);
  expect(deployCtx().hasKey).toBe(true);
  expect(deployCtx().busy).toBe(true);
  const sentPub = mocks.sendDeployEnroll.mock.calls[0]![0] as string;
  expect(sentPub).toMatch(/^[0-9a-f]{64}$/); // Raw Ed25519 public key encoded as hex.
}, 15_000);

// Verify the app forwards the fingerprint event to the reducer and clears busy state.
// Reducer-only tests cannot detect missing event wiring.
// Mutation: omit `enrollBusy: false` from `fingerprintReceived`. The fingerprint appears
// while the control still reads "Enrolling…", failing the busy-state assertion.
test('a fingerprint answering the ceremony settles it and shows the value', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  const nonce = mocks.sendDeployEnroll.mock.results[0]!.value as string;

  // Open Settings before the answer so the assertion checks an update render, rather
  // than a first render that reads already-settled state.
  h.onOpenSettings!();
  const own = deployFingerprintOfHex(mocks.sendDeployEnroll.mock.calls[0]![0] as string);
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: own, nonce });
  await waitUntil(() => deployCtx().fingerprint === own);
  expect(deployCtx().busy).toBe(false);
  expect(deployCtx().stage).toBe('unconfirmed');
  // Persist the sent mark so reload restores the `unconfirmed` stage.
  // Mutation: drop the `mark-deploy-key-sent` effect from app-model.
  expect(mocks.markDeployKey).toHaveBeenCalledWith(mocks.sendDeployEnroll.mock.calls[0]![0], { sent: true });
}, 15_000);

// A mismatched echo must never be displayed as this device's fingerprint. Verify both
// current state and every settings render to detect a transient display.
// Mutation: display a mismatched echo in `fingerprintReceived`. Both the null-fingerprint
// assertion and the render-history check for the server value fail.
test('an echo that differs is K6 and the server value is never shown', async () => {
  const h = await boot();
  h.onOpenSettings!();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  const nonce = mocks.sendDeployEnroll.mock.results[0]!.value as string;
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: 'feedf00d', nonce });
  await waitUntil(() => deployCtx().busy === false);
  expect(deployCtx().fingerprint).toBeNull();
  expect(deployCtx().error).toBe('The server recorded a different key. Set up the key again.');
  expect(mocks.markDeployKey).not.toHaveBeenCalled();
  // Clear only the stored key that was sent.
  // Mutation: drop the `forget-deploy-key` arm in `perform`; never called.
  expect(mocks.forgetDeployKey).toHaveBeenCalledWith(mocks.sendDeployEnroll.mock.calls[0]![0]);
  expect(deployCtx().stage).toBe('none');
  for (const call of mocks.renderSettings.mock.calls) {
    expect(JSON.stringify(call[1])).not.toContain('feedf00d');
  }
}, 15_000);

// Save the public key and unset sent/done marks before sending, so a reload can resume
// the same key setup.
// Mutation: save `wrapped` alone. The stored record lacks `public_hex`, failing its
// equality assertion.
test('a new key is stored with its public half, marked not sent and not done', async () => {
  const h = await boot();
  // Use a PIN containing `-`, which cannot occur in lowercase hex fields or standard
  // base64 ciphertext. A numeric PIN could occur by chance in a random salt.
  const pin = 'pinq-7Z';
  h.onDeployEnroll!(pin);
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  const saved = mocks.saveDeployKey.mock.calls[0]![0] as Record<string, unknown>;
  expect(saved.public_hex).toBe(mocks.sendDeployEnroll.mock.calls[0]![0]);
  expect(saved.sent).toBe(false);
  expect(saved.done).toBe(false);
  expect(JSON.stringify(saved)).not.toContain(pin);
}, 15_000);

const STORED = { salt: 'aa', nonce: 'bb', ciphertext: 'cc', argon2: { t: 2, m: 19456, p: 1, dkLen: 32 } };
const PUB = 'cd'.repeat(32);

// Resending after reload must reuse the saved public key.
// Mutation: have `onDeployResend` call `onDeployEnroll`'s path; a new key is saved.
test('after a reload, an unsent key is K5 and Send again re-sends the same public key', async () => {
  mocks.loadDeployKey.mockResolvedValue({ ...STORED, public_hex: PUB, sent: false, done: false });
  const h = await boot();
  await waitUntil(() => deployCtx().stage === 'unsent');
  expect(deployCtx().hasKey).toBe(true);
  expect(deployCtx().fingerprint).toBeNull();
  handlers().onDeployResend!();
  expect(mocks.sendDeployEnroll).toHaveBeenCalledWith(PUB);
  expect(mocks.saveDeployKey).not.toHaveBeenCalled();
  expect(deployCtx().busy).toBe(true);
  void h;
  const nonce = mocks.sendDeployEnroll.mock.results[0]!.value as string;
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: deployFingerprintOfHex(PUB), nonce });
  await waitUntil(() => deployCtx().stage === 'unconfirmed');
  expect(deployCtx().fingerprint).toBe(deployFingerprintOfHex(PUB));
  expect(mocks.markDeployKey).toHaveBeenCalledWith(PUB, { sent: true });
}, 15_000);

// Restore `unconfirmed` for an echoed key whose setup is unfinished.
// Mutation: drop the `done !== true` branch in `deployKeyRestored`; the
// stage reads `set` and no fingerprint is shown.
test('after a reload, an echoed key is K4 again, and Done marks it set up', async () => {
  mocks.loadDeployKey.mockResolvedValue({ ...STORED, public_hex: PUB, sent: true, done: false });
  await boot();
  await waitUntil(() => deployCtx().stage === 'unconfirmed');
  expect(deployCtx().fingerprint).toBe(deployFingerprintOfHex(PUB));
  handlers().onDeployKeyDone!();
  expect(deployCtx().stage).toBe('set');
  expect(deployCtx().fingerprint).toBeNull();
  await waitUntil(() => mocks.markDeployKey.mock.calls.length > 0);
  expect(mocks.markDeployKey).toHaveBeenCalledWith(PUB, { done: true });
}, 15_000);

// Legacy key records have no sent/done marks and must still restore as `set`.
test('after a reload, a key from an older build is set up, as before', async () => {
  mocks.loadDeployKey.mockResolvedValue(STORED);
  await boot();
  await waitUntil(() => deployCtx().hasKey === true);
  expect(deployCtx().stage).toBe('set');
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// Exercise nonce correlation through `app.ts`, the event model and
// `fingerprintReceived`.
// Mutation: have `app.ts` discard the nonce `conn.sendDeployEnroll` returns (as it
// did before this fix) — `enrollSent` would then never receive the real
// nonce and `fingerprintReceived`'s guard could never match anything,
// which also prevents matching fingerprints from settling the attempt, beyond the
// mismatched-nonce case this specific mutation is named for, but the point stands:
// this test fails the moment the nonce stops actually passing end to end.
test('a fingerprint naming a nonce this device did not just send is ignored', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);

  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: 'wrong-attempt', nonce: 'some-other-nonce' });
  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// Guard busy state in the app handler as well as the disabled submit control. Without
// the handler guard, a second submission could generate and send another key.
// Mutation: delete the `if (appState.deploy.enrollBusy) return;` guard — a
// second key would then be generated and sent, and the second assertion
// (exactly one send) fails once both attempts finish.
test('a second submit while one enrolment is in flight is dropped, not queued', async () => {
  const h = await boot();
  h.onDeployEnroll!('1111');
  h.onDeployEnroll!('2222'); // The first call sets `enrollBusy` before the second call.

  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // Yield a real task so an incorrectly queued second attempt has a chance to complete
  // before counting sends.
  await new Promise<void>((resolve) => setImmediate(resolve));
  expect(mocks.sendDeployEnroll).toHaveBeenCalledTimes(1);
  expect(mocks.saveDeployKey).toHaveBeenCalledTimes(1);
}, 15_000);

// A successful send with no fingerprint must expire through `expire-enroll` and leave
// the saved key available to resend. The mock returns a nonce without delivering a
// matching event, exercising the unanswered-send path.
// Mutation: return no `expire-enroll` effect from `enroll-sent`
// (`model/app-model.ts`) — the wait never expires, and the assertions
// after the clock advance fail.
test('a fingerprint that never arrives leaves the key waiting to be sent again (K5)', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().error).toBeNull();

  await vi.advanceTimersByTimeAsync(ENROLL_FINGERPRINT_TIMEOUT_MS);
  expect(deployCtx().busy).toBe(false);
  expect(deployCtx().error).toBeNull();
  expect(deployCtx().stage).toBe('unsent');
  // Expiry ends the fingerprint wait without discarding the key already wrapped and
  // saved.
  expect(deployCtx().hasKey).toBe(true);
}, 15_000);

// The attempt check in `enrollExpired` prevents an earlier attempt's deadline from
// expiring a later attempt that is busy or already confirmed.
// Mutation: check only `enrollBusy` in `enrollExpired`. The first attempt's deadline
// expires the second attempt, failing its busy-state assertion.
test('a superseded attempt\'s own timeout does not clobber a later attempt', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // The deadline uses `ENROLL_FINGERPRINT_TIMEOUT_MS` from fake-clock t=0. It remains
  // scheduled after success and is cleared only on app stop, so it can fire during a
  // new attempt.

  await vi.advanceTimersByTimeAsync(5_000);
  const own = deployFingerprintOfHex(mocks.sendDeployEnroll.mock.calls[0]![0] as string);
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: own, nonce: 'nonce-1' });
  expect(deployCtx().busy).toBe(false);
  expect(deployCtx().fingerprint).toBe(own);

  mocks.sendDeployEnroll.mockClear();
  h.onDeployEnroll!('5678');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // The second deadline is due at t=5s + `ENROLL_FINGERPRINT_TIMEOUT_MS` (t=25s in this
  // scenario). Starting this attempt clears the earlier fingerprint, so `null` is its
  // expected initial value.
  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().fingerprint).toBeNull();

  // Advance to t=20s to fire only the first deadline. The second is due at t=25s.
  await vi.advanceTimersByTimeAsync(15_000);

  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().error).toBeNull();
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// A missing transport throws synchronously during send, after key generation and saving
// have succeeded. Catching it as a key-creation error would misreport the failure and
// encourage generating another key. This differs from a send that returns a nonce but
// receives no fingerprint.
// Mutation: report a send exception as `enroll-key-failed`, as for generation failure.
// The saved key is incorrectly reported as not created, failing the null-error check.
// Recorded mutation: fold the send's own `try`/`catch` back into the single
// `try` that wraps key generation (as it was before this fix) — the caught
// exception then reports "Could not create the deploy key," which is false (the key was created and
// saved: `saveDeployKey` already resolved), and the second assertion fails.
test('sendDeployEnroll throwing (no connection) keeps the saved key and offers to send it (K5)', async () => {
  const h = await boot();
  mocks.sendDeployEnroll.mockImplementationOnce(() => { throw new Error('no transport'); });

  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.saveDeployKey.mock.calls.length > 0);
  await waitUntil(() => deployCtx().stage === 'unsent' && !deployCtx().busy);

  expect(deployCtx().error).toBeNull();
  expect(deployCtx().busy).toBe(false);
  // Keep the saved key after a send failure so retry does not create an unconfirmed
  // replacement key.
  expect(deployCtx().hasKey).toBe(true);
}, 15_000);

// A throwing send must schedule no fingerprint deadline because no request was sent.
// Compare timer counts to detect an otherwise invisible extra timer.
test('a send failure schedules no give-up timer', async () => {
  const h = await boot();
  mocks.sendDeployEnroll.mockImplementationOnce(() => { throw new Error('no transport'); });
  const before = vi.getTimerCount();
  h.onDeployEnroll!('1234');
  await waitUntil(() => deployCtx().stage === 'unsent' && !deployCtx().busy);
  // Mutation: schedule the give-up timer before the send; one more timer.
  expect(vi.getTimerCount()).toBe(before);
}, 15_000);

// Real Argon2id must invoke the progress callback with a fraction in `(0, 1]`.
// Mutation: pass `undefined` or a no-op as `wrapDeployKey`'s progress callback.
// Progress stays at `enrolling()`'s initial 0 until cleared, failing the history check.
// The recorded mutation left every other test in this suite passing.
//
// This test checks render-call state, not visible intermediate painting. The vendored
// `nextTick` yields only microtasks. A probe with an equivalent tight loop showed a
// queued timeout could not run until the loop finished. Scheduled animation-frame
// renders likewise cannot run during the wrap. The direct `enrollKeySaved` render
// occurs after computation, before that scheduled render.
// On the phone, this means one blocking span with no percentage repaint while Argon2id
// runs. The duration depends on the phone's hardware.
//
// Argon2id invokes progress synchronously at `blockCnt === totalBlock` with fraction 1,
// before `wrapDeployKey` resolves. That value remains through `enrollKeySaved`, which
// does not clear progress. Inspect the full render-call history because the next
// `enrollSent` transition clears it.
test('a real wrap\'s onProgress callback is genuinely invoked, at least once, with a real fraction', async () => {
  const h = await boot();
  // Open Settings before wrapping so its render history includes progress updates.
  // Opening it after wrapping would omit those calls.
  h.onOpenSettings!();
  handlers().onDeployEnroll!('1234');
  await waitUntil(() => deployCtx().hasKey === true);

  const sawRealProgress = mocks.renderSettings.mock.calls.some((call) => {
    const ctx = (call[1] as { deployEnroll?: DeployEnrollView }).deployEnroll;
    return ctx !== undefined && ctx.progress !== null && ctx.progress > 0 && ctx.progress <= 1;
  });
  expect(sawRealProgress).toBe(true);
}, 15_000);

// Subscribe to `update` with `backlog` (`after_seq: 0, tail: 0`). Deploy events are
// published to `tunneld`'s ring, not the control plane's trace store. A `from-zero`
// subscription requests a tail from that store and would miss the deploy events. Check
// the app call site as well as connection mode behavior.
// The routing branch is in `crates/tunneld/src/session.rs`: any `tail > 0` uses the
// trace store. Backlog was already required by deploy before this call-site test.
// Mutation: change `conn.subscribe('update', 'backlog')` to `from-zero` in `app.ts`.
// The recorded run failed this call-site check while every other test stayed green.
test('the update channel is subscribed backlog, not from-zero or anything else', async () => {
  await boot();
  expect(mocks.subscribe).toHaveBeenCalledWith('update', 'backlog');
}, 15_000);
