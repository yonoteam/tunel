import { spawn, spawnSync, type ChildProcess, type SpawnOptions } from 'node:child_process';

/** The launcher holds the product's shared disk-admission lease during command admission.
 * A periodic publisher may finish before the command starts, but cannot start
 * between readiness and admission. Close the descriptor on exec so the
 * resident cannot retain the lease. */
export function spawnWithDiskAdmissionLease(
  adapterSocket: string,
  command: string,
  args: readonly string[],
  options: SpawnOptions,
): ChildProcess {
  return spawn('flock', [
    '--shared', '--close', `${adapterSocket}.disk-admission.lock`, command, ...args,
  ], options);
}

/** Read under the shared disk lease. Visible bytes can precede the publisher's
 * `sync_all` and exclusive-lease release. Run `flock` and `cat` to completion
 * without inheriting a resident pipe or changing product admission. */
export function diskObservationPublished(adapterSocket: string, pid: number): boolean {
  const result = spawnSync('flock', [
    '--shared', '--nonblock', '--conflict-exit-code', '75',
    `${adapterSocket}.disk-admission.lock`, 'cat', `${adapterSocket}.pid`,
  ], { encoding: 'utf8', timeout: 1000, maxBuffer: 64 * 1024 });
  if (result.error) throw result.error;
  if (result.status === 75 || result.status === 1) return false; // publication is active or its proof is absent
  if (result.status !== 0) throw new Error(`could not read disk publication: ${result.stderr}`);
  let proof: { pid?: number; disk?: unknown };
  try { proof = JSON.parse(result.stdout); }
  catch { return false; }
  const disk = proof.disk;
  return proof.pid === pid && Array.isArray(disk)
    && ['allowed', 'emergency'].includes(disk[0])
    && Number.isSafeInteger(disk[1]);
}

/** Reads the launcher's ID without waiting for inherited pipes to close. */
export function residentModelId(proc: ChildProcess, timeoutMs = 15_000): Promise<string> {
  const { stdout, stderr } = proc;
  if (!stdout || !stderr) throw new Error('resident launcher needs piped stdout and stderr');
  let out = '';
  let err = '';
  stderr.on('data', (chunk: Buffer) => { err = (err + chunk.toString()).slice(-4096); });
  return new Promise<string>((resolve, reject) => {
    let settled = false;
    const finish = (error?: Error, id?: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      proc.removeListener('exit', onExit);
      proc.removeListener('error', onError);
      stdout.removeListener('data', onData);
      stdout.removeListener('end', onEnd);
      if (error) reject(error); else resolve(id!);
    };
    const timer = setTimeout(
      () => finish(new Error(`tunel-cp start printed no model id within ${timeoutMs}ms; stdout: ${out}; stderr: ${err}`)),
      timeoutMs,
    );
    const onError = (error: Error) => finish(error);
    const onExit = (code: number | null, signal: NodeJS.Signals | null) => {
      // Node may emit successful exit before delivering queued stdout. The
      // resident may inherit that pipe, so close/EOF is not a success boundary.
      if (code === 0 && signal === null) return;
      finish(new Error(`tunel-cp start exited before reporting a model id (code ${code}, signal ${signal}); stdout: ${out}; stderr: ${err}`));
    };
    const onEnd = () => finish(new Error(`tunel-cp start stdout ended without reporting a model id; stdout: ${out}; stderr: ${err}`));
    const onData = (chunk: Buffer) => {
      out += chunk.toString();
      const line = out.split('\n').map((l) => l.trim()).find((l) => l.length > 0);
      if (line) finish(undefined, line);
    };
    proc.on('error', onError);
    proc.on('exit', onExit);
    stdout.on('data', onData);
    stdout.on('end', onEnd);
  });
}

/** Wait for the child's `exit` event before callers mutate durable state.
 * Sending a stop signal does not establish that the process has exited.
 * The injected callback allows testing the ordering without a subprocess. */
export function killAndWaitForExit(
  child: ChildProcess,
  kill: () => void = () => { child.kill('SIGKILL'); },
  timeoutMs = 10_000,
): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();

  return new Promise<void>((resolve, reject) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const cleanup = () => {
      if (timer !== undefined) clearTimeout(timer);
      child.removeListener('exit', onExit);
    };
    const settle = (finish: () => void) => {
      if (settled) return;
      settled = true;
      cleanup();
      finish();
    };
    const onExit = () => {
      settle(resolve);
    };
    timer = setTimeout(() => {
      settle(() => reject(new Error(`child process did not exit within ${timeoutMs}ms`)));
    }, timeoutMs);
    // Register before rechecking status so an exit between the initial status
    // check and listener registration is detected by either the event or the recheck.
    child.once('exit', onExit);
    if (settled || child.exitCode !== null || child.signalCode !== null) {
      onExit();
      return;
    }
    try {
      kill();
    } catch (error) {
      settle(() => reject(error));
    }
  });
}
