// Keep the document root stationary while the screen's body scrolls. WebKit-on-Linux
// has no rubber-band overscroll, so these keyboard-scroll tests measure only
// document position. A pass is `confirmed in simulator (WebKit, iPhone metrics)`,
// not `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// The one body that scrolls below the bar, on the conversation's column.
const BODY = '#app > .session-column > .screen-body';

// Measure overflow whichever element contains it, so the precondition also
// holds if a regression moves scrolling from the body to `#app` or the document.
function contentOverflow(page: Page): Promise<number> {
  return page.evaluate((body) => {
    const app = document.getElementById('app')!;
    const b = document.querySelector(body);
    return Math.max(
      Math.max(document.documentElement.scrollHeight, app.scrollHeight) - window.innerHeight,
      b ? b.scrollHeight - b.clientHeight : 0,
    );
  }, BODY);
}

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Scrolling the landing up and down moved the page and exposed dark areas outside
// the interface. Only the resident list should scroll.
// A short viewport forces list overflow while document scroll must stay zero.
runIf('dragging on the landing moves the list, never the page', async () => {
  await deviceStory('landing-scroll-list', async (stack, screen) => {
    for (const name of ['alpha', 'bravo', 'charlie', 'delta']) await stack.startResident(name);
    await screen.open();
    await screen.resize(390, 420);
    await screen.waitForSelector('[data-open-settings]');
    await screen.waitForSelector('[data-resident-open]');
    const overflow = await contentOverflow(screen.page);
    expect(overflow, 'the landing must overflow for this to measure anything').toBeGreaterThan(0);
    await screen.scrollBy(BODY, 400);
    expect(await screen.page.evaluate(() => window.scrollY)).toBe(0);
    expect(await screen.page.evaluate(() => document.documentElement.scrollTop)).toBe(0);
    expect(await screen.page.evaluate((body) => document.querySelector(body)!.scrollTop, BODY)).toBeGreaterThan(0);
    await screen.shot('landing-scrolled', { fullPage: false });
  });
}, 120_000);

// Settings also overflows and must keep scrolling inside its body.
runIf('settings scrolls inside the app, not the page', async () => {
  await deviceStory('landing-scroll-settings', async (_stack, screen) => {
    await screen.open();
    await screen.resize(390, 360);
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings-group="weekly-limits"]');
    const overflow = await contentOverflow(screen.page);
    expect(overflow, 'settings must overflow for this to measure anything').toBeGreaterThan(0);
    await screen.scrollBy(BODY, 400);
    expect(await screen.page.evaluate(() => window.scrollY)).toBe(0);
    expect(await screen.page.evaluate(() => document.documentElement.scrollTop)).toBe(0);
    expect(await screen.page.evaluate((body) => document.querySelector(body)!.scrollTop, BODY)).toBeGreaterThan(0);
    await screen.shot('settings-scrolled', { fullPage: false });
  });
}, 120_000);

// The area outside the app appeared lighter than its black background.
// Match that area to the app background.
// Check the computed root background in both colour schemes.
runIf("what shows behind the app is the app's own ground in each scheme", async () => {
  await deviceStory('landing-scroll-ground', async (_stack, screen) => {
    await screen.open();
    await screen.waitForSelector('[data-open-settings]');
    const bg = () => screen.page.evaluate(() => getComputedStyle(document.documentElement).backgroundColor);
    await screen.page.emulateMedia({ colorScheme: 'light' });
    expect(await bg()).toBe('rgb(231, 234, 229)');
    await screen.page.emulateMedia({ colorScheme: 'dark' });
    expect(await bg()).toBe('rgb(10, 18, 17)');
  });
}, 120_000);
