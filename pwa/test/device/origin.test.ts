// The served app and pairing bundle must name the same origin. The app’s
// `connect-src 'self'` CSP in `crates/tunneld/src/app.rs` refuses a WebSocket
// elsewhere. jsdom does not enforce CSP, so the walkthrough alone cannot
// detect that mismatch.
import { test, expect, afterEach } from 'vitest';
import { startStack, binariesBuilt, type Stack } from '../walkthrough/server.js';

let live: Stack | null = null;
afterEach(() => { live?.stop(); live = null; });

const runIf = test.runIf(binariesBuilt);

runIf('serves the built app over https and pairs against that same origin', async () => {
  const stack = await startStack('origin');
  live = stack;

  const res = await fetch(`${stack.httpsUrl}/index.html`);
  expect(res.status).toBe(200);
  expect(res.headers.get('content-security-policy')).toContain("connect-src 'self'");

  const app = await fetch(`${stack.httpsUrl}/app.js`);
  expect(app.status).toBe(200);

  const pairUrl = stack.pairUrl();
  expect(pairUrl.startsWith(`${stack.httpsUrl}/#pair=`)).toBe(true);
  const frag = pairUrl.slice(pairUrl.indexOf('#pair=') + 6);
  const json = Buffer.from(frag.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8');
  const bundle = JSON.parse(json) as { ws_url: string; server_pub_hex: string; token: string };
  expect(bundle.ws_url).toBe(`${stack.httpsUrl.replace('https://', 'wss://')}/ws`);
  expect(bundle.server_pub_hex).toMatch(/^[0-9a-f]{64}$/);

  // Pairing tokens are single-use, so each bundle must get a fresh token.
  expect(stack.pairUrl()).not.toBe(pairUrl);
}, 60_000);
