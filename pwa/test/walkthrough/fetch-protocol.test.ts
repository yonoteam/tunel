// @vitest-environment jsdom
//
// The HTTP/1.1 dispatcher in `phone.ts` prevents an HTTP/2 failure observed
// under CPU contention on 10 November 2026: aborting dictation uploads could
// leave a worker allocating in native code without a bound. The failure is too
// rare for a regression test, so this checks its prerequisite instead: no TLS
// connection opened by fetch may negotiate `h2`. Both bundled and npm undici
// publish the ALPN result on the diagnostics channel.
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
      // Resolve the relative path against the stack origin through the installed fetch.
      const response = await fetch('/server-key');
      expect(response.ok).toBe(true);
      await response.arrayBuffer();
    } finally {
      diagnostics.unsubscribe('undici:client:connected', onConnected);
    }
    // Require a connection so the protocol assertion cannot pass on an empty list.
    expect(negotiated.length).toBeGreaterThan(0);
    expect(negotiated.every((protocol) => protocol === 'http/1.1'), `negotiated: ${JSON.stringify(negotiated)}`)
      .toBe(true);
  });
}, 60000);
