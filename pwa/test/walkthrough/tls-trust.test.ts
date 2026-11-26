import { afterEach, expect, test } from 'vitest';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { WebSocket } from 'ws';
import { binariesBuilt, startStack, type Stack } from './server.js';
import { walkthroughCanRun } from './prerequisites.js';

const stacks: Stack[] = [];
afterEach(() => { while (stacks.length) stacks.pop()!.stop(); });
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

runIf('two stack CAs verify HTTPS and WSS while an unrelated CA is refused', async () => {
  // Keep certificate verification enabled while each stack trusts its own issuer.
  const first = await startStack('tls-first'); stacks.push(first);
  const second = await startStack('tls-second'); stacks.push(second);
  expect(process.env.NODE_TLS_REJECT_UNAUTHORIZED).not.toBe('0');
  for (const stack of stacks) {
    const response = await fetch(`${stack.httpsUrl}/server-key`);
    expect(response.ok).toBe(true);
    await response.arrayBuffer();
    const socket = new WebSocket(`${stack.httpsUrl.replace('https:', 'wss:')}/ws`);
    try { await once(socket, 'open'); }
    finally { const closed = once(socket, 'close'); socket.terminate(); await closed; }
  }
  const wrongCA = readFileSync(path.join(second.dir, 'ca.crt'));
  await expect(new Promise<void>((resolve, reject) => {
    const request = https.get(`${first.httpsUrl}/server-key`, { ca: wrongCA, agent: false }, (response) => {
      response.resume(); resolve();
    });
    request.on('error', reject);
  })).rejects.toMatchObject({ code: 'UNABLE_TO_VERIFY_LEAF_SIGNATURE' });
}, 60_000);
