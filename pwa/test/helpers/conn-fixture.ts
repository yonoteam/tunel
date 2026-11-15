/**
 * The paired-connection fixture the connection suites share: a client `Conn`
 * wired to a fake transport, with the server half of the Noise session in the
 * test's hands so it can read what the client sent and answer it.
 */
import { expect } from 'vitest';
import { Conn, type Transport, type ConnEvent } from '../../src/conn.js';
import { TraceCache } from '../../src/cache.js';
import { generateDeviceKeys } from '../../src/identity.js';
import { XXInitiator } from '../../src/noise.js';
import { PROTO_V, type Frame } from '../../src/wire.js';
import { x25519 } from '@vendor/@noble/curves/ed25519.js';
import { XXResponder } from './xx-responder.js';

const textEnc = new TextEncoder();

// A fake transport whose "server" side we drive by hand.
export function fakeTransport() {
  let onBin: (b: Uint8Array) => void = () => {};
  let onClose: () => void = () => {};
  const sent: (Uint8Array | string)[] = [];
  const t: Transport = {
    send: (x) => sent.push(x),
    onBinary: (cb) => { onBin = cb; },
    onText: () => {},
    onClose: (cb) => { onClose = cb; },
    close: () => {},
  };
  return { t, sent, feed: (b: Uint8Array) => onBin(b), drop: () => onClose() };
}

// A paired client/server Session pair with the client wired to a fake
// transport, which is what a connection test needs before it can speak.
export function pairedConn(opts: { readAnswerTimeoutMs?: number; resolveAnswerTimeoutMs?: number;
  finishedAnswerTimeoutMs?: number; previewAnswerTimeoutMs?: number;
  approvalAckTimeoutMs?: number; cacheSize?: number } = {}): {
  conn: Conn; events: ConnEvent[]; cache: TraceCache;
  sent: (Uint8Array | string)[]; feed: (b: Uint8Array) => void;
  serverSession: ReturnType<XXResponder['intoSession']>;
} {
  const clientKeys = generateDeviceKeys();
  const serverHs = new XXResponder(x25519.utils.randomSecretKey());
  const clientHs = new XXInitiator(clientKeys.noisePriv);
  serverHs.readMsg1(clientHs.writeMsg1());
  clientHs.readMsg2(serverHs.writeMsg2());
  serverHs.readMsg3(clientHs.writeMsg3());

  const { t, sent, feed } = fakeTransport();
  const { cacheSize, ...connOpts } = opts;
  const cache = new TraceCache(cacheSize ?? 2048);
  const conn = new Conn({ keys: clientKeys, cache, connect: () => t, ...connOpts });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const anyConn = conn as any;
  anyConn.session = clientHs.intoSession();
  anyConn.transport = t;
  t.onBinary((b: Uint8Array) => anyConn.onTransport(b));
  return { conn, events, cache, sent, feed, serverSession: serverHs.intoSession() };
}

export function serverSend(feed: (b: Uint8Array) => void, session: { encrypt(p: Uint8Array): Uint8Array }, msg: unknown): void {
  feed(session.encrypt(textEnc.encode(JSON.stringify(msg))));
}

// The session's cipher state advances with every message, so each one may be
// decrypted exactly once and in order: this reads only what is new since the
// last call and keeps what it has already seen.
export interface SentMsg {
  op: string; channel?: string; from_seq?: number; to_seq?: number; from_part?: number;
  after_seq?: number; tail?: number;
}
export function clientReader(sent: (Uint8Array | string)[], session: { decrypt(b: Uint8Array): Uint8Array }) {
  const seen: SentMsg[] = [];
  let next = 0;
  const drain = (): SentMsg[] => {
    for (; next < sent.length; next++) {
      seen.push(JSON.parse(new TextDecoder().decode(session.decrypt(sent[next] as Uint8Array))) as SentMsg);
    }
    return seen.filter((m) => m.op === 'range_request');
  };
  return {
    rangeRequests(): { from_seq: number; to_seq: number }[] {
      return drain().map((m) => ({ from_seq: m.from_seq!, to_seq: m.to_seq! }));
    },
    /** The most recent range_request, whole. Read through the same cursor as
     *  `rangeRequests`, because a message may be decrypted exactly once and in
     *  order — reaching straight for the newest entry works only while every
     *  message sent happens to be a range request. */
    lastRangeRequest(): SentMsg | undefined {
      return drain().at(-1);
    },
    /** Every subscribe sent so far, whole, read through the same cursor. */
    subscribes(): SentMsg[] {
      drain();
      return seen.filter((m) => m.op === 'subscribe');
    },
  };
}

/** The frame body of the last `send_frame` the client emitted. */
export function lastSentFrame(
  sent: (Uint8Array | string)[],
  session: { decrypt(b: Uint8Array): Uint8Array },
): Frame {
  const last = sent[sent.length - 1] as Uint8Array;
  const decoded = JSON.parse(new TextDecoder().decode(session.decrypt(last))) as {
    op: string; frame: Frame;
  };
  expect(decoded.op).toBe('send_frame');
  return decoded.frame;
}

/** Every frame of one type sent so far (`read` unless the caller names
 *  another, every type for `null`), in order, read through a cursor.
 *
 *  A cursor rather than a fresh pass, for `clientReader`'s reason: the
 *  session's cipher state advances with every message, so each one may be
 *  decrypted exactly once and in order. A test that sends, reads, sends and
 *  reads again — which is what a scrub is — would otherwise try to decrypt the
 *  first message a second time and fail with `invalid tag`.
 *
 *  Whole rather than newest-only, unlike `lastSentFrame`, which works only
 *  while a test sends one thing. */
export function readReader(
  sent: (Uint8Array | string)[],
  session: { decrypt(b: Uint8Array): Uint8Array },
  type: string | null = 'read',
): () => Frame[] {
  const out: Frame[] = [];
  let next = 0;
  return () => {
    for (; next < sent.length; next++) {
      const msg = JSON.parse(new TextDecoder().decode(session.decrypt(sent[next] as Uint8Array))) as {
        op: string; frame?: Frame;
      };
      if (msg.op !== 'send_frame' || !msg.frame) continue;
      if (type === null || msg.frame.type === type) out.push(msg.frame);
    }
    return out;
  };
}

/** An ordinary published control record, so the channel has something to lose. */
export function controlRecord(seq: number): Frame {
  return {
    v: PROTO_V, channel: 'control', seq, ts: seq, type: 'models',
    content_type: 'application/json', body: { models: [] },
  };
}

/** What `connected()` set up for one `sent`/`conn` pair, so `sentFramesIn` and
 *  `deliverFrameTo` below can reach the transport and the server session
 *  without either being threaded through every call in a test. Keyed on both,
 *  because the two helpers are handed different halves of what a test already
 *  has in scope: `sentFramesIn` only ever sees `sent`, and `deliverFrameTo`
 *  only ever sees `conn`. */
const readerLinks = new WeakMap<
  object,
  { feed: (b: Uint8Array) => void; session: ReturnType<XXResponder['intoSession']>; reader: () => Frame[] }
>();

/** A ready `Conn` over a fake transport, for the read-queueing and preview
 *  suites (`conn-reads.test.ts`, `conn-preview.test.ts`) — thin sugar over `pairedConn`, which already does the handshake
 *  and the wiring this needs. `opts` reaches the constructor, so a test can
 *  pass `readAnswerTimeoutMs` the way every other deadline test does. */
export async function connected(
  opts: { readAnswerTimeoutMs?: number; previewAnswerTimeoutMs?: number } = {},
): Promise<{
  conn: Conn; sent: (Uint8Array | string)[]; events: ConnEvent[]; cache: TraceCache;
}> {
  const { conn, sent, events, cache, feed, serverSession } = pairedConn(opts);
  // No type filter: one cursor reads every frame this connection sends, and
  // the accessors below pick out the kind they are about. A cursor per kind
  // cannot work — the session's cipher state advances with every message, so
  // the second cursor to reach a message throws rather than skipping it.
  const link = { feed, session: serverSession, reader: readReader(sent, serverSession, null) };
  readerLinks.set(sent, link);
  readerLinks.set(conn, link);
  return { conn, sent, events, cache };
}

/** Every frame sent so far on a connection `connected()` set up, of every
 *  kind, cumulative across calls. This is the one cursor there can be, so a
 *  suite filters what it returns rather than reading `sent` itself. */
export function sentFramesIn(sent: (Uint8Array | string)[]): Frame[] {
  return readerLinks.get(sent)!.reader();
}

/** Delivers one frame to `conn` as the server would, whatever it is. */
export function deliverFrameTo(conn: Conn, frame: Frame): void {
  const link = readerLinks.get(conn)!;
  serverSend(link.feed, link.session, { op: 'frame', frame });
}

/** The bytes of a base64 string, for checking a signature a frame carries. */
export function fromB64(s: string): Uint8Array {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** A root card as the updater publishes one, with an argv and a cwd that
 *  only survive signing if they are signed exactly as they arrived. */
export const ROOT_CARD = {
  request_id: 'rr-1', model_id: 'tunel-a1', argv: ['sh', '-c', 'echo a\u202eb', ''], cwd: '/srv/odd dir',
  requested_at: 1, expires_at: 2,
};

/** The snapshot a card drawn from `ROOT_CARD` hands its approve control. */
export const SNAP = { request_id: ROOT_CARD.request_id, argv: ROOT_CARD.argv, cwd: ROOT_CARD.cwd };

/** A frame on `update`, the channel root cards and their results arrive on. */
export function rootFrame(seq: number, type: string, body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq, ts: 1, type, content_type: 'application/json', body };
}
