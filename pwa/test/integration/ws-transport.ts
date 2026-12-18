import WebSocket from 'ws';
import type { Transport } from '../../src/connection/conn.js';

export function wsTransport(url: string): Transport {
  const ws = new WebSocket(url);
  (ws as unknown as { binaryType: string }).binaryType = 'arraybuffer';
  const bin: ((b: Uint8Array) => void)[] = [];
  const closeCbs: (() => void)[] = [];
  // Refused or reset connections emit 'error'. Without a listener,
  // EventEmitter rethrows it outside any assertion and fails the test file.
  // Resolve `open` on error too, so sends cannot remain pending forever.
  // Invoke close callbacks only on 'close', which `ws` emits after failure.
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
