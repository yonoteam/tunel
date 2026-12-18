import { test, expect, vi, beforeAll, afterAll, onTestFailed } from 'vitest';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, existsSync, rmSync, openSync, closeSync, readFileSync } from 'node:fs';
import path from 'node:path';
import 'fake-indexeddb/auto';
import { Conn } from '../../src/connection/conn.js';
import { generateDeviceKeys } from '../../src/identity.js';
import { PROTO_V, type Frame } from '../../src/wire.js';
import { ResidentHistorySource } from '../../src/model/resident-history-source.js';
import { historyStatus } from '../../src/model/history.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from './ws-transport.js';
import { crossStackBinaries } from '../helpers/cross-stack-binaries.js';

const REPO = path.resolve(__dirname, '../../..');
const BIN = crossStackBinaries.tunneld;
const CPBIN = crossStackBinaries.controlPlane;
const RESIDENT_BIN = crossStackBinaries.resident;
const FAKE_CLAUDE = path.join(REPO, 'crates', 'tunel-cp', 'tests', 'fixtures', 'fake-claude.sh');
const HISTORY_CHANNELS = ['trace/history-probe', 'native-unattributed/history-probe'];
const HISTORY_LAST = 24;
const HISTORY_CAP_BYTES = 4096;
const tracePath = (channel: string) => path.join(dir, 'traces', `${channel.replace('/', '%2F')}.jsonl`);
const run = existsSync(BIN) && existsSync(CPBIN) && existsSync(RESIDENT_BIN);

let diagnosticFd: number;
let diagnosticPath: string;
function reportDiagnostics(): void {
  if (diagnosticPath && existsSync(diagnosticPath)) console.error(readFileSync(diagnosticPath, 'utf8'));
}
let daemon: ChildProcess, cp: ChildProcess, dir: string, url: string, serverPubHex: string, token: string, modelId: string;

beforeAll(async () => {
  if (!run) return;
  try {
    // Keep scratch in the checkout. Unique per-run directories prevent
    // concurrent runs from sharing a socket.
    mkdirSync(path.join(REPO, 'tmp', 't'), { recursive: true });
    dir = mkdtempSync(path.join(REPO, 'tmp', 't', 'pairing-'));
    // Keep diagnostics beside the disposable fixture, including on setup failure.
    diagnosticPath = `${dir}.log`;
    diagnosticFd = openSync(diagnosticPath, 'a');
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
    // Start `tunneld` first because it binds the socket the control plane
    // connects to.
    daemon = spawn(BIN, ['run', '--config', path.join(dir, 'tunneld.toml')], { stdio: ['ignore', 'ignore', 'pipe'] });
    // Read the address assigned to port 0 from the listener log. Choosing a
    // port before `tunneld` binds would race another process binding it.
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

    // Pairing is independent of disk policy, including on a constrained CI VM.
    const diskStats = path.join(dir, 'disk-stats.json');
    writeFileSync(diskStats, JSON.stringify({
      blocks: 100 * 1024 ** 3 / 4096, available: 90 * 1024 ** 3 / 4096,
      free: 90 * 1024 ** 3 / 4096, block_size: 4096,
    }));
    const cpEnv = { ...process.env, TUNEL_TEST_ONLY_DISK_STATS: diskStats };
    mkdirSync(path.join(dir, 'traces'));
    for (const channel of HISTORY_CHANNELS) {
      const records = Array.from({ length: HISTORY_LAST }, (_, i): Frame => ({
        v: PROTO_V, channel, seq: i + 1, ts: i + 1, type: 'trace',
        content_type: 'application/json', body: { text: 'history fixture '.repeat(30) },
      }));
      writeFileSync(tracePath(channel), records.map((record) => JSON.stringify(record) + '\n').join(''));
    }
    const cpToml = path.join(dir, 'cp.toml');
    writeFileSync(cpToml, [
      `registry_path = ${JSON.stringify(path.join(dir, 'registry-residents.json'))}`,
      `store_dir = ${JSON.stringify(path.join(dir, 'traces'))}`,
      `adapter_socket = ${JSON.stringify(path.join(dir, 'adapter.sock'))}`,
      `tunnel_socket = ${JSON.stringify(path.join(dir, 'cp.sock'))}`,
      `resident_bin = ${JSON.stringify(RESIDENT_BIN)}`,
      `claude_bin = ${JSON.stringify(FAKE_CLAUDE)}`,
      'heartbeat_ms = 200',
      `trace_cap_bytes = ${HISTORY_CAP_BYTES}`,
    ].join('\n'));
    // Use `--no-systemd` to run residents as child processes without a unit
    // manager. A resident must produce the trace because the real control
    // plane provides no synthetic trace source.
    cp = spawn(CPBIN, ['--config', cpToml, '--no-systemd', 'serve'], { stdio: ['ignore', diagnosticFd, diagnosticFd], env: cpEnv });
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
    ], { stdio: ['ignore', 'pipe', diagnosticFd], env: cpEnv }).toString().trim();

    token = execFileSync(BIN, ['issue-token', '--config', path.join(dir, 'tunneld.toml')]).toString().trim();
    serverPubHex = JSON.parse(execFileSync('cat', [path.join(dir, 'keys.json')]).toString()).noise_pub;
    url = `ws://${listening}/ws`;
  } catch (error) { reportDiagnostics(); throw error; }
});

// Attach the exit listener before killing the child to avoid missing exit.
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
  if (diagnosticFd !== undefined) closeSync(diagnosticFd);
  // Each run owns its scratch directory and must remove it on teardown.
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

test.runIf(run)('pairs and resumes against live daemons, reads front-pruned history, then STOPs', async () => {
  onTestFailed(reportDiagnostics);
  const keys = generateDeviceKeys();
  const cache = new TraceCache(64);
  const conn = new Conn({ keys, cache, connect: () => wsTransport(url) });
  const bundle = {
    token, server_pub_hex: serverPubHex, ws_url: url,
    wg_endpoint: '', wg_subnet_base: '10.7.0',
  };
  const state = await conn.pair(bundle);
  expect(state.deviceId).toBe(keys.deviceId);

  const conn2 = new Conn({ keys, cache, connect: () => wsTransport(url), rangeAnswerTimeoutMs: 3000 });
  const frames: unknown[] = [];
  const channel = `trace/${modelId}`;
  conn2.on((e) => { if (e.kind === 'frame' && e.frame.channel === channel) frames.push(e.frame.body); });
  await conn2.resume(state);
  // The subscription replays existing records and receives new ones live,
  // so await the first record regardless of when the resident emitted it.
  conn2.subscribe(channel, 'from-zero');
  await vi.waitFor(() => expect(frames.length, JSON.stringify(frames)).toBeGreaterThan(0),
    { timeout: 5000, interval: 25 });
  expect(frames[0], JSON.stringify(frames)).toMatchObject({ type: 'system', subtype: 'init' });

  for (const historyChannel of HISTORY_CHANNELS) {
    const floor = await vi.waitFor(() => {
      const lines = readFileSync(tracePath(historyChannel), 'utf8').trimEnd().split('\n');
      const first = (JSON.parse(lines[0]!) as Frame).seq;
      expect(first).toBeGreaterThan(1);
      expect(first).toBeLessThan(HISTORY_LAST);
      return first;
    }, { timeout: 5000, interval: 25 });
    conn2.subscribe(historyChannel, 'from-zero');
    await vi.waitFor(() => {
      expect(conn2.tailComplete(historyChannel)).toBe(true);
      expect(cache.frames(historyChannel).map((frame) => frame.seq))
        .toEqual(Array.from({ length: HISTORY_LAST - floor + 1 }, (_, index) => floor + index));
    }, { timeout: 5000, interval: 25 });
    const signal = new AbortController().signal;
    const pruned = await conn2.readHistoryPage(historyChannel, 1, floor, 0, signal);
    expect(pruned).toEqual({ kind: 'page', correlated: true, frames: [] });
    const source = new ResidentHistorySource(conn2, historyChannel, () => ({ floor: 1, newest: HISTORY_LAST }));
    const floorReply = await source.read({ direction: 'older', at: floor }, signal);
    expect(floorReply).toEqual({ kind: 'edge', edge: 'floor', records: [] });
    const waiting = { demand: null, newest: true, floor: false };
    expect(historyStatus(waiting)).toBeNull();
    expect(historyStatus({ ...waiting, floor: true })).toBe('Start of available history.');
    const surviving = await conn2.readHistoryPage(historyChannel, 1, HISTORY_LAST + 1, 0, signal);
    expect(surviving).toMatchObject({
      kind: 'page', correlated: true,
      frames: Array.from({ length: HISTORY_LAST - floor + 1 }, (_, index) => ({
        channel: historyChannel, seq: floor + index,
      })),
    });
  }

  conn2.subscribe('control', 'live');
  let acked = false;
  conn2.on((e) => { if (e.kind === 'frame' && e.frame.type === 'stop_ack') acked = true; });
  // The init trace can arrive before the separate malformed harness line.
  await vi.waitFor(() => expect(readFileSync(diagnosticPath, 'utf8')).toContain('harness emitted a line that is not valid JSON:'),
    { timeout: 5000, interval: 25 });
  conn2.sendStop(modelId);
  await vi.waitFor(() => expect(acked, JSON.stringify(frames)).toBe(true),
    { timeout: 5000, interval: 25 });
  conn2.dispose();
  const diagnostics = readFileSync(diagnosticPath, 'utf8');
  expect(diagnostics, 'full child diagnostics').toMatch(/\bWARN\b[^\n]*unmanaged --no-systemd development mode: no shared resident safety boundary is established/);
  expect(diagnostics, 'full child diagnostics').toMatch(/\bWARN\b[^\n]*harness emitted a line that is not valid JSON:/);
  for (const line of diagnostics.split('\n').filter((line) => /\bWARN\b/.test(line))) {
    expect(line, diagnostics).toMatch(/unmanaged --no-systemd development mode: no shared resident safety boundary is established|harness emitted a line that is not valid JSON: expected ident at line 1 column 2: "not json at all"/);
  }
}, 15000);
