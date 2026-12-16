import { existsSync, readFileSync } from 'node:fs';

/** Kill a found-conversation fixture process and its bounded sleep child,
 * named by the pid file the fake harness wrote. Stories call it on every
 * exit. The fixture also limits itself to `sleep 300` if teardown is
 * interrupted. Children first: their list is read from the parent. */
export function killFound(pidFile: string): void {
  if (!existsSync(pidFile)) return;
  const pid = Number(readFileSync(pidFile, 'utf8').trim());
  if (!Number.isSafeInteger(pid) || pid <= 0) return;
  let children: number[] = [];
  try {
    children = readFileSync(`/proc/${pid}/task/${pid}/children`, 'utf8').trim()
      .split(/\s+/).filter(Boolean).map(Number);
  } catch { /* The fixture already exited. */ }
  for (const processId of [...children, pid]) {
    try { process.kill(processId, 'SIGKILL'); } catch { /* The fixture already exited. */ }
  }
}
