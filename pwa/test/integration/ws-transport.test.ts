import { describe, it, expect } from 'vitest';
import { WebSocketServer } from 'ws';
import { wsTransport } from './ws-transport.js';

/// A peer that resets rather than closing is the shape a daemon killed during
/// teardown produces. Before this transport listened for 'error', that reset
/// reached EventEmitter's rethrow and failed the whole vitest file with no
/// failing assertion and no story named — which is the hardest kind of red
/// gate to attribute. These assert the transport survives it and reports it
/// the only way anything above cares about: as a close.
describe('the ws transport under a reset', () => {
  it('reports a mid-life reset as a close instead of throwing', async () => {
    const server = new WebSocketServer({ port: 0 });
    const port = (server.address() as { port: number }).port;
    const t = wsTransport(`ws://127.0.0.1:${port}`);
    const closed = new Promise<void>((res) => t.onClose(() => res()));

    // Wait until the server has the connection, then send a TCP reset. It has
    // to be `resetAndDestroy`: a plain `destroy()` sends FIN, which the client
    // reads as an orderly close and which raises no 'error' at all — this test
    // passed against the unfixed transport until that was corrected.
    await new Promise<void>((res) => server.once('connection', (_s, req) => {
      req.socket.resetAndDestroy();
      res();
    }));

    await expect(closed).resolves.toBeUndefined();
    server.close();
  });

  it('does not hang a send when the socket never opens', async () => {
    // Nothing is listening on this port, so the connection is refused before
    // 'open' ever fires. A transport that only settles `open` on 'open' leaves
    // this send awaiting for ever, turning a loud failure into a silent hang.
    const server = new WebSocketServer({ port: 0 });
    const port = (server.address() as { port: number }).port;
    await new Promise<void>((res) => server.close(() => res()));

    const t = wsTransport(`ws://127.0.0.1:${port}`);
    const closed = new Promise<void>((res) => t.onClose(() => res()));
    t.send(new Uint8Array([1, 2, 3]));
    await expect(closed).resolves.toBeUndefined();
  });
});
