// A two-finger pinch on a long Markdown file, in the rendered view and in the
// editor, at the Home Screen app's size. While the fingers move the text is
// scaled as a picture and its font size stays put; when they lift the font
// size changes once and the paragraph that was between the fingers is still
// there. The engine cannot pinch, so the fingers are pointer events
// dispatched in the page. A pass here is confirmed in simulator (WebKit,
// iPhone metrics); how smooth the pinch feels is the phone's to confirm.
import { test, expect, afterEach } from 'vitest';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const paragraphs = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) =>
  `Paragraph ${from + i}. The group compared their measurements and wrote down what changed between the first and the second attempt, and why.`).join('\n\n');
const NOTES = `# Field notes\n\n${paragraphs(1, 120)}\n\n\`\`\`\nmean = sum(samples) / len(samples)\nspread = max(samples) - min(samples)\n\`\`\`\n\n${paragraphs(121, 160)}\n`;

interface Pinched { during: string[]; transformed: boolean; blockScaled: boolean; rowsDuring: number; rowsAfter: number; underDuring: string; drift: number; before: string; after: string; zoom: string }

/** Pinch from `from` to `to` pixels between the fingers, centred low in the
 *  file body, and report the text nearest the centre before and after. In
 *  `gap`, the centre is just below a paragraph, where no text is under it.
 *  With `on`, the centre is on the first element `on` selects. */
async function pinch(screen: Screen, text: string, from: number, to: number, gap = false, on = ''): Promise<Pinched> {
  return screen.page.evaluate(async ({ text, from, to, gap, on }) => {
    const frame = () => new Promise<void>((r) => requestAnimationFrame(() => r()));
    const body = document.querySelector('[data-file-body]') as HTMLElement;
    const box = body.getBoundingClientRect();
    const mid = { x: box.left + box.width / 2, y: box.top + box.height * 0.6 };
    if (on) {
      const target = body.querySelector(on)!;
      target.scrollIntoView({ block: 'center' });
      await frame();
      const r = target.getBoundingClientRect();
      mid.y = r.top + r.height / 2;
    }
    const distance = (el: Element) => {
      const r = el.getBoundingClientRect();
      return mid.y < r.top ? r.top - mid.y : mid.y > r.bottom ? mid.y - r.bottom : 0;
    };
    const under = () => [...body.querySelectorAll(text)]
      .reduce<Element | null>((best, el) => (!best || distance(el) < distance(best) ? el : best), null)?.textContent ?? '';
    if (gap) {
      mid.y = document.elementFromPoint(mid.x, mid.y)!.closest(text)!.getBoundingClientRect().bottom + 2;
      if (document.elementFromPoint(mid.x, mid.y)?.closest(text)) throw new Error('the centre is on text, not between paragraphs');
    }
    const size = () => getComputedStyle(document.querySelector(`[data-file-body] ${text}`)!).fontSize;
    const finger = (type: string, id: number, half: number) => {
      const x = mid.x + (id === 1 ? -half : half);
      const at = document.elementFromPoint(x, mid.y) ?? body;
      at.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerId: id, clientX: x, clientY: mid.y, pointerType: 'touch' }));
    };
    // The character under the centre: its block's text, its offset in it,
    // and how far above the centre its top is.
    const charUnder = () => {
      const range = document.caretRangeFromPoint(mid.x, mid.y)!;
      const block = range.startContainer.parentElement!.closest(text)!;
      const head = document.createRange();
      head.setStart(block, 0);
      head.setEnd(range.startContainer, range.startOffset);
      return { text: block.textContent ?? '', offset: head.toString().length, above: mid.y - topOf(block, head.toString().length) };
    };
    const topOf = (block: Element, offset: number) => {
      const walk = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
      for (let n = walk.nextNode(); n; n = walk.nextNode()) {
        const length = n.textContent!.length;
        if (offset < length) {
          const one = document.createRange();
          one.setStart(n, offset);
          one.setEnd(n, offset + 1);
          return one.getBoundingClientRect().top;
        }
        offset -= length;
      }
      return NaN;
    };
    const char = charUnder();
    const before = under();
    const during: string[] = [];
    let transformed = false;
    let blockScaled = false;
    // The rows the text nearest the centre is wrapped into.
    const rows = () => {
      const block = [...body.querySelectorAll(text)].find((el) => el.textContent === char.text);
      if (!block) return NaN;
      const range = document.createRange();
      range.selectNodeContents(block);
      return new Set([...range.getClientRects()].filter((b) => b.width > 0).map((b) => Math.round(b.bottom))).size;
    };
    finger('pointerdown', 1, from / 2);
    finger('pointerdown', 2, from / 2);
    for (let i = 1; i <= 10; i++) {
      const half = (from + (to - from) * i / 10) / 2;
      finger('pointermove', 1, half);
      finger('pointermove', 2, half);
      await frame();
      during.push(size());
      transformed ||= [...body.querySelectorAll<HTMLElement>('*')].some((c) => c.style.transform !== '');
      blockScaled ||= [...body.querySelectorAll<HTMLElement>('pre, p')].some((c) => c.style.transform !== '');
    }
    const rowsDuring = rows();
    const underDuring = under();
    finger('pointerup', 2, to / 2);
    finger('pointerup', 1, to / 2);
    for (let i = 0; i < 4; i++) await frame();

    const zoom = body.style.getPropertyValue('--text-zoom');
    const ratio = parseFloat(size()) / parseFloat(during[0]!);
    const block = [...body.querySelectorAll(text)].find((el) => el.textContent === char.text);
    const drift = block ? mid.y - topOf(block, char.offset) - char.above * ratio : NaN;
    return { during, transformed, blockScaled, rowsDuring, rowsAfter: rows(), underDuring, drift, before, after: under(), zoom };
  }, { text, from, to, gap, on });
}

/** Halfway down, so that zooming out leaves text above the paragraph to
 *  scroll by: the lines re-wrap, and near the top of the file the paragraph
 *  cannot stay under the fingers. */
async function scrollDown(screen: Screen, scroller: string): Promise<void> {
  await screen.page.evaluate((sel) => {
    const el = document.querySelector(sel)!;
    el.scrollTop = el.scrollHeight / 2;
  }, scroller);
  await screen.page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));
}

runIf('text-zoom: a pinch scales the text as a picture, then sets the size once and keeps the paragraph under the fingers', async () => {
  await deviceStory('text-zoom', async (stack, screen) => {
    await stack.startResident('weekly');
    writeFileSync(path.join(stack.dir, 'work', 'weekly', 'notes.md'), NOTES);
    await screen.open();
    await screen.tap('weekly');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('notes.md');
    await screen.tap('notes.md');
    await screen.waitForSelector('[data-file-rendered] p');

    await scrollDown(screen, '[data-file-body] > .md');
    const rendered = await pinch(screen, 'p', 200, 100);
    expect(new Set(rendered.during), 'the font size changed while the fingers moved').toEqual(new Set(['16px']));
    expect(rendered.transformed, 'nothing scaled while the fingers moved').toBe(true);
    expect(rendered.zoom).toBe('0.5');
    expect(rendered.before).toMatch(/^Paragraph \d+\./);
    expect(rendered.after, 'the paragraph under the fingers moved away').toBe(rendered.before);
    expect(rendered.underDuring, 'the paragraph under the fingers moved away while they moved').toBe(rendered.before);
    expect(rendered.rowsAfter, 'the lines re-wrapped when the fingers lifted').toBe(rendered.rowsDuring);
    await screen.shot('text-zoom-rendered-out');

    const back = await pinch(screen, 'p', 100, 200, true);
    expect(back.zoom).toBe('');
    expect(back.after, 'the paragraph under the fingers moved away').toBe(back.before);
    expect(back.underDuring, 'the paragraph under the fingers moved away while they moved').toBe(back.before);
    expect(back.rowsAfter, 'the lines re-wrapped when the fingers lifted').toBe(back.rowsDuring);

    const code = await pinch(screen, 'p, pre', 200, 300, false, 'pre');
    expect(code.blockScaled, 'a pinch on a code block scaled the block alone').toBe(false);
    expect(code.zoom).toBe('1.5');
    expect(code.before).toMatch(/^mean = /);
    expect(code.after, 'the code block under the fingers moved away').toBe(code.before);

    await screen.page.locator('[data-editor-screen] .word-switch').tap();
    await screen.waitForSelector('[data-editor-host] .cm-content');
    await scrollDown(screen, '[data-file-body] .cm-scroller');
    const edited = await pinch(screen, '.cm-line', 100, 200);
    // The code block's pinch left the text at 150%, which the editor keeps.
    expect(new Set(edited.during), 'the font size changed while the fingers moved').toEqual(new Set(['19.5px']));
    expect(edited.transformed, 'nothing scaled while the fingers moved').toBe(true);
    expect(edited.zoom).toBe('3');
    expect(edited.before).toMatch(/^Paragraph \d+\./);
    expect(edited.after, 'the line under the fingers moved away').toBe(edited.before);
    expect(edited.underDuring, 'the line under the fingers moved away while they moved').toBe(edited.before);
    expect(edited.rowsAfter, 'the lines re-wrapped when the fingers lifted').toBe(edited.rowsDuring);
    expect(Math.abs(edited.drift), `the character under the fingers moved ${edited.drift}px`).toBeLessThan(4);
    await screen.shot('text-zoom-editor-in');
  });
}, 180_000);
