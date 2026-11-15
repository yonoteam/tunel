import WebSocket from 'ws';
import type { Transport } from '../../src/conn.js';

export function wsTransport(url: string): Transport {
  const ws = new WebSocket(url);
  (ws as unknown as { binaryType: string }).binaryType = 'arraybuffer';
  const bin: ((b: Uint8Array) => void)[] = [];
  const closeCbs: (() => void)[] = [];
  // `ws` inherits EventEmitter's rule that an 'error' with no listener is
  // rethrown, and a connection that is refused or reset raises one. With no
  // listener at all that throw escapes the transport and fails the whole
  // vitest file as an unhandled error — no failing assertion, no test named,
  // which is the hardest kind of red gate to attribute to its cause. Settling
  // `open` on it does two jobs at once: it is the listener, and it releases
  // every send that would otherwise await a promise which can never resolve,
  // turning a silent hang back into an ordinary failure. The close callbacks
  // are left to 'close', which `ws` emits after a failed connect anyway.
  const open = new Promise<void>((res) => {
    ws.once('open', () => res());
    ws.once('error', () => res());
  });
  ws.on('message', (data: ArrayBuffer, isBinary: boolean) => {
    if (isBinary) for (const cb of bin) cb(new Uint8Array(data));
  });
  ws.on('close', () => { for (const cb of closeCbs) cb(); });
  return {
    send: (d) => { void open.then(() => ws.send(d)); },
    onBinary: (cb) => bin.push(cb),
    onText: () => {},
    onClose: (cb) => closeCbs.push(cb),
    close: () => ws.close(),
  };
}
