// Read beyond the eviction cap and back in WebKit. Separate test files let
// Vitest run the long reader stories concurrently. See `stories-reader.test.ts`
// for simulator limits and `reader-fixtures.ts` for shared fixtures.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { WINDOW_TARGET_BYTES } from '../../src/views/reader-limits.js';
import { SCROLLER, LEDGER_LINES, LINE_BYTES, EDIT_MAX_BYTES, ledgerText, seed, openInReader, firstGutter, lastGutter, settled, roomAbove, topOfScreen, railState, watchRail, railTouches, moveReader } from './reader-fixtures.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('a file too large to edit reads on past the eviction cap in the reader, back to the top, and by scrolling to its end', async () => {
  await deviceStory('reader-eviction', async (stack, screen) => {
    const body = ledgerText(LEDGER_LINES);
    // Exceed both the eviction cap and rail threshold. An untouched rail is
    // meaningful here only if the rail is present.
    expect(body.length, 'well past 32 windows, so eviction is certain').toBeGreaterThan(33 * 24_579);
    expect(body.length, 'past RAIL_ABOVE_BYTES, so the rail is on screen').toBeGreaterThan(256 * 1024);
    expect(body.length, 'past EDIT_MAX_BYTES, so it opens in the reader').toBeGreaterThan(EDIT_MAX_BYTES);

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'ledger.txt': body });
    await openInReader(screen, 'alpha', 'ledger.txt');
    await screen.waitForSelector('[data-reader-rail]');
    await watchRail(screen);

    expect(await firstGutter(screen), 'a file opens at its top').toBe(1);
    // Record line 1's initial vertical position to compare after scrolling back.
    const home = await screen.page.evaluate(() => {
      const row = document.querySelector('.rline') as HTMLElement;
      return row.getBoundingClientRect().y;
    });
    await screen.shot('reader-eviction-top');

    // Scroll without naming byte offsets: serialized payload size determines
    // window boundaries. Direct WebKit scrolling avoids hundreds of driver
    // commands per step in this eviction and geometry test.
    //
    // Read until a few windows have been evicted. The end of the file is
    // reached by scrolling further down, after the way back up.
    const EVICTED = 4;
    let last = await lastGutter(screen);
    // Record the second window's position while the first still contains text.
    let markOffset = -1;
    let markTop = -1;
    for (let i = 0; i < 200 && (await screen.count('[data-reader-spacer]')) < EVICTED; i += 1) {
      await moveReader(screen, 20_000);
      await settled(screen);
      if (markOffset < 0 && (await screen.count('[data-reader-window]')) >= 2) {
        markOffset = await screen.secondWindowOffset();
        markTop = await roomAbove(screen, markOffset);
        expect(markTop, 'the second window sits below the first, which has text in it').toBeGreaterThan(0);
      }
      const now = await lastGutter(screen);
      expect(now, 'scrolling moves on through the file').toBeGreaterThanOrEqual(last);
      last = now;
    }

    expect(await screen.count('[data-reader-line]'), 'past LINE_COUNT_CEILING the server sends no line numbers').toBe(0);
    const spacers = await screen.count('[data-reader-spacer]');
    expect(spacers, 'reading on past the cap evicted the first windows').toBeGreaterThanOrEqual(EVICTED);
    expect(last, 'the text held is well into the file').toBeGreaterThan(30 * 96);
    const drawn = await screen.count('[data-reader-window]');
    const heldAtBottom = await screen.page.evaluate(
      () => (document.querySelector('[data-reader-scroll]') as HTMLElement).scrollHeight,
    );

    // Compare the second window's distance from the file start before and after
    // eviction of the first. A guessed or unmeasured spacer height can shift it
    // by thousands of pixels.
    expect(markOffset, 'a second window was reached on the way down').toBeGreaterThan(0);
    expect(
      await roomAbove(screen, markOffset),
      `the window at byte ${markOffset} began ${markTop}px into the file while the window above it `
      + 'still had text, and eviction must not have moved it',
    ).toBe(markTop);

    // Check that scrolling got here without using the existing rail.
    expect(
      await screen.count('[data-reader-rail]'),
      'the rail is drawn for a file this long, so not touching it is a real claim',
    ).toBe(1);
    expect(await railTouches(screen), 'nothing was asked of the rail').toBe(0);
    // The rail follows the window at the top of the screen, not the span's
    // first window: a screenshot once showed `line 1 · 0%` far down a file.
    // The ball's fraction is that window's offset over the rail's travel,
    // `total - WINDOW_TARGET_BYTES`. The line at the top of the screen lies in
    // that window, so the two agree to within one window and one line.
    const rail = await railState(screen);
    const seen = await topOfScreen(screen);
    expect(seen.line, 'the top of the screen is far from line 1').toBeGreaterThan(1000);
    const travel = body.length - WINDOW_TARGET_BYTES;
    const expected = ((seen.line - 1) * LINE_BYTES) / travel;
    expect(
      Math.abs(rail.at - expected),
      `the ball reads ${rail.at}, and line ${seen.line} at the top of the screen is ${expected.toFixed(4)} of the way`,
    ).toBeLessThan((WINDOW_TARGET_BYTES + 3 + LINE_BYTES) / travel);

    await screen.assertNoOverflow();
    await screen.shot('reader-eviction-down');

    // Spacers preserve scrollable height before their text is refetched, so
    // returning upward must not depend on waiting for each refill.
    for (let i = 0; i < 400; i += 1) {
      await moveReader(screen, -20_000);
      if (await screen.scrollTop(SCROLLER) === 0) break;
    }
    await screen.waitFor(
      async () => (await screen.count('[data-reader-loading]')) === 0 && (await firstGutter(screen)) === 1,
      'the top of the file to be refilled',
      30_000,
    );

    expect(await firstGutter(screen), 'the file starts where it started').toBe(1);
    // At scroll zero, line 1 must return to its initial pixel position. A refill
    // already preserves spacer height. An unnecessary prepend correction adds
    // to `scrollTop`, with no content above zero to absorb it, displacing line 1.
    const back = await screen.page.evaluate(() => {
      const row = document.querySelector('.rline') as HTMLElement;
      return { y: row.getBoundingClientRect().y, top: (row.closest('[data-reader-scroll]') as HTMLElement).scrollTop };
    });
    expect(back.top, 'the reader is back at the top of the file').toBe(0);
    expect(
      Math.abs(back.y - home),
      `line 1 opened at y=${home} and came back to y=${back.y}`,
    ).toBeLessThan(2);

    // All admitted windows remain present as text or spacers, so total height
    // must stay stable. Allow rounded `offsetHeight` error per window. Losing
    // a text window would change height by thousands of pixels, not this tolerance.
    const heldAtTop = await screen.page.evaluate(
      () => (document.querySelector('[data-reader-scroll]') as HTMLElement).scrollHeight,
    );
    expect(
      Math.abs(heldAtTop - heldAtBottom),
      `the file stood ${heldAtBottom}px tall at its end and ${heldAtTop}px tall back at its top`,
    ).toBeLessThanOrEqual(2 * (drawn + spacers));

    expect(await railTouches(screen), 'nothing further asked of the rail').toBe(0);
    // Check upward rail tracking too. Correct downward tracking alone would
    // not establish recovery to line 1.
    const railHome = await railState(screen);
    expect(railHome.at, `the ball came home; it reads ${railHome.at}`).toBeCloseTo(0, 2);
    expect(railHome.tag).toBe('0%');
    await screen.assertNoOverflow();
    await screen.shot('reader-eviction-home');

    // The end of the file, by scrolling. Reading all 4.2 MB window by window
    // outlasts the story under load, so the ball is first carried to three
    // quarters. From there, more than `MAX_LOADED_WINDOWS` windows remain:
    // scrolling alone evicts on the way and reaches the last line.
    const travelPx = await screen.page.evaluate(() => {
      const r = document.querySelector('[data-reader-rail]') as HTMLElement;
      const b = document.querySelector('[data-reader-ball]') as HTMLElement;
      return r.clientHeight - b.offsetHeight;
    });
    const ball = await screen.box('[data-reader-ball]');
    await screen.page.mouse.move(ball.x + ball.width / 2, ball.y + ball.height / 2);
    await screen.page.mouse.down();
    await screen.page.mouse.move(ball.x + ball.width / 2, ball.y + ball.height / 2 + travelPx * 0.75, { steps: 12 });
    await screen.page.mouse.up();
    await screen.waitFor(
      async () => (await screen.count('[data-reader-loading]')) === 0 && (await firstGutter(screen)) > LEDGER_LINES / 2,
      'the reader to jump to three quarters of the file',
    );
    const jumped = await firstGutter(screen);
    expect(LEDGER_LINES - jumped, 'more than the window cap is left to scroll').toBeGreaterThan(33 * 96);
    await screen.page.evaluate(() => {
      (window as unknown as { __railTouches: number }).__railTouches = 0;
    });

    let end = await lastGutter(screen);
    let stalled = 0;
    for (let i = 0; i < 200 && stalled < 3 && end < LEDGER_LINES; i += 1) {
      await moveReader(screen, stalled === 0 ? 20_000 : 2_000);
      await settled(screen);
      const now = await lastGutter(screen);
      if (now > end) { end = now; stalled = 0; } else stalled += 1;
    }
    expect(end, `scrolling alone reached line ${LEDGER_LINES}, the last line of the file`).toBe(LEDGER_LINES);
    const tail = await screen.page.$$eval('.rline', (rows) =>
      ((rows[rows.length - 1] as HTMLElement).querySelector('.lt')?.textContent ?? '').trimEnd());
    expect(tail).toBe(`L${String(LEDGER_LINES).padStart(6, '0')}`);
    expect(await screen.count('[data-reader-spacer]'), 'the scroll to the end evicted on the way').toBeGreaterThan(0);
    // Loaded is not on screen: scroll on until the last line is inside the
    // scroller's visible box.
    const lastOnScreen = async (): Promise<boolean> => screen.page.evaluate(() => {
      const sc = (document.querySelector('[data-reader-scroll]') as HTMLElement).getBoundingClientRect();
      const rows = document.querySelectorAll('.rline');
      const r = rows[rows.length - 1]!.getBoundingClientRect();
      return r.top >= sc.top - 0.5 && r.bottom <= sc.bottom + 0.5;
    });
    for (let i = 0; i < 20 && !(await lastOnScreen()); i += 1) await moveReader(screen, 2_000);
    expect(await lastOnScreen(), 'the last line of the file is on screen').toBe(true);
    expect(await railTouches(screen), 'the end was reached by scrolling alone').toBe(0);
    // The rail followed the scrolling all the way down.
    await screen.waitForScrollSettle(SCROLLER);
    const atEnd = await railState(screen);
    const endSeen = await topOfScreen(screen);
    expect(atEnd.at, `the ball is at the foot of the rail; it reads ${atEnd.at}`).toBeCloseTo(1, 2);
    expect(atEnd.tag).toBe('100%');
    expect(endSeen.line, 'the top of the screen is at the end of the file').toBeGreaterThan(LEDGER_LINES - 100);
    await screen.assertNoOverflow();
    await screen.shot('reader-eviction-end');
  });
}, 420_000);
