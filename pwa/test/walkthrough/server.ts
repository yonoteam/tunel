// The server half of the walkthrough: a real `tunneld`, a real `tunel-cp`, and
// real residents running a fake harness, booted into a scratch directory.
//
// Nothing here is a stand-in for the control plane. A story that asserts on
// what the phone shows is only worth having if what it is talking to behaves
// the way the deployed server does — the two defects this harness was built to
// reproduce both live in the server, and a fake one would have been written to
// match the app's expectations rather than the server's actual behaviour, so it
// would have reproduced neither.
import { createHash } from 'node:crypto';
import { execFileSync, spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { appendFileSync, mkdirSync, writeFileSync, readFileSync, readlinkSync, linkSync, existsSync, rmSync, openSync } from 'node:fs';
import net from 'node:net';
import tls from 'node:tls';
import path from 'node:path';
import { crossStackBinaries } from '../helpers/cross-stack-binaries.js';
import { Conn } from '../../src/conn.js';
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
/** The stand-in for `claude` every resident in a stack runs, and `claude_bin`
 *  in its config. Exported because the control plane decides whether a
 *  terminal holds a session by matching `argv[0]`'s file name against exactly
 *  this path's, so a story that needs to stand in the process table as that
 *  terminal has to run this same file.
 *
 *  That match is also why the fixture re-execs itself under its own basename.
 *  A `#!/usr/bin/env bash` script carries `bash` in `argv[0]`, so without the
 *  re-exec the scan can never match anything the walkthrough runs, no story
 *  can produce a held session, and the refusal that protects a transcript from
 *  a second writer is untested here. */
/** How long this stack's control plane answers the usage limits from its
 *  last reading (`TUNEL_TEST_USAGE_CACHE_MS`), in place of the shipped thirty
 *  seconds. Long enough that a "Check again" tapped the moment an answer lands
 *  is still answered from the cache on a machine busy running every gate at
 *  once, short enough that a story can wait it out. */
export const USAGE_CACHE_MS = 10_000;

/** Shared with the phone fixture: a wait expiring means the resident never
 * spoke, rather than that a launch acknowledgement arrived too soon. */
export const RESIDENT_START_WAIT_MS = 30_000;

/** How often a stack started with `foundScan` looks for Claude Code
 *  processes a resident started (`TUNEL_TEST_ONLY_FOUND_SCAN_MS`), on top of
 *  its sweep. Not free: under `--no-systemd` each resident's process list is
 *  found by walking every entry of `/proc` and reading its `stat`, once per
 *  resident per scan. So only the stacks whose stories watch a found Claude
 *  Code appear and go ask for it; every other stack scans once per sweep, as
 *  production does. */
export const FOUND_SCAN_MS = 500;

export const FAKE_HARNESS = path.join(__dirname, 'fixtures', 'fake-harness.sh');

/** The test-only executable configured as `codex_bin`. It presents the fake
 *  app-server's supported no-turn version, derives a stable resident key from
 *  its parent shim's `--model-id`, and passes that key only to the fake server.
 *  The real protocol stand-in is `FAKE_CODEX_APP_SERVER` below.
 *
 *  Unlike `FAKE_HARNESS` it does **not** re-exec itself under its own
 *  basename, so it stands in the process table as `node`. That is deliberate
 *  and costs nothing here: the scan that reads `argv[0]` also requires the
 *  session id as a complete argument, and `codex resume` reaches a thread
 *  through its picker or `--last` without ever putting the thread id there —
 *  a weakening the control plane records at the site rather than claiming as
 *  protection. So no Codex process, real or fake, can satisfy that scan, and a
 *  fixture that looked as though it could would let a story assert something
 *  production cannot do. */
export const FAKE_CODEX = path.join(__dirname, 'fixtures', 'fake-codex-launcher.mjs');

/** The stand-in for the root-owned `tunel-wg-helper`, spawned only by a stack
 *  that asked for fake tunnel addresses — see `StackOptions.fakeTunnelAddresses`
 *  and the fixture's own header. Run with the Node binary itself, like
 *  `fake-updater.mjs`, so it needs no execute bit and no cargo build. */
const FAKE_WG_HELPER = path.join(__dirname, 'fixtures', 'fake-wg-helper.mjs');
const FAKE_ASR = path.join(__dirname, 'fixtures', 'fake-asr.mjs');
/** The stand-in for Ollama, spawned only by a stack that asked for one
 *  (`StackOptions.ollama`). Run with the Node binary itself. */
const FAKE_OLLAMA = path.join(__dirname, 'fixtures', 'fake-ollama.mjs');
/** Where every stack's daemons look for Ollama when the story started no fake:
 *  a loopback port nothing listens on, so a connect is refused at once. Never
 *  the shipped address, where a real Ollama on the developer's machine would
 *  answer. */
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

/** One newline-delimited exchange with the deterministic ASR peer's control
 * socket. Exported so fixture tests can prove framing and failure behavior. */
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

/** The address prefix a stack invents tunnel addresses from, shared by the
 *  daemon's knob and the fake helper so the two cannot disagree about which
 *  addresses this pretend interface holds peers for.
 *
 *  Deliberately not `10.7.0.`, the subnet the installers use: nothing here is
 *  a WireGuard interface, and an address that looked like a real one would
 *  read, in a log or a journal line, as though a test had touched the
 *  operator's own tunnel. Exported because a story that needs an address the
 *  helper will *not* recognise has to know what it is avoiding. */
export const TEST_TUNNEL_ADDRESS_BASE = '10.99.0.';

/** Whether the stories can run at all. Debug binaries are what `cargo test`
 *  leaves behind; without them the walkthrough skips rather than fails, the
 *  same way the pairing integration test does. */
export const binariesBuilt = existsSync(TUNNELD) && existsSync(CP) && existsSync(RESIDENT);

/** Project-owned scratch, never a system temp path. A run may select a fresh
 *  task-specific root so evidence runs do not overwrite older work.
 *
 * Defaults live under the main repository rather than this checkout. That
 * keeps linked-worktree paths below AF_UNIX's short path limit. The worktree
 * hash prevents concurrent checkouts from sharing scratch state. The run id
 * prevents a detached daemon left by an interrupted test process from
 * reconnecting to a later run after its story directory is recreated. */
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
      // A source archive has no Git metadata; keep its scratch local.
    }
    // Keep the historical fixed-width root shape. Besides fitting AF_UNIX,
    // the control plane deliberately recognizes only this narrow project-
    // owned scratch namespace for its synthetic MCP relay. Fold both checkout
    // and invocation into that one suffix so interrupted runs cannot be
    // rejoined without lengthening or broadening the authorized path.
    const invocation = createHash('sha256')
      .update(path.resolve(repoRoot))
      .update('\0')
      .update(runId)
      .digest('hex')
      .slice(0, 8);
    const gate = deviceRun ? 'device' : 'walkthrough';
    return path.join(commonRepoRoot, 'tmp', `${gate}-${invocation}`);
  }

  const base = path.resolve(repoRoot, configured);
  // A configured evidence root refuses collisions instead of clearing old
  // artifacts. Device stories use a compact sibling root rather than a child:
  // every stack opens AF_UNIX sockets below its story directory, and adding
  // `/device` here pushed configured evidence runs past this host's SUN_LEN.
  // Prefixing the configured root's basename keeps the gates separate without
  // lengthening the socket path by another directory component.
  return deviceRun
    ? path.join(path.dirname(base), `d${path.basename(base)}`)
    : base;
}

const SCRATCH = scratchRootForRun(
  REPO,
  configuredScratch,
  process.env.TUNEL_RUN_DEVICE === '1',
);

// A port is picked here, released, and bound by tunneld a moment later. Picked
// from the kernel's ephemeral range, any outgoing connection on the machine
// can be handed it in between — measured: tunneld exiting with "Address already
// in use" under a full gate. Below that range the kernel never assigns a port
// on its own, so only another explicit bind can collide.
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

/** How many random ports one tunnel port pick tries before giving up. */
const TUNNEL_PORT_TRIES = 50;

/** Random ports in the browser-safe band below the ephemeral floor. */
function* randomTunnelPorts(floor: number): Generator<number> {
  for (let attempt = 0; attempt < TUNNEL_PORT_TRIES; attempt++) {
    yield BROWSER_FIXTURE_PORT_FLOOR
      + Math.floor(Math.random() * (floor - BROWSER_FIXTURE_PORT_FLOOR));
  }
}

/** Claims the next candidate that is not in `taken` and nobody else holds,
 *  then binds `server` to it to prove it is free, and answers its port, still
 *  claimed. The claim comes first: a port another stack has picked but whose
 *  `tunneld` has not bound it yet probes as free, and only its claim says
 *  otherwise. A candidate that cannot be bound is unclaimed and skipped. */
async function listenBelowEphemeral(
  server: net.Server,
  taken: number[],
  candidates: Iterator<number>,
  claimDir: string,
  floor: number,
  tried: { count: number },
): Promise<number> {
  for (let next = candidates.next(); !next.done; next = candidates.next()) {
    tried.count++;
    const port = next.value;
    if (taken.includes(port)) continue;
    if (!claimPort(port, claimDir)) continue;
    const bound = await new Promise<boolean>((resolve) => {
      server.once('error', () => resolve(false));
      server.listen(port, '127.0.0.1', () => resolve(true));
    });
    if (bound) return port;
    unclaimPort(port, claimDir);
  }
  // Names what a reader of a gate failure needs to tell a full or stale claim
  // directory from a busy port range.
  throw new Error(`no free, unclaimed tunnel port below the ephemeral floor ${floor} `
    + `after ${tried.count} candidates tried; claims in ${claimDir}`);
}

type PortOpts = {
  /** The exact candidate sequence, in place of random picks in the band. */
  candidates?: readonly number[];
  /** Where the claims are written; `TUNNEL_PORT_CLAIMS` unless a test says. */
  claimDir?: string;
};

/** Picks `count` distinct free ports in the browser-safe band for one stack's
 *  `tunneld`, each claimed in `TUNNEL_PORT_CLAIMS` before it is probed. The
 *  probe's socket closes on return, but the claims stay with this process
 *  until `releaseTunnelPorts`, so no other stack is offered them between this
 *  pick and `tunneld`'s bind. A pick that fails part-way releases what it
 *  claimed. A claim whose process has exited is taken over (`claimPort`). */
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
  mkdirSync(claimDir, { recursive: true });
  const servers: net.Server[] = [];
  const ports: number[] = [];
  const tried = { count: 0 };
  let picked = false;
  try {
    for (let i = 0; i < count; i++) {
      const server = net.createServer();
      servers.push(server);
      ports.push(await listenBelowEphemeral(server, ports, candidates, claimDir, floor, tried));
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

/* ---------------------------------------------------------------------------
 * App ports
 * ------------------------------------------------------------------------- */

/** The public app ports the daemons are compiled with (`proto::app::APP_PORTS`)
 *  and what is added to one to reach the port the app itself listens on
 *  (`APP_LOOPBACK_OFFSET`). The deployed server on this host binds the first
 *  on its tunnel address and the second on loopback whenever the operator
 *  opens an app; see `reserveAppPortRange` for when a stack takes them anyway. */
const COMPILED_APP_PORTS = { lo: 8600, hi: 8799 } as const;
export const APP_LOOPBACK_OFFSET = 10000;

/** Where an app-port claim is written: one file per port, named by the port,
 *  holding the claiming process's pid. Beside both gates' scratch roots rather
 *  than inside either, because the walkthrough and the device suite can run at
 *  the same time and bind the same loopback ports. */
const APP_PORT_CLAIMS = path.join(path.dirname(SCRATCH), 'app-port-claims');

/** A contiguous range of public app ports this process has claimed, for one
 *  stack's daemons to be handed as `TUNEL_TEST_APP_PORTS`. */
export interface AppPortRange {
  lo: number;
  hi: number;
  /** Removes the claim files. Idempotent. */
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

/** The pid a claim file names, or null when it names none. */
function claimHolder(file: string): number | null {
  let text: string;
  try { text = readFileSync(file, 'utf8').trim(); } catch { return null; }
  if (!/^[1-9][0-9]*$/.test(text)) return null;
  return Number(text);
}

/** Writes the claim for one port in `dir`, or answers false when it is held.
 *
 *  **A claim appears with its content or not at all.** It is written to a
 *  private temporary file and then hard-linked to the claim's name, which
 *  fails with `EEXIST` if the name is taken. `writeFileSync` with `wx` creates
 *  the file and then writes it, and a racing worker reading in between saw an
 *  empty claim, read it as nobody's and took a claim its owner still held.
 *  For the same reason a claim that names no pid is held, not dead.
 *
 *  A claim whose writer has exited — a worker killed mid-run — is taken over:
 *  removed, then linked like any other. Not airtight: two workers that read
 *  the same dead claim at the same instant can each remove it, the second
 *  removing the first's fresh claim, and both win. That needs a dead claim and
 *  two takers within microseconds of each other; the loser would see its app
 *  refused `port-unavailable`, loudly, not a silent pass. Exported, with `dir`
 *  a parameter, for `ports.test.ts`. */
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

/** Removes this process's claim on one port in `dir`, and nobody else's. */
export function unclaimPort(port: number, dir: string = APP_PORT_CLAIMS): void {
  const file = path.join(dir, String(port));
  if (claimHolder(file) === process.pid) rmSync(file, { force: true });
}

/** Where a tunnel port claim is written, one file per port like the app
 *  port claims beside it, and for the same reason beside both gates' scratch
 *  roots: every stack in every vitest worker, checkout and gate picks
 *  `tunneld`'s two ports from the same band. */
export const TUNNEL_PORT_CLAIMS = path.join(path.dirname(SCRATCH), 'tunnel-port-claims');

/** Removes this process's claims on `ports`. Idempotent. */
export function releaseTunnelPorts(ports: readonly number[], claimDir: string = TUNNEL_PORT_CLAIMS): void {
  for (const port of ports) unclaimPort(port, claimDir);
}

/** Runs `body`; if it throws, releases whatever `current()` returns at that moment and rethrows. */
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

/** Picks `old.length` new ports, then releases `old`. The old ports are still
 *  claimed while the new ones are picked, so the new ones are never them. */
export async function replaceTunnelPorts(old: readonly number[], opts: PortOpts = {}): Promise<number[]> {
  const fresh = await freeDistinctPorts(old.length, opts);
  releaseTunnelPorts(old, opts.claimDir);
  return fresh;
}

/** Whether a port can be bound on loopback right now. */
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

/** Claims `lo..hi` and checks every port and its loopback partner can be
 *  bound now; on any failure releases what it claimed and answers null. */
async function tryClaimAppRange(lo: number, hi: number): Promise<AppPortRange | null> {
  const claimed: number[] = [];
  let ok = true;
  for (let p = lo; p <= hi && ok; p++) {
    if (claimPort(p)) claimed.push(p);
    else ok = false;
  }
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

/** Finds `n` contiguous public app ports whose loopback partners (`+
 *  APP_LOOPBACK_OFFSET`) are free too, and claims them.
 *
 *  `freeDistinctPorts` cannot do this: it answers scattered single ports, and
 *  an app range is a range. The claim is a file per port under
 *  `APP_PORT_CLAIMS`, created exclusively, so a second vitest worker — which
 *  shares no memory with this one — skips a range this one holds, from the
 *  moment it is claimed until the stack that holds it stops. A bind probe is
 *  still made, because a process outside this suite may hold a port with no
 *  claim file at all.
 *
 *  **Where the range comes from is the one choice, and it is a trade.**
 *
 *  - By default, below the kernel's ephemeral floor (where only an explicit
 *    bind can collide) and clear of the compiled range and its partners.
 *    Daemons handed such a range start, check and relay apps exactly as in
 *    production — but **the phone never frames them**: `isFramableAppOrigin`
 *    (`pwa/src/views/app-frame.ts`) checks the compiled range, deliberately
 *    with no test seam, so the screen says "not one tunel opens".
 *  - `framable: true` takes the range from the compiled one instead, scanned
 *    from the top down. That is the only way a story can see a frame drawn,
 *    in jsdom or in WebKit. The deployed server on this host hands out the
 *    same ports **from the bottom up** (`PortMap::port_for`, lowest free
 *    first) and binds their loopback partners whenever the operator opens an
 *    app; the bind probe skips any it holds. What remains is the window while
 *    a story runs: an operator opening an app the deployed server maps to a
 *    port this stack holds is refused `port-unavailable` until the story ends.
 *    The public half does not collide — the deployed relay binds the tunnel
 *    address, a stack's binds loopback. */
export async function reserveAppPortRange(n: number, opts: { framable?: boolean } = {}): Promise<AppPortRange> {
  if (!Number.isSafeInteger(n) || n < 1) throw new RangeError('an app port range needs at least one port');
  mkdirSync(APP_PORT_CLAIMS, { recursive: true });
  if (opts.framable) {
    for (let hi = COMPILED_APP_PORTS.hi; hi - n + 1 >= COMPILED_APP_PORTS.lo; hi--) {
      const range = await tryClaimAppRange(hi - n + 1, hi);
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
    // A public port inside the compiled range, or inside the loopback ports
    // the deployed server's own apps listen on. (A partner inside the compiled
    // range would need a public port below 1024, which `lo` never is.)
    if (overlaps(lo, hi, COMPILED_APP_PORTS) || overlaps(lo, hi, compiledPartners)) continue;
    const range = await tryClaimAppRange(lo, hi);
    if (range) return range;
  }
  throw new Error(`no ${n} contiguous app ports with free loopback partners after 100 tries`);
}

/** One app process a stack's control plane started and recorded, read from
 *  the record `ChildAppLauncher` keeps (`app-children.json` in the store
 *  directory). */
export interface AppProcess {
  unit: string;
  pgid: number;
  /** The folder the app runs in, read off the process itself. */
  cwd: string;
}

/** Field 22 of `/proc/<pid>/stat`, the process's start time, or null. Counted
 *  from the last `)`, since the name before it may hold spaces. */
function startTicks(pid: number): number | null {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    // fields[0] is field 3 (the state), so field 22 is fields[19].
    if (fields[0] === 'Z') return null;
    const ticks = Number(fields[19]);
    return Number.isSafeInteger(ticks) ? ticks : null;
  } catch {
    return null;
  }
}

/** The live app processes the record at `stateFile` names: a recorded leader
 *  that has exited, or whose pid now belongs to another process (a different
 *  start time), is not one. */
export function liveAppProcesses(stateFile: string): AppProcess[] {
  if (!existsSync(stateFile)) return [];
  let records: { unit: string; pgid: number; start_time: number }[];
  try {
    records = JSON.parse(readFileSync(stateFile, 'utf8'));
  } catch {
    // Read mid-replace is impossible (the launcher renames a whole file into
    // place), so this is a file nobody can read: report nothing rather than
    // fail a story inside a predicate.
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

/** Whether a pid is a process that is still executing.
 *
 *  A zombie counts as stopped: it has run its last instruction and is only
 *  waiting for its parent to collect the status, which is exactly the point at
 *  which a launcher holding its handle can reap it and launch again. Polling
 *  for the `/proc` entry to disappear instead would wait on that parent
 *  getting round to it. */
function stillRunning(pid: string): boolean {
  let stat: string;
  try {
    stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
  } catch {
    return false;
  }
  // The second field is the executable name in parentheses and may contain
  // spaces and parentheses of its own, so the state letter is found from the
  // last `)` rather than by splitting the line.
  return !stat.slice(stat.lastIndexOf(')') + 2).startsWith('Z');
}

/** Every stack daemon this process started and has not stopped on purpose
 *  (each is removed before its signal), with its name and log. `until` checks
 *  them every turn, because a clock cannot tell a slow daemon from a dead one:
 *  a dead one fails the wait at once, quoting its own last lines. */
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

/** Waits for something to become true, polling. Every wait in the walkthrough
 *  is against a real server doing real work, so nothing here can be a fixed
 *  sleep long enough to be reliable without also being long enough to hurt.
 *
 *  The predicate may be asynchronous; its answer is awaited, never read as a
 *  promise. A stack daemon found dead fails the wait at once (`liveDaemons`). */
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
  /** Where the phone connects, as the pairing bundle carries it. */
  wsUrl: string;
  /** The origin a real browser loads the app from, e.g.
   *  `https://127.0.0.1:41234`. The same origin the pairing bundle's
   *  `ws_url` names — `connect-src 'self'` refuses anything else, and this
   *  is the only origin in the stack that serves both the bundle and `/ws`. */
  httpsUrl: string;
  /** A URL that pairs a browser with no interaction at all: the app reads a
   *  `#pair=` fragment and enrols on load (`pwa/src/app.ts`). Each call mints
   *  a fresh enrolment token, because a token is redeemed once and a reused
   *  URL fails as unknown rather than enrolling a second device. */
  pairUrl(): string;
  serverPubHex: string;
  /** A fresh enrolment token — one per device that pairs. */
  token(): string;
  dir: string;
  /** Whether this control plane's latest disk observation is durably
   * published and its exclusive admission lease has been released. This is
   * the fixture's signal for retrying an explicitly transient admission
   * refusal; visible proof bytes alone precede that release. */
  diskPublicationComplete(): boolean;
  /** Holds the same exclusive lease used while publishing a disk decision.
   * The returned release resolves only after the holder exits. Tests use it
   * to prove the legitimate nonblocking admission refusal and its recovery
   * without trying to land on the sampler's clock. */
  holdDiskPublicationLease(): Promise<() => Promise<void>>;
  /** Fixed metadata from the deterministic ASR peer; never PCM/context/text. */
  asrJournal(): FakeAsrJournalEntry[];
  /** Releases one accepted held request, never whichever request is newest. */
  releaseAsr(ingressId: string): Promise<void>;
  /** Selects the next deterministic response mode without restarting CP. */
  setAsrMode(mode: FakeAsrMode): Promise<void>;
  asrState(): Promise<FakeAsrState>;
  sendAsrPartial(ingressId: string): Promise<void>;
  sendLateAsr(ingressId: string): Promise<{ sent: boolean; closed: boolean }>;
  /** Starts a resident in its own directory under the stack, and returns the
   *  model id the control plane assigned it.
   *
   *  Always a Claude resident, by choice rather than by limitation: the CLI
   *  underneath does take a harness word, and this deliberately does not pass
   *  one. The operator's own way of starting a Codex resident is the app's
   *  inline launch composition, so a story that wants one launches it the way a person
   *  does rather than through a seam that exists only in a test. */
  startResident(name: string): Promise<string>;
  /** Waits for a fresh resident's registered, running harness session before
   * positive fixture setup. Launch acknowledgement alone does not imply this.
   * Does not retry a chat or establish readiness after a reconnect. */
  waitForResidentSession(modelId: string): Promise<void>;
  /** Sends one chat message to a resident as a genuine second device, and
   *  returns once the control plane has acked its delivery. The fake harness
   *  echoes whatever text it is sent back into the trace
   *  (`fixtures/fake-harness.sh`), so this is how a story seeds many
   *  records fast — through the real `chat` channel and a real Noise
   *  session, paired once on first use and kept open, rather than through
   *  the composer and Send slider a person actually taps. Sixty of those
   *  would each cost a real UI round trip; this costs one handshake and
   *  sixty acked frames.
   *
   *  Three things a caller has to know about what actually lands, not
   *  guessed but read off `deliver_chat` in
   *  `crates/tunel-cp/src/daemon/commands.rs`:
   *
   *  - **One call writes two trace records, not one.** `deliver_chat` records
   *    the operator's own message via `user_message_trace_value` *and* sends
   *    it to the resident, whose reply (here, the fake harness's echo) is a
   *    second, separate record. A seed of `n` calls produces `2n` records in
   *    the trace, not `n`.
   *  - **The phone's own `TraceCache` caps each channel at 512
   *    (`new TraceCache(512)`, `pwa/src/cache.ts`).** A seed that pushes a
   *    channel's total past that — easy to do once the doubling above is
   *    accounted for — evicts from the front, and a story reading the tail
   *    afterward sees eviction gap markers rather than the trace it thought
   *    it had written.
   *  - **This returns once the control plane has acked delivery to the
   *    resident's shim — not once the echo has been recorded or rendered.**
   *    A caller still waits on the record it cares about actually appearing
   *    on screen (`Screen.waitForText`), never on the seeding loop having
   *    finished. The ack is awaited because chat has real backpressure:
   *    inbound frames are handled by at most `MAX_INBOUND_WORKERS` (32)
   *    threads, and a chat arriving above that capacity is *refused* — acked
   *    `delivered: false` and never queued, because `deliver_chat` has no
   *    queue or retry by design. An earlier version of this connection was
   *    send-only, so a sixty-message seeding loop went out as one unpaced
   *    burst; under gate-wide load the drain fell behind the burst, every
   *    frame past the cap was refused with nobody listening, and the story
   *    then spent its whole bound waiting for a line the server had already
   *    declined to deliver
   *    (measured 21 August 2026). Awaiting each
   *    ack keeps this driver to one frame in flight — flow control, not a
   *    retry; nothing is ever resent — and a refusal now fails the story at
   *    the send that was refused, with the server's own reason, instead of
   *    as a timeout thirty seconds downstream. */
  emitRecord(modelId: string, text: string): Promise<void>;
  /** Kills a resident's shim out from under the control plane — not the
   *  documented stop (that goes through `tunel-cp`, declares itself in the
   *  registry first, and is what a phone's Stop button drives), but a bare
   *  SIGKILL, the same as the OOM killer or an out-of-band `systemctl kill`
   *  would do. The registry still says `running` until the daemon notices the
   *  connection ended and confirms the process gone — a real gap, since that
   *  confirmation is on the launcher's own clock — which is what a story
   *  about a message arriving with nowhere left to go needs: a model this
   *  device still believes is live, and genuinely is not. */
  killResident(modelId: string): void;
  /** Kills a resident and takes away the evidence a launcher would use to
   *  confirm it gone, which is what leaves a record `unreachable`: the shim's
   *  connection ends, the launcher answers neither "alive" nor "gone", and a
   *  death nothing can confirm is not a stop.
   *
   *  Only a resident this process did not launch can reach that answer, so
   *  this belongs to `startResident`'s residents and not to one launched from
   *  the app: a launcher holding a child handle reads liveness straight off
   *  it. For the rest it reads the launch record beside the adapter socket,
   *  and with that gone it has nothing left to read — the same position
   *  `systemctl` leaves the server in when it cannot answer for a unit.
   *
   *  Ordered kill-last so the record is already unreadable when the shim's
   *  close is processed; the other way round the close would find the record
   *  and settle the resident `stopped`. */
  strandResident(modelId: string): void;
  /** Hands a resident to a terminal the way the operator does — `tunel-cp
   *  handoff`, in its own process, the way it is typed on the server — and
   *  returns the session id from the resume line it prints. That line names
   *  the harness the resident actually is (`claude --resume <id>` or
   *  `codex resume <id>`), so this reads either rather than assuming one.
   *
   *  The kill is finished here rather than by that command. Outside systemd a
   *  launcher can only signal children of its own process, so a one-shot
   *  handoff finds nothing to reap for a resident `serve` launched, records
   *  the handover on that answer, and leaves the resident itself up. Killing
   *  it here, after the record is written, is what makes this stack look the
   *  way a server does once a handoff has run: the record `handed-off`, the
   *  transcript unheld, and no process left on it.
   *
   *  Two things about that kill. It goes second: a kill first would settle the
   *  record `stopped` before the handoff had declared anything, and every
   *  story below would be about the wrong state. And it is waited on rather
   *  than merely sent, because a launcher refuses to relaunch a unit whose
   *  child has not finished — a pick-up arriving in that window is answered
   *  "already running", which is not what any story here is about. */
  handoffResident(modelId: string): string;
  /** The state the control plane has recorded for a resident, read from its
   *  own registry file — the server's answer, not the phone's picture of it.
   *  `absent` for a record that is not there at all, which is what a removal
   *  leaves behind. */
  registryState(modelId: string): string;
  /** Makes every later launch (a resident, a pick-up, a write-grant
   *  relaunch, an app) refused the way a server whose sandbox helper is
   *  missing or out of date refuses it, or stops doing so. Through the debug
   *  build's own switch, so what reaches the phone is what the control plane
   *  writes for the real failure, not a record a story made up. */
  refuseSandbox(on: boolean): void;
  /** Every message the Codex fixtures in this stack were sent, oldest first,
   *  read from the journal they append to (`fixtures/fake-codex.mjs`).
   *
   *  What a trace cannot answer. A resident's records say what the harness
   *  said; they say nothing about what the client *asked for* — and the
   *  handshake's `capabilities.optOutNotificationMethods` is exactly that
   *  kind of claim: opting out of the delta stream produces no record when it
   *  works, and none when it silently does not. A param this server has never
   *  had is accepted in silence, so the absence of an error proves nothing
   *  either. This is the only place a story can read the bytes that were
   *  sent.
   *
   *  Empty until a Codex resident has spoken, and shared by every Codex
   *  resident in the stack — each entry carries the `pid` and `cwd` that
   *  wrote it. */
  codexJournal(): CodexJournalEntry[];
  /** Every request the fake Ollama received (`StackOptions.ollama`), in order.
   *  Empty on a stack that started none. */
  ollamaJournal(): OllamaJournalEntry[];
  /** Restarts the control plane, which is what every deploy does. `tunneld`
   *  keeps running, so a phone's session survives it — exactly as on the
   *  server, where the two are separate units.
   *
   *  Returns once the replacement has linked up, not once it has been
   *  spawned. */
  restartControlPlane(): Promise<void>;
  /** Pauses the stack's real control plane, lets a deterministic test fixture
   *  append durable registry/trace state, then restarts it so the ordinary
   *  daemon readers publish that state. The callback receives only paths
   *  below this stack's task-scoped scratch directory. */
  withControlPlaneStopped(mutate: (paths: { registryPath: string; traceDir: string }) => void): Promise<void>;
  /** Restarts `tunneld`, which is what every deploy does to it, and which is
   *  the condition a phone opening a long conversation actually meets: the
   *  in-memory ring a replay used to be served from is gone, and only the
   *  control plane's store still holds the conversation. A stack that has
   *  never restarted it cannot tell a reply read off disk from one that came
   *  out of the ring, because the ring still has everything.
   *
   *  The keys, the enrolment registry and the trace store are all files, so
   *  the replacement is the same server to a phone that already paired; it
   *  reconnects on its own backoff. The control plane redials the loopback
   *  socket the same way.
   *
   *  Returns once a control plane has linked up with the replacement, not once
   *  it has been spawned — until that has happened nothing the phone asks for
   *  can be answered from the store, and a story would be asserting against a
   *  server that is still half up.
   *
   *  `whileDown`, when given, runs after the old daemon has exited and before
   *  the replacement is spawned, so a story can act on a phone in the stretch
   *  where it has no link at all — which is where a person opening a
   *  conversation during a deploy actually is. Without it the restart is
   *  exactly as it was. */
  restartTunnel(whileDown?: () => Promise<void>): Promise<void>;
  /** How many times a control plane has linked up with `tunneld` on this
   *  stack, read from the daemon's own log.
   *
   *  A story that restarts the control plane rests everything after that on
   *  the restart having happened, and a restart that silently did not is
   *  indistinguishable from one that did — every later assertion simply
   *  restates what was already true. This is what makes it assertable. */
  cpLinks(): number;
  /** How many times `tunneld`'s own `cardlink.rs` has connected to the fake
   *  updater, read from the shared `server.log` the same way `cpLinks()`
   *  reads the control-plane link count — `cardlink.rs` logs `"connected to
   *  the updater"` on every successful dial, including a reconnect after
   *  `restartTunnel()`. What makes a restart-survival story assertable: a
   *  restart that silently failed to relink would leave the updater's own
   *  state unreachable and every assertion after it would be checking
   *  nothing. */
  updaterLinks(): number;
  /** Asks the fake updater (over its test-only `stage.sock` control channel
   *  — see `fixtures/fake-updater.mjs`'s own module doc; this is NOT the
   *  real tar-bundle wire a resident's stager speaks) to quarantine a build
   *  and offer it to the phone. Returns once the updater has acknowledged
   *  the stage and pushed the resulting `deploy_card` onto whichever
   *  `card.sock` connections it currently holds — not once a phone has seen
   *  it; a story that cares whether the card actually reached `tunneld`'s
   *  own ring needs `waitForUpdateFrame` below, because a push into a
   *  socket buffer is not the same fact as `tunneld` having read, parsed
   *  and ingested it. */
  stageDeployCard(opts?: DeployStageOptions): Promise<{ requestId: string; serial: number }>;
  /** Asks the fake updater to offer a root card, as `tunel-updated` does when
   *  a resident's `tunel-resident sudo` asks: the command, the folder, and the
   *  session that asked. Returns once the card is pushed onto the card link. */
  stageRootCard(opts: RootStageOptions): Promise<{ requestId: string }>;
  /** The asking session stopped waiting: the updater publishes `withdrawn`. */
  withdrawRootCard(requestId: string): Promise<void>;
  /** A verified approval of a card staged with `quiet` starts: the updater
   *  publishes `running`. */
  startRootCommand(requestId: string): Promise<void>;
  /** A command approved on a card staged with `hold` ends: the updater
   *  publishes `ran` with `exitCode`. */
  finishRootCommand(requestId: string, exitCode: number): Promise<void>;
  /** Every root answer the fake updater received, with whether its inner
   *  signature verified over the card's own argv and cwd. */
  rootResponses(): Promise<RootResponseRecord[]>;
  /** Confirms a frame actually reached `tunneld`'s own `update`-channel
   *  ring — not merely that `stageDeployCard`'s own push into the socket
   *  returned, which says nothing about whether `cardlink.rs` has read,
   *  parsed and `Hub::ingest`ed it yet. A throwaway device, paired once and
   *  reused across calls, subscribes `update` `backlog` (`after_seq: 0,
   *  tail: 0` — the ring, matching `Conn.subscribe`'s own doc comment on why
   *  this channel is answered from the ring and never from the store) and
   *  this resolves the moment a frame satisfying `match` arrives — whether
   *  that is in the immediate replay (already there when this subscribed)
   *  or live moments later (arrives while this is waiting). Both are real
   *  paths a phone's own subscribe can take, so waiting on either is waiting
   *  on the actual condition a story needs, never on an implementation
   *  detail of which one happened to fire first. */
  waitForUpdateFrame(match: (frame: Frame) => boolean, timeoutMs?: number): Promise<Frame>;
  /** Every request `tunneld` made to the fake WireGuard helper, oldest first,
   *  read from the journal it appends to (`fixtures/fake-wg-helper.mjs`).
   *
   *  What a screen cannot answer. A row leaving the devices list says the
   *  identity went; it says nothing about whether the tunnel peer was asked
   *  about at all — and a revoke that removed an enrolment without ever
   *  reaching the peer is exactly the partial removal the whole ordering
   *  exists to prevent. This is the only place a story can read what the
   *  daemon actually asked for.
   *
   *  Empty on a stack that did not ask for `fakeTunnelAddresses`, which is
   *  every stack that spawns no helper. */
  helperRequests(): Record<string, unknown>[];
  /** The public app ports both daemons were handed (`StackOptions.appPorts`),
   *  or null on a stack that asked for none — whose daemons would use the
   *  compiled range, which no story may open an app on. */
  appPorts: { lo: number; hi: number } | null;
  /** Every app process this stack's control plane has running, read from the
   *  launcher's own record and checked against `/proc`. Under `--no-systemd`
   *  an app is a child in a process group of its own, so neither the control
   *  plane's group kill nor the residents' `pkill` reaches it; this is how a
   *  story asks whether one is still there, and `stop()` kills what it lists. */
  appProcesses(): AppProcess[];
  stop(): void;
}

/** What `Stack.stageRootCard` sends the fake updater. */
export interface RootStageOptions {
  argv: string[];
  cwd: string;
  model_id?: string;
  request_id?: string;
  ttl_ms?: number;
  /** Answer as the current updater does: a verified approval publishes
   *  `running`, and `ran` waits for `finishRootCommand`. Absent, the fixture
   *  answers as an updater from before `running`, straight to `ran`. */
  hold?: boolean;
  /** As `hold`, but a verified approval publishes nothing until
   *  `startRootCommand`: the updater has not answered yet. */
  quiet?: boolean;
}

/** One root answer as the fake updater recorded it. */
export interface RootResponseRecord {
  request_id: string;
  decision: string;
  verified: boolean;
  device_id: string;
}

/** What `Stack.stageDeployCard` accepts, all optional — every field the fake
 *  updater does not receive is minted or defaulted the way a real staging
 *  attempt's own inputs would be (a fresh `request_id`, a fresh
 *  `bundle_sha256`-shaped hex string, a 15-minute `expires_at`). `ttl_ms` is
 *  the one field with no real-daemon equivalent name — quarantine computes
 *  `expires_at` itself and nothing upstream configures the window's width —
 *  so a story that needs a card already past its expiry (`deploy-card-
 *  expires`) has a seam to ask for a short one without waiting real minutes. */
/** One line of `fixtures/fake-codex.mjs`'s journal: a message the client sent
 *  it, or an answer coming back to one of its own questions. Everything but
 *  the provenance is optional because the three kinds of line carry different
 *  fields — a request has `method` and `id`, a notification only `method`, an
 *  answer `answerTo`, and a line that was not JSON at all only `unreadable`,
 *  which is recorded even though the fixture deliberately says nothing back to
 *  it. */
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
  /** The fixture's own argv, on the first line it writes. */
  argv?: string[];
}

/** One request the fake Ollama received (`fixtures/fake-ollama.mjs`). */
export interface OllamaJournalEntry {
  method: string;
  path: string;
  body: string;
}

export interface DeployStageOptions {
  request_id?: string;
  bundle_sha256?: string;
  targets?: { name: string; bytes: number }[];
  ttl_ms?: number;
  claimed_commit?: string;
  claimed_summary?: string;
  provenance?: string;
}

/** What a story may vary about the stack it boots.
 *
 *  Deliberately not fields a story assigns to the `Stack` afterwards: by the
 *  time a story body runs, both daemons are up with their configs already
 *  written and read, so a later assignment reaches nothing. Anything that has
 *  to be in a config file has to be an argument to this function. */
export interface StackOptions {
  /** Deterministic statvfs observation, debug builds only; never fills a disk. */
  diskStats?: string;
  /** Start the deterministic ASR protocol peer before the control plane. */
  asrMode?: FakeAsrMode;
  /** A real harness in place of the fake one, for the sub-agent smoke
   *  (`test/device/subagent-smoke.test.ts`) and nothing else: it spends real
   *  turns. Each names an executable taking the harness's own argv. */
  claudeBin?: string;
  codexBin?: string;
  /** The deterministic adapter exercise. These flags are inherited only
   *  by the fake daemon/harness stack and unlock debug-build-only MCP relay,
   *  delegation, and authority-attestation seams; no real harness binary is
   *  launched and no live-model compatibility evidence is implied. */
  syntheticMcp?: boolean;
  /** How long a preview token lives, in milliseconds — `tunneld`'s
   *  `preview_expiry_ms`, which replaces both of the windows `preview.rs`
   *  declares.
   *
   *  Absent on every stack but the one story that watches a token stop
   *  working. The shipped windows are two and ten minutes, for reasons stated
   *  where they are declared, and neither a story's timeout nor an operator's
   *  patience is that long. */
  previewExpiryMs?: number;

  /** Write no `preview_socket` into either config, leaving both daemons to
   *  derive it from the control-plane socket they already agree on.
   *
   *  This is the shape of a server that has only ever been deployed from a
   *  phone. A deploy bundle allows `bin/*`, `pwa/` and `meta.json` and
   *  nothing else — deliberately, so a bundle can never carry configuration —
   *  so the key can only ever arrive from somebody at the machine's keyboard.
   *  Every other stack here writes it, which means every other preview story
   *  proves the feature works in the one configuration a phone-updated server
   *  never has.
   *
   *  It resolves to the same file the key names, because this stack's sockets
   *  sit flat in its own directory. That is what makes it a test of the
   *  derivation and of nothing else: the same story, the same bytes on
   *  screen, with the two lines deleted. */
  derivePreviewSocket?: boolean;

  /** Scan for Claude Code processes a resident started every
   *  `FOUND_SCAN_MS`, not only once per sweep.
   *
   *  Absent on every stack but the found-session stories, which watch a row
   *  appear and go and could not wait out a whole reconcile interval each
   *  time. See `FOUND_SCAN_MS` for what the scan costs. */
  foundScan?: boolean;

  /** The control plane's `trace_cap_bytes` — how many bytes of one channel's
   *  trace the store keeps on disk before it drops the oldest records.
   *
   *  Absent on every stack but the one that watches a conversation outgrow its
   *  own store. The shipped ceiling is tens of megabytes, which no story here
   *  could reach without writing for minutes; a few tens of kilobytes reaches
   *  it in one `say-a-lot`. What that buys is the only condition under which
   *  the gap marker can be asked for records the server no longer has — the
   *  case `seq_bounds`'s own doc warns about, where a walk could ask for a
   *  span nothing will ever answer. */
  traceCapBytes?: number;

  /** Give every device that pairs with this stack an invented tunnel address,
   *  and spawn a fake WireGuard helper that answers about them.
   *
   *  Absent on every stack but the revocation stories. A real device's address
   *  is learned from the socket it arrives on, and the daemon refuses to
   *  record loopback on purpose (`Registry::note_seen`) — so on a stack whose
   *  phones, daemons and residents are all one host, no record ever carries an
   *  address, no row is revocable, and a story about taking a device's access
   *  away can only ever exercise the desk-instruction branch. This is the knob
   *  that makes the slider reachable at all.
   *
   *  Two things it turns on together, because neither is any use alone:
   *  `test_tunnel_address_base` in `tunneld.toml`, and the helper the daemon
   *  dials once a revoke has an address to remove. */
  fakeTunnelAddresses?: boolean;

  /** Write `registry.json` by hand before either daemon starts.
   *
   *  The one thing a story cannot otherwise arrange: a record that this stack
   *  could never produce. A device enrolled before the address field existed
   *  carries none, and a device whose address the live interface no longer
   *  holds carries one nothing answers for — both are real states of a real
   *  server's registry, and neither can be reached by pairing a phone.
   *
   *  Called after `provision` and before anything is spawned, with the path
   *  the daemon will read. Whatever it writes survives: every later write goes
   *  through `Registry::load_or_create`, which reads the file first. */
  seedRegistry?: (registryPath: string) => void;

  /** Claim this many contiguous public app ports (`reserveAppPortRange`) and
   *  hand them to both daemons as `TUNEL_TEST_APP_PORTS`, which a debug build
   *  reads in place of the compiled range.
   *
   *  Absent on every stack but the app stories. A stack without it would
   *  open an app on the compiled range, whose loopback half the deployed
   *  server's own apps listen on, unclaimed. */
  appPorts?: number;

  /** Take `appPorts` from the top of the compiled range, so the phone frames
   *  what it opens. Only for a story that has to see the frame: the trade is
   *  written on `reserveAppPortRange`. */
  framableAppPorts?: boolean;

  /** Start a fake Ollama listing these model names, in this order, and point
   *  both the control plane and every resident at it through
   *  `TUNEL_TEST_OLLAMA_URL` (read by a debug build only).
   *
   *  Absent, the stack still sets that variable, to a port nothing listens
   *  on, so a story never reaches a real Ollama on the developer's machine. */
  ollama?: string[];

  /** Have the fake Ollama also answer as Ollama's cloud catalogue, listing
   *  these names, and point `TUNEL_TEST_OLLAMA_CATALOG_URL` at it. Absent, the
   *  catalogue address refuses every connection, so the catalogue counts as
   *  unread. With no `ollama` beside it, the fake is started for the
   *  catalogue alone and the local Ollama still refuses. */
  ollamaCatalog?: string[];

  /** `FAKE_CODEX_MODEL_LIST` for every fake Codex this stack starts, the
   *  control plane's model-list checks included (`fixtures/fake-codex.mjs`). */
  codexModelList?: 'many';

  /** `FAKE_CODEX_MODEL_LIST_FILE`: a file of visible Codex model ids the fake
   *  reads at each `model/list`, so a story can change the list while the
   *  stack runs. Sets `TUNEL_TEST_USAGE_CACHE_MS` to 0 as well, because the
   *  control plane keeps a Codex list as long as it keeps a usage reading,
   *  and a cached list would never see the change. */
  codexModelListFile?: string;

  /** The ports `tunneld`'s first start is handed, in place of fresh picks:
   *  for `ports.test.ts`, which occupies one on purpose to prove that a start
   *  meeting "Address already in use" moves to fresh ports rather than
   *  failing the story. Nothing else sets it. */
  firstTunnelPorts?: { ws: number; https: number };
}

/** How many times `startStack` starts `tunneld` on fresh ports after a start
 *  that met "Address already in use". Each pick lies in a band of thousands of
 *  ports, so a second collision in a row is already rare; a fifth is a host
 *  whose band is full, and the story should fail saying so. */
export const TUNNEL_PORT_ATTEMPTS = 5;

export async function startStack(name: string, opts: StackOptions = {}): Promise<Stack> {
  // AF_UNIX paths are short on this host. Evidence roots are intentionally
  // nested below a caller-selected evidence directory, so hash longer story
  // labels into bounded, still-repeatable stack directory names there.
  const scratchName = configuredScratch && name.length > 18
    ? `${name.slice(0, 8)}-${createHash('sha256').update(name).digest('hex').slice(0, 8)}`
    : name;
  const dir = path.join(SCRATCH, scratchName);
  // Task evidence runs opt into a fresh root and must never erase prior
  // evidence. Refuse a colliding story path rather than cleaning it. The
  // ordinary developer default retains its historical rerun behavior.
  if (configuredScratch && existsSync(dir)) {
    throw new Error(`walkthrough scratch already exists; choose a new task root: ${dir}`);
  }
  if (!configuredScratch) rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });

  // Claimed, probed, and bound by `tunneld` a moment later. The claim keeps
  // every other stack (another vitest worker, checkout or gate) from being
  // offered either port in between; a process that does not claim (anything
  // that is not a stack) can still take one, and `firstStartTunnel` below
  // answers that by starting again on fresh ports when the bind is refused.
  // `let`, because that moves them.
  let [wsPort, httpsPort] = opts.firstTunnelPorts
    ? [opts.firstTunnelPorts.ws, opts.firstTunnelPorts.https]
    : await freeDistinctPorts(2);
  // Everything after the pick runs holding it: a stack that fails anywhere
  // before it reaches the caller releases the pair it holds at that moment,
  // which after a retry is the replacement (the old pair went with the
  // replacement). `stop()` releases it once the stack is up.
  return holdingTunnelPorts(() => [wsPort, httpsPort], async (): Promise<Stack> => {
    // Claimed before anything is spawned and released by `stop()`, or by the
    // catch below if the stack never comes up.
    const appRange = opts.appPorts === undefined
      ? null
      : await reserveAppPortRange(opts.appPorts, { framable: opts.framableAppPorts === true });
    const appPortsEnv: Record<string, string> = appRange
      ? { TUNEL_TEST_APP_PORTS: `${appRange.lo}-${appRange.hi}` }
      : {};
    // Where `ChildAppLauncher` records the apps it started: the control plane's
    // store directory (`store_dir` below), as `bin/tunel-cp.rs` names it.
    const appChildren = path.join(dir, 'traces', 'app-children.json');
    // `serve()` computes the bound HTTPS address but `tunneld run` never prints
    // it, so an ephemeral `:0` leaves a test process with no way to learn the
    // port. Allocating it here is the whole fix and needs no Rust change.
    let httpsUrl = `https://127.0.0.1:${httpsPort}`;
    // The directory the real bundle is built into. A device story depends on
    // `npm run build` the way the walkthrough depends on `cargo build`.
    const distDir = path.resolve(REPO, 'pwa', 'dist');
    // The fake updater's two sockets — see `fixtures/fake-updater.mjs`'s own
    // module doc for what each protocol actually is. `cardSocket` is written
    // into `tunneld.toml` below, the real config field `cardlink.rs` dials;
    // `stageSocket` is a test-only control channel nothing in `tunneld` or
    // `tunel-cp` ever reaches, only `Stack.stageDeployCard`.
    const cardSocket = path.join(dir, 'card.sock');
    const stageSocket = path.join(dir, 'stage.sock');
    /** One command to the fake updater's test-only control socket, answered
     *  with one JSON line; a refusal rejects with the fixture's own reason. */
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
    // Where a file to be previewed is handed from the control plane to the
    // tunnel as an open descriptor, and the one key both daemons must spell the
    // same way: `tunel-cp` connects to it and `tunneld` binds it. Written into
    // both configs below, because a stack that left it out of either would serve
    // no previews at all — a device that asks is answered by a line in the
    // server's log and silence on the wire, which is exactly the shape a working
    // preview's absence takes. Every story about a document on screen would then
    // be a story about that silence.
    //
    // Beside `cp.sock` and `card.sock` rather than under a `state/` directory as
    // the installers write it. On a real server that directory is the only place
    // `tunneld` may write and the only one the operator's account can traverse
    // into, because the daemon is a separate system user under `ProtectHome`;
    // here both daemons and every resident are the invoking user, and this
    // stack's other two sockets already sit flat in the stack directory.
    const previewSocket = path.join(dir, 'preview.sock');
    // Where the fake WireGuard helper listens, and where the daemon dials for
    // the one step of a revoke it cannot take itself. Written into
    // `tunneld.toml` on every stack, not only the ones that spawn the fixture:
    // an absent key derives a path beside `cp.sock` anyway, and naming it keeps
    // "nothing is listening there" the state of a stack that started no helper
    // rather than an accident of the derivation. That silence is what a real
    // server with no helper installed answers with, which is a state worth
    // being in on purpose.
    const wgHelperSocket = path.join(dir, 'wg.sock');
    const helperJournal = path.join(dir, 'helper-requests.jsonl');
    // The desk door. Derived from `unix_socket` when absent, which would put it
    // in this same directory; named so the derivation is not the thing under
    // every story about it.
    const adminSocket = path.join(dir, 'admin.sock');
    execFileSync(TUNNELD, ['provision', '--host', '127.0.0.1', '--out-dir', dir]);
    tls.setDefaultCACertificates([...tls.getCACertificates('default'), readFileSync(path.join(dir, 'ca.crt'), 'utf8')]);
    const tunneldToml = path.join(dir, 'tunneld.toml');
    // A function, because a start refused its ports writes it again on new ones.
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
      // A test knob, and absent unless a story asked for one — with no line here
      // the daemon records the address a device connected from, which on this
      // stack is loopback and is refused. Above the `[wg]` header with every
      // other top-level key: below it TOML reads this as `wg.…` and
      // `deny_unknown_fields` refuses the config outright.
      ...(opts.fakeTunnelAddresses
        ? [`test_tunnel_address_base = ${JSON.stringify(TEST_TUNNEL_ADDRESS_BASE)}`]
        : []),
      // Explicitly off, and it has to be said out loud: an absent key means the
      // check is ON at `tunel-cp.service`, which is the right default for a real
      // server and impossible here. This stack runs the control plane as a plain
      // child of the test runner (`--no-systemd`), so its cgroup names no unit
      // at all and every connection on `cp.sock` would be refused — the link
      // would be down before a single story ran.
      'cp_peer_check = false',
      ...(opts.derivePreviewSocket ? [] : [`preview_socket = ${JSON.stringify(previewSocket)}`]),
      // A test knob, and absent unless a story asked for one: with no line here
      // the daemon uses the windows it ships with. Written above the `[wg]`
      // header with everything else — a top-level key placed below a table
      // header parses as that table's, and `deny_unknown_fields` then refuses
      // the config outright.
      ...(opts.previewExpiryMs === undefined
        ? []
        : [`preview_expiry_ms = ${opts.previewExpiryMs}`]),
      // Same origin as the bundle, which is what production pins
      // (crates/tunneld/tests/install_dryrun.rs) and what `connect-src 'self'`
      // requires. The plain-ws port stays bound for `Stack.wsUrl`, which the
      // pairing helpers dial directly rather than through the app.
      `ws_url_hint = "wss://127.0.0.1:${httpsPort}/ws"`,
      'http_listen = "127.0.0.1:0"',
      `tls_cert_path = "${dir}/tls.crt"`,
      `tls_key_path = "${dir}/tls.key"`,
      `https_listen = "127.0.0.1:${httpsPort}"`,
      `pwa_dir = ${JSON.stringify(distDir)}`,
      '[wg]',
      'server_pub = "AAAA"',
      'endpoint = "127.0.0.1:51820"',
    ].join('\n'));
    writeTunneldToml();

    // Before either daemon has read anything: a story that needs a record this
    // stack could never produce writes it here, and every later write preserves
    // it (`Registry::load_or_create` reads the file first, and `issue-token`
    // rewrites it whole from what it read).
    opts.seedRegistry?.(path.join(dir, 'registry.json'));

    // One session id per stack, and per run. The control plane decides whether a
    // terminal still holds a transcript by scanning the whole process table for
    // the id as a complete argument — every process on the machine, not only
    // this stack's — so any `--resume <id>` harness anywhere answers for it. A
    // shared id would let one story's resident, still shutting down, read as a
    // live writer on the next story's session; an id shared across runs would
    // let a second run, or a `--hold-open` holder an aborted one left behind, do
    // the same. The pid is what makes it this run's.
    //
    // The Codex fixture is given its thread id the same way and for the same
    // reason, and the journal it appends to — which is how a story reads what
    // the client actually *sent*, in particular the notification opt-outs of its
    // `initialize`, a claim about the delta stream that no record in a trace can
    // settle. Both are per stack, so two stacks running at once never read each
    // other's.
    const codexJournalPath = path.join(dir, 'codex-journal.jsonl');
    const residentEnv = {
      ...process.env,
      FAKE_SESSION_ID: `sess-${name}-${process.pid}`,
      FAKE_CODEX_JOURNAL: codexJournalPath,
      // The control plane's usage check starts both fakes itself, inheriting
      // this environment. The Claude fake counts each `get_usage` here (the
      // Codex one counts in its journal above), and `CODEX_HOME` points the
      // check at a folder this stack owns — absent, so it names no MCP server —
      // rather than at the developer's own `~/.codex/config.toml`, whose
      // contents would otherwise decide what a story sees (fake Codex only; see below).
      FAKE_CLAUDE_USAGE_JOURNAL: path.join(dir, 'claude-usage.jsonl'),
      // The control plane's usage cache, shortened for every stack (a debug
      // build honours this; a release build never reads it).
      TUNEL_TEST_USAGE_CACHE_MS: String(opts.codexModelListFile === undefined ? USAGE_CACHE_MS : 0),
      ...(opts.codexModelList === undefined ? {} : { FAKE_CODEX_MODEL_LIST: opts.codexModelList }),
      ...(opts.codexModelListFile === undefined ? {} : { FAKE_CODEX_MODEL_LIST_FILE: opts.codexModelListFile }),
      // The daemons' temporary directory, inside the stack: an Ollama
      // resident's Codex catalog is written there, so it goes with the stack
      // rather than accumulating in the machine's own.
      TMPDIR: path.join(dir, 'tmp'),
      TUNEL_TEST_ONLY_DISK_STATS: path.join(dir, 'disk-stats.json'),
      // A file that, while it exists, makes every launch the control plane
      // makes refused as if the server's sandbox helper were missing (a debug
      // build reads this; a release build never does). Named on every stack
      // and absent until a story calls `refuseSandbox(true)`, which can come
      // after a first launch: the file is read at each launch.
      TUNEL_TEST_ONLY_SANDBOX_REFUSAL: path.join(dir, 'sandbox-refused'),
      // The found-process scan, run between sweeps as well as once per sweep
      // (a debug build honours this; a release build never reads it), so a
      // story sees a found Claude Code appear and go without waiting out a
      // whole reconcile interval each time. Only where a stack asked for it.
      ...(opts.foundScan ? { TUNEL_TEST_ONLY_FOUND_SCAN_MS: String(FOUND_SCAN_MS) } : {}),
      // Where the control plane looks for a found Claude Code's transcript: a
      // folder this stack owns, never the developer's own `~/.claude/projects`.
      TUNEL_TEST_ONLY_CLAUDE_PROJECTS_DIR: path.join(dir, 'projects'),
      // Only for the fake: a real Codex (the sub-agent smoke passes `codexBin`)
      // refuses a `CODEX_HOME` that does not exist and has no login there, so it
      // keeps the caller's environment.
      ...(opts.codexBin === undefined || opts.codexBin === FAKE_CODEX
        ? { CODEX_HOME: path.join(dir, 'codex-home') }
        : {}),
      // Only the debug resident shim's exact fake-Codex wrapper consumes this
      // opt-in; it passes each resident's stable id directly to that fake.
      TUNEL_TEST_FAKE_CODEX_IDENTITY: '1',
      // Never the shipped address: a story that started no fake Ollama sees
      // one that refuses every connection. Replaced below when it started one.
      TUNEL_TEST_OLLAMA_URL: NO_OLLAMA_URL,
      // Nor ollama.com: a debug build reads no catalogue unless this names one.
      TUNEL_TEST_OLLAMA_CATALOG_URL: `${NO_OLLAMA_URL}/api/tags`,
      // The app ports this stack claimed, for the control plane's supervisor
      // (`proto::app::app_ports`). `tunneld` is handed the same value below.
      ...appPortsEnv,
      ...(opts.syntheticMcp ? {
        TUNEL_TEST_MCP_LAUNCH_RESIDENT: '1',
        TUNEL_TEST_MCP_RELAY: '1',
        TUNEL_TEST_SYNTHETIC_AUTHORITY: '1',
        // `TUNEL_TEST_CLAUDE_CORRELATED_ECHO_FIXTURE` is deliberately not set:
        // no Claude version is admitted for echo acceptance, so a Claude
        // recipient here takes the production path and reports `delivered` the
        // moment the text is written. The echo path keeps its unit tests.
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
      // Configured on every stack, not only the ones with a Codex story: the key
      // defaults to the bare word `codex`, so a stack that left it out would
      // launch the operator's real Codex — against their real account — the
      // first time anything in the app picked that harness.
      `codex_bin = ${JSON.stringify(opts.codexBin ?? FAKE_CODEX)}`,
      `browse_root = ${JSON.stringify(path.join(dir, 'work'))}`,
      // The same path `tunneld.toml` names. The control plane opens the file and
      // sends the descriptor; the tunnel binds the socket and serves it.
      ...(opts.derivePreviewSocket ? [] : [`preview_socket = ${JSON.stringify(previewSocket)}`]),
      // Fast, because the activity map only reaches the phone on a heartbeat
      // tick and a story should not have to wait seconds to see one.
      'heartbeat_ms = 200',
      // Absent unless a story asked for one, and then the store's own default
      // applies — which is what every other story here is written against.
      ...(opts.traceCapBytes === undefined ? [] : [`trace_cap_bytes = ${opts.traceCapBytes}`]),
    ].join('\n'));
    mkdirSync(path.join(dir, 'work'), { recursive: true });
    mkdirSync(path.join(dir, 'tmp'), { recursive: true });

    // Both daemons log to their own file in the stack directory. A story that
    // fails says what the screen showed; what the server was doing at the time is
    // the other half of that, and it is gone the moment the stack is torn down.
    const logPath = path.join(dir, 'server.log');
    const logs = openSync(logPath, 'a');
    const asrJournalPath = path.join(dir, 'asr-journal.jsonl');
    const ollamaJournalPath = path.join(dir, 'ollama-journal.jsonl');
    const asrControlPath = path.join(dir, 'asr-control.sock');
    let asr: ChildProcess | null = null;

    /** How many times tunneld has accepted a control plane on its loopback
     *  socket.
     *
     *  This is what a start has to wait for, and waiting on the adapter socket
     *  file instead is what made a restart a no-op: killing the control plane
     *  leaves that path behind, so `existsSync` was already true the instant the
     *  replacement was spawned and every caller carried on against a process
     *  that had not linked up — or, in a story that ended soon after, had not
     *  started. A restart that silently does not happen makes every assertion
     *  after it a restatement of what was already true. */
    const cpLinkCount = (): number => {
      if (!existsSync(logPath)) return 0;
      return readFileSync(logPath, 'utf8').split('control plane connected').length - 1;
    };

    /** How many times `tunneld`'s own `cardlink.rs` has connected to the fake
     *  updater — `cardlink.rs` logs `"connected to the updater"` on every
     *  successful dial (including a redial after `restartTunnel()`), and
     *  `fake-updater.mjs` logs the identical phrase from its own side of the
     *  same event. Counting either side's occurrences works; this counts
     *  whichever appears in the shared log, which is both. */
    const updaterLinkCount = (): number => {
      if (!existsSync(logPath)) return 0;
      return readFileSync(logPath, 'utf8').split('connected to the updater').length - 1;
    };

    // Every process this function starts, in the order it started them. A stack
    // that fails to come up part-way — a daemon that never says it is
    // listening, a control plane that never links — used to leave everything it had
    // already spawned running, because `stop()` is the only thing that kills them
    // and it does not exist until this function returns. Each orphan holds a bound
    // socket and, for the fixture, about 50 MB of node; they were found alive long
    // after the run that started them.
    const spawned: ChildProcess[] = [];
    try {
      // Bound before tunel-cp starts its dictation dial loop; readiness is an
      // observed socket-service condition, never a sleep guessed from startup.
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
      // The fake updater binds both its sockets before anything else starts, so
      // neither `tunneld` dialling `card_socket` nor a story's own
      // `stageDeployCard` can ever race a socket file that does not exist yet.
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

      // The fake WireGuard helper, when a story asked for tunnel addresses at
      // all. Bound before `tunneld` starts for the reason the updater is: a
      // revoke dials this socket, and a story racing a socket file that does not
      // exist yet would read as `helper-unavailable` — a real refusal, and the
      // wrong one.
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

      // The fake Ollama, before the control plane, which reads its address from
      // the environment it is spawned with.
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

      // tunneld binds the loopback socket the control plane dials, so it has to be
      // listening first: it logs that line once `serve` has bound it and the
      // plain-ws port.
      const tunnelUps = (): number => {
        if (!existsSync(logPath)) return 0;
        return readFileSync(logPath, 'utf8').split('tunneld listening').length - 1;
      };
      const spawnTunnel = (): ChildProcess => {
        // The same app range the control plane was handed: `tunneld` refuses to
        // relay a port outside the range it reads itself.
        const child = spawn(TUNNELD, ['run', '--config', tunneldToml], {
          stdio: ['ignore', logs, logs], env: { ...process.env, ...appPortsEnv },
        });
        spawned.push(child);
        return child;
      };
      // A restart keeps the ports it has: the phone, its pairing and its cached
      // origin are all on them, and moving them would be a different server.
      const startTunnel = async (): Promise<ChildProcess> => {
        const upsBefore = tunnelUps();
        const child = spawnTunnel();
        liveDaemons.set(child, { name: 'tunneld', log: logPath });
        await until('tunneld is listening', () => tunnelUps() > upsBefore, 10000);
        return child;
      };
      // The first start may move to fresh ports. `tunneld` logs "listening" only
      // once all three listeners are bound, and exits with "Address already in
      // use" when one is not, which is the one exit worth another try: the ports
      // were free when they were picked (see `wsPort` above), so this is a
      // collision, not a broken stack. Any other exit fails the story as before,
      // with the log's tail.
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
          // Two in, two out: `replaceTunnelPorts` picks as many as it is given.
          [wsPort, httpsPort] = [ws!, https!];
          httpsUrl = `https://127.0.0.1:${httpsPort}`;
          writeTunneldToml();
        }
      };
      let daemon = await firstStartTunnel();
      // `card_socket` is configured, so `cardlink.rs`'s own dial loop starts
      // trying the instant `tunneld` is up — but nothing here blocks `startStack`
      // on it actually landing.
      //
      // A synchronous wait here (an earlier version of this file had one) put a
      // second, unrelated network round trip on the boot path of every single
      // stack — including the great majority that never touch a deploy card at
      // all — and measurement showed it made the device suite's own pre-existing
      // flake (`pwa/test/device/screen.ts`'s `Screen.tap`/`box`, `open()` racing
      // the control channel's first frame — see `stories.test.ts`'s `cold-open`)
      // measurably worse without being its cause: five baseline runs at 2, 4, 3,
      // 3, 1 failures against five runs with the wait removed at 2, 2, 0, 3, 3 —
      // a real reduction, not an elimination, of a race that already reproduced
      // on a clean tree with zero product changes
      // (measured 17 August 2026).
      //
      // Removing it is safe because nothing here actually needs it: a story's
      // own `stageDeployCard` talks directly to the fake updater's `stage.sock`,
      // never through `tunneld` at all, so it does not care whether the card
      // link exists yet; and `waitForUpdateFrame`'s own generous timeout already
      // absorbs the normally sub-second delay before `cardlink.rs`'s first dial
      // lands. `updaterLinkCount()` stays available below for a caller that
      // genuinely needs to confirm the link — `restartTunnel()` still waits on
      // its own post-restart relink, a cost only a story that actually restarts
      // `tunneld` pays.

      let cp: ChildProcess | null = null;
      const startCp = async () => {
        const linkedBefore = cpLinkCount();
        // Its own process group: `--no-systemd` residents are children of whichever
        // process launched them, and killing the group is what stops a story
        // leaving a resident behind on the developer's machine.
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
        // Link readiness and even valid proof bytes precede publication's EX
        // release. Verify a real shared lease before declaring the stack ready.
        await until('this control plane has completed its first disk publication',
          () => cp?.pid !== undefined && diskObservationPublished(path.join(dir, 'adapter.sock'), cp.pid), 10000);
      };
      await startCp();
      // A dictation story can open its composer as soon as the ordinary control
      // link is live, but dictation uses a second independently dialled socket.
      // Wait for that link as part of this fixture's readiness or a first press
      // can honestly receive `unavailable` merely because startup is still in
      // flight. Non-dictation stories do not pay this extra readiness wait.
      if (opts.asrMode) {
        await until(
          'the control plane dictation relay has linked up with tunneld',
          () => existsSync(logPath)
            && readFileSync(logPath, 'utf8').includes('dictation relay connected'),
          10000,
        );
      }

      // `--model-id <id>` is on the shim's own command line (see `shim_argv` in
      // launcher.rs) and on nothing else's in this stack, so this reaches only the
      // one resident. `-9`: no grace period to catch or ignore, the same as the
      // kills this stands in for. Shared by the three helpers that end a resident
      // out from under the control plane, which differ only in what they leave the
      // control plane able to work out about it afterwards.
      //
      // Returns when the resident has actually stopped running, not when the
      // signal has been sent. A launcher refuses to launch a unit whose recorded
      // child has not finished, and it learns that a child has by reaping it — so
      // a pick-up that arrives between the signal and the exit is refused as
      // already running. Signal delivery says nothing about either.
      const killShim = (modelId: string): void => {
        const pids = spawnSync('pgrep', ['-f', modelId]).stdout.toString()
          .split('\n').map((line) => line.trim()).filter((line) => line.length > 0);
        spawnSync('pkill', ['-9', '-f', modelId]);
        const deadline = Date.now() + 10_000;
        for (const pid of pids) {
          while (stillRunning(pid)) {
            if (Date.now() > deadline) throw new Error(`pid ${pid} was killed for ${modelId} and is still running`);
            // Synchronous by construction: every caller of this is a synchronous
            // helper on `Stack`, and an await here would hand the story control
            // back in the middle of a kill.
            Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10);
          }
        }
      };

      const serverPubHex = JSON.parse(
        execFileSync('cat', [path.join(dir, 'keys.json')]).toString(),
      ).noise_pub as string;

      // `emitRecord`'s own device, paired lazily on first use and reused after
      // that — see the interface doc on `Stack.emitRecord` for why this exists
      // instead of driving the composer. Built as two `Conn`s sharing one `keys`,
      // the same shape `waitForUpdateFrame` below uses and for the same reason:
      // this connection has to *receive* — every chat is answered by a
      // `chat_ack` on `control`, and awaiting that ack is what keeps a seeding
      // loop inside the control plane's inbound capacity — and `pair()` alone
      // never wires the receiving pipeline.
      let emitConn: Conn | null = null;
      // nonce -> waiter, resolved by the `chat_ack` carrying that nonce. A map
      // rather than a single slot: nothing in `emitRecord` prevents overlapping
      // callers, even though the awaited ack makes each *loop* sequential.
      const chatAckWaiters = new Map<string, (ack: { delivered: boolean; reason?: string }) => void>();

      // `waitForUpdateFrame`'s own device — a throwaway subscriber, paired lazily
      // on first use and reused after that, the same footing as `emitConn` just
      // above. `updateFrames` is every frame it has ever seen on the `update`
      // channel, kept rather than discarded once read: a call arriving after the
      // frame it is waiting for has already gone by (the replay-vs-live race the
      // interface doc describes) must still find it.
      let updateConn: Conn | null = null;
      const updateFrames: Frame[] = [];

      const asrControl = async (command: Record<string, unknown>): Promise<Record<string, unknown>> => {
        if (!asr) throw new Error('this stack has no fake ASR service');
        return await fakeAsrControl(asrControlPath, command);
      };

      const stack: Stack = {
        wsUrl: `ws://127.0.0.1:${wsPort}/ws`,
        httpsUrl,
        pairUrl(): string {
          const bundle = {
            token: this.token(),
            server_pub_hex: serverPubHex,
            ws_url: `wss://127.0.0.1:${httpsPort}/ws`,
            wg_endpoint: '',
            wg_subnet_base: '',
          };
          // base64url, matching `b64urlDecode` in pwa/src/store.ts: `+/` swapped
          // for `-_` and the padding dropped.
          const b64 = Buffer.from(JSON.stringify(bundle), 'utf8').toString('base64');
          const frag = b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
          return `${httpsUrl}/#pair=${frag}`;
        },
        serverPubHex,
        dir,
        diskPublicationComplete(): boolean {
          return cp?.pid !== undefined && diskObservationPublished(adapterSocket, cp.pid);
        },
        async holdDiskPublicationLease(): Promise<() => Promise<void>> {
          const holder = spawn('flock', [
            '--exclusive', '--no-fork', `${adapterSocket}.disk-admission.lock`,
            process.execPath, '-e',
            'process.stdout.write("locked\\n"); process.stdin.once("data", () => process.exit(0));',
          ]);
          spawned.push(holder);
          await once(holder.stdout!, 'data');
          let released = false;
          return async () => {
            if (released) return;
            released = true;
            const exited = once(holder, 'exit');
            holder.stdin!.end('release');
            await exited;
          };
        },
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
        // Read line by line rather than run to completion: `tunel-cp start` prints
        // the model id and exits, but the resident it launched inherited its
        // stdout and holds that pipe open for as long as it lives. Anything
        // waiting for EOF — execFileSync, spawnSync — therefore waits for the
        // resident to die, which in these stories is the whole point of the
        // resident not doing.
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
              if (!wake) return; // another device's send, or a replay — not one of ours
              chatAckWaiters.delete(body.nonce!);
              wake({ delivered: body.delivered === true, ...(typeof body.reason === 'string' ? { reason: body.reason } : {}) });
            });
            await conn.resume(state);
            // `'live'`: acks for sends that have not happened yet are all this
            // connection ever needs, and the subscribe goes down the same socket
            // ahead of the first chat, so the first ack cannot outrun it.
            conn.subscribe('control', 'live');
            emitConn = conn;
          }
          const nonce = emitConn.sendChat(modelId, text);
          if (nonce === null) throw new Error(`no link to send the chat "${text}" on — the emitting connection is down`);
          const ack = await new Promise<{ delivered: boolean; reason?: string }>((resolve, reject) => {
            // Bounded, like every wait in this file: an unanswered ack is the
            // control plane wedged or gone, and a story should say so rather
            // than park on it.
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
          // `.<unit>` beside the adapter socket is where the launcher records what
          // it started, and `unit_for` in the control plane composes that name.
          rmSync(path.join(dir, `.resident-${modelId}.service`), { force: true });
          killShim(modelId);
        },
        handoffResident(modelId: string): string {
          const out = execFileSync(CP, ['--config', cpToml, '--no-systemd', 'handoff', modelId],
            { stdio: ['ignore', 'pipe', logs] }).toString();
          const sessionId = out.match(/(?:claude --resume|codex resume) (\S+)/)?.[1];
          if (!sessionId) throw new Error(`handoff printed no resume line; it said: ${out}`);
          // The handover is recorded by the time this line runs, and this is the
          // kill that command could not perform. Both halves, and their order, are
          // explained on `Stack.handoffResident` above.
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
          // Whole lines only. The fixture appends one line per message with a
          // single synchronous write, but a read that lands mid-append would
          // otherwise throw inside a story's own assertion and read as the
          // resident having done something wrong.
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
          // The port has to be free again before the replacement can take it, and
          // a kill only asks. Waiting on the process rather than sleeping keeps
          // this from being a race that passes on a fast machine.
          await until('the old tunnel has exited', () => daemon.exitCode !== null || daemon.signalCode !== null, 10000);
          if (whileDown) await whileDown();
          daemon = await startTunnel();
          // The control plane is on its own redial backoff, up to four seconds,
          // and nothing it publishes reaches a phone until it is back.
          await until(
            'a control plane has linked up with the replacement tunnel',
            () => cpLinkCount() > linkedBefore,
            20000,
          );
          // The fake updater is never restarted by this call — production does
          // not restart `tunel-updated` when `tunneld` restarts either, only the
          // other way round (a deploy's own last two steps) — so this is a real
          // reconnect of a live client against a process that was up the whole
          // time, replaying whatever state it still holds the moment the new
          // `tunneld` dials in.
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
            // Two `Conn`s sharing one `keys`, the same shape `Phone.open()`
            // uses (there, `pairConn` then the one `run()` builds internally):
            // `pair()` alone never wires the ongoing dispatch pipeline (rejoin,
            // gap tracking, the cache, the `frame` event) — its own `onBinary`
            // closure only ever looks for `paired`/`error` and silently ignores
            // everything else, which is exactly why `emitRecord`'s own
            // paired-and-kept-open `Conn` above is used only to *send*, never to
            // receive. `resume()` on a second `Conn` built from the same keys is
            // what actually starts that pipeline.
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
            // `'backlog'`: `after_seq: 0, tail: 0` — the exact shape the real
            // app subscribes `update` with (`app.ts`'s own comment). Whatever is
            // already in the ring at this instant is replayed immediately;
            // anything staged afterward arrives live on the same subscription.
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
          // Before the control plane goes, though nothing depends on the order:
          // an app is in a process group of its own and outlives it either way.
          for (const app of liveAppProcesses(appChildren)) {
            try { process.kill(-app.pgid, 'SIGKILL'); } catch { /* gone meanwhile */ }
          }
          appRange?.release();
          releaseTunnelPorts([wsPort, httpsPort]);
          emitConn?.dispose();
          updateConn?.dispose();
          killGroup(cp);
          // SIGTERM first, so a process that can close its listening sockets and
          // its open connections gets to — a peer killed outright leaves the
          // other end of a live socket to discover it as a reset, and a reset
          // nothing is listening for fails a vitest run that had no failing
          // assertion in it. SIGKILL a second later is the guarantee that the
          // process is gone either way. This has to stay synchronous: every
          // story's teardown net calls `stop()` without awaiting it, so the
          // timer is `unref()`'d and never holds the run open.
          endProcess(daemon);
          endProcess(updater);
          if (asr) endProcess(asr);
          if (wgHelper) endProcess(wgHelper);
          if (ollama) endProcess(ollama);
          // Residents outlive the process that launched them — `start` is its own
          // short-lived process — so they are matched by the one thing that is
          // unique to this stack and on every one of their command lines.
          spawnSync('pkill', ['-f', adapterSocket]);
          // A desk run (`addDevice`) still waiting at a prompt when the story
          // ended. Killed outright: it holds nothing the next story could need.
          for (const desk of desksOf.get(dir) ?? []) killGroup(desk);
          desksOf.delete(dir);
        },
      };
      return stack;
    } catch (err) {
      // The stack never reached the caller, so nothing else will ever kill these.
      for (const child of spawned) {
        liveDaemons.delete(child);
        killGroup(child);
      }
      appRange?.release();
      throw err;
    }
  });
}

/** SIGTERM now, SIGKILL in a second if it is still there. */
function endProcess(child: ChildProcess): void {
  child.kill('SIGTERM');
  setTimeout(() => child.kill('SIGKILL'), 1000).unref();
}

function killGroup(child: ChildProcess | null): void {
  if (!child?.pid) return;
  try { process.kill(-child.pid, 'SIGKILL'); } catch { child.kill('SIGKILL'); }
}

/** Every `tunneld add-device` a story started, by the stack directory it
 *  serves, so `Stack.stop()` reaps one the story never finished. */
const desksOf = new Map<string, Set<ChildProcess>>();

/** `sudo tunneld add-device` at the computer, as a child process typed into
 *  by the story. What a person sees in the terminal is `output()`; what they
 *  type is `type()`; Ctrl-C is `interrupt()`.
 *
 *  Run against the stack's own `tunneld.toml` and `admin.sock`, so the
 *  pairing step it opens and approves is the real daemon's. Two things on
 *  the computer are stubs, because a story may never touch either for real:
 *
 *  - `wg` (`--wg-command`). `set` is recorded in `wgCalls()` and succeeds.
 *    `show <iface> latest-handshakes` reports a handshake for every peer in
 *    the scratch `wg0.conf`, which is what a phone that turned its tunnel on
 *    looks like.
 *  - `tunel-updated` (`--updated-command`). `list` prints, in the real
 *    command's format (`audit_text`), every fingerprint the stack's fake
 *    updater logged an enrolment for, so a candidate is listed only once a
 *    phone has sent its key. `trust <fp>` is recorded in `trustCalls()`.
 *
 *  `wg0.conf` is a scratch file under the stack directory holding only an
 *  `[Interface]` block, so the run hands out the first address. */
export interface DeskRun {
  /** Everything the command has printed, stdout and stderr together. */
  output(): string;
  /** How many times `text` appears in the output so far. */
  count(text: string): number;
  /** Waits until `text` has appeared more than `seen` times. */
  waitFor(text: string, seen?: number, timeoutMs?: number): Promise<void>;
  /** Types a line and presses Enter. */
  type(line: string): void;
  /** Ctrl-C at the terminal: SIGINT to the command's process group. */
  interrupt(): void;
  /** Settles with the exit code once the command has ended. */
  exited: Promise<number | null>;
  /** Every `wg` call other than `show`, one line each, oldest first. */
  wgCalls(): string[];
  /** Every `tunel-updated trust` call, as `trust <fp>`. */
  trustCalls(): string[];
  /** The scratch `wg0.conf` as it is now, and as it was before the run. */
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
    // Its own process group, as a terminal's foreground job is, so Ctrl-C
    // reaches the command and nothing of the test runner's.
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
