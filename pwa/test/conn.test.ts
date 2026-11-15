/**
 * The connection itself (pairing, reconnecting, ranges and gaps) and every
 * request family that has no file of its own.
 *
 * These families have their own file beside this one, over the same fixture
 * (`helpers/conn-fixture.ts`):
 *   - `conn-reads.test.ts`: reading inside a resident's working directory
 *   - `conn-preview.test.ts`: asking for a preview
 *   - `conn-found-transcript.test.ts`: found Claude Code conversations
 *   - `conn-root-card.test.ts`: root cards and their responses
 *   - `conn-harness-model.test.ts`: switching a resident's model
 *   - `conn-launch-models.test.ts`: the launch wheel's models
 * A test for one of those goes in its file, and a new family gets a file of
 * its own rather than a section here.
 */
import { test, expect, vi, describe, it } from 'vitest';
import { MAX_IDS_PER_REQUEST } from '../src/model/bulk-removal.js';
import { readFileSync } from 'node:fs';
import 'fake-indexeddb/auto';
import { Conn, pairCodeWaitMs, PairRefusedError, type Transport, type ConnEvent } from '../src/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys, hex } from '../src/identity.js';
import { XXInitiator } from '../src/noise.js';
import { PROTO_V, type Frame, type PairingBundle } from '../src/wire.js';
import type { PairedState } from '../src/store.js';
import { saveDeployKey } from '../src/store.js';
import { generateDeployKey, wrapDeployKey, deployInnerString } from '../src/deploy-identity.js';
import { ed25519, x25519 } from '@vendor/@noble/curves/ed25519.js';
import { XXResponder } from './helpers/xx-responder.js';
import { IKResponder } from './helpers/ik-responder.js';
import {
  fakeTransport, pairedConn, serverSend, clientReader, lastSentFrame,
  fromB64, ROOT_CARD, SNAP, rootFrame,
} from './helpers/conn-fixture.js';

// The deploy-key tests here are about signing and refusing, not the
// derivation, and the real Argon2id was most of this file's time.
// `deploy-identity.test.ts` keeps the real one.
vi.mock('@vendor/@noble/hashes/argon2.js', async () => (await import('./helpers/fast-argon2.js')).fastArgon2Module());

// Flush pending microtasks (Promise reactions) without advancing simulated
// time. Needed after driving a fake transport's onClose synchronously in a
// test, since resume()'s internal reject -> scheduleReconnect()'s .catch()
// chain settles over a couple of microtask ticks that fake timers don't
// step through on their own.
async function flushMicrotasks(n = 5): Promise<void> {
  for (let i = 0; i < n; i++) await Promise.resolve();
}

const textEnc = new TextEncoder();

function dictationConn() {
  const keys = generateDeviceKeys();
  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys, cache: new TraceCache(8), connect: () => t, now: () => 1234 });
  const anyConn = conn as any;
  anyConn.session = { encrypt: (bytes: Uint8Array) => bytes };
  anyConn.transport = t;
  return { conn, anyConn, sent };
}

test('sendDictateBegin signs both contexts and correlations and tracks the exact pair', () => {
  const { conn, sent } = dictationConn();
  const nonce = conn.sendDictateBegin({
    modelId: 'm1', requestId: 'r1', leftContext: 'left', rightContext: 'right',
  });
  const message = JSON.parse(new TextDecoder().decode(sent[0] as Uint8Array));
  expect(message.op).toBe('send_frame');
  expect(message.frame).toMatchObject({ channel: 'control', seq: 0, type: 'dictate_begin', model_id: 'm1' });
  const payload = JSON.parse(message.frame.body.payload);
  expect(payload).toEqual({
    action: 'dictate_begin', model_id: 'm1', request_id: 'r1', left_context: 'left',
    right_context: 'right', nonce, issued_at: expect.any(Number),
  });
  expect(() => conn.sendDictateBegin({
    modelId: 'm2', requestId: 'r2', leftContext: 'x'.repeat(4097), rightContext: '',
  })).toThrow(/context/);
  expect(() => conn.sendDictateBegin({
    modelId: '', requestId: 'r2', leftContext: '', rightContext: '',
  })).toThrow(/nonempty/);
});

test('dictation direct results are validated, correlated, consumed above cache, and retired', () => {
  const { conn, anyConn } = dictationConn();
  const events: ConnEvent[] = [];
  conn.on((event) => events.push(event));
  conn.sendDictateBegin({ modelId: 'm1', requestId: 'r1', leftContext: '', rightContext: '' });
  const frame = (type: string, body: unknown, extra: Partial<Frame> = {}): Frame => ({
    v: PROTO_V, channel: 'control', seq: 0, ts: 1, type,
    content_type: 'application/json', body, ...extra,
  });
  expect(anyConn.noteDictationResult(frame('dictation_partial', {
    model_id: 'm1', request_id: 'other', revision: 1, text: 'wrong', audio_through_ms: 2,
  }))).toBe(true);
  expect(anyConn.noteDictationResult(frame('dictation_partial', {
    model_id: 'm1', request_id: 'r1', revision: 1, text: 'hello', audio_through_ms: 2000,
  }))).toBe(true);
  expect(events).toContainEqual({
    kind: 'dictation-partial', modelId: 'm1', requestId: 'r1', revision: 1,
    text: 'hello', audioThroughMs: 2000,
  });
  expect(anyConn.noteDictationResult(frame('dictation_final', {
    model_id: 'm1', request_id: 'r1', revision: 2, text: 'Hello.',
  }))).toBe(true);
  expect(events).toContainEqual({
    kind: 'dictation-final', modelId: 'm1', requestId: 'r1', revision: 2, text: 'Hello.',
  });
  const count = events.length;
  anyConn.noteDictationResult(frame('dictation_partial', {
    model_id: 'm1', request_id: 'r1', revision: 3, text: 'late', audio_through_ms: 3000,
  }));
  anyConn.noteDictationResult(frame('dictation_ready', {
    model_id: 'm1', request_id: 'r1', token: 't',
  }, { part: 0, parts: 1 }));
  anyConn.noteDictationResult(frame('dictation_ready', {
    model_id: 'm1', request_id: 'r1', token: 't',
  }, { seq: 1 }));
  anyConn.noteDictationResult(frame('dictation_ready', {
    model_id: 'm1', request_id: 'r1', token: 't',
  }, { channel: 'trace/m1' }));
  expect(events).toHaveLength(count);
});

test('heartbeat loss raises the alarm after the timeout', () => {
  vi.useFakeTimers();
  const { t } = fakeTransport();
  const events: ConnEvent[] = [];
  const conn = new Conn({
    keys: generateDeviceKeys(), cache: new TraceCache(8),
    connect: () => t, now: () => Date.now(), heartbeatTimeoutMs: 5000,
  });
  conn.on((e) => events.push(e));
  conn.noteHeartbeat();     // start the watch
  vi.advanceTimersByTime(6000);
  expect(events.some((e) => e.kind === 'heartbeat-lost')).toBe(true);
  conn.dispose();
  vi.useRealTimers();
});

test('a decrypted frame is dispatched and cached', () => {
  // Build a real paired Session pair (client<->server) so transport crypto is
  // real. Pairing against a live tunneld is covered by the integration test;
  // only a Session is needed here.
  const clientKeys = generateDeviceKeys();
  const serverNoisePriv = x25519.utils.randomSecretKey();

  const clientHs = new XXInitiator(clientKeys.noisePriv);
  const serverHs = new XXResponder(serverNoisePriv);

  const m1 = clientHs.writeMsg1();
  serverHs.readMsg1(m1);
  const m2 = serverHs.writeMsg2();
  clientHs.readMsg2(m2);
  const m3 = clientHs.writeMsg3();
  serverHs.readMsg3(m3);

  const clientSession = clientHs.intoSession();
  const serverSession = serverHs.intoSession();

  const { t, feed } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));

  // Wire the already-established (real) Session and transport into the Conn
  // instance the same way resume()/pair() do once their handshake completes,
  // then register the transport's onBinary to Conn's private frame dispatcher.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientSession;
  anyConn.transport = t;
  t.onBinary((b: Uint8Array) => anyConn.onTransport(b));

  const frame: Frame = {
    v: 1, channel: 'agent/main', seq: 1, ts: 1000,
    type: 'text', content_type: 'text/plain', body: { text: 'hello' },
  };
  const serverMsg = { op: 'frame', frame };
  const ct = serverSession.encrypt(textEnc.encode(JSON.stringify(serverMsg)));
  feed(ct);

  expect(events.some((e) => e.kind === 'frame' && e.frame.seq === 1 && e.frame.channel === 'agent/main')).toBe(true);
  expect(cache.frames('agent/main')).toHaveLength(1);
  expect(cache.frames('agent/main')[0]?.body).toEqual({ text: 'hello' });
});

test('pair() aborts when the responder key does not match the pinned bundle key', async () => {
  // The responder answers with a real, randomly-generated static key that is
  // guaranteed not to equal the bundle's pinned key.
  const clientKeys = generateDeviceKeys();
  const serverStaticPriv = x25519.utils.randomSecretKey();
  const responder = new XXResponder(serverStaticPriv);

  const bundle: PairingBundle = {
    token: 'tok',
    server_pub_hex: '00'.repeat(32), // deliberately wrong pin
    ca_fingerprint: 'fp',
    ws_url: 'wss://example.invalid',
    wg_endpoint: 'wg.example.invalid:51820',
    wg_subnet_base: '10.66.0.0/24',
  };

  const { t, sent, feed } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });

  const p = conn.pair(bundle);
  // pair() synchronously sends {op:'pair'} (text) then msg1 (binary) before
  // suspending on the pairing promise, so `sent` is already populated here.
  const m1 = sent[1] as Uint8Array;
  responder.readMsg1(m1);
  const m2 = responder.writeMsg2();
  feed(m2);

  await expect(p).rejects.toThrow('server key mismatch');
  // No msg3 (the third binary send) should ever have gone out — the abort
  // must happen before any key material or PoP is sent to the mismatched peer.
  expect(sent.length).toBeLessThan(3);
});

test('a live frame after a seq skip emits a non-null gap before it is cached', () => {
  // Build a real paired Session pair (client<->server), same as the frame
  // dispatch test above, so transport crypto is real.
  const clientKeys = generateDeviceKeys();
  const serverNoisePriv = x25519.utils.randomSecretKey();

  const clientHs = new XXInitiator(clientKeys.noisePriv);
  const serverHs = new XXResponder(serverNoisePriv);

  const m1 = clientHs.writeMsg1();
  serverHs.readMsg1(m1);
  const m2 = serverHs.writeMsg2();
  clientHs.readMsg2(m2);
  const m3 = clientHs.writeMsg3();
  serverHs.readMsg3(m3);

  const clientSession = clientHs.intoSession();
  const serverSession = serverHs.intoSession();

  const { t, feed } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientSession;
  anyConn.transport = t;
  t.onBinary((b: Uint8Array) => anyConn.onTransport(b));

  conn.subscribe('trace/m1', 'live');

  const frame1: Frame = {
    v: 1, channel: 'trace/m1', seq: 1, ts: 1000,
    type: 'text', content_type: 'text/plain', body: { text: 'one' },
  };
  feed(serverSession.encrypt(textEnc.encode(JSON.stringify({ op: 'frame', frame: frame1 }))));

  const frame5: Frame = {
    v: 1, channel: 'trace/m1', seq: 5, ts: 1004,
    type: 'text', content_type: 'text/plain', body: { text: 'five' },
  };
  feed(serverSession.encrypt(textEnc.encode(JSON.stringify({ op: 'frame', frame: frame5 }))));

  expect(events).toContainEqual({ kind: 'gap', channel: 'trace/m1', from: 2, to: 4, count: 3 });
});

test('requestRange sends a range_request with the given bounds, and a history reply is dispatched as an event', () => {
  // Real paired Session pair, same setup as the frame-dispatch test above.
  const clientKeys = generateDeviceKeys();
  const serverNoisePriv = x25519.utils.randomSecretKey();

  const clientHs = new XXInitiator(clientKeys.noisePriv);
  const serverHs = new XXResponder(serverNoisePriv);

  const m1 = clientHs.writeMsg1();
  serverHs.readMsg1(m1);
  const m2 = serverHs.writeMsg2();
  clientHs.readMsg2(m2);
  const m3 = clientHs.writeMsg3();
  serverHs.readMsg3(m3);

  const clientSession = clientHs.intoSession();
  const serverSession = serverHs.intoSession();

  const { t, feed, sent } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientSession;
  anyConn.transport = t;
  t.onBinary((b: Uint8Array) => anyConn.onTransport(b));

  conn.requestRange('trace/m1', 2, 4);
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as {
    op: string; channel: string; from_seq: number; to_seq: number; from_part: number;
  };
  expect(decoded).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 2, to_seq: 4, from_part: 0,
  });

  const histFrame: Frame = {
    v: 1, channel: 'trace/m1', seq: 3, ts: 1002,
    type: 'text', content_type: 'text/plain', body: { text: 'three' },
  };
  feed(serverSession.encrypt(textEnc.encode(JSON.stringify({
    op: 'history', channel: 'trace/m1', frames: [histFrame],
  }))));

  expect(events).toContainEqual({ kind: 'history', channel: 'trace/m1', frames: [histFrame] });
});

test('sendStop signs mode: "stop" inside the body, with no mode parameter', () => {
  // Real paired Session pair, same setup as the requestRange test above.
  const clientKeys = generateDeviceKeys();
  const serverNoisePriv = x25519.utils.randomSecretKey();

  const clientHs = new XXInitiator(clientKeys.noisePriv);
  const serverHs = new XXResponder(serverNoisePriv);

  const m1 = clientHs.writeMsg1();
  serverHs.readMsg1(m1);
  const m2 = serverHs.writeMsg2();
  clientHs.readMsg2(m2);
  const m3 = clientHs.writeMsg3();
  serverHs.readMsg3(m3);

  const clientSession = clientHs.intoSession();
  const serverSession = serverHs.intoSession();

  const { t, sent } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientSession;
  anyConn.transport = t;

  conn.sendStop('m1');
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as {
    op: string; frame: Frame;
  };
  expect(decoded.frame.type).toBe('stop');
  const body = decoded.frame.body as { payload: string; sig: string };
  const payload = JSON.parse(body.payload) as { mode: string; model_id: string };
  // The app only ever asks for 'stop' now, but the control plane still reads
  // a mode, so it is signed regardless — inside the payload so it cannot be
  // downgraded or escalated in transit.
  expect(payload.mode).toBe('stop');
  expect(payload.model_id).toBe('m1');
  expect(typeof body.sig).toBe('string');
});

test('auto-reconnect: a live transport closing schedules a backoff reconnect that opens a new transport', () => {
  vi.useFakeTimers();

  let connectCalls = 0;
  const transports: ReturnType<typeof fakeTransport>[] = [];
  const connect = (): Transport => {
    connectCalls++;
    const ft = fakeTransport();
    transports.push(ft);
    return ft.t;
  };

  const cache = new TraceCache(8);
  const conn = new Conn({ keys: generateDeviceKeys(), cache, connect });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));

  // Simulate an already-live session the same way the frame-dispatch test
  // injects session/transport, then wire the live transport's close handler
  // the same way resume() does once its handshake completes (this is the
  // real private method resume() calls, not test-only logic).
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  const live = fakeTransport();
  transports.push(live);
  connectCalls++; // stands in for the transport resume() would have opened
  anyConn.pairedState = { serverPubHex: '00'.repeat(32), deviceId: 'dd', wsUrl: 'wss://h/ws' };
  anyConn.session = {};
  anyConn.transport = live.t;
  // Wire the live transport's close handler the same way resume()'s single
  // onClose does once the handshake is established (established === true
  // branch): emit reconnecting, then hand off to scheduleReconnect().
  live.t.onClose(() => {
    anyConn.emit({ kind: 'status', state: 'reconnecting' });
    anyConn.scheduleReconnect();
  });

  expect(connectCalls).toBe(1);

  live.drop();

  expect(events.some((e) => e.kind === 'status' && e.state === 'reconnecting')).toBe(true);
  expect(connectCalls).toBe(1); // no new transport until the backoff elapses

  vi.advanceTimersByTime(600); // past the ~500ms initial backoff
  expect(connectCalls).toBe(2); // resume() re-ran and requested a new transport

  conn.dispose();
  vi.useRealTimers();
});

test('auto-reconnect: dispose() cancels a pending reconnect so no further transport is requested', () => {
  vi.useFakeTimers();

  let connectCalls = 0;
  const transports: ReturnType<typeof fakeTransport>[] = [];
  const connect = (): Transport => {
    connectCalls++;
    const ft = fakeTransport();
    transports.push(ft);
    return ft.t;
  };

  const cache = new TraceCache(8);
  const conn = new Conn({ keys: generateDeviceKeys(), cache, connect });

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  const live = fakeTransport();
  transports.push(live);
  connectCalls++;
  anyConn.pairedState = { serverPubHex: '00'.repeat(32), deviceId: 'dd', wsUrl: 'wss://h/ws' };
  anyConn.session = {};
  anyConn.transport = live.t;
  live.t.onClose(() => {
    anyConn.emit({ kind: 'status', state: 'reconnecting' });
    anyConn.scheduleReconnect();
  });

  live.drop();
  conn.dispose();
  vi.advanceTimersByTime(20000); // well past the backoff cap

  expect(connectCalls).toBe(1); // disposed: no reconnect attempt was made

  vi.useRealTimers();
});

test('auto-reconnect: a pre-handshake close (server still down) does not stall the loop — it keeps retrying with growing backoff', async () => {
  // Regression test for the real resume()->scheduleReconnect() path, not the
  // whitebox session/transport injection the other reconnect tests use. Prior
  // to the fix, resume()'s inner promise only settled on handshake success or
  // a thrown decrypt error; a transport close BEFORE msg2 arrived (server
  // still down mid-reconnect, exactly the backoff scenario) left the promise
  // pending forever, so scheduleReconnect()'s .catch() never fired and the
  // reconnect loop silently died after one failed attempt.
  vi.useFakeTimers();

  const serverNoisePriv = x25519.utils.randomSecretKey();
  const serverPubHex = hex(x25519.getPublicKey(serverNoisePriv));
  const clientKeys = generateDeviceKeys();

  const transports: ReturnType<typeof fakeTransport>[] = [];
  let connectCalls = 0;
  const connect = (): Transport => {
    connectCalls++;
    const ft = fakeTransport();
    transports.push(ft);
    return ft.t;
  };

  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));

  const state: PairedState = { serverPubHex, deviceId: 'dd', wsUrl: 'wss://h/ws' };

  // First resume(): complete a REAL IK handshake so it resolves and goes live.
  const p = conn.resume(state);
  expect(connectCalls).toBe(1);
  {
    const responder = new IKResponder(serverNoisePriv);
    const m1 = transports[0]!.sent[1] as Uint8Array; // [0] is the 'resume' text op
    responder.readMsg1(m1);
    transports[0]!.feed(responder.writeMsg2());
  }
  await p;
  expect(events.some((e) => e.kind === 'status' && e.state === 'live')).toBe(true);

  // Drop the now-live transport: schedules a reconnect, no new transport yet.
  transports[0]!.drop();
  expect(connectCalls).toBe(1);

  // Backoff #1 (~500ms) elapses -> resume() re-runs, opens transport #2.
  await vi.advanceTimersByTimeAsync(600);
  expect(connectCalls).toBe(2);

  // Server is still down: transport #2 closes WITHOUT ever delivering msg2.
  transports[1]!.drop();
  await flushMicrotasks();

  // This is the regression: the failed handshake must reject resume()'s
  // promise so scheduleReconnect()'s .catch() doubles the backoff (~1000ms)
  // and reschedules — proving the loop does NOT stall after one failure.
  await vi.advanceTimersByTimeAsync(1100);
  expect(connectCalls).toBe(3);

  // And again: another pre-handshake close must keep the loop going (~2000ms).
  transports[2]!.drop();
  await flushMicrotasks();
  await vi.advanceTimersByTimeAsync(2100);
  expect(connectCalls).toBe(4);

  // dispose() must stop further reconnects even if a retry is in flight.
  conn.dispose();
  transports[3]!.drop();
  await flushMicrotasks();
  await vi.advanceTimersByTimeAsync(20000);
  expect(connectCalls).toBe(4); // frozen: no reconnect attempted after dispose()

  vi.useRealTimers();
});

function histFrame(seq: number): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: 1000 + seq, type: 'trace', content_type: 'application/json', body: { text: `step ${seq}` } };
}

/** One piece of a record too large for a single frame, at `seq`, told apart
 *  from its siblings by `part` of `parts`. */
function pieceFrame(channel: string, seq: number, chunk: string, part: number, parts: number): Frame {
  return {
    v: 1, channel, seq, ts: 1000 + seq, type: 'trace', content_type: 'application/json',
    body: { chunk }, part, parts,
  };
}

test('expanding a gap walks it page by page until the whole range is back', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');

  // The server can only answer part of a long range in one message: its
  // transport fails on anything over 64KiB, so a busy model's history comes
  // back in pieces.
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 2, missing_to: 10 });
  conn.expandGap('trace/m1');

  let asked = reader.rangeRequests();
  expect(asked.length).toBe(1);
  // Half-open, matching the server: an inclusive `to` would leave the last
  // frame of every gap permanently unfetchable.
  expect(asked[0]).toEqual({ from_seq: 2, to_seq: 11 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: [histFrame(2), histFrame(3), histFrame(4)] });

  // The rest is asked for without another tap: the user asked for the gap,
  // not for a page of it.
  asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 5, to_seq: 11 });
  // And the marker shrinks to what is still missing rather than vanishing.
  const narrowed = events.filter((e) => e.kind === 'gap').at(-1);
  expect(narrowed).toEqual({ kind: 'gap', channel: 'trace/m1', from: 5, to: 10, count: 6 });

  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m1',
    frames: [histFrame(5), histFrame(6), histFrame(7), histFrame(8), histFrame(9), histFrame(10)],
  });

  expect(events.some((e) => e.kind === 'gap-closed')).toBe(true);
  expect(reader.rangeRequests().length).toBe(2);
  conn.dispose();
});

test('a history reply that brings nothing back closes the gap instead of asking forever', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 2, missing_to: 10 });
  conn.expandGap('trace/m1');
  expect(reader.rangeRequests().length).toBe(1);

  // Whatever was in that range is not on the server any more.
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: [] });

  expect(reader.rangeRequests().length).toBe(1);
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(true);
  conn.dispose();
});

// A record too large for one frame arrives as several frames sharing one
// sequence, told apart by `part`. Nothing above `rejoin` should see the
// pieces: the app must be handed one whole record, not three fragments each
// carrying a `chunk`.
test('rejoins a record delivered in pieces and emits it once', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  conn.subscribe('trace/m-01', 'live');

  const body = { text: 'x'.repeat(200) };
  const whole = JSON.stringify(body);
  const cuts = [whole.slice(0, 80), whole.slice(80, 160), whole.slice(160)];

  cuts.forEach((chunk, i) => {
    serverSend(feed, serverSession, { op: 'frame', frame: pieceFrame('trace/m-01', 5, chunk, i, 3) });
  });

  const frames = events.filter((e) => e.kind === 'frame').map((e) => (e as { frame: Frame }).frame);
  // One record reaches the app, not three, and it is the record that was sent.
  expect(frames).toHaveLength(1);
  expect(frames[0]!.seq).toBe(5);
  expect(frames[0]!.body).toEqual(body);
  expect(frames[0]!.part).toBeUndefined();
  conn.dispose();
});

// The walk cursor is (seq, part): a history page that stops mid-record must
// resume inside that same sequence, not step past it. `advanceGap` is what
// carries that — asking for the sequence after it would lose the rest of the
// record permanently, since the server's contract is that an incomplete set
// in the buffer means "more is coming", not "some was lost".
test('does not advance past a record whose pieces it has not all seen', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  (conn as any).noteGap('trace/m-01', 5, 9);
  // The walk has to be started, not merely the span known: a reply against a
  // gap nobody asked about is somebody else's delivery and is ignored, so
  // without this the page below would never reach `advanceGap` at all and the
  // resume cursor this test is about would never be computed.
  conn.expandGap('trace/m-01');

  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m-01',
    frames: [pieceFrame('trace/m-01', 5, '{"a":', 0, 2)],
  });

  // The next ask resumes inside seq 5, not at 6 — asking for 6 would lose the
  // rest of this record permanently.
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m-01', from_seq: 5, to_seq: 10, from_part: 1,
  });
  conn.dispose();
});

/** The history frames for a whole span, oldest first. */
function histFrames(from: number, to: number): Frame[] {
  const out: Frame[] = [];
  for (let s = from; s <= to; s += 1) out.push(histFrame(s));
  return out;
}

// The marker offers two choices, and "a bit more" has to mean a bit more: a
// conversation of a thousand records is megabytes through the tunnel for a tap
// that meant one screenful. A bounded ask takes the *newest* end of the span,
// because that is the end the reader is at — the marker sits immediately above
// the records already on screen.
test('a bounded expansion asks for the newest page of a gap and stops there', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });

  conn.expandGap('trace/m1', 100);

  let asked = reader.rangeRequests();
  expect(asked.length).toBe(1);
  expect(asked[0]).toEqual({ from_seq: 401, to_seq: 501 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(401, 500) });

  // No second request: the walk stops where it was told to, rather than
  // draining the rest of the conversation page by page.
  asked = reader.rangeRequests();
  expect(asked.length).toBe(1);
  // And the marker stays, naming exactly what is still older.
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(false);
  conn.dispose();
});

// The server pages a reply to what one message can carry, so the hundred asked
// for can come back as two replies. The bound is on what the operator asked
// for, not on how many replies it takes to deliver it.
test('a bounded expansion finishes its own page when the server answers in parts', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });

  conn.expandGap('trace/m1', 100);
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(401, 450) });

  let asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 451, to_seq: 501 });
  // Nothing is announced part-way: what is missing is still the older span
  // plus whatever of this page has not landed, and the marker can only count
  // one of them.
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 500, count: 500 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(451, 500) });

  asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });
  conn.dispose();
});

// A record too large for one frame arrives as several frames sharing one
// sequence. A bounded walk that stopped between them would leave that record
// half-fetched forever — nothing else ever comes back for it — so the piece
// resume runs whether or not the walk is bounded.
test('a bounded expansion still finishes a record its page stopped inside', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  (conn as any).noteGap('trace/m-01', 1, 500);

  conn.expandGap('trace/m-01', 100);
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m-01', from_seq: 401, to_seq: 501, from_part: 0,
  });

  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m-01',
    frames: [pieceFrame('trace/m-01', 450, '{"a":', 0, 2)],
  });

  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m-01', from_seq: 450, to_seq: 501, from_part: 1,
  });
  conn.dispose();
});

// A reply is only this walk's next page while a walk is running, and a live
// frame is not an answer about that either way. Opening a long session is
// where the two meet: the truncation marker draws the control before the
// tail's own records have landed, so a tap can start a walk and the first tail
// record then arrives as a live frame past a cursor still at zero. Re-noting
// the span as an idle gap there makes the walk's own next page read as
// somebody else's delivery, and the walk stops after one server page with the
// marker unchanged.
test('a live frame revealing a gap does not stop a walk already running', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });
  conn.expandGap('trace/m1');
  expect(reader.rangeRequests().length).toBe(1);

  // The tail, arriving after the tap: its first record is far past anything
  // cached, so gap detection announces the same span all over again.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(501) });

  // The page this walk asked for, answered.
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(1, 200) });

  // And the walk carries on rather than stalling on its own first page.
  const asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 201, to_seq: 501 });
  conn.dispose();
});

// The same interleaving as above, but against a *bounded* walk, which is the
// one that has something set aside. A tap on "load a bit more" leaves the older
// part of the span in `rest`; a live frame arriving before the page comes back
// re-announces the span, and if that announcement forgets `rest` the walk
// finishes believing it drained everything. The marker then vanishes with
// hundreds of records still missing and nothing on screen admitting it — the
// app looks complete while lying, which is worse than a visible gap.
test('a live frame arriving mid-walk does not drop what a bounded ask set aside', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });

  conn.expandGap('trace/m1', 100);
  expect(reader.rangeRequests()).toEqual([{ from_seq: 401, to_seq: 501 }]);

  // The tail, arriving after the tap: its first record is past anything cached,
  // so gap detection announces the whole missing span all over again.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(501) });

  // The page the tap asked for, answered in full.
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(401, 500) });

  // The hundred asked for are here; the four hundred older ones are not, and
  // the marker still says so.
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(false);
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });

  // And it is a marker that works, not one that merely shows: tapping it asks
  // the server for exactly the span it names.
  conn.expandGap('trace/m1');
  expect(reader.rangeRequests().at(-1)).toEqual({ from_seq: 1, to_seq: 401 });
  conn.dispose();
});

// A record too large for one frame arrives as several sharing one sequence, and
// a page can stop between them: the walk's cursor is then `(seq, part)`, not a
// sequence alone. A live frame re-announcing the same span must not reset the
// part half of that cursor — the next ask would step back to the first piece of
// a record whose later pieces are already held.
test('a live frame arriving mid-record does not reset the walk\'s piece cursor', () => {
  const { conn, cache, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  // Records up to 100 are already held, so a live frame later on reveals a span
  // starting at 101 — the same sequence the walk below stops inside, which is
  // what makes the part cursor meaningful across the re-announcement.
  cache.append(histFrame(100));
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 101, missing_to: 500 });

  conn.expandGap('trace/m1');
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 501, from_part: 0,
  });

  // The page stops inside record 101, so the walk's cursor is now part 1 of it.
  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m1',
    frames: [pieceFrame('trace/m1', 101, '{"a":', 0, 2)],
  });
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 501, from_part: 1,
  });

  // A live record lands while that page is still out.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(600) });

  // Tapping the marker resumes where the walk actually is — inside record 101,
  // at the piece after the one already held — rather than at its first piece.
  conn.expandGap('trace/m1');
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 600, from_part: 1,
  });
  conn.dispose();
});

// The second choice on the marker. What a bounded ask set aside is a gap like
// any other afterwards, so asking for all of it walks it to the end.
test('after a bounded expansion, asking for everything walks what is left', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });

  conn.expandGap('trace/m1', 100);
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(401, 500) });

  conn.expandGap('trace/m1');
  let asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 1, to_seq: 401 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(1, 200) });
  asked = reader.rangeRequests();
  expect(asked.length).toBe(3);
  expect(asked[2]).toEqual({ from_seq: 201, to_seq: 401 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(201, 400) });
  expect(reader.rangeRequests().length).toBe(3);
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(true);
  conn.dispose();
});

function ackFrame(nonce: string, result: string, modelId = 'm1'): Frame {
  return {
    v: 1, channel: 'control', model_id: modelId, seq: 1, ts: 1,
    type: 'stop_ack', content_type: 'application/json',
    body: { model_id: modelId, nonce, result },
  };
}

test('a stop is pending until its own ack lands, and the outcome is reported', () => {
  const { conn, events, feed, serverSession } = pairedConn();

  const nonce = conn.sendStop('m1');
  expect(events).toContainEqual({ kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'pending' });

  // An ack for somebody else's stop resolves nothing: the nonce is what ties
  // an answer to the request that asked for it.
  serverSend(feed, serverSession, { op: 'frame', frame: ackFrame('someone-elses', 'stopped') });
  expect(events.filter((e) => e.kind === 'stop').length).toBe(1);

  serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, 'stopped') });
  expect(events).toContainEqual({
    kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result: 'stopped',
  });
  conn.dispose();
});

test('a stop that is never acknowledged becomes visibly unacknowledged', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();

  const nonce = conn.sendStop('m1');
  vi.advanceTimersByTime(60_000);

  // The control plane goes to real lengths never to drop a stop_ack, because
  // the phone reads its absence as the kill switch being down. That has to
  // reach the user as a stated outcome, not as a spinner that never stops.
  expect(events).toContainEqual({ kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'unacknowledged' });
  // And an ack arriving after the deadline does not quietly resurrect it.
  expect(events.filter((e) => e.kind === 'stop' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

test('each failing outcome is reported rather than swallowed', () => {
  for (const result of ['failed', 'not-found'] as const) {
    const { conn, events, feed, serverSession } = pairedConn();
    const nonce = conn.sendStop('m1');
    serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, result) });
    expect(events).toContainEqual({
      kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result,
    });
    conn.dispose();
  }
});

// A malformed stop_ack must be ignored outright, not partly applied — the
// nonce here matches a real pending stop, so `pendingStops.get(nonce)` would
// succeed if the body reached that far, which is what makes this a real
// exercise of `parseAck` rather than something the old `?? 'unknown'` cast
// would also have caught. A regression here would show up as an
// `acknowledged` event carrying a `result` that is not a string.
test('a stop_ack whose result is not a string is ignored, and the stop is still genuinely pending', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendStop('m1');

  serverSend(feed, serverSession, {
    op: 'frame',
    frame: {
      v: 1, channel: 'control', model_id: 'm1', seq: 1, ts: 1,
      type: 'stop_ack', content_type: 'application/json',
      body: { model_id: 'm1', nonce, result: 12345 },
    },
  });
  expect(events.filter((e) => e.kind === 'stop' && e.state === 'acknowledged').length).toBe(0);

  // Not silently resolved either: a well-formed ack for the same nonce still
  // lands, which it could not if the malformed one had already consumed the
  // pending entry.
  serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, 'stopped') });
  expect(events).toContainEqual({
    kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result: 'stopped',
  });
  conn.dispose();
});

function listingFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 1, ts: 1,
    type: 'listing', content_type: 'application/json', body,
  };
}

function launchAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 2, ts: 2,
    type: 'launch_ack', content_type: 'application/json', body,
  };
}

test('sendBrowse asks for a path on the control channel, unsigned', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendBrowse('/a/b');
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('control');
  expect(frame.type).toBe('browse');
  // The path, plus the token its listing has to come back with.
  expect(frame.body).toEqual({ path: '/a/b', nonce: expect.any(String) });
  // Unsigned, in the same class as chat: it is a read.
  expect(JSON.stringify(frame.body)).not.toContain('sig');
  conn.dispose();
});

// The client is never told where the root is, so it must be able to ask for it
// without naming one.
test('sendBrowse with an empty path asks for the root', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendBrowse('');
  expect(lastSentFrame(sent, serverSession).body).toEqual({ path: '', nonce: expect.any(String) });
  conn.dispose();
});

/** Every `browse` frame sent so far, in order.
 *
 *  The session's cipher state advances with every message, so each one may be
 *  decrypted exactly once and in order — reaching straight for the newest
 *  frame the way `lastSentFrame` does works only while a test sends one thing.
 *  These tests send two browses and need both. */
function browseFrames(
  sent: (Uint8Array | string)[],
  session: { decrypt(b: Uint8Array): Uint8Array },
): Frame[] {
  const out: Frame[] = [];
  for (const raw of sent) {
    const msg = JSON.parse(new TextDecoder().decode(session.decrypt(raw as Uint8Array))) as {
      op: string; frame?: Frame;
    };
    if (msg.op === 'send_frame' && msg.frame?.type === 'browse') out.push(msg.frame);
  }
  return out;
}

// A directory read happens on a worker thread over a filesystem that can be
// slow, so two folder taps in quick succession can be answered in either
// order. Without a token on the request there is nothing in the reply that
// says which tap it answers, and the app applied whichever arrived last: the
// first folder's refusal landing on the second folder's screen, telling the
// operator something untrue about where they are.
test('a listing for a folder the operator has already left does not land on the one they are on', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendBrowse('/a');
  conn.sendBrowse('/b');
  const nonces = browseFrames(sent, serverSession).map((f) => (f.body as { nonce?: string }).nonce);
  expect(nonces).toHaveLength(2);
  expect(typeof nonces[0]).toBe('string');
  expect(nonces[1]).not.toBe(nonces[0]);

  // The second tap is answered first — the operator is now looking at /b.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/b', parent: '/', entries: [], nonce: nonces[1] }),
  });
  // Then the first tap's answer arrives, and it is a refusal.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/a', parent: '/', entries: [], error: 'that folder is gone', nonce: nonces[0],
    }),
  });

  const listings = events.filter((e) => e.kind === 'listing') as { path: string; error?: string }[];
  expect(listings.map((l) => l.path)).toEqual(['/b']);
  expect(listings.some((l) => l.error !== undefined)).toBe(false);
  conn.dispose();
});

// The same rule from the other side: the control channel is shared, so a
// listing served for another phone's browse carries that phone's token and
// answers nothing this device asked for.
test('a listing carrying a token this device never sent is ignored', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendBrowse('/a');
  const [asked] = browseFrames(sent, serverSession);
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/elsewhere', parent: '/', entries: [], nonce: 'someone-else' }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(false);

  // And the browse this device is actually waiting for is still outstanding:
  // it could not be, if the stray listing had consumed it.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/a', parent: '/', entries: [], nonce: (asked!.body as { nonce: string }).nonce,
    }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(true);
  conn.dispose();
});

// The correlation is additive, so it must not be required. A control plane
// that predates it echoes nothing, and a client that insisted on a token
// would show a blank browse screen for the whole window where a phone is
// newer than the server it is talking to.
test('a listing from a control plane that predates the token is still applied', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  conn.sendBrowse('/a');
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/a', parent: '/', entries: [] }),
  });
  expect(events.some((e) => e.kind === 'listing' && e.path === '/a')).toBe(true);
  conn.dispose();
});

test('sendLaunch signs the action, the path, the create flag and the harness', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('launch');
  const body = frame.body as { payload: string; sig: string };
  expect(typeof body.sig).toBe('string');
  expect(JSON.parse(body.payload)).toEqual({
    action: 'launch', path: '/a/new', create: true, harness: 'claude-code', name: 'Resident', coordinator: false, nonce,
    issued_at: expect.any(Number),
  });
  conn.dispose();
});

// The harness rides inside the signed payload, beside the action, the path and
// the create flag. A launch starts a process with write authority over a
// directory; a harness read from bytes nobody signed is a harness an attacker
// chooses.
test('sendLaunch puts the chosen harness inside the bytes it signs', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/srv/p', false, 'codex', 'Resident', false);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('launch');
  const body = frame.body as { payload: string; sig: string };
  expect(JSON.parse(body.payload)).toEqual({
    action: 'launch', path: '/srv/p', create: false, harness: 'codex', name: 'Resident', coordinator: false, nonce,
    issued_at: expect.any(Number),
  });
  conn.dispose();
});

// A name is optional: the server calls a launch that names none after its
// folder. A blank field leaves the key out of the signed bytes altogether, so
// it reads as "no name" on any server rather than as an empty name to refuse.
test('sendLaunch leaves a blank name out of the payload it signs', () => {
  for (const blank of ['', '   ']) {
    const { conn, sent, serverSession } = pairedConn();
    const nonce = conn.sendLaunch('/srv/p', false, 'codex', blank, false);
    const payload = JSON.parse((lastSentFrame(sent, serverSession).body as { payload: string }).payload);
    expect(payload).toEqual({
      action: 'launch', path: '/srv/p', create: false, harness: 'codex', coordinator: false, nonce,
      issued_at: expect.any(Number),
    });
    expect('name' in payload).toBe(false);
    conn.dispose();
  }
});

test('sendLaunch trims the name it signs', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendLaunch('/srv/p', false, 'codex', '  reporter  ', false);
  const payload = JSON.parse((lastSentFrame(sent, serverSession).body as { payload: string }).payload);
  expect(payload.name).toBe('reporter');
  conn.dispose();
});

test('sendLaunch names the harness inside the payload rather than beside it', () => {
  // The frame body carries only the payload and its signature. A `harness`
  // key out here would be one the signature does not cover, and the control
  // plane reading that one is the whole failure this guards.
  const { conn, sent, serverSession } = pairedConn();
  conn.sendLaunch('/srv/p', false, 'codex', 'Resident', false);
  const body = lastSentFrame(sent, serverSession).body as Record<string, unknown>;
  expect(body.harness).toBeUndefined();
  conn.dispose();
});

test('sendLaunch signs the required resident name and coordinator choice without can_spawn', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = (conn.sendLaunch as unknown as (
    path: string, create: boolean, harness: 'claude-code' | 'codex', name: string, coordinator: boolean,
  ) => string)('/srv/p', false, 'codex', 'Release lead', true);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('launch');
  const body = frame.body as { payload: string };
  expect(JSON.parse(body.payload)).toEqual({
    action: 'launch', path: '/srv/p', create: false, harness: 'codex',
    name: 'Release lead', coordinator: true, nonce, issued_at: expect.any(Number),
  });
  expect(JSON.parse(body.payload)).not.toHaveProperty('can_spawn');
  conn.dispose();
});

test('a listing frame becomes a listing event', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/a', parent: null, root: '/', here_sessions: 0,
      entries: [{ name: 'b', sessions: 0, modified: 1_700_000_000_000 }],
    }),
  });
  expect(events).toContainEqual({
    kind: 'listing', path: '/a', parent: null, root: '/', here_sessions: 0,
    entries: [{ name: 'b', sessions: 0, modified: 1_700_000_000_000 }],
  });
  conn.dispose();
});

// A listing carries the root it resolved against and how many residents are
// already in the directory being looked at, not just what its children hold.
test('a listing carries the root and what is running where we are looking', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/home/op/Programs', parent: '/home/op', root: '/home/op',
      here_sessions: 1,
      entries: [{ name: 'tunel', sessions: 1, modified: 1_700_000_000_000 }],
    }),
  });
  expect(events).toContainEqual({
    kind: 'listing', path: '/home/op/Programs', parent: '/home/op', root: '/home/op',
    here_sessions: 1,
    entries: [{ name: 'tunel', sessions: 1, modified: 1_700_000_000_000 }],
  });
  conn.dispose();
});

// root and here_sessions are additive: a server that predates them must not
// have its listing rejected or reshaped into something with fabricated
// values for fields it never sent.
test('a listing from a server that predates root and here_sessions omits them rather than fabricating them', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/a', parent: null, entries: [{ name: 'b', sessions: 0, modified: 0 }] }),
  });
  const seen = events.find((e) => e.kind === 'listing') as { root?: string; here_sessions?: number };
  expect(seen.root).toBeUndefined();
  expect(seen.here_sessions).toBeUndefined();
  conn.dispose();
});

test('a refused listing carries the reason it was refused', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/x', parent: null, entries: [], error: 'outside the root' }),
  });
  expect(events).toContainEqual({
    kind: 'listing', path: '/x', parent: null, entries: [], error: 'outside the root',
  });
  conn.dispose();
});

test('a listing entry carries a real session count and mtime rather than an occupied flag', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/a', parent: null,
      entries: [{ name: 'busy', sessions: 3, modified: 1_650_000_000_000 }],
    }),
  });
  const seen = events.find((e) => e.kind === 'listing') as { entries: unknown[] };
  expect(seen.entries).toEqual([{ name: 'busy', sessions: 3, modified: 1_650_000_000_000 }]);
  conn.dispose();
});

// A listing whose `entries` is not an array — exactly what `?? []` used to
// let straight through — must be refused whole, not handed to the view with
// a garbage `entries`. This is the handler-level guarantee behind
// `frame-body.test.ts`'s own coverage of `parseListing`: the wiring, not
// just the parser, has to actually reject.
//
// The `error` assertion here is a contract on what `Conn` puts out, and that
// is all it is worth on its own — this event was emitted for a while with
// nothing in the app consuming it, so the refusal reached the user as
// nothing at all. What the *screen* does with it is asserted in
// `app-notify.test.ts`, where the app's own dispatcher is driven.
test('a listing whose entries is not an array is refused, not partly applied', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/x', parent: null, entries: 'not an array' }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(false);
  // `about` is what tells the app this belongs on the folder the user tapped
  // rather than on the session list — the server reports unrelated things
  // through the same event kind.
  expect(events).toContainEqual({
    kind: 'error', message: 'a listing could not be read: entries must be an array', about: 'listing',
  });
  conn.dispose();
});

test('a launch is pending until its own ack lands, and carries the new model id', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false);
  expect(events).toContainEqual({ kind: 'launch', nonce, state: 'pending' });

  // An ack for somebody else's launch resolves nothing.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: launchAckFrame({ nonce: 'someone-elses', result: 'started', model_id: 'mX' }),
  });
  expect(events.filter((e) => e.kind === 'launch').length).toBe(1);

  serverSend(feed, serverSession, {
    op: 'frame',
    frame: launchAckFrame({ nonce, result: 'started', model_id: 'm9' }),
  });
  expect(events).toContainEqual({
    kind: 'launch', nonce, state: 'acknowledged', result: 'started', modelId: 'm9',
  });
  conn.dispose();
});

test('a refused launch reports the server’s own reason', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/a/taken', false, 'claude-code', 'Resident', false);
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: launchAckFrame({ nonce, result: 'refused', reason: 'm3 is already running there' }),
  });
  expect(events).toContainEqual({
    kind: 'launch', nonce, state: 'acknowledged', result: 'refused',
    reason: 'm3 is already running there',
  });
  conn.dispose();
});

// A launch the server never answers must be reported as its own outcome. A
// spinner that never stops tells the user nothing about whether a resident is
// now running.
test('a launch that is never acknowledged becomes visibly unacknowledged', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false);
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({ kind: 'launch', nonce, state: 'unacknowledged' });
  expect(events.filter((e) => e.kind === 'launch' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

// Same guarantee as the stop_ack test above, for launch_ack: a `model_id`
// of the wrong type is rejected outright rather than passed through, even
// though the nonce matches a real pending launch.
test('a launch_ack whose model_id is not a string is ignored, and the launch is still pending', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false);

  serverSend(feed, serverSession, {
    op: 'frame',
    frame: launchAckFrame({ nonce, result: 'started', model_id: 42 }),
  });
  expect(events.filter((e) => e.kind === 'launch' && e.state === 'acknowledged').length).toBe(0);

  serverSend(feed, serverSession, {
    op: 'frame',
    frame: launchAckFrame({ nonce, result: 'started', model_id: 'm9' }),
  });
  expect(events).toContainEqual({
    kind: 'launch', nonce, state: 'acknowledged', result: 'started', modelId: 'm9',
  });
  conn.dispose();
});

function resumeAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 4, ts: 4,
    type: 'resume_ack', content_type: 'application/json', body,
  };
}

// The mode of a stop is signed for exactly this reason: a field outside the
// signature can be changed in transit. A resume starts a process with write
// authority over an existing directory, same as a launch, so it gets the
// same treatment.
test('a resume is signed, names the model, and carries the prompt inside the signature', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendResume('m1', 'carry on with the resolver');
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('resume');
  const body = frame.body as { payload: string; sig: string };
  expect(typeof body.sig).toBe('string');
  expect(JSON.parse(body.payload)).toEqual({
    action: 'resume', model_id: 'm1', prompt: 'carry on with the resolver', nonce,
    issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('a resume with nothing typed signs no prompt at all', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendResume('m1');
  const frame = lastSentFrame(sent, serverSession);
  const body = frame.body as { payload: string };
  expect(JSON.parse(body.payload)).toEqual({
    action: 'resume', model_id: 'm1', nonce, issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('a resume is pending until its own ack lands, and the outcome is reported', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendResume('m1');
  expect(events).toContainEqual({ kind: 'resume', modelId: 'm1', nonce, state: 'pending' });

  // An ack for somebody else's resume resolves nothing: the nonce is what
  // ties an answer to the request that asked for it.
  serverSend(feed, serverSession, {
    op: 'frame', frame: resumeAckFrame({ model_id: 'm1', nonce: 'someone-elses', result: 'resumed' }),
  });
  expect(events.filter((e) => e.kind === 'resume').length).toBe(1);

  serverSend(feed, serverSession, {
    op: 'frame', frame: resumeAckFrame({ model_id: 'm1', nonce, result: 'resumed' }),
  });
  expect(events).toContainEqual({
    kind: 'resume', modelId: 'm1', nonce, state: 'acknowledged', result: 'resumed',
  });
  conn.dispose();
});

// Same contract as sendLaunch's unacknowledged timeout: a resume the server
// never answers must be reported as its own outcome, not left as a spinner.
test('a resume that is never acknowledged is reported, not left pending forever', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendResume('m1');
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({ kind: 'resume', modelId: 'm1', nonce, state: 'unacknowledged' });
  expect(events.filter((e) => e.kind === 'resume' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

// The control plane's resume ack vocabulary: resumed | not-found |
// already-running | starting | handing-off | in-use | no-session |
// unreachable | failed. Every one of them must reach the app as its own
// event rather than being swallowed or folded into a generic one.
test('every resume outcome the control plane can send is reported rather than swallowed', () => {
  const outcomes = [
    'resumed', 'not-found', 'already-running', 'starting', 'handing-off', 'in-use', 'no-session',
    'unreachable', 'failed',
  ] as const;
  for (const result of outcomes) {
    const { conn, events, feed, serverSession } = pairedConn();
    const nonce = conn.sendResume('m1');
    serverSend(feed, serverSession, {
      op: 'frame', frame: resumeAckFrame({ model_id: 'm1', nonce, result }),
    });
    expect(events).toContainEqual({
      kind: 'resume', modelId: 'm1', nonce, state: 'acknowledged', result,
    });
    conn.dispose();
  }
});

// Same guarantee as the stop_ack test above, for resume_ack.
test('a resume_ack whose result is not a string is ignored, and the resume is still pending', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendResume('m1');

  serverSend(feed, serverSession, {
    op: 'frame', frame: resumeAckFrame({ model_id: 'm1', nonce, result: false }),
  });
  expect(events.filter((e) => e.kind === 'resume' && e.state === 'acknowledged').length).toBe(0);

  serverSend(feed, serverSession, {
    op: 'frame', frame: resumeAckFrame({ model_id: 'm1', nonce, result: 'resumed' }),
  });
  expect(events).toContainEqual({
    kind: 'resume', modelId: 'm1', nonce, state: 'acknowledged', result: 'resumed',
  });
  conn.dispose();
});

function forgetAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 5, ts: 5,
    type: 'forget_ack', content_type: 'application/json', body,
  };
}

// The action lives inside the signature for the same reason a stop's mode
// does: a field outside it can be changed by anything between here and the
// control plane, and a forget frees a session's storage — it must not be
// re-kindable into a stop or a launch in transit.
test('a forget signs the action inside the payload, so it cannot be re-kinded in transit', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendForget('m1');
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('forget');
  const body = frame.body as { payload: string; sig: string };
  expect(typeof body.sig).toBe('string');
  expect(JSON.parse(body.payload)).toEqual({
    action: 'forget', model_id: 'm1', nonce, issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('a forget is pending until its own ack lands, and the outcome is reported', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendForget('m1');
  expect(events).toContainEqual({ kind: 'forget', modelId: 'm1', nonce, state: 'pending' });

  // An ack for somebody else's forget resolves nothing: the nonce is what
  // ties an answer to the request that asked for it.
  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetAckFrame({ model_id: 'm1', nonce: 'someone-elses', result: 'forgotten' }),
  });
  expect(events.filter((e) => e.kind === 'forget').length).toBe(1);

  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetAckFrame({ model_id: 'm1', nonce, result: 'forgotten' }),
  });
  expect(events).toContainEqual({
    kind: 'forget', modelId: 'm1', nonce, state: 'acknowledged', result: 'forgotten',
  });
  const forgetEventAt = events.findIndex((e) => e.kind === 'forget' && e.nonce === nonce && e.state === 'acknowledged');
  const ackFrameAt = events.findIndex((e) => e.kind === 'frame' && e.frame.type === 'forget_ack'
    && (e.frame.body as { nonce?: string }).nonce === nonce);
  expect(forgetEventAt).toBeGreaterThanOrEqual(0);
  expect(ackFrameAt).toBeGreaterThan(forgetEventAt);
  conn.dispose();
});

// Same contract as sendStop's unacknowledged timeout: a forget that is never
// answered must not sit as a spinner over a session the user believes is
// already gone.
test('a forget that is never acknowledged becomes visibly unacknowledged', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendForget('m1');
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({ kind: 'forget', modelId: 'm1', nonce, state: 'unacknowledged' });
  expect(events.filter((e) => e.kind === 'forget' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

// The control plane's forget ack vocabulary: forgotten | not-found | running |
// starting | handing-off | in-use | unreachable | busy | failed. `busy` is
// the control plane answering rather than dropping the request when it has
// no free worker slot — it and every other word here must reach the app as
// their own event rather than being folded into a generic failure.
test('every forget outcome the control plane can send is reported rather than swallowed', () => {
  const outcomes = [
    'forgotten', 'not-found', 'running', 'starting', 'handing-off', 'in-use', 'unreachable', 'busy', 'failed',
  ] as const;
  for (const result of outcomes) {
    const { conn, events, feed, serverSession } = pairedConn();
    const nonce = conn.sendForget('m1');
    serverSend(feed, serverSession, {
      op: 'frame', frame: forgetAckFrame({ model_id: 'm1', nonce, result }),
    });
    expect(events).toContainEqual({
      kind: 'forget', modelId: 'm1', nonce, state: 'acknowledged', result,
    });
    conn.dispose();
  }
});

// Same guarantee as the stop_ack test above, for forget_ack.
test('a forget_ack whose model_id is not a string is ignored, and the forget is still pending', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendForget('m1');

  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetAckFrame({ model_id: 7, nonce, result: 'forgotten' }),
  });
  expect(events.filter((e) => e.kind === 'forget' && e.state === 'acknowledged').length).toBe(0);

  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetAckFrame({ model_id: 'm1', nonce, result: 'forgotten' }),
  });
  expect(events).toContainEqual({
    kind: 'forget', modelId: 'm1', nonce, state: 'acknowledged', result: 'forgotten',
  });
  conn.dispose();
});

function forgetManyAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 5, ts: 5,
    type: 'forget_many_ack', content_type: 'application/json', body,
  };
}

test('bulk forget signs one deduplicated, ordered, bounded list with one nonce and issuance time', () => {
  const { conn, sent, serverSession } = pairedConn();
  const requested = [...Array.from({ length: 64 }, (_, i) => `m-${i}`), 'm-0'];
  const nonce = (conn as unknown as { sendForgetMany(ids: string[]): string }).sendForgetMany(requested);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('forget_many');
  const body = frame.body as { payload: string; sig: string };
  expect(typeof body.sig).toBe('string');
  const payload = JSON.parse(body.payload) as { action: string; model_ids: string[]; nonce: string; issued_at: number };
  expect(payload).toEqual({
    action: 'forget_many', model_ids: Array.from({ length: 64 }, (_, i) => `m-${i}`),
    nonce, issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('more_than_max_forget_many_goes_in_several_batches', () => {
  const { conn, sent, events, feed, serverSession } = pairedConn();
  const ids = Array.from({ length: MAX_IDS_PER_REQUEST * 2 + 1 }, (_, i) => `m-${i}`);
  const nonce = conn.sendForgetMany(ids);
  expect(events.filter((event) => event.kind === 'forget-many')).toEqual([
    { kind: 'forget-many', modelIds: ids, nonce, state: 'pending' },
  ]);
  const payloadOf = (frame: Frame) => JSON.parse((frame.body as { payload: string }).payload) as {
    model_ids: string[]; nonce: string;
  };
  const batches: string[][] = [];
  let wireNonce = nonce;
  let sentBefore = sent.length - 1;
  for (let index = 0; index < 3; index += 1) {
    // Exactly one request is out at a time: one more message per answer.
    expect(sent.length).toBe(sentBefore + 1);
    sentBefore = sent.length;
    const frame = lastSentFrame(sent, serverSession);
    expect(frame.type).toBe('forget_many');
    const payload = payloadOf(frame);
    if (index === 0) expect(payload.nonce).toBe(nonce);
    else expect(payload.nonce).not.toBe(wireNonce);
    wireNonce = payload.nonce;
    batches.push(payload.model_ids);
    expect(events.filter((event) => event.kind === 'forget-many' && event.state !== 'pending')).toEqual([]);
    serverSend(feed, serverSession, {
      op: 'frame', frame: forgetManyAckFrame({
        nonce: wireNonce, results: payload.model_ids.map((model_id) => ({ model_id, result: 'forgotten' })),
      }),
    });
  }
  expect(batches.map((batch) => batch.length)).toEqual([MAX_IDS_PER_REQUEST, MAX_IDS_PER_REQUEST, 1]);
  expect(batches.flat()).toEqual(ids);
  const settled = events.filter((event) => event.kind === 'forget-many' && event.state !== 'pending');
  expect(settled).toEqual([{
    kind: 'forget-many', modelIds: ids, nonce, state: 'acknowledged',
    results: ids.map((model_id) => ({ model_id, result: 'forgotten' })),
  }]);
  conn.dispose();
});

test('header_and_landing_batches_do_not_interleave', () => {
  const { conn, sent, events, feed, serverSession } = pairedConn();
  const landing = Array.from({ length: MAX_IDS_PER_REQUEST + 1 }, (_, i) => `landing-${i}`);
  const header = ['header-child', 'header-root'];
  conn.sendForgetMany(landing);
  conn.sendForgetMany(header);
  const payloadOf = (frame: Frame) => JSON.parse((frame.body as { payload: string }).payload) as {
    model_ids: string[]; nonce: string;
  };
  const first = payloadOf(lastSentFrame(sent, serverSession));
  expect(first.model_ids).toEqual(landing.slice(0, MAX_IDS_PER_REQUEST));
  serverSend(feed, serverSession, { op: 'frame', frame: forgetManyAckFrame({
    nonce: first.nonce, results: first.model_ids.map((model_id) => ({ model_id, result: 'forgotten' })),
  }) });
  const second = payloadOf(lastSentFrame(sent, serverSession));
  expect(second.model_ids).toEqual(landing.slice(MAX_IDS_PER_REQUEST));
  expect(second.model_ids).not.toContain('header-root');
  serverSend(feed, serverSession, { op: 'frame', frame: forgetManyAckFrame({
    nonce: second.nonce, results: second.model_ids.map((model_id) => ({ model_id, result: 'forgotten' })),
  }) });
  const third = payloadOf(lastSentFrame(sent, serverSession));
  expect(third.model_ids).toEqual(header);
  expect(events.filter((event) => event.kind === 'forget-many' && event.state === 'pending')).toHaveLength(2);
  conn.dispose();
});

test('a batch that goes unanswered settles the whole removal as unanswered and sends no more', () => {
  vi.useFakeTimers();
  const { conn, sent, events, feed, serverSession } = pairedConn();
  const ids = Array.from({ length: MAX_IDS_PER_REQUEST + 1 }, (_, i) => `m-${i}`);
  const nonce = conn.sendForgetMany(ids);
  lastSentFrame(sent, serverSession);
  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetManyAckFrame({
      nonce, results: ids.slice(0, MAX_IDS_PER_REQUEST).map((model_id) => ({ model_id, result: 'forgotten' })),
    }),
  });
  const second = lastSentFrame(sent, serverSession);
  const secondNonce = (JSON.parse((second.body as { payload: string }).payload) as { nonce: string }).nonce;
  const before = sent.length;
  vi.advanceTimersByTime(60_000);
  expect(events.filter((event) => event.kind === 'forget-many' && event.state !== 'pending')).toEqual([
    { kind: 'forget-many', modelIds: ids, nonce, state: 'unacknowledged' },
  ]);
  expect(sent).toHaveLength(before);
  // A late answer to the silent batch settles nothing.
  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetManyAckFrame({ nonce: secondNonce, results: [{ model_id: ids.at(-1)!, result: 'forgotten' }] }),
  });
  expect(events.filter((event) => event.kind === 'forget-many' && event.state === 'acknowledged')).toEqual([]);
  conn.dispose();
  vi.useRealTimers();
});

test('bulk forget correlates nonce and only emits ordered first results for requested ids', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = (conn as unknown as { sendForgetMany(ids: string[]): string }).sendForgetMany(['a', 'b']);
  expect(events).toContainEqual({
    kind: 'forget-many', modelIds: ['a', 'b'], nonce, state: 'pending',
  });

  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetManyAckFrame({ nonce: 'foreign', results: [
      { model_id: 'a', result: 'forgotten' },
    ] }),
  });
  expect(events.filter((event) => event.kind === 'forget-many' && event.state === 'acknowledged')).toHaveLength(0);

  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetManyAckFrame({ nonce, results: [
      { model_id: 'b', result: 'running' },
      { model_id: 'foreign', result: 'forgotten' },
      { model_id: 'b', result: 'forgotten' },
      { model_id: 'a', result: 'forgotten' },
    ] }),
  });
  expect(events).toContainEqual({
    kind: 'forget-many', modelIds: ['a', 'b'], nonce, state: 'acknowledged',
    results: [
      { model_id: 'b', result: 'running' },
      { model_id: 'a', result: 'forgotten' },
    ],
  });
  conn.dispose();
});

test('bulk forget timeout is unacknowledged, and a repeated ack cannot settle it later', () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = (conn as unknown as { sendForgetMany(ids: string[]): string }).sendForgetMany(['a']);
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({
    kind: 'forget-many', modelIds: ['a'], nonce, state: 'unacknowledged',
  });
  serverSend(feed, serverSession, {
    op: 'frame', frame: forgetManyAckFrame({ nonce, results: [{ model_id: 'a', result: 'forgotten' }] }),
  });
  expect(events.filter((event) => event.kind === 'forget-many' && event.state === 'acknowledged')).toHaveLength(0);
  conn.dispose();
  vi.useRealTimers();
});

function cancelNativeAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 5, ts: 5,
    type: 'cancel_native_ack', content_type: 'application/json', body,
  };
}

test('native cancellation signs the current generation and refuses a duplicate pending request', () => {
  const { conn, sent, events, serverSession } = pairedConn();
  const nonce = conn.sendCancelNative('native-1', 7);
  expect(nonce).toEqual(expect.any(String));
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('cancel_native');
  expect(frame.model_id).toBe('native-1');
  expect(JSON.parse((frame.body as { payload: string }).payload)).toEqual({
    action: 'cancel_native', model_id: 'native-1', native_generation: 7,
    nonce, issued_at: expect.any(Number),
  });
  expect(conn.sendCancelNative('native-1', 7)).toBeNull();
  expect(events).toContainEqual({
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 7,
    nonce, state: 'pending',
  });
  conn.dispose();
});

test('a pending cancellation for an old generation does not suppress the current activation', () => {
  const { conn, sent, events, feed, serverSession } = pairedConn();
  const oldNonce = conn.sendCancelNative('native-1', 7);
  const currentNonce = conn.sendCancelNative('native-1', 8);

  expect(currentNonce).not.toBeNull();
  expect(currentNonce).not.toBe(oldNonce);
  expect(sent).toHaveLength(2);
  expect(conn.sendCancelNative('native-1', 8)).toBeNull();

  serverSend(feed, serverSession, { op: 'frame', frame: cancelNativeAckFrame({
    nonce: oldNonce, model_id: 'native-1', native_generation: 7, result: 'cancelled',
  }) });
  expect(events).toContainEqual({
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 7,
    nonce: oldNonce, state: 'acknowledged', result: 'cancelled',
  });
  expect(conn.sendCancelNative('native-1', 8)).toBeNull();
  conn.dispose();
});

test('native cancellation ack must match its nonce, model, and generation', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendCancelNative('native-1', 7);
  const sendAck = (model_id: unknown, native_generation: unknown, ackNonce: string) => serverSend(feed, serverSession, {
    op: 'frame', frame: cancelNativeAckFrame({
      nonce: ackNonce, model_id, native_generation, result: 'cancelled',
    }),
  });
  sendAck('native-1', 8, nonce!);
  sendAck('native-2', 7, nonce!);
  sendAck('native-1', 7, 'foreign');
  expect(events.filter((event) => event.kind === 'native-cancel' && event.state === 'acknowledged')).toEqual([]);

  sendAck('native-1', 7, nonce!);
  expect(events).toContainEqual({
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 7,
    nonce, state: 'acknowledged', result: 'cancelled',
  });
  conn.dispose();
});

test('an unanswered native cancellation becomes unacknowledged', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendCancelNative('native-1', 7);
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({
    kind: 'native-cancel', modelId: 'native-1', nativeGeneration: 7,
    nonce, state: 'unacknowledged',
  });
  conn.dispose();
  vi.useRealTimers();
});

// The bell's write. Unsigned like chat — it is self-affecting, and tunneld
// takes the device from the Noise session rather than from this body — and
// carrying no nonce, because the answer is the `notify_state` the server sends
// back rather than an ack to correlate.
test('sendNotify names the session and what it is being set to, unsigned', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendNotify('tunel-2f3a', true);
  const on = lastSentFrame(sent, serverSession);
  expect(on.channel).toBe('control');
  expect(on.type).toBe('notify');
  expect(on.model_id).toBe('tunel-2f3a');
  expect(on.body).toEqual({ model_id: 'tunel-2f3a', on: true });
  expect(JSON.stringify(on.body)).not.toContain('sig');

  // Off is the same frame with the flag turned over — not a second kind, and
  // not an omission the server would have to read as false.
  conn.sendNotify('tunel-2f3a', false);
  expect(lastSentFrame(sent, serverSession).body).toEqual({ model_id: 'tunel-2f3a', on: false });
  conn.dispose();
});

// Nothing is tracked for it: a bell is not a request with an outcome, it is a
// write whose result arrives as state. A pending map here would be a spinner
// with nothing to clear it.
test('sendNotify raises no pending request of its own', () => {
  const { conn, events } = pairedConn();
  conn.sendNotify('tunel-2f3a', true);
  expect(events.filter((e) => e.kind !== 'status')).toEqual([]);
  conn.dispose();
});

function approvalAckFrame(body: unknown): Frame {
  return {
    v: 1, channel: 'control', seq: 6, ts: 6,
    type: 'approval_ack', content_type: 'application/json', body,
  };
}

// The action lives inside the signature, and the control plane reads it from
// there: a payload signed for a stop cannot be re-kinded into an answer that
// lets a tool call run. The decision itself is inside it for the same reason
// — nothing between here and the resident can turn a decline into an allow.
test('a decision signs the action, the request and the decision inside the payload', () => {
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'decline' });
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.type).toBe('approval_response');
  expect(frame.model_id).toBe('m1');
  const body = frame.body as { payload: string; sig: string };
  expect(typeof body.sig).toBe('string');
  expect(JSON.parse(body.payload)).toEqual({
    action: 'approval_response', model_id: 'm1', request_id: 'r1', decision: 'decline', nonce,
    issued_at: expect.any(Number),
  });
  conn.dispose();
});

test('a write-grant answer signs its subtype and correlates the ack to that request', () => {
  const { conn, sent, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'grant-r1', { decision: 'decline' }, 'write_grant');
  const frame = lastSentFrame(sent, serverSession);
  const body = frame.body as { payload: string };
  expect(JSON.parse(body.payload)).toEqual({
    action: 'approval_response', model_id: 'm1', request_id: 'grant-r1',
    decision: 'decline', target_kind: 'write_grant', nonce, issued_at: expect.any(Number),
  });
  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'grant-r1', nonce, result: 'declined' }),
  });
  expect(events).toContainEqual({
    kind: 'approval', modelId: 'm1', requestId: 'grant-r1', nonce,
    state: 'acknowledged', result: 'declined',
  });
  conn.dispose();
});

// The control plane forwards a suggestion only if it equals one the harness
// itself offered, byte for byte, so anything reshaped on the way out becomes
// an allow carrying no rule at all.
test('a suggestion goes out exactly as the harness offered it', () => {
  const { conn, sent, serverSession } = pairedConn();
  const offer = { type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] };
  conn.sendApproval('m1', 'r1', { decision: 'allow', suggestion: offer });
  const body = lastSentFrame(sent, serverSession).body as { payload: string };
  expect((JSON.parse(body.payload) as { suggestion: unknown }).suggestion).toEqual(offer);
  conn.dispose();
});

// Absent rather than empty: the control plane reads an `answer` whose reply is
// blank as a decline, and ignores `reply` on the other two decisions. A field
// sent as '' on every decision would be indistinguishable from one meant.
test('a decision carries only the fields that decision uses', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendApproval('m1', 'r1', { decision: 'answer', reply: 'Spaces' });
  const answer = JSON.parse((lastSentFrame(sent, serverSession).body as { payload: string }).payload);
  expect(answer).toEqual(expect.objectContaining({ decision: 'answer', reply: 'Spaces' }));
  expect('suggestion' in (answer as object)).toBe(false);

  conn.sendApproval('m1', 'r1', { decision: 'allow' });
  const allow = JSON.parse((lastSentFrame(sent, serverSession).body as { payload: string }).payload);
  expect('reply' in (allow as object)).toBe(false);
  expect('suggestion' in (allow as object)).toBe(false);
  conn.dispose();
});

test('a decision is pending until its own ack lands, and the outcome is reported', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });
  expect(events).toContainEqual({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'pending',
  });

  // An ack for somebody else's decision resolves nothing — including another
  // phone's answer to this very request, which must not take the buttons off
  // a card whose own decision is still out on the wire.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: approvalAckFrame({ model_id: 'm1', request_id: 'r1', nonce: 'someone-elses', result: 'resolved' }),
  });
  expect(events.filter((e) => e.kind === 'approval').length).toBe(1);

  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'r1', nonce, result: 'resolved' }),
  });
  expect(events).toContainEqual({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'acknowledged', result: 'resolved',
  });
  conn.dispose();
});

// A phone can be holding several cards for one session at once, so an ack
// naming a different request than the one this nonce answered is not an answer
// to anything this device asked.
test('an ack that names a different request than the decision it answers is ignored', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });
  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'r2', nonce, result: 'resolved' }),
  });
  expect(events.filter((e) => e.kind === 'approval' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
});

// The five words the control plane can answer with. Two of them are failures
// that mean opposite things — `stale` is "nothing left to answer", while
// `undelivered` and `busy` mean the same tap will work again — so none of them
// may be folded into a generic failure on the way to the card.
test('every approval outcome the control plane can send is reported rather than swallowed', () => {
  const outcomes = ['resolved', 'stale', 'undelivered', 'busy', 'invalid'] as const;
  for (const result of outcomes) {
    const { conn, events, feed, serverSession } = pairedConn();
    const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });
    serverSend(feed, serverSession, {
      op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'r1', nonce, result }),
    });
    expect(events).toContainEqual({
      kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'acknowledged', result,
    });
    conn.dispose();
  }
});

// A payload signed for another action is answered with nothing at all, so a
// decision with no ack is not a hypothetical: without a deadline the card
// would sit with its buttons disabled forever, having sent nothing anyone
// will ever answer.
test('a decision that is never acknowledged becomes visibly unacknowledged', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });
  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'unacknowledged',
  });
  expect(events.filter((e) => e.kind === 'approval' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

// Same guarantee as the other acks: a body the app cannot read is ignored
// rather than half-applied, and the decision stays pending until a readable
// one arrives.
test('an approval ack missing the request it answers is ignored, and the decision is still pending', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });

  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', nonce, result: 'resolved' }),
  });
  expect(events.filter((e) => e.kind === 'approval' && e.state === 'acknowledged').length).toBe(0);

  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'r1', nonce, result: 'resolved' }),
  });
  expect(events).toContainEqual({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'acknowledged', result: 'resolved',
  });
  conn.dispose();
});

// Opening a session asks for the end of the conversation, not the whole of it.
// A trace that had run overnight replayed every record it held, visibly, one
// after another — eleven megabytes on one channel. What is left behind is not
// dropped: the server answers with a stated gap, which this app already draws
// as something to tap.
test('opening a session asks for the last hundred records, not the whole channel', () => {
  // Real paired Session pair, the same setup the tests above use.
  const clientKeys = generateDeviceKeys();
  const serverNoisePriv = x25519.utils.randomSecretKey();
  const clientHs = new XXInitiator(clientKeys.noisePriv);
  const serverHs = new XXResponder(serverNoisePriv);
  const m1 = clientHs.writeMsg1();
  serverHs.readMsg1(m1);
  const m2 = serverHs.writeMsg2();
  clientHs.readMsg2(m2);
  const m3 = clientHs.writeMsg3();
  serverHs.readMsg3(m3);
  const clientSession = clientHs.intoSession();
  const serverSession = serverHs.intoSession();

  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys: clientKeys, cache: new TraceCache(8), connect: () => t });
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientSession;
  anyConn.transport = t;

  conn.subscribe('trace/m1', 'from-zero');
  const opened = JSON.parse(new TextDecoder().decode(
    serverSession.decrypt(sent[sent.length - 1] as Uint8Array),
  )) as { op: string; channel: string; after_seq: number; tail: number };
  expect(opened).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100 });

  // The control channel is not a conversation and is subscribed live; a tail
  // on it would mean nothing, and asking for one would be asking the server to
  // walk a log that grows by thousands of heartbeats a day.
  conn.subscribe('control', 'live');
  const live = JSON.parse(new TextDecoder().decode(
    serverSession.decrypt(sent[sent.length - 1] as Uint8Array),
  )) as { tail: number };
  expect(live.tail).toBe(0);
});

// ---------------------------------------------------------------------------
// The version handshake, and the refusal an out-of-date app is answered with.
//
// One number decides whether the server will talk to this app at all. There is
// no grace period: the operator agreed to pay a force-close once, at a deploy
// that is being watched, rather than find out the mechanism does not work at
// the first moment it is genuinely needed.

/** The sentence the server composes for an app it will not talk to. Written
 *  out here rather than imported, because no part of it is this side's to
 *  compose: the client does not know the server's version and does not know it
 *  is old. This is the shape the tests below expect to survive the wire. */
const REFUSAL = 'This app is out of date and the server will not talk to it. '
  + 'Force-close it and open it again to get the current version. '
  + 'server v3 · this app v2';

test('the pairing greeting names the schema this app speaks', () => {
  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  const bundle: PairingBundle = {
    token: 'tok', server_pub_hex: '00'.repeat(32), ca_fingerprint: 'fp',
    ws_url: 'wss://example.invalid', wg_endpoint: 'wg.example.invalid:51820',
    wg_subnet_base: '10.66.0.0/24',
  };
  // Never resolves — nothing answers it. The greeting is sent synchronously,
  // before the handshake suspends, which is the whole point: the version is
  // stated before a token is offered or a key is exchanged.
  void conn.pair(bundle).catch(() => {});
  expect(JSON.parse(sent[0] as string)).toEqual({ op: 'pair', v: PROTO_V });
  conn.dispose();
});

test('the resume greeting names the schema this app speaks', () => {
  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  void conn.resume({ serverPubHex: '00'.repeat(32), deviceId: 'dd', wsUrl: 'wss://h/ws' }).catch(() => {});
  expect(JSON.parse(sent[0] as string)).toEqual({ op: 'resume', v: PROTO_V });
  conn.dispose();
});

test('every frame this app sends carries the schema version, not a literal', () => {
  // Eight senders, and each one used to write `v: 1` by hand against a
  // constant that said the same thing in another file. That is the duplication
  // this round exists to delete, and a sender that keeps its own copy sends
  // the old number the day the constant moves.
  const { conn, sent, serverSession } = pairedConn();
  conn.sendBrowse('/w');
  conn.sendLaunch('/w', true, 'claude-code', 'Resident', false);
  conn.sendResume('m1');
  conn.sendStop('m1');
  conn.sendForget('m1');
  conn.sendApproval('m1', 'r1', { decision: 'deny' } as never);
  conn.sendNotify('m1', true);
  conn.sendChat('m1', 'hi');

  const frames = sent
    .map((b) => JSON.parse(new TextDecoder().decode(serverSession.decrypt(b as Uint8Array))) as
      { op: string; frame?: Frame })
    .filter((m) => m.op === 'send_frame')
    .map((m) => m.frame!);
  expect(frames.length).toBe(8);
  for (const f of frames) expect([f.type, f.v]).toEqual([f.type, PROTO_V]);
  conn.dispose();
});

test('native chat carries its selected generation while independent chat keeps the legacy body', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendChat('native-1', 'native words', 7);
  conn.sendChat('independent-1', 'independent words');
  const frames = sent
    .map((b) => JSON.parse(new TextDecoder().decode(serverSession.decrypt(b as Uint8Array))) as
      { op: string; frame?: Frame })
    .filter((message) => message.op === 'send_frame')
    .map((message) => message.frame!);

  expect(frames[0]?.body).toMatchObject({ text: 'native words', native_generation: 7 });
  expect(frames[1]?.body).toMatchObject({ text: 'independent words' });
  expect(frames[1]?.body).not.toHaveProperty('native_generation');
  conn.dispose();
});

test('a refused pairing reaches the pairing screen as the server wrote it', () => {
  // The one path where the sentence already reaches a screen verbatim: `pair`
  // rejects with the server's message and the pairing view prints it. A phone
  // pairing fresh from a stale cached bundle is a real state, so the version
  // gates pairing too, and this is what that operator reads.
  const serverStaticPriv = x25519.utils.randomSecretKey();
  const responder = new XXResponder(serverStaticPriv);
  const { t, sent, feed } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  const bundle: PairingBundle = {
    token: 'tok', server_pub_hex: hex(x25519.getPublicKey(serverStaticPriv)), ca_fingerprint: 'fp',
    ws_url: 'wss://example.invalid', wg_endpoint: 'wg.example.invalid:51820',
    wg_subnet_base: '10.66.0.0/24',
  };
  const p = conn.pair(bundle);
  responder.readMsg1(sent[1] as Uint8Array);
  feed(responder.writeMsg2());
  responder.readMsg3(sent[2] as Uint8Array);
  const serverSession = responder.intoSession();
  feed(serverSession.encrypt(textEnc.encode(JSON.stringify({ op: 'error', message: REFUSAL }))));
  return expect(p).rejects.toThrow(REFUSAL);
});

test('a refusal on a live link reaches the app naming both versions', () => {
  // The resume path. `error` is the op it rides because it is the only one an
  // app too old to know about a new op still renders — this asserts the
  // sentence arrives whole, both numbers included, rather than being
  // summarised or replaced on the way.
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'error', message: REFUSAL });
  expect(events).toContainEqual({ kind: 'error', message: REFUSAL });
  const shown = events.find((e) => e.kind === 'error')!;
  expect(shown.message).toContain('server v3');
  expect(shown.message).toContain('this app v2');
  conn.dispose();
});

// ---------------------------------------------------------------------------
// The deploy overlay's wiring: the `update` channel's own backlog subscribe,
// enrolling a deploy-signing key, approving a staged build, and the
// `deploy_fingerprint` direct-answer path a ceremony's ack rides.

function deployCardFrame(seq: number, body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq, ts: seq, type: 'deploy_card', content_type: 'application/json', body };
}

const CARD_BODY = {
  request_id: 'req-1', bundle_sha256: 'b'.repeat(64), short_hash: 'b1c2', serial: 4,
  targets: [], staged_at: 1, expires_at: 2, provenance: 'ci',
};

/** An answer to a `deploy_enroll`, as the updater sends one: `update`, `seq:
 *  0` — never `control`, unlike a read's answer, because the whole ceremony
 *  lives on `update` alongside `deploy_card`/`deploy_result`. */
function fingerprintAnswer(body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq: 0, ts: 3, type: 'deploy_fingerprint', content_type: 'application/json', body };
}

// Property: `Conn.subscribe`'s `'backlog'` mode asks for `after_seq: 0, tail:
// 0` — the one shape `session.rs` answers from `tunneld`'s ring rather than
// `tunel-cp`'s trace store, which the `update` channel has never reached.
// Mutation: subscribe `update` with `'from-zero'` instead of a real `'backlog'`
// mode — the assertion below sees `tail: 100` and fails, which is the exact
// wrong-daemon routing this mode exists to prevent: a card staged while the
// app is closed would be asked for from a store that has never heard of it,
// and the from-bed scenario would deliver nothing.
test('subscribing "update" with backlog asks for after_seq 0, tail 0', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.subscribe('update', 'backlog');
  const opened = JSON.parse(new TextDecoder().decode(
    serverSession.decrypt(sent[sent.length - 1] as Uint8Array),
  )) as { op: string; channel: string; after_seq: number; tail: number };
  expect(opened).toEqual({ op: 'subscribe', channel: 'update', after_seq: 0, tail: 0 });
  conn.dispose();
});

test('sendDeployEnroll signs the action and the public key with the enrolment key', () => {
  const { conn, sent, serverSession } = pairedConn();
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const signPub = (conn as any).keys.signPub as Uint8Array;
  const nonce = conn.sendDeployEnroll('ab'.repeat(32));
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('update');
  expect(frame.type).toBe('deploy_enroll');
  const body = frame.body as { payload: string; sig: string };
  expect(ed25519.verify(fromB64(body.sig), textEnc.encode(body.payload), signPub)).toBe(true);
  expect(JSON.parse(body.payload)).toEqual({
    action: 'deploy_enroll', deploy_pub: 'ab'.repeat(32), nonce, issued_at: expect.any(Number),
  });
  conn.dispose();
});

// Property: `sendDeployResponse` produces an outer envelope that verifies
// against this device's ordinary enrolment key, and — nested inside it — an
// inner `deploy_sig` that verifies against the *deploy* key over exactly
// `deployInnerString(request_id, bundle_sha256, serial)`, never over the
// envelope's own JSON. `bundle_sha256`/`serial` come from the `deploy_card`
// frame this test feeds first, never from an argument.
// Mutations, each checked by running it and watching the corresponding
// assertion fail: (1) sign the outer envelope with the deploy key instead of
// `this.keys` — the outer `ed25519.verify` against `signPub` fails; (2) sign
// the inner commitment over `JSON.stringify(payload)` instead of
// `deployInnerString(...)` — the inner `ed25519.verify` fails because the
// bytes it covers differ from what the test (and the real updater) reconstruct.
test('sendDeployResponse signs the outer envelope with the enrolment key and the inner commitment with the deploy key', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const signPub = (conn as any).keys.signPub as Uint8Array;
  const deployKeys = generateDeployKey();
  await saveDeployKey(await wrapDeployKey(deployKeys.signPriv, '13579'));

  serverSend(feed, serverSession, { op: 'frame', frame: deployCardFrame(9, CARD_BODY) });

  const nonce = await conn.sendDeployResponse('req-1', '13579');
  expect(typeof nonce).toBe('string');

  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('update');
  expect(frame.type).toBe('deploy_response');
  const body = frame.body as { payload: string; sig: string };
  expect(ed25519.verify(fromB64(body.sig), textEnc.encode(body.payload), signPub)).toBe(true);

  const payload = JSON.parse(body.payload) as {
    action: string; request_id: string; bundle_sha256: string; serial: number; deploy_sig: string; nonce: string;
  };
  expect(payload).toEqual({
    action: 'deploy', request_id: 'req-1', bundle_sha256: CARD_BODY.bundle_sha256, serial: CARD_BODY.serial,
    deploy_sig: expect.any(String), nonce, issued_at: expect.any(Number),
  });

  const inner = deployInnerString('req-1', CARD_BODY.bundle_sha256, CARD_BODY.serial);
  expect(ed25519.verify(fromB64(payload.deploy_sig), textEnc.encode(inner), deployKeys.signPub)).toBe(true);
  conn.dispose();
}, 20_000);

test('sendDeployResponse sends nothing when no build has ever been staged to this device', async () => {
  const { conn, sent } = pairedConn();
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '1111'));
  const nonce = await conn.sendDeployResponse('req-1', '1111');
  expect(nonce).toBeNull();
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

// Property: an approval names the card it answers, and a request that is not
// the one currently held — already superseded by a newer staging attempt —
// produces no frame at all, rather than signing over the *previous* card's
// hash under the new request's id.
test('sendDeployResponse refuses a request that is not the card currently held', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '1111'));
  serverSend(feed, serverSession, { op: 'frame', frame: deployCardFrame(1, CARD_BODY) });
  const nonce = await conn.sendDeployResponse('some-other-request', '1111');
  expect(nonce).toBeNull();
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

test('sendDeployResponse returns null on a wrong PIN, and nothing reaches the wire', async () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, 'right-pin'));
  serverSend(feed, serverSession, { op: 'frame', frame: deployCardFrame(1, CARD_BODY) });
  const nonce = await conn.sendDeployResponse('req-1', 'wrong-pin');
  expect(nonce).toBeNull();
  expect(sent).toHaveLength(0);
  conn.dispose();
}, 20_000);

// Property: a `deploy_fingerprint` is a `Direct`/`seq: 0` answer, exactly the
// shape a read's answer takes (`conn-reads.test.ts`), and is handled the same
// way — above the rejoin, the gap check and the cache. Mutation: remove the
// `noteFingerprintAnswer` interception (or move it below `this.rejoin`) — the
// frame then reaches `cache.gapBefore`, which reads "same seq as last time"
// as a repeat rather than a second, distinct answer, and — worse — every
// later live frame on `update` compares against a cache position this
// digression never actually advanced. This test only pins the visible half of
// that: no gap event and no cache entry for a frame that was never stored.
test('a deploy_fingerprint is consumed above gap detection — no gap, no cache entry', () => {
  const { conn, cache, events, sent, feed, serverSession } = pairedConn();
  conn.subscribe('update', 'backlog');
  const nonce = conn.sendDeployEnroll('aa'.repeat(32));
  serverSend(feed, serverSession, { op: 'frame', frame: fingerprintAnswer({ fingerprint: 'ab12cd34', nonce }) });

  expect(events).toContainEqual({ kind: 'deploy-fingerprint', fingerprint: 'ab12cd34', nonce });
  expect(cache.frames('update')).toEqual([]);
  expect(events.some((e) => e.kind === 'gap')).toBe(false);
  const reader = clientReader(sent, serverSession);
  expect(reader.rangeRequests()).toEqual([]);
  conn.dispose();
});

// Adversarial: the case the cache would swallow. Both answers ride `seq: 0`
// on `update` — indistinguishable from each other by sequence alone — and a
// cache that dedups a channel by sequence number would treat the second as a
// repeat of the first and drop it before this app ever saw it. Two separate
// enroll attempts, each answered before the next is sent (the pending map
// supersedes, so both cannot be outstanding at once).
test('a second deploy_fingerprint at the same seq: 0 is not swallowed as a repeat of the first', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce1 = conn.sendDeployEnroll('11'.repeat(32));
  serverSend(feed, serverSession, { op: 'frame', frame: fingerprintAnswer({ fingerprint: 'aaaaaaaa', nonce: nonce1 }) });
  const nonce2 = conn.sendDeployEnroll('22'.repeat(32));
  serverSend(feed, serverSession, { op: 'frame', frame: fingerprintAnswer({ fingerprint: 'bbbbbbbb', nonce: nonce2 }) });

  const seen = events.filter((e) => e.kind === 'deploy-fingerprint');
  expect(seen).toEqual([
    { kind: 'deploy-fingerprint', fingerprint: 'aaaaaaaa', nonce: nonce1 },
    { kind: 'deploy-fingerprint', fingerprint: 'bbbbbbbb', nonce: nonce2 },
  ]);
  conn.dispose();
});

// Adversarial: HARD REQUIREMENT — the interception is channel-scoped as well
// as kind-scoped. `tunneld`'s own fence keeps the forgeable control-plane
// link from naming the `update` channel, but that fence is server-side and
// this app must not assume it: a `Direct { channel: "control", type:
// "deploy_fingerprint" }` must not be treated as a real ceremony answer just
// because the kind matches.
// Mutation: drop the `frame.channel !== 'update'` half of
// `noteFingerprintAnswer`'s guard, matching on `type` alone — this test then
// finds a `deploy-fingerprint` event and fails.
test('a deploy_fingerprint on a channel other than "update" is not treated as one', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendDeployEnroll('cc'.repeat(32));
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: {
      v: PROTO_V, channel: 'control', seq: 0, ts: 3, type: 'deploy_fingerprint',
      content_type: 'application/json', body: { fingerprint: 'ffffffff', nonce },
    },
  });
  expect(events.some((e) => e.kind === 'deploy-fingerprint')).toBe(false);
  conn.dispose();
});

// Adversarial: a fingerprint answering no enroll this device is still waiting
// on — either it never sent one, or a later enroll already superseded it —
// is swallowed rather than shown against whichever ceremony screen happens to
// be open.
test('a deploy_fingerprint answering no outstanding enroll is swallowed', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  conn.subscribe('update', 'backlog');
  serverSend(feed, serverSession, { op: 'frame', frame: fingerprintAnswer({ fingerprint: 'ab12cd34', nonce: 'nobody-asked' }) });
  expect(events.some((e) => e.kind === 'deploy-fingerprint')).toBe(false);
  conn.dispose();
});

// A reconnect after a deploy reaches a *restarted* `tunneld`, whose ring
// numbers the `update` channel from 1 again. Resuming from the old high-water
// mark would ask for everything after seq 7 from a ring that holds seq 1 —
// the updater's "awaiting" state among it — and get nothing, so a device open
// through the restart would never confirm the new build. So `update` is asked
// for from 0 on every reconnect and its cache emptied first; `control` still
// lands at "now", and a conversation still resumes from its own cursor.
//
// Mutation: drop the `update` special case in `resubscribeAll` — the
// subscribe asks `after_seq: 7` and the first assertion fails. Mutation: keep
// the subscribe but skip the cache reset — the seq-1 frame the new ring sends
// is dropped by the cache as a repeat of the old seq-1 card, and the last
// assertion fails.
test('a reconnect asks for "update" from 0 and empties its cache, leaving control and trace alone', async () => {
  vi.useFakeTimers();
  const serverNoisePriv = x25519.utils.randomSecretKey();
  const serverPubHex = hex(x25519.getPublicKey(serverNoisePriv));
  const clientKeys = generateDeviceKeys();
  const transports: ReturnType<typeof fakeTransport>[] = [];
  const connect = (): Transport => { const ft = fakeTransport(); transports.push(ft); return ft.t; };
  const cache = new TraceCache(64);
  const conn = new Conn({ keys: clientKeys, cache, connect });
  const state: PairedState = { serverPubHex, deviceId: 'dd', wsUrl: 'wss://h/ws' };

  const p1 = conn.resume(state);
  const responder1 = new IKResponder(serverNoisePriv);
  {
    const m1 = transports[0]!.sent[1] as Uint8Array;
    responder1.readMsg1(m1);
    transports[0]!.feed(responder1.writeMsg2());
  }
  await p1;
  const serverSession1 = responder1.intoSession();

  conn.subscribe('control', 'live');
  conn.subscribe('update', 'backlog');
  conn.subscribe('trace/m1', 'backlog');
  const feed1 = (b: Uint8Array) => transports[0]!.feed(b);
  serverSend(feed1, serverSession1, { op: 'frame', frame: deployCardFrame(1, CARD_BODY) });
  serverSend(feed1, serverSession1, { op: 'frame', frame: deployCardFrame(7, CARD_BODY) });
  serverSend(feed1, serverSession1, { op: 'frame', frame: {
    v: PROTO_V, channel: 'trace/m1', seq: 5, ts: 5, type: 'assistant', content_type: 'application/json', body: {},
  } });
  expect(cache.lastSeq('update')).toBe(7);

  transports[0]!.drop();
  await vi.advanceTimersByTimeAsync(600);
  expect(transports).toHaveLength(2);

  const responder2 = new IKResponder(serverNoisePriv);
  const m1b = transports[1]!.sent[1] as Uint8Array;
  responder2.readMsg1(m1b);
  transports[1]!.feed(responder2.writeMsg2());
  await flushMicrotasks();
  const serverSession2 = responder2.intoSession();

  const decoded = transports[1]!.sent.slice(2).map((m) => JSON.parse(
    new TextDecoder().decode(serverSession2.decrypt(m as Uint8Array)),
  ) as { op: string; channel?: string; after_seq?: number; tail?: number });
  const subFor = (ch: string) => decoded.find((m) => m.op === 'subscribe' && m.channel === ch);
  expect(subFor('update')).toEqual({ op: 'subscribe', channel: 'update', after_seq: 0, tail: 0 });
  expect(subFor('control')).toEqual({ op: 'subscribe', channel: 'control', after_seq: Number.MAX_SAFE_INTEGER, tail: 0 });
  expect(subFor('trace/m1')).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 5, tail: 0 });
  expect(cache.lastSeq('update')).toBe(0);
  expect(cache.lastSeq('trace/m1')).toBe(5);

  // The restarted ring's first record lands, and no gap is announced for the
  // old numbering.
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));
  const restaged = { ...CARD_BODY, request_id: 'req-2' };
  serverSend((b) => transports[1]!.feed(b), serverSession2, { op: 'frame', frame: deployCardFrame(1, restaged) });
  expect(cache.frames('update').map((f) => (f.body as { request_id: string }).request_id)).toEqual(['req-2']);
  expect(events.some((e) => e.kind === 'gap' && e.channel === 'update')).toBe(false);

  conn.dispose();
  vi.useRealTimers();
});

// Property: `sendDeployCommit` puts one unsigned `deploy_commit` on `update`
// whose body names only the request. The device is the session's, stamped by
// `tunneld`, so the body carries no `device_id` and no signature.
// Mutation: sign the body as `sendDeployEnroll` does — the `toEqual` sees a
// `payload`/`sig` pair instead of the bare request id.
test('sendDeployCommit sends an unsigned deploy_commit naming only the request', () => {
  const { conn, sent, serverSession } = pairedConn();
  expect(conn.sendDeployCommit('req-9')).toBe(true);
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('update');
  expect(frame.type).toBe('deploy_commit');
  expect(frame.body).toEqual({ request_id: 'req-9' });
  conn.dispose();
});

test('sendDeployCommit with no link sends nothing and says so', () => {
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => fakeTransport().t });
  expect(conn.sendDeployCommit('req-9')).toBe(false);
  conn.dispose();
});

// ---------------------------------------------------------------------------
// Compacting a resident's conversation.

function compactAckFrame(nonce: string, result: string, detail?: string): Frame {
  return {
    v: PROTO_V, channel: 'control', model_id: 'm1', seq: 0, ts: Date.now(),
    type: 'compact_ack', content_type: 'application/json',
    body: { model_id: 'm1', nonce, result, ...(detail !== undefined ? { detail } : {}) },
  };
}

test('a compact is signed, so neither the action nor the target can be changed in transit', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendCompact('m1');
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as {
    op: string; frame: Frame;
  };
  expect(decoded.frame.type).toBe('compact');
  const body = decoded.frame.body as { payload: string; sig: string };
  expect(body.sig).toBeTruthy();
  const payload = JSON.parse(body.payload) as { action: string; model_id: string; nonce: string };
  // The action lives *inside* the signature, so a payload signed for one
  // command cannot be re-kinded into another on the way.
  expect(payload.action).toBe('compact');
  expect(payload.model_id).toBe('m1');
  expect(payload.nonce).toBeTruthy();
  conn.dispose();
});

test('a compact is pending until its own ack lands, and the harness\'s sentence survives', () => {
  const { conn, events, feed, serverSession } = pairedConn();

  const nonce = conn.sendCompact('m1');
  expect(events).toContainEqual({ kind: 'compact', modelId: 'm1', nonce, state: 'pending' });

  // Another device's compact, or a replay, resolves nothing here.
  serverSend(feed, serverSession, { op: 'frame', frame: compactAckFrame('someone-elses', 'compacted') });
  expect(events.filter((e) => e.kind === 'compact').length).toBe(1);

  serverSend(feed, serverSession, {
    op: 'frame', frame: compactAckFrame(nonce, 'failed', 'Not enough messages to compact.'),
  });
  expect(events).toContainEqual({
    kind: 'compact', modelId: 'm1', nonce, state: 'acknowledged',
    result: 'failed', detail: 'Not enough messages to compact.',
  });
  conn.dispose();
});

test('busy comes back as its own word and never as a failure', () => {
  // Two different facts. A session that is merely working must not read as one
  // whose compaction went wrong.
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendCompact('m1');
  serverSend(feed, serverSession, { op: 'frame', frame: compactAckFrame(nonce, 'busy') });
  const acked = events.find((e) => e.kind === 'compact' && e.state === 'acknowledged');
  expect(acked).toMatchObject({ result: 'busy' });
  expect(acked).not.toMatchObject({ result: 'failed' });
  conn.dispose();
});

test("the phone's own compact deadline outlasts the server's, so one tap gives one outcome", () => {
  // The server waits three minutes and then *sweeps*, so its `unanswered` can
  // arrive up to a reconcile interval later still. A shorter deadline here
  // would fire first and the operator would be shown two outcomes for one tap,
  // in whichever order they landed.
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendCompact('m1');

  vi.advanceTimersByTime(210_000);
  expect(events.filter((e) => e.kind === 'compact' && e.state === 'unacknowledged').length).toBe(0);

  vi.advanceTimersByTime(60_000);
  expect(events).toContainEqual({ kind: 'compact', modelId: 'm1', nonce, state: 'unacknowledged' });
  conn.dispose();
  vi.useRealTimers();
});


// ---------------------------------------------------------------------------
// Listing the devices enrolled on this server, and taking one's access away.

function deviceRow(over: Partial<Record<string, unknown>> = {}): Record<string, unknown> {
  return {
    device_id: 'b', name: "Jon's spare", fingerprint: '00112233445566aa',
    enrolled_at: 1_700_000_000_000, this_one: false, revocable: true, note: null, ...over,
  };
}

function deviceListFrame(devices: unknown[]): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
    type: 'device_list', content_type: 'application/json', body: { devices },
  };
}

function revokeAckFrame(nonce: string, ok: boolean, reason: string | null, deviceId = 'b'): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
    type: 'revoke_ack', content_type: 'application/json',
    body: { nonce, device_id: deviceId, ok, reason },
  };
}

test('asking which devices are enrolled is unsigned, and it says so on the wire', () => {
  // Unsigned like `chat` and `browse`: it creates nothing and destroys
  // nothing, and the answer is composed from the session's own device id, so
  // there is nothing in the body for a signature to bind.
  const { conn, sent, serverSession } = pairedConn();
  conn.sendListDevices();
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as {
    op: string; frame: Frame;
  };
  expect(decoded.op).toBe('send_frame');
  expect(decoded.frame.type).toBe('list_devices');
  expect(decoded.frame.channel).toBe('control');
  expect(decoded.frame.body).not.toHaveProperty('sig');
  conn.dispose();
});

test('a revoke is signed, and the device it names lives inside the signature', () => {
  // Read off the envelope instead, an approval the operator gave for one
  // device could be re-aimed at another in transit — including at the phone in
  // their hand.
  const { conn, sent, serverSession } = pairedConn();
  const nonce = conn.sendRevoke('b')!;
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as {
    op: string; frame: Frame;
  };
  expect(decoded.frame.type).toBe('revoke_device');
  const body = decoded.frame.body as { payload: string; sig: string };
  expect(body.sig).toBeTruthy();
  const payload = JSON.parse(body.payload) as { action: string; device_id: string; nonce: string };
  expect(payload.action).toBe('revoke_device');
  expect(payload.device_id).toBe('b');
  expect(payload.nonce).toBe(nonce);
  // The signature is over the payload string as sent, and it verifies under
  // this device's own signing key.
  const pub = (conn as unknown as { keys: { signPub: Uint8Array } }).keys.signPub;
  expect(ed25519.verify(
    Uint8Array.from(atob(body.sig), (c) => c.charCodeAt(0)),
    textEnc.encode(body.payload),
    pub,
  )).toBe(true);
  conn.dispose();
});

test('a device listing arrives as its own event and never as a record', () => {
  // It carries `seq: 0` on `control` and nothing stored it, so every step that
  // reads a sequence — novelty, gap detection, the cache — would be comparing
  // it against sequences it has nothing to do with.
  const { conn, events, feed, serverSession, cache } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame', frame: deviceListFrame([deviceRow({ device_id: 'a', this_one: true, revocable: false }), deviceRow()]),
  });
  const listed = events.find((e) => e.kind === 'devices-listed');
  expect(listed).toBeDefined();
  expect((listed as { devices: { device_id: string }[] }).devices.map((d) => d.device_id)).toEqual(['a', 'b']);
  // Not a frame event, and not in the trace cache.
  expect(events.some((e) => e.kind === 'frame')).toBe(false);
  expect(cache.frames('control').length).toBe(0);
  conn.dispose();
});

// A rename is unsigned and names only the name: the server takes the device
// from the session. Mutation: put a `device_id` in the body; the equality
// assertion fails.
test('a rename is unsigned and carries only the name', () => {
  const { conn, sent, serverSession } = pairedConn();
  expect(conn.sendRenameDevice('Work iPad')).toBe(true);
  const lastSent = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(lastSent))) as { frame: Frame };
  expect(decoded.frame.type).toBe('rename_device');
  expect(decoded.frame.channel).toBe('control');
  expect(decoded.frame.body).toEqual({ name: 'Work iPad' });
  conn.dispose();
});

// Settings opens before the link is up, so the two things it asks for on the
// way in must say they went nowhere rather than throw. Mutation: drop either
// guard; the send reaches a transport that does not exist and throws.
test('with no link the device list and the weekly limits send nothing and say so', () => {
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => fakeTransport().t });
  expect(conn.sendListDevices()).toBe(false);
  expect(conn.sendUsageLimits()).toBeNull();
  conn.dispose();
});

test('with a link the device list is sent and says so', () => {
  const { conn } = pairedConn();
  expect(conn.sendListDevices()).toBe(true);
  conn.dispose();
});

// A revoke slid while the link is down: nothing is sent, nothing throws, and
// no deadline is armed to report a silence later. Mutation: drop the guard in
// `sendRevoke`; it throws on the missing transport.
test('a revoke with no link sends nothing, arms nothing, and does not throw', () => {
  vi.useFakeTimers();
  try {
    const events: ConnEvent[] = [];
    const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => fakeTransport().t });
    conn.on((e) => events.push(e));
    let nonce: string | null = 'unset';
    expect(() => { nonce = conn.sendRevoke('b'); }).not.toThrow();
    expect(nonce).toBeNull();
    vi.advanceTimersByTime(10 * 60_000);
    expect(events.filter((e) => e.kind === 'revoke-unanswered')).toEqual([]);
    conn.dispose();
  } finally {
    vi.useRealTimers();
  }
});

// The refusal is consumed above the record path, like the listing.
// Mutation: drop the `noteRenameRefused` call; no event, and a frame event.
test('a rename_refused arrives as its own event and never as a record', () => {
  const { conn, events, feed, serverSession, cache } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame', frame: {
      v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
      type: 'rename_refused', content_type: 'application/json', body: { reason: 'too_long' },
    },
  });
  expect(events).toContainEqual({ kind: 'rename-refused', reason: 'too_long' });
  expect(events.some((e) => e.kind === 'frame')).toBe(false);
  expect(cache.frames('control').length).toBe(0);
  conn.dispose();
});

test('a row this app cannot read is dropped, and the rest of the listing is still shown', () => {
  // `revocable` in particular has no forgiving default: guessing `true` offers
  // a slide that cannot work and guessing `false` withholds one that would.
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: deviceListFrame([deviceRow({ device_id: 'c', revocable: 'yes' }), deviceRow()]),
  });
  const listed = events.find((e) => e.kind === 'devices-listed');
  expect((listed as { devices: { device_id: string }[] }).devices.map((d) => d.device_id)).toEqual(['b']);
  conn.dispose();
});

test('a revoke ack for a nonce this device never sent resolves nothing', () => {
  // Another phone's revoke, or a replay of one, must not clear a row whose
  // device may still hold access.
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendRevoke('b')!;
  serverSend(feed, serverSession, { op: 'frame', frame: revokeAckFrame('someone-elses', true, null) });
  expect(events.some((e) => e.kind === 'revoke-acked')).toBe(false);

  serverSend(feed, serverSession, { op: 'frame', frame: revokeAckFrame(nonce, true, null) });
  expect(events).toContainEqual({ kind: 'revoke-acked', deviceId: 'b', nonce, ok: true, reason: null });
  conn.dispose();
});

test("a refusal carries the server's own word, and does not read as an outcome that worked", () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendRevoke('b')!;
  serverSend(feed, serverSession, { op: 'frame', frame: revokeAckFrame(nonce, false, 'identity-not-removed') });
  expect(events).toContainEqual({
    kind: 'revoke-acked', deviceId: 'b', nonce, ok: false, reason: 'identity-not-removed',
  });
  conn.dispose();
});

test('a revoke nobody answers becomes silence, not a refusal', () => {
  // Different facts with different next steps: a refusal is the server saying
  // it did not act; silence leaves the operator unable to say whether the
  // device still has access.
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  const nonce = conn.sendRevoke('b')!;
  vi.advanceTimersByTime(14_000);
  expect(events.some((e) => e.kind === 'revoke-unanswered')).toBe(false);
  vi.advanceTimersByTime(2_000);
  expect(events).toContainEqual({ kind: 'revoke-unanswered', deviceId: 'b', nonce });
  expect(events.some((e) => e.kind === 'revoke-acked')).toBe(false);
  conn.dispose();
  vi.useRealTimers();
});

test('an ack that lands inside the deadline retires it', () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendRevoke('b')!;
  serverSend(feed, serverSession, { op: 'frame', frame: revokeAckFrame(nonce, true, null) });
  vi.advanceTimersByTime(60_000);
  expect(events.filter((e) => e.kind === 'revoke-unanswered').length).toBe(0);
  conn.dispose();
  vi.useRealTimers();
});

// ---------------------------------------------------------------------------
// Weekly limits. Operator: "Can we make tunel track the weekly session limits
// for both harnesses in the settings page?" — asked when Settings opens and on
// "Check again".

function usageLimitsFrame(body: unknown): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
    type: 'usage_limits', content_type: 'application/json', body,
  };
}
const USAGE_BODY = {
  'claude-code': {
    weekly: { pct: 86, resets_at_ms: 1_792_602_799_556 },
    five_hour: { pct: 60, resets_at_ms: 1_792_516_799_556 },
    checked_at_ms: 1_792_500_000_000,
  },
  codex: { error: "Codex isn't installed.", checked_at_ms: 1_792_500_000_100 },
};

test('asking for the limits is signed, stamped and single-use, and names nothing else', () => {
  // Answering it starts harness processes on the server, which is what the
  // signed set is for.
  const { conn, sent, serverSession } = pairedConn();
  const before = Date.now();
  const nonce = conn.sendUsageLimits();
  const decoded = JSON.parse(new TextDecoder().decode(serverSession.decrypt(sent[sent.length - 1] as Uint8Array))) as {
    op: string; frame: Frame;
  };
  expect(decoded.frame.type).toBe('usage_limits');
  expect(decoded.frame.channel).toBe('control');
  const body = decoded.frame.body as { payload: string; sig: string };
  const payload = JSON.parse(body.payload) as Record<string, unknown>;
  expect(Object.keys(payload).sort()).toEqual(['action', 'issued_at', 'nonce']);
  expect(payload.action).toBe('usage_limits');
  expect(payload.nonce).toBe(nonce);
  expect(payload.nonce).not.toBe('');
  expect(payload.issued_at as number).toBeGreaterThanOrEqual(before);
  const pub = (conn as unknown as { keys: { signPub: Uint8Array } }).keys.signPub;
  expect(ed25519.verify(
    Uint8Array.from(atob(body.sig), (c) => c.charCodeAt(0)), textEnc.encode(body.payload), pub,
  )).toBe(true);
  // A second ask is a second nonce: each is spent once.
  expect(conn.sendUsageLimits()).not.toBe(nonce);
  conn.dispose();
});

test('the answer arrives as its own event, above the cache, and is never a record', () => {
  const { conn, events, feed, serverSession, cache } = pairedConn();
  conn.sendUsageLimits();
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame(USAGE_BODY) });
  // A second answer at the same `seq: 0` is not a repeat of the first.
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame(USAGE_BODY) });
  const got = events.filter((e) => e.kind === 'usage-limits');
  expect(got.length).toBe(2);
  expect(got[0]).toEqual({
    kind: 'usage-limits',
    limits: {
      claude: {
        weekly: { pct: 86, resets_at_ms: 1_792_602_799_556 },
        five_hour: { pct: 60, resets_at_ms: 1_792_516_799_556 },
        checked_at_ms: 1_792_500_000_000,
      },
      codex: { error: "Codex isn't installed.", checked_at_ms: 1_792_500_000_100 },
    },
  });
  expect(events.some((e) => e.kind === 'frame')).toBe(false);
  expect(cache.frames('control').length).toBe(0);
  conn.dispose();
});

test('a check nobody answers becomes silence after a deadline above the server\'s own', () => {
  // The server gives the two harnesses ten seconds, concurrently. Equal to it,
  // a reading that landed on time would be beaten by this side's own timer.
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  conn.sendUsageLimits();
  vi.advanceTimersByTime(15_000);
  expect(events.some((e) => e.kind === 'usage-limits-unanswered')).toBe(false);
  vi.advanceTimersByTime(6_000);
  expect(events.filter((e) => e.kind === 'usage-limits-unanswered').length).toBe(1);
  conn.dispose();
  vi.useRealTimers();
});

test('an answer inside the deadline retires it, and a second ask restarts it', () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession } = pairedConn();
  conn.sendUsageLimits();
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame(USAGE_BODY) });
  vi.advanceTimersByTime(60_000);
  expect(events.some((e) => e.kind === 'usage-limits-unanswered')).toBe(false);
  conn.sendUsageLimits();
  vi.advanceTimersByTime(15_000);
  conn.sendUsageLimits();
  vi.advanceTimersByTime(15_000);
  // Still inside the second ask's own window.
  expect(events.some((e) => e.kind === 'usage-limits-unanswered')).toBe(false);
  vi.advanceTimersByTime(6_000);
  expect(events.filter((e) => e.kind === 'usage-limits-unanswered').length).toBe(1);
  conn.dispose();
  vi.useRealTimers();
});

test('a check the server refused stops waiting: its deadline is cancelled', () => {
  vi.useFakeTimers();
  const { conn, events } = pairedConn();
  conn.sendUsageLimits();
  conn.cancelUsageDeadline();
  vi.advanceTimersByTime(60_000);
  expect(events.some((e) => e.kind === 'usage-limits-unanswered')).toBe(false);
  conn.dispose();
  vi.useRealTimers();
});

test('an answer this app cannot read is consumed and draws nothing', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame({ codex: {} }) });
  expect(events.some((e) => e.kind === 'usage-limits')).toBe(false);
  expect(events.some((e) => e.kind === 'frame')).toBe(false);
  conn.dispose();
});

test('an unrelated direct answer does not retire an outstanding dictation', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  conn.sendDictateBegin({ modelId: 'm1', requestId: 'r1', leftContext: '', rightContext: '' });
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame(USAGE_BODY) });
  serverSend(feed, serverSession, { op: 'frame', frame: {
    v: PROTO_V, channel: 'control', seq: 0, ts: Date.now(),
    type: 'dictation_partial', content_type: 'application/json',
    body: { model_id: 'm1', request_id: 'r1', revision: 1, text: 'still live', audio_through_ms: 2000 },
  } });
  expect(events).toContainEqual({
    kind: 'dictation-partial', modelId: 'm1', requestId: 'r1', revision: 1,
    text: 'still live', audioThroughMs: 2000,
  });
  conn.dispose();
});

// A signature says who wrote a command and that nothing changed it; it says
// nothing about when. Without a stamp, a signed payload captured off the link
// is a stop, a forget or a launch that can be replayed for as long as the key
// stays enrolled. `proto::freshness::check_issued_at` is the server half — it
// refuses anything outside `FRESHNESS_WINDOW_MS` (five minutes each way) — and
// this is the half that gives it something to judge. An absent stamp reads as
// `UNSTAMPED` and is tolerated for one release with a warning naming the
// device, so a site that forgets it fails nowhere on the server: it has to
// fail here.
//
// Each sender is driven for real and the payload is read back out of the bytes
// that were signed, because only a call can show the stamp is a reading of the
// clock rather than a constant sitting in a literal. The tolerance is two
// seconds — orders of magnitude under the freshness window, so passing it
// means the stamp is *now* and not merely somewhere acceptable.
describe('every signed command the app sends says when it was signed', () => {
  type Stack = ReturnType<typeof pairedConn>;

  // Listing the senders by hand is what makes them run; it is also what cannot
  // notice a twelfth signing site. `the source itself` below closes that.
  const signers: { name: string; drive: (s: Stack) => Promise<void> }[] = [
    { name: 'sendRevoke', drive: async ({ conn }) => { conn.sendRevoke('b'); } },
    { name: 'sendCompact', drive: async ({ conn }) => { conn.sendCompact('m1'); } },
    { name: 'sendSetHarnessModel', drive: async ({ conn }) => { conn.sendSetHarnessModel('m1', 'opus'); } },
    { name: 'sendPreview', drive: async ({ conn }) => { conn.sendPreview('m1', 'out.html'); } },
    { name: 'sendOpenApp', drive: async ({ conn }) => { conn.sendOpenApp('m1', 'apps/yearly', 'ab'.repeat(16)); } },
    { name: 'sendDeployEnroll', drive: async ({ conn }) => { conn.sendDeployEnroll('ab'.repeat(32)); } },
    {
      name: 'sendDeployResponse',
      drive: async ({ conn, feed, serverSession }) => {
        await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '13579'));
        serverSend(feed, serverSession, { op: 'frame', frame: deployCardFrame(9, CARD_BODY) });
        expect(await conn.sendDeployResponse('req-1', '13579')).toBeTruthy();
      },
    },
    {
      name: 'sendRootResponse',
      drive: async ({ conn, feed, serverSession }) => {
        serverSend(feed, serverSession, { op: 'frame', frame: rootFrame(4, 'root_card', ROOT_CARD) });
        expect(await conn.sendRootResponse(SNAP, 'decline')).toBeTruthy();
      },
    },
    { name: 'sendLaunch', drive: async ({ conn }) => { conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false); } },
    { name: 'sendResume', drive: async ({ conn }) => { conn.sendResume('m1', 'carry on'); } },
    { name: 'sendStop', drive: async ({ conn }) => { conn.sendStop('m1'); } },
    { name: 'sendForget', drive: async ({ conn }) => { conn.sendForget('m1'); } },
    { name: 'sendForgetMany', drive: async ({ conn }) => { conn.sendForgetMany(['m1', 'm2']); } },
    { name: 'sendCancelNative', drive: async ({ conn }) => { conn.sendCancelNative('native-1', 7); } },
    { name: 'sendApproval', drive: async ({ conn }) => { conn.sendApproval('m1', 'r1', { decision: 'decline' }); } },
    { name: 'sendUsageLimits', drive: async ({ conn }) => { conn.sendUsageLimits(); } },
    { name: 'askLaunchModels', drive: async ({ conn }) => { conn.askLaunchModels({ harness: 'codex' }); } },
    { name: 'sendDictateBegin', drive: async ({ conn }) => {
      conn.sendDictateBegin({ modelId: 'm1', requestId: 'r1', leftContext: 'left', rightContext: 'right' });
    } },
  ];

  for (const { name, drive } of signers) {
    it(`${name} stamps issued_at inside the bytes it signs`, async () => {
      const stack = pairedConn();
      try {
        const before = Date.now();
        await drive(stack);
        const body = lastSentFrame(stack.sent, stack.serverSession).body as { payload: string };
        const payload = JSON.parse(body.payload) as Record<string, unknown>;
        expect(payload, `${name} signed a payload carrying no issued_at`).toHaveProperty('issued_at');
        const issued = payload.issued_at;
        expect(typeof issued, `${name}'s issued_at is not a number`).toBe('number');
        expect(issued as number).toBeGreaterThanOrEqual(before - 2000);
        expect(issued as number).toBeLessThanOrEqual(Date.now() + 2000);
      } finally {
        stack.conn.dispose();
      }
    }, 20_000);
  }

  // The senders above are a list somebody has to remember to extend. This
  // reads the source instead, so a signing site added tomorrow either stamps
  // the field or fails here — a missed one is otherwise a command that warns
  // on the server for ever with nothing going red.
  it('the source itself has no signing site that skips the stamp', () => {
    const src = readFileSync(new URL('../src/conn.ts', import.meta.url), 'utf8');
    const marker = 'signedBody(this.keys, {';
    const literals: string[] = [];
    for (let at = src.indexOf(marker); at !== -1; at = src.indexOf(marker, at + 1)) {
      let depth = 0;
      let end = at + marker.length - 1;
      for (; end < src.length; end++) {
        if (src[end] === '{') depth++;
        else if (src[end] === '}' && --depth === 0) break;
      }
      literals.push(src.slice(at, end + 1));
    }
    // Every call this scan can read, against every call there is: a site
    // written in some other shape is invisible to the loop above, and would
    // pass it while stamping nothing.
    expect(
      literals.length,
      'a signedBody call in conn.ts is written in a shape this scan cannot read',
    ).toBe([...src.matchAll(/signedBody\(/g)].length);
    expect(
      literals.length,
      'conn.ts has a signing site that no sender in the list above drives',
    ).toBe(signers.length);
    for (const literal of literals) {
      expect(literal, 'this signing site does not stamp issued_at').toContain('issued_at');
    }
  });
});

// "I cannot load the previous conversations from any of the residents that
// were there before the deploy" … "It seems they were all taking some time to
// load"
//
// A conversation opened while the link was down asked for nothing, and the
// resume that followed asked the ring — empty after every deploy — instead of
// the store. The observable quantities are the `subscribe` sent on resume and
// the gap the conversation ends up drawing. `resubscribeAll()` stands in for a
// completed resume; it is the tail of `resume()`.
describe('a conversation tail is re-asked until the server says it is complete', () => {
  const trace = (seq: number): Frame => histFrame(seq);
  const lastSubscribe = (reader: ReturnType<typeof clientReader>) => {
    const subs = reader.subscribes().filter((m) => m.channel === 'trace/m1');
    const last = subs.at(-1)!;
    return { op: last.op, channel: last.channel, after_seq: last.after_seq, tail: last.tail };
  };

  test('a session opened while the link is down asks for its tail once the link is back', () => {
    const { conn, cache, sent, feed, serverSession } = pairedConn();
    const reader = clientReader(sent, serverSession);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = conn as any;
    const session = anyConn.session;
    const transport = anyConn.transport;
    anyConn.session = null;
    anyConn.transport = null;

    expect(() => conn.subscribe('trace/m1', 'from-zero')).not.toThrow();
    expect(sent).toHaveLength(0);

    anyConn.session = session;
    anyConn.transport = transport;
    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100 });

    serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 400 });
    for (let s = 401; s <= 500; s++) serverSend(feed, serverSession, { op: 'frame', frame: trace(s) });
    serverSend(feed, serverSession, { op: 'tail_complete', channel: 'trace/m1' });

    expect(anyConn.gaps.get('trace/m1')).toMatchObject({ from: 1, to: 400 });
    expect(cache.lastSeq('trace/m1')).toBe(500);

    // The tail has arrived whole, so the next resume carries a cursor and no
    // tail — the same resume every complete channel has always made.
    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 500, tail: 0 });
    conn.dispose();
  });

  test('a live frame before the tail does not count as the tail', () => {
    const { conn, sent, feed, serverSession } = pairedConn();
    const reader = clientReader(sent, serverSession);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = conn as any;
    conn.subscribe('trace/m1', 'from-zero');
    serverSend(feed, serverSession, { op: 'frame', frame: trace(501) });

    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100 });
    conn.dispose();
  });

  test('a gap marker without its records does not count as the tail', () => {
    const { conn, sent, feed, serverSession } = pairedConn();
    const reader = clientReader(sent, serverSession);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = conn as any;
    conn.subscribe('trace/m1', 'from-zero');
    serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 400 });

    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100 });
    conn.dispose();
  });

  // The op word is mirrored by hand, so it is read from the Rust test that
  // pins the server's serialization (`tail_complete_has_its_wire_shape` in
  // crates/proto/tests/wire.rs) and fed to the app verbatim: a rename on
  // either side leaves the tail owed for ever, which nothing else would show.
  test('the tail_complete the server writes is the one the app reads', () => {
    const rust = readFileSync(new URL('../../crates/proto/tests/wire.rs', import.meta.url), 'utf8');
    const literal = /fn tail_complete_has_its_wire_shape\(\)[\s\S]*?r#"(\{"op":"tail_complete"[^"]*"[^}]*\})"#/.exec(rust);
    expect(literal, 'the Rust wire-shape literal for tail_complete').not.toBeNull();
    const wire = JSON.parse(literal![1]!) as { op: string; channel: string };
    expect(wire).toEqual({ op: 'tail_complete', channel: 'trace/m1' });

    const { conn, sent, feed, serverSession } = pairedConn();
    const reader = clientReader(sent, serverSession);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = conn as any;
    conn.subscribe(wire.channel, 'from-zero');
    serverSend(feed, serverSession, wire);
    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toEqual({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 0 });
    conn.dispose();
  });

  test('a re-asked tail overlapping what is held makes no duplicate rows', () => {
    const { conn, events, cache, sent, feed, serverSession } = pairedConn();
    const reader = clientReader(sent, serverSession);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const anyConn = conn as any;
    conn.subscribe('trace/m1', 'from-zero');

    const split = 420;
    const body = { text: 'y'.repeat(120) };
    const whole = JSON.stringify(body);
    const deliver = (to: number) => {
      for (let s = 401; s <= to; s++) {
        if (s === split) {
          serverSend(feed, serverSession, { op: 'frame', frame: pieceFrame('trace/m1', s, whole.slice(0, 60), 0, 2) });
          serverSend(feed, serverSession, { op: 'frame', frame: pieceFrame('trace/m1', s, whole.slice(60), 1, 2) });
        } else {
          serverSend(feed, serverSession, { op: 'frame', frame: trace(s) });
        }
      }
    };

    // The first tail is cut off by the link going down part-way.
    deliver(450);
    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toMatchObject({ after_seq: 0, tail: 100 });
    const before = events.length;

    // The re-asked tail overlaps everything already held.
    deliver(500);
    serverSend(feed, serverSession, { op: 'tail_complete', channel: 'trace/m1' });

    const seqs = cache.frames('trace/m1').map((f) => f.seq);
    expect(seqs).toEqual(Array.from({ length: 100 }, (_, i) => 401 + i));
    const splitEmits = events.slice(before)
      .filter((e) => e.kind === 'frame' && (e as { frame: Frame }).frame.seq === split)
      .map((e) => (e as { frame: Frame }).frame);
    expect(splitEmits).toHaveLength(1);
    expect(splitEmits[0]!.body).toEqual(body);
    expect(splitEmits[0]!.part).toBeUndefined();
    conn.dispose();
  });
});

// Sliding Send while the link is down or reconnecting used to throw out of
// `txSend` (the transport is null then), escaping the slider's handler before
// anything recorded the send — the words stayed in the box and nothing said
// they had not left. Not sent is an answer, the same one `askFoundTranscript`
// gives with no link, and it writes nothing anywhere.
test('sendChat with no link reports not sent instead of throwing', () => {
  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  expect(conn.sendChat('m1', 'are you there?')).toBeNull();
  expect(sent).toEqual([]);
});

// ---------------------------------------------------------------------------
// Pairing by a code the operator types at the computer.

/** A code pairing driven up to the server's answer: greeting, msg1, msg2 from
 *  a responder holding `serverPriv`, and msg3 read back. */
function codePairing(opts: { pinnedHex?: string; pairCodeWaitMs?: number } = {}) {
  const serverPriv = x25519.utils.randomSecretKey();
  const serverPubHex = hex(x25519.getPublicKey(serverPriv));
  const responder = new XXResponder(serverPriv);
  const keys = generateDeviceKeys();
  const { t, sent, feed, drop } = fakeTransport();
  const conn = new Conn({ keys, cache: new TraceCache(8), connect: () => t, pairCodeWaitMs: opts.pairCodeWaitMs });
  const p = conn.pairByCode(opts.pinnedHex ?? serverPubHex, 'wss://10.7.0.1:8443/ws', '482913');
  responder.readMsg1(sent[1] as Uint8Array);
  feed(responder.writeMsg2());
  return { conn, p, sent, feed, drop, responder, keys, serverPubHex };
}

test('a code pairing greets as pair_request and sends the code, its key and a proof in msg3', async () => {
  const { p, sent, feed, responder, keys, serverPubHex } = codePairing();
  expect(JSON.parse(sent[0] as string)).toEqual({ op: 'pair_request', v: PROTO_V });
  const payload = JSON.parse(new TextDecoder().decode(responder.readMsg3(sent[2] as Uint8Array)));
  expect(payload).toEqual({ code: '482913', sign_pub: keys.deviceId, pop: expect.any(String) });
  const server = responder.intoSession();
  feed(server.encrypt(textEnc.encode(JSON.stringify({ op: 'paired', device_id: 'dev-1' }))));
  await expect(p).resolves.toEqual({ serverPubHex, deviceId: 'dev-1', wsUrl: 'wss://10.7.0.1:8443/ws' });
});

test('a code pairing refuses a responder whose key is not the fetched one, before msg3', async () => {
  const { p, sent } = codePairing({ pinnedHex: 'ab'.repeat(32) });
  await expect(p).rejects.toThrow('server key mismatch');
  expect(sent.length).toBe(2);
});

test('a refused code pairing rejects with the server word', async () => {
  const { p, sent, feed, responder } = codePairing();
  responder.readMsg3(sent[2] as Uint8Array);
  const server = responder.intoSession();
  feed(server.encrypt(textEnc.encode(JSON.stringify({ op: 'pair_refused', reason: 'no_session' }))));
  const err = await p.catch((e: unknown) => e);
  expect(err).toBeInstanceOf(PairRefusedError);
  expect((err as PairRefusedError).reason).toBe('no_session');
});

test('a code pairing sends nothing after msg3 while the operator types, and waits past the computer step', async () => {
  vi.useFakeTimers();
  try {
    const { p, sent } = codePairing();
    const settled = vi.fn();
    p.then(settled, settled);
    // The computer's pairing step lasts PAIRING_TTL (15 minutes). Nothing may
    // end the wait inside it, and nothing may be sent on the socket.
    await vi.advanceTimersByTimeAsync(15 * 60_000);
    expect(settled).not.toHaveBeenCalled();
    expect(sent.length).toBe(3);
    await vi.advanceTimersByTimeAsync(pairCodeWaitMs);
    expect(settled).toHaveBeenCalled();
    expect(sent.length).toBe(3);
  } finally {
    vi.useRealTimers();
  }
});

test('a dropped socket ends a code pairing', async () => {
  const { p, drop } = codePairing();
  drop();
  await expect(p).rejects.toThrow('closed during pairing');
});

test('a pasted pairing sends the name it is given', () => {
  const serverPriv = x25519.utils.randomSecretKey();
  const responder = new XXResponder(serverPriv);
  const { t, sent, feed } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  const bundle: PairingBundle = {
    token: 'tok', server_pub_hex: hex(x25519.getPublicKey(serverPriv)),
    ws_url: 'wss://example.invalid', wg_endpoint: '', wg_subnet_base: '10.7.0',
  };
  void conn.pair(bundle, 'iPad').catch(() => {});
  responder.readMsg1(sent[1] as Uint8Array);
  feed(responder.writeMsg2());
  const payload = JSON.parse(new TextDecoder().decode(responder.readMsg3(sent[2] as Uint8Array)));
  expect(payload.name).toBe('iPad');
  expect(payload.token).toBe('tok');
  conn.dispose();
});

/** A fake transport that counts how often it is hung up. */
function countingTransport() {
  const f = fakeTransport();
  let closes = 0;
  const t: Transport = { ...f.t, close: () => { closes++; } };
  return { ...f, t, closes: () => closes };
}

/** A code pairing on a counting transport, driven to the wait after msg3. */
function waitingCodePairing() {
  const serverPriv = x25519.utils.randomSecretKey();
  const responder = new XXResponder(serverPriv);
  const ct = countingTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => ct.t });
  const sent = vi.fn();
  const p = conn.pairByCode(hex(x25519.getPublicKey(serverPriv)), 'wss://h/ws', '482913', sent);
  responder.readMsg1(ct.sent[1] as Uint8Array);
  ct.feed(responder.writeMsg2());
  responder.readMsg3(ct.sent[2] as Uint8Array);
  return { conn, p, ct, server: responder.intoSession(), sent };
}

test('dispose hangs up a code pairing that is waiting for the operator', async () => {
  const { conn, p, ct, sent } = waitingCodePairing();
  expect(sent).toHaveBeenCalledTimes(1);
  expect(ct.closes()).toBe(0);
  conn.dispose();
  expect(ct.closes()).toBeGreaterThanOrEqual(1);
  ct.drop();
  await expect(p).rejects.toThrow('closed during pairing');
});

test.each([
  ['a refusal word', { op: 'pair_refused', reason: 'busy' }],
  ['an error sentence', { op: 'error', message: 'out of date' }],
])('%s hangs up the code pairing socket', async (_what, msg) => {
  const { p, ct, server } = waitingCodePairing();
  ct.feed(server.encrypt(textEnc.encode(JSON.stringify(msg))));
  await p.catch(() => {});
  expect(ct.closes()).toBe(1);
});

test('an unreadable answer hangs up the code pairing socket', async () => {
  const { p, ct } = waitingCodePairing();
  ct.feed(new Uint8Array([1, 2, 3]));
  await expect(p).rejects.toThrow();
  expect(ct.closes()).toBe(1);
});

// ---------- records the cache drops under the marker ----------
//
// A busy live session overflows the per-channel cache, which drops the oldest
// records it holds. The marker has to go on counting them, and must never
// count a record the phone still holds: a held record counted is one a tap
// fetches again, the count drops and nothing new appears.

/** The marker's span as the last gap event drew it, or null once it closed. */
function markerSpan(events: ConnEvent[]): { from: number; to: number } | null {
  for (let i = events.length - 1; i >= 0; i -= 1) {
    const e = events[i]!;
    if (e.kind === 'gap-closed' && e.channel === 'trace/m1') return null;
    if (e.kind === 'gap' && e.channel === 'trace/m1') return { from: e.from, to: e.to };
  }
  return null;
}

function heldSeqs(cache: TraceCache): number[] {
  return cache.frames('trace/m1').map((f) => f.seq);
}

test('a record the cache drops from under a front gap widens the marker by exactly that record', () => {
  const { conn, events, cache, feed, serverSession } = pairedConn({ cacheSize: 4 });
  conn.subscribe('trace/m1', 'live');
  // Records 1..10 missing at the front, then 11..14 held: the cache is full.
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });
  for (let s = 11; s <= 14; s += 1) serverSend(feed, serverSession, { op: 'frame', frame: histFrame(s) });
  expect(markerSpan(events)).toEqual({ from: 1, to: 10 });

  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(15) });

  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 11 });
  conn.dispose();
});

test('with records still held below a middle gap, a drop is not counted until the marker can count it alone', () => {
  const { conn, events, cache, feed, serverSession } = pairedConn({ cacheSize: 4 });
  conn.subscribe('trace/m1', 'live');
  // 1 and 2 held, a live frame jumps to 20: the gap 3..19 sits in the middle.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(1) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(2) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(20) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(21) });
  expect(markerSpan(events)).toEqual({ from: 3, to: 19 });

  // The cache drops 1. Record 2 is still held between it and the gap, so
  // merging would count 2, which is on screen.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(22) });
  expect(heldSeqs(cache)).toEqual([2, 20, 21, 22]);
  const span = markerSpan(events)!;
  const held = heldSeqs(cache);
  expect(held.filter((s) => s >= span.from && s <= span.to), 'the marker counts no held record').toEqual([]);
  expect(span).toEqual({ from: 3, to: 19 });

  // The cache drops 2 as well. Nothing held separates the two any more, so
  // the marker counts both drops with the gap: 1..19, every one missing.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(23) });
  expect(heldSeqs(cache)).toEqual([20, 21, 22, 23]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 19 });
  conn.dispose();
});

test('a drop while a walk runs waits for the walk, then is counted with what it leaves', () => {
  const { conn, events, cache, feed, serverSession } = pairedConn({ cacheSize: 6 });
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });
  for (let s = 11; s <= 16; s += 1) serverSend(feed, serverSession, { op: 'frame', frame: histFrame(s) });
  // A bounded ask for 9..10, with no room reserved, so the page itself
  // overflows the cache when it lands.
  conn.expandGap('trace/m1', 2);
  const gapEventsBefore = events.filter((e) => e.kind === 'gap').length;

  // A live record arrives while the walk is in flight and pushes 11 out.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(17) });
  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15, 16, 17]);
  expect(events.filter((e) => e.kind === 'gap').length, 'nothing announced mid-walk').toBe(gapEventsBefore);

  // The page lands the way the shell appends it, pushing itself out again,
  // then the reply ends the walk, leaving 1..8 behind.
  const page = [histFrame(9), histFrame(10)];
  for (const f of page) conn.noteEvicted('trace/m1', cache.append(f));
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: page });

  // Everything dropped is counted with what the walk left, and only that.
  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15, 16, 17]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 11 });
  conn.dispose();
});

// A walk's reply can be lost (a reconnect takes the socket), and the server
// then announces the span afresh: a gap replaced without any walk ending.
// What the cache dropped while that walk was in flight must not wait on an
// `endWalk` that never comes.
test('a gap replaced without a walk takes in what was dropped while the abandoned walk ran', () => {
  const { conn, events, cache, feed, serverSession } = pairedConn({ cacheSize: 4 });
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });
  for (let s = 11; s <= 14; s += 1) serverSend(feed, serverSession, { op: 'frame', frame: histFrame(s) });
  conn.expandGap('trace/m1', 2);
  // 11 is pushed out mid-walk and waits.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(15) });
  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 10 });

  // The walk's reply never comes; the server announces the span again.
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });

  expect(markerSpan(events)).toEqual({ from: 1, to: 11 });
  conn.dispose();
});
