import { afterEach, expect, test } from 'vitest';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceReady, deviceStory, teardownLiveDeviceStory } from './screen.js';
import { assertEarlierSpacerSwap } from './history-spacer-proof.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(teardownLiveDeviceStory);

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const SESSION = '3b9f2c1e-7a4d-4e8b-9c0f-5a6b7c8d9e01';

runIf('a found window loads visible batches to the start and returns to live rows', async () => {
  await deviceStory('found-visible-history', async (stack, screen) => {
    const owner = await stack.startResident('lambda');
    await stack.waitForResidentSession(owner);
    const dir = path.join(stack.dir, 'work', 'lambda');
    const project = path.join(stack.dir, 'projects', '-x-y');
    mkdirSync(project, { recursive: true });
    const file = path.join(project, `${SESSION}.jsonl`);
    const pidFile = path.join(stack.dir, 'found-history.pid');
    const fixture = path.join(__dirname, '../walkthrough/fixtures/found-transcript.jsonl');
    const sample = JSON.parse(readFileSync(fixture, 'utf8').split('\n')[1]!);
    const uuid = (i: number) => `9ccee001-b609-4ab7-9e7c-${i.toString(16).padStart(12, '0')}`;
    const entry = (i: number) => ({
      ...sample, cwd: dir, sessionId: SESSION, uuid: uuid(i), parentUuid: i === 0 ? null : uuid(i - 1),
      message: { ...sample.message, content: [{ type: 'text', text: `found row ${i} · ${'context words '.repeat(15 + i % 7)}` }] },
    });
    writeFileSync(file, Array.from({ length: 460 }, (_, i) => JSON.stringify(entry(i))).join('\n') + '\n');

    try {
      await stack.emitRecord(owner, `found ${SESSION} ${pidFile}`);
      await screen.open();
      await screen.tap('lambda');
      await screen.page.locator('[data-session-pane="spawned"]').tap();
      await screen.page.locator('[data-open-found]').first().tap();
      await screen.waitForText('found row 459');
      expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
      const tail = screen.page.locator('[data-found-tail]');
      const rows = tail.locator('[data-history-row]');
      const scroll = (direction: 'older' | 'newer') => tail.evaluate((t, d) => {
        const first = t.querySelector('[data-history-status], [data-history-row]');
        t.scrollTop = d === 'older' && first
          ? t.scrollTop + first.getBoundingClientRect().top - t.getBoundingClientRect().top
          : t.scrollHeight;
        t.dispatchEvent(new Event('scroll'));
      }, direction);
      expect((await assertEarlierSpacerSwap(screen, '[data-found-tail]')).added).toBe(100);
      const firstText = () => rows.first().textContent();
      const lastText = () => rows.last().textContent();
      for (let n = 0; n < 6 && !(await firstText())?.includes('found row 0 ·'); n++) {
        const before = await firstText();
        await scroll('older');
        await screen.waitFor(async () => await firstText() !== before, 'earlier found history');
      }
      expect(await firstText()).toContain('found row 0 ·');
      await screen.waitForText('Start of available history.');
      expect(await rows.count()).toBe(300);
      await scroll('older');
      const marker = tail.locator('[data-history-status]');
      await expect.poll(() => marker.evaluate((node) => {
        const rect = node.getBoundingClientRect();
        const viewport = node.parentElement!.getBoundingClientRect();
        return rect.top >= viewport.top && rect.bottom <= viewport.bottom;
      })).toBe(true);
      await screen.shot('found-history-start', { fullPage: false });

      for (let n = 0; n < 4 && !(await lastText())?.includes('found row 459 ·'); n++) {
        const before = await lastText();
        await scroll('newer');
        await screen.waitFor(async () => await lastText() !== before, 'newer found history');
      }
      expect(await lastText()).toContain('found row 459 ·');
      await scroll('newer');
      writeFileSync(file, JSON.stringify(entry(460)) + '\n', { flag: 'a' });
      await screen.waitForText('found row 460');
      expect(await rows.count()).toBeLessThanOrEqual(300);
    } finally {
      if (existsSync(pidFile)) {
        const pid = Number(readFileSync(pidFile, 'utf8').trim());
        if (Number.isSafeInteger(pid) && pid > 0) {
          let children: number[] = [];
          try {
            children = readFileSync(`/proc/${pid}/task/${pid}/children`, 'utf8').trim()
              .split(/\s+/).filter(Boolean).map(Number);
          } catch { /* The fixture already exited. */ }
          for (const processId of [...children, pid]) {
            try { process.kill(processId, 'SIGKILL'); } catch { /* The fixture already exited. */ }
          }
        }
      }
    }
  }, { foundScan: true }, { device: 'iPhone XR' });
}, 180_000);
