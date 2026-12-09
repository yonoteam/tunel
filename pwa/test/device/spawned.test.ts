// A live WebKit run showed a child marker present in one DOM read and absent
// in the next, which jsdom did not reproduce. Reactivate the child through a
// parent follow-up to change its generation and force a tail rebuild. Its
// message must remain visible through that rebuild and a two-second interval
// with no arrivals.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, HOME_SCREEN, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { assertEarlierSpacerSwap } from './history-spacer-proof.js';
import { testWindow } from '../helpers/test-window.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const CHILD_WORDS = 'words only child sib-a wrote';

runIf('a child\'s message survives a tail rebuild and a quiet window', async () => {
  await deviceStory('spawned-child-holds', async (stack, screen) => {
    const ownerId = await stack.startResident('parent');
    await screen.open();
    await screen.tap('parent');
    await screen.waitForSelector('[data-chat]');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'spawn-two-children');
    await screen.waitForText('launching two');

    const page = screen.page;
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-finished-children]', { hasText: '2 finished' }).waitFor();
    await page.locator('[data-finished-children] button').tap();
    const row = page.locator('[data-spawned-child]', { hasText: 'sib-a' });
    await row.waitFor();
    await row.locator('[data-open-spawned-child]').tap();
    await screen.waitForText(CHILD_WORDS);
    expect(await page.locator('[data-session-title]').textContent()).toBe('sib-a');
    expect(await screen.text()).toMatch(/task from parent/i);

    const childRows = () => page.locator('[data-tail] > [data-history-row]', { hasText: CHILD_WORDS })
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-history-row')));
    const before = new Set(await childRows());
    await stack.emitRecord(ownerId, 'spawn-two-children');
    await screen.waitFor(async () => (await childRows()).some((key) => !before.has(key)),
      'the new child-history row is drawn', 15_000);

    await testWindow(2_000, 'the quiet window this story is named for');
    const visible = await page.$eval('[data-tail]', (tail, words) => {
      const pane = (tail as HTMLElement).getBoundingClientRect();
      return Array.from(tail.querySelectorAll('[data-history-row]')).some((node) => {
        const box = node.getBoundingClientRect();
        return (node.textContent ?? '').includes(words) && box.height > 0
          && box.bottom > pane.top && box.top < pane.bottom;
      });
    }, CHILD_WORDS);
    expect(visible, 'the child’s words stay on screen after reactivation').toBe(true);
    await screen.shot('child-after-rebuild');
  });
}, 120_000);

runIf('an independently launched child slides earlier history through the shared spacer', async () => {
  await deviceStory('independent-child-spacer', async (stack, screen) => {
    const owner = await stack.startResident('owner');
    const child = await stack.startResident('independent');
    await stack.waitForResidentSession(owner);
    await stack.waitForResidentSession(child);
    await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
      const registry = JSON.parse(readFileSync(registryPath, 'utf8'));
      Object.assign(registry[child], { parent_id: owner, origin: 'tunel-spawned' });
      writeFileSync(registryPath, JSON.stringify(registry));
      const channel = `trace/${child}`;
      const trace = Array.from({ length: 240 }, (_, index) => {
        const seq = index + 1;
        const text = `Independent row ${seq} · ${'context words '.repeat(19 + index % 8)}`;
        const body = { type: 'assistant', message: { content: [{ type: 'text', text }] } };
        return JSON.stringify({ v: 2, channel, seq, ts: seq, type: 'trace', body, content_type: 'application/json' });
      });
      writeFileSync(join(traceDir, `trace%2F${child}.jsonl`), trace.join('\n') + '\n');
    });
    await screen.open();
    await screen.tap('owner');
    await screen.page.locator('[data-session-pane="spawned"]').tap();
    const row = screen.page.locator('[data-spawned-child]', { hasText: 'independent' });
    await row.locator('[data-open-spawned-child]').tap();
    await screen.waitForText('Independent row 240');
    expect((await assertEarlierSpacerSwap(screen, '[data-tail]')).added).toBe(100);
    await screen.shot('independent-spacer', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 120_000);
