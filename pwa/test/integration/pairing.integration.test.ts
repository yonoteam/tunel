import { test, expect, vi, beforeAll, afterAll } from 'vitest';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, existsSync, rmSync } from 'node:fs';
import path from 'node:path';
import 'fake-indexeddb/auto';
import { Conn } from '../../src/conn.js';
import { generateDeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from './ws-transport.js';
import { crossStackBinaries } from '../helpers/cross-stack-binaries.js';

const REPO = path.resolve(__dirname, '../../..');
const BIN = crossStackBinaries.tunneld;
const CPBIN = crossStackBinaries.controlPlane;
const RESIDENT_BIN = crossStackBinaries.resident;
const FAKE_CLAUDE = path.join(REPO, 'crates', 'tunel-cp', 'tests', 'fixtures', 'fake-claude.sh');
const run = existsSync(BIN) && existsSync(CPBIN) && existsSync(RESIDENT_BIN);

let daemon: ChildProcess, cp: ChildProcess, dir: string, url: string, serverPubHex: string, token: string, modelId: string;

beforeAll(async () => {
  if (!run) return;
  // Project-owned scratch under the checkout's ignored `tmp/`, never a system
  // temp path. Named fresh per run, so two runs cannot share a socket.
  mkdirSync(path.join(REPO, 'tmp'), { recursive: true });
  dir = mkdtempSync(path.join(REPO, 'tmp', 'pairing-'));
  // Provision CA/TLS/wg/VAPID into `dir`.
  execFileSync(BIN, ['provision', '--host', '127.0.0.1', '--out-dir', dir]);
  const cfg = `
listen = "127.0.0.1:0"
unix_socket = "${dir}/cp.sock"
keys_path = "${dir}/keys.json"
registry_path = "${dir}/registry.json"
vapid_key_path = "${dir}/vapid.pem"
ca_cert_path = "${dir}/ca.crt"
ws_url_hint = "wss://127.0.0.1/ws"
http_listen = "127.0.0.1:0"
tls_cert_path = "${dir}/tls.crt"
tls_key_path = "${dir}/tls.key"
https_listen = "127.0.0.1:0"
pwa_dir = "${dir}"
# Explicitly off. An absent key means the peer check is ON at
# "tunel-cp.service", which is right for a real server and impossible here:
# this stack runs the control plane as a plain child of the test runner, whose
# cgroup names no unit, so every connection on cp.sock would be refused and no
# frame would ever arrive.
cp_peer_check = false
[wg]
server_pub = "AAAA"
endpoint = "127.0.0.1:51820"
`;
  writeFileSync(path.join(dir, 'tunneld.toml'), cfg);
  // tunneld binds the tunnel socket; the control plane only dials it, so it
  // has to be listening first.
  daemon = spawn(BIN, ['run', '--config', path.join(dir, 'tunneld.toml')], { stdio: ['ignore', 'ignore', 'pipe'] });
  // The listener binds port 0 and the address it got is read back from the
  // line announcing it: a port picked here and bound by tunneld later could
  // be taken in between, and a fixed one by anything already holding it.
  let said = '';
  daemon.stderr!.on('data', (chunk: Buffer) => { said += chunk.toString('utf8'); });
  const listening = await vi.waitFor(() => {
    if (daemon.exitCode !== null) throw new Error(`tunneld exited (${daemon.exitCode}): ${said}`);
    const line = said.replace(/\x1b\[[0-9;]*m/g, '').split('\n').find((l) => l.includes('tunneld listening'));
    expect(line, 'tunneld says it is listening').toBeDefined();
    const addr = /addr=(127\.0\.0\.1:\d+)/.exec(line!)?.[1];
    expect(addr, `the listening line names its address: ${line}`).toBeDefined();
    return addr!;
  }, { timeout: 4000, interval: 25 });

  const cpToml = path.join(dir, 'cp.toml');
  writeFileSync(cpToml, [
    `registry_path = ${JSON.stringify(path.join(dir, 'registry-residents.json'))}`,
    `store_dir = ${JSON.stringify(path.join(dir, 'traces'))}`,
    `adapter_socket = ${JSON.stringify(path.join(dir, 'adapter.sock'))}`,
    `tunnel_socket = ${JSON.stringify(path.join(dir, 'cp.sock'))}`,
    `resident_bin = ${JSON.stringify(RESIDENT_BIN)}`,
    `claude_bin = ${JSON.stringify(FAKE_CLAUDE)}`,
    'heartbeat_ms = 200',
  ].join('\n'));
  // `--no-systemd`: residents run as plain child processes, so this test
  // needs no systemd unit manager. The real control plane has no synthetic
  // trace source, so a resident is started below to produce one.
  cp = spawn(CPBIN, ['--config', cpToml, '--no-systemd', 'serve'], { stdio: 'inherit' });
  await vi.waitFor(() => {
    expect(existsSync(path.join(dir, 'adapter.sock')), 'the control plane is listening for residents').toBe(true);
  }, { timeout: 4000, interval: 25 });

  const projectDir = path.join(dir, 'proj');
  const mandatePath = path.join(projectDir, 'agents', 'mandate.md');
  mkdirSync(path.join(projectDir, 'agents'), { recursive: true });
  writeFileSync(mandatePath, 'say hello');
  modelId = execFileSync(CPBIN, [
    '--config', cpToml, '--no-systemd', 'start',
    '--dir', projectDir, '--mandate', mandatePath,
  ]).toString().trim();

  token = execFileSync(BIN, ['issue-token', '--config', path.join(dir, 'tunneld.toml')]).toString().trim();
  serverPubHex = JSON.parse(execFileSync('cat', [path.join(dir, 'keys.json')]).toString()).noise_pub;
  url = `ws://${listening}/ws`;
});

// Resolves when `child` has exited. The listener is attached before the kill,
// so an exit between the two cannot be missed.
function exited(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
  return new Promise((resolve) => { child.once('exit', () => resolve()); });
}

afterAll(async () => {
  // Both daemons write into `dir` while they shut down. Removing it before
  // they have exited races those writes and fails with ENOTEMPTY.
  const children = [daemon, cp].filter((c): c is ChildProcess => c !== undefined);
  const gone = children.map(exited);
  for (const child of children) child.kill();
  await Promise.all(gone);
  // One directory per run under the checkout's tmp/; nothing else removes it.
  if (dir) rmSync(dir, { recursive: true, force: true });
});

test('pairing integration selects every binary from the gate-provided debug directory', () => {
  const debugDir = process.env.TUNEL_CARGO_DEBUG_DIR ?? path.join(REPO, 'target', 'debug');
  expect([BIN, CPBIN, RESIDENT_BIN]).toEqual([
    path.join(debugDir, 'tunneld'),
    path.join(debugDir, 'tunel-cp'),
    path.join(debugDir, 'tunel-resident'),
  ]);
});

test.runIf(run)('pairs (PoP) and resumes against a live tunneld, then STOPs', async () => {
  const keys = generateDeviceKeys();
  const cache = new TraceCache(64);
  const conn = new Conn({ keys, cache, connect: () => wsTransport(url) });
  const bundle = {
    token, server_pub_hex: serverPubHex, ws_url: url,
    wg_endpoint: '', wg_subnet_base: '10.7.0',
  };
  const state = await conn.pair(bundle);
  expect(state.deviceId).toBe(keys.deviceId);

  const conn2 = new Conn({ keys, cache, connect: () => wsTransport(url) });
  const frames: number[] = [];
  const channel = `trace/${modelId}`;
  conn2.on((e) => { if (e.kind === 'frame' && e.frame.channel === channel) frames.push(e.frame.seq); });
  await conn2.resume(state);
  // Whatever the resident has already reported is replayed and anything later
  // arrives live on the same subscription, so this waits for the first record.
  conn2.subscribe(channel, 'from-zero');
  await vi.waitFor(() => expect(frames.length, 'a trace record reaches the phone').toBeGreaterThan(0),
    { timeout: 5000, interval: 25 });

  // Signed STOP acked by the real control plane on control.
  conn2.subscribe('control', 'live');
  let acked = false;
  conn2.on((e) => { if (e.kind === 'frame' && e.frame.type === 'stop_ack') acked = true; });
  conn2.sendStop(modelId);
  await vi.waitFor(() => expect(acked, 'the control plane acks the stop').toBe(true),
    { timeout: 5000, interval: 25 });
  conn2.dispose();
}, 15000);
