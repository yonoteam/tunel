// The stack has to serve the real bundle at an origin a real browser can
// load, and the pairing bundle it hands out has to name that same origin.
// A different origin is not a detail: the app ships under `connect-src
// 'self'` (crates/tunneld/src/app.rs), so a browser refuses a WebSocket to
// anywhere else. jsdom implements no CSP, which is why nothing has noticed.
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

  // The bundle the phone is handed must dial the origin it loaded from.
  const pairUrl = stack.pairUrl();
  expect(pairUrl.startsWith(`${stack.httpsUrl}/#pair=`)).toBe(true);
  const frag = pairUrl.slice(pairUrl.indexOf('#pair=') + 6);
  const json = Buffer.from(frag.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8');
  const bundle = JSON.parse(json) as { ws_url: string; server_pub_hex: string; token: string };
  expect(bundle.ws_url).toBe(`${stack.httpsUrl.replace('https://', 'wss://')}/ws`);
  expect(bundle.server_pub_hex).toMatch(/^[0-9a-f]{64}$/);

  // Single-use: two calls must not hand out the same token.
  expect(stack.pairUrl()).not.toBe(pairUrl);
}, 60_000);
