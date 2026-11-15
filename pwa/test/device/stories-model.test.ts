// The model picker in the session bar and the sheet it opens, measured — real
// WebKit at real iPhone metrics, against the same real
// `tunneld`/`tunel-cp`/resident stack the walkthrough boots.
//
// The walkthrough already proves the chain works: a real harness's account of
// its own model reaches the banner, and a tap sends a signed switch that
// reaches a real harness process. jsdom proves the sheet draws a row per
// offered model. Neither can say whether the title is actually a thumb's
// width now that it is a control, whether the rows in the sheet are, or
// whether making the heading a button left the folder and the gauge beside it
// on screen when the folder name is long — jsdom reports zero for every one of
// those measurements and has no layout at all.
//
// The title becoming a control is the specific risk. It was an `<h2>` sized to
// a 16px heading, which gives about 22px of height; `assertTargets` measures
// every control's box, and a bar sized for a heading does not give a button
// 44. The device layer is the only place that reading is real.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and a real resident on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** The smallest a control may be and still be aimed at with a thumb — the
 *  same rule `assertTargets` (`pwa/src/views/parts.ts`) enforces in Chromium,
 *  restated here because that function measures a hand-built DOM tree and has
 *  no way to reach into a real WebKit page. */
const FINGER = 44;

/** Opens a resident's session the way a finger does, then waits for the
 *  header's own folder button — which exists on every session and is a safe
 *  signal that the header itself has finished drawing.
 *
 *  Copied from `stories-compact.test.ts`'s own idiom rather than imported, for
 *  the reason every device stories file gives: importing from a test file
 *  would run its stories a second time. */
async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
}

/** Fails unless the control is a finger target and wholly inside the phone.
 *
 *  Copied from `stories-compact.test.ts`, which restates `assertTargets`'s own
 *  rule for a real page: size alone is a state a control passes in while being
 *  unreachable, so both the size and the position are checked from the same
 *  box. */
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

/** What the session bar is made of, measured on the real engine.
 *
 *  `overflowing` is the one thing a width cannot say on its own: an element
 *  whose text is wider than its box is one the ellipsis is actually working
 *  on, which is the difference between "the title gave way" and "the title
 *  happened to fit". */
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
      // A pixel of slack: WebKit reports fractional widths, and a title that
      // exactly fits reports the two within a rounding error of each other.
      titleOverflowing: title.scrollWidth > title.clientWidth + 1,
      chevronWidth: width('[data-title-chevron]'),
      filesWidth: width('[data-open-files]'),
      gaugeWidth: width('[data-context-gauge]'),
    };
  });
}

/* ---------------------------------------------------------------------------
 * Story 1 — the title is a control, and it is the only thing that gives way
 * ------------------------------------------------------------------------- */

// 55 characters. A folder name, not a session id: the bar prints
// `basename(dir, id)` now, so the folder is what can make the title long.
const LONG_FOLDER = 'a-project-folder-name-long-enough-to-fill-the-whole-bar';

// Two sessions in one stack, because the claim is comparative. "The title is
// the only item that gives way" cannot be read off one screen — a chevron that
// had been squeezed to nothing, or a folder button that had, would look
// perfectly ordinary on its own. Measuring the same three controls beside a
// short name and beside a long one is what makes the claim checkable.
runIf('the model picker is a finger target, and a long folder name gives way before anything else does', async () => {
  await deviceStory('model-picker-target', async (stack, screen) => {
    const shortId = await stack.startResident('alpha');
    const longId = await stack.startResident(LONG_FOLDER);
    await screen.open();
    await screen.waitForSelector(`[data-resident="${shortId}"]`);
    await screen.waitForSelector(`[data-resident="${longId}"]`);

    await openSession(screen, shortId);
    await screen.waitForSelector(`[data-model-picker="${shortId}"]`);
    // The title is a real `<button>` and `assertTargets` will measure it —
    // this is the real-engine half of that claim, and the one the explicit
    // 44px box in `sessionTitle` exists for.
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
    // The two neighbours in the same bar. Either could have been squeezed
    // below target or pushed off the edge by a title that grew into a control.
    await assertFingerTarget(screen, '[data-open-files]');
    await assertFingerTarget(screen, `[data-context-gauge="${longId}"]`);
    await screen.assertNoOverflow();
    await screen.shot('model-picker-long-folder');

    const long = await barGeometry(screen);
    // The title gave way — the ellipsis is doing work, which is the state
    // this story is named for.
    expect(long.titleOverflowing, 'the long folder name was not truncated at all').toBe(true);
    // And nothing else did. The chevron carries `flex:none` precisely so the
    // truncation is eaten out of the text and never out of the glyph that says
    // the title does something; without it there is nothing on screen to say
    // the heading is a control at all.
    expect(long.chevronWidth, 'the chevron was squeezed by a long folder name')
      .toBeCloseTo(short.chevronWidth, 0);
    expect(long.chevronWidth, 'the chevron painted nothing').toBeGreaterThan(0);
    expect(long.filesWidth, 'the folder button was squeezed by a long folder name')
      .toBeCloseTo(short.filesWidth, 0);
    expect(long.gaugeWidth, 'the gauge was squeezed by a long folder name')
      .toBeCloseTo(short.gaugeWidth, 0);
  });
}, 90_000);

/* ---------------------------------------------------------------------------
 * Story 2 — the sheet: every row a finger target, and the tap is not inert
 * ------------------------------------------------------------------------- */

runIf('tapping the title opens the model sheet, every row is a finger target, and picking one asks for it', async () => {
  await deviceStory('model-sheet', async (stack, screen) => {
    const modelId = await stack.startResident('beta');
    await screen.open();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-model-picker="${modelId}"]`);

    expect(await screen.count('[data-model-sheet]'), 'the sheet is on screen before it was asked for')
      .toBe(0);

    // A real `<button>`, tapped directly — nothing sits over it the way
    // `.rowhit` sits under a session row's decorative text, so a locator tap
    // is the real gesture here.
    await screen.page.locator(`[data-model-picker="${modelId}"]`).first().tap();
    await screen.waitForSelector(`[data-model-sheet="${modelId}"]`);

    // The resident's own four aliases, each one a row a thumb has to hit.
    // Measured per row rather than on the first: they are laid out by the same
    // rule, but a row whose text wraps is a taller box and a row that does not
    // is the one at risk, and only the engine knows which is which.
    const rows = await screen.count('[data-harness-model]');
    expect(rows, 'the sheet drew no rows for a resident that offered four').toBe(4);
    for (const name of ['opus', 'sonnet', 'haiku', 'fable']) {
      await assertFingerTarget(screen, `[data-harness-model="${name}"]`);
      await screen.assertTextInsideItsBox(`[data-harness-model="${name}"]`);
    }
    // The way out, which is this sheet's only control for a resident that
    // offered nothing at all.
    await assertFingerTarget(screen, '[data-model-sheet-no]');
    await screen.assertTextInsideItsBox('[data-model-sheet] h3');
    await screen.assertNoOverflow();
    await screen.shot('model-sheet-open');

    // And the tap is not inert. jsdom can say a listener fired; only this can
    // say a finger at these metrics reaches the row and that what follows is
    // drawn where a person would look for it — the sheet gone, and the arrow
    // in the line under the bar.
    await screen.page.locator('[data-harness-model="sonnet"]').first().tap();
    await screen.waitFor(async () => (await screen.count('[data-model-sheet]')) === 0,
      'the sheet to close on the tap that picks');
    await screen.waitForSelector('[data-harness-model-pending="sonnet"]');
    await screen.assertTextInsideItsBox('[data-session-context]');
    await screen.assertNoOverflow();
    await screen.shot('model-sheet-after-picking');
  });
}, 90_000);
