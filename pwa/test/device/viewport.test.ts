// Device stories about the trace pane and the viewport it is sized against.
//
// Separate file from `stories.test.ts` on purpose: this one carries the
// simulated-visual-viewport instrument below, which is a stand-in for an
// iPhone condition no test in this repository can produce for real, and
// keeping it beside the ordinary geometry stories would invite it being
// reached for as if it were one.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Same net as `stories.test.ts`: a vitest timeout rejects the story's promise
// while `deviceStory`'s own `finally` is still parked mid-`await`, so that
// `finally` never runs and this hook is the only teardown that happens. A new
// device test file that omits it loses the timeout net — see `live` in
// `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** The height, in CSS pixels, this story pretends the reader can actually
 *  see. Well under the real layout viewport (715px at `iPhone 11` metrics),
 *  which is what makes the two answers distinguishable: a column sized from
 *  the layout viewport is *taller than the entire visible area*, and one
 *  sized from the visible viewport ends inside it. */
const PRETEND_VISIBLE_H = 380;

/** Makes `window.visualViewport` report a shorter viewport than the CSS one,
 *  and fires the event a real iPhone fires when that happens.
 *
 *  This is an instrument, and its limits matter more than what it does. The
 *  condition being reproduced — the visual viewport being shorter than the
 *  layout viewport — is what an iPhone is in after a resume and while pinched,
 *  and it is the one condition under which `vh` and "what the reader can see"
 *  give different answers. It cannot be produced for real here, measured
 *  rather than assumed: Playwright's WebKit refuses `mouse.wheel` under mobile
 *  emulation ("Mouse wheel is not supported in mobile WebKit"), its
 *  `touchscreen` exposes only `tap` and so cannot synthesize a pinch or a
 *  drag, and mutating the `<meta name=viewport>` scale changes none of
 *  `documentElement.clientHeight`, `visualViewport.height` or
 *  `visualViewport.scale` — all three were tried and all three left every
 *  reading identical.
 *
 *  So: the browser API is stubbed, the app is not. Everything asserted below
 *  is real geometry of the real app in real WebKit; only the browser's answer
 *  to "how much can be seen" is manufactured. A pass here is evidence that
 *  the pane follows the visible viewport rather than the CSS one. It is not
 *  evidence that the defect on the operator's phone is fixed — no gesture and
 *  no resume happened. */
async function pretendVisibleViewportShrinks(screen: Screen, height: number): Promise<void> {
  await screen.page.evaluate((h: number) => {
    const vv = window.visualViewport;
    if (!vv) throw new Error('this WebKit has no visualViewport — the instrument cannot run');
    // Shadows the prototype getter on the instance. `configurable` so a story
    // could put it back; nothing does today, the page is torn down after.
    Object.defineProperty(vv, 'height', { get: () => h, configurable: true });
    vv.dispatchEvent(new Event('resize'));
  }, height);
  // The style write happens inside the dispatch; the frame is for the
  // relayout it causes.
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
    // Enough that the pane genuinely overflows: the point of the pane is that
    // it scrolls inside itself, and a pane with nothing to scroll would pass
    // every assertion below while proving nothing about a reader's screen.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 40; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 39', 30_000);

    // --- the ordinary case, where the two viewports agree ---------------
    //
    // This half passes both before and after the change and is not what the
    // story discriminates on. It is here so that a fix which followed the
    // visible viewport by collapsing the pane, or by leaving it unscrollable,
    // could not be reported as a pass.
    const rest = await paneMetrics(screen);
    const visibleAtRest = await screen.page.evaluate(() => window.visualViewport!.height);
    expect(rest.layoutViewport).toBe(visibleAtRest);
    // The pane is the column's one flexible child, so its height is what the
    // engine leaves after the bar, the slots, the composer and the sliders —
    // not a fraction this story could restate without reimplementing the
    // layout. What it can still say is what a reader would notice: the pane
    // is a substantial part of the screen, it ends inside it, and it scrolls.
    expect(rest.clientHeight).toBeGreaterThan(visibleAtRest * 0.25);
    expect(rest.bottom).toBeLessThanOrEqual(visibleAtRest + 1);
    expect(rest.scrollable).toBe(true);

    // --- the visible viewport shrinks under the app ---------------------
    //
    // The iPhone condition, simulated: `visualViewport.height` drops to 380
    // while the CSS viewport stays 715, so `55vh` and "55% of what is
    // visible" now give 393px and 209px. This is the assertion the pane's
    // `55vh` cannot satisfy — not because it fails to re-measure (it does
    // re-measure, on every layout-viewport change) but because the quantity
    // it measures is the wrong one.
    await pretendVisibleViewportShrinks(screen, PRETEND_VISIBLE_H);
    const shrunk = await paneMetrics(screen);

    // The CSS viewport genuinely did not move — without this the story could
    // be passing because the whole page got shorter, which is a different
    // thing and one `55vh` already handles.
    expect(shrunk.layoutViewport).toBe(rest.layoutViewport);

    // Smaller than it was, because less of the screen is there to hold it —
    // the fixed parts of the column keep their size and the pane is what
    // yields (`.session-column > *{flex:none}` is the rule under this).
    expect(shrunk.clientHeight).toBeLessThan(rest.clientHeight);
    // Not merely "smaller": the pane must not have vanished either, or a rule
    // that hid it would pass the line above.
    expect(shrunk.clientHeight).toBeGreaterThan(0);
    // And the whole pane must be inside the part of the screen the reader can
    // see. This is the geometric statement of the defect: a pane whose bottom
    // edge is below the visible area is one whose newest records, and the
    // composer and stop control under it, are off screen.
    expect(shrunk.bottom).toBeLessThanOrEqual(PRETEND_VISIBLE_H);

    // Still a scroller, and still one the browser itself will move — a pane
    // resized to a number is worth nothing if it stopped scrolling.
    expect(shrunk.scrollable).toBe(true);
    const before = await screen.scrollTop('[data-tail]');
    // Polled rather than read from `scrollBy`'s own return value. That value
    // is settled — it waits for two readings to agree — but two readings
    // agree just as well *before* WebKit's keyboard-scroll animation has
    // started as after it has finished, and a short press run can outrun it:
    // measured here, the identical call moved the pane on one run and
    // returned the unmoved figure on the next, on the same build. The delta
    // is the one the neighbouring stories use, for the same reason.
    await screen.scrollBy('[data-tail]', -600);
    await expect
      .poll(() => screen.scrollTop('[data-tail]'), { timeout: 5_000, interval: 100 })
      .toBeLessThan(before);

    await screen.shot('pane-follows-visible-viewport');
  });
}, 180_000);

/** The iPhone 11 portrait keyboard with its suggestion bar — a real phone's
 *  number rather than a round fraction, because half the viewport is harsher
 *  than any device the operator holds and a story tuned against it fails over
 *  cases no phone produces. */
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
      // The last control's own edge, not the column box: a box pinned to the
      // viewport with a gap inside it is exactly the gray band the operator
      // reported, and only this edge can see it.
      stopBottom: rect('.stop-slot').bottom,
      tailHeight: tail.clientHeight,
      tailScrollable: tail.scrollHeight > tail.clientHeight,
      // The same tolerance `refreshTail`'s own pin uses.
      tailAtBottom: tail.scrollHeight - tail.scrollTop - tail.clientHeight < 8,
      visible: window.visualViewport!.height,
    };
  });
}

// The operator's report, verbatim, is the specification this story asserts:
// "I type the text box, and now everything goes beyond the top of the phone.
// I have to scroll it down to put it in its right place. But its 'right
// place' is now wrong because there is a gray space between the sliders and
// the keyboard by default. ... Before, the elements were anchored to the
// bottom and when the keyboard showed up, the keyboard moved them correctly.
// Can't they stay there while the top is anchored to the top?"
runIf('the keyboard leaves the top anchored to the top and the sliders on the keyboard', async () => {
  await deviceStory('keyboard-anchored', async (stack, screen) => {
    const modelId = await stack.startResident('typey');
    await screen.open();
    await screen.tap('typey');
    // Enough conversation that the pane is a size something decides, not a
    // box that happens to fit its two records whatever the rule says.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 30; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 29', 30_000);

    // At rest the column already fills the screen edge to edge: top at the
    // top, the sliders' slot ending at the bottom. This is the anchoring the
    // keyboard must then preserve.
    const rest = await columnMetrics(screen);
    expect(rest.columnTop).toBeGreaterThanOrEqual(-1);
    expect(rest.columnTop).toBeLessThanOrEqual(1);
    expect(Math.abs(rest.columnBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(Math.abs(rest.stopBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(rest.tailScrollable).toBe(true);

    // The keyboard, both halves of it: the visual viewport loses 336px and
    // iOS scrolls to reveal the focused composer, from focus-time geometry.
    await screen.page.focus('[data-chat]');
    const vis = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    const typing = await columnMetrics(screen);
    await screen.shot('keyboard-anchored', { fullPage: false });

    // "everything goes beyond the top of the phone" — the bar must sit at the
    // visible top, neither carried off it nor floated below it.
    expect(
      typing.barTop,
      `the top of the screen is ${Math.round(vis.visibleTop - typing.barTop)}px beyond the top of the phone`,
    ).toBeGreaterThanOrEqual(vis.visibleTop - 1);
    expect(typing.barTop).toBeLessThanOrEqual(vis.visibleTop + 2);

    // "a gray space between the sliders and the keyboard" — the sliders' own
    // slot must end where the keyboard begins. Measured on the last control's
    // edge, not the column box: a box pinned to the viewport with a gap
    // inside it is exactly the band being asserted against.
    expect(
      typing.stopBottom,
      `${Math.round(vis.visibleBottom - typing.stopBottom)}px of dead space between the sliders and the keyboard`,
    ).toBeGreaterThanOrEqual(vis.visibleBottom - 2);
    // …and not below it either, or Stop and Send are under the keys.
    expect(
      typing.stopBottom,
      `the controls run ${Math.round(typing.stopBottom - vis.visibleBottom)}px under the keyboard`,
    ).toBeLessThanOrEqual(vis.visibleBottom + 2);

    // "the trace occupying what is between": still there, still a scroller,
    // and still showing the newest records — the pane shrinking must not
    // strand the reader mid-conversation with the newest lines hidden below.
    expect(typing.tailHeight).toBeGreaterThan(40);
    expect(typing.tailScrollable).toBe(true);
    expect(typing.tailAtBottom, 'the pane shrank away from the newest records').toBe(true);

    // With the keys covering the bottom edge, the slot that ends the screen
    // stops reserving clearance for a home indicator that is behind them.
    // Asserted on the computed padding, not on the flag that carries it: the
    // flag and the CSS rule are both free to be renamed so long as the
    // spacing behaves. What this engine cannot see is the inset itself —
    // Playwright resolves `env(safe-area-inset-*)` to 0 — so the 34px the
    // phone reported ("about three quarters of the stop slider" of grey) is
    // representable here only as the slot's own 12px going away; the inset's
    // share of the band is the phone's to confirm.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the slot still reserves bottom clearance while the keyboard covers it — grey band between the sliders and the keys',
    ).toBe(0);

    // And the keyboard going away restores the resting anchoring — the pane
    // does not stay keyboard-sized on a keyboard that has gone.
    await screen.lowerKeyboard();
    const after = await columnMetrics(screen);
    // Including the clearance: a phone with no keyboard has a home indicator
    // again, and a covered state that only ever went on would take the inset
    // away for the rest of the session — a loss no phone test would ever
    // catch, because nothing on the screen says clearance is missing.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the bottom clearance did not come back with the keyboard gone',
    ).toBeGreaterThanOrEqual(12);

    // A pinch is not a keyboard: it shrinks the visual viewport as much as
    // one (height is reported divided by scale), while covering nothing —
    // the home indicator is still exposed, so the clearance must stay.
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
