import { afterEach, expect, test } from 'vitest';
import { ACTION_TIMEOUT, deviceReady, deviceStory, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { installDeviceDictationMedia } from './fake-dictation-media.js';
import { writeFileSync } from 'node:fs';
import path from 'node:path';

afterEach(async () => { await teardownLiveDeviceStory(); });
const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('live dictation fits and records from a genuine WebKit tap at iPhone metrics, shown on the button', async () => {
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
    const restingFill = await screen.computed('[data-dictate]', 'background-color');

    await screen.page.locator('[data-chat]').fill('Please compare /srv/old/result with the equation later.');
    await screen.page.locator('[data-chat]').evaluate((node) => {
      const input = node as HTMLTextAreaElement;
      input.setSelectionRange('Please compare '.length, 'Please compare /srv/old/result'.length);
    });

    // One tap: press and lift. Lifting ends nothing.
    await screen.page.mouse.move(mic.x + mic.width / 2, mic.y + mic.height / 2);
    await screen.page.mouse.down();
    await screen.page.mouse.up();
    expect(await screen.page.locator('[data-dictate]').getAttribute('data-recording')).toBeNull();
    expect(await screen.page.locator('[data-dictate]').getAttribute('data-dictation-busy')).toBe('');
    await screen.page.waitForFunction(
      () => typeof (window as any).__dictationMedia?.release === 'function', undefined, { timeout: ACTION_TIMEOUT });
    await screen.page.evaluate(() =>
      (window as unknown as { __dictationMedia: { release: () => void } }).__dictationMedia.release());
    await screen.page.locator('[data-dictate][data-recording]').waitFor({ timeout: ACTION_TIMEOUT });
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared');
    const live = await screen.page.evaluate(() => {
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const mic = document.querySelector('[data-dictate]') as HTMLElement;
      const actionRow = document.querySelector('[data-composer-actions]') as HTMLElement;
      const ring = getComputedStyle(mic, '::after');
      return {
        text: status.textContent, statusHeight: status.getBoundingClientRect().height,
        rowHeight: actionRow.getBoundingClientRect().height,
        fill: getComputedStyle(mic).backgroundColor, ringAnimation: ring.animationName, ringContent: ring.content,
      };
    });
    // Recording is the button's fill and pulsing ring. No words say it.
    expect(live.text).toBe('');
    expect(live.statusHeight).toBe(0);
    expect(live.rowHeight).toBeCloseTo(52, 0);
    expect(live.fill).not.toBe(restingFill);
    expect(live.ringAnimation).toBe('dictation-pulse');
    expect(live.ringContent).not.toBe('none');
    await screen.shot('composer-recording');

    // The second tap stops.
    await screen.page.mouse.down();
    await screen.page.mouse.up();
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared equals r squared');
    await screen.page.locator('[data-dictate]:not([data-recording]):not([data-dictation-busy])')
      .waitFor({ timeout: ACTION_TIMEOUT });
    const settledGeometry = await screen.page.evaluate(() => {
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const row = document.querySelector('[data-composer-actions]') as HTMLElement;
      return { statusHeight: status.getBoundingClientRect().height, rowHeight: row.getBoundingClientRect().height };
    });
    expect(settledGeometry.statusHeight).toBe(0);
    expect(settledGeometry.rowHeight).toBeCloseTo(52, 0);
    expect(await screen.computed('[data-dictate]', 'background-color')).toBe(restingFill);
    await screen.assertNoOverflow();
    await screen.shot('final-after-second-tap');
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia });
}, 180_000);

// Tapping the microphone sometimes moved the screen down and exposed the black
// background, usually while the keyboard was visible.
// Check focus across both taps
// and ensure the composer stays editable while recording.
runIf('tapping the microphone to start and again to stop leaves the composer focused', async () => {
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
    await screen.page.mouse.up();
    expect(await focused()).toBe(true);
    await screen.page.waitForFunction(
      () => typeof (window as any).__dictationMedia?.release === 'function', undefined, { timeout: ACTION_TIMEOUT });
    await screen.page.evaluate(() =>
      (window as unknown as { __dictationMedia: { release: () => void } }).__dictationMedia.release());
    await screen.page.locator('[data-dictate][data-recording]').waitFor({ timeout: ACTION_TIMEOUT });
    expect(await focused()).toBe(true);
    expect(await screen.page.locator('[data-chat]').evaluate((n) => (n as HTMLTextAreaElement).readOnly)).toBe(false);

    await screen.page.mouse.down();
    await screen.page.mouse.up();
    expect(await focused()).toBe(true);
    await expect.poll(() => screen.page.locator('[data-chat]').inputValue(), { timeout: ACTION_TIMEOUT })
      .toContain('x squared plus y squared equals r squared');
    expect(await focused()).toBe(true);
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia });
}, 180_000);

// The editor's microphone, at the Home Screen app's size: a touch tap
// starts, the button shows the recording, the words land at the caret the
// operator left, and the editor never takes the focus (which would open the
// keyboard). A pass is confirmed in simulator (WebKit, iPhone metrics).
runIf('the editor microphone records on a tap and types at the caret without focusing the editor', async () => {
  await deviceStory('dictation-editor', async (stack, screen) => {
    await stack.startResident('alpha');
    writeFileSync(path.join(stack.dir, 'work', 'alpha', 'notes.txt'), 'Notes: \nend\n');
    await screen.open();
    await screen.tap('alpha');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('notes.txt');
    await screen.tap('notes.txt');
    await screen.waitForSelector('[data-editor-screen] .cm-content');
    // Leave the caret after "Notes: " the way a tap in the text does, then
    // close the keyboard.
    await screen.page.evaluate(() => {
      const content = document.querySelector('.cm-content') as HTMLElement;
      const line = content.firstElementChild as HTMLElement;
      const text = line.firstChild!;
      const range = document.createRange();
      range.setStart(text, 'Notes: '.length);
      range.collapse(true);
      content.focus();
      getSelection()!.removeAllRanges();
      getSelection()!.addRange(range);
    });
    await screen.frames(2);
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.frames(2);
    const inEditor = () => screen.page.evaluate(() =>
      document.activeElement?.closest('.cm-editor') !== null && document.activeElement?.closest('.cm-editor') !== undefined);
    expect(await inEditor()).toBe(false);
    await screen.page.locator('.edit-bar [data-dictate]:not([disabled])').waitFor({ timeout: ACTION_TIMEOUT });
    const restingFill = await screen.computed('.edit-bar [data-dictate]', 'background-color');

    await screen.page.locator('.edit-bar [data-dictate]').tap();
    await screen.page.waitForFunction(
      () => typeof (window as any).__dictationMedia?.release === 'function', undefined, { timeout: ACTION_TIMEOUT });
    await screen.page.evaluate(() =>
      (window as unknown as { __dictationMedia: { release: () => void } }).__dictationMedia.release());
    await screen.page.locator('.edit-bar [data-dictate][data-recording]').waitFor({ timeout: ACTION_TIMEOUT });
    await screen.waitForText('Notes: x squared plus y squared');
    const live = await screen.page.evaluate(() => {
      const mic = document.querySelector('.edit-bar [data-dictate]') as HTMLElement;
      const bar = document.querySelector('.edit-bar') as HTMLElement;
      const status = document.querySelector('.edit-bar [data-dictation-status]') as HTMLElement;
      return {
        fill: getComputedStyle(mic).backgroundColor, ring: getComputedStyle(mic, '::after').animationName,
        status: status.textContent, barHeight: bar.getBoundingClientRect().height,
      };
    });
    expect(live.fill).not.toBe(restingFill);
    expect(live.ring).toBe('dictation-pulse');
    expect(live.status).toBe('');
    expect(await inEditor()).toBe(false);
    await screen.shot('editor-recording');

    await screen.page.locator('.edit-bar [data-dictate]').tap();
    await screen.waitForText('Notes: x squared plus y squared equals r squared');
    await screen.page.locator('.edit-bar [data-dictate]:not([data-recording]):not([data-dictation-busy])')
      .waitFor({ timeout: ACTION_TIMEOUT });
    expect(await inEditor()).toBe(false);
    expect(await screen.text()).not.toContain('Phone dictation');
    expect(await screen.computed('.edit-bar [data-dictate]', 'background-color')).toBe(restingFill);
    expect(live.barHeight).toBeLessThanOrEqual(73);
    await screen.assertNoOverflow();
    await screen.shot('editor-after-second-tap');

    // Only a failure is said in words, beside the microphone, inside the bar.
    const failed = await screen.page.evaluate(() => {
      const bar = document.querySelector('.edit-bar') as HTMLElement;
      const mic = document.querySelector('.edit-bar [data-dictate]') as HTMLElement;
      const status = document.querySelector('.edit-bar [data-dictation-status]') as HTMLElement;
      const before = bar.getBoundingClientRect().height;
      status.textContent = 'Final check timed out. Edit the draft if needed.';
      const b = bar.getBoundingClientRect();
      const s = status.getBoundingClientRect();
      const m = mic.getBoundingClientRect();
      return { before, after: b.height, bar: { left: b.left, right: b.right, top: b.top, bottom: b.bottom },
        status: { left: s.left, right: s.right, top: s.top, bottom: s.bottom }, micRight: m.right,
        clientHeight: status.clientHeight, scrollHeight: status.scrollHeight };
    });
    expect(failed.after).toBe(failed.before);
    expect(failed.status.left).toBeGreaterThanOrEqual(failed.micRight);
    expect(failed.status.right).toBeLessThanOrEqual(failed.bar.right);
    expect(failed.status.top).toBeGreaterThanOrEqual(failed.bar.top);
    expect(failed.status.bottom).toBeLessThanOrEqual(failed.bar.bottom);
    expect(failed.scrollHeight).toBeLessThanOrEqual(failed.clientHeight + 1);
    await screen.assertNoOverflow();
    await screen.shot('editor-failure-status');
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia });
}, 180_000);
