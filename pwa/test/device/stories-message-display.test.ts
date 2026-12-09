// Replace content-free thinking messages with two rotating gears just above the
// composer's right side. Replies commonly contain Markdown, but plain rendering made
// their tables difficult to read. Render Markdown so those tables remain readable.
// Measure table overflow and thinking-indicator geometry in WebKit. A table
// wider than its bubble must scroll internally at 320px without widening the page.
// The thinking indicator must occupy space only while the model is thinking.
// Also check that each Conversation help button opens its explanation.
// The jsdom tests cannot measure layout. A pass is `confirmed in simulator
// (WebKit, iPhone metrics)`, not `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const GEARS = '.composer [data-thinking]';

// A hidden thinking indicator must occupy no layout space.
async function gearsBox(screen: Screen): Promise<{ width: number; height: number }> {
  return screen.page.evaluate((sel) => {
    const r = (document.querySelector(sel) as HTMLElement).getBoundingClientRect();
    return { width: r.width, height: r.height };
  }, GEARS);
}

async function pageWidths(screen: Screen): Promise<{ scroll: number; inner: number }> {
  return screen.page.evaluate(() => ({
    scroll: document.documentElement.scrollWidth, inner: window.innerWidth,
  }));
}

async function tableWidths(screen: Screen): Promise<{ scroll: number; client: number }> {
  return screen.page.evaluate(() => {
    const t = document.querySelector('.tline.is-model .tbubble .md-table') as HTMLElement;
    return { scroll: t.scrollWidth, client: t.clientWidth };
  });
}

runIf('a Codex table reply scrolls inside its bubble, and the gears come and go', async () => {
  await deviceStory('message-display', async (stack, screen) => {
    await screen.open();
    await screen.resize(320, 700);
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill('display-codex');
    await page.locator('[data-new-dir]').fill('display-codex');
    await page.locator('[data-harness="codex"]').tap();
    await page.locator('[data-create-launch]').tap();
    await screen.waitForSelector('[data-chat]', 30_000);
    const modelId = (await page.locator('[data-session]').getAttribute('data-session'))!;

    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'still there');
    await screen.waitForText('echo: still there');
    expect((await gearsBox(screen)).height, 'no gears while idle').toBe(0);

    await stack.emitRecord(modelId, 'think-slowly');
    await screen.waitFor(async () => (await gearsBox(screen)).height > 0, 'the gears have a box', 20_000);
    const turning = await gearsBox(screen);
    expect(turning.width).toBeGreaterThan(0);
    expect(await page.locator(GEARS).getAttribute('aria-label')).toBe('Thinking');
    await screen.shot('gears-turning-320x700', { fullPage: false });
    await screen.shot('gears-closeup-320x700', { of: GEARS });

    await stack.emitRecord(modelId, 'answer-with-a-wide-table');
    await screen.waitForSelector('.tline.is-model .tbubble .md-table', 20_000);
    await screen.waitFor(async () => {
      const b = await gearsBox(screen);
      return b.width === 0 && b.height === 0;
    }, 'the gears are put away', 10_000);

    const narrow = await pageWidths(screen);
    expect(narrow.scroll, 'the page does not scroll sideways at 320').toBeLessThanOrEqual(narrow.inner);
    const t320 = await tableWidths(screen);
    expect(t320.scroll, 'the table is wider than its bubble and scrolls inside it').toBeGreaterThan(t320.client);
    await screen.shot('table-reply-320x700', { fullPage: false });

    await screen.resize(390, 844);
    const wide = await pageWidths(screen);
    expect(wide.scroll, 'the page does not scroll sideways at 390').toBeLessThanOrEqual(wide.inner);
    await screen.shot('table-reply-390x844', { fullPage: false });
  });
}, 150_000);

runIf('Settings: the "?" beside each Conversation switch opens its line', async () => {
  await deviceStory('message-display-settings', async (_stack, screen) => {
    await screen.open();
    await screen.resize(390, 844);
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings-group="conversation"]');
    const lines: Record<string, string> = {
      formatMessages: "Shows tables, lists and headings in the model’s messages.",
      thinkingAnimation: 'Shows turning gears above the message box while the model thinks.',
    };
    // Close each help line after measuring at 320px so the 390px check starts closed.
    // Leave the lines open at 390px for the screenshot.
    for (const width of [320, 390]) {
      await screen.resize(width, 844);
      for (const [key, words] of Object.entries(lines)) {
        const line = screen.page.locator(`[data-setting-row="${key}"] [data-help-text]`);
        expect(await line.isVisible(), `${key} at ${width}: closed to start`).toBe(false);
        const q = screen.page.locator(`[data-setting-row="${key}"] [data-help]`);
        expect((await q.boundingBox())!.height, `${key} at ${width}: the ? is a 44px target`).toBeGreaterThanOrEqual(44);
        await q.tap();
        expect(await line.isVisible(), `${key} at ${width}: the tap opens its line`).toBe(true);
        expect(await line.innerText()).toBe(words);
        await screen.assertNoOverflow();
        if (width === 320) await q.tap();
      }
    }
    await screen.shot('settings-conversation-390x844', { fullPage: false });
  });
}, 90_000);
