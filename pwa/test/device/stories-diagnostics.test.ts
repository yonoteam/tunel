import { afterEach, expect, test } from 'vitest';
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  deviceReady, deviceStory, HOME_SCREEN, linkHoldInit, teardownLiveDeviceStory,
} from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { DIAGNOSTICS_FIXTURE_ROWS, seedDiagnosticsHistory } from './diagnostics-fixture.js';
import type { DiagEvent } from '../../src/diagnostics/schema.js';

afterEach(teardownLiveDeviceStory);

const run = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const session = '3b9f2c1e-7a4d-4e8b-9c0f-5a6b7c8d9e01';

run('diagnostics indication follows the link in workspaces and conversation headers', async () => {
  await deviceStory('diagnostics-link', async (stack, screen) => {
    const owner = await stack.startResident('worker');
    await stack.waitForResidentSession(owner);
    const project = join(stack.dir, 'projects', '-x-y');
    mkdirSync(project, { recursive: true });
    const sample = JSON.parse(readFileSync(join(__dirname, '../walkthrough/fixtures/found-transcript.jsonl'), 'utf8').split('\n')[1]!);
    writeFileSync(join(project, `${session}.jsonl`), JSON.stringify({
      ...sample, cwd: join(stack.dir, 'work', 'worker'), sessionId: session,
    }) + '\n');
    const pidFile = join(stack.dir, 'found-diagnostics.pid');
    try {
      await stack.emitRecord(owner, `found ${session} ${pidFile}`);
      await screen.open();
      const page = screen.page;
      const link = page.locator('[data-link-state]');
      const checkLink = async (label: string) => {
        await expect.poll(() => link.getAttribute('aria-label')).toBe(label);
        await screen.assertNoOverflow();
      };
      const switchTo = async (on: boolean) => {
        await page.locator('[data-open-settings]').tap();
        await page.locator('[data-diagnostics-switch]').tap();
        await expect.poll(() => page.locator('[data-diagnostics-switch]').isChecked()).toBe(on);
        await screen.shot(on ? 'settings-recording' : 'settings-off', { fullPage: false });
        await page.locator('[data-settings-back]').tap();
      };
      await checkLink('Linked');
      await switchTo(true);
      await checkLink('Linked, recording diagnostics');
      await screen.tap('worker');
      await checkLink('Linked, recording diagnostics');
      const position = await page.locator('[data-session-top]').evaluate((header) => {
        const dot = header.querySelector('[data-link-state]')!.getBoundingClientRect();
        const gauge = header.querySelector('.ctx-gauge')!.getBoundingClientRect();
        return { right: dot.right, gauge: gauge.left };
      });
      expect(position.right).toBeLessThan(position.gauge);
      const animation = () => link.locator('.dot').evaluate((dot) => getComputedStyle(dot).animationName);
      expect(await animation()).not.toBe('none');
      await screen.shot('resident-recording', { fullPage: false });
      await page.emulateMedia({ reducedMotion: 'reduce' });
      expect(await animation()).toBe('none');
      await screen.shot('resident-recording-reduced-motion', { fullPage: false });
      await screen.takeLinkDown();
      await page.locator('[data-link-state].is-lost').waitFor();
      await screen.assertNoOverflow();
      await screen.shot('resident-lost', { fullPage: false });
      await screen.restoreLink();
      await checkLink('Linked, recording diagnostics');
      await page.locator('[data-session-pane="spawned"]').tap();
      await checkLink('Linked, recording diagnostics');
      expect(await page.locator('[data-context-slot]').isVisible()).toBe(false);
      await screen.shot('spawned-recording', { fullPage: false });
      await page.locator('[data-open-found]').first().tap();
      await page.locator('[data-found-tail]').waitFor();
      await checkLink('Linked, recording diagnostics');
      await screen.shot('found-recording', { fullPage: false });
      await page.locator('[data-back]').tap();
      await page.locator('[data-pane="spawned"]').waitFor();
      await page.locator('[data-back]').tap();
      await page.locator('[data-pane="conversation"]').waitFor();
      await page.locator('[data-back]').tap();
      await switchTo(false);
      await checkLink('Linked');
      await screen.tap('worker');
      await expect.poll(() => page.locator('[data-session] [data-link-slot]').isVisible()).toBe(false);
      await screen.assertNoOverflow();
      await screen.shot('resident-recording-off', { fullPage: false });
    } finally {
      if (existsSync(pidFile)) {
        const pid = Number(readFileSync(pidFile, 'utf8'));
        if (Number.isSafeInteger(pid) && pid > 0) {
          let children: number[] = [];
          try {
            children = readFileSync(`/proc/${pid}/task/${pid}/children`, 'utf8').trim()
              .split(/\s+/).filter(Boolean).map(Number);
          } catch { /* The fixture exited. */ }
          for (const processId of [...children, pid]) {
            try { process.kill(processId, 'SIGKILL'); } catch { /* The fixture exited. */ }
          }
        }
      }
    }
  }, { foundScan: true }, { ...HOME_SCREEN, initScript: linkHoldInit });
}, 180_000);

run('a recorded history scroll reaches the start and a reload opens the next segment', async () => {
  await deviceStory('diagnostics-history-reload', async (stack, screen) => {
    await seedDiagnosticsHistory(stack);
    await screen.open();
    const page = screen.page;
    await page.locator('[data-open-settings]').tap();
    const toggle = () => page.locator('[data-diagnostics-switch]');
    await toggle().tap();
    await expect.poll(() => toggle().isChecked()).toBe(true);
    await page.locator('[data-settings-back]').tap();
    await screen.tap('history-probe');
    await screen.waitForText(`history row ${DIAGNOSTICS_FIXTURE_ROWS}`);

    const tail = '[data-tail]';
    const rows = page.locator(`${tail} [data-history-row]`);
    await page.locator(tail).evaluate((element) => {
      element.tabIndex = -1;
      element.focus();
    });
    const atStart = page.getByText('Start of available history.', { exact: true });
    for (let n = 0; n < 16 && await atStart.count() === 0; n++) {
      const first = await rows.first().getAttribute('data-history-row');
      await page.keyboard.press('Home');
      await screen.waitFor(async () => await atStart.count() > 0
        || await rows.first().getAttribute('data-history-row') !== first, 'history moves toward the start');
    }
    await atStart.waitFor();
    await screen.waitForText('history row 1');

    type Stored = { recording?: string; segment?: number; last?: boolean; events?: DiagEvent[] };
    const segments = () => {
      const dir = stack.diagnosticsDir();
      if (!existsSync(dir)) return [];
      return readdirSync(dir).filter((file) => file.endsWith('.jsonl')).map((file) =>
        readFileSync(join(dir, file), 'utf8').trimEnd().split('\n').map((line) => JSON.parse(line) as Stored));
    };
    const events = (rows: Stored[]) => rows.flatMap((row) => row.events ?? []);
    const phases = (rows: Stored[]) => events(rows).flatMap((event) => event.kind === 'history' ? [event.phase] : []);
    await screen.waitFor(async () => segments().some((rows) => phases(rows).includes('committed')), 'a committed history batch reaches disk');
    const before = segments()[0]!;
    expect(events(before).map((event) => event.kind)).toEqual(expect.arrayContaining(['start', 'scroll', 'history']));
    expect(phases(before)).toEqual(expect.arrayContaining(['asked', 'read-sent', 'read-answered', 'committed']));

    await page.reload();
    await page.locator('[data-link-state].is-recording').waitFor();
    await page.locator('[data-open-settings]').tap();
    await expect.poll(() => toggle().isChecked()).toBe(true);
    await toggle().tap();
    await expect.poll(() => toggle().isChecked()).toBe(false);
    await screen.waitFor(async () => segments().some((rows) => rows[0]?.segment === before[0]!.segment! + 1
      && rows.at(-1)?.last === true), 'the next segment ends after switching off');
    const after = segments().find((rows) => rows[0]?.segment === before[0]!.segment! + 1)!;
    expect(after[0]?.recording).toBe(before[0]?.recording);
    expect(events(after)).toContainEqual(expect.objectContaining({ kind: 'lifecycle', change: 'reload' }));
  }, {}, HOME_SCREEN);
}, 150_000);
