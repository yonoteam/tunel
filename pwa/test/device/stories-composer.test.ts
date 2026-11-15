// The message box, measured in real WebKit at iPhone metrics.
//
// Operator, verbatim: "the text box to chat with the agents only shows two
// lines, we have to expand it to 4" and, choosing between options: "Grows to
// 4, then scrolls" ("One line when empty, grows as you type (wrapped lines
// count), scrolls inside after 4"). The quantity is visible text lines,
// (clientHeight - vertical padding) / line height. jsdom measures no layout,
// so wrapped lines are proven only here.
//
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

// One long paragraph with no newline, wrapping to several lines at 390px.
const LONG_DRAFT = 'Please check whether the reader still evicts the oldest window when the operator scrolls back up past the third page, and tell me what the rail does in that case.';
const SEVEN_LINES = Array.from({ length: 7 }, (_, i) => `line ${i + 1}`).join('\n');
const FIELD = '[data-chat]';

async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
  await screen.waitForSelector(FIELD);
}

/** Visible text lines in the box, plus whether it scrolls inside. */
async function visibleLines(screen: Screen): Promise<{ lines: number; scrolls: boolean }> {
  return screen.page.evaluate((sel) => {
    const f = document.querySelector(sel) as HTMLTextAreaElement;
    const s = getComputedStyle(f);
    const pad = parseFloat(s.paddingTop) + parseFloat(s.paddingBottom);
    return {
      lines: (f.clientHeight - pad) / parseFloat(s.lineHeight),
      scrolls: f.scrollHeight > f.clientHeight + 1,
    };
  }, FIELD);
}

async function type(screen: Screen, text: string): Promise<void> {
  // fill() fires the field's own input event, as typing does.
  await screen.page.locator(FIELD).fill(text);
}

runIf('the message box grows to four lines', async () => {
  await deviceStory('composer-four-lines', async (stack, screen) => {
    const modelId = await stack.startResident('gamma');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);

    const empty = await visibleLines(screen);
    expect(empty.lines, 'an empty box is one line').toBeCloseTo(1, 0);

    await type(screen, LONG_DRAFT);
    const wrapped = await visibleLines(screen);
    await screen.shot('composer-long-draft');
    expect(wrapped.lines, 'a long unbroken paragraph shows four lines').toBeGreaterThanOrEqual(3.9);
    expect(wrapped.lines).toBeLessThanOrEqual(4.1);

    await type(screen, SEVEN_LINES);
    const seven = await visibleLines(screen);
    expect(seven.lines, 'seven lines still show four').toBeGreaterThanOrEqual(3.9);
    expect(seven.lines).toBeLessThanOrEqual(4.1);
    expect(seven.scrolls, 'the rest scrolls inside the box').toBe(true);

    await type(screen, '');
    expect((await visibleLines(screen)).lines, 'emptying it shrinks it again').toBeCloseTo(1, 0);
  });
}, 90_000);

runIf('a draft restored after Settings reopens at its full height', async () => {
  await deviceStory('composer-four-lines-restored', async (stack, screen) => {
    const modelId = await stack.startResident('delta');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);
    await type(screen, LONG_DRAFT);

    await screen.page.locator('[data-back]').first().tap();
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings-back]');
    await screen.page.locator('[data-settings-back]').first().tap();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);

    expect(await screen.page.locator(FIELD).inputValue(), 'the draft came back').toBe(LONG_DRAFT);
    const back = await visibleLines(screen);
    await screen.shot('composer-restored-draft');
    expect(back.lines, 'the restored draft reopened short').toBeGreaterThanOrEqual(3.9);
  });
}, 90_000);

runIf('Send and the 52px dictation button share the composer action row', async () => {
  await deviceStory('composer-dictation-control', async (stack, screen) => {
    const modelId = await stack.startResident('dictation-layout');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);

    const geometry = await screen.page.evaluate(() => {
      const row = document.querySelector('[data-composer-actions]')!;
      const send = document.querySelector('[data-send]')!;
      const mic = document.querySelector('[data-dictate]') as HTMLButtonElement;
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const rect = mic.getBoundingClientRect();
      const statusRect = status.getBoundingClientRect();
      const statusStyle = getComputedStyle(status);
      status.dataset.a11yProbe = 'mounted';
      return {
        order: Array.from(row.children).map((child) => child === send ? 'send' : child === mic ? 'dictate' : 'other'),
        width: rect.width, height: rect.height, name: mic.getAttribute('aria-label'), title: mic.title,
        rowHeight: row.getBoundingClientRect().height,
        statusWidth: statusRect.width, statusHeight: statusRect.height,
        statusDisplay: statusStyle.display, statusVisibility: statusStyle.visibility,
      };
    });
    await screen.shot('composer-dictation-control');
    expect(geometry.order).toEqual(['send', 'dictate', 'other']);
    expect(geometry.width).toBeCloseTo(52, 0);
    expect(geometry.height).toBeCloseTo(52, 0);
    expect(geometry.rowHeight).toBeCloseTo(52, 0);
    expect(geometry.statusWidth).toBe(0);
    expect(geometry.statusHeight).toBe(0);
    expect(geometry.statusDisplay).not.toBe('none');
    expect(geometry.statusVisibility).not.toBe('hidden');
    expect(geometry.name).toBe('Hold to dictate');
    expect(geometry.title).toBe('Hold to dictate');

    await screen.page.locator(FIELD).fill('Keep this draft sendable.');
    const warning = await screen.page.evaluate(() => {
      const status = document.querySelector('[data-dictation-status]') as HTMLElement;
      const label = document.querySelector('[data-send] .slider-label') as HTMLElement;
      const send = document.querySelector('[data-send]') as HTMLElement;
      const mic = document.querySelector('[data-dictate]') as HTMLElement;
      status.textContent = 'Final check timed out. Edit the draft if needed.';
      const statusRect = status.getBoundingClientRect();
      const labelRect = label.getBoundingClientRect();
      const sendRect = send.getBoundingClientRect();
      const micRect = mic.getBoundingClientRect();
      return {
        text: status.textContent, sendDisabled: send.getAttribute('aria-disabled'),
        sameNode: status.dataset.a11yProbe,
        display: getComputedStyle(status).display, visibility: getComputedStyle(status).visibility,
        status: { left: statusRect.left, right: statusRect.right, top: statusRect.top, bottom: statusRect.bottom },
        label: { top: labelRect.top, bottom: labelRect.bottom },
        send: { left: sendRect.left, right: sendRect.right, top: sendRect.top, bottom: sendRect.bottom },
        mic: { left: micRect.left, right: micRect.right },
        clientHeight: status.clientHeight, scrollHeight: status.scrollHeight,
      };
    });
    await screen.shot('composer-dictation-failure-status');
    expect(warning.text).toBe('Final check timed out. Edit the draft if needed.');
    expect(warning.sameNode).toBe('mounted');
    expect(warning.sendDisabled).toBe('false');
    expect(warning.display).not.toBe('none');
    expect(warning.visibility).not.toBe('hidden');
    expect(warning.status.left).toBeGreaterThanOrEqual(warning.send.left);
    expect(warning.status.right).toBeLessThanOrEqual(warning.send.right);
    expect(warning.status.right).toBeLessThanOrEqual(warning.mic.left);
    expect(warning.status.top).toBeGreaterThanOrEqual(warning.send.top);
    expect(warning.status.bottom).toBeLessThanOrEqual(warning.label.top + 1);
    expect(warning.status.bottom).toBeLessThanOrEqual(warning.send.bottom);
    expect(warning.scrollHeight).toBeLessThanOrEqual(warning.clientHeight + 1);
    await screen.assertNoOverflow();
  });
}, 90_000);
