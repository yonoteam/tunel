// Measure model-picker targets and header layout in WebKit at iPhone metrics
// against the walkthrough daemon/resident stack. The walkthrough checks model
// reporting and signed switching. jsdom checks offered rows but has no layout.
// A 16px heading is about 22px tall, so converting it to a button requires an
// explicit 44px target. Long folder names must truncate without shrinking
// the chevron, folder button or gauge.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Match the 44px minimum enforced by `assertTargets` in Chromium.
// That helper cannot measure this WebKit page.
const FINGER = 44;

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


runIf('tapping the title opens the model sheet, every row is a finger target, and picking one asks for it', async () => {
  await deviceStory('model-sheet', async (stack, screen) => {
    const modelId = await stack.startResident('beta');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-model-picker="${modelId}"]`);

    expect(await screen.count('[data-model-sheet]'), 'the sheet is on screen before it was asked for')
      .toBe(0);

    // No decorative row text overlays this button, so a locator tap needs no
    // coordinate workaround.
    await screen.page.locator(`[data-model-picker="${modelId}"]`).first().tap();
    await screen.waitForSelector(`[data-model-sheet="${modelId}"]`);

    // Measure every offered row. Wrapping changes row height, and an unwrapped
    // row could be below target size even when another row passes.
    const rows = await screen.count('[data-harness-model]');
    expect(rows, 'the sheet drew no rows for a resident that offered four').toBe(4);
    for (const name of ['opus', 'sonnet', 'haiku', 'fable']) {
      await assertFingerTarget(screen, `[data-harness-model="${name}"]`);
      await screen.assertTextInsideItsBox(`[data-harness-model="${name}"]`);
    }
    // Cancel is the only sheet control when the resident offers no models.
    await assertFingerTarget(screen, '[data-model-sheet-no]');
    await screen.assertTextInsideItsBox('[data-model-sheet] h3');
    await screen.assertNoOverflow();
    await screen.shot('model-sheet-open');

    // A jsdom listener assertion cannot establish that a tap reaches this row
    // or that the pending selection remains visible after the sheet closes.
    await screen.page.locator('[data-harness-model="sonnet"]').first().tap();
    await screen.waitFor(async () => (await screen.count('[data-model-sheet]')) === 0,
      'the sheet to close on the tap that picks');
    await screen.waitForSelector('[data-harness-model-pending="sonnet"]');
    await screen.assertTextInsideItsBox('[data-session-context]');
    await screen.assertNoOverflow();
    await screen.shot('model-sheet-after-picking');
  });
}, 90_000);
