import { afterEach, expect, test } from 'vitest';
import { ACTION_TIMEOUT, deviceReady, deviceStory, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { installDeviceDictationMedia } from './fake-dictation-media.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('live dictation fits and captures a genuine WebKit pointer at iPhone metrics', async () => {
  await deviceStory('dictation-simulator', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await screen.page.locator('[data-chat]').waitFor({ timeout: ACTION_TIMEOUT });

    const send = await screen.box('[data-send]');
    const mic = await screen.box('[data-dictate]');
    expect(mic.x).toBeGreaterThanOrEqual(send.x + send.width - 1);
    expect(mic.width).toBeGreaterThanOrEqual(52);
    expect(mic.height).toBeGreaterThanOrEqual(52);
    await screen.assertNoOverflow();

    await screen.page.locator('[data-chat]').fill('Please compare /srv/old/result with the equation later.');
    await screen.page.locator('[data-chat]').evaluate((node) => {
      const input = node as HTMLTextAreaElement;
      input.setSelectionRange('Please compare '.length, 'Please compare /srv/old/result'.length);
    });
    await screen.page.evaluate(() => {
      const calls: number[] = [];
      const original = HTMLElement.prototype.setPointerCapture;
      HTMLElement.prototype.setPointerCapture = function (id: number) {
        calls.push(id); original.call(this, id);
      };
      (window as unknown as { __dictationCaptureCalls: number[] }).__dictationCaptureCalls = calls;
    });

    await screen.page.mouse.move(mic.x + mic.width / 2, mic.y + mic.height / 2);
    await screen.page.mouse.down();
    expect(await screen.page.locator('[data-dictate]').getAttribute('data-recording')).toBeNull();
    await screen.page.evaluate(() =>
      (window as unknown as { __dictationMedia: { release?: () => void } }).__dictationMedia.release?.());
    await screen.page.locator('[data-dictate][data-recording]').waitFor({ timeout: ACTION_TIMEOUT });
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared');
    const liveGeometry = await screen.page.evaluate(() => {
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const label = document.querySelector('[data-send] .slider-label') as HTMLElement;
      const mic = document.querySelector('[data-dictate]') as HTMLElement;
      const actionRow = document.querySelector('[data-composer-actions]') as HTMLElement;
      const box = (node: HTMLElement) => {
        const rect = node.getBoundingClientRect();
        return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom,
          width: rect.width, height: rect.height };
      };
      return {
        text: status.textContent,
        status: box(status), label: box(label), mic: box(mic), actionRow: box(actionRow),
        clientHeight: status.clientHeight, scrollHeight: status.scrollHeight,
      };
    });
    expect(liveGeometry.text).toBe('Listening…');
    expect(liveGeometry.actionRow.height).toBeCloseTo(52, 0);
    expect(liveGeometry.status.left).toBeGreaterThanOrEqual(liveGeometry.actionRow.left);
    expect(liveGeometry.status.right).toBeLessThanOrEqual(liveGeometry.mic.left);
    expect(liveGeometry.status.bottom).toBeLessThanOrEqual(liveGeometry.label.top + 1);
    expect(liveGeometry.scrollHeight).toBeLessThanOrEqual(liveGeometry.clientHeight + 1);
    await screen.shot('partial-before-release');

    await screen.page.mouse.move(mic.x - 80, mic.y - 80, { steps: 4 });
    await screen.page.mouse.up();
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared equals r squared');
    expect(await screen.page.locator('[data-dictate]').getAttribute('data-recording')).toBeNull();
    const captures = await screen.page.evaluate(() =>
      (window as unknown as { __dictationCaptureCalls: number[] }).__dictationCaptureCalls);
    expect(captures.length).toBeGreaterThan(0);
    const settledGeometry = await screen.page.evaluate(() => {
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const row = document.querySelector('[data-composer-actions]') as HTMLElement;
      return { statusHeight: status.getBoundingClientRect().height, rowHeight: row.getBoundingClientRect().height };
    });
    expect(settledGeometry.statusHeight).toBe(0);
    expect(settledGeometry.rowHeight).toBeCloseTo(52, 0);
    await screen.assertNoOverflow();
    await screen.shot('final-after-release');
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia });
}, 180_000);

// Operator, 2026-10-25: "Sometimes, when tapping the audio button (the microphone), the screen
// moves down (usually when the keyboard is visible) showing the same black background."
// Quantity: document.activeElement across press and release, and readOnly while recording.
runIf('pressing and releasing the microphone leaves the composer focused', async () => {
  await deviceStory('dictation-focus', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await screen.page.locator('[data-chat]').waitFor({ timeout: ACTION_TIMEOUT });
    await screen.page.locator('[data-chat]').fill('draft');
    await screen.page.locator('[data-chat]').focus();
    const focused = () => screen.page.evaluate(() => document.activeElement?.hasAttribute('data-chat') === true);
    expect(await focused()).toBe(true);

    const mic = await screen.box('[data-dictate]');
    await screen.page.mouse.move(mic.x + mic.width / 2, mic.y + mic.height / 2);
    await screen.page.mouse.down();
    expect(await focused()).toBe(true);
    await screen.page.evaluate(() =>
      (window as unknown as { __dictationMedia: { release?: () => void } }).__dictationMedia.release?.());
    await screen.page.locator('[data-dictate][data-recording]').waitFor({ timeout: ACTION_TIMEOUT });
    expect(await focused()).toBe(true);
    expect(await screen.page.locator('[data-chat]').evaluate((n) => (n as HTMLTextAreaElement).readOnly)).toBe(false);

    await screen.page.mouse.up();
    expect(await focused()).toBe(true);
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared equals r squared');
    expect(await focused()).toBe(true);
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia });
}, 180_000);
