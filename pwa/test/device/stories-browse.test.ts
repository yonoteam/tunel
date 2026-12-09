// Measure the ordered launch form in WebKit at iPhone metrics against the
// walkthrough’s real daemon stack: optional name, harness, coordinator,
// optional help and final actions. jsdom cannot measure this geometry.
//
// A pass is confirmed in simulator (WebKit, iPhone metrics). Safe-area insets,
// Web Push and the real iOS keyboard remain outside the harness. See
// `README.md`.
import { test, expect, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { LAUNCH_WORDS } from '../../src/views/browse.js';

// Vitest timeouts can leave `deviceStory` awaiting without running its
// `finally`. This hook stops `tunneld`, `tunel-cp` and any residents on that
// path. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const LAUNCH_CONTROLS = [
  '[data-resident-name]',
  '[data-harness="claude-code"]',
  '[data-harness="codex"]',
  '[data-coordinator]',
  '[data-help="Coordinator"]',
  '[data-launch-here]',
  '[data-new-dir]',
  '[data-create-launch]',
];

/** A 44px control can still be unreachable beyond the viewport. Check size and
 * containment using the page’s current viewport rather than the nominal
 * `IPHONE` dimensions. */
async function assertFingerTarget(screen: Screen, selector: string): Promise<void> {
  // The inline form scrolls on short screens so final actions remain reachable
  // after reviewing choices. Measure after the scroll that locator actionability
  // would perform.
  await screen.page.locator(selector).first().scrollIntoViewIfNeeded();
  const box = await screen.box(selector);
  expect(box.height, `${selector} is a finger target`).toBeGreaterThanOrEqual(44);
  expect(box.width, `${selector} is a finger target`).toBeGreaterThanOrEqual(44);
  const viewport = screen.page.viewportSize()!;
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`)
    .toBeLessThanOrEqual(viewport.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`)
    .toBeLessThanOrEqual(viewport.height + 0.5);
}

runIf('the launch choices are reachable, finger-sized, and launch directly', async () => {
  await deviceStory('launch-composition', async (stack, screen) => {
    // Include a real folder listing and occupancy count when measuring the launch
    // form so an empty picker cannot conceal overflow.
    await stack.startResident('alpha');
    await screen.open();

    // Locator actionability checks that the launch button receives the tap,
    // rejecting a present but blocked control.
    await screen.waitForSelector('[data-new-resident]');
    await screen.page.locator('[data-new-resident]').first().tap();

    // The first server listing must arrive before `[data-launch-here]` appears.
    // The loading picker has no launch controls.
    await screen.waitForSelector('[data-launch-here]');
    await screen.page.locator('[data-dir="alpha"] .rowhit').tap();
    await screen.page.locator('[data-crumb][aria-current="page"]', { hasText: 'alpha' }).waitFor();
    expect(await screen.page.locator('[data-occupied-warning]').count(),
      'the picker draws no warning about an occupied folder').toBe(0);
    await screen.type('[data-resident-name]', 'picker-test');
    expect(await screen.page.locator('[data-launch-harness-hint]').innerText(),
      'nothing is said before the tap').toBe('');
    // force: Playwright treats aria-disabled as not actionable, but a real finger still lands.
    await screen.page.locator('[data-launch-here]').tap({ force: true });
    expect(await screen.page.locator('[data-launch-harness-hint]').innerText(),
      'the tap on Launch asks for a harness').toBe(LAUNCH_WORDS.chooseHarness);
    await screen.page.locator('[data-harness="claude-code"]').tap();
    expect(await screen.page.locator('[data-resident-name-hint]').innerText(),
      'a valid resident name needs no success caption below the already visible value').toBe('');
    expect(await screen.page.locator('[data-launch-harness-hint]').innerText(),
      'the selected radio already identifies the harness').toBe('');
    expect(await screen.page.locator('[data-launch-harness-hint]').count()).toBe(1);
    expect(await screen.page.locator('body').innerText()).not.toContain('will not prevent overwrites');
    expect(await screen.page.locator('[data-launch-here]').isDisabled(),
      'beside another resident, a harness is all the launch needs').toBe(false);
    await screen.assertNoOverflow();

    for (const selector of LAUNCH_CONTROLS) {
      await assertFingerTarget(screen, selector);
    }

    expect(await screen.text()).toContain('Name (optional)');
    expect(await screen.text()).toContain('Launch options');
    expect(await screen.page.locator('[data-harness="claude-code"]').isChecked()).toBe(true);
    expect(await screen.page.locator('[data-harness="codex"]').isDisabled()).toBe(false);
    expect(await screen.page.locator('[data-help-text="Coordinator"]').isHidden()).toBe(true);
    expect(await screen.page.locator('[data-launch-consent]').count()).toBe(0);

    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      // The inline form scrolls at iPhone height. Capture the final action and
      // consequence, then capture selected choices and the optional name separately.
      await screen.shot(`launch-final-action-${colorScheme}`, { fullPage: false });
    }

    await screen.page.locator('[data-resident-name]').scrollIntoViewIfNeeded();
    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      await screen.shot(`launch-choices-${colorScheme}`, { fullPage: false });
    }

    await screen.page.locator('[data-help="Coordinator"]').tap();
    expect(await screen.page.locator('[data-help="Coordinator"]').getAttribute('aria-expanded')).toBe('true');
    expect(await screen.page.locator('[data-help-text="Coordinator"]').isVisible()).toBe(true);
    await screen.page.locator('[data-help="Coordinator"]').tap();
    expect(await screen.page.locator('[data-launch-here]').isDisabled()).toBe(false);
    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      const finalAction = screen.page.locator('[data-launch-here]');
      await finalAction.scrollIntoViewIfNeeded();
      expect(await finalAction.isVisible(), 'the enabled final action is visible without a follow-up choice').toBe(true);
      expect(await finalAction.isDisabled()).toBe(false);
      await screen.shot(`launch-ready-${colorScheme}`, { fullPage: false });
    }

    // The reviewed inline choices must lead directly to launch without opening a
    // second chooser.
    // Every disk sample republishes the disk decision under an exclusive lock, and
    // a launch tapped inside that window is refused. Holding the shared lease from
    // before the tap until the session is on screen keeps the tap out of it.
    const release = await stack.holdDiskAdmissionLease();
    try {
      await screen.page.locator('[data-launch-here]').first().tap();

      // Wait for the launched session, not just a control state change. Starting the
      // resident and receiving its acknowledgement can take longer than an in-page
      // action.
      await screen.waitForSelector('[data-chat]', 60_000);
    } finally {
      await release();
    }
    const modelId = await screen.page.locator('[data-session]').first().getAttribute('data-session');
    expect(modelId, 'the launched session carries the id the control plane assigned it').toBeTruthy();
    const registry = JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as Record<string, { name?: string }>;
    const launchedId = Object.entries(registry).find(([, row]) => row.name === 'picker-test')?.[0];
    expect(launchedId, 'the accepted launch is present in the control-plane registry').toBeTruthy();
    expect(modelId, 'the open conversation is the resident accepted by that launch').toBe(launchedId);
    // For this independent resident, activity supplies the directory used for the
    // stable workspace title. The initial title can fall back to the resident id
    // until that data arrives. Wait for the workspace title rather than asserting
    // the transient placeholder.
    await screen.page.waitForFunction(
      () => document.querySelector('[data-session-title]')?.textContent === 'alpha',
      undefined,
      { timeout: 15_000 },
    );
    expect(await screen.page.locator('[data-session-title]').innerText()).toBe('alpha');

    await screen.shot('launched-session');
  });
}, 180_000);
