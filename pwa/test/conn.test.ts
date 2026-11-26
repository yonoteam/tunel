/** Test pairing, reconnects, ranges, gaps and request families without a dedicated
 * suite. Shared paired connections come from `helpers/conn-fixture.ts`.
 *
 * Keep read, preview, found-transcript, root-card, harness-model and launch-model tests
 * in their matching `conn-*.test.ts` files. Add a separate file for each new request
 * family instead of adding to this file.
 */
import { test, expect, vi, describe, it } from 'vitest';
import { MAX_IDS_PER_REQUEST } from '../src/model/bulk-removal.js';
import { readFileSync, readdirSync } from 'node:fs';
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

// Use fast key derivation for signing and refusal tests. Real Argon2id dominated this
// file's runtime and remains covered in `deploy-identity.test.ts`.
vi.mock('@vendor/@noble/hashes/argon2.js', async () => (await import('./helpers/fast-argon2.js')).fastArgon2Module());

// Drain promise reactions without advancing fake time after a synchronous transport
// close. The rejection from `resume()` reaches `scheduleReconnect()` through a catch
// continuation that fake timers alone do not execute.
async function flushMicrotasks(n = 5): Promise<void> {
  for (let i = 0; i < n; i++) await Promise.resolve();
}

const textEnc = new TextEncoder();
const constants = JSON.parse(readFileSync(new URL('../../crates/proto/tests/constants.json', import.meta.url), 'utf8'));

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
  conn.noteHeartbeat();
  vi.advanceTimersByTime(6000);
  expect(events.some((e) => e.kind === 'heartbeat-lost')).toBe(true);
  conn.dispose();
  vi.useRealTimers();
});

test('a decrypted frame is dispatched and cached', () => {
  // Exercise transport encryption with real paired sessions. Integration tests cover
  // the live daemon pairing path.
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
  // Use a random responder key against the all-zero pinned key to force a pin mismatch.
  const clientKeys = generateDeviceKeys();
  const serverStaticPriv = x25519.utils.randomSecretKey();
  const responder = new XXResponder(serverStaticPriv);

  const bundle: PairingBundle = {
    token: 'tok',
    server_pub_hex: '00'.repeat(32),
    ca_fingerprint: 'fp',
    ws_url: 'wss://example.invalid',
    wg_endpoint: 'wg.example.invalid:51820',
    wg_subnet_base: '10.66.0.0/24',
  };

  const { t, sent, feed } = fakeTransport();
  const cache = new TraceCache(8);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t });

  const p = conn.pair(bundle);
  // The pairing greeting and message 1 are sent synchronously before the promise
  // suspends, so the transport already contains them.
  const m1 = sent[1] as Uint8Array;
  responder.readMsg1(m1);
  const m2 = responder.writeMsg2();
  feed(m2);

  await expect(p).rejects.toThrow('server key mismatch');
  // Abort before message 3 so the mismatched responder receives no client static key or
  // possession proof.
  expect(sent.length).toBeLessThan(3);
});

test('a live frame after a seq skip emits a non-null gap before it is cached', () => {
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
  // Sign `mode` even though this app always selects `stop`. The control plane reads the
  // field, so an unsigned value could change the requested stop operation.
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

  // Inject a live session and invoke the real `scheduleReconnect` method to isolate
  // backoff from handshake setup.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  const live = fakeTransport();
  transports.push(live);
  connectCalls++; // Count the injected live transport as the initial resume connection.
  anyConn.pairedState = { serverPubHex: '00'.repeat(32), deviceId: 'dd', wsUrl: 'wss://h/ws' };
  anyConn.session = {};
  anyConn.transport = live.t;
  // Match the established-session branch of resume: emit reconnecting, then schedule
  // the retry.
  live.t.onClose(() => {
    anyConn.emit({ kind: 'status', state: 'reconnecting' });
    anyConn.scheduleReconnect();
  });

  expect(connectCalls).toBe(1);

  live.drop();

  expect(events.some((e) => e.kind === 'status' && e.state === 'reconnecting')).toBe(true);
  expect(connectCalls).toBe(1);

  vi.advanceTimersByTime(600);
  expect(connectCalls).toBe(2);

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
  vi.advanceTimersByTime(20000);

  expect(connectCalls).toBe(1);

  vi.useRealTimers();
});

test('auto-reconnect: a pre-handshake close (server still down) does not stall the loop — it keeps retrying with growing backoff', async () => {
  // Exercise real `resume()` handshake failure. A transport closing before message 2
  // must reject its promise so `scheduleReconnect().catch()` can retry. Leaving that
  // promise pending would stop the loop after one failed reconnect.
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

  transports[0]!.drop();
  expect(connectCalls).toBe(1);

  // Advance beyond `backoffStart`. The next two advances exceed its first and second
  // doublings, respectively, so each expected retry is due.
  await vi.advanceTimersByTimeAsync(600);
  expect(connectCalls).toBe(2);

  // Close before message 2 to model a server still unavailable during reconnect.
  transports[1]!.drop();
  await flushMicrotasks();

  // Handshake rejection must trigger the reconnect catch continuation and the doubled
  // backoff. Otherwise no third transport would open.
  await vi.advanceTimersByTimeAsync(1100);
  expect(connectCalls).toBe(3);

  transports[2]!.drop();
  await flushMicrotasks();
  await vi.advanceTimersByTimeAsync(2100);
  expect(connectCalls).toBe(4);

  conn.dispose();
  transports[3]!.drop();
  await flushMicrotasks();
  await vi.advanceTimersByTimeAsync(20000);
  expect(connectCalls).toBe(4);

  vi.useRealTimers();
});

function histFrame(seq: number): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: 1000 + seq, type: 'trace', content_type: 'application/json', body: { text: `step ${seq}` } };
}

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

  // The transport rejects messages over 64KiB, so a long history range must be returned
  // in several pages.
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 2, missing_to: 10 });
  conn.expandGap('trace/m1');

  let asked = reader.rangeRequests();
  expect(asked.length).toBe(1);
  // Use a half-open end matching the server. Passing the inclusive gap end unchanged
  // would omit its last frame.
  expect(asked[0]).toEqual({ from_seq: 2, to_seq: 11 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: [histFrame(2), histFrame(3), histFrame(4)] });

  // Continue automatically because expanding the whole gap requests all pages, not one
  // server response.
  asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 5, to_seq: 11 });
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

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: [] });

  expect(reader.rangeRequests().length).toBe(1);
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(true);
  conn.dispose();
});

// Multipart records share a sequence and differ by `part`. Emit only the rejoined
// record above `rejoin`, rather than exposing separate chunk bodies to the app.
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
  expect(frames).toHaveLength(1);
  expect(frames[0]!.seq).toBe(5);
  expect(frames[0]!.body).toEqual(body);
  expect(frames[0]!.part).toBeUndefined();
  conn.dispose();
});

// Resume history with `(seq, part)` when a page ends inside a record. Advancing to the
// next sequence would permanently skip remaining parts because an incomplete buffer
// means more parts are still expected.
test('does not advance past a record whose pieces it has not all seen', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  (conn as any).noteGap('trace/m-01', 5, 9);
  // Start the fetch so the history page reaches `advanceGap`. A reply for an idle gap
  // is ignored and would never exercise the part cursor.
  conn.expandGap('trace/m-01');

  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m-01',
    frames: [pieceFrame('trace/m-01', 5, '{"a":', 0, 2)],
  });

  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m-01', from_seq: 5, to_seq: 10, from_part: 1,
  });
  conn.dispose();
});

function histFrames(from: number, to: number): Frame[] {
  const out: Frame[] = [];
  for (let s = from; s <= to; s += 1) out.push(histFrame(s));
  return out;
}

// Bounded expansion fetches the newest missing records nearest the visible tail.
// Fetching an entire long conversation could transfer megabytes for a tap requesting
// only another screenful.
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

  asked = reader.rangeRequests();
  expect(asked.length).toBe(1);
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });
  expect(events.some((e) => e.kind === 'gap-closed')).toBe(false);
  conn.dispose();
});

// The record limit applies across server pages. A bounded request may need multiple
// replies because each reply must fit the transport limit.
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
  // Defer gap announcements until the bounded range finishes. Mid-fetch missing records
  // consist of both the older remainder and the current range, which one marker cannot
  // count separately.
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 500, count: 500 });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(451, 500) });

  asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });
  conn.dispose();
});

// Finish split records even during bounded expansion. Stopping between their parts
// would leave them incomplete with no later request to fetch the rest.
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

// A truncation marker can be tapped before its live tail arrives. The first live tail
// frame then detects the gap again from a zero cursor. Preserve the active fetch when
// updating that gap or its next history page will be ignored and fetching will stop
// after one page.
test('a live frame revealing a gap does not stop a walk already running', () => {
  const { conn, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });
  conn.expandGap('trace/m1');
  expect(reader.rangeRequests().length).toBe(1);

  // Deliver the tail after the tap to trigger another announcement of the missing span
  // while a fetch is active.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(501) });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(1, 200) });

  const asked = reader.rangeRequests();
  expect(asked.length).toBe(2);
  expect(asked[1]).toEqual({ from_seq: 201, to_seq: 501 });
  conn.dispose();
});

// Preserve `rest` when a live frame updates a bounded fetch's gap. Losing that older
// remainder would remove the marker after the requested page even though older records
// are still missing.
test('a live frame arriving mid-walk does not drop what a bounded ask set aside', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 500 });

  conn.expandGap('trace/m1', 100);
  expect(reader.rangeRequests()).toEqual([{ from_seq: 401, to_seq: 501 }]);

  // Deliver the tail after the tap to trigger another announcement of the missing span
  // while a fetch is active.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(501) });

  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: histFrames(401, 500) });

  expect(events.some((e) => e.kind === 'gap-closed')).toBe(false);
  expect(events.filter((e) => e.kind === 'gap').at(-1))
    .toEqual({ kind: 'gap', channel: 'trace/m1', from: 1, to: 400, count: 400 });

  // Verify the retained marker can request its missing range, rather than only display
  // its count.
  conn.expandGap('trace/m1');
  expect(reader.rangeRequests().at(-1)).toEqual({ from_seq: 1, to_seq: 401 });
  conn.dispose();
});

// Preserve both sequence and part cursor when live traffic updates an active gap.
// Resetting the part cursor would request already-buffered initial parts again.
test('a live frame arriving mid-record does not reset the walk\'s piece cursor', () => {
  const { conn, cache, sent, feed, serverSession } = pairedConn();
  const reader = clientReader(sent, serverSession);
  conn.subscribe('trace/m1', 'live');
  // Seed sequence 100 so the next detected gap starts at 101, the record whose part
  // cursor must be preserved across the announcement.
  cache.append(histFrame(100));
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 101, missing_to: 500 });

  conn.expandGap('trace/m1');
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 501, from_part: 0,
  });

  serverSend(feed, serverSession, {
    op: 'history', channel: 'trace/m1',
    frames: [pieceFrame('trace/m1', 101, '{"a":', 0, 2)],
  });
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 501, from_part: 1,
  });

  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(600) });

  conn.expandGap('trace/m1');
  expect(reader.lastRangeRequest()).toEqual({
    op: 'range_request', channel: 'trace/m1', from_seq: 101, to_seq: 600, from_part: 1,
  });
  conn.dispose();
});

// The older remainder after bounded expansion must still support fetching the entire
// range.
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

  // A missing stop acknowledgement leaves kill status uncertain. End pending state with
  // an explicit unacknowledged outcome so the operator is not left with an indefinite
  // spinner.
  expect(events).toContainEqual({ kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'unacknowledged' });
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

// Use a real pending nonce with an invalid result so `parseAck` must reject before
// consuming the entry. Otherwise an acknowledged event could carry a non-string result.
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

  // A valid later receipt proves the invalid one did not consume the pending stop.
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

// Browse is an unsigned read, like file reads and device listings. It does not grant
// process or filesystem write authority.
test('sendBrowse asks for a path on the control channel, unsigned', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendBrowse('/a/b');
  const frame = lastSentFrame(sent, serverSession);
  expect(frame.channel).toBe('control');
  expect(frame.type).toBe('browse');
  expect(frame.body).toEqual({ path: '/a/b', nonce: expect.any(String) });
  expect(JSON.stringify(frame.body)).not.toContain('sig');
  conn.dispose();
});

// An empty browse path requests the root before a listing has supplied its actual path.
test('sendBrowse with an empty path asks for the root', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendBrowse('');
  expect(lastSentFrame(sent, serverSession).body).toEqual({ path: '', nonce: expect.any(String) });
  conn.dispose();
});

/** Decrypt every message exactly once and in order because session cipher state advances
 * per message. Unlike a single-send `lastSentFrame` call, these tests must decode both
 * browse requests.
 */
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

// Filesystem worker replies can arrive out of order after rapid folder taps. Correlate
// replies so the first folder's late refusal cannot replace the second folder's screen.
test('a listing for a folder the operator has already left does not land on the one they are on', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendBrowse('/a');
  conn.sendBrowse('/b');
  const nonces = browseFrames(sent, serverSession).map((f) => (f.body as { nonce?: string }).nonce);
  expect(nonces).toHaveLength(2);
  expect(typeof nonces[0]).toBe('string');
  expect(nonces[1]).not.toBe(nonces[0]);

  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/b', parent: '/', entries: [], nonce: nonces[1] }),
  });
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

// A listing carrying another device's nonce must not settle this device's browse or
// replace its current folder.
test('a listing carrying a token this device never sent is ignored', () => {
  const { conn, events, sent, feed, serverSession } = pairedConn();
  conn.sendBrowse('/a');
  const [asked] = browseFrames(sent, serverSession);
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/elsewhere', parent: '/', entries: [], nonce: 'someone-else' }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(false);

  // Apply the current request's answer afterwards to verify the unrelated nonce did not
  // consume it.
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({
      path: '/a', parent: '/', entries: [], nonce: (asked!.body as { nonce: string }).nonce,
    }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(true);
  conn.dispose();
});

// Accept legacy listings without a nonce. Requiring the additive correlation field
// would leave browsing blank when the phone is newer than the control plane.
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

// Sign the chosen harness because launch grants a process write access to the
// directory. Reading an unsigned harness field would allow the process choice to be
// substituted.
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

// Omit a blank name so the server selects the folder-based default. Sending an empty
// name could be rejected by servers that distinguish it from absence.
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
  // Keep the harness inside the signed payload. A duplicate envelope field would be
  // unsigned and unsafe for the control plane to use.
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

// Preserve the resolved root and current-directory resident count in addition to
// child-directory counts.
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

// Keep missing `root` and `here_sessions` absent for older servers. Do not reject the
// listing or fabricate values.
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

// Reject an invalid listing as a whole through the connection handler. A parser-only
// test cannot detect the handler bypassing validation.
//
// This test verifies error emission. The real screen response is checked in
// `app-notify.test.ts`, because emitting an error alone cannot detect the app
// discarding it.
test('a listing whose entries is not an array is refused, not partly applied', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame',
    frame: listingFrame({ path: '/x', parent: null, entries: 'not an array' }),
  });
  expect(events.some((e) => e.kind === 'listing')).toBe(false);
  // The `about` tag routes this error to the requested folder. Other errors use the
  // same event kind without identifying a listing failure.
  expect(events).toContainEqual({
    kind: 'error', message: 'a listing could not be read: entries must be an array', about: 'listing',
  });
  conn.dispose();
});

test('a launch is pending until its own ack lands, and carries the new model id', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendLaunch('/a/new', true, 'claude-code', 'Resident', false);
  expect(events).toContainEqual({ kind: 'launch', nonce, state: 'pending' });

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

// Report unanswered launch explicitly so an indefinite spinner cannot imply the
// resident is still starting.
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

// Use a matching pending nonce with an invalid model id to exercise validation without
// consuming the launch.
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

// Resume starts a process with write authority over an existing directory. Sign its
// action, resident and prompt to prevent substitution in transit.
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

// Report an unanswered resume explicitly instead of retaining pending status
// indefinitely.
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

// Forget frees session storage. Sign its action so the same payload cannot be applied
// as a stop or launch.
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

// End pending removal with an unanswered outcome rather than implying the session was
// removed.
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

// Preserve distinct forget outcomes. In particular, `busy` reports exhausted worker
// slots rather than a dropped request or generic removal failure.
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

// Notification writes affect only the session's own device, which `tunneld` derives
// from Noise. They are unsigned and have no nonce because the reply is the complete
// `notify_state`, not a correlated acknowledgement.
test('sendNotify names the session and what it is being set to, unsigned', () => {
  const { conn, sent, serverSession } = pairedConn();
  conn.sendNotify('tunel-2f3a', true);
  const on = lastSentFrame(sent, serverSession);
  expect(on.channel).toBe('control');
  expect(on.type).toBe('notify');
  expect(on.model_id).toBe('tunel-2f3a');
  expect(on.body).toEqual({ model_id: 'tunel-2f3a', on: true });
  expect(JSON.stringify(on.body)).not.toContain('sig');

  conn.sendNotify('tunel-2f3a', false);
  expect(lastSentFrame(sent, serverSession).body).toEqual({ model_id: 'tunel-2f3a', on: false });
  conn.dispose();
});

// Notification writes resolve through state updates. A pending request entry would have
// no acknowledgement to clear it.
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

// Sign both approval action and decision. An unsigned action could reuse another
// command's payload as approval, and an unsigned decision could change decline to
// allow.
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

// The server compares suggestions as JSON values with harness offers. Preserve their
// content so a changed suggestion cannot silently become an allow without a rule.
test('a suggestion goes out exactly as the harness offered it', () => {
  const { conn, sent, serverSession } = pairedConn();
  const offer = { type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] };
  conn.sendApproval('m1', 'r1', { decision: 'allow', suggestion: offer });
  const body = lastSentFrame(sent, serverSession).body as { payload: string };
  expect((JSON.parse(body.payload) as { suggestion: unknown }).suggestion).toEqual(offer);
  conn.dispose();
});

// Send only decision-specific fields. A blank `answer` reply means decline, while other
// decisions ignore replies. Sending an empty field indiscriminately would obscure
// whether an answer was intended.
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

  // Another phone's response to the same request must not settle this device's pending
  // decision or remove its card controls.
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

// Multiple approval cards can belong to one session. Require both the nonce and its
// request id so an outcome cannot update another card.
test('an ack that names a different request than the decision it answers is ignored', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendApproval('m1', 'r1', { decision: 'allow' });
  serverSend(feed, serverSession, {
    op: 'frame', frame: approvalAckFrame({ model_id: 'm1', request_id: 'r2', nonce, result: 'resolved' }),
  });
  expect(events.filter((e) => e.kind === 'approval' && e.state === 'acknowledged').length).toBe(0);
  conn.dispose();
});

// Keep approval outcomes distinct: `stale` means nothing remains to answer, while
// `undelivered` and `busy` permit retry. A generic failure would hide those different
// next steps.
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

// Lost or rejected approval acknowledgements must eventually end pending status.
// Without a deadline, the card could retain disabled buttons indefinitely.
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

// Reject unreadable approval bodies before consuming pending state, so a valid later
// acknowledgement can still settle the decision.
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

// Limit initial conversation replay to its tail. Replaying an overnight session
// transferred eleven megabytes on one channel, displaying each record in sequence.
// Represent excluded records as a tappable gap so the limit does not hide older
// history.
test('opening a session asks for the last hundred records, not the whole channel', () => {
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

  // Subscribe live without a tail on `control`. Its heartbeat log is not conversation
  // history and would add thousands of irrelevant records per day.
  conn.subscribe('control', 'live');
  const live = JSON.parse(new TextDecoder().decode(
    serverSession.decrypt(sent[sent.length - 1] as Uint8Array),
  )) as { tail: number };
  expect(live.tail).toBe(0);
});

// Require an exact protocol version match without a grace period. Exercise the refusal
// during an observed deploy, including the installed app's required reload, before a
// schema incompatibility relies on it.
// Accepted limitation: a watched deploy may require one force-close and reopen of the
// installed app, allowing exact protocol matching without a compatibility grace period.

/** The fixture contains the server's complete refusal sentence. The client cannot compose
 * the unknown server version or diagnose its own incompatibility. Both versions must
 * reach the app unchanged.
 */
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
  // Inspect the greeting sent synchronously before the unanswered handshake suspends.
  // It states the version before token submission or key exchange.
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
  // Compare outgoing versions with `PROTO_V`. A sender with its own literal would keep
  // sending an old version after the shared constant changes.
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
  // Pairing can start from a stale cached app. Preserve the server refusal verbatim in
  // the rejected promise so pairing can display the version error too.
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
  // Use the established `error` operation so an older client can display the refusal.
  // Preserve the complete server sentence and both version numbers on the resume path.
  const { conn, events, feed, serverSession } = pairedConn();
  serverSend(feed, serverSession, { op: 'error', message: REFUSAL });
  expect(events).toContainEqual({ kind: 'error', message: REFUSAL });
  const shown = events.find((e) => e.kind === 'error')!;
  expect(shown.message).toContain('server v3');
  expect(shown.message).toContain('this app v2');
  conn.dispose();
});


function deployCardFrame(seq: number, body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq, ts: seq, type: 'deploy_card', content_type: 'application/json', body };
}

const CARD_BODY = {
  request_id: 'req-1', bundle_sha256: 'b'.repeat(64), short_hash: 'b1c2', serial: 4,
  targets: [], staged_at: 1, expires_at: 2, provenance: 'ci',
};

/** Deploy enrolment replies use sequence zero on `update` beside deploy cards and
 * results, rather than the `control` channel used by read replies.
 */
function fingerprintAnswer(body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq: 0, ts: 3, type: 'deploy_fingerprint', content_type: 'application/json', body };
}

// Use `backlog` with `after_seq: 0, tail: 0` to replay `tunneld`'s ring. A `from-zero`
// tail routes to the control plane trace store, which has no update-channel records, so
// cards staged while the app was closed would not appear.
// Mutation: subscribe `update` with `'from-zero'` instead of a real `'backlog'`
// mode — the assertion below sees `tail: 100` and fails, which is the exact
// wrong-daemon routing this mode exists to prevent: a card staged while the
// app is closed would be asked for from a store with no update-channel records,
// and reopening the app would deliver nothing.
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

// Verify the outer envelope with the device enrolment key and the inner `deploy_sig`
// with the deploy key over `deployInnerString(request_id, bundle_sha256, serial)`. Take
// hash and serial from the received card.
//
// Mutations that signed the outer envelope with the deploy key or the inner commitment
// over JSON each failed their corresponding signature assertion. The updater
// reconstructs the same inner bytes.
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

// Reject an approval for a request other than the held card. Otherwise the app could
// sign the previous card's hash under an unrelated request id.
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

// Intercept direct sequence-zero fingerprint replies before joining, gap detection and
// caching. Otherwise sequence-based deduplication could drop distinct replies, and
// cache positions would mix unstored replies with real update records.
// Mutations: remove `noteFingerprintAnswer`, or move it below `this.rejoin`.
// The frame then reaches `cache.gapBefore`, which reads "same seq as last time"
// as a repeat rather than a second, distinct answer, and every later live frame
// on `update` compares against a cache position this direct reply never actually
// advanced.
// This test covers only the visible effects: no gap event, range request or cache entry
// for a frame that was never stored. It does not test duplicate suppression directly.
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

// Two enrolment attempts both receive sequence-zero replies. Deduplicating by sequence
// would drop the second. Answer each before starting the next because enrolment
// requests supersede each other.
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

// Require `update` as well as `deploy_fingerprint`. The server fences the
// resident-accessible link from update traffic, but matching only frame type here would
// still accept a forged control-channel reply.
// Mutation: remove `frame.channel !== 'update'` from `noteFingerprintAnswer`'s guard.
// A `deploy-fingerprint` event is emitted, failing the no-event assertion.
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

// Ignore fingerprints for unknown or superseded enrolment nonces so they cannot update
// an unrelated setup screen.
test('a deploy_fingerprint answering no outstanding enroll is swallowed', () => {
  const { conn, events, feed, serverSession } = pairedConn();
  conn.subscribe('update', 'backlog');
  serverSend(feed, serverSession, { op: 'frame', frame: fingerprintAnswer({ fingerprint: 'ab12cd34', nonce: 'nobody-asked' }) });
  expect(events.some((e) => e.kind === 'deploy-fingerprint')).toBe(false);
  conn.dispose();
});

// A restarted `tunneld` numbers `update` from 1 again. Replay it from zero on reconnect
// and clear its old cache. Resuming after the old sequence could miss `awaiting_commit`
// and prevent deploy confirmation. Keeping the cache could drop the new sequence-1 card
// as a duplicate. Control still subscribes live and trace channels resume from their
// own cursors.
// Mutations: remove the `update` branch in `resubscribeAll` and the subscribe asks for
// `after_seq: 7`, failing its equality assertion. Omit the cache reset and the new seq-1
// card is discarded as a duplicate, failing the cached-request assertion.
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

  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));
  const restaged = { ...CARD_BODY, request_id: 'req-2' };
  serverSend((b) => transports[1]!.feed(b), serverSession2, { op: 'frame', frame: deployCardFrame(1, restaged) });
  expect(cache.frames('update').map((f) => (f.body as { request_id: string }).request_id)).toEqual(['req-2']);
  expect(events.some((e) => e.kind === 'gap' && e.channel === 'update')).toBe(false);

  conn.dispose();
  vi.useRealTimers();
});

// Deploy commit is unsigned and contains only the request id. The daemon derives device
// identity from the session.
// Mutation: sign the body like `sendDeployEnroll`. The body equality assertion receives
// a `payload`/`sig` pair instead of the bare request id.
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
  // Sign the action word so another command's signed payload cannot be reused as
  // compaction.
  expect(payload.action).toBe('compact');
  expect(payload.model_id).toBe('m1');
  expect(payload.nonce).toBeTruthy();
  conn.dispose();
});

test('a compact is pending until its own ack lands, and the harness\'s sentence survives', () => {
  const { conn, events, feed, serverSession } = pairedConn();

  const nonce = conn.sendCompact('m1');
  expect(events).toContainEqual({ kind: 'compact', modelId: 'm1', nonce, state: 'pending' });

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
  // Preserve `busy` separately from failed compaction. A resident already working has
  // not necessarily encountered a compaction error.
  const { conn, events, feed, serverSession } = pairedConn();
  const nonce = conn.sendCompact('m1');
  serverSend(feed, serverSession, { op: 'frame', frame: compactAckFrame(nonce, 'busy') });
  const acked = events.find((e) => e.kind === 'compact' && e.state === 'acknowledged');
  expect(acked).toMatchObject({ result: 'busy' });
  expect(acked).not.toMatchObject({ result: 'failed' });
  conn.dispose();
});

test("the phone's own compact deadline outlasts the server's, so one tap gives one outcome", () => {
  // Allow the server's three-minute deadline plus a reconciliation interval before the
  // phone expires compaction. An earlier client timeout could display two outcomes for
  // one tap.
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
  // Device listing is an unsigned read, like browse and file reads. The server derives
  // the requesting device from the Noise session, leaving no device selector to sign.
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
  // Sign the target device id so an approved revocation cannot be redirected to another
  // device, including the approving phone.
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
  const pub = (conn as unknown as { keys: { signPub: Uint8Array } }).keys.signPub;
  expect(ed25519.verify(
    Uint8Array.from(atob(body.sig), (c) => c.charCodeAt(0)),
    textEnc.encode(body.payload),
    pub,
  )).toBe(true);
  conn.dispose();
});

test('a device listing arrives as its own event and never as a record', () => {
  // Device listings are unstored sequence-zero replies. Bypass novelty checks, gap
  // detection and cache updates, whose sequence positions describe unrelated log
  // records.
  const { conn, events, feed, serverSession, cache } = pairedConn();
  serverSend(feed, serverSession, {
    op: 'frame', frame: deviceListFrame([deviceRow({ device_id: 'a', this_one: true, revocable: false }), deviceRow()]),
  });
  const listed = events.find((e) => e.kind === 'devices-listed');
  expect(listed).toBeDefined();
  expect((listed as { devices: { device_id: string }[] }).devices.map((d) => d.device_id)).toEqual(['a', 'b']);
  expect(events.some((e) => e.kind === 'frame')).toBe(false);
  expect(cache.frames('control').length).toBe(0);
  conn.dispose();
});

// Rename only the device selected by the session. Including a body device id would
// introduce a second device selector.
// Mutation: include `device_id` in the body. The body equality assertion fails.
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

// Settings can open before connection. Device-list and usage sends must return unsent
// status rather than dereference a missing transport.
// Mutation: remove either send's link guard. The missing transport causes a throw.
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

// With no link, revocation must return unsent without throwing or arming an unanswered
// deadline for a request that never left.
// Mutation: remove the link guard in `sendRevoke`. The missing transport causes a throw,
// failing the no-throw assertion.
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

// Intercept rename refusal before record dispatch.
// Mutation: omit `noteRenameRefused`. No `rename-refused` event is emitted. A frame event
// is emitted and the non-record reply is cached, failing all three assertions.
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
  // Do not default an invalid `revocable` value. True could offer an unusable slider,
  // and false could hide a valid revocation control.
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
  // An unrelated or replayed revocation acknowledgement must not remove a device row
  // while its access may remain.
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
  // Distinguish refused from unanswered revocation. A refusal reports no action, while
  // a missing answer leaves access status uncertain.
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


// Settings requests weekly limits for both harnesses on open and through Check again.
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
  // Sign usage-limit requests because answering them starts harness processes on the
  // server.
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
  expect(conn.sendUsageLimits()).not.toBe(nonce);
  conn.dispose();
});

test('the answer arrives as its own event, above the cache, and is never a record', () => {
  const { conn, events, feed, serverSession, cache } = pairedConn();
  conn.sendUsageLimits();
  serverSend(feed, serverSession, { op: 'frame', frame: usageLimitsFrame(USAGE_BODY) });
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
  // The server probes both harnesses concurrently within its ten-second deadline. Allow
  // extra time on the phone so its timeout cannot race an on-time server answer.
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

// A signature establishes origin and integrity, not freshness. Stamp signed payloads so
// `proto::freshness::check_issued_at` can enforce `FRESHNESS_WINDOW_MS`, five minutes
// either side of the server clock. Missing stamps become `UNSTAMPED` and are refused as
// stale.
//
// Invoke every sender and inspect its signed bytes to distinguish a clock reading from
// a constant. The two-second tolerance is much smaller than the freshness window, so an
// acceptable old stamp alone cannot pass.
describe('every signed command the app sends says when it was signed', () => {
  type Stack = ReturnType<typeof pairedConn>;

  // The manual sender list executes each path. The source scan also detects signing
  // sites missing from that list.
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
    { name: 'sendWritePart', drive: async ({ conn }) => {
      conn.sendWritePart({ modelId: 'm1', path: 'a.txt', uploadId: 'ab', part: 0, parts: 1, baseSha256: 'a'.repeat(64), text: 'x' });
    } },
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

  // Scan source as well as the manual sender list so a new signing site cannot omit
  // `issued_at` unnoticed.
  it('the source itself has no signing site that skips the stamp', () => {
    // The connection and each of its request families, which sign with the core's keys.
    const dir = new URL('../src/', import.meta.url);
    const files = readdirSync(dir).filter((name) => /^conn(-[\w-]+)?\.ts$/.test(name));
    const markers = ['signedBody(this.keys, {', 'signedBody(this.core.keys, {'];
    const literals: string[] = [];
    let calls = 0;
    for (const file of files) {
      const src = readFileSync(new URL(file, dir), 'utf8');
      calls += [...src.matchAll(/signedBody\(/g)].length;
      for (const marker of markers) {
        for (let at = src.indexOf(marker); at !== -1; at = src.indexOf(marker, at + 1)) {
          let depth = 0;
          let end = at + marker.length - 1;
          for (; end < src.length; end++) {
            if (src[end] === '{') depth++;
            else if (src[end] === '}' && --depth === 0) break;
          }
          literals.push(src.slice(at, end + 1));
        }
      }
    }
    // Compare recognized literals with all signing calls and executed senders.
    // Otherwise an unrecognized call shape could bypass timestamp validation.
    expect(
      literals.length,
      'a signedBody call in conn*.ts is written in a shape this scan cannot read',
    ).toBe(calls);
    expect(
      literals.length,
      'conn*.ts has a signing site that no sender in the list above drives',
    ).toBe(signers.length);
    for (const literal of literals) {
      expect(literal, 'this signing site does not stamp issued_at').toContain('issued_at');
    }
  });
});

// A conversation opened offline must request its stored tail on reconnect. A ring-only
// resume after deploy would return no history because the restarted ring is empty.
// Inspect the outgoing subscription and displayed gap. Calling `resubscribeAll()`
// exercises the final part of resume.
// "I cannot load the previous conversations from any of the residents that
// were there before the deploy" … "It seems they were all taking some time to
// load"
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

    // Only `tail_complete` switches future reconnects to cursor-based replay without
    // another tail request.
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

  // Read the `tail_complete` the server serializes, which Rust writes to
  // `crates/proto/tests/constants.json`, and pass it through unchanged. The operation
  // is mirrored manually, so renaming either side could leave tail completion pending
  // indefinitely.
  test('the tail_complete the server writes is the one the app reads', () => {
    const wire = constants.tail_complete as { op: string; channel: string };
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

    deliver(450);
    anyConn.resubscribeAll();
    expect(lastSubscribe(reader)).toMatchObject({ after_seq: 0, tail: 100 });
    const before = events.length;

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

// A chat send without a transport must return `null` without writing. Throwing from
// `txSend` would escape the slider handler before the app could record undelivered
// feedback.
test('sendChat with no link reports not sent instead of throwing', () => {
  const { t, sent } = fakeTransport();
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => t });
  expect(conn.sendChat('m1', 'are you there?')).toBeNull();
  expect(sent).toEqual([]);
});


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
    // Keep the code-pairing wait open throughout `PAIRING_TTL` without sending
    // additional socket messages while the operator completes the computer step.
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

function countingTransport() {
  const f = fakeTransport();
  let closes = 0;
  const t: Transport = { ...f.t, close: () => { closes++; } };
  return { ...f, t, closes: () => closes };
}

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

// Include evicted records in the gap count, but never count records still cached.
// Counting a held record would fetch it again, reducing the marker without adding
// visible history.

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
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(1) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(2) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(20) });
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(21) });
  expect(markerSpan(events)).toEqual({ from: 3, to: 19 });

  // Record 2 still separates evicted record 1 from the gap. Merging would incorrectly
  // count record 2 while it remains cached.
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(22) });
  expect(heldSeqs(cache)).toEqual([2, 20, 21, 22]);
  const span = markerSpan(events)!;
  const held = heldSeqs(cache);
  expect(held.filter((s) => s >= span.from && s <= span.to), 'the marker counts no held record').toEqual([]);
  expect(span).toEqual({ from: 3, to: 19 });

  // Once record 2 is evicted too, no held record separates the spans. Merge both
  // evictions into the missing range.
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
  // Deliberately omit reservation so the bounded history page overflows the cache and
  // exposes eviction accounting.
  conn.expandGap('trace/m1', 2);
  const gapEventsBefore = events.filter((e) => e.kind === 'gap').length;

  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(17) });
  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15, 16, 17]);
  expect(events.filter((e) => e.kind === 'gap').length, 'nothing announced mid-walk').toBe(gapEventsBefore);

  // Append as the shell does before delivering history: the page evicts its own
  // records, then ends the fetch with the older remainder still missing.
  const page = [histFrame(9), histFrame(10)];
  for (const f of page) conn.noteEvicted('trace/m1', cache.append(f));
  serverSend(feed, serverSession, { op: 'history', channel: 'trace/m1', frames: page });

  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15, 16, 17]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 11 });
  conn.dispose();
});

// A reconnect can replace a gap after its history reply was lost, without calling
// `endWalk`. Include evictions accumulated during that abandoned fetch instead of
// leaving them deferred forever.
test('a gap replaced without a walk takes in what was dropped while the abandoned walk ran', () => {
  const { conn, events, cache, feed, serverSession } = pairedConn({ cacheSize: 4 });
  conn.subscribe('trace/m1', 'live');
  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });
  for (let s = 11; s <= 14; s += 1) serverSend(feed, serverSession, { op: 'frame', frame: histFrame(s) });
  conn.expandGap('trace/m1', 2);
  serverSend(feed, serverSession, { op: 'frame', frame: histFrame(15) });
  expect(heldSeqs(cache)).toEqual([12, 13, 14, 15]);
  expect(markerSpan(events)).toEqual({ from: 1, to: 10 });

  serverSend(feed, serverSession, { op: 'replay_gap', channel: 'trace/m1', missing_from: 1, missing_to: 10 });

  expect(markerSpan(events)).toEqual({ from: 1, to: 11 });
  conn.dispose();
});
