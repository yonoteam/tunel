// The one ? (`helpButton`) at the Home Screen app's size (414×896), in
// WebKit: on the compaction sheet, the Deploy key section, the launch
// panel's Coordinator row and beside a too-long device name, the ring is a
// 44px target at the right end of the first row of what it explains, its
// right edge on that box's content edge, with a 22px ring. The deploy-key
// PIN box's placeholder is measured to fit inside the box.
// Mutations: `.help-btn` margin-right:-11px (the edge check fails); the
// placeholder back to a longer sentence (the fit check fails).
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`.
import { afterEach, expect, test } from 'vitest';
import { deviceCanRun } from './prerequisites.js';
import { deviceReady, deviceStory, teardownLiveDeviceStory, type Screen } from './screen.js';

afterEach(teardownLiveDeviceStory);
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

/** Where a ? sits against the box it explains, read from the page. */
async function placement(screen: Screen, about: string, box: string): Promise<{
  width: number; height: number; ring: string; edgeGap: number; inRow: boolean; endsRow: boolean;
  onScreen: boolean;
}> {
  const q = screen.page.locator(`button[data-help="${about}"]:visible`).first();
  await q.scrollIntoViewIfNeeded();
  await screen.nextFrame();
  return q.evaluate((b, sel) => {
    const container = b.closest(sel) as HTMLElement;
    const c = container.getBoundingClientRect();
    const cs = getComputedStyle(container);
    const contentRight = c.right - parseFloat(cs.paddingRight) - parseFloat(cs.borderRightWidth);
    const r = b.getBoundingClientRect();
    const row = (b.parentElement as HTMLElement).getBoundingClientRect();
    const mid = r.top + r.height / 2;
    return {
      width: r.width, height: r.height,
      ring: getComputedStyle(b, '::after').width,
      edgeGap: Math.abs(r.right - contentRight),
      inRow: mid >= row.top - 0.5 && mid <= row.bottom + 0.5,
      endsRow: b.parentElement!.lastElementChild === b,
      onScreen: r.left >= -0.5 && r.right <= window.innerWidth + 0.5,
    };
  }, box);
}

async function expectTopRight(screen: Screen, about: string, box: string): Promise<void> {
  const p = await placement(screen, about, box);
  expect(p.width, `${about}: a 44px target`).toBeGreaterThanOrEqual(44);
  expect(p.height, `${about}: a 44px target`).toBeGreaterThanOrEqual(44);
  expect(p.ring, `${about}: a 22px ring`).toBe('22px');
  expect(p.edgeGap, `${about}: on the content edge of ${box}`).toBeLessThanOrEqual(1);
  expect(p.inRow && p.endsRow, `${about}: ends the row it shares with what it explains`).toBe(true);
  expect(p.onScreen, `${about}: inside the screen`).toBe(true);
}

runIf('every ? sits at the top right of what it explains, and the PIN box holds its placeholder', async () => {
  await deviceStory('help-placement', async (stack, screen) => {
    const modelId = await stack.startResident('helped');
    await screen.open({ viewport: { width: 414, height: 896 } });
    await screen.nextFrame();
    const page = screen.page;

    // The compaction sheet: the ring shares the heading's row.
    await page.locator(`[data-resident-open="${modelId}"]`).tap();
    await page.locator(`[data-context-gauge="${modelId}"]`).tap();
    await screen.waitForSelector(`[data-compact-sheet="${modelId}"]`);
    await expectTopRight(screen, 'Context', '.sheet');
    expect(await page.locator('.sheet .help-row').evaluate((row) => row === row.parentElement!.firstElementChild))
      .toBe(true);
    await page.locator('button[data-help="Context"]').tap();
    await screen.assertTextInsideItsBox('[data-help-text="Context"]');
    await screen.assertNoOverflow();
    await screen.shot('help-compact-sheet-open', { fullPage: false });
    await page.locator('[data-compact-no]').tap();
    await page.locator('[data-back]').first().tap();

    // Settings: the Deploy key section, the display switches and a
    // too-long device name.
    await page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings]');
    await expectTopRight(screen, 'Deploy key', '.setgrp');
    for (const about of ['Format messages', 'Thinking animation']) {
      const p = await placement(screen, about, '[data-setting-row]');
      expect(p.width >= 44 && p.height >= 44 && p.ring === '22px' && p.inRow, about).toBe(true);
    }
    await page.locator('button[data-help="Deploy key"]').tap();
    await screen.assertTextInsideItsBox('[data-help-text="Deploy key"]');
    await screen.shot('help-deploy-key-open', { fullPage: false });

    await page.locator('[data-deploy-enroll-toggle]').tap();
    const pin = page.locator('[data-deploy-enroll-pin]');
    await pin.scrollIntoViewIfNeeded();
    await screen.nextFrame();
    const fit = await pin.evaluate((input: HTMLInputElement) => {
      const cs = getComputedStyle(input);
      const ctx = document.createElement('canvas').getContext('2d')!;
      ctx.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
      const spacing = parseFloat(cs.letterSpacing) || 0;
      const text = ctx.measureText(input.placeholder).width + spacing * input.placeholder.length;
      const room = input.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
      return { text, room, fontSize: parseFloat(cs.fontSize) };
    });
    expect(fit.fontSize, 'the PIN box keeps the 16px that prevents iOS focus zoom').toBeGreaterThanOrEqual(16);
    expect(fit.text, `the placeholder (${fit.text}px) fits the PIN box (${fit.room}px)`).toBeLessThanOrEqual(fit.room);
    expect(await page.locator('[data-deploy-enroll-form] [data-help]').count(), 'no second ? in the set-up').toBe(0);
    await screen.shot('help-pin-placeholder', { fullPage: false });
    await page.locator('[data-deploy-enroll-cancel]').tap();

    await page.locator('[data-rename]').scrollIntoViewIfNeeded();
    await page.locator('[data-rename]').tap();
    await page.locator('[data-rename-input]').fill('y'.repeat(40));
    await page.locator('[data-rename-save]').tap();
    await screen.waitForSelector('[data-rename-editor] .help-slot:not([hidden]) button[data-help="Name"]');
    await expectTopRight(screen, 'Name', '[data-rename-editor]');
    await page.locator('[data-rename-editor] button[data-help="Name"]').tap();
    await screen.assertNoOverflow();
    await screen.shot('help-rename-too-long-open', { fullPage: false });
    await page.locator('[data-rename]').tap();
    await page.locator('[data-settings-back]').first().tap();

    // The launch panel: the ring ends the Coordinator row.
    await page.locator('[data-new-resident]').first().tap();
    await screen.waitForSelector('[data-launch-here]');
    await expectTopRight(screen, 'Coordinator', '.launch-dock');
    await page.locator('button[data-help="Coordinator"]').tap();
    await screen.assertTextInsideItsBox('[data-help-text="Coordinator"]');
    await screen.assertNoOverflow();
    await screen.shot('help-coordinator-open', { fullPage: false });
  });
}, 120_000);
