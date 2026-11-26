// Keep viewport stubs separate from ordinary geometry stories. They reproduce
// iPhone viewport conditions that this simulator cannot generate through
// real pinch or resume gestures. Separation prevents a stubbed condition
// from being mistaken for a reproduced phone gesture.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// A timeout can leave `deviceStory` suspended in an await before its `finally`
// runs. This hook provides teardown then. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Use a simulated visible height well below the 715px layout viewport.
// This distinguishes sizing against visible area from sizing against CSS height.
const PRETEND_VISIBLE_H = 380;

// Stub only the reported visual height, leaving app rendering intact. A
// visible viewport shorter than the layout viewport reproduces the distinction
// needed after resume or pinch. This engine cannot generate it directly:
// mobile WebKit rejects `mouse.wheel`, touchscreen supports only taps, and
// changing viewport meta scale was measured to leave client height, visual
// height and scale unchanged.
// The resulting geometry checks whether the app follows the reported visual
// viewport. They do not establish that phone resume or pinch behavior is fixed.
async function pretendVisibleViewportShrinks(screen: Screen, height: number): Promise<void> {
  await screen.page.evaluate((h: number) => {
    const vv = window.visualViewport;
    if (!vv) throw new Error('this WebKit has no visualViewport — the instrument cannot run');
    // Shadow the prototype getter with a configurable instance property so it
    // can be restored. This story instead discards the page at teardown.
    Object.defineProperty(vv, 'height', { get: () => h, configurable: true });
    vv.dispatchEvent(new Event('resize'));
  }, height);
  // The resize dispatch writes styles synchronously. Wait a frame for relayout.
  await screen.nextFrame();
}

async function paneMetrics(screen: Screen) {
  return screen.page.$eval('[data-tail]', (node) => {
    const el = node as HTMLElement;
    const r = el.getBoundingClientRect();
    return {
      clientHeight: el.clientHeight,
      scrollHeight: el.scrollHeight,
      top: r.top,
      bottom: r.bottom,
      scrollable: el.scrollHeight > el.clientHeight,
      layoutViewport: document.documentElement.clientHeight,
    };
  });
}

runIf('the trace pane is sized by what the reader can see, not by the CSS viewport', async () => {
  await deviceStory('pane-follows-visible-viewport', async (stack, screen) => {
    const modelId = await stack.startResident('viewy');
    await screen.open();
    await screen.tap('viewy');
    // Force overflow so a pane that merely fits a short conversation cannot pass.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 40; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 39', 30_000);

    // First check the matching-viewport case to reject solutions that collapse
    // the pane or disable scrolling.
    const rest = await paneMetrics(screen);
    const visibleAtRest = await screen.page.evaluate(() => window.visualViewport!.height);
    expect(rest.layoutViewport).toBe(visibleAtRest);
    // The pane gets space remaining after fixed controls. Require a substantial
    // visible scroll area without duplicating the layout calculation.
    expect(rest.clientHeight).toBeGreaterThan(visibleAtRest * 0.25);
    expect(rest.bottom).toBeLessThanOrEqual(visibleAtRest + 1);
    expect(rest.scrollable).toBe(true);

    // Keep CSS height at 715px while reported visual height becomes 380px.
    // A `55vh` pane remeasures on layout-viewport changes, but measures the wrong
    // viewport here: about 393px instead of the visible-height-based 209px.
    await pretendVisibleViewportShrinks(screen, PRETEND_VISIBLE_H);
    const shrunk = await paneMetrics(screen);

    // Require unchanged layout height so shrinking the entire page cannot
    // explain the result.
    expect(shrunk.layoutViewport).toBe(rest.layoutViewport);

    // The `.session-column > *{flex:none}` rule keeps other children at their
    // sizes, so the pane must shrink with the visible viewport.
    expect(shrunk.clientHeight).toBeLessThan(rest.clientHeight);
    // Require nonzero height so hiding the pane cannot satisfy the shrink check.
    expect(shrunk.clientHeight).toBeGreaterThan(0);
    // A pane ending below the visible region also puts its newest records and
    // the composer and Stop below the visible screen.
    expect(shrunk.bottom).toBeLessThanOrEqual(PRETEND_VISIBLE_H);

    // Require native scrolling to work after the resize, beyond reporting a height.
    expect(shrunk.scrollable).toBe(true);
    const before = await screen.scrollTop('[data-tail]');
    // Two equal samples can occur before keyboard-scroll animation starts, as
    // measured across identical calls on the same build. Poll for movement
    // rather than relying on `scrollBy`'s early stable return value.
    await screen.scrollBy('[data-tail]', -600);
    await expect
      .poll(() => screen.scrollTop('[data-tail]'), { timeout: 5_000, interval: 100 })
      .toBeLessThan(before);

    await screen.shot('pane-follows-visible-viewport');
  });
}, 180_000);

// Use the iPhone 11 portrait keyboard height with suggestion bar. Half the
// viewport exceeds the operator's keyboard height and tests unrealistically
// harsh geometry.
const IPHONE_11_KEYBOARD = 336;

async function columnMetrics(screen: Screen) {
  return screen.page.evaluate(() => {
    const rect = (sel: string) => {
      const e = document.querySelector(sel);
      if (!e) throw new Error(`no ${sel} on screen`);
      return e.getBoundingClientRect();
    };
    const tail = document.querySelector('[data-tail]') as HTMLElement;
    return {
      barTop: rect('[data-session-top]').top,
      barBottom: rect('[data-session-top]').bottom,
      columnTop: rect('[data-session]').top,
      columnBottom: rect('[data-session]').bottom,
      // Measure the control edge as well as the column. A contained column can
      // still leave the reported grey gap beneath its last control.
      stopBottom: rect('.stop-slot').bottom,
      tailHeight: tail.clientHeight,
      tailScrollable: tail.scrollHeight > tail.clientHeight,
      // Match the bottom-pin tolerance used by `refreshTail`.
      tailAtBottom: tail.scrollHeight - tail.scrollTop - tail.clientHeight < 8,
      visible: window.visualViewport!.height,
    };
  });
}

// The operator reported a header above the visible screen and a grey gap
// between the sliders and keyboard. Require the header at the visible top
// and the Stop slot at the keyboard boundary.
runIf('the keyboard leaves the top anchored to the top and the sliders on the keyboard', async () => {
  await deviceStory('keyboard-anchored', async (stack, screen) => {
    const modelId = await stack.startResident('typey');
    await screen.open();
    await screen.tap('typey');
    // Force conversation overflow so pane sizing cannot pass incidentally
    // with only two short records.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 30; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 29', 30_000);

    // Establish full-screen anchoring before raising the keyboard.
    const rest = await columnMetrics(screen);
    expect(rest.columnTop).toBeGreaterThanOrEqual(-1);
    expect(rest.columnTop).toBeLessThanOrEqual(1);
    expect(Math.abs(rest.columnBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(Math.abs(rest.stopBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(rest.tailScrollable).toBe(true);

    // Simulate both the 336px reduction in visual height and iOS scrolling
    // to expose the focused composer using its focus-time geometry.
    await screen.page.focus('[data-chat]');
    const vis = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    const typing = await columnMetrics(screen);
    await screen.shot('keyboard-anchored', { fullPage: false });

    // Require the bar at the visible top, neither above it nor displaced below it.
    expect(
      typing.barTop,
      `the top of the screen is ${Math.round(vis.visibleTop - typing.barTop)}px beyond the top of the phone`,
    ).toBeGreaterThanOrEqual(vis.visibleTop - 1);
    expect(typing.barTop).toBeLessThanOrEqual(vis.visibleTop + 2);

    // Measure the Stop slot edge against the keyboard boundary. The column
    // rectangle alone cannot detect an internal gap beneath the controls.
    expect(
      typing.stopBottom,
      `${Math.round(vis.visibleBottom - typing.stopBottom)}px of dead space between the sliders and the keyboard`,
    ).toBeGreaterThanOrEqual(vis.visibleBottom - 2);
    // The controls must also remain above the keys.
    expect(
      typing.stopBottom,
      `the controls run ${Math.round(typing.stopBottom - vis.visibleBottom)}px under the keyboard`,
    ).toBeLessThanOrEqual(vis.visibleBottom + 2);

    // Shrinking the pane must preserve scrolling and the bottom-pinned view
    // of newest records.
    expect(typing.tailHeight).toBeGreaterThan(40);
    expect(typing.tailScrollable).toBe(true);
    expect(typing.tailAtBottom, 'the pane shrank away from the newest records').toBe(true);

    // Remove home-indicator clearance when the keyboard covers that edge. Check
    // computed padding rather than an implementation flag. WebKit resolves safe-area
    // insets to zero here, so only removal of the slot's 12px is measured. The
    // phone reported about 34px of grey space. Its inset contribution requires
    // a phone check.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the slot still reserves bottom clearance while the keyboard covers it — grey band between the sliders and the keys',
    ).toBe(0);

    // Dismissing the keyboard must restore full-screen anchoring.
    await screen.lowerKeyboard();
    const after = await columnMetrics(screen);
    // Restore bottom clearance when the home indicator becomes exposed again.
    // An indicator-covered flag left set would silently remove that spacing.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the bottom clearance did not come back with the keyboard gone',
    ).toBeGreaterThanOrEqual(12);

    // Pinch zoom reduces reported height by scale without covering the home
    // indicator. Preserve clearance instead of classifying that shrink as a keyboard.
    await screen.page.evaluate(() => {
      const vv = window.visualViewport!;
      Object.defineProperty(vv, 'height', { get: () => document.documentElement.clientHeight / 2, configurable: true });
      Object.defineProperty(vv, 'scale', { get: () => 2, configurable: true });
      vv.dispatchEvent(new Event('resize'));
    });
    await screen.nextFrame();
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'a pinch was mistaken for a keyboard and the clearance removed',
    ).toBeGreaterThanOrEqual(12);
    await screen.page.evaluate(() => {
      const vv = window.visualViewport as unknown as Record<string, unknown>;
      delete vv['height'];
      delete vv['scale'];
      window.visualViewport!.dispatchEvent(new Event('resize'));
    });
    await screen.nextFrame();
    expect(after.columnTop).toBeGreaterThanOrEqual(-1);
    expect(after.columnTop).toBeLessThanOrEqual(1);
    expect(Math.abs(after.columnBottom - after.visible)).toBeLessThanOrEqual(2);
    expect(Math.abs(after.stopBottom - after.visible)).toBeLessThanOrEqual(2);
    expect(after.tailScrollable).toBe(true);
  });
}, 180_000);
