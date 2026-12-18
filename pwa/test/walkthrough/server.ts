// Boot real daemons and residents with a fake harness in project scratch.
// A fake control plane would not reproduce the server defects these
// walkthroughs test through the phone.
import { createHash } from 'node:crypto';
import { execFileSync, spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { appendFileSync, mkdirSync, writeFileSync, readFileSync, readlinkSync, linkSync, existsSync, rmSync, openSync } from 'node:fs';
import net from 'node:net';
import tls from 'node:tls';
import path from 'node:path';
import { crossStackBinaries } from '../helpers/cross-stack-binaries.js';
import { Conn } from '../../src/connection/conn.js';
import { generateDeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from '../integration/ws-transport.js';
import type { Frame } from '../../src/wire.js';
import {
  diskObservationPublished,
  killAndWaitForExit,
  residentModelId,
  spawnWithDiskAdmissionLease,
} from './server-process.js';

// Each generated CA is trusted only by this test worker. Keep platform roots
// and earlier stacks' roots so two coexisting stacks still verify normally.
// Child processes and browser contexts retain their own trust configuration.

const REPO = path.resolve(__dirname, '../../..');
const TUNNELD = crossStackBinaries.tunneld;
const CP = crossStackBinaries.controlPlane;
const RESIDENT = crossStackBinaries.resident;
const FAKE_UPDATER = crossStackBinaries.fakeUpdater;
/** Override `usage.rs`'s `CACHE_MS` through `TUNEL_TEST_USAGE_CACHE_MS` so an
 * immediate "Check again" remains cached under gate load, while expiry is
 * short enough for a story to await. */
export const USAGE_CACHE_MS = 10_000;

/** Shared with the phone fixture: a wait expiring means the resident never
 * spoke, rather than that a launch acknowledgement arrived too soon. */
export const RESIDENT_START_WAIT_MS = 30_000;

/** Enable an extra found-process scan only for `foundScan` stories. Under
 * `--no-systemd`, each scan reads every process stat file under `/proc` once
 * per resident. Other stacks retain one scan per sweep, as production does. */
export const FOUND_SCAN_MS = 500;

// Use this executable for `claude_bin` and terminal-holder fixtures. The
// control plane matches the filename in `argv[0]`, so the fixture re-execs
// under its basename. Without that re-exec a bash script has `bash` there,
// the scan misses every fixture holder, and second-writer refusal is untested.
export const FAKE_HARNESS = path.join(__dirname, 'fixtures', 'fake-harness.sh');

/** The fake `codex_bin` reports the supported no-turn version, derives a
 * stable key from the parent shim's `--model-id`, and passes it only to the
 * fake app-server. The protocol peer is `fixtures/fake-codex.mjs`.
 *
 * Unlike `FAKE_HARNESS`, this launcher remains `node` in `argv[0]`. The
 * exact-session scan also requires the full session ID argument. Real
 * `codex resume` through the picker or `--last` omits that argument and
 * cannot satisfy that match. The control plane documents this limitation
 * at `session_in_use` rather than claiming exact-session protection.
 * Keeping `node` loses no coverage of those launches under the exact-ID
 * rule. A fixture re-exec must not imply stronger holder detection than
 * production provides. */
export const FAKE_CODEX = path.join(__dirname, 'fixtures', 'fake-codex-launcher.mjs');

/** Start the fake root WireGuard helper only for `fakeTunnelAddresses`.
 * Invoke Node directly, as for the updater, without an execute bit or build. */
const FAKE_WG_HELPER = path.join(__dirname, 'fixtures', 'fake-wg-helper.mjs');
const FAKE_ASR = path.join(__dirname, 'fixtures', 'fake-asr.mjs');
const FAKE_OLLAMA = path.join(__dirname, 'fixtures', 'fake-ollama.mjs');
/** Refuse connections immediately when no fake Ollama was requested. Using
 * the shipped address could reach the developer's real Ollama instance. */
const NO_OLLAMA_URL = 'http://127.0.0.1:1';

export type FakeAsrMode = 'ordinary' | 'no-speech' | 'busy' | 'hung-final' | 'held' | 'ignore-cancel';
export interface FakeAsrJournalEntry {
  at: number; mode: FakeAsrMode; ingress_id?: string;
  kind: 'start' | 'append' | 'finish' | 'cancel' | 'partial-sent' | 'final-sent'
    | 'late-attempt' | 'late-sent' | 'late-rejected' | 'closed' | 'protocol-error';
  sequence?: number | null; bytes?: number; active_count?: number;
}
export interface FakeAsrState {
  next_mode: FakeAsrMode;
  active: { ingress_id: string; mode: FakeAsrMode; finished: boolean }[];
  closed: string[];
}

/** Expose this helper for framing and failure tests. */
export async function fakeAsrControl(
  socketPath: string,
  command: Record<string, unknown>,
  deadlineMs = 5_000,
): Promise<Record<string, unknown>> {
  return await new Promise((resolve, reject) => {
    const socket = net.connect(socketPath);
    let buffered = '';
    let settled = false;
    const finish = (error?: Error, value?: Record<string, unknown>) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      socket.destroy();
      if (error) reject(error); else resolve(value!);
    };
    const timer = setTimeout(() => finish(new Error('fake ASR control timed out')), deadlineMs);
    socket.on('connect', () => socket.write(`${JSON.stringify(command)}\n`));
    socket.on('data', (chunk) => {
      buffered += chunk.toString('utf8');
      const newline = buffered.indexOf('\n');
      if (newline < 0) return;
      let reply: Record<string, unknown>;
      try { reply = JSON.parse(buffered.slice(0, newline)) as Record<string, unknown>; }
      catch { finish(new Error('fake ASR control returned malformed JSON')); return; }
      if (reply.ok !== true) { finish(new Error('fake ASR control refused the command')); return; }
      finish(undefined, reply);
    });
    socket.on('end', () => finish(new Error('fake ASR control closed without a complete reply')));
    socket.on('error', (error) => finish(error));
  });
}

/** The daemon and helper share the fake address prefix. Avoid the
 * installer's `10.7.0.` subnet so logs cannot suggest a test touched the real
 * tunnel. Export it so tests can choose addresses outside the fake subnet. */
export const TEST_TUNNEL_ADDRESS_BASE = '10.99.0.';

/** The walkthrough skips without debug binaries, as the pairing integration
 * test does, unless the caller requires walkthrough prerequisites. */
export const binariesBuilt = existsSync(TUNNELD) && existsSync(CP) && existsSync(RESIDENT);

/** The built app every stack serves as `pwa_dir`, and whose presence
 * `deviceReady()` checks. `TUNEL_DEVICE_DIST` names another build's `dist`
 * directory, so a replay can serve the build a recording was made on. */
export const DEVICE_DIST = path.resolve(process.env.TUNEL_DEVICE_DIST ?? path.join(REPO, 'pwa', 'dist'));

/** The store's file for `channel`, by the injective channel-to-filename
 * mapping of `file_for` in `crates/tunel-cp/src/store.rs`. */
export function channelFile(traceDir: string, channel: string): string {
  const flat = [...Buffer.from(channel)].map((b) => {
    const c = String.fromCharCode(b);
    return /[A-Za-z0-9_-]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
  }).join('');
  return path.join(traceDir, `${flat}.jsonl`);
}

/** Scratch stays under the main repository to fit AF_UNIX path limits.
 * The checkout hash separates worktrees and the invocation ID prevents a
 * daemon left by an interrupted run reconnecting to a later run's sockets.
 * An explicit root allows evidence runs to retain earlier artifacts. */
const configuredScratch = process.env.TUNEL_WALKTHROUGH_SCRATCH_ROOT;
export function scratchRootForRun(
  repoRoot: string,
  configured: string | undefined,
  deviceRun: boolean,
  runId = process.pid.toString(36),
): string {
  if (!configured) {
    let commonRepoRoot = repoRoot;
    try {
      const commonDir = execFileSync(
        'git',
        ['rev-parse', '--path-format=absolute', '--git-common-dir'],
        { cwd: repoRoot, encoding: 'utf8' },
      ).trim();
      commonRepoRoot = path.dirname(commonDir);
    } catch {
      // A source archive has no Git metadata. Keep its scratch local.
    }
    // Keep a fixed-width suffix to fit AF_UNIX and the control plane's
    // restricted synthetic MCP scratch namespace. Hash both checkout and
    // invocation without broadening the authorized path.
    const invocation = createHash('sha256')
      .update(path.resolve(repoRoot))
      .update('\0')
      .update(runId)
      .digest('hex')
      .slice(0, 8);
    const gate = deviceRun ? 'device' : 'walkthrough';
    return path.join(commonRepoRoot, 'tmp', 't', `${gate}-${invocation}`);
  }

  const base = path.resolve(repoRoot, configured);
  // Configured evidence roots refuse collisions. Use a compact sibling for
  // device tests: adding `/device` exceeded this host's SUN_LEN for sockets
  // under story directories. Prefixing the basename keeps the gates separate.
  return deviceRun
    ? path.join(path.dirname(base), `d${path.basename(base)}`)
    : base;
}

const SCRATCH = scratchRootForRun(
  REPO,
  configuredScratch,
  process.env.TUNEL_RUN_DEVICE === '1',
);

// Avoid the ephemeral range: between probe release and daemon bind, the
// kernel can assign an ephemeral port to an outgoing connection. A full
// gate failed with "Address already in use" under that ordering. Below
// the range only an explicit bind can collide.
function ephemeralFloor(): number {
  try {
    const low = Number(readFileSync('/proc/sys/net/ipv4/ip_local_port_range', 'utf8').trim().split(/\s+/)[0]);
    if (Number.isSafeInteger(low) && low > 2048) return low;
  } catch { /* not Linux: fall through */ }
  return 32768;
}

// Browsers refuse navigation to a fixed set of ports associated with unsafe
// protocols. WebKit's set reaches through 10080; a device gate once selected
// exactly that otherwise-free port and the browser rejected the URL before it
// contacted tunneld. Keep browser-facing fixtures in a known-safe band rather
// than trying to duplicate each browser engine's evolving denylist.
export const BROWSER_FIXTURE_PORT_FLOOR = 11000;

const TUNNEL_PORT_TRIES = 50;

function* randomTunnelPorts(floor: number): Generator<number> {
  for (let attempt = 0; attempt < TUNNEL_PORT_TRIES; attempt++) {
    yield BROWSER_FIXTURE_PORT_FLOOR
      + Math.floor(Math.random() * (floor - BROWSER_FIXTURE_PORT_FLOOR));
  }
}

/** Claim before probing: another stack's selected but unbound port still
 * probes as free. Return with the claim retained, or release and skip a
 * candidate whose bind fails. */
async function listenBelowEphemeral(
  server: net.Server,
  taken: number[],
  candidates: Iterator<number>,
  claimDir: string,
  appClaimDir: string,
  floor: number,
  tried: { count: number },
): Promise<number> {
  for (let next = candidates.next(); !next.done; next = candidates.next()) {
    tried.count++;
    const port = next.value;
    if (taken.includes(port)) continue;
    if (!claimPort(port, claimDir)) continue;
    // After this claim, so an app range claimed at the same moment sees it.
    if (appClaimHolds(port, appClaimDir)) {
      unclaimPort(port, claimDir);
      continue;
    }
    const bound = await new Promise<boolean>((resolve) => {
      server.once('error', () => resolve(false));
      server.listen(port, '127.0.0.1', () => resolve(true));
    });
    if (bound) return port;
    unclaimPort(port, claimDir);
  }
  // Distinguish exhausted or stale claims from occupied ports in diagnostics.
  throw new Error(`no free, unclaimed tunnel port below the ephemeral floor ${floor} `
    + `after ${tried.count} candidates tried; claims in ${claimDir}`);
}

type PortOpts = {
  /** Override random selection with a deterministic candidate sequence. */
  candidates?: readonly number[];
  claimDir?: string;
  /** App range claims a tunnel port must avoid. Tests isolate them. */
  appClaimDir?: string;
};

/** Claim browser-safe ports before probing them. Close probe sockets on
 * return, but retain claims until `releaseTunnelPorts` so other stacks cannot
 * select them before the daemon binds. Release partial allocations on
 * failure. The helper `claimPort` can replace claims from exited processes. */
export function freeDistinctPorts(count: 2, opts?: PortOpts): Promise<[number, number]>;
export function freeDistinctPorts(count: number, opts?: PortOpts): Promise<number[]>;
export async function freeDistinctPorts(count: number, opts: PortOpts = {}): Promise<number[]> {
  if (!Number.isSafeInteger(count) || count < 1) {
    throw new RangeError('a port reservation count must be a positive integer');
  }
  const floor = ephemeralFloor();
  if (floor <= BROWSER_FIXTURE_PORT_FLOOR) {
    throw new Error(
      `ephemeral port floor ${floor} leaves no browser-safe fixture range`,
    );
  }
  const candidates = opts.candidates
    ? opts.candidates[Symbol.iterator]()
    : randomTunnelPorts(floor);
  const claimDir = opts.claimDir ?? TUNNEL_PORT_CLAIMS;
  const appClaimDir = opts.appClaimDir ?? APP_PORT_CLAIMS;
  mkdirSync(claimDir, { recursive: true });
  const servers: net.Server[] = [];
  const ports: number[] = [];
  const tried = { count: 0 };
  let picked = false;
  try {
    for (let i = 0; i < count; i++) {
      const server = net.createServer();
      servers.push(server);
      ports.push(await listenBelowEphemeral(server, ports, candidates, claimDir, appClaimDir, floor, tried));
    }
    picked = true;
    return ports;
  } finally {
    if (!picked) releaseTunnelPorts(ports, claimDir);
    await Promise.all(servers.map((server) => new Promise<void>((resolve) => {
      if (!server.listening) {
        resolve();
        return;
      }
      server.close(() => resolve());
    })));
  }
}


/** Mirror `proto::app::APP_PORTS` and `APP_LOOPBACK_OFFSET`. The deployed
 * server binds public ports on the tunnel address and their offset partners
 * on loopback when an app opens. See `reserveAppPortRange` for collision risks. */
const COMPILED_APP_PORTS = { lo: 8600, hi: 8799 } as const;
export const APP_LOOPBACK_OFFSET = 10000;

/** Both gates share one PID claim file per port beside their scratch roots.
 * Walkthrough and device workers can otherwise select the same loopback ports. */
const APP_PORT_CLAIMS = path.join(path.dirname(SCRATCH), 'app-port-claims');

/** Pass the claimed contiguous range to both daemons as `TUNEL_TEST_APP_PORTS`. */
export interface AppPortRange {
  lo: number;
  hi: number;
  /** Release is idempotent. */
  release(): void;
}

function pidAlive(pid: number): boolean {
  if (!Number.isSafeInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    // EPERM is a live process that belongs to someone else.
    return (e as NodeJS.ErrnoException).code === 'EPERM';
  }
}

function claimHolder(file: string): number | null {
  let text: string;
  try { text = readFileSync(file, 'utf8').trim(); } catch { return null; }
  if (!/^[1-9][0-9]*$/.test(text)) return null;
  return Number(text);
}

/** Publish claim contents atomically by writing a private file and hard-linking
 * it to the port name. An existing name fails with `EEXIST`. Exclusive create
 * followed by write allowed racing readers to interpret an empty file as
 * unclaimed. Treat a claim without a PID as held for the same reason.
 *
 * Replace claims from exited writers. Two workers can still read the same
 * dead claim and each remove it, with the second removing the first's new
 * claim. This requires a dead claim and two takers within a window estimated
 * to last microseconds. If both report success, one app is refused
 * `port-unavailable`, visibly failing the story rather than silently passing.
 * The `dir` override allows isolated tests in `ports.test.ts`. */
export function claimPort(port: number, dir: string = APP_PORT_CLAIMS): boolean {
  const file = path.join(dir, String(port));
  const tmp = path.join(dir, `.${port}.${process.pid}.${Math.random().toString(36).slice(2)}.tmp`);
  writeFileSync(tmp, String(process.pid));
  try {
    for (let attempt = 0; attempt < 2; attempt++) {
      try {
        linkSync(tmp, file);
        return true;
      } catch (e) {
        if ((e as NodeJS.ErrnoException).code !== 'EEXIST') throw e;
        const holder = claimHolder(file);
        if (holder === null || pidAlive(holder)) return false;
        rmSync(file, { force: true });
      }
    }
    return false;
  } finally {
    rmSync(tmp, { force: true });
  }
}

export function unclaimPort(port: number, dir: string = APP_PORT_CLAIMS): void {
  const file = path.join(dir, String(port));
  if (claimHolder(file) === process.pid) rmSync(file, { force: true });
}

/** A claim from an exited process holds nothing: `claimPort` takes it over. */
function liveClaim(port: number, dir: string): boolean {
  const holder = claimHolder(path.join(dir, String(port)));
  return holder !== null && pidAlive(holder);
}

/** The tunnel band (from `BROWSER_FIXTURE_PORT_FLOOR` to the ephemeral floor)
 * holds app loopback partners, and a non-framable app range can lie in it as
 * well. A claimed app range is not bound until an app opens, so a bind probe
 * cannot see it. A tunnel port drawn onto one made a story's app open fail
 * with `port-unavailable`. Each picker claims in its own directory first and
 * then reads the other's, so of two concurrent picks at least one sees the
 * other. */
function appClaimHolds(port: number, appClaimDir: string): boolean {
  return liveClaim(port, appClaimDir) || liveClaim(port - APP_LOOPBACK_OFFSET, appClaimDir);
}

function tunnelClaimHolds(appPort: number, tunnelClaimDir: string): boolean {
  return liveClaim(appPort, tunnelClaimDir) || liveClaim(appPort + APP_LOOPBACK_OFFSET, tunnelClaimDir);
}

/** Both gates share tunnel-port claims beside their scratch roots. Workers,
 * checkouts and gates all select the two daemon ports from the same band. */
export const TUNNEL_PORT_CLAIMS = path.join(path.dirname(SCRATCH), 'tunnel-port-claims');

export function releaseTunnelPorts(ports: readonly number[], claimDir: string = TUNNEL_PORT_CLAIMS): void {
  for (const port of ports) unclaimPort(port, claimDir);
}

/** On failure, release the current pair, which may differ from the initial
 * pair after a port replacement. */
export async function holdingTunnelPorts<T>(
  current: () => readonly number[],
  body: () => Promise<T>,
  claimDir: string = TUNNEL_PORT_CLAIMS,
): Promise<T> {
  try {
    return await body();
  } catch (err) {
    releaseTunnelPorts(current(), claimDir);
    throw err;
  }
}

/** The helper keeps the old ports claimed until replacement selection completes,
 * preventing selection of either old port. */
export async function replaceTunnelPorts(old: readonly number[], opts: PortOpts = {}): Promise<number[]> {
  const fresh = await freeDistinctPorts(old.length, opts);
  releaseTunnelPorts(old, opts.claimDir);
  return fresh;
}

function bindable(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const server = net.createServer();
    server.once('error', () => resolve(false));
    server.listen(port, '127.0.0.1', () => server.close(() => resolve(true)));
  });
}

function overlaps(lo: number, hi: number, range: { lo: number; hi: number }): boolean {
  return lo <= range.hi && hi >= range.lo;
}

async function tryClaimAppRange(lo: number, hi: number, tunnelClaimDir: string): Promise<AppPortRange | null> {
  const claimed: number[] = [];
  let ok = true;
  for (let p = lo; p <= hi && ok; p++) {
    if (claimPort(p)) claimed.push(p);
    else ok = false;
  }
  // After the claims, so a tunnel port picked at the same moment sees them.
  for (let p = lo; p <= hi && ok; p++) ok = !tunnelClaimHolds(p, tunnelClaimDir);
  for (let p = lo; p <= hi && ok; p++) {
    ok = (await bindable(p)) && (await bindable(p + APP_LOOPBACK_OFFSET));
  }
  if (!ok) {
    for (const p of claimed) unclaimPort(p);
    return null;
  }
  let released = false;
  return {
    lo,
    hi,
    release(): void {
      if (released) return;
      released = true;
      for (const p of claimed) unclaimPort(p);
    },
  };
}

/** Reserve contiguous app ports and their loopback partners. The helper
 * `freeDistinctPorts` returns scattered ports and cannot reserve a range.
 * Per-port exclusive claim files coordinate workers without shared memory,
 * and bind probes detect holders outside this suite. Claims last until stop.
 *
 * By default select below the ephemeral floor, outside the compiled range
 * and its partners. Daemons start, probe and relay apps normally, but
 * `isFramableAppOrigin` rejects these ports because it checks the compiled
 * range without a test override.
 *
 * With `framable: true`, scan the compiled range from the top. Only these
 * ports can produce an app frame in jsdom or WebKit. The deployed server
 * allocates from the bottom through `PortMap::port_for`, and the probe skips
 * its occupied loopback partners. During a story an operator's app can still
 * map to a test-held port and receive `port-unavailable`. Public listeners
 * do not collide: production binds the tunnel address, tests bind loopback. */
export async function reserveAppPortRange(
  n: number,
  opts: { framable?: boolean; tunnelClaimDir?: string } = {},
): Promise<AppPortRange> {
  if (!Number.isSafeInteger(n) || n < 1) throw new RangeError('an app port range needs at least one port');
  mkdirSync(APP_PORT_CLAIMS, { recursive: true });
  const tunnelClaimDir = opts.tunnelClaimDir ?? TUNNEL_PORT_CLAIMS;
  if (opts.framable) {
    for (let hi = COMPILED_APP_PORTS.hi; hi - n + 1 >= COMPILED_APP_PORTS.lo; hi--) {
      const range = await tryClaimAppRange(hi - n + 1, hi, tunnelClaimDir);
      if (range) return range;
    }
    throw new Error(`no ${n} contiguous free ports in the compiled app range ${COMPILED_APP_PORTS.lo}-${COMPILED_APP_PORTS.hi}`);
  }
  const ceiling = ephemeralFloor() - APP_LOOPBACK_OFFSET - n;
  const compiledPartners = {
    lo: COMPILED_APP_PORTS.lo + APP_LOOPBACK_OFFSET,
    hi: COMPILED_APP_PORTS.hi + APP_LOOPBACK_OFFSET,
  };
  for (let attempt = 0; attempt < 100; attempt++) {
    const lo = 1024 + Math.floor(Math.random() * (ceiling - 1024));
    const hi = lo + n - 1;
    // Avoid production's compiled public ports and loopback partners. A test
    // partner could overlap the public range only if `lo` were below 1024.
    if (overlaps(lo, hi, COMPILED_APP_PORTS) || overlaps(lo, hi, compiledPartners)) continue;
    const range = await tryClaimAppRange(lo, hi, tunnelClaimDir);
    if (range) return range;
  }
  throw new Error(`no ${n} contiguous app ports with free loopback partners after 100 tries`);
}

/** Read app identity from `ChildAppLauncher`'s `app-children.json` in the store. */
export interface AppProcess {
  unit: string;
  pgid: number;
  /** Read the working directory from the process, rather than its launch record. */
  cwd: string;
}

/** Read start time from field 22 of `/proc/<pid>/stat`. Count after the last
 * `)` because the process name can contain spaces and parentheses. */
function startTicks(pid: number): number | null {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    // The sliced array starts at stat field 3, so index 19 is field 22.
    if (fields[0] === 'Z') return null;
    const ticks = Number(fields[19]);
    return Number.isSafeInteger(ticks) ? ticks : null;
  } catch {
    return null;
  }
}

/** Exclude exited leaders and reused PIDs by comparing recorded start times. */
export function liveAppProcesses(stateFile: string): AppProcess[] {
  if (!existsSync(stateFile)) return [];
  let records: { unit: string; pgid: number; start_time: number }[];
  try {
    records = JSON.parse(readFileSync(stateFile, 'utf8'));
  } catch {
    // The launcher replaces the file atomically, so partial replacement is
    // not expected. Treat an unreadable record as empty rather than failing
    // a story from its predicate.
    return [];
  }
  const out: AppProcess[] = [];
  for (const r of records) {
    if (startTicks(r.pgid) !== r.start_time) continue;
    let cwd = '';
    try { cwd = readlinkSync(`/proc/${r.pgid}/cwd`); } catch { /* gone meanwhile */ }
    out.push({ unit: r.unit, pgid: r.pgid, cwd });
  }
  return out;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** The liveness check treats zombies as stopped: execution has ended and a launcher can reap the
 * child and relaunch. Waiting for `/proc` removal would also wait for the
 * parent to collect its status. */
function stillRunning(pid: string): boolean {
  let stat: string;
  try {
    stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
  } catch {
    return false;
  }
  // The parenthesized process name may contain spaces and parentheses.
  // Locate the state after the final `)` rather than splitting the line.
  return !stat.slice(stat.lastIndexOf(')') + 2).startsWith('Z');
}

/** Check unexpectedly exited daemons during `until` and fail immediately
 * with their log tail. A deadline alone cannot distinguish a slow daemon
 * from an exited one. Remove intentional stops before sending their signal. */
const liveDaemons = new Map<ChildProcess, { name: string; log: string }>();

function deadDaemon(): string | null {
  for (const [child, { name, log }] of liveDaemons) {
    const exited = child.exitCode !== null || child.signalCode !== null;
    if (!exited && child.pid !== undefined && stillRunning(String(child.pid))) continue;
    const status = child.signalCode ?? child.exitCode ?? 'an exit status not yet collected';
    const lines = existsSync(log) ? readFileSync(log, 'utf8').trimEnd().split('\n') : [];
    return `${name} (pid ${child.pid ?? 'never assigned'}) is not running (${status}); the end of ${log}:\n`
      + lines.slice(-30).join('\n');
  }
  return null;
}

/** Poll and await synchronous or asynchronous predicates. Fixed sleeps cannot
 * establish server readiness. An unexpectedly exited daemon fails the wait
 * immediately through `liveDaemons`. */
export async function until<T>(
  what: string,
  f: () => T | Promise<T>,
  timeoutMs = 8000,
): Promise<Exclude<T, undefined | null | false>> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const v = await f();
    if (v) return v as Exclude<T, undefined | null | false>;
    const dead = deadDaemon();
    if (dead) throw new Error(`gave up waiting until ${what}: ${dead}`);
    if (Date.now() > deadline) throw new Error(`timed out after ${timeoutMs}ms waiting until ${what}`);
    await sleep(25);
  }
}

export interface Stack {
  /** Plain WebSocket address used by walkthrough pairing and app connections. */
  wsUrl: string;
  /** Serve both the bundle and `/ws` on this HTTPS origin. The pairing URL
   * uses this origin because `connect-src 'self'` rejects other origins. */
  httpsUrl: string;
  /** Pair on load through the app's `#pair=` fragment. Each call mints a fresh
   * single-use token. Reusing a URL fails as unknown for the second device. */
  pairUrl(): string;
  diagnosticsDir(): string;
  serverPubHex: string;
  /** Mint a fresh single-use token per device. */
  token(): string;
  dir: string;
  /** The check requires durable disk publication and exclusive-lease release before
   * callers retry transient admission refusal. Visible proof bytes can precede release. */
  diskPublicationComplete(): boolean;
  /** The helper holds the publisher's exclusive lease to reproduce nonblocking admission
   * refusal without racing the sampler. Release resolves after the holder exits. */
  holdDiskPublicationLease(): Promise<() => Promise<void>>;
  /** Hold the shared lease an admitted launch holds. A disk publication waits for
   * it, so a launch or pick-up tapped while it is held reaches the checks after the
   * disk check instead of meeting a publication in progress. Release resolves after
   * the holder exits. */
  holdDiskAdmissionLease(): Promise<() => Promise<void>>;
  /** Return fixed ASR metadata without PCM, context or text. */
  asrJournal(): FakeAsrJournalEntry[];
  /** Release the named accepted request, rather than the newest request. */
  releaseAsr(ingressId: string): Promise<void>;
  /** Select the next response mode without restarting the control plane. */
  setAsrMode(mode: FakeAsrMode): Promise<void>;
  asrState(): Promise<FakeAsrState>;
  sendAsrPartial(ingressId: string): Promise<void>;
  sendLateAsr(ingressId: string): Promise<{ sent: boolean; closed: boolean }>;
  /** Launch Claude through the CLI, leaving its harness default in effect.
   * Codex stories use the app's inline launch controls to test the operator's
   * actual route rather than a fixture-only harness override. */
  startResident(name: string): Promise<string>;
  /** The helper requires a registered running harness session before fixture setup.
   * Launch acknowledgement does not establish readiness. This neither retries
   * chat nor establishes readiness after reconnect. */
  waitForResidentSession(modelId: string): Promise<void>;
  /** Seed trace through a real second device and Noise session, paired on first
   * use and reused. The fake harness echoes chat. This avoids one UI interaction
   * per seed message while retaining the real chat and acknowledgement paths.
   *
   * Each call produces two records: `deliver_chat` records the user message via
   * `user_message_trace_value`, then the harness records its echo. A channel
   * exceeding the phone's 512-frame `TraceCache` evicts its oldest frames, so
   * large seeds can yield eviction gaps rather than the expected records.
   *
   * Return on `chat_ack` for delivery to the shim, before echo storage or
   * rendering. Callers must await the required screen text separately.
   * The control plane processes at most `MAX_INBOUND_WORKERS` inbound frames
   * concurrently and refuses excess chat with `delivered: false`, without
   * queueing or retry. On 21 August 2026, an unpaced sixty-message seed exceeded
   * that capacity under gate load and timed out awaiting refused records.
   * Awaiting each acknowledgement keeps each seeding loop to one frame in
   * flight. Refusal fails at the send with its reason. Nothing is resent. */
  emitRecord(modelId: string, text: string): Promise<void>;
  /** Send bare SIGKILL, as an OOM kill or out-of-band kill would, without
   * recording a Stop first. The registry remains `running` until connection
   * loss and launcher confirmation establish exit. This lets a story send to
   * a dead resident that is still displayed as live. */
  killResident(modelId: string): void;
  /** Remove the launch record before killing the resident so the launcher can
   * confirm neither alive nor gone, resulting in `unreachable`. Killing first
   * would let connection-close processing read the record and settle `stopped`.
   *
   * Use only for CLI-launched `startResident` residents. For app-launched
   * children the daemon retains a child handle and can determine liveness
   * without the record. Removing the CLI launch record reproduces the
   * uncertainty of a failed systemd unit query. */
  strandResident(modelId: string): void;
  /** Run CLI handoff and parse either harness's resume command for the session ID.
   * Under `--no-systemd` the one-shot command cannot reap a child of `serve`,
   * so the fixture kills the resident after handoff records `handed-off`.
   * Killing first could settle `stopped`, testing the wrong state. Wait for
   * exit because pick-up before the child finishes is refused as already running.
   * After return the transcript is unheld and no resident remains on it. */
  handoffResident(modelId: string): string;
  /** Read authoritative registry state independently of the phone.
   * Return `absent` when removal has deleted the record. */
  registryState(modelId: string): string;
  /** The helper uses the debug-only switch to reproduce the real missing or outdated sandbox
   * refusal for launch, pick-up, grant relaunch and apps. The phone receives
   * the daemon's actual failure output. */
  refuseSandbox(on: boolean): void;
  /** Read sent messages and replies from the fake Codex journal. Trace records
   * cannot establish what the client requested: accepting
   * `capabilities.optOutNotificationMethods` yields no trace record, and an
   * unsupported parameter can also be ignored without error.
   *
   * The journal is empty before Codex runs and shared across stack residents.
   * Each entry carries the writer's `pid` and `cwd`. */
  codexJournal(): CodexJournalEntry[];
  /** Return requests in order, or an empty list if the stack started no fake Ollama. */
  ollamaJournal(): OllamaJournalEntry[];
  /** Restart only the control plane while keeping `tunneld` and the phone's
   * session active. Return after the replacement links, rather than at spawn. */
  restartControlPlane(): Promise<void>;
  /** Pauses the stack's real control plane, lets a deterministic test fixture
   *  append durable registry/trace state, then restarts it so the ordinary
   *  daemon readers publish that state. The callback receives only paths
   *  below this stack's task-scoped scratch directory. */
  withControlPlaneStopped(mutate: (paths: { registryPath: string; traceDir: string }) => void): Promise<void>;
  /** Empty the in-memory ring so a history story can distinguish store-backed
   * replay from ring replay. Files retain keys, enrolments and trace, allowing
   * the paired phone and control plane to reconnect on their own backoffs.
   * Return after the control plane links so store queries can be answered.
   *
   * Run `whileDown` after the old daemon exits and before spawning its
   * replacement, allowing a story to act during the actual link outage. */
  restartTunnel(whileDown?: () => Promise<void>): Promise<void>;
  /** The helper counts control-plane links from the log to verify a restart occurred.
   * Without this check, assertions could pass against unchanged pre-restart state. */
  cpLinks(): number;
  /** The helper counts updater-link log entries, including reconnects after tunnel restart.
   * Stories use the count to verify updater state becomes reachable again. */
  updaterLinks(): number;
  /** Stage through the fake updater's test-only JSON control socket, rather
   * than the real tar-bundle staging protocol. Return after acknowledgement
   * and writes to current card sockets. Use `waitForUpdateFrame` to establish
   * that `cardlink.rs` has parsed and ingested the card into the tunnel ring.
   * A successful socket write alone does not establish ingestion. */
  stageDeployCard(opts?: DeployStageOptions): Promise<{ requestId: string; serial: number }>;
  /** Offer a root card containing command, folder and requesting session.
   * Return after writing the card link, before phone rendering. */
  stageRootCard(opts: RootStageOptions): Promise<{ requestId: string }>;
  /** Publish `withdrawn` when the requesting session stops waiting. */
  withdrawRootCard(requestId: string): Promise<void>;
  /** Publish `running` for a verified card staged with `quiet`. */
  startRootCommand(requestId: string): Promise<void>;
  /** Publish `ran` with `exitCode` for a card staged with `hold`. */
  finishRootCommand(requestId: string, exitCode: number): Promise<void>;
  /** Return each root answer received by the fake updater, including whether
   * its inner signature verified over the card's own argv and cwd. */
  rootResponses(): Promise<RootResponseRecord[]>;
  /** Wait for a matching frame from the tunnel's `update` ring, establishing
   * parsing and `Hub::ingest` after a stage write. Pair a reusable subscriber
   * and request backlog with `after_seq: 0, tail: 0`. This channel is ring-backed,
   * not store-backed. Match either immediate replay or a subsequent live frame,
   * since both are valid phone subscription orderings. */
  waitForUpdateFrame(match: (frame: Frame) => boolean, timeoutMs?: number): Promise<Frame>;
  /** Read the fake WireGuard helper's requests in order. A removed device row
   * only establishes enrolment removal. The journal establishes whether
   * `tunneld` requested peer removal first, as required to prevent partial
   * revocation. Return empty without `fakeTunnelAddresses` and its helper. */
  helperRequests(): Record<string, unknown>[];
  /** The field holds the configured range, or null without `appPorts`. Tests must not
   * open apps on an unclaimed compiled range. */
  appPorts: { lo: number; hi: number } | null;
  /** Read launcher records and verify `/proc` identity. Under `--no-systemd`,
   * apps have independent process groups unreachable by the control-plane
   * group kill and resident `pkill`. Teardown kills these processes separately. */
  appProcesses(): AppProcess[];
  stop(): void;
}

export interface RootStageOptions {
  argv: string[];
  cwd: string;
  model_id?: string;
  request_id?: string;
  ttl_ms?: number;
  /** Publish `running` on verified approval and wait for `finishRootCommand`
   * to publish `ran`. Without `hold`, model an older updater that publishes
   * `ran` immediately. */
  hold?: boolean;
  /** Like `hold`, but publish nothing after approval until `startRootCommand`. */
  quiet?: boolean;
}

export interface RootResponseRecord {
  request_id: string;
  decision: string;
  verified: boolean;
  device_id: string;
}

/** Journal provenance is present on every line. Other fields depend on the
 * message: requests carry `method` and `id`, notifications `method`, answers
 * `answerTo`, and invalid JSON `unreadable`. The fixture records invalid input
 * without replying. */
export interface CodexJournalEntry {
  at: number;
  pid: number;
  cwd: string;
  residentKey?: string;
  threadId?: string;
  historyTurnCount?: number;
  method?: string;
  id?: number | string;
  params?: unknown;
  answerTo?: number | string;
  result?: unknown;
  error?: unknown;
  unreadable?: string;
  /** The first journal line records argv. */
  argv?: string[];
}

export interface OllamaJournalEntry {
  method: string;
  path: string;
  body: string;
}

// Unspecified staging fields default to a fresh request ID, bundle hash
// and 15-minute expiry. The test-only `ttl_ms` allows expiry stories without
// waiting minutes. Real quarantine computes `expires_at` without a caller
// override for the window.
export interface DeployStageOptions {
  request_id?: string;
  bundle_sha256?: string;
  targets?: { name: string; bytes: number }[];
  ttl_ms?: number;
  claimed_commit?: string;
  claimed_summary?: string;
  provenance?: string;
}

/** Supply configuration before startup. Both daemons have read their config
 * when the story body begins, so later assignments to `Stack` cannot change it. */
export interface StackOptions {
  /** Inject debug-only statvfs observations without filling a disk. */
  diskStats?: string;
  /** Start the deterministic ASR protocol peer before the control plane. */
  asrMode?: FakeAsrMode;
  /** Override the fake with a real executable only for the sub-agent smoke
   * in `test/device/subagent-smoke.test.ts`, which spends real turns. */
  claudeBin?: string;
  codexBin?: string;
  /** Enable debug-only synthetic MCP relay, delegation and authority
   * attestation in the fake stack. These flags do not start a real harness
   * or establish live-model compatibility. */
  syntheticMcp?: boolean;
  /** Override `tunneld`'s `preview_expiry_ms` in milliseconds for both preview
   * windows. Expiry stories need a shorter interval than the shipped two- and
   * ten-minute windows, whose rationale is recorded at their declarations. */
  previewExpiryMs?: number;

  /** Omit `preview_socket` from both configs to exercise derivation from the
   * shared control-plane socket. A phone deploy bundle allows only `bin/*`,
   * `pwa/` and `meta.json`, so it cannot add configuration keys. Explicit-key
   * preview stories do not cover an installation lacking that desk-written key.
   *
   * This stack keeps sockets in one directory, so derivation selects the same
   * file as the explicit key. Only the two config lines differ. */
  derivePreviewSocket?: boolean;

  /** Scan every `FOUND_SCAN_MS` in addition to sweeps for found-session stories.
   * Waiting a full reconcile interval per appearance would exceed story bounds.
   * The constant's comment describes the scan cost. */
  foundScan?: boolean;

  /** Override the per-channel store cap to exercise eviction quickly. Shipped
   * caps require minutes of output. Tens of kilobytes overflow in one
   * `say-a-lot`, allowing a gap request for records no longer in the store and
   * testing the unanswerable-span case described by `seq_bounds`. */
  traceCapBytes?: number;

  /** Assign fake tunnel addresses and start the fake WireGuard helper together
   * for revocation stories. The daemon normally derives addresses from sockets,
   * but `Registry::note_seen` rejects loopback. Without this override no device
   * row in the single-host stack is revocable through the slider. Set both
   * `test_tunnel_address_base` and the helper it dials for peer removal. */
  fakeTunnelAddresses?: boolean;

  /** Seed registry states pairing cannot produce, such as an enrolment without
   * an address or with an address absent from the interface. Run after provision
   * and before daemon startup. Subsequent `Registry::load_or_create` calls read
   * this file before writing, preserving the seeded records. */
  seedRegistry?: (registryPath: string) => void;

  /** Claim contiguous app ports and give both debug daemons the range through
   * `TUNEL_TEST_APP_PORTS`. Without this, tests could use production's compiled
   * range and collide with unclaimed live app loopback ports. */
  appPorts?: number;

  /** Use compiled ports only for stories requiring a frame. The helper
   * `reserveAppPortRange` documents the possible production collision. */
  framableAppPorts?: boolean;

  /** Point the control plane and residents at the ordered fake model list
   * through debug-only `TUNEL_TEST_OLLAMA_URL`. Without a fake, set the variable
   * to a refused loopback port to avoid the developer's Ollama. */
  ollama?: string[];

  /** Serve this cloud catalogue through `TUNEL_TEST_OLLAMA_CATALOG_URL`. Without
   * it, refuse catalogue connections. A catalogue-only stack starts the fake
   * without enabling the local Ollama endpoint. */
  ollamaCatalog?: string[];

  /** Set `FAKE_CODEX_MODEL_LIST` for fake Codex residents and model-list probes. */
  codexModelList?: 'many';

  /** Read visible model IDs from `FAKE_CODEX_MODEL_LIST_FILE` on each `model/list`.
   * Also set `TUNEL_TEST_USAGE_CACHE_MS` to 0 because Codex model lists share the
   * usage cache lifetime, which would otherwise hide file changes. */
  codexModelListFile?: string;

  /** Inject first-start ports for `ports.test.ts`. Occupying one lets the test
   * verify replacement after "Address already in use". Other stacks pick fresh ports. */
  firstTunnelPorts?: { ws: number; https: number };
}

/** The bound limits fresh-port startup attempts after "Address already in use".
 * Repeated collisions across a band of thousands should fail with diagnostics
 * rather than retry indefinitely. */
export const TUNNEL_PORT_ATTEMPTS = 5;

export async function startStack(name: string, opts: StackOptions = {}): Promise<Stack> {
  // Hash long story labels to fit AF_UNIX socket paths under configured
  // evidence roots while retaining repeatable directory names.
  const scratchName = configuredScratch && name.length > 18
    ? `${name.slice(0, 8)}-${createHash('sha256').update(name).digest('hex').slice(0, 8)}`
    : name;
  const dir = path.join(SCRATCH, scratchName);
  // Refuse existing configured evidence paths to preserve prior artifacts.
  // Default scratch permits rerunning the same story.
  if (configuredScratch && existsSync(dir)) {
    throw new Error(`walkthrough scratch already exists; choose a new task root: ${dir}`);
  }
  if (!configuredScratch) rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });

  // Claims exclude other stacks between probe and bind. Processes outside
  // the claim protocol can still occupy a selected port. The first start
  // then replaces the ports, so these variables must remain mutable.
  let [wsPort, httpsPort] = opts.firstTunnelPorts
    ? [opts.firstTunnelPorts.ws, opts.firstTunnelPorts.https]
    : await freeDistinctPorts(2);
  // Release the currently claimed pair on startup failure, including any
  // replacement. A successful stack releases its pair in `stop()`.
  return holdingTunnelPorts(() => [wsPort, httpsPort], async (): Promise<Stack> => {
    // Claim app ports before spawning. Release at stop or on startup failure.
    const appRange = opts.appPorts === undefined
      ? null
      : await reserveAppPortRange(opts.appPorts, { framable: opts.framableAppPorts === true });
    const appPortsEnv: Record<string, string> = appRange
      ? { TUNEL_TEST_APP_PORTS: `${appRange.lo}-${appRange.hi}` }
      : {};
    // Match `bin/tunel-cp.rs`: app records live under `store_dir`.
    const appChildren = path.join(dir, 'traces', 'app-children.json');
    // Choose HTTPS ports before startup because `tunneld run` does not print
    // the bound HTTPS address. An ephemeral `:0` would leave it unknown.
    let httpsUrl = `https://127.0.0.1:${httpsPort}`;
    // Configure `cardSocket` for the real `cardlink.rs` protocol. The separate
    // `stageSocket` is test-only JSON control used by staging helpers, not
    // by either daemon. Protocol details are in `fixtures/fake-updater.mjs`.
    const cardSocket = path.join(dir, 'card.sock');
    const stageSocket = path.join(dir, 'stage.sock');
    /** Exchange one JSON line with the test-only updater control socket.
     * Reject a refusal with the fixture's reason. */
    const updaterCommand = (cmd: Record<string, unknown>): Promise<Record<string, unknown>> =>
      new Promise((resolve, reject) => {
        const sock = net.connect(stageSocket);
        const timer = setTimeout(() => {
          sock.destroy();
          reject(new Error(`the fake updater did not answer ${String(cmd.cmd)} within 5s`));
        }, 5000);
        sock.on('connect', () => sock.write(JSON.stringify(cmd) + '\n'));
        let buf = '';
        sock.on('data', (chunk: Buffer) => {
          buf += chunk.toString('utf8');
          const idx = buf.indexOf('\n');
          if (idx < 0) return;
          clearTimeout(timer);
          try {
            const ack = JSON.parse(buf.slice(0, idx)) as Record<string, unknown>;
            if (ack.ok !== true) reject(new Error(`the fake updater refused ${String(cmd.cmd)}: ${String(ack.error)}`));
            else resolve(ack);
          } catch (err) {
            reject(err as Error);
          }
        });
        sock.on('error', (err) => { clearTimeout(timer); reject(err); });
      });
    // Share the preview descriptor-handoff path: the control plane connects
    // and the tunnel binds. Write the key in both configs to test explicit
    // configuration. The `preview-derived-socket` story instead checks omission:
    // both daemons derive this same sibling of `cp.sock`. A failed handoff
    // logs its cause without announcing a token or sending a refusal, so a
    // preview story must require a document rather than accept no response.
    //
    // Production uses `state/` because `tunneld` runs as a separate user under
    // `ProtectHome`, with write and traversal restrictions. These daemons run
    // as the invoking user, so their sockets share the flat stack directory.
    const previewSocket = path.join(dir, 'preview.sock');
    // Name the helper path even without a fake helper. Absence would derive
    // a sibling of `cp.sock`, but explicit configuration makes no listener
    // an intentional state, reproducing a server without the helper installed.
    const wgHelperSocket = path.join(dir, 'wg.sock');
    const helperJournal = path.join(dir, 'helper-requests.jsonl');
    // Name the admin socket explicitly so desk stories do not depend on
    // derivation from `unix_socket`.
    const adminSocket = path.join(dir, 'admin.sock');
    execFileSync(TUNNELD, ['provision', '--host', '127.0.0.1', '--out-dir', dir]);
    tls.setDefaultCACertificates([...tls.getCACertificates('default'), readFileSync(path.join(dir, 'ca.crt'), 'utf8')]);
    const tunneldToml = path.join(dir, 'tunneld.toml');
    // Rewrite the config after a first-start port collision.
    const writeTunneldToml = (): void => writeFileSync(tunneldToml, [
      `listen = "127.0.0.1:${wsPort}"`,
      `unix_socket = "${dir}/cp.sock"`,
      `keys_path = "${dir}/keys.json"`,
      `registry_path = "${dir}/registry.json"`,
      `vapid_key_path = "${dir}/vapid.pem"`,
      `ca_cert_path = "${dir}/ca.crt"`,
      `card_socket = ${JSON.stringify(cardSocket)}`,
      `wg_helper_socket = ${JSON.stringify(wgHelperSocket)}`,
      `admin_socket = ${JSON.stringify(adminSocket)}`,
      // Without this override, loopback peers receive no recorded tunnel
      // address. Keep the key above `[wg]`: a key below the header is parsed
      // as part of that table and rejected by `deny_unknown_fields`.
      ...(opts.fakeTunnelAddresses
        ? [`test_tunnel_address_base = ${JSON.stringify(TEST_TUNNEL_ADDRESS_BASE)}`]
        : []),
      // An absent key enables the check against `tunel-cp.service`. This
      // `--no-systemd` control plane runs as a test child without that unit
      // in its cgroup, so the default would refuse every control-plane link.
      'cp_peer_check = false',
      ...(opts.derivePreviewSocket ? [] : [`preview_socket = ${JSON.stringify(previewSocket)}`]),
      // Keep the key above
      // `[wg]` or TOML assigns it to that table and `deny_unknown_fields`
      // rejects the config.
      ...(opts.previewExpiryMs === undefined
        ? []
        : [`preview_expiry_ms = ${opts.previewExpiryMs}`]),
      // Match the bundle origin required by `connect-src 'self'` and checked
      // by `install_dryrun.rs`. Pairing helpers use the separate plain listener.
      `ws_url_hint = "wss://127.0.0.1:${httpsPort}/ws"`,
      'http_listen = "127.0.0.1:0"',
      `tls_cert_path = "${dir}/tls.crt"`,
      `tls_key_path = "${dir}/tls.key"`,
      `https_listen = "127.0.0.1:${httpsPort}"`,
      `pwa_dir = ${JSON.stringify(DEVICE_DIST)}`,
      '[wg]',
      'server_pub = "AAAA"',
      'endpoint = "127.0.0.1:51820"',
    ].join('\n'));
    writeTunneldToml();

    // Seed before startup. Later registry operations load existing records
    // before rewriting the file, including `issue-token`.
    opts.seedRegistry?.(path.join(dir, 'registry.json'));

    // Use session IDs unique to stack and invocation. Holder detection scans
    // the whole machine for a complete session-ID argument. Shared IDs could
    // match another story's shutting-down resident or an earlier interrupted
    // run's `--hold-open` process. The PID separates invocations.
    //
    // Keep the Codex journal per stack too, so concurrent stacks cannot read
    // each other's client requests, including initialize notification opt-outs
    // that trace output cannot establish.
    const codexJournalPath = path.join(dir, 'codex-journal.jsonl');
    const residentEnv = {
      ...process.env,
      FAKE_SESSION_ID: `sess-${name}-${process.pid}`,
      FAKE_CODEX_JOURNAL: codexJournalPath,
      // Record Claude usage probes here, with Codex probes in its journal.
      // The fake-only `CODEX_HOME` directory is absent, so it names no MCP
      // servers and isolates usage checks from `~/.codex/config.toml`.
      FAKE_CLAUDE_USAGE_JOURNAL: path.join(dir, 'claude-usage.jsonl'),
      // Shorten usage caching only in debug builds.
      TUNEL_TEST_USAGE_CACHE_MS: String(opts.codexModelListFile === undefined ? USAGE_CACHE_MS : 0),
      ...(opts.codexModelList === undefined ? {} : { FAKE_CODEX_MODEL_LIST: opts.codexModelList }),
      ...(opts.codexModelListFile === undefined ? {} : { FAKE_CODEX_MODEL_LIST_FILE: opts.codexModelListFile }),
      // Keep temporary Codex catalogues for Ollama residents inside the stack.
      TMPDIR: path.join(dir, 'tmp'),
      TUNEL_TEST_ONLY_DISK_STATS: path.join(dir, 'disk-stats.json'),
      // Debug builds read this path at each launch. Keep it absent until
      // `refuseSandbox(true)`, allowing refusal after a successful first launch.
      TUNEL_TEST_ONLY_SANDBOX_REFUSAL: path.join(dir, 'sandbox-refused'),
      // Enable debug-only scans between sweeps for found-session stories,
      // avoiding a full reconcile interval per appearance or disappearance.
      ...(opts.foundScan ? { TUNEL_TEST_ONLY_FOUND_SCAN_MS: String(FOUND_SCAN_MS) } : {}),
      // Isolate found transcripts from the developer's `~/.claude/projects`.
      TUNEL_TEST_ONLY_CLAUDE_PROJECTS_DIR: path.join(dir, 'projects'),
      // Preserve caller environment for real Codex smoke runs: a missing fake
      // `CODEX_HOME` has no login and real Codex refuses it.
      ...(opts.codexBin === undefined || opts.codexBin === FAKE_CODEX
        ? { CODEX_HOME: path.join(dir, 'codex-home') }
        : {}),
      // Only the debug resident shim's exact fake-Codex wrapper consumes this
      // opt-in. It passes each resident's stable id directly to that fake.
      TUNEL_TEST_FAKE_CODEX_IDENTITY: '1',
      // Refuse connections to local Ollama unless a fake is started below.
      TUNEL_TEST_OLLAMA_URL: NO_OLLAMA_URL,
      // Debug builds read no cloud catalogue unless this variable names one.
      TUNEL_TEST_OLLAMA_CATALOG_URL: `${NO_OLLAMA_URL}/api/tags`,
      // Give both daemons the same claimed range through `appPortsEnv`.
      ...appPortsEnv,
      ...(opts.syntheticMcp ? {
        TUNEL_TEST_MCP_LAUNCH_RESIDENT: '1',
        TUNEL_TEST_MCP_RELAY: '1',
        TUNEL_TEST_SYNTHETIC_AUTHORITY: '1',
        // Leave `TUNEL_TEST_CLAUDE_CORRELATED_ECHO_FIXTURE` unset because no
        // Claude version is accepted for echo confirmation. Claude recipients
        // use production delivery semantics: report `delivered` on text write.
        // Unit tests cover echo confirmation separately.
        TUNEL_TEST_RESIDENT_BIN: RESIDENT,
        FAKE_CODEX_SYNTHETIC_CHILD_DIR: path.join(dir, 'work', 'alpha', 'delegated-child'),
        FAKE_CODEX_SYNTHETIC_GRANT_PATH: path.join(dir, 'work', 'mr-grant-root'),
        FAKE_CODEX_SYNTHETIC_REGISTRATION_GATE: path.join(dir, 'mr-codex-registration-gate'),
        FAKE_CLAUDE_SYNTHETIC_MCP_CALLER: path.join(__dirname, 'fixtures', 'fake-mcp-call.mjs'),
      } : {}),
    };

    const adapterSocket = path.join(dir, 'adapter.sock');
    // Unrelated stories do not inherit the machine's disk warnings or stops.
    // Resource stories supply their own observation and may update this file.
    writeFileSync(path.join(dir, 'disk-stats.json'), opts.diskStats ?? JSON.stringify({
      blocks: 100 * 1024 ** 3 / 4096,
      available: 90 * 1024 ** 3 / 4096,
      free: 90 * 1024 ** 3 / 4096,
      block_size: 4096,
    }));
    const cpToml = path.join(dir, 'cp.toml');
    writeFileSync(cpToml, [
      `registry_path = ${JSON.stringify(path.join(dir, 'residents.json'))}`,
      `store_dir = ${JSON.stringify(path.join(dir, 'traces'))}`,
      `adapter_socket = ${JSON.stringify(adapterSocket)}`,
      `tunnel_socket = ${JSON.stringify(path.join(dir, 'cp.sock'))}`,
      `resident_bin = ${JSON.stringify(RESIDENT)}`,
      `claude_bin = ${JSON.stringify(opts.claudeBin ?? FAKE_HARNESS)}`,
      // Override the default bare `codex` on every stack. Otherwise choosing
      // Codex could launch the operator's real harness and account.
      `codex_bin = ${JSON.stringify(opts.codexBin ?? FAKE_CODEX)}`,
      `browse_root = ${JSON.stringify(path.join(dir, 'work'))}`,
      // Match the tunnel's descriptor-handoff socket.
      ...(opts.derivePreviewSocket ? [] : [`preview_socket = ${JSON.stringify(previewSocket)}`]),
      // Publish activity maps on a short heartbeat so stories need not wait seconds.
      'heartbeat_ms = 200',
      ...(opts.traceCapBytes === undefined ? [] : [`trace_cap_bytes = ${opts.traceCapBytes}`]),
    ].join('\n'));
    mkdirSync(path.join(dir, 'work'), { recursive: true });
    mkdirSync(path.join(dir, 'tmp'), { recursive: true });

    // Retain both daemons' output in one stack log to accompany failed screen
    // assertions after teardown.
    const logPath = path.join(dir, 'server.log');
    const logs = openSync(logPath, 'a');
    const asrJournalPath = path.join(dir, 'asr-journal.jsonl');
    const ollamaJournalPath = path.join(dir, 'ollama-journal.jsonl');
    const asrControlPath = path.join(dir, 'asr-control.sock');
    let asr: ChildProcess | null = null;

    /** Wait for a new logged link rather than the adapter socket file.
     * The file remains after control-plane exit, so its existence could
     * allow a restart test to continue before the replacement even starts. */
    const cpLinkCount = (): number => {
      if (!existsSync(logPath)) return 0;
      return readFileSync(logPath, 'utf8').split('control plane connected').length - 1;
    };

    /** The helper counts the shared log's "connected to the updater" entries. Both
     * `cardlink.rs` and the fake updater log that phrase, so a connection
     * may contribute two entries. Only an increase is used for readiness. */
    const updaterLinkCount = (): number => {
      if (!existsSync(logPath)) return 0;
      return readFileSync(logPath, 'utf8').split('connected to the updater').length - 1;
    };

    // Retain spawned processes for cleanup if startup fails before `stop()`
    // is returned. Otherwise they retain bound sockets and about 50 MB for
    // a Node fixture, as observed after failed runs.
    const spawned: ChildProcess[] = [];
    /** Disk-lease holders not yet released. `stop()` kills them, so a story
     * that fails before releasing one, or while one still waits for the lock,
     * leaves no process holding the stack's lock. */
    const leaseHolders = new Set<ChildProcess>();
    const holdDiskLease = async (mode: '--exclusive' | '--shared'): Promise<() => Promise<void>> => {
      const holder = spawn('flock', [
        mode, '--no-fork', `${adapterSocket}.disk-admission.lock`,
        process.execPath, '-e',
        'process.stdout.write("locked\\n"); process.stdin.once("data", () => process.exit(0));',
      ]);
      spawned.push(holder);
      leaseHolders.add(holder);
      holder.once('exit', () => leaseHolders.delete(holder));
      await once(holder.stdout!, 'data');
      let released = false;
      return async () => {
        if (released) return;
        released = true;
        const exited = once(holder, 'exit');
        holder.stdin!.end('release');
        await exited;
      };
    };
    try {
      // Establish ASR readiness before starting the control-plane dial loop.
      if (opts.asrMode) {
        const storeDir = path.join(dir, 'traces');
        mkdirSync(storeDir, { recursive: true });
        asr = spawn(process.execPath, [FAKE_ASR,
          '--socket', path.join(storeDir, 'asr.sock'), '--control', asrControlPath,
          '--journal', asrJournalPath, '--mode', opts.asrMode,
        ], { stdio: ['ignore', logs, logs] });
        spawned.push(asr);
        liveDaemons.set(asr, { name: 'the fake ASR service', log: logPath });
        await until('the fake ASR service is ready', () =>
          existsSync(logPath) && readFileSync(logPath, 'utf8').includes('[fake-asr] ready'), 10000);
      }
      // Wait for both updater sockets before starting clients, avoiding
      // missing-socket races in `cardlink.rs` and staging helpers.
      const updater = spawn(process.execPath, [
        FAKE_UPDATER, '--card-socket', cardSocket, '--stage-socket', stageSocket,
      ], { stdio: ['ignore', logs, logs] });
      spawned.push(updater);
      liveDaemons.set(updater, { name: 'the fake updater', log: logPath });
      await until(
        'the fake updater is listening on both its sockets',
        () => existsSync(logPath) && readFileSync(logPath, 'utf8').includes('[fake-updater] ready'),
        5000,
      );

      // Start the helper before the tunnel. Racing helper startup would
      // produce `helper-unavailable` instead of the revocation outcome under test.
      let wgHelper: ChildProcess | null = null;
      if (opts.fakeTunnelAddresses) {
        wgHelper = spawn(process.execPath, [
          FAKE_WG_HELPER,
          '--socket', wgHelperSocket,
          '--journal', helperJournal,
          '--base', TEST_TUNNEL_ADDRESS_BASE,
        ], { stdio: ['ignore', logs, logs] });
        spawned.push(wgHelper);
        liveDaemons.set(wgHelper, { name: 'the fake WireGuard helper', log: logPath });
        await until(
          'the fake WireGuard helper is listening',
          () => existsSync(logPath) && readFileSync(logPath, 'utf8').includes('[fake-wg-helper] ready'),
          5000,
        );
      }

      // Start Ollama before spawning the control plane with its endpoint environment.
      let ollama: ChildProcess | null = null;
      if (opts.ollama || opts.ollamaCatalog) {
        ollama = spawn(process.execPath, [
          FAKE_OLLAMA, '--models', JSON.stringify(opts.ollama ?? []),
          '--catalog', JSON.stringify(opts.ollamaCatalog ?? []), '--journal', ollamaJournalPath,
        ], { stdio: ['ignore', logs, logs] });
        spawned.push(ollama);
        liveDaemons.set(ollama, { name: 'the fake Ollama', log: logPath });
        const ollamaPort = (): string | undefined => existsSync(logPath)
          ? /\[fake-ollama\] ready port=(\d+)/.exec(readFileSync(logPath, 'utf8'))?.[1] : undefined;
        await until('the fake Ollama is listening', () => ollamaPort() !== undefined, 5000);
        if (opts.ollama) residentEnv.TUNEL_TEST_OLLAMA_URL = `http://127.0.0.1:${ollamaPort()!}`;
        if (opts.ollamaCatalog) {
          residentEnv.TUNEL_TEST_OLLAMA_CATALOG_URL = `http://127.0.0.1:${ollamaPort()!}/catalog/api/tags`;
        }
      }

      // Wait for the tunnel listener before starting the control-plane dialer.
      // The log entry follows both control-plane and plain-WebSocket binds.
      const tunnelUps = (): number => {
        if (!existsSync(logPath)) return 0;
        return readFileSync(logPath, 'utf8').split('tunneld listening').length - 1;
      };
      const spawnTunnel = (): ChildProcess => {
        // The tunnel rejects relays outside its own configured app range.
        const child = spawn(TUNNELD, ['run', '--config', tunneldToml], {
          stdio: ['ignore', logs, logs], env: { ...process.env, ...appPortsEnv },
        });
        spawned.push(child);
        return child;
      };
      // Preserve ports on restart because pairing and the phone's cached origin
      // identify this server by those addresses.
      const startTunnel = async (): Promise<ChildProcess> => {
        const upsBefore = tunnelUps();
        const child = spawnTunnel();
        liveDaemons.set(child, { name: 'tunneld', log: logPath });
        await until('tunneld is listening', () => tunnelUps() > upsBefore, 10000);
        return child;
      };
      // Retry only first-start address collisions. The tunnel logs listening
      // after all three binds and exits on "Address already in use" if one
      // collides. Other exits fail immediately with the log tail.
      const firstStartTunnel = async (): Promise<ChildProcess> => {
        for (let attempt = 1; ; attempt++) {
          const upsBefore = tunnelUps();
          const logBefore = readFileSync(logPath, 'utf8').length;
          const child = spawnTunnel();
          const exited = () => child.exitCode !== null || child.signalCode !== null;
          await until('tunneld is listening, or has exited', () => tunnelUps() > upsBefore || exited(), 10000);
          if (tunnelUps() > upsBefore) {
            liveDaemons.set(child, { name: 'tunneld', log: logPath });
            return child;
          }
          const said = readFileSync(logPath, 'utf8').slice(logBefore);
          if (!said.includes('Address already in use') || attempt >= TUNNEL_PORT_ATTEMPTS) {
            const tail = said.trimEnd().split('\n').slice(-30).join('\n');
            throw new Error(`tunneld exited before listening (attempt ${attempt} of ${TUNNEL_PORT_ATTEMPTS}, `
              + `ws ${wsPort}, https ${httpsPort}); the end of ${logPath}:\n${tail}`);
          }
          const [ws, https] = await replaceTunnelPorts([wsPort, httpsPort]);
          appendFileSync(logPath, `[walkthrough] ws ${wsPort} or https ${httpsPort} was taken before tunneld `
            + `bound it; starting again on ws ${ws}, https ${https}\n`);
          [wsPort, httpsPort] = [ws!, https!];
          httpsUrl = `https://127.0.0.1:${httpsPort}`;
          writeTunneldToml();
        }
      };
      let daemon = await firstStartTunnel();
      // Do not block initial startup on the card link. Staging talks directly
      // to the fake updater, and `waitForUpdateFrame` covers its normally
      // sub-second initial dial delay. Stories needing relink confirmation
      // use `updaterLinkCount`, including `restartTunnel`. A synchronous wait
      // would add an unrelated network round trip to every stack's startup,
      // including stories that never use deploy cards.
      //
      // On 17 August 2026, five baseline device runs failed 2, 4, 3, 3 and 1
      // cases, versus 2, 2, 0, 3 and 3 with the extra startup wait removed.
      // The wait worsened the `Screen.tap`/`box` race between open and the first
      // control frame in `test/device/stories.test.ts`'s `cold-open` story.
      // That race also reproduced on a clean tree without product changes.
      // Removing the wait reduced failures without eliminating the race.

      let cp: ChildProcess | null = null;
      const startCp = async () => {
        const linkedBefore = cpLinkCount();
        // Use a separate group so teardown also kills residents launched as
        // children under `--no-systemd`.
        cp = spawn(CP, ['--config', cpToml, '--no-systemd', 'serve'], {
          stdio: ['ignore', logs, logs], detached: true, env: residentEnv,
        });
        spawned.push(cp);
        liveDaemons.set(cp, { name: 'tunel-cp', log: logPath });
        await until(
          'a control plane has linked up with tunneld',
          () => cpLinkCount() > linkedBefore,
          10000,
        );
        // Require a shared lease: link readiness and visible proof bytes can
        // precede the disk publisher's exclusive-lease release.
        await until('this control plane has completed its first disk publication',
          () => cp?.pid !== undefined && diskObservationPublished(path.join(dir, 'adapter.sock'), cp.pid), 10000);
      };
      await startCp();
      // Dictation uses a separately dialed socket. Wait for it before allowing
      // a press, which would otherwise receive a startup `unavailable` refusal.
      // Only ASR stacks require this extra readiness condition.
      if (opts.asrMode) {
        await until(
          'the control plane dictation relay has linked up with tunneld',
          () => existsSync(logPath)
            && readFileSync(logPath, 'utf8').includes('dictation relay connected'),
          10000,
        );
      }

      // Match the unique model ID on the shim command line, as constructed by
      // `shim_argv` in `launcher.rs`. Use uncatchable SIGKILL for unexpected-exit
      // scenarios. The three helpers differ in what evidence the daemon retains.
      //
      // Wait for execution to stop. Signal delivery alone does not allow pick-up:
      // the launcher must reap its previous child before relaunching, otherwise
      // pick-up is refused as already running.
      const killShim = (modelId: string): void => {
        const pids = spawnSync('pgrep', ['-f', modelId]).stdout.toString()
          .split('\n').map((line) => line.trim()).filter((line) => line.length > 0);
        spawnSync('pkill', ['-9', '-f', modelId]);
        const deadline = Date.now() + 10_000;
        for (const pid of pids) {
          while (stillRunning(pid)) {
            if (Date.now() > deadline) throw new Error(`pid ${pid} was killed for ${modelId} and is still running`);
            // Keep this synchronous because callers expose synchronous helpers.
            // Yielding would return control to the story before the kill completes.
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10);
          }
        }
      };

      const serverPubHex = JSON.parse(
        execFileSync('cat', [path.join(dir, 'keys.json')]).toString(),
      ).noise_pub as string;

      // Pair lazily, then resume a second `Conn` with the same keys to enable
      // receipt dispatch. Pairing alone installs no ongoing receive pipeline.
      // Await each `chat_ack` to stay within inbound capacity, as documented
      // on `Stack.emitRecord`.
      let emitConn: Conn | null = null;
      // Key waiters by nonce because callers may overlap even though each
      // seeding loop awaits acknowledgements sequentially.
      const chatAckWaiters = new Map<string, (ack: { delivered: boolean; reason?: string }) => void>();

      // Pair the update subscriber lazily and retain all received update frames.
      // A wait begun after its frame arrives must still match that replay or
      // live frame.
      let updateConn: Conn | null = null;
      const updateFrames: Frame[] = [];

      const asrControl = async (command: Record<string, unknown>): Promise<Record<string, unknown>> => {
        if (!asr) throw new Error('this stack has no fake ASR service');
        return await fakeAsrControl(asrControlPath, command);
      };

      const stack: Stack = {
        wsUrl: `ws://127.0.0.1:${wsPort}/ws`,
        httpsUrl,
        diagnosticsDir: () => path.join(dir, 'diagnostics'),
        pairUrl(): string {
          const bundle = {
            token: this.token(),
            server_pub_hex: serverPubHex,
            ws_url: `wss://127.0.0.1:${httpsPort}/ws`,
            wg_endpoint: '',
            wg_subnet_base: '',
          };
          const frag = Buffer.from(JSON.stringify(bundle), 'utf8').toString('base64url');
          return `${httpsUrl}/#pair=${frag}`;
        },
        serverPubHex,
        dir,
        diskPublicationComplete(): boolean {
          return cp?.pid !== undefined && diskObservationPublished(adapterSocket, cp.pid);
        },
        holdDiskPublicationLease: () => holdDiskLease('--exclusive'),
        holdDiskAdmissionLease: () => holdDiskLease('--shared'),
        asrJournal(): FakeAsrJournalEntry[] {
          if (!existsSync(asrJournalPath)) return [];
          return readFileSync(asrJournalPath, 'utf8').split('\n').filter(Boolean)
            .map((line) => JSON.parse(line) as FakeAsrJournalEntry);
        },
        async releaseAsr(ingressId: string): Promise<void> {
          await asrControl({ cmd: 'release', ingress_id: ingressId });
        },
        async setAsrMode(mode: FakeAsrMode): Promise<void> {
          await asrControl({ cmd: 'set-mode', mode });
        },
        async asrState(): Promise<FakeAsrState> {
          const reply = await asrControl({ cmd: 'state' });
          return reply as unknown as FakeAsrState;
        },
        async sendAsrPartial(ingressId: string): Promise<void> {
          await asrControl({ cmd: 'send-partial', ingress_id: ingressId });
        },
        async sendLateAsr(ingressId: string): Promise<{ sent: boolean; closed: boolean }> {
          try {
            const reply = await asrControl({ cmd: 'send-late', ingress_id: ingressId });
            return { sent: reply.ok === true, closed: reply.closed === true };
          } catch {
            const state = await this.asrState();
            return { sent: false, closed: state.closed.includes(ingressId) };
          }
        },
        token: () => execFileSync(TUNNELD, ['issue-token', '--config', tunneldToml]).toString().trim(),
        // Read the ID before EOF. The resident inherits the launcher's stdout
        // and retains the pipe for its lifetime, so `execFileSync` or `spawnSync`
        // would wait for the resident to exit.
        async startResident(residentName: string): Promise<string> {
          const projectDir = path.join(dir, 'work', residentName);
          mkdirSync(path.join(projectDir, 'agents'), { recursive: true });
          writeFileSync(path.join(projectDir, 'agents', 'mandate.md'), `be the ${residentName} resident`);
          const proc = spawnWithDiskAdmissionLease(adapterSocket, CP, [
            '--config', cpToml, '--no-systemd', 'start',
            '--dir', projectDir, '--mandate', path.join(projectDir, 'agents', 'mandate.md'),
          ], { stdio: ['ignore', 'pipe', 'pipe'], env: residentEnv });
          const id = await residentModelId(proc);
          proc.stdout!.destroy();
          // The resident inherits stderr. Keep the bounded listener draining
          // after its id arrives; closing it can break later reconnect logging.
          return id;
        },
        async waitForResidentSession(modelId: string): Promise<void> {
          await until(`${modelId} has a running harness session`, () => {
            let raw: string;
            try { raw = readFileSync(path.join(dir, 'residents.json'), 'utf8'); }
            catch (error) {
              if ((error as NodeJS.ErrnoException).code === 'ENOENT') return false;
              throw error;
            }
            const rows: unknown = JSON.parse(raw);
            if (!rows || typeof rows !== 'object' || Array.isArray(rows)) {
              throw new Error(`${modelId} has an invalid resident registry`);
            }
            const row = (rows as Record<string, { state?: string; session_id?: string } | null>)[modelId];
            if (row === undefined || row?.state === 'starting') return false;
            if (row?.state !== 'running') {
              throw new Error(`${modelId} cannot register a running session: state ${String(row?.state)}`);
            }
            return typeof row.session_id === 'string' && row.session_id.length > 0;
          }, RESIDENT_START_WAIT_MS);
        },
        async emitRecord(modelId: string, text: string): Promise<void> {
          if (!emitConn) {
            const keys = generateDeviceKeys();
            const pairConn = new Conn({
              keys, cache: new TraceCache(1), connect: () => wsTransport(this.wsUrl),
            });
            const state = await pairConn.pair({
              token: this.token(),
              server_pub_hex: serverPubHex,
              ws_url: this.wsUrl,
              wg_endpoint: '',
              wg_subnet_base: '10.7.0',
            });
            pairConn.dispose();
            const conn = new Conn({
              keys, cache: new TraceCache(16), connect: () => wsTransport(this.wsUrl),
            });
            conn.on((e) => {
              if (e.kind !== 'frame' || e.frame.channel !== 'control' || e.frame.type !== 'chat_ack') return;
              const body = e.frame.body as { nonce?: string; delivered?: boolean; reason?: string };
              const wake = body.nonce === undefined ? undefined : chatAckWaiters.get(body.nonce);
              if (!wake) return;
              chatAckWaiters.delete(body.nonce!);
              wake({ delivered: body.delivered === true, ...(typeof body.reason === 'string' ? { reason: body.reason } : {}) });
            });
            await conn.resume(state);
            // Subscribe before sending on this socket so the first acknowledgement
            // cannot arrive before the subscription. Only future receipts are needed.
            conn.subscribe('control', 'live');
            emitConn = conn;
          }
          const nonce = emitConn.sendChat(modelId, text);
          if (nonce === null) throw new Error(`no link to send the chat "${text}" on — the emitting connection is down`);
          const ack = await new Promise<{ delivered: boolean; reason?: string }>((resolve, reject) => {
            // Fail if the control plane never acknowledges instead of leaving
            // the story pending indefinitely.
            const timer = setTimeout(() => {
              chatAckWaiters.delete(nonce);
              reject(new Error(`no chat_ack for "${text}" within 10s — the control plane never answered`));
            }, 10_000);
            chatAckWaiters.set(nonce, (a) => { clearTimeout(timer); resolve(a); });
          });
          if (!ack.delivered) {
            throw new Error(`the control plane refused the chat "${text}": ${ack.reason ?? 'no reason given'}`);
          }
        },
        killResident: killShim,
        strandResident(modelId: string): void {
          // Match the launch record beside the adapter socket, named by `unit_for`.
          rmSync(path.join(dir, `.resident-${modelId}.service`), { force: true });
          killShim(modelId);
        },
        handoffResident(modelId: string): string {
          const out = execFileSync(CP, ['--config', cpToml, '--no-systemd', 'handoff', modelId],
            { stdio: ['ignore', 'pipe', logs] }).toString();
          const sessionId = out.match(/(?:claude --resume|codex resume) (\S+)/)?.[1];
          if (!sessionId) throw new Error(`handoff printed no resume line; it said: ${out}`);
          // Kill only after recording handoff, as required by `Stack.handoffResident`.
          killShim(modelId);
          return sessionId;
        },
        refuseSandbox(on: boolean): void {
          const file = path.join(dir, 'sandbox-refused');
          if (on) writeFileSync(file, 'refuse\n');
          else rmSync(file, { force: true });
        },
        registryState(modelId: string): string {
          const registryPath = path.join(dir, 'residents.json');
          if (!existsSync(registryPath)) return 'absent';
          const raw = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { state?: string }>;
          return raw[modelId]?.state ?? 'absent';
        },
        codexJournal(): CodexJournalEntry[] {
          if (!existsSync(codexJournalPath)) return [];
          // Ignore a partial final append so journal reads inside assertions do
          // not report incomplete fixture output as a resident failure.
          return readFileSync(codexJournalPath, 'utf8')
            .split('\n')
            .filter((line) => line.trim().length > 0 && line.endsWith('}'))
            .map((line) => JSON.parse(line) as CodexJournalEntry);
        },
        ollamaJournal(): OllamaJournalEntry[] {
          if (!existsSync(ollamaJournalPath)) return [];
          return readFileSync(ollamaJournalPath, 'utf8')
            .split('\n')
            .filter((line) => line.trim().length > 0 && line.endsWith('}'))
            .map((line) => JSON.parse(line) as OllamaJournalEntry);
        },
        cpLinks: cpLinkCount,
        updaterLinks: updaterLinkCount,
        async restartControlPlane(): Promise<void> {
          const oldCp = cp;
          if (!oldCp) throw new Error('the control plane was not running before restart');
          liveDaemons.delete(oldCp);
          await killAndWaitForExit(oldCp, () => killGroup(oldCp));
          cp = null;
          await startCp();
        },
        async withControlPlaneStopped(mutate): Promise<void> {
          const oldCp = cp;
          if (!oldCp) throw new Error('the control plane was not running before durable mutation');
          liveDaemons.delete(oldCp);
          await killAndWaitForExit(oldCp, () => killGroup(oldCp));
          cp = null;
          try {
            mutate({ registryPath: path.join(dir, 'residents.json'), traceDir: path.join(dir, 'traces') });
          } finally {
            await startCp();
          }
        },
        async restartTunnel(whileDown?: () => Promise<void>): Promise<void> {
          const linkedBefore = cpLinkCount();
          const updaterLinkedBefore = updaterLinkCount();
          liveDaemons.delete(daemon);
          daemon.kill('SIGKILL');
          // Wait for exit before rebinding. Sending a kill alone does not
          // establish port release.
          await until('the old tunnel has exited', () => daemon.exitCode !== null || daemon.signalCode !== null, 10000);
          if (whileDown) await whileDown();
          daemon = await startTunnel();
          // Wait through the control plane's up-to-four-second redial backoff.
          // Its publications cannot reach the phone until relink.
          await until(
            'a control plane has linked up with the replacement tunnel',
            () => cpLinkCount() > linkedBefore,
            20000,
          );
          // Keep the updater running, matching production tunnel restarts.
          // Relink must replay retained state from that existing updater process.
          await until(
            'tunneld has relinked with the fake updater after the restart',
            () => updaterLinkCount() > updaterLinkedBefore,
            10000,
          );
        },
        async stageDeployCard(opts: DeployStageOptions = {}): Promise<{ requestId: string; serial: number }> {
          return await new Promise((resolve, reject) => {
            const sock = net.connect(stageSocket);
            const timer = setTimeout(() => {
              sock.destroy();
              reject(new Error('the fake updater did not answer stage.sock within 5s'));
            }, 5000);
            sock.on('connect', () => {
              sock.write(JSON.stringify({ cmd: 'stage', ...opts }) + '\n');
            });
            let buf = '';
            sock.on('data', (chunk: Buffer) => {
              buf += chunk.toString('utf8');
              const idx = buf.indexOf('\n');
              if (idx < 0) return;
              clearTimeout(timer);
              const line = buf.slice(0, idx);
              let ack: { ok: boolean; request_id?: string; serial?: number; error?: string };
              try {
                ack = JSON.parse(line);
              } catch (err) {
                reject(err as Error);
                return;
              }
              if (!ack.ok || ack.request_id === undefined || ack.serial === undefined) {
                reject(new Error(`the fake updater refused to stage a card: ${ack.error ?? 'no reason given'}`));
                return;
              }
              resolve({ requestId: ack.request_id, serial: ack.serial });
            });
            sock.on('error', (err) => { clearTimeout(timer); reject(err); });
          });
        },
        async stageRootCard(opts: RootStageOptions): Promise<{ requestId: string }> {
          const ack = await updaterCommand({ cmd: 'root', ...opts });
          return { requestId: String(ack.request_id) };
        },
        async withdrawRootCard(requestId: string): Promise<void> {
          await updaterCommand({ cmd: 'root_withdraw', request_id: requestId });
        },
        async startRootCommand(requestId: string): Promise<void> {
          await updaterCommand({ cmd: 'root_start', request_id: requestId });
        },
        async finishRootCommand(requestId: string, exitCode: number): Promise<void> {
          await updaterCommand({ cmd: 'root_finish', request_id: requestId, exit_code: exitCode });
        },
        async rootResponses(): Promise<RootResponseRecord[]> {
          const ack = await updaterCommand({ cmd: 'root_responses' });
          return ack.responses as RootResponseRecord[];
        },
        helperRequests(): Record<string, unknown>[] {
          if (!existsSync(helperJournal)) return [];
          return readFileSync(helperJournal, 'utf8')
            .split('\n')
            .filter((line) => line.trim().length > 0)
            .map((line) => JSON.parse(line) as Record<string, unknown>);
        },
        async waitForUpdateFrame(match: (frame: Frame) => boolean, timeoutMs = 8000): Promise<Frame> {
          if (!updateConn) {
            // Pair first, then resume a second `Conn` with the same keys. The
            // pairing receive callback accepts only `paired` and `error`. Resume
            // installs rejoin, gap tracking, cache and frame dispatch, as also used
            // by `Phone.open()` and `emitRecord` for receiving acknowledgements.
            const keys = generateDeviceKeys();
            const pairConn = new Conn({
              keys, cache: new TraceCache(1), connect: () => wsTransport(this.wsUrl),
            });
            const state = await pairConn.pair({
              token: this.token(),
              server_pub_hex: serverPubHex,
              ws_url: this.wsUrl,
              wg_endpoint: '',
              wg_subnet_base: '10.7.0',
            });
            pairConn.dispose();
            const conn = new Conn({
              keys, cache: new TraceCache(64), connect: () => wsTransport(this.wsUrl),
            });
            conn.on((e) => {
              if (e.kind === 'frame' && e.frame.channel === 'update') updateFrames.push(e.frame);
            });
            await conn.resume(state);
            // Match the app's `update` subscription with `after_seq: 0, tail: 0`.
            // Existing frames replay from the ring and later frames arrive live.
            conn.subscribe('update', 'backlog');
            updateConn = conn;
          }
          const found = await until(
            'an update-channel frame satisfying the given predicate',
            () => updateFrames.find(match),
            timeoutMs,
          );
          return found;
        },
        appPorts: appRange ? { lo: appRange.lo, hi: appRange.hi } : null,
        appProcesses: () => liveAppProcesses(appChildren),
        stop(): void {
          for (const child of spawned) liveDaemons.delete(child);
          for (const holder of leaseHolders) holder.kill('SIGKILL');
          // Apps have independent process groups and outlive the control plane,
          // so kill them separately.
          for (const app of liveAppProcesses(appChildren)) {
            try { process.kill(-app.pgid, 'SIGKILL'); } catch { /* gone meanwhile */ }
          }
          appRange?.release();
          releaseTunnelPorts([wsPort, httpsPort]);
          emitConn?.dispose();
          updateConn?.dispose();
          killGroup(cp);
          // Allow SIGTERM to close sockets cleanly. Immediate SIGKILL can reset
          // peers and produce unhandled errors without a failed assertion. Follow
          // with SIGKILL after one second to ensure exit. Teardown calls this
          // synchronously, so unref the timer to avoid retaining the test process.
          endProcess(daemon);
          endProcess(updater);
          if (asr) endProcess(asr);
          if (wgHelper) endProcess(wgHelper);
          if (ollama) endProcess(ollama);
          // CLI-launched residents outlive `start`. Match the adapter socket,
          // which is unique to this stack and on every resident command line.
          spawnSync('pkill', ['-f', adapterSocket]);
          // Kill desk commands still waiting at a prompt. They retain no state
          // needed by subsequent stories.
          for (const desk of desksOf.get(dir) ?? []) killGroup(desk);
          desksOf.delete(dir);
        },
      };
      return stack;
    } catch (err) {
      // Startup failed before returning `stop()`, so clean up here.
      for (const child of spawned) {
        liveDaemons.delete(child);
        killGroup(child);
      }
      appRange?.release();
      throw err;
    }
  });
}

function endProcess(child: ChildProcess): void {
  child.kill('SIGTERM');
  setTimeout(() => child.kill('SIGKILL'), 1000).unref();
}

function killGroup(child: ChildProcess | null): void {
  if (!child?.pid) return;
  try { process.kill(-child.pid, 'SIGKILL'); } catch { child.kill('SIGKILL'); }
}

/** The map tracks desk commands by stack so teardown can stop unfinished commands. */
const desksOf = new Map<string, Set<ChildProcess>>();

/** Drive the real `tunneld add-device` command through terminal input and
 * combined output, using the stack config and admin socket. Stub the two
 * external commands to avoid real interface or deploy-key changes:
 *
 * - The `wg` stub records non-show calls and reports handshakes for scratch
 *   `wg0.conf` peers, reproducing a phone whose tunnel is enabled.
 * - The updater stub lists only fingerprints enrolled through the fake
 *   updater, using the real `audit_text` format, and records `trust <fp>`.
 *
 * The scratch config initially contains only `[Interface]`, so the command
 * allocates the first device address. */
export interface DeskRun {
  /** Combine stdout and stderr in arrival order. */
  output(): string;
  count(text: string): number;
  /** Wait for an occurrence count greater than `seen`. */
  waitFor(text: string, seen?: number, timeoutMs?: number): Promise<void>;
  type(line: string): void;
  /** Send SIGINT to the command's entire process group. */
  interrupt(): void;
  exited: Promise<number | null>;
  /** Exclude `show` calls and preserve call order. */
  wgCalls(): string[];
  /** Return trust calls in `trust <fp>` format. */
  trustCalls(): string[];
  wgConf(): string;
  readonly wgConfBefore: string;
}

export function addDevice(stack: Stack, opts: { keyOnly?: boolean } = {}): DeskRun {
  const desk = path.join(stack.dir, 'desk');
  mkdirSync(desk, { recursive: true });
  const conf = path.join(desk, 'wg0.conf');
  const wgConfBefore = '[Interface]\nAddress = 10.7.0.1/24\nListenPort = 51820\n';
  writeFileSync(conf, wgConfBefore);
  const wgLog = path.join(desk, 'wg-calls.txt');
  const trustLog = path.join(desk, 'trust-calls.txt');
  const serverLog = path.join(stack.dir, 'server.log');

  const wg = path.join(desk, 'wg-stub.sh');
  writeFileSync(wg, [
    '#!/bin/sh',
    'if [ "$1" = show ]; then',
    `  while IFS= read -r line; do case "$line" in "PublicKey = "*) printf '%s\\t1700000000\\n' "\${line#PublicKey = }";; esac; done < ${JSON.stringify(conf)}`,
    '  exit 0',
    'fi',
    `echo "$@" >> ${JSON.stringify(wgLog)}`,
    'exit 0',
    '',
  ].join('\n'), { mode: 0o755 });

  const updated = path.join(desk, 'updated-stub.sh');
  writeFileSync(updated, [
    '#!/bin/sh',
    'case "$1" in',
    '  list)',
    '    echo "pinned signers:"',
    '    echo "  none"',
    '    echo',
    "    echo 'candidates awaiting `trust`:'",
    `    grep -o 'enroll trusted .* fingerprint [0-9a-f]*' ${JSON.stringify(serverLog)} | sed 's/.* /  /'`,
    '    exit 0 ;;',
    '  trust)',
    `    echo "trust $2" >> ${JSON.stringify(trustLog)}`,
    '    echo "trusted $2"',
    '    exit 0 ;;',
    'esac',
    'echo "Error: unknown command $1" >&2',
    'exit 1',
    '',
  ].join('\n'), { mode: 0o755 });

  const child = spawn(TUNNELD, [
    'add-device',
    '--config', path.join(stack.dir, 'tunneld.toml'),
    '--wg-conf', conf,
    '--wg-command', wg,
    '--updated-command', updated,
    ...(opts.keyOnly ? ['--key-only'] : []),
  ], {
    // Isolate the foreground command group so Ctrl-C cannot signal the runner.
    detached: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const set = desksOf.get(stack.dir) ?? new Set<ChildProcess>();
  set.add(child);
  desksOf.set(stack.dir, set);
  let out = '';
  child.stdout!.on('data', (d: Buffer) => { out += d.toString(); });
  child.stderr!.on('data', (d: Buffer) => { out += d.toString(); });
  child.stdin!.on('error', () => {});
  let code: number | null | undefined;
  const exited = new Promise<number | null>((resolve) => {
    child.on('exit', (c) => { code = c; set.delete(child); resolve(c); });
  });
  const count = (text: string): number => out.split(text).length - 1;
  const lines = (file: string): string[] =>
    existsSync(file) ? readFileSync(file, 'utf8').split('\n').filter((l) => l !== '') : [];
  return {
    output: () => out,
    count,
    async waitFor(text, seen = 0, timeoutMs = 10_000) {
      try {
        await until(`the computer prints ${JSON.stringify(text)}`, () => count(text) > seen || code !== undefined, timeoutMs);
      } catch (e) {
        throw new Error(`${(e as Error).message}\nthe terminal reads:\n${out}`);
      }
      if (count(text) <= seen) {
        throw new Error(`add-device ended (exit ${code}) before printing ${JSON.stringify(text)}\nthe terminal reads:\n${out}`);
      }
    },
    type(line) { child.stdin!.write(`${line}\n`); },
    interrupt() { process.kill(-child.pid!, 'SIGINT'); },
    exited,
    wgCalls: () => lines(wgLog),
    trustCalls: () => lines(trustLog),
    wgConf: () => readFileSync(conf, 'utf8'),
    wgConfBefore,
  };
}
