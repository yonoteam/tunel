// @vitest-environment jsdom
import { execFileSync } from 'node:child_process';
import { closeSync, existsSync, openSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { expect, test } from 'vitest';
import { testWindow } from '../helpers/test-window.js';
import { binariesBuilt, until } from './server.js';
import { walkthroughCanRun } from './prerequisites.js';
import { story } from './story.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));
const shellQuote = (value: string): string => `'${value.replaceAll("'", "'\\''")}'`;

runIf('fixture sends wait for registration after the launch id arrives', async () => {
  await story('fixture-registration-readiness', async (stack) => {
    // The reported setup failure was "session not connected. Try again."
    // Hold the actual registration boundary, independently of runner speed.
    const configPath = path.join(stack.dir, 'cp.toml');
    const config = readFileSync(configPath, 'utf8');
    const entry = config.match(/^resident_bin = (.+)$/m);
    if (!entry) throw new Error('fixture config has no resident executable');
    const resident = JSON.parse(entry[1]!) as string;
    const wrapper = path.join(stack.dir, 'held-resident.sh');
    const gate = path.join(stack.dir, 'resident-exec.fifo');
    const entered = path.join(stack.dir, 'resident-exec-entered');
    execFileSync('mkfifo', [gate]);
    // O_RDWR never waits for a reader. Keep it open through failure teardown.
    const release = openSync(gate, 'r+');
    try {
      writeFileSync(wrapper, `#!/usr/bin/env bash
set -euo pipefail
printf entered > ${shellQuote(entered)}
IFS= read -r proceed < ${shellQuote(gate)}
exec ${shellQuote(resident)} "$@"
`, { mode: 0o755 });
      writeFileSync(configPath, config.replace(entry[0], `resident_bin = ${JSON.stringify(wrapper)}`));
      const owner = await stack.startResident('held-registration');
      await until('the launched wrapper is held before resident exec', () => existsSync(entered));
      expect(stack.registryState(owner)).toBe('starting');
      // Early acknowledgement and one-shot chat refusal remain product behavior.
      await expect(stack.emitRecord(owner, 'deliberately-too-early')).rejects.toThrow('session not connected');

      type Outcome = { ok: true } | { ok: false; error: unknown };
      let settled: Outcome | undefined;
      const seed = stack.waitForResidentSession(owner)
        .then(() => stack.emitRecord(owner, 'fixture-ready-once'));
      const outcome = seed.then<Outcome, Outcome>(
        () => (settled = { ok: true }),
        (error: unknown) => (settled = { ok: false, error }),
      );
      await testWindow(100, 'fixture setup must remain pending while resident exec is held');
      // A removed-wait mutant must expose the real refusal while still held,
      // rather than fail on a later timeout or an unhandled rejection.
      if (settled && !settled.ok) throw settled.error;
      expect(settled, 'no positive fixture send before registration').toBeUndefined();
      writeFileSync(release, 'proceed\n');
      const result = await outcome;
      if (!result.ok) throw result.error;
      const trace = path.join(stack.dir, 'traces', `trace%2F${owner}.jsonl`);
      await until('the registered real resident stores its reply', () =>
        existsSync(trace) && readFileSync(trace, 'utf8').includes('"result":"echo: fixture-ready-once"'));
    } finally {
      closeSync(release);
      // story() owns teardown, including the wrapper if a mutant fails held.
    }
  });
}, 90_000);
