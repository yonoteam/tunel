// The document root never scrolls; `#app` is the one scroller. Measured in
// real WebKit at iPhone metrics, scrolling with the keyboard idiom
// (`Screen.scrollBy`) the rest of this layer uses. WebKit-on-Linux has no
// rubber band, so the quantity is the document's own scroll position, which
// is what the band is made of. A pass is `confirmed in simulator (WebKit,
// iPhone metrics)`, not `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// How much taller the content is than the window, whichever of the document
// or `#app` is holding it, so the precondition reads the same before and
// after the fix.
function contentOverflow(page: Page): Promise<number> {
  return page.evaluate(() => {
    const app = document.getElementById('app')!;
    return Math.max(document.documentElement.scrollHeight, app.scrollHeight) - window.innerHeight;
  });
}

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Operator, 2026-10-25: "one can scroll ip and down in the landing page … and
// the landing page can still move up or down, showing dark parts (presumably
// “behind” the interface)."
// Quantity: the document's scroll position (must stay 0) while the inner list
// scrolls. A short viewport makes a few residents overflow.
runIf('dragging on the landing moves the list, never the page', async () => {
  await deviceStory('landing-scroll-list', async (stack, screen) => {
    for (const name of ['alpha', 'bravo', 'charlie', 'delta']) await stack.startResident(name);
    await screen.open();
    await screen.resize(390, 420);
    await screen.waitForSelector('[data-open-settings]');
    await screen.waitForSelector('[data-resident-open]');
    const overflow = await contentOverflow(screen.page);
    expect(overflow, 'the landing must overflow for this to measure anything').toBeGreaterThan(0);
    await screen.scrollBy('#app', 400);
    expect(await screen.page.evaluate(() => window.scrollY)).toBe(0);
    expect(await screen.page.evaluate(() => document.documentElement.scrollTop)).toBe(0);
    expect(await screen.page.evaluate(() => document.getElementById('app')!.scrollTop)).toBeGreaterThan(0);
    await screen.shot('landing-scrolled', { fullPage: false });
  });
}, 120_000);

// Same operator words. Settings is the other long screen.
runIf('settings scrolls inside the app, not the page', async () => {
  await deviceStory('landing-scroll-settings', async (_stack, screen) => {
    await screen.open();
    await screen.resize(390, 360);
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings-group="weekly-limits"]');
    const overflow = await contentOverflow(screen.page);
    expect(overflow, 'settings must overflow for this to measure anything').toBeGreaterThan(0);
    await screen.scrollBy('#app', 400);
    expect(await screen.page.evaluate(() => window.scrollY)).toBe(0);
    expect(await screen.page.evaluate(() => document.documentElement.scrollTop)).toBe(0);
    expect(await screen.page.evaluate(() => document.getElementById('app')!.scrollTop)).toBeGreaterThan(0);
    await screen.shot('settings-scrolled', { fullPage: false });
  });
}, 120_000);

// Operator, 2026-10-27: "the colours are different (lighter) from the black
// background".
// Quantity: computed background of <html> per colour scheme.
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
