import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import {
  BROWSER_FIXTURE_PORT_FLOOR,
  binariesBuilt,
  claimPort,
  freeDistinctPorts,
  holdingTunnelPorts,
  releaseTunnelPorts,
  replaceTunnelPorts,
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
      // Below the kernel's ephemeral range, where no outgoing connection can be
      // handed the port between this reservation and tunneld's bind.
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

// Another stack picks from the same band at random, between this stack's pick
// and tunneld's bind; seen in a device gate as tunneld exiting with "Address
// already in use" on a port a neighbouring worker's tunneld had just bound.
// Each case hands the first start a port something already holds.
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
          // What the stack reports is what tunneld was configured with and
          // says it is listening on, not only a number that moved.
          const toml = readFileSync(path.join(stack.dir, 'tunneld.toml'), 'utf8');
          expect(toml).toContain(`https_listen = "127.0.0.1:${https}"`);
          expect(toml).toContain(`listen = "127.0.0.1:${ws}"`);
          const log = readFileSync(path.join(stack.dir, 'server.log'), 'utf8').replace(/\x1b\[[0-9;]*m/g, '');
          expect(log).toContain(`tunneld listening addr=127.0.0.1:${ws}`);
          // And the first start really did meet the held port.
          expect(log).toContain('Address already in use');
        } finally {
          stack.stop();
        }
      } finally {
        await new Promise<void>((resolve) => holder.close(() => resolve()));
        // The stack releases what it ends on; the pair it was handed is this
        // test's own claim, released here whatever the stack did with it.
        releaseTunnelPorts([held, other]);
      }
    }, 60_000);
  }
});

// Two stacks booting at once each picked a port, released its probe, and
// wrote the port into `tunneld.toml`; the second pick saw the first's port as
// free because nothing bound it yet, and one `tunneld` exited "Address already
// in use". A pick now claims each port before probing it and holds the claim
// until the stack stops. Explicit candidates make every case deterministic.
describe('tunnel port claims', () => {
  const claimDir = path.resolve(__dirname, '../../../tmp', `tunnel-claim-test-${process.pid}`);
  const claimed = (port: number) => existsSync(path.join(claimDir, String(port)));
  beforeEach(() => {
    rmSync(claimDir, { recursive: true, force: true });
    mkdirSync(claimDir, { recursive: true });
  });
  afterEach(() => { rmSync(claimDir, { recursive: true, force: true }); });

  /** One ordinary pick, still claimed. */
  const pickOne = async (): Promise<number> => (await freeDistinctPorts(1, { claimDir }))[0]!;
  /** A port nobody holds: an ordinary pick, released. */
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
    // The message names the floor, how many candidates were tried and where
    // the claims are, so a full or stale claim directory reads differently
    // from a busy port range.
    const floor = Number(readFileSync('/proc/sys/net/ipv4/ip_local_port_range', 'utf8').trim().split(/\s+/)[0]);
    await expect(freeDistinctPorts(3, { claimDir, candidates: [e] })).rejects.toThrow(
      `no free, unclaimed tunnel port below the ephemeral floor ${floor} after 1 candidates tried; claims in ${claimDir}`,
    );
    expect(claimed(e)).toBe(false);
  });

  it("a dead holder's tunnel claim is taken over by a pick", async () => {
    const f = await spare();
    // A pid that exited: a child that ran to completion and was reaped.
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
      // Picked while the old pair was still claimed, so never one of them.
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

describe.skipIf(!binariesBuilt)('a stack and its tunnel port claims', () => {
  it('stopping a stack releases its ports', async () => {
    const stack = await startStack('port-claims-released');
    const ports = [Number(new URL(stack.wsUrl).port), Number(new URL(stack.httpsUrl).port)];
    const files = ports.map((port) => path.join(TUNNEL_PORT_CLAIMS, String(port)));
    try {
      // Held while the stack runs, by this process.
      for (const file of files) expect(readFileSync(file, 'utf8')).toBe(String(process.pid));
    } finally {
      stack.stop();
    }
    for (const file of files) expect(existsSync(file)).toBe(false);
  }, 60_000);
});

describe('app port claims', () => {
  // Under the repository's own ignored `tmp/`, never a system temp path.
  const dir = path.resolve(__dirname, '../../../tmp', `claim-test-${process.pid}`);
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
    // No temporary file is left behind either way.
    expect(readdirSync(dir)).toEqual([String(port)]);
  });

  it('an empty claim is held, not taken over', () => {
    // What a racing reader saw between `wx`'s create and its write.
    writeFileSync(file, '');
    expect(claimPort(port, dir)).toBe(false);
    expect(readFileSync(file, 'utf8')).toBe('');
  });

  it("a dead process's claim is taken over, and a live one's is not", () => {
    // A pid that exited: a child that ran to completion and was reaped.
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
