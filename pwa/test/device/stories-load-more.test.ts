// Measure which conversation rows are visible before and after loading history
// in WebKit at iPhone metrics. A pass is `confirmed in simulator (WebKit,
// iPhone metrics)`, not `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, HOME_SCREEN, teardownLiveDeviceStory } from './screen.js';
import { assertEarlierSpacerSwap } from './history-spacer-proof.js';
import { deviceCanRun } from './prerequisites.js';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { until } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const rowKeys = (page: Page) => page.locator('[data-tail] > [data-history-row]')
  .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-history-row')!));

const edge = (page: Page, older: boolean) => page.locator('[data-tail]').evaluate((node, atStart) => {
  const tail = node as HTMLElement;
  const first = tail.querySelector('[data-history-status], [data-history-row]');
  tail.scrollTop = atStart && first
    ? tail.scrollTop + first.getBoundingClientRect().top - tail.getBoundingClientRect().top
    : tail.scrollHeight;
  tail.dispatchEvent(new Event('scroll'));
}, older);

runIf('scrolling resident history reveals 100 visible rows and reaches the stored start', async () => {
  await deviceStory('load-more-visible', async (stack, screen) => {
    const modelId = await stack.startResident('worker');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'work-a-long-time');
    const stored = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    await until('the store holds the end of the turn',
      () => existsSync(stored) && readFileSync(stored, 'utf8').includes('"result":"echo: work-a-long-time"'), 60_000);

    await screen.open();
    await screen.tap('worker');
    await screen.waitForText('turn-40-reply', 30_000);
    const before = await rowKeys(screen.page);
    expect(before.length).toBeGreaterThan(1);
    expect(await screen.page.locator('[data-expand-some], [data-expand-all]').count()).toBe(0);
    const proof = await assertEarlierSpacerSwap(screen, '[data-tail]');
    expect(proof.added).toBe(100);
    expect((await rowKeys(screen.page)).length).toBeLessThanOrEqual(300);
    await screen.shot('earlier-anchor', { fullPage: false });

    for (let i = 0; i < 10 && !(await screen.page.getByText('Start of available history.').count()); i++) {
      const first = (await rowKeys(screen.page))[0];
      await edge(screen.page, true);
      await screen.waitFor(async () => (await rowKeys(screen.page))[0] !== first
        || (await screen.page.getByText('Start of available history.').count()) > 0, 'next batch or start', 30_000);
    }
    await screen.waitForText('Start of available history.');
    await edge(screen.page, true);
    expect(await screen.page.getByText('Start of available history.').evaluate((line) => {
      const tail = line.parentElement!.getBoundingClientRect();
      const bounds = line.getBoundingClientRect();
      return bounds.top >= tail.top && bounds.bottom <= tail.bottom;
    })).toBe(true);
    await screen.shot('available-start', { fullPage: false });
    expect((await rowKeys(screen.page)).length).toBeLessThanOrEqual(300);
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('the unidentified transcript reads earlier native history from its own pane', async () => {
  await deviceStory('native-history-start', async (stack, screen) => {
    const owner = await stack.startResident('parent');
    await stack.waitForResidentSession(owner);
    const channel = `native-unattributed/${owner}`;
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const fixture = Array.from({ length: 240 }, (_, i) => JSON.stringify({
        v: 2, channel, seq: i + 1, ts: i + 1, type: 'native_unattributed',
        content_type: 'application/json',
        body: { raw: { type: 'assistant', message: { content: [{ type: 'text', text: `native history row ${i + 1}` }] } } },
      }));
      writeFileSync(path.join(traceDir, `native-unattributed%2F${owner}.jsonl`), fixture.join('\n') + '\n');
    });

    await screen.open();
    await screen.tap('parent');
    await screen.page.locator('[data-session-pane="spawned"]').tap();
    expect(await screen.page.locator('[data-expand-native-gap]').count()).toBe(0);
    await screen.tap('Unidentified sub-agent');
    await screen.waitForText('native history row 240');
    expect((await rowKeys(screen.page)).length).toBe(100);
    expect((await assertEarlierSpacerSwap(screen, '[data-tail]')).added).toBe(100);
    await edge(screen.page, true);
    await screen.waitForText('Start of available history.');
    await edge(screen.page, true);
    expect((await rowKeys(screen.page)).length).toBe(240);
    await screen.shot('available-start', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('a mounted question keeps its input while the resident window slides both ways', async () => {
  await deviceStory('resident-history-pinned-question', async (stack, screen) => {
    const modelId = await stack.startResident('asker');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    const stored = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    await until('the complete opening history is stored',
      () => existsSync(stored) && readFileSync(stored, 'utf8').includes('"result":"echo: say-a-lot"'), 60_000);
    await screen.open();
    await screen.tap('asker');
    await screen.waitForText('record-600');
    await stack.emitRecord(modelId, 'ask-three-questions');
    const note = screen.page.locator('[data-approval="walkthrough-req-6"] [data-answer-note]');
    await note.waitFor();
    await note.fill('Keep this draft');
    await note.evaluate((node) => Object.assign(window, { historyStoryNote: node }));

    for (let i = 0; i < 10 && await screen.page.getByText('record-600', { exact: true }).count(); i++) {
      const first = (await rowKeys(screen.page))[0];
      await edge(screen.page, true);
      await screen.waitFor(async () => (await rowKeys(screen.page))[0] !== first, 'slide toward earlier rows');
    }
    expect(await screen.page.getByText('record-600', { exact: true }).count()).toBe(0);
    expect(await note.evaluate((node) => node === Reflect.get(window, 'historyStoryNote'))).toBe(true);
    expect(await note.inputValue()).toBe('Keep this draft');

    for (let i = 0; i < 10 && !(await screen.page.getByText('record-600', { exact: true }).count()); i++) {
      const before = (await rowKeys(screen.page)).at(-2);
      await edge(screen.page, false);
      await screen.waitFor(async () => (await rowKeys(screen.page)).at(-2) !== before, 'slide toward newer rows');
    }
    await screen.waitForText('record-600');
    expect(await note.evaluate((node) => node === Reflect.get(window, 'historyStoryNote'))).toBe(true);
    expect(await note.inputValue()).toBe('Keep this draft');
  });
}, 180_000);

runIf('a short opening fills automatically while a scrollable opening waits for upward input', async () => {
  await deviceStory('resident-history-opening', async (stack, screen) => {
    const short = await stack.startResident('short-opening');
    const scrollable = await stack.startResident('scrollable-opening');
    await stack.waitForResidentSession(short);
    await stack.waitForResidentSession(scrollable);
    await stack.withControlPlaneStopped(({ traceDir }) => {
      for (const [modelId, visible] of [[short, 1], [scrollable, 7]] as const) {
        const channel = `trace/${modelId}`;
        const records = Array.from({ length: 110 }, (_, index) => {
          const seq = index + 1;
          const body = seq <= 10 || seq > 110 - visible
            ? { type: 'assistant', message: { content: [{ type: 'text', text: `opening row ${seq}` }] } }
            : { type: 'system', subtype: 'task_progress', description: 'hidden fixture progress' };
          return JSON.stringify({
            v: 2, channel, model_id: modelId, seq, ts: seq, type: 'trace',
            content_type: 'application/json', body,
          });
        });
        writeFileSync(path.join(traceDir, `trace%2F${modelId}.jsonl`), records.join('\n') + '\n');
      }
    });
    await screen.open();
    await screen.tap('short-opening');
    await screen.waitForText('Start of available history.');
    expect(await screen.page.getByText('opening row 1', { exact: true }).count()).toBe(1);

    await screen.page.locator('[data-back]').tap();
    await screen.tap('scrollable-opening');
    await screen.waitForText('opening row 110');
    await screen.nextFrame();
    const geometry = await screen.page.locator('[data-tail]').evaluate((node) =>
      ({ viewport: node.clientHeight, height: node.scrollHeight
        - (node.querySelector('[data-history-spacer]')?.getBoundingClientRect().height ?? 0) }));
    expect(geometry.height).toBeGreaterThan(geometry.viewport);
    expect(geometry.height).toBeLessThan(2 * geometry.viewport);
    expect(await screen.page.getByText('opening row 1', { exact: true }).count()).toBe(0);
    await edge(screen.page, true);
    await screen.waitForText('Start of available history.');
    expect(await screen.page.getByText('opening row 1', { exact: true }).count()).toBe(1);
  });
}, 180_000);

runIf('a streaming resident stays pinned through each painted frame', async () => {
  await deviceStory('history-spacer-streaming', async (stack, screen) => {
    const model = await stack.startResident('streaming');
    await stack.waitForResidentSession(model);
    await screen.open({ rewriteApp(source) {
      const needle = 'installHistoryDiagnostics(\n        document,\n        (event) => recording.record(event),';
      expect(source.split(needle)).toHaveLength(2);
      return source.replace(needle, `installHistoryDiagnostics(
        document,
        (event) => {
          globalThis.__historyStreamProbe?.(event);
          recording.record(event);
        },`);
    } });
    const page = screen.page;
    await page.locator('[data-open-settings]').tap();
    await page.locator('[data-diagnostics-switch]').tap();
    await expect.poll(() => page.locator('[data-diagnostics-switch]').isChecked()).toBe(true);
    await page.locator('[data-settings-back]').tap();
    await screen.tap('streaming');
    await page.locator('[data-session] [data-link-state].is-recording').waitFor();
    await page.locator('[data-tail]').evaluate((tail) => {
      const host = globalThis as typeof globalThis & {
        __historyStreamProbe?: (event: { kind: string; reason?: string }) => void;
        __historyStreamRead?: () => { paints: number; bytes: number; frames: number; missed: number; elapsedMs: number };
      };
      const start = performance.now();
      let paints = 0;
      let bytes = 0;
      let frames = 0;
      let missed = 0;
      let scheduled = 0;
      const encoder = new TextEncoder();
      host.__historyStreamProbe = (event) => {
        if (event.kind === 'render') {
          paints++;
          bytes += encoder.encode(JSON.stringify(event)).length;
        }
      };
      const observer = new MutationObserver(() => {
        if (scheduled) return;
        scheduled = requestAnimationFrame(() => {
          scheduled = 0;
          const row = Array.from(tail.querySelectorAll(':scope > [data-history-row]')).at(-1);
          if (!row) return;
          const box = row.getBoundingClientRect();
          const pane = tail.getBoundingClientRect();
          frames++;
          if (box.bottom > pane.bottom + 8 || box.bottom <= pane.top) missed++;
        });
      });
      observer.observe(tail, { childList: true });
      host.__historyStreamRead = () => {
        observer.disconnect();
        host.__historyStreamProbe = undefined;
        return { paints, bytes, frames, missed, elapsedMs: performance.now() - start };
      };
    });
    await stack.emitRecord(model, 'say-a-lot');
    await screen.waitForText('record-600');
    await screen.nextFrame();
    const metrics = await page.evaluate(() => (globalThis as typeof globalThis & {
      __historyStreamRead(): { paints: number; bytes: number; frames: number; missed: number; elapsedMs: number };
    }).__historyStreamRead());
    expect(metrics.frames).toBeGreaterThan(0);
    expect(metrics.missed).toBe(0);
    expect(metrics.paints).toBeGreaterThan(0);
    const visibleAfterResize = await page.locator('[data-tail]').evaluate(async (tail) => {
      const viewport = window.visualViewport!;
      const height = viewport.height;
      Object.defineProperty(viewport, 'height', { configurable: true, value: height - 40 });
      try {
        viewport.dispatchEvent(new Event('resize'));
        await new Promise(requestAnimationFrame);
        const row = Array.from(tail.querySelectorAll(':scope > [data-history-row]')).at(-1)!;
        const bounds = row.getBoundingClientRect();
        const pane = tail.getBoundingClientRect();
        return bounds.bottom <= pane.bottom + 8 && bounds.bottom > pane.top;
      } finally {
        Reflect.deleteProperty(viewport, 'height');
        viewport.dispatchEvent(new Event('resize'));
      }
    });
    expect(visibleAfterResize).toBe(true);
    process.stderr.write(`History stream ${JSON.stringify({ ...metrics,
      paintsPerMinute: metrics.paints * 60000 / metrics.elapsedMs,
      bytesPerMinute: metrics.bytes * 60000 / metrics.elapsedMs })}\n`);
  }, {}, HOME_SCREEN);
}, 180_000);
