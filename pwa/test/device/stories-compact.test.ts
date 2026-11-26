// Measure gauge and folder targets, SVG geometry, the compact sheet and Settings
// in WebKit at iPhone metrics against the walkthrough daemon/resident stack.
// The walkthrough checks context polling and signed compaction end to end.
// The jsdom tests check rendering but cannot measure layout or painted strokes.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`. Safe-area insets,
// Web Push and the iOS keyboard require a phone. See `README.md`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// A timeout can leave `deviceStory` suspended inside an await before its
// `finally` runs. This hook stops the daemons and resident in that case.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Match the 44px minimum enforced by `assertTargets` in Chromium. That helper
// cannot measure elements in this WebKit page.
const FINGER = 44;


// The folder button exists even without a gauge, so it signals that the header
// has rendered. Keep this helper local: importing a test file runs its stories again.
async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.open();
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
}

// Measure position as well as size: a 44px control can still be outside the viewport.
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


// The server truncates this folder name to 48 characters and adds an
// 11-character suffix, producing a long session id as it does for a real launch.
const LONG_RESIDENT = 'a-session-directory-name-long-enough-to-fill-the-header';

// Leave `FAKE_CLAUDE_CONTEXT_POLLS` unset so the fixture sends no context reading.
// The gauge button has the same size and header layout in its dash and numbered
// states. The fixture matches `get_context_usage` regardless of JSON key order.
runIf('the gauge is a real touch target and a long session id does not break the header', async () => {
  await deviceStory('gauge-target', async (stack, screen) => {
    const modelId = await stack.startResident(LONG_RESIDENT);
    expect(modelId.length, 'the session header is being given a genuinely long id').toBeGreaterThan(50);

    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-context-gauge="${modelId}"]`);
    expect(await screen.page.locator(`[data-context-gauge="${modelId}"]`).getAttribute('data-context-pct'))
      .toBe('none');

    // The gauge is a button so `assertTargets` can measure it in Chromium.
    // Measure its target here in WebKit too.
    await assertFingerTarget(screen, `[data-context-gauge="${modelId}"]`);

    // Adding the gauge could shrink the adjacent folder target or push it off screen.
    await assertFingerTarget(screen, '[data-open-files]');

    // Valid individual targets can still widen the header beyond the viewport.
    await screen.assertNoOverflow();
    await screen.shot('gauge-target-long-id');
  });
}, 60_000);


// Read SVG attributes and rendered heights rather than duplicating constants
// from `gauge.ts`. The unit test checks arithmetic, not browser layout.
// A viewBox scales the stroke too: multiply the rendered SVG height by the
// content height in viewBox units divided by the viewBox height. For the ring,
// the outer diameter is `2*r + strokeWidth` in viewBox units.
async function folderRingGeometry(screen: Screen, modelId: string): Promise<{
  ringOuterPx: number;
  ringStrokePx: number;
  folderInkPx: number;
  folderStrokePx: number;
}> {
  return screen.page.evaluate((id) => {
    const viewBoxHeight = (svg: SVGSVGElement): number => {
      const parts = (svg.getAttribute('viewBox') ?? '0 0 0 0').trim().split(/\s+/).map(Number);
      return parts[3] ?? 0;
    };

    const ringSvg = document.querySelector(`[data-context-gauge="${id}"] svg`) as SVGSVGElement;
    const ringCircle = ringSvg.querySelector('circle') as SVGCircleElement;
    const ringR = Number(ringCircle.getAttribute('r'));
    const ringStroke = Number(ringCircle.getAttribute('stroke-width'));
    const ringViewBoxH = viewBoxHeight(ringSvg);
    const ringSvgH = ringSvg.getBoundingClientRect().height;
    const ringOuterPx = (ringSvgH * (2 * ringR + ringStroke)) / ringViewBoxH;
    const ringStrokePx = (ringSvgH * ringStroke) / ringViewBoxH;

    const folderSvg = document.querySelector('[data-folder-ink]') as SVGSVGElement;
    const folderPath = folderSvg.querySelector('path') as SVGPathElement;
    const folderViewBoxH = viewBoxHeight(folderSvg);
    const folderStrokeDeclared = Number(folderSvg.getAttribute('stroke-width'));
    const folderSvgH = folderSvg.getBoundingClientRect().height;
    const folderStrokePx = (folderSvgH * folderStrokeDeclared) / folderViewBoxH;
    const folderInkPx = folderPath.getBoundingClientRect().height + folderStrokePx;

    return { ringOuterPx, ringStrokePx, folderInkPx, folderStrokePx };
  }, modelId);
}

runIf('the folder stands about 95% as tall as the ring, stroke matched, on the real engine', async () => {
  await deviceStory('folder-ring-ratio', async (stack, screen) => {
    const modelId = await stack.startResident('alpha');
    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-context-gauge="${modelId}"]`);
    await screen.waitForSelector('[data-folder-ink]');

    const g = await folderRingGeometry(screen, modelId);
    expect(g.ringOuterPx, 'the ring actually painted something').toBeGreaterThan(0);
    expect(g.folderInkPx, 'the folder actually painted something').toBeGreaterThan(0);

    const ratio = g.folderInkPx / g.ringOuterPx;
    console.log(
      `folder ink measured ${g.folderInkPx.toFixed(2)}px against a ${g.ringOuterPx.toFixed(2)}px ring `
      + `-> ratio ${ratio.toFixed(4)} (target 0.95)`,
    );
    // The requested quantity is the folder/ring height ratio. Allow 0.03 for
    // WebKit SVG rounding that arithmetic over declared sizes does not include.
    expect(ratio, `the folder/ring ratio measured ${ratio.toFixed(4)}, not close to the 0.95 asked for`)
      .toBeGreaterThan(0.92);
    expect(ratio, `the folder/ring ratio measured ${ratio.toFixed(4)}, not close to the 0.95 asked for`)
      .toBeLessThan(0.98);

    // Matching height alone produced a visibly bolder folder. Compare rendered
    // stroke widths as well.
    expect(
      Math.abs(g.folderStrokePx - g.ringStrokePx),
      `folder stroke measured ${g.folderStrokePx.toFixed(2)}px against the ring's `
      + `${g.ringStrokePx.toFixed(2)}px`,
    ).toBeLessThan(1);

    await screen.assertNoOverflow();
    await screen.shot('folder-ring-ratio');
  });
}, 60_000);


runIf('tapping the gauge opens the sheet, and both of its buttons are reachable', async () => {
  await deviceStory('compact-sheet', async (stack, screen) => {
    const modelId = await stack.startResident('beta');
    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-context-gauge="${modelId}"]`);

    expect(await screen.count('[data-compact-sheet]'), 'the sheet is not on screen before it is asked for')
      .toBe(0);

    // No decorative row text overlays this button, so a locator tap needs none
    // of the coordinate workaround documented by `Screen.tap`.
    await screen.page.locator(`[data-context-gauge="${modelId}"]`).first().tap();
    await screen.waitForSelector(`[data-compact-sheet="${modelId}"]`);

    await assertFingerTarget(screen, '[data-compact-yes]');
    await assertFingerTarget(screen, '[data-compact-no]');
    await screen.assertTextInsideItsBox('[data-compact-sheet] h3');
    await screen.assertTextInsideItsBox('[data-compact-sheet] p');

    await screen.assertNoOverflow();
    await screen.shot('compact-sheet-open');
  });
}, 60_000);


runIf('the gear opens Settings, which shows the build id and the deploy key, and back returns to the list', async () => {
  await deviceStory('settings-screen', async (stack, screen) => {
    const modelId = await stack.startResident('gamma');
    await screen.open();
    await screen.resize(414, 896);
    await screen.waitForSelector(`[data-resident="${modelId}"]`);

    // The Settings target shares the landing masthead with link status.
    await assertFingerTarget(screen, '[data-open-settings]');
    await screen.assertNoOverflow();
    await screen.shot('settings-list-before');

    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings]');

    // Check the displayed build id against `shellCacheName`'s shape from
    // `pwa/src/build-id.mjs`. An empty element cannot identify the running build.
    const buildText = await screen.page.locator('[data-build-id]').first().innerText();
    expect(buildText, 'the build id is shown, in the shape the build actually names itself').toMatch(
      /tunel-shell-[a-f0-9]{12}/,
    );

    // Require an explicit deploy-key status, not merely a mounted control.
    const hasKey = await screen.page.locator('[data-has-deploy-key]').first().getAttribute('data-has-deploy-key');
    expect(hasKey, 'the deploy-key status says one of the two things it can say').not.toBeNull();
    expect(['true', 'false']).toContain(hasKey);

    await screen.assertNoOverflow();
    await screen.shot('settings-open');

    await assertFingerTarget(screen, '[data-settings-back]');
    await screen.page.locator('[data-settings-back]').first().tap();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    expect(await screen.count('[data-settings]'), 'settings closed rather than staying mounted underneath').toBe(0);

    await screen.assertNoOverflow();
    await screen.shot('settings-back-to-list');
  });
}, 60_000);
