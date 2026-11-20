// "Load 100 more" measured where the operator reads it: which conversation
// rows are inside the visible part of the conversation, before and after a
// tap, in real WebKit at iPhone metrics. A pass is `confirmed in simulator
// (WebKit, iPhone metrics)`, not `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { until } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

interface View {
  scrollTop: number;
  scrollHeight: number;
  /** The `data-key` of every row whose box overlaps the visible conversation. */
  visibleKeys: string[];
  /** The words of every message row inside the visible conversation. */
  visibleMessages: string[];
  markerVisible: boolean;
  missing: number;
}

function view(page: Page): Promise<View> {
  return page.evaluate(() => {
    const tail = document.querySelector('[data-tail]') as HTMLElement;
    const r = tail.getBoundingClientRect();
    const top = Math.max(r.top, 0);
    const bottom = Math.min(r.bottom, window.innerHeight);
    const inside = (el: Element): boolean => {
      const b = el.getBoundingClientRect();
      return b.bottom > top && b.top < bottom && b.height > 0;
    };
    const rows = Array.from(tail.querySelectorAll(':scope > [data-key]'));
    const marker = tail.querySelector('.gapmark');
    const held = marker?.getAttribute('data-missing') ?? null;
    return {
      scrollTop: tail.scrollTop,
      scrollHeight: tail.scrollHeight,
      visibleKeys: rows.filter(inside).map((e) => e.getAttribute('data-key') ?? ''),
      visibleMessages: Array.from(tail.querySelectorAll('.tline[data-role]')).filter(inside)
        .map((e) => (e.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 60)),
      markerVisible: marker !== null && inside(marker),
      missing: held === null ? -1 : Number(held),
    };
  });
}

// "I tap the 'Load 100 more' button, and the number changes in the other
// 'Load all N' to 'Load all N-100' button I do not see more messages."
runIf('Load 100 more on a long working session shows the earlier page', async () => {
  await deviceStory('load-more-visible', async (stack, screen) => {
    const modelId = await stack.startResident('worker');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'work-a-long-time');
    // `emitRecord` returns on delivery, not once the harness has answered; the
    // story is about a conversation already in the store when it is opened.
    const stored = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    await until('the store holds the end of the turn',
      () => existsSync(stored) && readFileSync(stored, 'utf8').includes('"result":"echo: work-a-long-time"'), 60000);
    await screen.open();
    await screen.tap('worker');
    await screen.waitForText('turn-40-reply', 30_000);
    await screen.waitForSelector('[data-expand-some]');

    // The operator scrolls up to the marker. This layer cannot drag, so the
    // tail is put at its top directly, which is where a finger leaves it.
    await screen.page.$eval('[data-tail]', (el) => { (el as HTMLElement).scrollTop = 0; });
    await screen.nextFrame();
    const before = await view(screen.page);
    await screen.shot('before-tap', { fullPage: false });

    await screen.tap('Load 100 more');
    await screen.waitFor(async () => (await view(screen.page)).missing === before.missing - 100,
      'one page of a hundred records', 30_000);
    await screen.frames(10);
    const after = await view(screen.page);
    await screen.shot('after-tap', { fullPage: false });
    // eslint-disable-next-line no-console
    console.log('load-more device measurement', JSON.stringify({ before, after }, null, 1));

    // The tail stays at its top, so the marker and the oldest rows of the page
    // that arrived are what the operator sees, and what was on screen moves
    // down below them.
    const seq = (key: string): number => Number(key.split(':')[0]);
    const firstBefore = Math.min(...before.visibleKeys.map(seq));
    expect(after.markerVisible, 'the marker is still where the finger is').toBe(true);
    expect(after.visibleKeys.length).toBeGreaterThan(0);
    expect(after.visibleKeys.every((k) => seq(k) < firstBefore),
      'every row in view is earlier conversation that the tap brought').toBe(true);
    expect(after.visibleMessages.some((m) => !before.visibleMessages.includes(m)),
      'an earlier message is in front of the operator').toBe(true);
  });
}, 180_000);
