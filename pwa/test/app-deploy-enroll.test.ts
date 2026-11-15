// @vitest-environment jsdom
//
// The enrolment ceremony's orchestration: that a submitted PIN really drives
// the app through generate → wrap → save → send → wait for a fingerprint,
// that a second tap while one is in flight cannot start a competing key, and
// that a fingerprint which never arrives is eventually reported rather than
// leaving "Waiting for the server to confirm…" on screen forever. Real
// deploy-identity crypto runs here (Argon2id is real, measurable work) —
// `Conn` and `store.js`'s two deploy-key functions are mocked so the rest can
// be driven directly with no transport, no real IndexedDB timing, and no
// crypto in the way for the parts this file is not about.
//
// `store.js` is mocked rather than backed by `fake-indexeddb` (the way
// `test/app-approval.test.ts` does it) because `loadDeployKey`/`saveDeployKey`
// going through real IndexedDB needs a real macrotask to settle — see that
// file's own `openOnModel` comment — and this file needs `setTimeout` under
// direct, fake-timer control to prove the give-up-waiting behaviour without
// a real 20-second wait. Mocking the store keeps the whole chain from
// submit through the timeout on real Argon2id but on no real timer at all
// except the one this file means to control.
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
  // A fresh nonce per call, the same as the real `Conn.sendDeployEnroll`
  // (`hex(crypto.getRandomValues(...))`) — a fixed nonce across attempts
  // would silently pass a nonce-mismatch check that a real, distinct-per-
  // attempt nonce could still fail, since a stale answer would then
  // "match" every attempt by coincidence rather than by the guard actually
  // discriminating anything.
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
    // Opening settings asks for the device listing and the weekly limits, so
    // this double has to answer both: a screen this file drives by tapping the
    // gear reaches them on the way in.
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
  // Only `setTimeout`/`clearTimeout` are faked — Argon2id's own internal
  // yields (`nextTick`, a bare `async () => {}`) run on the microtask queue
  // and are never affected either way, but leaving `Date` and `setImmediate`
  // real is what lets the actual computation and the mocked (Promise-based,
  // no real IndexedDB) store calls settle on their own without this file
  // ever needing to advance a clock for them.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
});
afterEach(() => { vi.useRealTimers(); });

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

function handlers(): Handlers {
  const settings = mocks.renderSettings.mock.calls.at(-1);
  if (settings) return settings[2] as Handlers;
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

/** The enrolment view, read off the screen that now owns it.
 *
 *  The control moved out of the session list's masthead onto the settings
 *  screen, so this opens settings before reading — which is also what an
 *  operator does. Reading it off the list would have gone on compiling and
 *  returning `undefined` forever. */
function deployCtx(): DeployEnrollView {
  if (mocks.renderSettings.mock.calls.length === 0) handlers().onOpenSettings!();
  const call = mocks.renderSettings.mock.calls.at(-1);
  if (!call) throw new Error('the settings screen never rendered');
  return (call[1] as { deployEnroll: DeployEnrollView }).deployEnroll;
}

/** Polls a real macrotask (`setImmediate`, never faked here) until `cond`
 *  holds, so this file can wait for real Argon2id computation and the
 *  mocked, Promise-based store calls to settle without needing to know how
 *  many microtask hops that takes. */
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

// Property: a wrapped key already in storage is reflected in the header
// control's own state before the operator does anything — asynchronously,
// since the read is deliberately not awaited before `run()` returns (see
// that call site's own comment on why). Mutation: drop the
// `deployKeyLoaded` application in `app.ts`'s startup sequence — this test
// then fails because `hasKey` stays `false` regardless of what storage held.
test('a device with a stored key starts with hasKey true', async () => {
  mocks.loadDeployKey.mockResolvedValue({ salt: 'aa', nonce: 'bb', ciphertext: 'cc', argon2: { t: 2, m: 19456, p: 1, dkLen: 32 } });
  await boot();
  await waitUntil(() => deployCtx().hasKey === true);
  expect(deployCtx().hasKey).toBe(true);
});

// Property: submitting a PIN moves the ceremony from idle straight to busy,
// then through to "sent" (hasKey true, still busy, waiting on the network)
// once the real wrap and the mocked save both complete, sending exactly the
// device's own freshly generated public key. Mutation: skip the
// `enrollSent` application after `saveDeployKey` resolves — `hasKey` would
// stay `false` and the third assertion fails.
test('a submitted PIN wraps a fresh key, saves it, and sends its public key', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  expect(deployCtx().busy).toBe(true);

  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  expect(mocks.saveDeployKey).toHaveBeenCalledTimes(1);
  expect(deployCtx().hasKey).toBe(true);
  expect(deployCtx().busy).toBe(true); // still waiting on the fingerprint
  const sentPub = mocks.sendDeployEnroll.mock.calls[0]![0] as string;
  expect(sentPub).toMatch(/^[0-9a-f]{64}$/); // a raw ed25519 public key, hex
}, 15_000);

// Property: a fingerprint answering the ceremony (correlated by `conn.ts`,
// out of scope for this file) settles the busy state and shows the value.
// Mutation: drop `enrollBusy: false` from `fingerprintReceived` (already
// pinned directly in `test/model/deploy.test.ts`) — this integration test
// would then show the fingerprint next to a control still reading "Enrolling…".
test('a fingerprint answering the ceremony settles it and shows the value', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  const nonce = mocks.sendDeployEnroll.mock.results[0]!.value as string;

  // Settings is opened before the answer arrives, so the render that carries
  // it is one this screen actually made. Opening afterwards would read the
  // right value for the wrong reason — off a first render that happens to
  // observe settled state rather than off the update itself.
  h.onOpenSettings!();
  const own = deployFingerprintOfHex(mocks.sendDeployEnroll.mock.calls[0]![0] as string);
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: own, nonce });
  await waitUntil(() => deployCtx().fingerprint === own);
  expect(deployCtx().busy).toBe(false);
  expect(deployCtx().stage).toBe('unconfirmed');
  // The echo marks the stored key sent, so a reload shows K4 again.
  // Mutation: drop the `mark-deploy-key-sent` effect from app-model.
  expect(mocks.markDeployKey).toHaveBeenCalledWith(mocks.sendDeployEnroll.mock.calls[0]![0], { sent: true });
}, 15_000);

// K6: an echo that differs from this device's own fingerprint is never shown.
// Mutation: in `fingerprintReceived`, show the echo on a mismatch; the
// fingerprint assertion fails, and so does the DOM-free check below.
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
  // The stored key is cleared with the session's, and only the key sent.
  // Mutation: drop the `forget-deploy-key` arm in `perform`; never called.
  expect(mocks.forgetDeployKey).toHaveBeenCalledWith(mocks.sendDeployEnroll.mock.calls[0]![0]);
  expect(deployCtx().stage).toBe('none');
  for (const call of mocks.renderSettings.mock.calls) {
    expect(JSON.stringify(call[1])).not.toContain('feedf00d');
  }
}, 15_000);

// The key is stored with its public half, marked not yet sent, before it is
// sent. Mutation: save `wrapped` alone, as before; `public_hex` is missing.
test('a new key is stored with its public half, marked not sent and not done', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  const saved = mocks.saveDeployKey.mock.calls[0]![0] as Record<string, unknown>;
  expect(saved.public_hex).toBe(mocks.sendDeployEnroll.mock.calls[0]![0]);
  expect(saved.sent).toBe(false);
  expect(saved.done).toBe(false);
  expect(JSON.stringify(saved)).not.toContain('1234');
}, 15_000);

const STORED = { salt: 'aa', nonce: 'bb', ciphertext: 'cc', argon2: { t: 2, m: 19456, p: 1, dkLen: 32 } };
const PUB = 'cd'.repeat(32);

// After a reload, a key never echoed shows K5, and Send again sends that same
// public key. Nothing is generated, wrapped or saved. Mutation: have
// `onDeployResend` call `onDeployEnroll`'s path; a new key is saved.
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
  // The echo of that same key lands on K4.
  const nonce = mocks.sendDeployEnroll.mock.results[0]!.value as string;
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: deployFingerprintOfHex(PUB), nonce });
  await waitUntil(() => deployCtx().stage === 'unconfirmed');
  expect(deployCtx().fingerprint).toBe(deployFingerprintOfHex(PUB));
  expect(mocks.markDeployKey).toHaveBeenCalledWith(PUB, { sent: true });
}, 15_000);

// After a reload, an echoed key the operator has not finished shows K4 with
// the fingerprint this device computes. Done leads to K8 and marks it done.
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

// A key stored by an older build carries no marks and reads as set up (K8).
test('after a reload, a key from an older build is set up, as before', async () => {
  mocks.loadDeployKey.mockResolvedValue(STORED);
  await boot();
  await waitUntil(() => deployCtx().hasKey === true);
  expect(deployCtx().stage).toBe('set');
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// Property: a fingerprint carrying a *different* nonce than the one this
// device is currently waiting on is ignored, end to end through the real
// wiring — `app.ts` capturing `sendDeployEnroll`'s return value,
// `app-model.ts` threading `e.nonce` through, `model/deploy.ts`'s own guard
// — not merely at the reducer in isolation
// (`test/model/deploy.test.ts` already pins the reducer itself). Mutation:
// have `app.ts` discard the nonce `conn.sendDeployEnroll` returns (as it
// did before this fix) — `enrollSent` would then never learn the real
// nonce and `fingerprintReceived`'s guard could never match anything,
// which is a *louder* failure than the one this specific mutation is named
// for, but the point stands: this test fails the moment the nonce stops
// actually flowing end to end.
test('a fingerprint naming a nonce this device did not just send is ignored', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);

  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: 'wrong-attempt', nonce: 'some-other-nonce' });
  expect(deployCtx().busy).toBe(true); // untouched — still waiting on its own nonce
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// Property: a second tap while one attempt is already wrapping or awaiting
// its fingerprint is dropped at the top of the handler — the view already
// disables the submit control while busy, and this is the app's own defence
// in depth behind it. Mutation: delete the `if (appState.deploy.enrollBusy)
// return;` guard — a second key would then be generated and sent, and the
// second assertion (exactly one send) fails once both attempts finish.
test('a second submit while one enrolment is in flight is dropped, not queued', async () => {
  const h = await boot();
  h.onDeployEnroll!('1111');
  h.onDeployEnroll!('2222'); // synchronous — sees enrollBusy already true

  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // Give any (wrongly) queued second attempt the same chance to complete
  // that the first one needed, before concluding only one ever ran.
  await new Promise<void>((resolve) => setImmediate(resolve));
  expect(mocks.sendDeployEnroll).toHaveBeenCalledTimes(1);
  expect(mocks.saveDeployKey).toHaveBeenCalledTimes(1);
}, 15_000);

// Property: a `deploy_enroll` nothing ever answers is eventually reported,
// not left spinning forever — this is what "enrolling with no connection"
// and "a fingerprint that never arrives" both reduce to: the mock's
// `sendDeployEnroll` above already stands in for a link that goes nowhere,
// since nothing in this file ever calls `mocks.onCb` with a matching
// `deploy-fingerprint`. Mutation: return no `expire-enroll` effect from
// `enroll-sent` (`model/app-model.ts`) — nothing then gives up waiting, and
// the assertions after the clock advance fail.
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
  // Nothing about the key itself is un-done — the wrap and save already
  // succeeded; only the *ceremony's* wait gave up.
  expect(deployCtx().hasKey).toBe(true);
}, 15_000);

// Property: a stale attempt's own timeout must not clobber a *later*
// attempt that is still busy, or one that already has its own fingerprint.
// Mutation: check `enrollBusy` alone in `enrollExpired`
// (`model/deploy.ts`), dropping the attempt check — the first
// attempt's 20-second timer would then fire during the second attempt's own
// wait and wrongly report failure for it, and the assertion below fails.
test('a superseded attempt\'s own timeout does not clobber a later attempt', async () => {
  const h = await boot();
  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // The first attempt's own 20s give-up timer is now scheduled, counting
  // from fake-clock t=0. It is never cancelled on success — only stopping
  // the app clears it — so it is still ticking down even
  // once the ceremony it belongs to has settled.

  await vi.advanceTimersByTimeAsync(5_000); // t=5s: not due yet
  const own = deployFingerprintOfHex(mocks.sendDeployEnroll.mock.calls[0]![0] as string);
  mocks.onCb!({ kind: 'deploy-fingerprint', fingerprint: own, nonce: 'nonce-1' });
  expect(deployCtx().busy).toBe(false);
  expect(deployCtx().fingerprint).toBe(own);

  mocks.sendDeployEnroll.mockClear();
  h.onDeployEnroll!('5678');
  await waitUntil(() => mocks.sendDeployEnroll.mock.calls.length > 0);
  // The second attempt's own timer is scheduled for fake-clock t=5s+20s=25s.
  // Starting it also clears the first attempt's shown fingerprint — a fresh
  // ceremony superseding a settled one, `enrolling`'s own documented
  // behaviour (pinned directly in `test/model/deploy.test.ts`) — so `null`
  // from here on is the correct starting point to watch for a *change*
  // against, not the value carried over from the first attempt.
  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().fingerprint).toBeNull();

  // Advance to fake-clock t=20s: the *first* attempt's timer (due at t=20s)
  // fires here; the second's (due at t=25s) does not.
  await vi.advanceTimersByTimeAsync(15_000);

  // The second attempt must still be waiting, untouched by the first
  // attempt's own timer firing — that is the property the token guard
  // holds, and the one thing this test exists to catch losing.
  expect(deployCtx().busy).toBe(true);
  expect(deployCtx().error).toBeNull();
  expect(deployCtx().fingerprint).toBeNull();
}, 15_000);

// Property: this is the real "no connection" shape, not the one the
// "fingerprint that never arrives" test above stands in for — that test's
// mock returns normally (a nonce), so it only ever reaches the 20s
// give-up branch. `Conn.sendDeployEnroll` (`conn.ts`) dereferences the
// transport directly and *throws* when there is none, which is a
// synchronous failure inside `onDeployEnroll`'s send step, not a silent
// timeout. Mutation: fold the send's own `try`/`catch` back into the single
// `try` that wraps key generation (as it was before this fix) — the caught
// exception then reports "Could not create the deploy key," which is false
// (the key was created and saved: `saveDeployKey` already resolved), and
// the second assertion fails.
test('sendDeployEnroll throwing (no connection) keeps the saved key and offers to send it (K5)', async () => {
  const h = await boot();
  mocks.sendDeployEnroll.mockImplementationOnce(() => { throw new Error('no transport'); });

  h.onDeployEnroll!('1234');
  await waitUntil(() => mocks.saveDeployKey.mock.calls.length > 0);
  await waitUntil(() => deployCtx().stage === 'unsent' && !deployCtx().busy);

  expect(deployCtx().error).toBeNull();
  expect(deployCtx().busy).toBe(false);
  // The key really was generated and saved before the send failed — a
  // message implying otherwise would send the operator retrying into a
  // fresh orphan key on every attempt.
  expect(deployCtx().hasKey).toBe(true);
}, 15_000);

// Property: after a send failure, the 20-second give-up timer must never
// have been scheduled at all — nothing was sent to wait an answer for.
// Mutation: schedule the timeout unconditionally regardless of whether the
// send itself succeeded — advancing past it here would then still flip
// `enrollBusy`/`enrollError` a second time (harmlessly idempotent in this
// case, but the point is nothing should be *waiting* at all), and a
// version of this test asserting `vi.getTimerCount()` before/after would
// catch a real double-schedule; this asserts the externally visible
// consequence instead, since a stray timer with nothing to do is otherwise
// unobservable from outside `app.ts`.
test('a send failure schedules no give-up timer', async () => {
  const h = await boot();
  mocks.sendDeployEnroll.mockImplementationOnce(() => { throw new Error('no transport'); });
  const before = vi.getTimerCount();
  h.onDeployEnroll!('1234');
  await waitUntil(() => deployCtx().stage === 'unsent' && !deployCtx().busy);
  // Mutation: schedule the give-up timer before the send; one more timer.
  expect(vi.getTimerCount()).toBe(before);
}, 15_000);

// Property: a real Argon2id wrap actually reports intermediate progress —
// not just "0 at the start, null once done," which a stubbed
// `onProgress` in a hand-built view-level fixture cannot distinguish from
// "the callback is wired but never fires." Mutation: replace the
// `onProgress` callback passed to `wrapDeployKey` in `app.ts` with an
// immediate no-op (`() => {}`) — every other test in this suite still
// passes (none of them assert an *intermediate* value), and this is the
// one that catches it: `deployCtx().progress` would only ever be seen at
// its `enrolling()`-set initial `0` and then jump straight to `null`.
// Property: a real wrap's `onProgress` callback is genuinely invoked with a
// real fraction — not merely wired to a no-op that happens to compile.
//
// This does *not* assert a mid-computation tick is ever actually painted:
// investigating this property found that it is not, and cannot be with the
// vendored Argon2id implementation as it stands. `nextTick` (`argon2.js`,
// via `utils.js`) is a bare `async () => {}` — every yield inside the
// compute loop is a microtask hop, never a macrotask one, and a probe
// script confirmed directly (a `setTimeout` scheduled before a tight loop
// yielding only through an identical `nextTick`-shaped await did not fire
// until the loop's own exit condition was met, regardless of how many
// yields happened along the way — this is how both Node's and a browser's
// event loop drain microtasks ahead of any macrotask, including a
// `requestAnimationFrame` repaint). `scheduleRerender` (`render-schedule.ts`)
// is `coalesceRerender` over `requestAnimationFrame` for exactly that
// reason — so the *scheduled* callback from a mid-wrap tick has no
// opportunity to run before the whole computation naturally finishes and
// `wrapDeployKey`'s own promise settles, at which point `enrollKeySaved`'s
// own *direct* `rerender()` call already overtakes it. The operator's phone
// is not visibly updating a percentage during the wrap; it is a single
// blocking span, however long Argon2id takes on that hardware, the same as
// before `onProgress` existed at all.
//
// What *is* real and worth pinning: `argon2.js`'s own progress callback is
// unconditionally invoked once more at `blockCnt === totalBlock` — the very
// last block, fraction exactly `1` — synchronously, before `wrapDeployKey`
// resolves. That value lands in `appState.deploy.enrollProgress` and
// survives, unchanged, through `enrollKeySaved`'s own render (which does not
// touch `enrollProgress`) — so it is present in the render-call history
// even though nothing ever painted it live. Read from the *full* call
// history rather than the latest snapshot, since `enrollSent` (the very
// next state change) already nulls it back out.
//
// Mutation: replace the `onProgress` callback passed to `wrapDeployKey` in
// `app.ts` with `undefined` (or an immediate no-op) — `enrollProgressed` is
// then never called at all, `enrollProgress` stays at `enrolling()`'s
// initial `0` throughout, and no call in the history ever carries a value
// in `(0, 1]`; the assertion below fails.
test('a real wrap\'s onProgress callback is genuinely invoked, at least once, with a real fraction', async () => {
  const h = await boot();
  // Settings is opened *before* the ceremony starts, not by `deployCtx()`
  // partway through it: the progress this scans for is reported by renders that
  // happen during the wrap, and a screen opened afterwards would have none of
  // them in its history.
  h.onOpenSettings!();
  handlers().onDeployEnroll!('1234');
  await waitUntil(() => deployCtx().hasKey === true); // enrollKeySaved has rendered

  const sawRealProgress = mocks.renderSettings.mock.calls.some((call) => {
    const ctx = (call[1] as { deployEnroll?: DeployEnrollView }).deployEnroll;
    return ctx !== undefined && ctx.progress !== null && ctx.progress > 0 && ctx.progress <= 1;
  });
  expect(sawRealProgress).toBe(true);
}, 15_000);

// Property: the deploy overlay's own channel is subscribed `'backlog'`
// (`after_seq: 0, tail: 0`) — answered from `tunneld`'s ring, which the
// deploy loop actually publishes to, not from `tunel-cp`'s trace store,
// which it never reaches (`session.rs:253-258` routes any `tail > 0`
// subscribe there instead). This is a hard requirement of the deploy
// flow, inherited rather than introduced here, and was unpinned: every
// existing assertion drove `Conn.subscribe` directly and so pinned the
// *mode*'s own behaviour, but nothing asserted that `run()`'s own call site
// actually chooses `'backlog'` rather than some other mode.
// Mutation: change `conn.subscribe('update', 'backlog')` to
// `conn.subscribe('update', 'from-zero')` in `app.ts` — every other test in
// the whole suite stays green (the mode itself is never exercised
// end-to-end elsewhere), and this is the one that catches it.
test('the update channel is subscribed backlog, not from-zero or anything else', async () => {
  await boot();
  expect(mocks.subscribe).toHaveBeenCalledWith('update', 'backlog');
}, 15_000);
