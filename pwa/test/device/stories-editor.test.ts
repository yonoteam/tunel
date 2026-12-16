// The file screen in WebKit at the Home Screen app's size (414×896): the
// rendered Markdown under the App switch, the editor with the reader's own
// text, the microphone alone and centred in a bar spaced like the chat's,
// Undo to the left of the App switch, landscape giving the editor height, and a
// keyboard edit saved by Back. A pass here is confirmed in simulator (WebKit,
// iPhone metrics). The iOS keyboard, focus zoom and touch feel are the
// phone's to confirm.
import { test, expect, afterEach } from 'vitest';
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const IDEAS = `# Weekly review tool

Rough skeleton. Build on this, do not rewrite it. The weekly review brings together the residents' work, the files they changed, and the notes I dictate at the end of the week.

## What it is for

- One page that shows what each resident did this week
- Links to the files they changed
- A short paragraph I can dictate at the end of the week

## Open questions

1. Where does the paragraph live: a file, or the page?
2. Should it read the trace store directly?
`;

async function target(screen: Screen, sel: string, size = 44): Promise<{ x: number; y: number; width: number; height: number }> {
  const b = await screen.box(sel);
  expect(b.height, `${sel} is ${b.height}px tall`).toBeGreaterThanOrEqual(size);
  expect(b.width, `${sel} is ${b.width}px wide`).toBeGreaterThanOrEqual(size);
  return b;
}

runIf('editor-screen: a Markdown file, rendered, then edited from the keyboard and saved by Back, in portrait and landscape', async () => {
  await deviceStory('editor-screen', async (stack, screen) => {
    await stack.startResident('weekly');
    const file = path.join(stack.dir, 'work', 'weekly', 'ideas.md');
    writeFileSync(file, IDEAS);
    await screen.open();
    await screen.tap('weekly');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('ideas.md');
    await screen.tap('ideas.md');

    await screen.waitForSelector('[data-file-rendered] h3');
    const sw = await target(screen, '[data-editor-screen] .word-switch');
    const bar = await screen.box('[data-editor-screen] > [data-session-top]');
    expect(bar.x + bar.width - (sw.x + sw.width), 'the switch ends at the bar\'s right').toBeLessThan(24);
    expect(await screen.page.locator('[data-file-switch]').isChecked()).toBe(true);
    expect(await screen.page.locator('[data-edit-bar]').isVisible()).toBe(false);
    await target(screen, '[data-file-back]');
    await screen.assertNoOverflow();
    await screen.shot('editor-rendered', { fullPage: false });

    // The editor: the reader's own text, the microphone alone and centred.
    await screen.page.locator('[data-editor-screen] .word-switch').tap();
    await screen.waitForSelector('[data-editor-host] .cm-content');
    const paragraph = screen.page.locator('[data-editor-host] .cm-line').filter({ hasText: 'Rough skeleton.' });
    expect(await paragraph.evaluate((line) => line.getBoundingClientRect().height))
      .toBeGreaterThan(13 * 1.6);
    const scroller = screen.page.locator('[data-editor-host] .cm-scroller');
    expect(await scroller.evaluate((el) => el.scrollWidth)).toBe(await scroller.evaluate((el) => el.clientWidth));
    const font = await screen.page.evaluate(() => {
      const line = document.querySelector('[data-editor-host] .cm-line') as HTMLElement;
      const cs = getComputedStyle(line);
      return { size: cs.fontSize, lineHeight: cs.lineHeight, family: cs.fontFamily };
    });
    expect(font.size).toBe('13px');
    expect(parseFloat(font.lineHeight)).toBeCloseTo(13 * 1.6, 1);
    expect(await screen.page.locator('[data-editor-host] .cm-activeLine').count()).toBe(0);
    const mic = await target(screen, '[data-edit-bar] [data-dictate]', 52);
    const editBar = await screen.box('[data-edit-bar]');
    expect(Math.abs(mic.x + mic.width / 2 - (editBar.x + editBar.width / 2)), 'the microphone is centred').toBeLessThan(1);
    expect(Math.round(mic.height)).toBe(52);
    expect(Math.round(editBar.height), 'padding 10px above and below a 52px control, and the top line').toBe(73);
    const viewport = screen.page.viewportSize()!;
    expect(Math.abs(editBar.y + editBar.height - viewport.height), 'the bottom bar sits on the bottom edge').toBeLessThan(1);
    expect(viewport).toEqual({ width: 414, height: 896 });
    expect(await screen.count('[data-edit-bar] button')).toBe(1);
    await screen.assertNoOverflow();
    await screen.shot('editor-clean', { fullPage: false });

    await screen.page.locator('[data-editor-host] .cm-line').first().click();
    await screen.page.keyboard.press('End');
    await screen.page.keyboard.type(', week 48');
    await screen.waitForSelector('[data-file-undo]');
    const undo = await target(screen, '[data-file-undo]');
    const app = await target(screen, '[data-editor-screen] .word-switch');
    expect(undo.x + undo.width).toBeLessThanOrEqual(app.x);
    expect(app.x + app.width).toBeCloseTo(sw.x + sw.width);
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.shot('editor-changed', { fullPage: false });

    await screen.page.setViewportSize({ width: 896, height: 414 });
    await screen.waitFor(async () => !(await screen.page.locator('[data-editor-screen] > .pathfield').isVisible()),
      'the path field to go in landscape');
    const slim = await screen.box('[data-edit-bar] [data-dictate]');
    expect(Math.round(slim.height)).toBe(40);
    const slimBar = await screen.box('[data-edit-bar]');
    expect(Math.round(slimBar.height)).toBe(40 + 12 + 1);
    expect(Math.abs(slimBar.y + slimBar.height - 414), 'the slim bar sits on the bottom edge').toBeLessThan(1);
    await screen.assertNoOverflow();
    await screen.shot('editor-landscape', { fullPage: false });
    await screen.page.setViewportSize({ width: 414, height: 896 });

    await screen.page.locator('[data-file-back]').tap();
    await screen.waitForSelector('[data-files-shell] [data-entry="ideas.md"]');
    expect(readFileSync(file, 'utf8')).toBe(IDEAS.replace('# Weekly review tool', '# Weekly review tool, week 48'));
  }, {}, { device: 'iPhone XR' });
}, 180_000);

const LONG = Array.from({ length: 220 }, (_, i) => `line ${i + 1} of a long note the operator scrolls through`).join('\n') + '\n';

async function openLong(stack: Parameters<Parameters<typeof deviceStory>[1]>[0], screen: Screen): Promise<void> {
  await stack.startResident('weekly');
  writeFileSync(path.join(stack.dir, 'work', 'weekly', 'long.txt'), LONG);
  await screen.open();
  await screen.tap('weekly');
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForText('long.txt');
  await screen.tap('long.txt');
  await screen.waitForSelector('[data-editor-host] .cm-content');
}

runIf('editor-scroll-does-not-focus: scrolling the code leaves the focus where it was and places no cursor', async () => {
  await deviceStory('editor-scroll-does-not-focus', async (stack, screen) => {
    await openLong(stack, screen);
    const focusedBefore = await screen.page.evaluate(() => document.activeElement?.closest('.cm-editor') !== null && document.activeElement?.closest('.cm-editor') !== undefined);
    expect(focusedBefore, 'nothing in the editor has focus before the scroll').toBe(false);
    // Scroll the code without focusing anything: a finger's touch events on the
    // content, then the scroller's own offset moved and its scroll event fired.
    // (`Screen.scrollBy` focuses the scroller itself, so it would test the helper.)
    const top = await screen.page.evaluate(async () => {
      const scroller = document.querySelector('[data-editor-host] .cm-scroller') as HTMLElement;
      const content = scroller.querySelector('.cm-content') as HTMLElement;
      const touch = (type: string) => content.dispatchEvent(new Event(type, { bubbles: true, cancelable: true }));
      touch('touchstart');
      touch('touchmove');
      scroller.scrollTop = 400;
      scroller.dispatchEvent(new Event('scroll'));
      touch('touchend');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return scroller.scrollTop;
    });
    expect(top, 'the code scrolled').toBeGreaterThan(100);
    const after = await screen.page.evaluate(() => ({
      inEditor: document.activeElement?.closest('.cm-editor') != null,
      focused: document.querySelector('.cm-editor')!.classList.contains('cm-focused'),
      caret: document.querySelectorAll('.cm-resting-caret').length,
    }));
    expect(after.inEditor, 'focus is not in the editor after scrolling').toBe(false);
    expect(after.focused).toBe(false);
    expect(after.caret, 'scrolling places no resting caret').toBe(0);
    expect(await screen.count('[data-file-undo]')).toBe(0);
    await screen.shot('editor-scrolled', { fullPage: false });
  }, {}, { device: 'iPhone XR' });
}, 180_000);

runIf('editor-resting-caret-after-blur: a tapped place keeps a drawn cursor once the keyboard is gone', async () => {
  await deviceStory('editor-resting-caret-after-blur', async (stack, screen) => {
    await openLong(stack, screen);
    expect(await screen.count('.cm-resting-caret'), 'untouched: no caret drawn').toBe(0);
    const TAPPED = '[data-editor-host] .cm-line:nth-child(3)';
    await screen.page.locator(TAPPED).tap();
    await screen.waitForSelector('.cm-editor.cm-focused');
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.waitForSelector('.cm-resting-caret');
    const caret = await screen.box('.cm-resting-caret');
    const line = await screen.box(TAPPED);
    expect(await screen.count('.cm-resting-caret')).toBe(1);
    expect(await screen.page.evaluate(() => document.querySelector('.cm-editor')!.classList.contains('cm-focused'))).toBe(false);
    expect(caret.y, 'the caret stands on the tapped line').toBeGreaterThanOrEqual(line.y - 2);
    expect(caret.y, 'and not below it').toBeLessThanOrEqual(line.y + line.height);
    await screen.shot('editor-resting-caret', { fullPage: false });
  }, {}, { device: 'iPhone XR' });
}, 180_000);

// LaTeX is prose: a long line wraps into several rows and nothing scrolls sideways.
runIf('editor-tex-wraps: a long .tex line spans several rows and the editor does not scroll sideways', async () => {
  await deviceStory('editor-tex-wraps', async (stack, screen) => {
    await stack.startResident('weekly');
    const prose = 'a long sentence of prose '.repeat(12).trim();
    writeFileSync(path.join(stack.dir, 'work', 'weekly', 'paper.tex'), `short\n${prose}\nshort again\n`);
    await screen.open();
    await screen.tap('weekly');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('paper.tex');
    await screen.tap('paper.tex');
    await screen.waitForSelector('[data-editor-host] .cm-line:nth-child(3)');
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    const m = await screen.page.evaluate(() => {
      const lines = Array.from(document.querySelectorAll('[data-editor-host] .cm-line')) as HTMLElement[];
      const scroller = document.querySelector('[data-editor-host] .cm-scroller') as HTMLElement;
      return {
        heights: lines.map((l) => l.getBoundingClientRect().height),
        lineHeight: parseFloat(getComputedStyle(lines[1]!).lineHeight),
        scrollWidth: scroller.scrollWidth,
        clientWidth: scroller.clientWidth,
      };
    });
    expect(m.heights[1]! / m.lineHeight, 'the long line spans several rows').toBeGreaterThan(2.5);
    expect(m.scrollWidth, 'nothing scrolls sideways').toBe(m.clientWidth);
    await screen.assertNoOverflow();
    await screen.shot('editor-tex-wraps', { fullPage: false });
  }, {}, { device: 'iPhone XR' });
}, 180_000);

// One line of the file is one row of the editor: a long line runs on to the
// right and the code scrolls sideways, inside the editor, never the page.
const WIDE = 'x'.repeat(200);

runIf('editor-no-wrap: a 200-character line stays one row, and the code scrolls sideways inside the editor', async () => {
  await deviceStory('editor-no-wrap', async (stack, screen) => {
    await stack.startResident('weekly');
    writeFileSync(path.join(stack.dir, 'work', 'weekly', 'wide.rs'), `short\n${WIDE}\nshort again\n`);
    await screen.open();
    await screen.tap('weekly');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('wide.rs');
    await screen.tap('wide.rs');
    await screen.waitForSelector('[data-editor-host] .cm-line:nth-child(3)');
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    const m = await screen.page.evaluate(() => {
      const lines = Array.from(document.querySelectorAll('[data-editor-host] .cm-line')) as HTMLElement[];
      const scroller = document.querySelector('[data-editor-host] .cm-scroller') as HTMLElement;
      return {
        texts: lines.map((l) => l.textContent?.length ?? 0),
        heights: lines.map((l) => l.getBoundingClientRect().height),
        lineHeight: parseFloat(getComputedStyle(lines[1]!).lineHeight),
        fontSize: getComputedStyle(lines[1]!).fontSize,
        scrollWidth: scroller.scrollWidth,
        clientWidth: scroller.clientWidth,
      };
    });
    expect(m.texts.slice(0, 3)).toEqual([5, 200, 11]);
    expect(m.fontSize).toBe('13px');
    expect(m.heights[1], 'the long line is one row').toBeCloseTo(m.lineHeight, 0);
    expect(m.heights[1], 'as tall as a short line').toBeCloseTo(m.heights[0]!, 1);
    expect(m.scrollWidth, 'the code is wider than the editor').toBeGreaterThan(m.clientWidth);
    await screen.assertNoOverflow();
    await screen.shot('editor-no-wrap', { fullPage: false });

    const moved = await screen.page.evaluate(async () => {
      const scroller = document.querySelector('[data-editor-host] .cm-scroller') as HTMLElement;
      scroller.scrollLeft = 600;
      scroller.dispatchEvent(new Event('scroll'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { left: scroller.scrollLeft, page: window.scrollX };
    });
    expect(moved.left, 'the code scrolled sideways').toBeGreaterThan(300);
    expect(moved.page).toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('editor-no-wrap-scrolled', { fullPage: false });
  }, {}, { device: 'iPhone XR' });
}, 180_000);
