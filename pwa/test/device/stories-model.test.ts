// Measure model-picker targets and header layout in WebKit at iPhone metrics
// against the walkthrough daemon/resident stack. The walkthrough checks model
// reporting and signed switching. jsdom checks offered rows but has no layout.
// A 16px heading is about 22px tall, so converting it to a button requires an
// explicit 44px target. Long folder names must truncate without shrinking
// the chevron, folder button or gauge.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { deviceStory, deviceReady, teardownLiveDeviceStory, withEnv, HOME_SCREEN, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
// `assertTargets` cannot measure this WebKit page.
import { MIN_TARGET_PX as FINGER } from '../../src/views/parts.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// The fake Claude answers a resident's catalogue request with Claude 2.1.332's
// measured catalogue, so the sheet offers one row per usable value in it: every
// distinct value but the `default` row.
const CATALOGUE_VALUES = new Set((JSON.parse(readFileSync(new URL(
  '../../../crates/tunel-cp/tests/fixtures/claude-catalog-2.1.332.json', import.meta.url), 'utf8')) as {
  response: { response: { models: { value: string }[] } };
}).response.response.models.map((m) => m.value).filter((v) => v !== 'default'));

// The folder button signals that the header has rendered, even without a gauge.
// Keep this helper local: importing a test file runs its stories again.
async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
}

// Measure position as well as size: a 44px control can be outside the viewport.
// Keep this helper local to avoid running another test file's stories on import.
async function assertFingerTarget(screen: Screen, selector: string): Promise<void> {
  const box = await screen.box(selector);
  expect(box.height, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  expect(box.width, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  const viewport = screen.page.viewportSize()!;
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`)
    .toBeLessThanOrEqual(viewport.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`)
    .toBeLessThanOrEqual(viewport.height + 0.5);
}

// Require overflowing title text to distinguish exercised truncation from
// a title that happened to fit.
async function barGeometry(screen: Screen): Promise<{
  titleWidth: number;
  titleOverflowing: boolean;
  chevronWidth: number;
  filesWidth: number;
  gaugeWidth: number;
}> {
  return screen.page.evaluate(() => {
    const width = (sel: string): number => {
      const el = document.querySelector(sel);
      return el ? el.getBoundingClientRect().width : -1;
    };
    const title = document.querySelector('[data-session-title]') as HTMLElement;
    return {
      titleWidth: title.getBoundingClientRect().width,
      // Allow one pixel for fractional-width rounding when the title fits exactly.
      titleOverflowing: title.scrollWidth > title.clientWidth + 1,
      chevronWidth: width('[data-title-chevron]'),
      filesWidth: width('[data-open-files]'),
      gaugeWidth: width('[data-context-gauge]'),
    };
  });
}


// The bar displays the folder basename, so a long folder name exercises title truncation.
const LONG_FOLDER = 'a-project-folder-name-long-enough-to-fill-the-whole-bar';

// Compare short and long folder names. A single layout cannot establish that
// only the title shrank: a collapsed chevron or folder button might look intentional.
runIf('the model picker is a finger target, and a long folder name gives way before anything else does', async () => {
  await deviceStory('model-picker-target', async (stack, screen) => {
    const shortId = await stack.startResident('alpha');
    const longId = await stack.startResident(LONG_FOLDER);
    await screen.open();
    await screen.waitForSelector(`[data-resident="${shortId}"]`);
    await screen.waitForSelector(`[data-resident="${longId}"]`);

    await openSession(screen, shortId);
    await screen.waitForSelector(`[data-model-picker="${shortId}"]`);
    // Measure the 44px button target supplied by `sessionTitle` in WebKit too.
    await assertFingerTarget(screen, `[data-model-picker="${shortId}"]`);
    await screen.assertNoOverflow();
    const short = await barGeometry(screen);
    expect(short.titleOverflowing, 'a short folder name is being truncated').toBe(false);
    await screen.shot('model-picker-short-folder');

    await screen.page.locator('[data-back]').first().tap();
    await screen.waitForSelector(`[data-resident="${longId}"]`);
    await openSession(screen, longId);
    await screen.waitForSelector(`[data-model-picker="${longId}"]`);

    await assertFingerTarget(screen, `[data-model-picker="${longId}"]`);
    // A long title could shrink adjacent controls below target size or push them off screen.
    await assertFingerTarget(screen, '[data-open-files]');
    await assertFingerTarget(screen, `[data-context-gauge="${longId}"]`);
    await screen.assertNoOverflow();
    await screen.shot('model-picker-long-folder');

    const long = await barGeometry(screen);
    expect(long.titleOverflowing, 'the long folder name was not truncated at all').toBe(true);
    // The chevron's `flex:none` preserves the visual indication that the heading
    // is a control while the title text truncates.
    expect(long.chevronWidth, 'the chevron was squeezed by a long folder name')
      .toBeCloseTo(short.chevronWidth, 0);
    expect(long.chevronWidth, 'the chevron painted nothing').toBeGreaterThan(0);
    expect(long.filesWidth, 'the folder button was squeezed by a long folder name')
      .toBeCloseTo(short.filesWidth, 0);
    expect(long.gaugeWidth, 'the gauge was squeezed by a long folder name')
      .toBeCloseTo(short.gaugeWidth, 0);
  });
}, 90_000);


const SHEET = '[data-model-sheet]';
const SHEET_WHEEL = `${SHEET} [data-model-wheel]`;

async function say(screen: Screen, text: string): Promise<void> {
  await screen.type('[data-chat]', text);
  await screen.slide('[data-send]');
}

async function sheetCentred(screen: Screen): Promise<string | null> {
  return screen.page.locator(`${SHEET} [data-wheel-row][data-centred]`).getAttribute('data-wheel-row');
}

/** Tap a row of the sheet's wheel, which centres it, and wait for it to rest. */
async function centreRow(screen: Screen, id: string): Promise<void> {
  await screen.page.locator(`${SHEET} [data-wheel-row="${id}"]`).tap();
  await screen.waitFor(async () => (await sheetCentred(screen)) === id, `${id} to reach the band`);
  await screen.waitForScrollSettle(SHEET_WHEEL);
}

async function openModelSheet(screen: Screen, modelId: string): Promise<void> {
  await screen.page.locator(`[data-model-picker="${modelId}"]`).first().tap();
  await screen.waitForSelector(`[data-model-sheet="${modelId}"]`);
  await screen.waitForSelector(`${SHEET} [data-wheel-row][data-centred]`);
  await screen.waitForScrollSettle(SHEET_WHEEL);
}

/** Model, the now line, the wheel, Switch and Cancel are all wholly on the
 *  screen, and Switch and Cancel are finger targets. */
async function assertSheetOnScreen(screen: Screen): Promise<void> {
  expect(await screen.page.locator(`${SHEET} h3`).innerText()).toBe('Model');
  const viewport = screen.page.viewportSize()!;
  for (const part of [`${SHEET} h3`, `${SHEET} [data-model-sheet-line]`, SHEET_WHEEL]) {
    const box = await screen.box(part);
    expect(box.height, `${part} has no height`).toBeGreaterThan(0);
    expect(box.y, `${part} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
    expect(box.y + box.height, `${part} sits below the bottom of the phone`).toBeLessThanOrEqual(viewport.height + 0.5);
  }
  await assertFingerTarget(screen, `${SHEET} [data-model-sheet-switch]`);
  await assertFingerTarget(screen, `${SHEET} [data-model-sheet-no]`);
  expect(await screen.page.locator(`${SHEET} [data-model-sheet-switch]`).innerText()).toBe('Switch');
  expect(await screen.page.locator(`${SHEET} [data-model-sheet-no]`).innerText()).toBe('Cancel');
  await screen.assertNoOverflow();
}

// The fake reports each alias as the catalogue resolves it, so `opus` runs
// `claude-opus-5-5` and the sheet names it Opus 5.5, as Claude 2.1.332 does.
//
// Mutation: in `pwa/src/views/model-wheel.ts`, have `update` centre on the
// new opening row rather than the row in the band, and the wheel jumps to the
// newly reported model when the report arrives.
runIf('the Claude model sheet opens on Opus 5.5 with everything on screen, keeps the scrolled row when a report arrives, and Switch sends that row', async () => {
  await withEnv({ FAKE_CLAUDE_RESOLVED_MODELS: '1' }, () => deviceStory('model-sheet-claude', async (stack, screen) => {
    const modelId = await stack.startResident('tunel');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);
    await stack.waitForResidentSession(modelId);
    // The launch mandate is a turn, and a switch during a turn answers busy.
    await say(screen, 'good morning');
    await screen.waitForText('echo: good morning', 30_000);
    await screen.waitForSelector(`[data-model-picker="${modelId}"]`);

    await openModelSheet(screen, modelId);
    await screen.waitForSelector('[data-model-now="claude-opus-5-5"]', 20_000);
    expect(await screen.page.locator('[data-model-now]').innerText()).toBe('Opus 5.5');
    expect(await screen.count(`${SHEET} [data-wheel-row]`), 'the wheel does not offer the catalogue')
      .toBe(CATALOGUE_VALUES.size);
    expect(await sheetCentred(screen), 'the wheel did not open on the running model').toBe('opus');
    expect(await screen.page.locator(`${SHEET} [data-wheel-row][data-centred]`).innerText()).toBe('Opus 5.5');
    await assertSheetOnScreen(screen);
    await screen.shot('model-sheet-claude-open', { fullPage: false });

    // Off the opening row, then a model report arrives from a switch the
    // phone did not make.
    await centreRow(screen, 'claude-opus-5');
    await screen.page.locator('[data-model-now]').evaluate((el) => el.setAttribute('data-before-report', ''));
    await stack.emitRecord(modelId, '/model claude-opus-4-8');
    await screen.waitForText('Set model to claude-opus-4-8', 30_000);
    await stack.emitRecord(modelId, 'which model');
    await screen.waitForSelector('[data-model-now="claude-opus-4-8"]', 30_000);
    expect(await screen.count('[data-before-report]'), 'the now line was not drawn again').toBe(0);
    expect(await screen.page.locator('[data-model-now]').innerText()).toBe('Opus 4.8');
    await screen.nextFrame();
    expect(await sheetCentred(screen), 'the report moved the wheel off the row in the band').toBe('claude-opus-5');
    await assertSheetOnScreen(screen);
    await screen.shot('model-sheet-claude-after-report', { fullPage: false });
    await screen.waitForText('echo: which model', 30_000);

    await centreRow(screen, 'claude-sonnet-4-6');
    await screen.shot('model-sheet-claude-sonnet-4-6', { fullPage: false });
    await screen.page.locator(`${SHEET} [data-model-sheet-switch]`).tap();
    await screen.waitFor(async () => (await screen.count('[data-model-sheet-wrap]')) === 0, 'the sheet to close on Switch');
    // The fake says back the name the `/model` line carried.
    await screen.waitForText('Set model to claude-sonnet-4-6 for this session only', 30_000);
    await screen.assertNoOverflow();
    await screen.shot('model-sheet-claude-switched', { fullPage: false });
  }, {}, HOME_SCREEN));
}, 150_000);

// The fake Codex runs and lists `gpt-6.2-sol`, as in the approved drawing.
//
// Mutation: in `pwa/public/app.css`, give `.sheet .btn` a 300px top margin,
// and the sheet's heading is pushed above the top of the screen. (A taller
// wheel is not one: the sheet's flex column shrinks it to fit.)
runIf('the Codex model sheet shows Model, the now line, the wheel, Switch and Cancel on screen', async () => {
  await withEnv({ FAKE_CODEX_MODEL: 'gpt-6.2-sol', FAKE_CODEX_VERSION: '0.172.0' }, () =>
    deviceStory('model-sheet-codex', async (stack, screen) => {
      await screen.open();
      await screen.waitForSelector('[data-new-resident]');
      await screen.page.locator('[data-new-resident]').first().tap();
      await screen.waitForSelector('[data-launch-here]');
      await screen.type('[data-resident-name]', 'tunel');
      await screen.type('[data-new-dir]', 'tunel');
      await screen.page.locator('[data-harness="codex"]').tap();
      await screen.page.locator('[data-create-launch]').first().tap();
      await screen.waitForSelector('[data-chat]', 30_000);
      const modelId = (await screen.page.locator('[data-session]').first().getAttribute('data-session'))!;
      await stack.waitForResidentSession(modelId);
      await say(screen, 'still there');
      await screen.waitForText('echo: still there', 30_000);

      await openModelSheet(screen, modelId);
      await screen.waitForSelector('[data-model-now="gpt-6.2-sol"]', 20_000);
      expect(await screen.page.locator('[data-model-now]').innerText()).toBe('gpt-6.2-sol');
      expect(await sheetCentred(screen), 'the wheel did not open on the running model').toBe('gpt-6.2-sol');
      await assertSheetOnScreen(screen);
      await screen.shot('model-sheet-codex-open', { fullPage: false });
    }, {}, HOME_SCREEN));
}, 150_000);
