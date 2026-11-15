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

// The deploy-key tests here are about signing and refusing, not the
// derivation, and the real Argon2id was most of this file's time.
// `deploy-identity.test.ts` keeps the real one.
vi.mock('@vendor/@noble/hashes/argon2.js', async () => (await import('./helpers/fast-argon2.js')).fastArgon2Module());

// A fake-timer test that fails part-way never reaches its own restore.
afterEach(() => { vi.useRealTimers(); });

// ------------------------------------------------------------- root card

const textEnc = new TextEncoder();

// Property: an approval signs `rootInnerString` over the card's own argv and
// cwd exactly as they arrived, under the deploy key, inside an outer envelope
// signed with the enrolment key. Mutation: signing the escaped text the card
// draws (`argv.map(displaySafe)`) fails the inner verify below.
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

// Property: an answer that draws neither a result nor a refusal within the
// approval deadline is reported once as unanswered; one settled in time is
// not. Mutation: drop the timer in `answerRoot` — no `root-unanswered`
// arrives and the first expectation fails.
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

    // Settled by a result in time: nothing more is reported.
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

// Property: an approval is never given up on by the phone: no
// `root-unanswered` follows it, however long the updater takes, because the
// command may be running. Mutation: arm the deadline for approvals too — the
// event arrives and the expectation fails.
test('an approval is not reported unanswered while the command may run', async () => {
  // A deadline far shorter than the window watched below: a decline under
  // it would be reported well inside the window.
  const { conn, events, feed, serverSession } = pairedConn({ approvalAckTimeoutMs: 20 });
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '2468'));
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  const nonce = await conn.sendRootResponse(SNAP, 'approve', '2468');
  expect(typeof nonce).toBe('string');
  await testWindow(300, 'many approval deadlines pass with no result');
  expect(events.filter((e) => e.kind === 'root-unanswered')).toEqual([]);
  conn.dispose();
}, 20_000);

// Property: `answerRoot` says why nothing went out, so only a PIN that did not
// unwrap the key reads as a wrong PIN.
test('answerRoot tells a changed card and a wrong PIN apart', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(3, 'root_card', ROOT_CARD) });
  expect(await conn.answerRoot({ ...SNAP, request_id: 'rr-2' }, 'approve', '1')).toEqual({ notSent: 'changed' });
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, 'right'));
  expect(await conn.answerRoot(SNAP, 'approve', 'wrong')).toEqual({ notSent: 'wrong-pin' });
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

// Property: a homeless refusal naming `root_response`, while this device has
// one outstanding, is that answer turned away; with none outstanding, or once
// a result has settled it, the same record is somebody else's.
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

// Property: the phone signs only the command it showed. A second card under
// the same request id with a different command, arriving after the card was
// drawn (before the tap, or while the PIN is being unwrapped), is never
// signed: not the shown snapshot, not the replacement, and not anything later
// under that id. Mutations: signing the held card instead of the snapshot, or
// dropping the check after the unwrap, sends a frame in the second case;
// keeping the replacement as the held card lets the third case sign.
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
    // Arrives during the unwrap: the feed is synchronous, so this lands
    // before the derivation's promise settles, however fast it is.
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(4, 'root_card', SWAPPED) });
    expect(await pending).toBeNull();
    expect(sent).toHaveLength(0);
    // Neither version, nor a re-send of either, is ever signable again.
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(5, 'root_card', SWAPPED) });
    expect(await conn.sendRootResponse({ ...shown, argv: SWAPPED.argv }, 'approve', '1357')).toBeNull();
    serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(6, 'root_card', { ...ROOT_CARD, argv: ['/usr/bin/id'] }) });
    expect(await conn.sendRootResponse(shown, 'decline')).toBeNull();
    expect(sent).toHaveLength(0);
    conn.dispose();
  }, 20_000);
});
