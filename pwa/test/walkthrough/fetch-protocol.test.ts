// @vitest-environment jsdom
//
// The protocol a walkthrough phone's fetch negotiates with the stack's
// `tunneld`, observed rather than assumed.
//
// `phone.ts` installs an HTTP/1.1-only dispatcher because Node's fetch over
// HTTP/2 could leave a worker spinning in native code, allocating without
// bound, after dictation aborted its uploads
// (seen on 10 November 2026). That failure is rare
// and needs CPU contention, so it cannot be the test. What can is the
// precondition it needs: an `h2` connection. This reads the ALPN protocol off
// every TLS connection the fetch layer opens, from undici's own diagnostics
// channel, which Node's bundled fetch and the npm package both publish on.
import { test, expect } from 'vitest';
import diagnostics from 'node:diagnostics_channel';
import type { TLSSocket } from 'node:tls';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

runIf("the phone's fetch to the stack negotiates HTTP/1.1, never h2", async () => {
  await story('fetch-protocol', async (stack) => {
    const negotiated: (string | false | null)[] = [];
    const onConnected = (message: unknown): void => {
      const socket = (message as { socket?: Partial<TLSSocket> }).socket;
      negotiated.push(socket?.alpnProtocol ?? null);
    };
    diagnostics.subscribe('undici:client:connected', onConnected);
    try {
      const phone = new Phone(stack);
      await phone.open();
      // The app's own route, through the fetch the phone installed: a relative
      // path resolved against the stack's HTTPS origin, as a page would.
      const response = await fetch('/server-key');
      expect(response.ok).toBe(true);
      await response.arrayBuffer();
    } finally {
      diagnostics.unsubscribe('undici:client:connected', onConnected);
    }
    // At least one connection was seen, so an empty list cannot pass as
    // "nothing negotiated h2".
    expect(negotiated.length).toBeGreaterThan(0);
    expect(negotiated.every((protocol) => protocol === 'http/1.1'), `negotiated: ${JSON.stringify(negotiated)}`)
      .toBe(true);
  });
}, 60000);
