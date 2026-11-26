// @vitest-environment jsdom
// Time green and grey root results from their first visible landing render using the
// installed-line interval. Red results remain until dismissed. Mock connection events
// and the clock while rendering real views.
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
  answer: { nonce: 'n1' } as unknown,
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    answerRoot(): Promise<unknown> { return Promise.resolve(mocks.answer); }
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendDeployCommit(): boolean { return true; }
    expandGap(): void {}
    dispose(): void {}
  },
}));

beforeEach(() => {
  mocks.onCb = undefined;
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

const opened = stopsAppsAfterEach();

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

function frame(seq: number, type: string, body: unknown): Frame {
  return { v: 1, channel: 'update', seq, ts: 1, type, content_type: 'application/json', body };
}

const CARD = { request_id: 'rr-1', argv: ['true'], cwd: '/', requested_at: 1, expires_at: 2 };

// Successful results have no dismissal control.
// Mutation: omit `rootResultDrawn` in `app.ts`. The success line remains after
// `INSTALLED_VISIBLE_MS`, failing the post-deadline absence check.
test('a green root result clears itself on the installed-line clock', async () => {
  const root = await openApp();
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_card', CARD) });
  mocks.onCb!({ kind: 'frame', frame: frame(2, 'root_result', { request_id: 'rr-1', outcome: 'ran', exit_code: 0 }) });
  vi.advanceTimersByTime(100);
  const line = root.querySelector('[data-root-result="ran"]');
  expect(line?.textContent).toContain('Ran as root. Exit status 0.');
  expect(line?.querySelector('[data-dismiss]')).toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS - 200);
  expect(root.querySelector('[data-root-result="ran"]')).not.toBeNull();
  vi.advanceTimersByTime(300);
  expect(root.querySelector('[data-root-result]')).toBeNull();
  expect(root.querySelector('[data-root-card]')).toBeNull();
});

test('a grey root result clears itself too', async () => {
  const root = await openApp();
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_result', { request_id: 'rr-2', outcome: 'declined' }) });
  vi.advanceTimersByTime(100);
  expect(root.querySelector('[data-root-result="declined"]')).not.toBeNull();
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS + 100);
  expect(root.querySelector('[data-root-result]')).toBeNull();
});

// Do not apply the success visibility timer to red results. They require explicit
// dismissal.
// Mutation: time every result line. The red line disappears with the clock, failing
// the presence check before dismissal.
test('a red root result stays until its ×', async () => {
  const root = await openApp();
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_result', {
    request_id: 'rr-3', outcome: 'refused', message: 'Not run: the updater was busy.',
  }) });
  vi.advanceTimersByTime(INSTALLED_VISIBLE_MS * 3);
  const line = root.querySelector('[data-root-result="refused"]') as HTMLElement | null;
  expect(line).not.toBeNull();
  (line!.querySelector('[data-dismiss]') as HTMLElement).click();
  expect(root.querySelector('[data-root-result]')).toBeNull();
});

// Expire unanswered cards locally at `expires_at` even if no updater expiry frame
// arrives.
// Mutation: omit the `expire-root-card` case in `app.ts`. The card remains answerable
// past the deadline, failing the card-absence assertion.
test('a root card past its expires_at reads as expired', async () => {
  const root = await openApp();
  const card = { ...CARD, request_id: 'rr-9', expires_at: Date.now() + 60_000 };
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_card', card) });
  vi.advanceTimersByTime(59_000);
  expect(root.querySelector('[data-root-card="rr-9"]')).not.toBeNull();
  vi.advanceTimersByTime(2_000);
  expect(root.querySelector('[data-root-card]')).toBeNull();
  expect(root.querySelector('[data-root-result="expired"]')?.textContent).toContain('No answer came. It expired.');
});

async function approveWith(root: HTMLElement, answer: unknown): Promise<void> {
  mocks.answer = answer;
  const card = { ...CARD, request_id: 'rr-pin', expires_at: Date.now() + 600_000 };
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_card', card) });
  vi.advanceTimersByTime(100);
  const section = root.querySelector('[data-root-approve-section]') as HTMLElement;
  section.setAttribute('data-armed', 'true');
  const pin = root.querySelector('[data-root-pin]') as HTMLInputElement;
  pin.disabled = false;
  pin.value = '1234';
  pin.dispatchEvent(new Event('input'));
  (root.querySelector('[data-root-submit]') as HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(10);
}

// Distinguish `wrong-pin` from a card changed during unwrap.
// Mutation: map every unsent approval to `rootPinFailed`. The changed-card case displays
// the PIN error, failing its hidden-error check.
test('only a wrong PIN reads as a wrong PIN', async () => {
  const root = await openApp();
  await approveWith(root, { notSent: 'wrong-pin' });
  expect((root.querySelector('[data-root-pin-error]') as HTMLElement).hidden).toBe(false);
  expect((root.querySelector('[data-root-no-key]') as HTMLElement).hidden).toBe(true);
});

test('a card that changed under the unwrap says nothing about the PIN', async () => {
  const root = await openApp();
  await approveWith(root, { notSent: 'changed' });
  expect((root.querySelector('[data-root-pin-error]') as HTMLElement).hidden).toBe(true);
  expect(root.querySelector('[data-root-verifying]')?.hasAttribute('hidden')).toBe(true);
});

// Distinguish `no-key` from `wrong-pin`. A device without a deploy key must display the
// setup error rather than suggest another PIN attempt.
// Mutation: map `no-key` to `rootPinFailed`. The PIN error appears and the no-key error
// stays hidden, failing both visibility checks.
test('a device with no deploy key is told so, not that the PIN is wrong', async () => {
  const root = await openApp();
  await approveWith(root, { notSent: 'no-key' });
  const line = root.querySelector('[data-root-no-key]') as HTMLElement;
  expect(line.hidden).toBe(false);
  expect(line.textContent).toBe('No deploy key on this device.');
  expect((root.querySelector('[data-root-pin-error]') as HTMLElement).hidden).toBe(true);
});

// After approval is sent, the command may be running. Card expiry and an unanswered
// approval must not unlock controls or report expiry. Keep waiting for the updater
// result.
// Mutations: omit the `approvalSent` guard in `rootCardExpired` and the card reports
// "No answer came. It expired." during execution. Omit it in `rootUnanswered` and the
// controls unlock while the command may still be running.
test('an approved card waits for the result past its expiry and the answer deadline', async () => {
  const root = await openApp();
  mocks.answer = { nonce: 'n-approve' };
  const card = { ...CARD, request_id: 'rr-run', expires_at: Date.now() + 60_000 };
  mocks.onCb!({ kind: 'frame', frame: frame(1, 'root_card', card) });
  vi.advanceTimersByTime(100);
  const section = root.querySelector('[data-root-approve-section]') as HTMLElement;
  section.setAttribute('data-armed', 'true');
  const pin = root.querySelector('[data-root-pin]') as HTMLInputElement;
  pin.disabled = false;
  pin.value = '1234';
  pin.dispatchEvent(new Event('input'));
  (root.querySelector('[data-root-submit]') as HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(10);

  mocks.onCb!({ kind: 'root-unanswered', requestId: 'rr-run', nonce: 'n-approve' });
  await vi.advanceTimersByTimeAsync(120_000);
  expect(root.querySelector('[data-root-result="expired"]')).toBeNull();
  expect(root.querySelector('[data-root-card="rr-run"]')).not.toBeNull();
  expect(root.querySelector('[data-root-decline]')).toBeNull();
  expect(root.querySelector('[data-root-submit]')).toBeNull();
  expect(root.querySelector('[data-root-checking]')?.textContent).toBe('Checking the PIN…');

  mocks.onCb!({ kind: 'frame', frame: frame(2, 'root_result', { request_id: 'rr-run', outcome: 'ran', exit_code: 0 }) });
  await vi.advanceTimersByTimeAsync(100);
  expect(root.querySelector('[data-root-result="ran"]')?.textContent).toContain('Ran as root. Exit status 0.');
});
