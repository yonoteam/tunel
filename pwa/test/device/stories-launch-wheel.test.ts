// Select launch models with a scrolling wheel like a phone's time picker,
// without an alphabet index on the right and with recently used models at the top.
// Measure the launch model wheel in WebKit at iPhone metrics against the
// walkthrough daemon stack. The requested wheel lists recent models first
// and has no alphabet index. The walkthrough checks ordering, recents and refusal.
// These stories check five visible rows, targets, the centre band, initial
// scroll position, selection during scrolling and snapping. WebKit ignores
// `scrollTop` on a node before layout, so check the opening row after insertion.
// jsdom has no layout.
// Playwright WebKit has no touch-move support, so scrolling uses script and
// keyboard input. Thumb interaction still requires a manual phone check.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import type { Stack } from '../walkthrough/server.js';
import {
  deviceStory, deviceReady, teardownLiveDeviceStory, HOME_SCREEN, SETTLE_LIMIT_FRAMES, SETTLE_STILL_FRAMES, type Screen,
} from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { WHEEL_ROW_PX as ROW_PX, WHEEL_VISIBLE_ROWS as VISIBLE_ROWS } from '../../src/views/model-wheel.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook provides teardown then. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const WHEEL = '[data-model-wheel]';
// Place the wheel past the midpoint of the third row, nearest the fourth.
const BETWEEN_ROWS_PX = 2 * ROW_PX + 30;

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

async function launchedModel(stack: Stack, screen: Screen): Promise<string | undefined> {
  await screen.waitFor(async () => stack.codexJournal().some((e) => e.method === 'thread/start'),
    'the launched resident to start its thread', 30_000);
  const start = stack.codexJournal().find((e) => e.method === 'thread/start');
  return (start?.params as { model?: string } | null)?.model;
}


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

    expect(ROW_PX, 'a wheel row is a finger target').toBeGreaterThanOrEqual(44);
    expect(VISIBLE_ROWS, 'the wheel shows five rows').toBe(5);
    expect(g.scroller.height, 'the wheel is not five rows tall').toBeCloseTo(VISIBLE_ROWS * ROW_PX, 0);
    for (const [i, row] of g.rowBoxes.entries()) {
      expect(row.height, `row ${g.ids[i]} is not a whole row tall`).toBeCloseTo(ROW_PX, 0);
      expect(row.width, `row ${g.ids[i]} is not a finger target`).toBeGreaterThanOrEqual(ROW_PX);
      expect(row.x, `row ${g.ids[i]} starts off the phone`).toBeGreaterThanOrEqual(-0.5);
      expect(row.x + row.width, `row ${g.ids[i]} runs off the phone`).toBeLessThanOrEqual(g.viewportWidth + 0.5);
    }

    // The default is the first local model returned by Ollama, sorted last here,
    // so leaving the wheel at row zero must fail.
    expect(g.ids.indexOf(g.centred), 'the wheel opened on its top row').toBeGreaterThan(0);
    expect(g.centred).toBe('qwen3:0.6b');
    expect(g.scrollTop, 'the engine did not scroll to the opening row')
      .toBeCloseTo(g.ids.indexOf(g.centred) * ROW_PX, 0);

    expect(g.band.y + g.band.height / 2, 'the band is not on the centred row')
      .toBeCloseTo(g.centredBox.y + g.centredBox.height / 2, 0);
    expect(g.band.height).toBeCloseTo(ROW_PX, 0);
    expect(g.band.y).toBeGreaterThanOrEqual(g.scroller.y - 0.5);
    expect(g.band.y + g.band.height).toBeLessThanOrEqual(g.scroller.y + g.scroller.height + 0.5);

    // A transparent row must expose the coloured band. Sample the left padding
    // to exclude text, then hide the band to verify the source of the pixel difference.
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

    // This long catalogue name fits at these metrics, so the test checks tag
    // containment and separation but does not exercise the ellipsis for longer names.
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

// Use one scroll for the whole page, with no inner height limit or scroll
// inside the launch panel.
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
      // A button can have an in-viewport rectangle while its panel clips it.
      // Check the panel boundary too.
      expect(m.bottom, `Launch here is cut off by its panel on ${harness} (${JSON.stringify(m)})`)
        .toBeLessThanOrEqual(m.panelBottom + 0.5);
      expect(m.dockScroll, `the launch panel scrolls inside itself on ${harness}`).toBe(m.dockClient);
      expect(['auto', 'scroll'], `the launch panel is a scroller on ${harness}`).not.toContain(m.overflowY);
      await screen.shot(`launch-visible-${harness}`, { fullPage: false });
    }
  }, { ollama: ['qwen3:0.6b', 'gemma4:e4b'] }, { device: HOME_SCREEN.device });
}, 90_000);


/** Claude 2.1.332's catalogue as the wheel orders it, by display name. The
 *  fake answers the launch picker's `list_models` with this catalogue. */
const CLAUDE_BY_NAME = [
  'Fable 5', 'Fable 5.1', 'Fable 5.2', 'Haiku 4.5', 'Haiku 5.5', 'Opus 4.6', 'Opus 4.7',
  'Opus 4.8', 'Opus 5', 'Opus 5.5', 'Sonnet 4.6', 'Sonnet 5', 'Sonnet 5.5',
];

/** The model the registry stores for a resident, which is what a pick-up
 *  passes back to `--model`. */
function registryModel(stack: Stack, modelId: string): string | undefined {
  const file = path.join(stack.dir, 'residents.json');
  if (!existsSync(file)) return undefined;
  const raw = JSON.parse(readFileSync(file, 'utf8')) as Record<string, { harness_model?: string }>;
  return raw[modelId]?.harness_model;
}

// Mutation: in `pwa/src/model/launch-models.ts`, have `openingId` ignore the
// harness default, and the wheel opens on Fable 5, its top row.
runIf('the Claude row shows Claude\'s 13 models by name, opens on Opus 5.5 with Launch here on screen, and Opus 4.8 launches claude-opus-4-8', async () => {
  await deviceStory('launch-wheel-claude-names', async (stack, screen) => {
    await screen.open();
    await screen.waitForSelector('[data-new-resident]');
    await screen.page.locator('[data-new-resident]').first().tap();
    await screen.waitForSelector('[data-launch-here]');
    await screen.type('[data-resident-name]', 'tunel');
    await screen.type('[data-new-dir]', 'tunel');
    await screen.page.locator('[data-harness="claude-code"]').tap();
    await screen.waitFor(async () => (await screen.count('[data-wheel-row]')) === CLAUDE_BY_NAME.length,
      'the Claude wheel to offer the catalogue', 20_000);
    await screen.waitForScrollSettle(WHEEL);

    const names = await screen.page.$$eval('[data-wheel-row]', (rows) => rows.map((r) => (r.textContent ?? '').trim()));
    expect(names, 'the rows are not Claude\'s names in order').toEqual(CLAUDE_BY_NAME);
    const centred = screen.page.locator('[data-wheel-row][data-centred]');
    expect(await centred.getAttribute('data-wheel-row')).toBe('opus');
    expect((await centred.textContent())?.trim()).toBe('Opus 5.5');

    const m = await screen.page.evaluate(() => {
      (document.getElementById('app') as HTMLElement).scrollTop = 0;
      const launch = document.querySelector('[data-launch-here]')!.getBoundingClientRect();
      const panel = (document.querySelector('.launch-dock') as HTMLElement).getBoundingClientRect();
      return { top: launch.top, bottom: launch.bottom, panelBottom: panel.bottom, innerHeight: window.innerHeight };
    });
    expect(m.innerHeight).toBe(HOME_SCREEN.height);
    expect(m.top, 'Launch here is above the screen').toBeGreaterThanOrEqual(0);
    expect(m.bottom, `Launch here is below the screen (${JSON.stringify(m)})`).toBeLessThanOrEqual(m.innerHeight);
    expect(m.bottom, `Launch here is cut off by its panel (${JSON.stringify(m)})`).toBeLessThanOrEqual(m.panelBottom + 0.5);
    await screen.assertNoOverflow();
    await screen.shot('launch-wheel-claude-names', { fullPage: false });

    await screen.page.locator('[data-wheel-row="claude-opus-4-8"]').tap();
    await screen.waitFor(async () => (await centred.getAttribute('data-wheel-row')) === 'claude-opus-4-8',
      'Opus 4.8 to reach the band');
    await screen.waitForScrollSettle(WHEEL);
    expect((await centred.textContent())?.trim()).toBe('Opus 4.8');
    await screen.shot('launch-wheel-claude-opus-4-8', { fullPage: false });
    await screen.page.locator('[data-create-launch]').first().tap();
    await screen.waitForSelector('[data-chat]', 30_000);
    const modelId = (await screen.page.locator('[data-session]').first().getAttribute('data-session'))!;
    await screen.waitFor(async () => registryModel(stack, modelId) !== undefined, 'the launch to store its model', 20_000);
    expect(registryModel(stack, modelId), 'the launch did not carry the exact id').toBe('claude-opus-4-8');
  }, {}, { device: HOME_SCREEN.device });
}, 90_000);


runIf('a launch tapped the instant a row is tapped sends the row the band shows at that instant', async () => {
  await deviceStory('launch-wheel-tap-then-launch', async (stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-tap', 'codex');

    // Click the row and Launch in one page task so no animation frame can
    // advance the smooth scroll between the two clicks.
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

    // Place the wheel between rows and click Launch in one task, before the
    // settle handler runs. Under load, smooth scrolling can finish in one or two
    // frames without a sampled intermediate position. WebKit was measured to snap
    // a `scrollTop` assignment of 118 to 132 immediately. Disable CSS snapping
    // only within this task to reproduce a wheel held between rows, then restore it.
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

    // Require a position past the row midpoint so rounding selects a different
    // row from flooring, the starting row or an already snapped position.
    expect(seen.between, `the wheel was not between rows at the tap (scrollTop ${seen.scrollTop})`)
      .toBeGreaterThan(ROW_PX / 2);
    const expected = seen.rows[Math.round(seen.scrollTop / ROW_PX)];
    expect(expected).not.toBe(seen.rows[0]);
    expect(expected).not.toBe(seen.rows[Math.floor(seen.scrollTop / ROW_PX)]);
    expect(await launchedModel(stack, screen), `the launch did not send the row nearest the band at scrollTop ${seen.scrollTop}`)
      .toBe(expected);
  }, { codexModelList: 'many' });
}, 90_000);


// Without the wheel's settle handler, keyboard scrolling stopped between rows
// in 6 of 20 measured trials. Multiple turns improve detection of its removal.
const TURNS = 8;

runIf('the wheel scrolled by an amount that is not a whole row comes to rest on a row, marked as in the band', async () => {
  await deviceStory('launch-wheel-snaps', async (_stack, screen) => {
    await screen.open();
    await chooseRow(screen, 'wheel-snap', 'codex');
    const opening = await screen.scrollTop(WHEEL);
    expect(opening % ROW_PX).toBe(0);

    for (let turn = 0; turn < TURNS; turn++) {
      // Keep focus on the wheel until its resting position is measured. Blurring
      // triggers engine snapping and could hide a wheel left between rows.
      await screen.page.evaluate(({ sel, top }) => {
        const el = document.querySelector(sel) as HTMLElement;
        el.scrollTop = top;
        el.setAttribute('tabindex', '-1');
        el.focus();
      }, { sel: WHEEL, top: opening });
      await screen.frames(SETTLE_STILL_FRAMES);
      // Two arrow-key steps scroll about 1.5 rows.
      await screen.page.keyboard.press('ArrowDown');
      await screen.page.keyboard.press('ArrowDown');
      // Measure movement from the opening row. Under load, scrolling and settling
      // can finish before sampling begins, so using the first sample would miss movement.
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
