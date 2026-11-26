/**
 * Connection tests control the server half of the Noise session to decrypt
 * client requests and encrypt replies over a fake transport.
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

export function pairedConn(opts: { readAnswerTimeoutMs?: number; writeAnswerTimeoutMs?: number; resolveAnswerTimeoutMs?: number;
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

// The cipher state advances per message. Decrypt each message once, in send
// order, and retain decoded messages across calls.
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
    /** The reader uses the shared cursor: decrypting only the newest entry would skip
     *  other request types and desynchronise the cipher state. */
    lastRangeRequest(): SentMsg | undefined {
      return drain().at(-1);
    },
    subscribes(): SentMsg[] {
      drain();
      return seen.filter((m) => m.op === 'subscribe');
    },
  };
}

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

/** Return cumulative frames in send order, filtered by type (`null` keeps
 *  all types). The cursor decrypts each message once. Re-reading from the
 *  start after another send, as reader scrubbing does, would fail with
 *  `invalid tag` because the cipher state has advanced. Unlike
 *  `lastSentFrame`, this supports tests with multiple sends. */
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

/** Seed control history so a test can detect lost records. */
export function controlRecord(seq: number): Frame {
  return {
    v: PROTO_V, channel: 'control', seq, ts: seq, type: 'models',
    content_type: 'application/json', body: { models: [] },
  };
}

/** Index the transport, session and shared reader by both `sent` and `conn`.
 *  This lets `sentFramesIn` and `deliverFrameTo` use their existing arguments
 *  without requiring every test call to pass the session and transport. */
const readerLinks = new WeakMap<
  object,
  { feed: (b: Uint8Array) => void; session: ReturnType<XXResponder['intoSession']>; reader: () => Frame[] }
>();

/** Read-queueing and preview tests share this connection's decrypt cursor.
 *  Constructor options allow tests to exercise request deadlines. */
export async function connected(
  opts: { readAnswerTimeoutMs?: number; previewAnswerTimeoutMs?: number } = {},
): Promise<{
  conn: Conn; sent: (Uint8Array | string)[]; events: ConnEvent[]; cache: TraceCache;
}> {
  const { conn, sent, events, cache, feed, serverSession } = pairedConn(opts);
  // Decrypt all frame types through one cursor, then filter. Separate
  // cursors would decrypt a message twice and fail as the cipher advances.
  const link = { feed, session: serverSession, reader: readReader(sent, serverSession, null) };
  readerLinks.set(sent, link);
  readerLinks.set(conn, link);
  return { conn, sent, events, cache };
}

/** Results accumulate across calls. Filter these decoded frames rather
 *  than decrypting `sent` again, which would desynchronise the cipher. */
export function sentFramesIn(sent: (Uint8Array | string)[]): Frame[] {
  return readerLinks.get(sent)!.reader();
}

export function deliverFrameTo(conn: Conn, frame: Frame): void {
  const link = readerLinks.get(conn)!;
  serverSend(link.feed, link.session, { op: 'frame', frame });
}

export function fromB64(s: string): Uint8Array {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** The bidi character, empty argument and space in the path detect changes
 *  to `argv` or `cwd` before signing the updater's card. */
export const ROOT_CARD = {
  request_id: 'rr-1', model_id: 'tunel-a1', argv: ['sh', '-c', 'echo a\u202eb', ''], cwd: '/srv/odd dir',
  requested_at: 1, expires_at: 2,
};

export const SNAP = { request_id: ROOT_CARD.request_id, argv: ROOT_CARD.argv, cwd: ROOT_CARD.cwd };

export function rootFrame(seq: number, type: string, body: unknown): Frame {
  return { v: PROTO_V, channel: 'update', seq, ts: 1, type, content_type: 'application/json', body };
}
