import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import {
  APP_LOOPBACK_OFFSET,
  BROWSER_FIXTURE_PORT_FLOOR,
  binariesBuilt,
  claimPort,
  freeDistinctPorts,
  holdingTunnelPorts,
  releaseTunnelPorts,
  replaceTunnelPorts,
  reserveAppPortRange,
  startStack,
  TUNNEL_PORT_CLAIMS,
  unclaimPort,
} from './server';

describe('walkthrough listener ports', () => {
  it('holds reservations until a pair of distinct ports has been selected', async () => {
    const [first, second]: [number, number] = await freeDistinctPorts(2);
    const ports = [first, second];
    try {
      expect(new Set(ports).size).toBe(2);
      // Ports below the ephemeral range cannot be assigned to an outgoing
      // connection between reservation and `tunneld`'s bind.
      const floor = Number(readFileSync('/proc/sys/net/ipv4/ip_local_port_range', 'utf8').trim().split(/\s+/)[0]);
      for (const port of ports) {
        expect(port).toBeGreaterThanOrEqual(BROWSER_FIXTURE_PORT_FLOOR);
        expect(port).toBeLessThan(floor);
      }
    } finally {
      releaseTunnelPorts(ports);
    }
  });
});

// Another stack can bind a randomly selected port between this stack's probe
// and `tunneld`'s bind. A device gate failed with "Address already in use"
// under that ordering. Each case occupies a port before the first start.
describe.skipIf(!binariesBuilt)('a tunneld start that meets a taken port', () => {
  for (const which of ['https', 'ws'] as const) {
    it(`moves to fresh ports when its ${which} port is already held`, async () => {
      const holder = net.createServer();
      const [held, other] = await freeDistinctPorts(2);
      await new Promise<void>((resolve) => holder.listen(held, '127.0.0.1', resolve));
      try {
        const first = which === 'https' ? { ws: other, https: held } : { ws: held, https: other };
        const stack = await startStack(`port-taken-${which}`, { firstTunnelPorts: first });
        try {
          const ws = Number(new URL(stack.wsUrl).port);
          const https = Number(new URL(stack.httpsUrl).port);
          expect([ws, https]).not.toContain(held);
          // Check that the reported replacement ports match the config and listener
          // log, rather than merely differing from the occupied port.
          const toml = readFileSync(path.join(stack.dir, 'tunneld.toml'), 'utf8');
          expect(toml).toContain(`https_listen = "127.0.0.1:${https}"`);
          expect(toml).toContain(`listen = "127.0.0.1:${ws}"`);
          const log = readFileSync(path.join(stack.dir, 'server.log'), 'utf8').replace(/\x1b\[[0-9;]*m/g, '');
          expect(log).toContain(`tunneld listening addr=127.0.0.1:${ws}`);
          expect(log).toContain('Address already in use');
        } finally {
          stack.stop();
        }
      } finally {
        await new Promise<void>((resolve) => holder.close(() => resolve()));
        // The test owns the initial pair's claims. The stack releases only its
        // final pair, which may be a replacement.
        releaseTunnelPorts([held, other]);
      }
    }, 60_000);
  }
});

// Two concurrent stacks could probe the same unbound port, write it into
// `tunneld.toml`, and then collide at bind. A claim precedes each probe and
// remains until stack teardown. Explicit candidates make these cases repeatable.
describe('tunnel port claims', () => {
  const claimDir = path.resolve(__dirname, '../../../tmp/t', `tunnel-claim-test-${process.pid}`);
  const claimed = (port: number) => existsSync(path.join(claimDir, String(port)));
  beforeEach(() => {
    rmSync(claimDir, { recursive: true, force: true });
    mkdirSync(claimDir, { recursive: true });
  });
  afterEach(() => { rmSync(claimDir, { recursive: true, force: true }); });

  const pickOne = async (): Promise<number> => (await freeDistinctPorts(1, { claimDir }))[0]!;
  const spare = async (): Promise<number> => {
    const port = await pickOne();
    releaseTunnelPorts([port], claimDir);
    return port;
  };

  it('a port picked and not yet bound is not offered again', async () => {
    const a = await pickOne();
    try {
      let b = await spare();
      while (b === a) b = await spare();
      const got = await freeDistinctPorts(1, { claimDir, candidates: [a, b] });
      releaseTunnelPorts(got, claimDir);
      expect(got).toEqual([b]);
    } finally {
      releaseTunnelPorts([a], claimDir);
    }
  });

  it('a candidate that cannot be bound is unclaimed', async () => {
    const c = await spare();
    let d = await spare();
    while (d === c) d = await spare();
    const holder = net.createServer();
    await new Promise<void>((resolve) => holder.listen(c, '127.0.0.1', resolve));
    try {
      const got = await freeDistinctPorts(1, { claimDir, candidates: [c, d] });
      releaseTunnelPorts(got, claimDir);
      expect(got).toEqual([d]);
      expect(claimed(c)).toBe(false);
    } finally {
      await new Promise<void>((resolve) => holder.close(() => resolve()));
    }
  });

  it('a failed allocation releases what it took', async () => {
    const e = await spare();
    // Diagnostics distinguish exhausted or stale claims from occupied ports.
    const floor = Number(readFileSync('/proc/sys/net/ipv4/ip_local_port_range', 'utf8').trim().split(/\s+/)[0]);
    await expect(freeDistinctPorts(3, { claimDir, candidates: [e] })).rejects.toThrow(
      `no free, unclaimed tunnel port below the ephemeral floor ${floor} after 1 candidates tried; claims in ${claimDir}`,
    );
    expect(claimed(e)).toBe(false);
  });

  it("a dead holder's tunnel claim is taken over by a pick", async () => {
    const f = await spare();
    const dead = spawnSync(process.execPath, ['-e', '']).pid!;
    writeFileSync(path.join(claimDir, String(f)), String(dead));
    const got = await freeDistinctPorts(1, { claimDir, candidates: [f] });
    expect(got).toEqual([f]);
    expect(readFileSync(path.join(claimDir, String(f)), 'utf8')).toBe(String(process.pid));
    releaseTunnelPorts(got, claimDir);
  });

  it('holdingTunnelPorts releases when its body throws, and not when it returns', async () => {
    const kept = await freeDistinctPorts(2, { claimDir });
    try {
      expect(await holdingTunnelPorts(() => kept, async () => 'up', claimDir)).toBe('up');
      expect(kept.map(claimed)).toEqual([true, true]);
    } finally {
      releaseTunnelPorts(kept, claimDir);
    }

    const lost = await freeDistinctPorts(2, { claimDir });
    await expect(holdingTunnelPorts(() => lost, async () => {
      throw new Error('the stack never came up');
    }, claimDir)).rejects.toThrow('the stack never came up');
    expect(lost.map(claimed)).toEqual([false, false]);
  });

  it('replaceTunnelPorts releases the old ports after it holds the new ones', async () => {
    const old = await freeDistinctPorts(2, { claimDir });
    const fresh = await replaceTunnelPorts(old, { claimDir });
    try {
      expect(fresh).toHaveLength(2);
      // The replacement is selected while the old pair is still claimed.
      for (const port of fresh) expect(old).not.toContain(port);
      expect(old.map(claimed)).toEqual([false, false]);
      expect(fresh.map(claimed)).toEqual([true, true]);
    } finally {
      releaseTunnelPorts(fresh, claimDir);
    }
  });

  it('a failure after a replacement releases both pairs', async () => {
    let pair: number[] = await freeDistinctPorts(2, { claimDir });
    const first = pair;
    await expect(holdingTunnelPorts(() => pair, async () => {
      pair = await replaceTunnelPorts(pair, { claimDir });
      throw new Error('tunneld failed on the new ports too');
    }, claimDir)).rejects.toThrow('tunneld failed on the new ports too');
    expect(pair).not.toEqual(first);
    expect([...first, ...pair].map(claimed)).toEqual([false, false, false, false]);
  });
});

// App loopback partners (public port + APP_LOOPBACK_OFFSET) fall inside the
// tunnel band, and a claimed app range is not bound until an app opens, so a
// bind probe alone cannot see it. A tunnel port drawn onto a claimed partner
// refused a story's first app open with `port-unavailable`. Each picker claims
// its own port first and then reads the other's claims.
describe('tunnel and app port claims do not overlap', () => {
  const root = path.resolve(__dirname, '../../../tmp/t', `cross-claim-test-${process.pid}`);
  const tunnelDir = path.join(root, 'tunnel');
  const appDir = path.join(root, 'app');
  beforeEach(() => {
    rmSync(root, { recursive: true, force: true });
    mkdirSync(tunnelDir, { recursive: true });
    mkdirSync(appDir, { recursive: true });
  });
  afterEach(() => { rmSync(root, { recursive: true, force: true }); });

  const spare = async (): Promise<number> => {
    const [port] = await freeDistinctPorts(1, { claimDir: tunnelDir, appClaimDir: appDir });
    releaseTunnelPorts([port!], tunnelDir);
    return port!;
  };
  const twoSpare = async (): Promise<[number, number]> => {
    const a = await spare();
    let b = await spare();
    while (b === a) b = await spare();
    return [a, b];
  };

  it("a tunnel pick skips a port that is a claimed app port's loopback partner", async () => {
    const [partner, other] = await twoSpare();
    expect(claimPort(partner - APP_LOOPBACK_OFFSET, appDir)).toBe(true);
    const got = await freeDistinctPorts(1, { claimDir: tunnelDir, appClaimDir: appDir, candidates: [partner, other] });
    releaseTunnelPorts(got, tunnelDir);
    expect(got).toEqual([other]);
    expect(existsSync(path.join(tunnelDir, String(partner)))).toBe(false);
  });

  it('a tunnel pick skips a port claimed as an app port', async () => {
    const [taken, other] = await twoSpare();
    expect(claimPort(taken, appDir)).toBe(true);
    const got = await freeDistinctPorts(1, { claimDir: tunnelDir, appClaimDir: appDir, candidates: [taken, other] });
    releaseTunnelPorts(got, tunnelDir);
    expect(got).toEqual([other]);
  });

  it("an app range is refused where a tunnel port holds its ports or partners", async () => {
    // Claims in the isolated tunnel directory cover every framable port and
    // partner, so the scan refuses each range before probing any port. The
    // app claims are the shared ones: an isolated app directory would let
    // this test probe-bind a port a running story has claimed.
    for (let p = 8600; p <= 8799; p++) {
      expect(claimPort(p + APP_LOOPBACK_OFFSET, tunnelDir)).toBe(true);
    }
    await expect(reserveAppPortRange(1, { framable: true, tunnelClaimDir: tunnelDir }))
      .rejects.toThrow('no 1 contiguous free ports in the compiled app range');
  });
});

describe.skipIf(!binariesBuilt)('a stack and its tunnel port claims', () => {
  it('stopping a stack releases its ports', async () => {
    const stack = await startStack('port-claims-released');
    const ports = [Number(new URL(stack.wsUrl).port), Number(new URL(stack.httpsUrl).port)];
    const files = ports.map((port) => path.join(TUNNEL_PORT_CLAIMS, String(port)));
    try {
      for (const file of files) expect(readFileSync(file, 'utf8')).toBe(String(process.pid));
    } finally {
      stack.stop();
    }
    for (const file of files) expect(existsSync(file)).toBe(false);
  }, 60_000);
});

describe('app port claims', () => {
  // Keep claims in project scratch rather than a system temporary directory.
  const dir = path.resolve(__dirname, '../../../tmp/t', `claim-test-${process.pid}`);
  const port = 4242;
  const file = path.join(dir, String(port));
  beforeEach(() => {
    rmSync(dir, { recursive: true, force: true });
    mkdirSync(dir, { recursive: true });
  });
  afterEach(() => { rmSync(dir, { recursive: true, force: true }); });

  it('a claim appears holding its owner pid, and a second claim of it is refused', () => {
    expect(claimPort(port, dir)).toBe(true);
    expect(readFileSync(file, 'utf8')).toBe(String(process.pid));
    expect(claimPort(port, dir)).toBe(false);
    expect(readdirSync(dir)).toEqual([String(port)]);
  });

  it('an empty claim is held, not taken over', () => {
    // An empty file reproduces a read between exclusive creation and the PID write.
    writeFileSync(file, '');
    expect(claimPort(port, dir)).toBe(false);
    expect(readFileSync(file, 'utf8')).toBe('');
  });

  it("a dead process's claim is taken over, and a live one's is not", () => {
    const dead = spawnSync(process.execPath, ['-e', '']).pid!;
    writeFileSync(file, String(dead));
    expect(claimPort(port, dir)).toBe(true);
    expect(readFileSync(file, 'utf8')).toBe(String(process.pid));

    writeFileSync(file, String(process.ppid));
    expect(claimPort(port, dir)).toBe(false);
  });

  it('a release removes only its own claim', () => {
    writeFileSync(file, String(process.ppid));
    unclaimPort(port, dir);
    expect(readFileSync(file, 'utf8')).toBe(String(process.ppid));
    rmSync(file);
    expect(claimPort(port, dir)).toBe(true);
    unclaimPort(port, dir);
    expect(readdirSync(dir)).toEqual([]);
  });
});
