import { test, expect, vi, describe, afterEach } from 'vitest';
import 'fake-indexeddb/auto';
import { PROTO_V, type Frame } from '../src/wire.js';
import { saveDeployKey } from '../src/store.js';
import { generateDeployKey, wrapDeployKey, rootInnerString } from '../src/deploy-identity.js';
import { ed25519 } from '@vendor/@noble/curves/ed25519.js';
import {
  pairedConn, serverSend, lastSentFrame, fromB64, ROOT_CARD, SNAP, rootFrame,
} from './helpers/conn-fixture.js';
import { testWindow } from './helpers/test-window.js';

// Use fast key derivation for signing and refusal tests. Real Argon2id dominated this
// file's runtime and remains covered in `deploy-identity.test.ts`.
vi.mock('@vendor/@noble/hashes/argon2.js', async () => (await import('./helpers/fast-argon2.js')).fastArgon2Module());

// Restore real timers even when a test fails before its own cleanup.
afterEach(() => { vi.useRealTimers(); });


const textEnc = new TextEncoder();

// Sign raw card argv and cwd through `rootInnerString` with the deploy key, then sign
// the outer envelope with the device enrolment key. Signing display-escaped argv would
// fail inner signature verification.
test('sendRootResponse approves with the deploy key over the card\'s own argv and cwd', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const signPub = (conn as any).keys.signPub as Uint8Array;
  const deployKeys = generateDeployKey();
  await saveDeployKey(await wrapDeployKey(deployKeys.signPriv, '2468'));
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });

  const nonce = await conn.sendRootResponse(SNAP, 'approve', '2468');
  expect(typeof nonce).toBe('string');
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('update');
  expect(frame.type).toBe('root_response');
  const body = frame.body as { payload: string; sig: string };
  expect(ed25519.verify(fromB64(body.sig), textEnc.encode(body.payload), signPub)).toBe(true);
  const payload = JSON.parse(body.payload) as { root_sig: string };
  expect(payload).toEqual({
    action: 'root_response', request_id: 'rr-1', decision: 'approve', root_sig: expect.any(String),
    nonce, issued_at: expect.any(Number),
  });
  const inner = rootInnerString('rr-1', ROOT_CARD.argv, ROOT_CARD.cwd);
  expect(ed25519.verify(fromB64(payload.root_sig), textEnc.encode(inner), deployKeys.signPub)).toBe(true);
  conn.dispose();
}, 20_000);

test('sendRootResponse declines without a PIN and without an inner signature', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  const nonce = await conn.sendRootResponse(SNAP, 'decline');
  const frame = lastSentFrame(sent, serverSession);
  expect(JSON.parse((frame.body as { payload: string }).payload)).toEqual({
    action: 'root_response', request_id: 'rr-1', decision: 'decline', nonce, issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('sendRootResponse sends nothing on a wrong PIN or for a card it does not hold', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, 'right'));
  expect(await conn.sendRootResponse(SNAP, 'decline')).toBeNull();
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  expect(await conn.sendRootResponse({ ...SNAP, request_id: 'rr-2' }, 'decline')).toBeNull();
  expect(await conn.sendRootResponse(SNAP, 'approve', 'wrong')).toBeNull();
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

// A decline with no result is reported once after its approval deadline. A timely
// result cancels that deadline.
// Mutation: omit the timer in `answerRoot`. No `root-unanswered` event arrives, failing
// the event assertion after the deadline.
test('a root answer with no result inside the approval deadline is reported unanswered', async () => {
  const { conn, events, feed, serverSession } = pairedConn({ approvalAckTimeoutMs: 15_000 });
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  vi.useFakeTimers();
  try {
    const nonce = await conn.sendRootResponse(SNAP, 'decline');
    vi.advanceTimersByTime(14_999);
    expect(events.filter((e) => e.kind === 'root-unanswered')).toEqual([]);
    vi.advanceTimersByTime(2);
    expect(events.filter((e) => e.kind === 'root-unanswered')).toEqual([
      { kind: 'root-unanswered', requestId: 'rr-1', nonce },
    ]);

    await conn.sendRootResponse(SNAP, 'decline');
    serverSend(feed, serverSession, {
      op: 'frame', frame: rootFrame(4, 'root_result', { request_id: 'rr-1', outcome: 'declined' }),
    });
    vi.advanceTimersByTime(30_000);
    expect(events.filter((e) => e.kind === 'root-unanswered')).toHaveLength(1);
  } finally {
    vi.useRealTimers();
    conn.dispose();
  }
});

// Never time out a sent approval because the root command may still be running.
// Mutation: arm the decline-style deadline for approvals too. A `root-unanswered` event
// arrives, failing the empty-event assertion.
test('an approval is not reported unanswered while the command may run', async () => {
  // Use a deadline shorter than the observation window so an incorrectly armed approval
  // timer would fire during the test.
  const { conn, events, feed, serverSession } = pairedConn({ approvalAckTimeoutMs: 20 });
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '2468'));
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  const nonce = await conn.sendRootResponse(SNAP, 'approve', '2468');
  expect(typeof nonce).toBe('string');
  await testWindow(300, 'many approval deadlines pass with no result');
  expect(events.filter((e) => e.kind === 'root-unanswered')).toEqual([]);
  conn.dispose();
}, 20_000);

// Return distinct unsent reasons so a changed card cannot be displayed as an incorrect
// PIN.
test('answerRoot tells a changed card and a wrong PIN apart', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  expect(await conn.answerRoot({ ...SNAP, request_id: 'rr-2' }, 'approve', '1')).toEqual({ notSent: 'changed' });
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, 'right'));
  expect(await conn.answerRoot(SNAP, 'approve', 'wrong')).toEqual({ notSent: 'wrong-pin' });
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

// The app approves through `answerRoot` on the connection, so the PIN it is given must
// reach the deploy key. A missing PIN reads as a wrong one and nothing is sent.
// Mutation: drop `pin` from the connection's `answerRoot`. The result is
// `{ notSent: 'wrong-pin' }` and no frame is sent.
test('answerRoot on the connection approves with the PIN it was given', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, 'right'));
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  expect(await conn.answerRoot(SNAP, 'approve', 'right')).toEqual({ nonce: expect.any(String) });
  expect(sent).toHaveLength(1);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('root_response');
  const payload = JSON.parse((frame.body as { payload: string }).payload) as { decision: string; root_sig?: string };
  expect(payload.decision).toBe('approve');
  expect(payload.root_sig).toEqual(expect.any(String));
  conn.dispose();
}, 20_000);

// A control-channel `refused` naming `root_response` can settle this device's
// outstanding response. Without one pending, or after settlement, it must not produce
// another outcome.
test('a refused root_response is correlated with the answer this device sent', async () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  const refused = (seq: number): Frame => ({
    v: PROTO_V, channel: 'control', seq, ts: 1, type: 'refused', content_type: 'application/json',
    body: { command: 'root_response', because: 'stale' },
  });
  serverSend(feed, serverSession, { op: 'frame', frame: refused(10) });
  expect(events.filter((e) => e.kind === 'root-not-sent')).toEqual([]);

  const nonce = await conn.sendRootResponse(SNAP, 'decline');
  serverSend(feed, serverSession, { op: 'frame', frame: refused(11) });
  expect(events.filter((e) => e.kind === 'root-not-sent')).toEqual([
    { kind: 'root-not-sent', requestId: 'rr-1', nonce },
  ]);
  serverSend(feed, serverSession, { op: 'frame', frame: refused(12) });
  expect(events.filter((e) => e.kind === 'root-not-sent')).toHaveLength(1);
  conn.dispose();
});

// Sign only the command snapshot displayed to the operator. If a request id is reused
// for different argv or cwd before the tap or during unwrap, reject all versions under
// that id thereafter.
// Mutation: omit the post-unwrap check. A frame is sent in the during-unwrap case.
// Retain a replacement as signable instead of rejecting its id and the later re-send
// checks under that id can sign it. Signing held contents alone cannot bypass the
// before/after snapshot checks while those checks remain intact.
describe('a root card replaced under the same id', () => {
  const SWAPPED = { ...ROOT_CARD, argv: ['sh', '-c', 'touch /root/UNAPPROVED'] };

  test('before the tap: nothing is signed', async () => {
    const { conn, sent, feed, serverSession } = pairedConn();
    await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '1357'));
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', { ...ROOT_CARD, argv: ['/usr/bin/id'] }) });
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(4, 'root_card', SWAPPED) });
    const shown = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: ROOT_CARD.cwd };
    expect(await conn.sendRootResponse(shown, 'approve', '1357')).toBeNull();
    expect(await conn.sendRootResponse({ ...shown, argv: SWAPPED.argv }, 'approve', '1357')).toBeNull();
    expect(sent).toHaveLength(0);
    conn.dispose();
  }, 20_000);

  test('while the PIN is being unwrapped: nothing is signed, and the id stays refused', async () => {
    const { conn, sent, feed, serverSession } = pairedConn();
    await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '1357'));
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', { ...ROOT_CARD, argv: ['/usr/bin/id'] }) });
    const shown = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: ROOT_CARD.cwd };
    const pending = conn.sendRootResponse(shown, 'approve', '1357');
    // Deliver synchronously before the unwrap promise settles to guarantee the
    // replacement arrives during unwrap.
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(4, 'root_card', SWAPPED) });
    expect(await pending).toBeNull();
    expect(sent).toHaveLength(0);
    // Keep the reused id rejected even when either command version is sent again.
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(5, 'root_card', SWAPPED) });
    expect(await conn.sendRootResponse({ ...shown, argv: SWAPPED.argv }, 'approve', '1357')).toBeNull();
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(6, 'root_card', { ...ROOT_CARD, argv: ['/usr/bin/id'] }) });
    expect(await conn.sendRootResponse(shown, 'decline')).toBeNull();
    expect(sent).toHaveLength(0);
    conn.dispose();
  }, 20_000);
});
