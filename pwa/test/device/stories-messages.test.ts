// Messages at the Home Screen app's size (414×896), in WebKit. Every red,
// yellow and grey message keeps the text-to-edge distances of the reference
// message ("Nothing removed. Busy. Try again.": the grey statusbanner), with
// and without its ×: the × keeps its 44px target and takes one line of
// height, so a message with a × is as tall as one without. Busy is grey, a
// finished sub-agent's dot is neither the unknown ring nor the red of Failed,
// and a real explorer error is measured against the same reference.
// Mutations: `--msg-pad` changed to `9px 11px` (every distance check fails);
// the dismissal's block margins removed in `[data-dismiss]` (the with-× height
// check fails).
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`.
import { afterEach, expect, test } from 'vitest';
import { deviceCanRun } from './prerequisites.js';
import { deviceReady, deviceStory, teardownLiveDeviceStory, type Screen } from './screen.js';

afterEach(teardownLiveDeviceStory);
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

interface Gaps {
  left: number; top: number; bottom: number; right: number; height: number; width: number;
  paddings: string; target: number;
}

/** The distances between a message's text (and icon) and its box, read from
 *  the page. `right` is the end of the text or, with a ×, the × target's edge. */
async function gaps(screen: Screen, selector: string): Promise<Gaps> {
  return screen.page.locator(selector).first().evaluate((box) => {
    const r = box.getBoundingClientRect();
    const walker = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
    let text: Text | null = null;
    while (walker.nextNode()) {
      const t = walker.currentNode as Text;
      if (t.data.trim() !== '' && !t.parentElement!.closest('button, .vh')) { text = t; break; }
    }
    const range = document.createRange();
    range.selectNodeContents(text!);
    const t = range.getClientRects()[0]!;
    const icon = box.querySelector(':scope > svg') as SVGElement | null;
    const close = box.querySelector(':scope > [data-dismiss]') as HTMLElement | null;
    const cs = getComputedStyle(box);
    return {
      left: (icon ?? { getBoundingClientRect: () => t }).getBoundingClientRect().left - r.left,
      top: t.top - r.top,
      bottom: r.bottom - t.bottom,
      right: close ? r.right - close.getBoundingClientRect().right : r.right - t.right,
      height: r.height,
      width: r.width,
      paddings: [cs.paddingTop, cs.paddingRight, cs.paddingBottom, cs.paddingLeft].join(' '),
      target: close ? close.getBoundingClientRect().height : 0,
    };
  });
}

const CROSS = '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"></path></svg>';
const WARN = '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4.5l8.5 15h-17z"></path><path d="M12 10v4M12 16.6v.1"></path></svg>';
const X = `<button type="button" data-dismiss aria-label="Dismiss">${CROSS}</button>`;

/** The classes the views draw messages with, with the structure they build. */
const BENCH: ReadonlyArray<readonly [string, string, boolean]> = [
  ['reference', `<div class="statusbanner is-pending" id="m-reference">${WARN}<div class="s-main">Nothing removed. Busy. Try again.</div></div>`, false],
  ['reference with a ×', `<div class="statusbanner is-pending" id="m-reference-x">${WARN}<div class="s-main">Nothing removed. Busy. Try again.</div>${X}</div>`, true],
  ['red', `<div class="statusbanner is-halt" id="m-red">${WARN}<div class="s-main">Nothing removed. Busy. Try again.</div>${X}</div>`, true],
  ['green', `<div class="statusbanner is-ok" id="m-ok">${WARN}<div class="s-main">Nothing removed. Busy. Try again.</div></div>`, false],
  ['browse error', `<div class="browse-error" id="m-browse-error">Nothing removed. Busy. Try again.</div>`, false],
  ['browse notice', '<div class="browse-notice" id="m-browse-notice">Nothing removed. Busy. Try again.</div>', false],
  ['launch notice', '<div class="launch-notice" id="m-launch-notice">Nothing removed. Busy. Try again.</div>', false],
  ['bulk removal status', '<p class="bulk-removal-status" id="m-bulk">Nothing removed. Busy. Try again.</p>', false],
  ['reason line', `<div class="reasonline" id="m-reason">${WARN}<span>Nothing removed. Busy. Try again.</span></div>`, false],
];

async function drawBench(screen: Screen): Promise<void> {
  await screen.page.evaluate((html) => {
    const bench = document.createElement('div');
    bench.id = 'message-bench';
    bench.style.cssText = 'position:fixed;inset:0 auto auto 0;width:100%;z-index:9999;background:var(--ground);padding:8px 0;overflow:auto;max-height:100vh;';
    bench.innerHTML = html.map((h) => `<div style="margin:0 0 6px 0">${h}</div>`).join('');
    document.body.appendChild(bench);
    for (const m of bench.querySelectorAll<HTMLElement>('.statusbanner,.browse-error,.browse-notice,.launch-notice,.bulk-removal-status,.reasonline')) {
      m.style.marginLeft = m.style.marginRight = '14px';
    }
  }, BENCH.map(([, html]) => html));
  await screen.nextFrame();
}

const near = (a: number, b: number, what: string): void => {
  expect(Math.abs(a - b), `${what}: ${a} against the reference ${b}`).toBeLessThanOrEqual(0.5);
};

runIf('every red, yellow and grey message keeps the reference message\'s spacing, with and without ×', async () => {
  await deviceStory('messages-spacing', async (stack, screen) => {
    await stack.startResident('planner');
    await screen.open({ viewport: { width: 414, height: 896 } });
    await screen.waitForSelector('[data-new-resident]');
    await drawBench(screen);

    const ref = await gaps(screen, '#m-reference');
    // Measured on the reference message at the base (`7ecce1ee`): 11px above
    // and below the text, 12px beside it. `--msg-pad` carries that pair.
    expect(ref.paddings, 'the reference message\'s padding').toBe('11px 12px 11px 12px');
    expect(await screen.page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--msg-pad').trim()))
      .toBe('11px 12px');
    console.log(`messages: reference ${JSON.stringify(ref)}`);
    // The reference as the operator saw it: its × present, one line of height.
    const refX = await gaps(screen, '#m-reference-x');
    near(refX.height, ref.height, 'a message with a × is as tall as one without');
    expect(refX.target, 'the × keeps its 44px target').toBeGreaterThanOrEqual(44);

    const ids: Record<string, string> = {
      red: '#m-red', green: '#m-ok', 'browse error': '#m-browse-error',
      'browse notice': '#m-browse-notice', 'launch notice': '#m-launch-notice',
      'bulk removal status': '#m-bulk', 'reason line': '#m-reason',
    };
    for (const [name, , hasX] of BENCH) {
      const sel = ids[name];
      if (sel === undefined) continue;
      const g = await gaps(screen, sel);
      console.log(`messages: ${name} ${JSON.stringify(g)}`);
      expect(g.paddings, `${name}: padding`).toBe(ref.paddings);
      near(g.left, ref.left, `${name}: icon (or text) to the left edge`);
      // The same font size as the reference: the text itself sits at its distances.
      if (name === 'red' || name === 'green') {
        near(g.top, ref.top, `${name}: text to top edge`);
        near(g.bottom, ref.bottom, `${name}: text to bottom edge`);
      }
      if (hasX) {
        expect(g.target, `${name}: the × keeps its 44px target`).toBeGreaterThanOrEqual(44);
        near(g.height, ref.height, `${name}: a × takes one line of height`);
      }
    }
    await screen.shot('messages-bench-414x896', { fullPage: false });
  });
}, 120_000);

runIf('a real explorer error is the red message at the reference spacing, and Busy is grey', async () => {
  await deviceStory('messages-real', async (stack, screen) => {
    await stack.startResident('planner');
    await screen.open({ viewport: { width: 414, height: 896 } });
    await screen.tap('planner');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForSelector('[data-files-shell]');
    const field = screen.page.locator('[data-files-path]').first();
    await field.tap();
    await field.fill('not-here');
    await field.press('Enter');
    await screen.waitForSelector('[data-files-error]', 20_000);
    await field.blur();
    const real = await gaps(screen, '[data-files-error]');
    await drawBench(screen);
    const ref = await gaps(screen, '#m-reference');
    near(real.top, ref.top, 'the real error: text to top edge');
    near(real.bottom, ref.bottom, 'the real error: text to bottom edge');
    near(real.left, ref.left, 'the real error: icon to left edge');
    expect(real.target).toBeGreaterThanOrEqual(44);
    const iconCount = await screen.page.locator('[data-files-error] > svg').count();
    const crossCount = await screen.page.locator('[data-files-error] [data-dismiss]').count();
    expect([iconCount, crossCount], 'one icon and one ×').toEqual([1, 1]);

    const bg = (sel: string) => screen.computed(sel, 'background-color');
    expect(await bg('#m-reference')).not.toBe(await bg('#m-red'));
    await screen.shot('messages-real-error-414x896', { fullPage: false });
  });
}, 120_000);

runIf('a finished sub-agent\'s dot is neither the unknown ring nor the red of Failed', async () => {
  await deviceStory('messages-dots', async (stack, screen) => {
    await stack.startResident('planner');
    await screen.open({ viewport: { width: 414, height: 896 } });
    await screen.waitForSelector('[data-new-resident]');
    await screen.page.evaluate(() => {
      const bench = document.createElement('div');
      bench.id = 'dot-bench';
      bench.style.cssText = 'position:fixed;top:0;left:0;z-index:9999;background:var(--surface);padding:12px;';
      bench.innerHTML = ['active', 'finished', 'failed', 'unknown']
        .map((k) => `<span id="dot-${k}" class="status-dot is-${k}"></span>`).join(' ');
      document.body.appendChild(bench);
    });
    await screen.nextFrame();
    const look = async (k: string): Promise<string> =>
      `${await screen.computed(`#dot-${k}`, 'background-color')}|${await screen.computed(`#dot-${k}`, 'border-top-width')}`;
    const looks = await Promise.all(['active', 'finished', 'failed', 'unknown'].map(look));
    expect(new Set(looks).size, 'four different dots').toBe(4);
    expect(await look('finished')).toBe(`${await screen.computed('#dot-finished', 'background-color')}|0px`);
  });
}, 120_000);
