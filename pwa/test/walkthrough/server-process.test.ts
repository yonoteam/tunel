import { EventEmitter, once } from 'node:events';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { describe, expect, it, vi } from 'vitest';
import {
  diskObservationPublished,
  killAndWaitForExit,
  residentModelId,
  spawnWithDiskAdmissionLease,
} from './server-process.js';

function fakeChild(exitCode: number | null = null, signalCode: NodeJS.Signals | null = null) {
  const child = new EventEmitter() as EventEmitter & {
    exitCode: number | null;
    signalCode: NodeJS.Signals | null;
  };
  child.exitCode = exitCode;
  child.signalCode = signalCode;
  return child as ChildProcess & typeof child;
}

class ExitDuringListenerRegistration extends EventEmitter {
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;

  override once(event: string | symbol, listener: (...args: unknown[]) => void): this {
    const registered = super.once(event, listener);
    if (event === 'exit') {
      this.exitCode = 0;
      this.emit('exit', 0, null);
    }
    return registered;
  }
}

describe('killAndWaitForExit', () => {
  it('does not resolve until the child emits exit, then allows mutation exactly once', async () => {
    const child = fakeChild();
    const kill = vi.fn();
    const mutate = vi.fn();
    const completion = killAndWaitForExit(child, kill, 100).then(mutate);

    await Promise.resolve();
    expect(kill).toHaveBeenCalledTimes(1);
    expect(mutate).not.toHaveBeenCalled();

    child.emit('exit', null, 'SIGKILL');
    await completion;
    expect(mutate).toHaveBeenCalledTimes(1);
  });

  it('recognizes an exit that happened before it was called', async () => {
    const child = fakeChild(0);
    const kill = vi.fn();

    await killAndWaitForExit(child, kill, 100);

    expect(kill).not.toHaveBeenCalled();
  });

  it('settles once when exit races between the initial check and listener registration', async () => {
    const child = new ExitDuringListenerRegistration() as unknown as ChildProcess;
    const kill = vi.fn();
    const completion = vi.fn();

    await killAndWaitForExit(child, kill, 100).then(completion);

    expect(completion).toHaveBeenCalledTimes(1);
    expect(kill).not.toHaveBeenCalled();
    expect(child.listenerCount('exit')).toBe(0);
  });

  it('times out without allowing post-exit mutation', async () => {
    const child = fakeChild();
    const mutate = vi.fn();
    const completion = killAndWaitForExit(child, vi.fn(), 5).then(mutate);

    await expect(completion).rejects.toThrow(/did not exit within 5ms/);
    expect(mutate).not.toHaveBeenCalled();
  });
});

describe('disk observation publication readiness', () => {
  it('waits for disk EX release even when valid current-daemon Allowed bytes are visible', async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), 'tunel-fixture-admission-'));
    const socket = path.join(dir, 'adapter.sock');
    const holder = spawn('flock', ['--exclusive', '--no-fork', `${socket}.disk-admission.lock`, process.execPath, '-e',
      'process.stdout.write("locked\\n"); process.stdin.once("data", () => process.exit(0));']);
    try {
      await once(holder.stdout, 'data');
      writeFileSync(`${socket}.pid`, JSON.stringify({ pid: 1234, disk: ['allowed', 42] }));
      expect(JSON.parse(readFileSync(`${socket}.pid`, 'utf8')).disk).toEqual(['allowed', 42]);
      expect(diskObservationPublished(socket, 1234)).toBe(false);
      const exited = once(holder, 'exit');
      holder.stdin.end('release');
      await exited;
      expect(diskObservationPublished(socket, 1234)).toBe(true);
      expect(diskObservationPublished(socket, 5678)).toBe(false);
      for (const disk of [['allowed', 18446744073709551615], ['pending', 42], ['allowed', '42']]) {
        writeFileSync(`${socket}.pid`, JSON.stringify({ pid: 1234, disk }));
        expect(diskObservationPublished(socket, 1234)).toBe(false);
      }
      writeFileSync(`${socket}.pid`, JSON.stringify({ pid: 1234, disk: ['emergency', 42] }));
      expect(diskObservationPublished(socket, 1234)).toBe(true);
    } finally {
      await killAndWaitForExit(holder);
      rmSync(dir, { recursive: true });
    }
  });

  it('holds fixture launches behind publication and closes the lease before exec', async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), 'tunel-fixture-launch-'));
    const socket = path.join(dir, 'adapter.sock');
    const holder = spawn('flock', ['--exclusive', '--no-fork', `${socket}.disk-admission.lock`, process.execPath, '-e',
      'process.stdout.write("locked\\n"); process.stdin.once("data", () => process.exit(0));']);
    let launched: ChildProcess | undefined;
    try {
      await once(holder.stdout, 'data');
      launched = spawnWithDiskAdmissionLease(socket, process.execPath, [
        '-e', [
          'const fs = require("node:fs")',
          'const targets = fs.readdirSync("/proc/self/fd").flatMap((fd) => {',
          '  try { return [fs.readlinkSync(`/proc/self/fd/${fd}`)] } catch { return [] }',
          '})',
          'process.stdout.write(`${JSON.stringify(targets)}\\n`)',
          'process.stdin.once("data", () => process.exit(0))',
        ].join(';'),
      ], { stdio: ['pipe', 'pipe', 'pipe'] });
      await once(launched, 'spawn');
      if (launched.pid === undefined) throw new Error('the fixture launch has no pid');
      expect(readFileSync(`/proc/${launched.pid}/comm`, 'utf8').trim()).toBe('flock');

      const started = once(launched.stdout!, 'data');
      const launchedExited = once(launched, 'exit');
      const holderExited = once(holder, 'exit');
      holder.stdin.end('release');
      await holderExited;
      const childFds = JSON.parse((await started)[0].toString()) as string[];
      expect(childFds).not.toContain(`${socket}.disk-admission.lock`);

      const whileRunning = spawnSync('flock', [
        '--exclusive', '--nonblock', '--conflict-exit-code', '75',
        `${socket}.disk-admission.lock`, 'true',
      ]);
      expect(whileRunning.status, whileRunning.stderr.toString()).toBe(75);
      launched.stdin!.end('release');
      await launchedExited;
      const afterExit = spawnSync('flock', [
        '--exclusive', '--nonblock', '--conflict-exit-code', '75',
        `${socket}.disk-admission.lock`, 'true',
      ]);
      expect(afterExit.status, afterExit.stderr.toString()).toBe(0);
    } finally {
      await killAndWaitForExit(holder);
      if (launched !== undefined) {
        launched.stdin?.end('release');
        await killAndWaitForExit(launched);
      }
      rmSync(dir, { recursive: true });
    }
  });
});

function launcher() {
  const child = fakeChild();
  return Object.assign(child, { stdout: new PassThrough(), stderr: new PassThrough() });
}

describe('resident launch ID', () => {
  it('accepts ID data after successful exit without waiting for inherited stdout to close', async () => {
    const child = launcher();
    const completion = residentModelId(child);
    child.emit('exit', 0, null);
    child.stdout.write('alpha-8d80e0a332\n');
    await expect(completion).resolves.toBe('alpha-8d80e0a332');
    expect(child.stdout.readableEnded).toBe(false);
    expect(child.stderr.destroyed).toBe(false);
    child.stderr.write('late resident logging');
  });

  it.each([[1, null], [null, 'SIGTERM']] as const)('rejects abnormal exit immediately: %s / %s', async (code, signal) => {
    const child = launcher();
    const completion = residentModelId(child);
    child.stderr.write('disk safety status unavailable');
    child.emit('exit', code, signal);
    await expect(completion).rejects.toThrow(`code ${code}, signal ${signal}`);
  });

  it('rejects stdout ending without an ID after successful exit', async () => {
    const child = launcher();
    const completion = residentModelId(child);
    child.emit('exit', 0, null);
    child.stdout.end();
    await expect(completion).rejects.toThrow('stdout ended without reporting a model id');
  });

  it('keeps the original deadline after successful exit when the inherited pipe stays open', async () => {
    vi.useFakeTimers();
    try {
      const child = launcher();
      const completion = expect(residentModelId(child)).rejects.toThrow('within 15000ms');
      child.emit('exit', 0, null);
      await vi.advanceTimersByTimeAsync(15_000);
      await completion;
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps stderr draining and bounded for refusal diagnostics', async () => {
    const child = launcher();
    const completion = residentModelId(child);
    child.stderr.write(`discarded-prefix${'x'.repeat(5000)}disk safety status unavailable`);
    child.emit('exit', 1, null);
    const error = await completion.catch((error: Error) => error);
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toContain('disk safety status unavailable');
    expect((error as Error).message).not.toContain('discarded-prefix');
    expect((error as Error).message.length).toBeLessThan(4300);
  });
});
