#!/usr/bin/env node
// Test-only executable used as `codex_bin` by the real-daemon walkthrough.
// It presents the already-supported fake app-server version to the no-turn
// transport probe, then passes a stable resident id only to fake-codex.mjs.
// Real Codex binaries and production launch commands never receive this env.
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

if (process.argv[2] === '--version') {
  process.stdout.write('codex-cli 0.157.0\n');
  process.exit(0);
}

const residentKey = process.env.FAKE_CODEX_RESIDENT_KEY || '';
// The control plane's own usage check starts `codex_bin` directly — no shim,
// so no resident and no key — with the lean argv `usage.rs` names
// (`app-server --disable hooks …`). That start is let through without an
// identity: it runs in a folder made for the one check and asks only
// `initialize` and `account/rateLimits/read`, so there is no thread to key.
const usageCheck = process.argv[2] === 'app-server' && process.argv.includes('--disable');
if (!residentKey && !usageCheck) {
  process.stderr.write('fake-codex-launcher: no explicit test-only resident identity\n');
  process.exit(2);
}

const appServer = fileURLToPath(new URL('./fake-codex.mjs', import.meta.url));
const child = spawn(process.execPath, [appServer, ...process.argv.slice(2)], {
  stdio: 'inherit',
  env: residentKey ? { ...process.env, FAKE_CODEX_RESIDENT_KEY: residentKey } : process.env,
  cwd: process.cwd(),
});
child.once('error', (error) => {
  process.stderr.write(`fake-codex-launcher: ${error.message}\n`);
  process.exit(2);
});
child.once('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
  } else {
    process.exit(code ?? 1);
  }
});
