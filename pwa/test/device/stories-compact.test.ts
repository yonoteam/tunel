// The context gauge, its sheet and the settings screen, measured — real
// WebKit at real iPhone metrics, against the same real
// `tunneld`/`tunel-cp`/resident stack the walkthrough boots.
//
// The walkthrough already proves the whole chain works: a real shim's poll
// answer survives the adapter, folds into the activity map, rides a real
// heartbeat, and lands on the gauge; a real signed `compact` frame reaches a
// real harness and comes back as a sentence on the sheet. jsdom proves the
// gauge and the sheet draw the right thing for a hand-made `ModelRow`. Neither
// says whether the gauge is actually a thumb's width, whether adding it to the
// header actually leaves the folder button on screen beside a long session id,
// or how tall the folder glyph the operator asked to match the ring actually
// paints — jsdom reports zero for every one of those, and `folderBoxPx()`'s
// own unit test is arithmetic over the numbers it was given, not a measurement
// of what a browser laid out from them.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`: safe-area insets, Web Push and the real iOS keyboard
// are outside what this harness can see at all (`README.md` in this
// directory).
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

/* ---------------------------------------------------------------------------
 * Reaching a session and the two controls in its header
 * ------------------------------------------------------------------------- */

/** Opens a resident's session from its workspace row, then waits for the
 *  header's own folder button —
 *  which exists on every session, gauge or no gauge, so it is a safe signal
 *  that the header itself has finished drawing.
 *
 *  Copied from `files.test.ts`'s own idiom rather than imported, for the
 *  reason every device stories file gives: importing from a test file would
 *  run its stories a second time. */
async function openSession(screen: Screen, modelId: string): Promise<void> {
  await screen.open();
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
}

/** Fails unless the control is a finger target and wholly inside the phone.
 *
 *  Copied from `stories-question.test.ts`, which restates `assertTargets`'s
 *  own rule (`pwa/src/views/parts.ts`) for a real page: size alone is a state
 *  a control passes in while being unreachable, so both the size and the
 *  position are checked from the same box. */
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

/* ---------------------------------------------------------------------------
 * Story 1 — the gauge is a real target and does not break the header
 * ------------------------------------------------------------------------- */

// 54 characters, which the control plane caps at 48 and extends with its own
// 11-character suffix — a genuinely long session id, produced by the server
// the way a real one is rather than typed into a fixture. Copied from
// `files.test.ts`'s own long-id story, which pins the same header against the
// folder button alone; this one is the gauge's turn, added to the header on
// the same branch and never checked against this fixture before now.
const LONG_RESIDENT = 'a-session-directory-name-long-enough-to-fill-the-header';

// This does **not** drive the gauge into its numbered state first
// (`FAKE_CLAUDE_CONTEXT_POLLS=1`, the opt-in `fake-harness.sh`'s own header
// documents). That path was tried and found broken independently of anything
// in this file: `ContextPoller::poll_line` (`crates/tunel-cp/src/bin/harness/claude.rs`)
// builds its `get_context_usage` request with `serde_json::json!({...}).to_string()`,
// and this workspace does not enable serde_json's `preserve_order` feature —
// so the object is backed by a `BTreeMap` and its keys serialize in
// **alphabetical** order: `{"request":{...},"request_id":"...","type":"control_request"}`,
// `type` last. `fake-harness.sh`'s `handle_line` recognises the poll with the
// ordered glob `*'"type":"control_request"'*'"subtype":"get_context_usage"'*)`,
// which requires `"type":"control_request"` to appear *before*
// `"subtype":"get_context_usage"` in the line. Because the real key order puts
// `type` last, the pattern never matches, `respond_context_usage` never runs,
// and the poll is silently swallowed — confirmed by feeding the fixture the
// exact byte-for-byte line the shim actually produces, outside of any test
// runner, and separately by reproducing the same timeout against the
// currently-uncommitted walkthrough story that opts into the same env var.
// Nothing here can route around it without touching `crates/` or the fixture,
// both out of this file's scope — see this task's report.
//
// What is tested below is unaffected by that defect: `contextGauge` draws an
// unconditional `<button>` whether or not a reading has ever arrived, so its
// size and the header's layout are exactly as real with a dash as with a
// number — only the ring and numeral inside it differ.
runIf('the gauge is a real touch target and a long session id does not break the header', async () => {
  await deviceStory('gauge-target', async (stack, screen) => {
    const modelId = await stack.startResident(LONG_RESIDENT);
    expect(modelId.length, 'the session header is being given a genuinely long id').toBeGreaterThan(50);

    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-context-gauge="${modelId}"]`);
    // The dash state, reached with nothing further to arrange — see the
    // comment above for why this story does not wait on a reported number.
    expect(await screen.page.locator(`[data-context-gauge="${modelId}"]`).getAttribute('data-context-pct'))
      .toBe('none');

    // The gauge itself. `contextGauge` draws a real `<button>` specifically
    // so `assertTargets` can see it; this is the real-engine half of that
    // claim, which nothing in jsdom can make.
    await assertFingerTarget(screen, `[data-context-gauge="${modelId}"]`);

    // And the folder beside it, which a control inserted ahead of it in the
    // same bar could squeeze below target or push past the edge — the exact
    // shape `files.test.ts`'s pre-existing long-id story pinned for the
    // folder alone, now with the gauge sharing the same fixed-width bar.
    await assertFingerTarget(screen, '[data-open-files]');

    // The bar itself, not only its two controls — a control that individually
    // measures fine can still have widened the row past the phone's edge.
    await screen.assertNoOverflow();
    await screen.shot('gauge-target-long-id');
  });
}, 60_000);

/* ---------------------------------------------------------------------------
 * Story 2 — the folder stands 95% as tall as the ring, on the real engine
 * ------------------------------------------------------------------------- */

/** Reads the ring's and the folder's own painted geometry out of the DOM,
 *  rather than restating `R`, `STROKE` and `FOLDER_STROKE` from `gauge.ts`
 *  here as second copies of the same numbers. Everything below is read off
 *  the live SVG: the ring's radius and stroke width come from its own
 *  `<circle>`, the folder's declared stroke width and both `viewBox` heights
 *  come from the elements' own attributes, and both heights are
 *  `getBoundingClientRect().height` — the extent a person actually sees,
 *  which is the whole reason this lives here and not in the unit test that
 *  only does arithmetic over declared numbers.
 *
 *  The formulas are the ones the operator's own ask reduces to: a viewBox
 *  scales its stroke along with everything else, so a shape's outer edge in
 *  real pixels is `renderedHeight * (contentUnits / viewBoxUnits)` for
 *  whatever content unit is being measured — `2*r + strokeWidth` for a
 *  circle's own diameter, `strokeWidth` alone for a stroke's contribution on
 *  its own. */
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
    // The assertion is the ratio, not either pixel size — the sizes are an
    // implementation of the ratio, and only the ratio is what the operator
    // asked for. A tolerance of 0.03 is generous next to a jsdom arithmetic
    // check, because this reading carries whatever WebKit's own SVG rasteriser
    // rounds to that the declared numbers do not.
    expect(ratio, `the folder/ring ratio measured ${ratio.toFixed(4)}, not close to the 0.95 asked for`)
      .toBeGreaterThan(0.92);
    expect(ratio, `the folder/ring ratio measured ${ratio.toFixed(4)}, not close to the 0.95 asked for`)
      .toBeLessThan(0.98);

    // The stroke match. A folder sized to match on height alone painted
    // visibly bolder and read as *larger* than the ring rather than equal to
    // it — this is the measurement that would have caught that, on the real
    // engine rather than as arithmetic over the two declared numbers.
    expect(
      Math.abs(g.folderStrokePx - g.ringStrokePx),
      `folder stroke measured ${g.folderStrokePx.toFixed(2)}px against the ring's `
      + `${g.ringStrokePx.toFixed(2)}px`,
    ).toBeLessThan(1);

    await screen.assertNoOverflow();
    await screen.shot('folder-ring-ratio');
  });
}, 60_000);

/* ---------------------------------------------------------------------------
 * Story 3 — the sheet opens on a tap, both buttons reachable
 * ------------------------------------------------------------------------- */

runIf('tapping the gauge opens the sheet, and both of its buttons are reachable', async () => {
  await deviceStory('compact-sheet', async (stack, screen) => {
    const modelId = await stack.startResident('beta');
    await openSession(screen, modelId);
    await screen.waitForSelector(`[data-context-gauge="${modelId}"]`);

    expect(await screen.count('[data-compact-sheet]'), 'the sheet is not on screen before it is asked for')
      .toBe(0);

    // A real `<button>`, tapped directly — nothing sits over it the way
    // `.rowhit` sits under a session row's decorative text, so a locator tap
    // is the real gesture here rather than the coordinate workaround
    // `Screen.tap` documents for that other case.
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

/* ---------------------------------------------------------------------------
 * Story 4 — Settings: the gear, the build id, the deploy-key control, and back
 * ------------------------------------------------------------------------- */

runIf('the gear opens Settings, which shows the build id and the deploy key, and back returns to the list', async () => {
  await deviceStory('settings-screen', async (stack, screen) => {
    const modelId = await stack.startResident('gamma');
    await screen.open();
    await screen.resize(414, 896);
    await screen.waitForSelector(`[data-resident="${modelId}"]`);

    // Settings is on the workspace landing; its control shares the masthead
    // with the link status.
    await assertFingerTarget(screen, '[data-open-settings]');
    await screen.assertNoOverflow();
    await screen.shot('settings-list-before');

    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings]');

    // The build id this phone is actually running — `tunel-shell-<12 hex>`,
    // `shellCacheName`'s own shape (`pwa/src/build-id.mjs`) — read off the
    // element the settings screen draws it into, not merely confirmed to
    // exist. A blank or missing build id here is indistinguishable from
    // "the masthead never carried one" to an operator who moved here looking
    // for it.
    const buildText = await screen.page.locator('[data-build-id]').first().innerText();
    expect(buildText, 'the build id is shown, in the shape the build actually names itself').toMatch(
      /tunel-shell-[a-f0-9]{12}/,
    );

    // The deploy-key control — present and saying something one way or the
    // other, not merely rendered. `data-has-deploy-key` is the attribute the
    // unit tests already read this state from.
    const hasKey = await screen.page.locator('[data-has-deploy-key]').first().getAttribute('data-has-deploy-key');
    expect(hasKey, 'the deploy-key status says one of the two things it can say').not.toBeNull();
    expect(['true', 'false']).toContain(hasKey);

    await screen.assertNoOverflow();
    await screen.shot('settings-open');

    // Back — a real target, and the workspace underneath it still contains
    // the same resident.
    await assertFingerTarget(screen, '[data-settings-back]');
    await screen.page.locator('[data-settings-back]').first().tap();
    await screen.waitForSelector(`[data-resident="${modelId}"]`);
    expect(await screen.count('[data-settings]'), 'settings closed rather than staying mounted underneath').toBe(0);

    await screen.assertNoOverflow();
    await screen.shot('settings-back-to-list');
  });
}, 60_000);
