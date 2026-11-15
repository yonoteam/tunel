// The launch composition, measured — real WebKit at real iPhone metrics,
// against the same real `tunneld`/`tunel-cp` stack the walkthrough boots.
// These geometry assertions exercise the actual ordered form: optional name,
// harness, coordinator, optional help, and final launch actions. jsdom reports zero for geometric measurements.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`: safe-area insets, Web Push and the real iOS keyboard
// are outside what this harness can see at all (`README.md` in this
// directory).
import { test, expect, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and any resident the story started on every timeout.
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
  '[data-launch-help]',
  '[data-launch-here]',
  '[data-new-dir]',
  '[data-create-launch]',
];

/** Fails unless the control is a finger target and wholly inside the phone.
 *
 *  Size alone is a state a control passes in while being unreachable: 44px
 *  wide with its right edge past the bezel is a control nobody can tap, and
 *  the same is true of a sheet that renders below the fold. Both halves are
 *  asserted for that reason, which is also why this takes the viewport from
 *  the page rather than from `IPHONE`'s nominal numbers — the page is what
 *  the finger meets. */
async function assertFingerTarget(screen: Screen, selector: string): Promise<void> {
  // The inline composition is deliberately scrollable on a short phone: a
  // resident can reach the final action after reviewing the required choices
  // rather than being forced into a second chooser. Measure after the same
  // scroll the browser's tap actionability path would perform.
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
    // A resident already in the browse root, so the picker is measured with a
    // listing in it rather than empty: the folder row, the occupancy count
    // and the launch dock are all on screen at once, which is the state the
    // operator sees and the one that can push something off the side.
    await stack.startResident('alpha');
    await screen.open();

    // The way in. A locator tap, not `Screen.tap`: its actionability check
    // requires *this* element to be the one that receives the event, which is
    // the check standing between "present, wired and inert" and a green test.
    await screen.waitForSelector('[data-new-resident]');
    await screen.page.locator('[data-new-resident]').first().tap();

    // `[data-launch-here]` is drawn only once the server's first listing has
    // come back — before that the screen is the picker's loading state, with
    // no launch controls on it at all.
    await screen.waitForSelector('[data-launch-here]');
    await screen.page.locator('[data-dir="alpha"] .rowhit').tap();
    await screen.waitForSelector('[data-occupied-warning]');
    await screen.type('[data-resident-name]', 'picker-test');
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
    expect(await screen.page.locator('[data-launch-help-content]').isHidden()).toBe(true);
    expect(await screen.page.locator('[data-launch-consent]').count()).toBe(0);

    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      // The inline form scrolls on an iPhone-height viewport. Capture the
      // final action and its consequence at the real phone viewport; the
      // selected choices and required name are captured separately above.
      await screen.shot(`launch-final-action-${colorScheme}`, { fullPage: false });
    }

    await screen.page.locator('[data-resident-name]').scrollIntoViewIfNeeded();
    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      await screen.shot(`launch-choices-${colorScheme}`, { fullPage: false });
    }

    await screen.page.locator('[data-launch-help]').tap();
    expect(await screen.page.locator('[data-launch-help]').getAttribute('aria-expanded')).toBe('true');
    expect(await screen.page.locator('[data-launch-help-content]').isVisible()).toBe(true);
    await screen.page.locator('[data-launch-help]').tap();
    expect(await screen.page.locator('[data-launch-here]').isDisabled()).toBe(false);
    for (const colorScheme of ['light', 'dark'] as const) {
      await screen.page.emulateMedia({ colorScheme });
      const finalAction = screen.page.locator('[data-launch-here]');
      await finalAction.scrollIntoViewIfNeeded();
      expect(await finalAction.isVisible(), 'the enabled final action is visible without a follow-up choice').toBe(true);
      expect(await finalAction.isDisabled()).toBe(false);
      await screen.shot(`launch-ready-${colorScheme}`, { fullPage: false });
    }

    // Launch here is the final action: the inline choices are already visible
    // and no second choice surface interrupts it.
    await screen.page.locator('[data-launch-here]').first().tap();

    // The session screen, not merely a disabled control changing state. The launch
    // spawns a real unit and waits on its ack, so this is slower than an
    // in-page action and carries its own bound.
    await screen.waitForSelector('[data-chat]', 60_000);
    const modelId = await screen.page.locator('[data-session]').first().getAttribute('data-session');
    expect(modelId, 'the launched session carries the id the control plane assigned it').toBeTruthy();
    const registry = JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as Record<string, { name?: string }>;
    const launchedId = Object.entries(registry).find(([, row]) => row.name === 'picker-test')?.[0];
    expect(launchedId, 'the accepted launch is present in the control-plane registry').toBeTruthy();
    expect(modelId, 'the open conversation is the resident accepted by that launch').toBe(launchedId);
    // `sessionTitle` intentionally shows basename(dir), falling back to the id
    // only before the first activity row arrives. Do not assert against that
    // transient placeholder; wait for the stable workspace title instead.
    await screen.page.waitForFunction(
      () => document.querySelector('[data-session-title]')?.textContent === 'alpha',
      undefined,
      { timeout: 15_000 },
    );
    expect(await screen.page.locator('[data-session-title]').innerText()).toBe('alpha');

    await screen.shot('launched-session');
  });
}, 180_000);
