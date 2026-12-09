import { afterEach, expect, test } from 'vitest';
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { deviceReady, deviceStory, HOME_SCREEN, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { DIAGNOSTICS_FIXTURE_ROWS, seedDiagnosticsHistory } from './diagnostics-fixture.js';

afterEach(teardownLiveDeviceStory);

const output = process.env.TUNEL_DIAG_OVERHEAD_OUT;
const run = test.runIf(process.env.TUNEL_DIAG_OVERHEAD === '1' && !!output
  && deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const DURATION_MS = 9_000;


run('measures diagnostics overhead in five matched WebKit pairs', async () => {
  for (let pair = 1; pair <= 5; pair++) {
    for (const on of pair % 2 === 0 ? [true, false] : [false, true]) {
      await deviceStory(`diagnostics-overhead-${pair}-${on ? 'on' : 'off'}`, async (stack, screen) => {
        await seedDiagnosticsHistory(stack);
        await screen.open({ rewriteApp(source) {
          const marker = 'const pathMessages = new PathMessageCache();';
          expect(source.split(marker)).toHaveLength(2);
          return source.replace(marker, `globalThis.__diagnosticsProbe = () => ({ busy: recorder.busyMs, buffered: recorder.bufferedBytes });\n${marker}`);
        } });
        const page = screen.page;
        const settings = () => page.locator('[data-open-settings]').tap();
        if (on) {
          await settings();
          await page.locator('[data-diagnostics-switch]').tap();
          await expect.poll(() => page.locator('[data-diagnostics-switch]').isChecked()).toBe(true);
          await page.locator('[data-settings-back]').tap();
          await page.locator('[data-link-state].is-recording').waitFor();
        }
        await screen.tap('history-probe');
        await screen.waitForText(`history row ${DIAGNOSTICS_FIXTURE_ROWS}`);
        const metrics = await page.locator('[data-tail]').evaluate(async (tail, duration) => {
          const probe = (globalThis as typeof globalThis & {
            __diagnosticsProbe(): { busy: number; buffered: number };
          }).__diagnosticsProbe;
          const before = probe().busy;
          const intervals: number[] = [];
          let largestBuffered = 0;
          let previous: number | undefined;
          let start: number | undefined;
          return new Promise<{ intervals: number[]; busyMs: number; largestBuffered: number; elapsedMs: number }>((resolve) => {
            const step = (now: number) => {
              start ??= now;
              if (previous !== undefined) intervals.push(now - previous);
              previous = now;
              largestBuffered = Math.max(largestBuffered, probe().buffered);
              if (now - start >= duration) {
                resolve({ intervals, busyMs: probe().busy - before, largestBuffered, elapsedMs: now - start });
                return;
              }
              tail.scrollTop -= 45;
              requestAnimationFrame(step);
            };
            requestAnimationFrame(step);
          });
        }, DURATION_MS);
        const dir = join(stack.dir, 'diagnostics');
        const files = () => existsSync(dir) ? readdirSync(dir).filter((file) => file.endsWith('.jsonl')) : [];
        if (on) {
          await page.locator('[data-back]').tap();
          await settings();
          await page.locator('[data-diagnostics-switch]').tap();
          await expect.poll(() => files().some((file) => readFileSync(join(dir, file), 'utf8').includes('"last":true'))).toBe(true);
        } else {
          expect(files()).toEqual([]);
        }
        const storedFiles = files();
        const storedBytes = storedFiles.reduce((sum, file) => sum + statSync(join(dir, file)).size, 0);
        const eventBytes: Record<string, number> = {};
        for (const file of storedFiles) {
          for (const line of readFileSync(join(dir, file), 'utf8').trimEnd().split('\n')) {
            const row = JSON.parse(line) as { events?: { kind: string }[] };
            for (const event of row.events ?? []) {
              eventBytes[event.kind] = (eventBytes[event.kind] ?? 0) + Buffer.byteLength(JSON.stringify(event));
            }
          }
        }
        if (on) {
          expect(eventBytes.start).toBeGreaterThan(0);
          expect(eventBytes.scroll).toBeGreaterThan(0);
        }
        writeFileSync(output!, JSON.stringify({ pair, on, storedBytes, eventBytes, ...metrics }) + '\n', { flag: 'a' });
      }, {}, { ...HOME_SCREEN, trace: false });
    }
  }
}, 240_000);
