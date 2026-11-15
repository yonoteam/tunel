// A model's formatted reply, and the thinking gears, measured in real WebKit.
//
// Operator, verbatim: "change those messages to a little animation of two
// engines rotating in just above the text-box on the right" and "the messages
// that the agents send tend to be in markdown. However, tunel displays them
// plainly and reading the tables the agents make is difficult."
//
// jsdom measures no layout, so three things are proven only here: that a table
// wider than the bubble scrolls inside the bubble on a 320px phone instead of
// widening the page; that the gears occupy a box while the model thinks and
// none once the reply lands; and that Settings' "?" opens its line.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const GEARS = '.composer [data-thinking]';

/** The gears' laid-out box. A hidden element has none, which is the claim. */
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

    // The control plane acks a launch before the shim has dialled in, and a
    // message in that window is refused; ask again until one is answered.
    for (let attempt = 1; ; attempt += 1) {
      try {
        await stack.emitRecord(modelId, 'still there');
        await screen.waitForText('echo: still there', 4_000);
        break;
      } catch (e) {
        if (attempt >= 8) throw e;
      }
    }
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
      formatMessages: "Shows tables, lists and headings in the model's messages.",
      thinkingAnimation: 'Turning gears above the message box while the model thinks.',
    };
    // At 320 first, then 390: each "?" opens its line and closes it again, so
    // the second width starts from the same closed state.
    for (const width of [320, 390]) {
      await screen.resize(width, 844);
      for (const [key, words] of Object.entries(lines)) {
        const line = screen.page.locator(`[data-display-help-line="${key}"]`);
        expect(await line.isVisible(), `${key} at ${width}: closed to start`).toBe(false);
        const q = screen.page.locator(`[data-display-help="${key}"]`);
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
