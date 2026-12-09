// These device stories fill and evict the trace cache while the session is
// open. Preseeding history before opening exercises bounded history loading
// instead. Once live arrivals fill the per-channel cache in
// `pwa/src/cache.ts`, each arrival replaces older records and must preserve a
// scrolled-back reading position.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { HISTORY_WINDOW_ROWS } from '../../src/model/history.js';
import { testWindow } from '../helpers/test-window.js';

// Vitest timeouts can leave `deviceStory` awaiting without running its
// `finally`. Keep this independent teardown. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** Read the first row crossing the trace pane’s top edge. Evicting rows above
 * the viewport can move the visible text while `scrollTop` stays unchanged, so
 * offset-only assertions miss the reported failure. */
async function readingAtTop(screen: Screen): Promise<string> {
  return screen.page.$eval('[data-tail]', (el) => {
    const pane = el as HTMLElement;
    const edge = pane.getBoundingClientRect().top;
    for (const row of Array.from(pane.querySelectorAll('[data-key]'))) {
      // A bottom exactly at the edge means the row is already scrolled past. Use a
      // 1px margin to avoid unstable classification from subpixel geometry.
      if (row.getBoundingClientRect().bottom > edge + 1) return (row.textContent ?? '').slice(0, 60);
    }
    return '(nothing)';
  });
}

/** The first row’s `data-key` includes its frame sequence. A changed key proves
 * front eviction occurred. Otherwise the story could pass by testing append
 * only. */
async function oldestRowKey(screen: Screen): Promise<string> {
  return screen.page.$eval(
    '[data-tail]', (el) => (el.querySelector('[data-key]')?.getAttribute('data-key') ?? '(none)'),
  );
}

runIf('a reader scrolled back holds their place while the cache turns over', async () => {
  await deviceStory('live-trace-turnover', async (stack, screen) => {
    const modelId = await stack.startResident('flood');
    await screen.open();
    await screen.tap('flood');

    // Send one `say-a-lot` command to produce 600 numbered records in an already
    // subscribed channel. Six hundred separate `emitRecord` calls would add
    // unpaced, unconfirmed round trips.
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    await screen.waitForText('record-600', 60_000);
    // The flood can still be rendering when `record-600` appears. Wait for the
    // closing reply and bottom pin before measuring the settled tail.
    await screen.waitForText('echo: say-a-lot', 60_000);
    await screen.waitFor(async () => screen.page.$eval('[data-tail]', (el) => {
      const e = el as HTMLElement;
      return e.scrollHeight - e.scrollTop - e.clientHeight < 8;
    }), 'the tail to be pinned beneath the last record');

    const held = await screen.page.locator('[data-tail] > [data-history-row]').count();
    expect(held).toBe(HISTORY_WINDOW_ROWS);

    // Position by script because this layer has no touch-drag primitive. See
    // `scrollBy` in `screen.ts`. The assertions concern preservation of that
    // position, not the input used to reach it.
    const readingPosition = await screen.page.$eval('[data-tail]', (el) => {
      const reserve = el.querySelector('[data-history-spacer]')?.getBoundingClientRect().height ?? 0;
      const travel = Math.max(0, el.scrollHeight - el.clientHeight - reserve);
      return Math.round(reserve + travel * 0.4);
    });
    await screen.page.$eval('[data-tail]', (el, top) => { (el as HTMLElement).scrollTop = top; }, readingPosition);
    // Wait for the next frame to dispatch scroll and apply the app’s reaction.
    await screen.nextFrame();

    const readingBefore = await readingAtTop(screen);
    const oldestBefore = await oldestRowKey(screen);
    expect(readingBefore).toContain('record-');

    // With a full cache, an arriving record evicts an older record. Measure
    // whether that update rebuilds the entire tail once per record.
    const rebuilt = await screen.countRebuilds('[data-tail]', async () => {
      await stack.emitRecord(modelId, 'one more while the reader is scrolled back');
      await screen.waitForText('one more while the reader is scrolled back', 30_000);
    });
    // A zero count would mean the observer measured no update. One message adds
    // two records and evicts one or two, so mutations must remain a few nodes and
    // must not scale with `held`.
    expect(rebuilt).toBeGreaterThan(0);
    expect(rebuilt).toBeLessThan(20);
    expect(rebuilt).toBeLessThan(held);

    // Check front eviction explicitly: an implementation that never evicts could
    // otherwise pass the append-cost assertions.
    expect(await oldestRowKey(screen)).not.toBe(oldestBefore);

    // Five messages paced at one-second intervals exercise repeated arrivals, each
    // evicting an older pair of records.
    for (let i = 0; i < 5; i += 1) {
      await stack.emitRecord(modelId, `drip ${i}`);
      await testWindow(1000, 'the pace a working resident speaks at');
    }
    await screen.waitForText('echo: drip 4', 30_000);
    await screen.nextFrame();

    // Visible text must stay at the same reading position. In the reported failure
    // `scrollTop` stayed unchanged while the conversation moved ten records
    // upward.
    expect(await readingAtTop(screen)).toBe(readingBefore);
    await screen.shot('reader-held-place');

    // Reject a repair that pins the reader to either end instead of preserving the
    // interior reading position.
    const where = await screen.page.$eval('[data-tail]', (el) => {
      const e = el as HTMLElement;
      return { top: e.scrollTop, fromBottom: e.scrollHeight - e.scrollTop - e.clientHeight };
    });
    expect(where.top).toBeGreaterThan(100);
    expect(where.fromBottom).toBeGreaterThan(100);
  });
}, 300_000);
