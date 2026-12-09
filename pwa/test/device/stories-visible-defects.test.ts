// Acceptance pictures for the visible-defects round, taken at the Home Screen
// app's size (414x896) from the real triggers: a Stop, a refused Pick up or
// Stop with the link held down, and a Remove from the session screen. Each
// story takes its picture of the full screen and asserts what the picture
// shows.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, never
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, linkHoldInit, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const NOT_DELIVERED = 'Not delivered. Try again.';
const FIELD = '[data-chat]';

async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.open({ viewport: { width: 414, height: 896 } });
  await screen.waitForSelector(`[data-resident-open="${modelId}"]`);
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
}

async function stopStopped(stack: Stack, screen: Screen, modelId: string): Promise<void> {
  await screen.waitForSelector('[data-stop]');
  await screen.slide('[data-stop]');
  await expect.poll(() => stack.registryState(modelId), { timeout: 30_000 }).toBe('stopped');
  await screen.waitForSelector('[data-stop-result="stopped"]');
}

runIf('the green Stop line shows, then goes after its lifetime', async () => {
  await deviceStory('visible-defects-stop-line', async (stack, screen) => {
    const modelId = await stack.startResident('lambda');
    await openSession(screen, modelId);
    await stopStopped(stack, screen, modelId);
    // The picture is of the settled screen: Pick up has replaced Stop.
    await screen.waitForSelector('[data-pick-up]');
    expect(await screen.text()).toContain('Stopped');
    await screen.shot('stop-line-shown');
    // The app's own lifetime is the signal: no override reaches a built page,
    // so the wait outlasts the default instead of shortening it.
    await screen.waitFor(async () => (await screen.count('[data-stop-result]')) === 0,
      'the green Stop line to go on its own', 30_000);
    await screen.nextFrame();
    await screen.shot('stop-line-gone');
  });
}, 120_000);

runIf('Pick up with no link keeps the words and says so, and Stop with no link says so', async () => {
  await deviceStory('visible-defects-no-link', async (stack, screen) => {
    const modelId = await stack.startResident('omega');
    await openSession(screen, modelId);
    await stopStopped(stack, screen, modelId);
    await screen.waitForSelector('[data-pick-up]');

    await screen.takeLinkDown();
    await screen.type(FIELD, 'Check the totals again');
    await screen.page.locator('[data-pick-up]').tap();
    await screen.waitForSelector('[data-resume-status="not-sent"]');
    expect(await screen.page.locator('[data-resume-status="not-sent"]').innerText()).toContain(NOT_DELIVERED);
    expect(await screen.page.locator(FIELD).inputValue(), 'the words are still in the composer')
      .toBe('Check the totals again');
    expect(stack.registryState(modelId), 'nothing left the phone').toBe('stopped');
    await screen.assertNoOverflow();
    await screen.shot('pick-up-not-delivered');

    await screen.restoreLink();
    await screen.page.locator('[data-pick-up]').tap();
    await screen.waitForSelector('[data-session][data-mode="running"]');
    await screen.waitForSelector('[data-stop]');

    await screen.takeLinkDown();
    await screen.slide('[data-stop]');
    await screen.waitForSelector('[data-stop-status="not-sent"]');
    expect(await screen.page.locator('[data-stop-status="not-sent"]').innerText()).toContain(NOT_DELIVERED);
    expect(stack.registryState(modelId), 'no stop left the phone').toBe('running');
    await screen.assertNoOverflow();
    await screen.shot('stop-not-delivered');
    await screen.restoreLink();
  }, {}, { initScript: linkHoldInit });
}, 180_000);

runIf('Remove from the session screen lands on the landing with the row gone', async () => {
  await deviceStory('visible-defects-remove', async (stack, screen) => {
    const modelId = await stack.startResident('sigma');
    await openSession(screen, modelId);
    await stopStopped(stack, screen, modelId);
    await screen.waitForSelector('[data-session-remove]');
    await screen.page.locator('[data-session-remove]').tap();
    await screen.waitForSelector('[data-confirm-forget]');
    await screen.page.locator('[data-confirm-yes]').tap();
    await screen.waitFor(async () => (await screen.count('[data-session]')) === 0,
      'the session screen to give way to the landing');
    await screen.waitForSelector('[data-link-state]');
    await screen.waitFor(async () => (await screen.count(`[data-resident-open="${modelId}"]`)) === 0
      && (await screen.count(`[data-resident="${modelId}"]`)) === 0, 'the removed row to leave the landing');
    await screen.nextFrame();
    await screen.shot('removed-landing');
  });
}, 120_000);
