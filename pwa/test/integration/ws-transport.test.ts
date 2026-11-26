import { describe, it, expect } from 'vitest';
import { WebSocketServer } from 'ws';
import { wsTransport } from './ws-transport.js';

// Killing a daemon during teardown can reset its connections. Without an
// 'error' listener, EventEmitter rethrows the reset outside any assertion and
// fails the entire file. The transport must report it through `onClose`.
describe('the ws transport under a reset', () => {
  it('reports a mid-life reset as a close instead of throwing', async () => {
    const server = new WebSocketServer({ port: 0 });
    const port = (server.address() as { port: number }).port;
    const t = wsTransport(`ws://127.0.0.1:${port}`);
    const closed = new Promise<void>((res) => t.onClose(() => res()));

    // Use `resetAndDestroy` after connection. A plain `destroy()` sends FIN
    // and raises no client 'error', so it cannot detect a missing listener.
    await new Promise<void>((res) => server.once('connection', (_s, req) => {
      req.socket.resetAndDestroy();
      res();
    }));

    await expect(closed).resolves.toBeUndefined();
    server.close();
  });

  it('does not hang a send when the socket never opens', async () => {
    // Close the listener before connecting so refusal occurs without 'open'.
    // If only 'open' settles the promise, the send remains pending forever.
    const server = new WebSocketServer({ port: 0 });
    const port = (server.address() as { port: number }).port;
    await new Promise<void>((res) => server.close(() => res()));

    const t = wsTransport(`ws://127.0.0.1:${port}`);
    const closed = new Promise<void>((res) => t.onClose(() => res()));
    t.send(new Uint8Array([1, 2, 3]));
    await expect(closed).resolves.toBeUndefined();
  });
});
