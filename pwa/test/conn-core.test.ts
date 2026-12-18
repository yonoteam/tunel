import { describe, expect, it } from 'vitest';
import { Conn, type Transport } from '../src/connection/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';

function fixture() {
  const transport: Transport = { send: () => {}, onBinary: () => {}, onText: () => {}, onClose: () => {}, close: () => {} };
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => transport });
  // The core is private; reach it the way the request families will.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const inner = conn as any;
  inner.transport = transport;
  inner.session = { encrypt: (bytes: Uint8Array) => bytes };
  return { conn, inner };
}

describe('ConnCore', () => {
  it('the core reads Conn\'s deadlines at call time', () => {
    const { inner } = fixture();
    for (const name of ['writeAnswerTimeoutMs', 'previewAnswerTimeoutMs', 'approvalAckTimeoutMs', 'stopAckTimeoutMs']) {
      inner[name] = 0;
      expect(inner.core[name], name).toBe(0);
    }
  });

  it('a txSend replaced on the Conn is the one the core calls', () => {
    const { inner } = fixture();
    const seen: unknown[] = [];
    inner.txSend = (m: unknown) => seen.push(m);
    inner.core.txSend({ op: 'subscribe', channel: 'c', after_seq: 0, tail: 0 });
    expect(seen).toHaveLength(1);
  });

  it('the core sees the link come and go', () => {
    const { inner } = fixture();
    const core = inner.core;
    inner.session = null;
    expect(core.session).toBeNull();
    const session = { encrypt: (bytes: Uint8Array) => bytes };
    inner.session = session;
    expect(core.session).toBe(session);
  });
});
