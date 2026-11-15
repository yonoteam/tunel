// The model wheel at launch, measured in real WebKit at iPhone metrics against
// the same real `tunneld`/`tunel-cp` stack the walkthrough boots.
//
// The operator: "shouldn't it be a spinning wheel (like the one shown when
// choosing a time in a phone)"; "just the wheel without the alphabet on the
// right but with the models most recently used at the top".
//
// The walkthrough proves the order, the recents and the refusal; jsdom has no
// layout, so it cannot say whether the wheel is five rows tall, whether every
// row is a finger target, whether the band sits behind the row in the middle
// and can be seen there, whether the wheel opens on its opening row in an
// engine that ignores `scrollTop` on a node it has not laid out, whether a
// launch tapped while the wheel is still moving sends the row the band shows
// at that instant, or whether the scroll snaps to a row.
//
// What none of these touch is a finger. WebKit gives Playwright no touch-move
// to drag with (`Screen.scrollBy`'s own comment), so the wheel is turned here
// by script and by the keyboard's native scrolling. How it feels under a
// thumb is a manual check on the phone after the deploy.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import type { Stack } from '../walkthrough/server.js';
import {
  deviceStory, deviceReady, teardownLiveDeviceStory, SETTLE_LIMIT_FRAMES, SETTLE_STILL_FRAMES, type Screen,
} from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** One row, and the smallest a control may be (`WHEEL_ROW_PX`). */
const ROW_PX = 44;
/** Rows visible at once (`WHEEL_VISIBLE_ROWS`). */
const VISIBLE_ROWS = 5;
const WHEEL = '[data-model-wheel]';
/** Where the between-rows story puts the wheel: past the middle of the
 *  third row from the top, so the nearest row is the fourth. */
const BETWEEN_ROWS_PX = 2 * ROW_PX + 30;

/** Opens the launch picker, names a new folder, and chooses `harness`'s row,
 *  then waits for its wheel. */
async function chooseRow(screen: Screen, folder: string, harness: string): Promise<void> {
  await screen.waitForSelector('[data-new-resident]');
  await screen.page.locator('[data-new-resident]').first().tap();
  await screen.waitForSelector('[data-launch-here]');
  await screen.type('[data-resident-name]', folder);
  await screen.type('[data-new-dir]', folder);
  await screen.page.locator(`[data-harness="${harness}"]`).tap();
  await screen.waitForSelector('[data-wheel-row]', 20_000);
  await screen.page.locator(WHEEL).scrollIntoViewIfNeeded();
}

/** The model on the first `thread/start` the fake Codex was handed. */
async function launchedModel(stack: Stack, screen: Screen): Promise<string | undefined> {
  await screen.waitFor(async () => stack.codexJournal().some((e) => e.method === 'thread/start'),
    'the launched resident to start its thread', 30_000);
  const start = stack.codexJournal().find((e) => e.method === 'thread/start');
  return (start?.params as { model?: string } | null)?.model;
}

/* ---------------------------------------------------------------------------
 * The wheel's shape: five rows, finger targets, the band behind the middle
 * ------------------------------------------------------------------------- */

runIf('the wheel is five rows tall, every row is a finger target, it opens on its opening row with the band behind it, and a long name keeps its tag in the row', async () => {
  await deviceStory('launch-wheel-geometry', async (_stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-geometry', 'codex-ollama');

    const g = await screen.page.evaluate((sel) => {
      const scroller = document.querySelector(sel) as HTMLElement;
      const box = (el: Element) => {
        const r = el.getBoundingClientRect();
        return { x: r.x, y: r.y, width: r.width, height: r.height };
      };
      const rows = Array.from(scroller.querySelectorAll('[data-wheel-row]')) as HTMLElement[];
      const band = scroller.parentElement!.querySelector('.model-wheel-band') as HTMLElement;
      const centred = scroller.querySelector('[data-wheel-row][data-centred]') as HTMLElement;
      const long = scroller.querySelector('[data-wheel-row="deepseek-v4-pro:0813-cloud"]') as HTMLElement;
      const name = long.querySelector('.model-wheel-name') as HTMLElement;
      const tag = long.querySelector('[data-wheel-place]') as HTMLElement;
      return {
        scroller: box(scroller),
        scrollTop: scroller.scrollTop,
        ids: rows.map((r) => r.getAttribute('data-wheel-row')),
        rowBoxes: rows.map(box),
        centred: centred.getAttribute('data-wheel-row'),
        centredBox: box(centred),
        band: box(band),
        bandBackground: getComputedStyle(band).backgroundColor,
        rowBackground: getComputedStyle(centred).backgroundColor,
        long: box(long),
        name: { ...box(name), scrollWidth: name.scrollWidth, clientWidth: name.clientWidth },
        tag: box(tag),
        viewportWidth: window.innerWidth,
      };
    }, WHEEL);

    expect(g.scroller.height, 'the wheel is not five rows tall').toBeCloseTo(VISIBLE_ROWS * ROW_PX, 0);
    for (const [i, row] of g.rowBoxes.entries()) {
      expect(row.height, `row ${g.ids[i]} is not a whole row tall`).toBeCloseTo(ROW_PX, 0);
      expect(row.width, `row ${g.ids[i]} is not a finger target`).toBeGreaterThanOrEqual(ROW_PX);
      expect(row.x, `row ${g.ids[i]} starts off the phone`).toBeGreaterThanOrEqual(-0.5);
      expect(row.x + row.width, `row ${g.ids[i]} runs off the phone`).toBeLessThanOrEqual(g.viewportWidth + 0.5);
    }

    // The opening row is the first local model Ollama listed, the last row
    // alphabetically, so a wheel left at row 0 is caught.
    expect(g.ids.indexOf(g.centred), 'the wheel opened on its top row').toBeGreaterThan(0);
    expect(g.centred).toBe('qwen3:0.6b');
    expect(g.scrollTop, 'the engine did not scroll to the opening row')
      .toBeCloseTo(g.ids.indexOf(g.centred) * ROW_PX, 0);

    // The band's centre on the centred row's, and inside the wheel.
    expect(g.band.y + g.band.height / 2, 'the band is not on the centred row')
      .toBeCloseTo(g.centredBox.y + g.centredBox.height / 2, 0);
    expect(g.band.height).toBeCloseTo(ROW_PX, 0);
    expect(g.band.y).toBeGreaterThanOrEqual(g.scroller.y - 0.5);
    expect(g.band.y + g.band.height).toBeLessThanOrEqual(g.scroller.y + g.scroller.height + 0.5);

    // Seen behind the rows: the band paints a colour, a row paints none over
    // it, and the pixels in the band differ from the same column a row above
    // until the band is hidden. Sampled at the row's left padding, where no
    // text is drawn.
    expect(g.bandBackground, 'the band paints nothing').not.toBe('rgba(0, 0, 0, 0)');
    expect(g.rowBackground, 'a row paints over the band').toBe('rgba(0, 0, 0, 0)');
    const sample = (y: number) => screen.page.screenshot({
      clip: { x: g.band.x + 3, y, width: 4, height: 4 },
    });
    const inBand = await sample(g.band.y + ROW_PX / 2 - 2);
    const above = await sample(g.band.y - ROW_PX / 2 - 2);
    expect(inBand.equals(above), 'the band cannot be seen behind the centred row').toBe(false);
    await screen.page.evaluate(() => {
      (document.querySelector('.model-wheel-band') as HTMLElement).style.visibility = 'hidden';
    });
    expect((await sample(g.band.y + ROW_PX / 2 - 2)).equals(above),
      'the difference in the band is not the band').toBe(true);
    await screen.page.evaluate(() => {
      (document.querySelector('.model-wheel-band') as HTMLElement).style.visibility = '';
    });

    // The longest name the catalogue is known to carry, shown whole, its tag
    // inside the row and clear of it. Measured at these metrics: the name
    // fits, so the ellipsis the row carries for a longer one is not reached
    // here.
    expect(g.name.scrollWidth, `the long name is cut (${g.name.scrollWidth}px in ${g.name.clientWidth}px)`)
      .toBeLessThanOrEqual(g.name.clientWidth);
    expect(g.tag.x).toBeGreaterThanOrEqual(g.long.x - 0.5);
    expect(g.tag.x + g.tag.width, 'the tag runs out of its row').toBeLessThanOrEqual(g.long.x + g.long.width + 0.5);
    expect(g.tag.y).toBeGreaterThanOrEqual(g.long.y - 0.5);
    expect(g.tag.y + g.tag.height).toBeLessThanOrEqual(g.long.y + g.long.height + 0.5);
    expect(g.name.x + g.name.width, 'the name runs under its tag').toBeLessThanOrEqual(g.tag.x + 0.5);

    await screen.assertNoOverflow();
    await screen.shot('launch-wheel-ollama', { fullPage: false });
    await screen.shot('launch-wheel-ollama-wheel', { of: '.model-wheel' });
    // The long name in the band.
    await screen.page.locator('[data-wheel-row="deepseek-v4-pro:0813-cloud"]').tap();
    await screen.waitFor(async () => (await screen.page.locator('[data-wheel-row][data-centred]')
      .getAttribute('data-wheel-row')) === 'deepseek-v4-pro:0813-cloud', 'the long name to reach the band');
    await screen.waitForScrollSettle(WHEEL);
    await screen.shot('launch-wheel-long-name', { of: '.model-wheel' });
  }, {
    ollama: ['qwen3:0.6b', 'gemma4:e4b'],
    ollamaCatalog: ['glm-5.3', 'clef:27b', 'deepseek-v4-pro:0813', 'nemotron-3-ultra'],
  });
}, 90_000);

/* ---------------------------------------------------------------------------
 * The launch actions are on screen with the wheel, with nothing scrolled
 * ------------------------------------------------------------------------- */

/** The Home Screen app's viewport on the operator's phone: the full screen of
 *  an iPhone 11, 414 by 896 CSS px, with no browser bars. The device layer's
 *  `iPhone 11` preset is Safari's, 715 tall, and resizing its page does not
 *  move the layout viewport the app's fixed scroller is sized by (measured:
 *  `innerHeight` read 896 while the scroller stayed 715 and the screenshot
 *  ended there). So the context is opened at that size from the start, with
 *  Playwright's `iPhone XR` preset: the same 414 by 896 CSS px, mobile and
 *  WebKit, as a viewport (its pixel scale is 3, not 2, which moves no CSS box). */
const HOME_SCREEN = { device: 'iPhone XR', height: 896 };

// Operator ruling: "Remove inner limit" — one scroll for the whole page, no
// scroll inside the launch panel.
runIf('with the wheel showing on any harness row, Launch here is on screen with nothing scrolled, and the launch panel has no scroll of its own', async () => {
  await deviceStory('launch-wheel-launch-visible', async (_stack, screen) => {
    await screen.open();
    await screen.waitForSelector('[data-new-resident]');
    await screen.page.locator('[data-new-resident]').first().tap();
    await screen.waitForSelector('[data-launch-here]');
    for (const harness of ['claude-code', 'codex', 'codex-ollama']) {
      await screen.page.locator(`[data-harness="${harness}"]`).tap();
      await screen.waitFor(async () => (await screen.count('[data-wheel-row]')) > 0, `the ${harness} wheel`, 20_000);
      const m = await screen.page.evaluate(() => {
        // Nothing scrolled: the page back at its top, and the panel too.
        const app = document.getElementById('app') as HTMLElement;
        const dock = document.querySelector('.launch-dock') as HTMLElement;
        app.scrollTop = 0;
        dock.scrollTop = 0;
        const launch = document.querySelector('[data-launch-here]')!.getBoundingClientRect();
        const style = getComputedStyle(dock);
        const panel = dock.getBoundingClientRect();
        const scroller = app.getBoundingClientRect();
        return {
          panelBottom: panel.bottom,
          scrollerBottom: scroller.bottom,
          innerHeight: window.innerHeight,
          top: launch.top, bottom: launch.bottom,
          dockScroll: dock.scrollHeight, dockClient: dock.clientHeight,
          overflowY: style.overflowY, maxHeight: style.maxHeight,
          entries: document.querySelectorAll('[data-dir]').length,
        };
      });
      expect(m.innerHeight).toBe(HOME_SCREEN.height);
      expect(m.entries, 'the folder is not empty').toBe(0);
      expect(m.top, `Launch here is above the screen on ${harness}`).toBeGreaterThanOrEqual(0);
      expect(m.bottom, `Launch here is below the screen on ${harness} (${JSON.stringify(m)})`)
        .toBeLessThanOrEqual(m.innerHeight);
      expect(m.scrollerBottom, 'the page scroller is not the whole screen').toBe(m.innerHeight);
      // A box past its panel's edge is clipped there, whatever its own rect
      // says, so the panel's bottom bounds what can be seen too.
      expect(m.bottom, `Launch here is cut off by its panel on ${harness} (${JSON.stringify(m)})`)
        .toBeLessThanOrEqual(m.panelBottom + 0.5);
      expect(m.dockScroll, `the launch panel scrolls inside itself on ${harness}`).toBe(m.dockClient);
      expect(['auto', 'scroll'], `the launch panel is a scroller on ${harness}`).not.toContain(m.overflowY);
      await screen.shot(`launch-visible-${harness}`, { fullPage: false });
    }
  }, { ollama: ['qwen3:0.6b', 'gemma4:e4b'] }, { device: HOME_SCREEN.device });
}, 90_000);

/* ---------------------------------------------------------------------------
 * A launch tapped while the wheel moves sends the row in the band then
 * ------------------------------------------------------------------------- */

runIf('a launch tapped the instant a row is tapped sends the row the band shows at that instant', async () => {
  await deviceStory('launch-wheel-tap-then-launch', async (stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-tap', 'codex');

    // One task in the page: the row's click starts a smooth scroll, and the
    // launch is clicked before any frame can move it further.
    const seen = await screen.page.evaluate((sel) => {
      const scroller = document.querySelector(sel) as HTMLElement;
      (scroller.querySelector('[data-wheel-row="zeta-fake"]') as HTMLElement).click();
      const scrollTop = scroller.scrollTop;
      const rows = Array.from(scroller.querySelectorAll('[data-wheel-row]')).map((r) => r.getAttribute('data-wheel-row'));
      (document.querySelector('[data-create-launch]') as HTMLButtonElement).click();
      return { scrollTop, rows };
    }, WHEEL);

    const expected = seen.rows[Math.round(seen.scrollTop / ROW_PX)];
    expect(await launchedModel(stack, screen), `the launch did not send the row in the band at scrollTop ${seen.scrollTop}`)
      .toBe(expected);
  }, { codexModelList: 'many' });
}, 90_000);

runIf('a launch tapped while the wheel is caught between rows sends the row nearest the band', async () => {
  await deviceStory('launch-wheel-mid-scroll', async (stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-mid', 'codex');
    await screen.page.evaluate((sel) => { (document.querySelector(sel) as HTMLElement).scrollTop = 0; }, WHEEL);
    expect(await screen.waitForScrollSettle(WHEEL)).toBe(0);

    // One task in the page: the wheel is put between rows, past the middle
    // of the third, and Launch is clicked before the page can run anything
    // else, so the wheel's own settle-on-rest has had no turn. A smooth
    // scroll sampled frame by frame was the earlier way in, and a loaded
    // machine draws only one or two frames of it, so the wheel was never
    // seen between rows. WebKit snaps a scrollTop assignment at once
    // (measured: 118 read back as 132), so the CSS snap is off for this one
    // task only, standing in for the finger that holds a wheel mid-turn on a
    // phone, and is put back before the task ends. What Launch reads is the
    // row the band shows at that instant.
    const seen = await screen.page.evaluate(({ sel, row, offset }) => {
      const scroller = document.querySelector(sel) as HTMLElement;
      scroller.style.scrollSnapType = 'none';
      scroller.scrollTop = offset;
      const scrollTop = scroller.scrollTop;
      const rows = Array.from(scroller.querySelectorAll('[data-wheel-row]')).map((r) => r.getAttribute('data-wheel-row'));
      (document.querySelector('[data-create-launch]') as HTMLButtonElement).click();
      scroller.style.scrollSnapType = '';
      return { scrollTop, rows, between: scrollTop % row };
    }, { sel: WHEEL, row: ROW_PX, offset: BETWEEN_ROWS_PX });

    // Between rows, off the starting row, and past the middle of a row, so
    // the row nearest the band is neither the one it started on, nor a
    // settled one, nor the row above it.
    expect(seen.between, `the wheel was not between rows at the tap (scrollTop ${seen.scrollTop})`)
      .toBeGreaterThan(ROW_PX / 2);
    const expected = seen.rows[Math.round(seen.scrollTop / ROW_PX)];
    expect(expected).not.toBe(seen.rows[0]);
    expect(expected).not.toBe(seen.rows[Math.floor(seen.scrollTop / ROW_PX)]);
    expect(await launchedModel(stack, screen), `the launch did not send the row nearest the band at scrollTop ${seen.scrollTop}`)
      .toBe(expected);
  }, { codexModelList: 'many' });
}, 90_000);

/* ---------------------------------------------------------------------------
 * The scroll comes to rest on a row
 * ------------------------------------------------------------------------- */

/** Turns per story. A keyboard scroll was measured resting off a row in 6 of
 *  20 trials without the wheel's own settle, so one turn would catch its loss
 *  only about a third of the time. */
const TURNS = 8;

runIf('the wheel scrolled by an amount that is not a whole row comes to rest on a row, marked as in the band', async () => {
  await deviceStory('launch-wheel-snaps', async (_stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-snap', 'codex');
    const opening = await screen.scrollTop(WHEEL);
    expect(opening % ROW_PX).toBe(0);

    for (let turn = 0; turn < TURNS; turn++) {
      // Back on the opening row, and focus on the wheel so the arrow keys
      // scroll it natively. Focus stays on it until the rest is read: taking
      // focus away makes the engine snap again, which would hide a wheel left
      // between rows.
      await screen.page.evaluate(({ sel, top }) => {
        const el = document.querySelector(sel) as HTMLElement;
        el.scrollTop = top;
        el.setAttribute('tabindex', '-1');
        el.focus();
      }, { sel: WHEEL, top: opening });
      await screen.frames(SETTLE_STILL_FRAMES);
      // 1.5 rows: two presses of the engine's arrow-key step.
      await screen.page.keyboard.press('ArrowDown');
      await screen.page.keyboard.press('ArrowDown');
      // Moved is measured from the opening row, where the turn is known to
      // have begun, never from where the wheel is when this reading starts:
      // on a loaded machine the whole turn, settle included, can be over
      // before it does, and a reading that took that as its start saw no
      // movement at all.
      const rest = await screen.page.evaluate(({ sel, from, quiet, limit }) => new Promise<{ top: number; moved: boolean; marked: number; frames: number; seen: number[] }>((resolve) => {
        const el = document.querySelector(sel) as HTMLElement;
        let last = el.scrollTop;
        let still = 0;
        let frames = 0;
        let moved = false;
        const seen: number[] = [];
        const step = (): void => {
          frames += 1;
          const now = el.scrollTop;
          if (seen.length < 40) seen.push(now);
          if (now !== from) moved = true;
          still = now === last && moved ? still + 1 : 0;
          last = now;
          if (still >= quiet || frames >= limit) {
            const rows = Array.from(el.querySelectorAll('[data-wheel-row]'));
            resolve({ top: now, moved, marked: rows.findIndex((r) => r.hasAttribute('data-centred')), frames, seen });
            return;
          }
          requestAnimationFrame(step);
        };
        requestAnimationFrame(step);
      }), { sel: WHEEL, from: opening, quiet: SETTLE_STILL_FRAMES, limit: SETTLE_LIMIT_FRAMES });
      await screen.page.evaluate((sel) => {
        const el = document.querySelector(sel) as HTMLElement;
        el.removeAttribute('tabindex');
        el.blur();
      }, WHEEL);

      expect(rest.moved, `turn ${turn}: the keyboard did not move the wheel off ${opening} in ${rest.frames} frames; it read ${JSON.stringify(rest.seen)}`).toBe(true);
      expect(rest.frames, `turn ${turn}: the wheel never came to rest in ${SETTLE_LIMIT_FRAMES} frames; it read ${JSON.stringify(rest.seen)}`)
        .toBeLessThan(SETTLE_LIMIT_FRAMES);
      expect(rest.top % ROW_PX, `turn ${turn}: the wheel came to rest between rows, at ${rest.top}`).toBe(0);
      expect(rest.marked, `turn ${turn}: the row in the band is not the one marked`).toBe(rest.top / ROW_PX);
    }
    await screen.shot('launch-wheel-snapped', { of: '.model-wheel' });
  }, { codexModelList: 'many' });
}, 90_000);
