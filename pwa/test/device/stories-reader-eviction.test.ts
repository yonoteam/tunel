// A file past the reader's eviction cap, read to its end and back, in real WebKit.
//
// One of the reader's device stories, in a file of its own so it runs beside
// the others rather than after them: the stories are long, and vitest runs
// files in parallel but the tests inside one file in series.
// `stories-reader.test.ts` carries the header that says what these stories
// establish and what a pass here cannot claim; the shared fixtures are in
// `reader-fixtures.ts`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';
import { SCROLLER, LINE_BYTES, LEDGER_LINES, ledgerText, offsetOf, seed, openInReader, firstGutter, lastGutter, settled, roomAbove, topOfScreen, railState, watchRail, railTouches, moveReader } from './reader-fixtures.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and a real resident on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('a file past the eviction cap still reads to its end, and back', async () => {
  await deviceStory('reader-eviction', async (stack, screen) => {
    const body = ledgerText(LEDGER_LINES);
    // Past `MAX_LOADED_WINDOWS` by a margin, and past `RAIL_ABOVE_BYTES` — so
    // the rail *is* drawn here, and "the rail was never touched" below is a
    // claim about a control that exists rather than one about its absence.
    expect(body.length, 'well past 32 windows, so eviction is certain').toBeGreaterThan(33 * 24_579);
    expect(body.length, 'past RAIL_ABOVE_BYTES, so the rail is on screen').toBeGreaterThan(256 * 1024);

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'ledger.txt': body });
    await openInReader(screen, 'alpha', 'ledger.txt');
    await screen.waitForSelector('[data-reader-rail]');
    await watchRail(screen);

    expect(await firstGutter(screen), 'a file opens at its top').toBe(1);
    // Where line 1 is, before anything moves. This is the number the whole
    // journey below has to come back to.
    const home = await screen.page.evaluate(() => {
      const row = document.querySelector('.rline') as HTMLElement;
      return row.getBoundingClientRect().y;
    });
    await screen.shot('reader-eviction-top');

    // Down, one scroll at a time, until the gutter stops advancing. Nothing
    // here names a byte offset: the server cuts windows by serialized fit, so
    // what the reader is asked is only ever "further down". Direct WebKit
    // scrolling keeps this eviction/geometry story independent of the test-
    // driver cost of sending five hundred Arrow-key commands per step.
    let last = await lastGutter(screen);
    let stalled = 0;
    // The window whose room is measured either side of eviction. Taken as soon
    // as there is a second one, while everything above it still carries text;
    // by the end of the file the window above it is certainly a spacer, since
    // it is the furthest of all of them from where the reader has got to.
    let markOffset = -1;
    let markTop = -1;
    for (let i = 0; i < 400 && stalled < 3; i += 1) {
      // The stride shrinks once the gutter has stopped moving: a full stride
      // is five hundred key presses, and spending three of those confirming a
      // file has ended costs half a minute for nothing.
      await moveReader(screen, stalled === 0 ? 20_000 : 2_000);
      await settled(screen);
      if (markOffset < 0 && (await screen.count('[data-reader-window]')) >= 2) {
        markOffset = await screen.secondWindowOffset();
        markTop = await roomAbove(screen, markOffset);
        expect(markTop, 'the second window sits below the first, which has text in it').toBeGreaterThan(0);
      }
      const now = await lastGutter(screen);
      if (now > last) {
        last = now;
        stalled = 0;
      } else {
        stalled += 1;
      }
    }

    expect(last, `scrolling alone reached line ${LEDGER_LINES}, the last line of the file`).toBe(LEDGER_LINES);
    // The gutter is not counting on its own: every line carries its own
    // number in its own text, and the offset that number implies is the end
    // of the file.
    const tail = await screen.page.$$eval('.rline', (rows) => {
      const row = rows[rows.length - 1] as HTMLElement;
      return {
        gutter: Number(row.querySelector('[data-reader-line]')?.textContent ?? '0'),
        text: (row.querySelector('.lt')?.textContent ?? '').trimEnd(),
      };
    });
    expect(tail.text).toBe(`L${String(LEDGER_LINES).padStart(6, '0')}`);
    expect(offsetOf(tail.gutter)).toBe((LEDGER_LINES - 1) * LINE_BYTES);

    // Eviction ran. A spacer is a window whose text was dropped to stay under
    // `MAX_LOADED_WINDOWS`, and it is drawn holding exactly the room that
    // text held — which is what the return journey below measures.
    const spacers = await screen.count('[data-reader-spacer]');
    expect(spacers, 'a file this long cannot hold every window, so some were evicted').toBeGreaterThan(0);
    const drawn = await screen.count('[data-reader-window]');
    const heldAtBottom = await screen.page.evaluate(
      () => (document.querySelector('[data-reader-scroll]') as HTMLElement).scrollHeight,
    );

    // The spacer's whole job, measured directly rather than inferred from a
    // screen that looks right. The window above `markOffset` carried text when
    // `markTop` was taken and has since been evicted; if its spacer holds the
    // room that text held, the distance from the top of the file to
    // `markOffset` has not changed by one pixel. A spacer drawn at a guessed
    // height, or one that collapsed because nothing measured it before it was
    // evicted, moves this by thousands.
    expect(markOffset, 'a second window was reached on the way down').toBeGreaterThan(0);
    expect(
      await roomAbove(screen, markOffset),
      `the window at byte ${markOffset} began ${markTop}px into the file while the window above it `
      + 'still had text, and eviction must not have moved it',
    ).toBe(markTop);

    // And the rail — which is on screen, because this file is over
    // `RAIL_ABOVE_BYTES` — was never part of any of it.
    expect(
      await screen.count('[data-reader-rail]'),
      'the rail is drawn for a file this long, so not touching it is a real claim',
    ).toBe(1);
    expect(
      await railTouches(screen),
      'the whole file was reached by scrolling; nothing was asked of the rail',
    ).toBe(0);

    // Untouched is not the same as truthful, and the screenshot is what said
    // so: at line 3600 of 3600 the ball sat at the top of its track with the
    // tag reading `line 1 · 0%`. It reported `spanLo`, which never moves while
    // a file is read downward — a control that is drawn, is correct at the
    // moment a file opens, and is wrong every moment after. The ball reports
    // where the *reader* is, so at the end of the file it is at the foot of
    // its travel and its tag names a line the gutter is showing.
    const rail = await railState(screen);
    const seen = await topOfScreen(screen);
    expect(rail.at, `the ball is at the foot of the rail; it reads ${rail.at}`).toBeCloseTo(1, 2);
    expect(rail.tag).toContain('100%');
    // The tag names the window the reader is in, and that window is the one on
    // screen. Two readings from two places — the tag is drawn from the app's
    // own span, the numbers beside it are the text the server sent — so them
    // agreeing is not the implementation restating itself.
    const tagLine = Number(/line (\d+)/.exec(rail.tag)?.[1] ?? '0');
    expect(
      tagLine,
      `the tag reads "${rail.tag}" while the top of the screen is line ${seen.line}`,
    ).toBe(seen.windowFirstLine);
    expect(seen.line).toBeGreaterThanOrEqual(tagLine);
    expect(seen.line, 'the line at the top of the screen is inside the window the tag names')
      .toBeLessThan(tagLine + seen.windowLines);
    // And it is the end of the file that is being named, which is the whole
    // complaint: `line 1 · 0%` here was what the screenshot showed.
    expect(seen.line, 'the reader is at the end of the file').toBeGreaterThan(LEDGER_LINES - 100);
    expect(tagLine).toBeGreaterThan(LEDGER_LINES - 200);

    await screen.assertNoOverflow();
    await screen.shot('reader-eviction-end');

    // And a tap on the ball where it now is asks for nothing. This is the
    // inverse between `railFraction` and `offsetAt` measured where it is
    // hardest to hold — the last window of a file begins past the last offset
    // a ball can point at, so the position is clamped into the travel and the
    // no-op guard has to compare against the clamped number. Break that and a
    // finger resting on the ball at the end of a file throws the span away and
    // refetches further up, one tap at a time. The line at the top of the
    // gutter is what says whether it moved.
    const ball = await screen.box('[data-reader-ball]');
    await screen.page.touchscreen.tap(ball.x + ball.width / 2, ball.y + ball.height / 2);
    await testWindow(500, 'a tap that asked for a window would have started fetching it in this');
    await settled(screen);
    expect(
      (await topOfScreen(screen)).line,
      'a tap on the ball with no travel left the reader where it was',
    ).toBe(seen.line);
    expect((await railState(screen)).at, 'and left the ball where it was').toBeCloseTo(rail.at, 2);
    // The tap is the one thing here that does touch the rail, so the count is
    // re-based rather than re-asserted at zero below.
    await screen.page.evaluate(() => {
      (window as unknown as { __railTouches: number }).__railTouches = 0;
    });

    // Back up. Every window between here and the top is either still drawn or
    // a spacer holding its room, so the way back needs no round trip to move
    // — only to put the words back where the spacers are.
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
    // The measurement this story exists for. `scrollTop` is back at zero, so a
    // reader whose spacers held the right room puts line 1 back at the exact
    // pixel it opened at — and one whose refill applied a scroll correction it
    // did not need has moved it, because that correction adds to `scrollTop`
    // and there is nowhere above zero for it to go.
    const back = await screen.page.evaluate(() => {
      const row = document.querySelector('.rline') as HTMLElement;
      return { y: row.getBoundingClientRect().y, top: (row.closest('[data-reader-scroll]') as HTMLElement).scrollTop };
    });
    expect(back.top, 'the reader is back at the top of the file').toBe(0);
    expect(
      Math.abs(back.y - home),
      `line 1 opened at y=${home} and came back to y=${back.y}`,
    ).toBeLessThan(2);

    // And the document is the height it was. Every window is admitted in both
    // states; only which of them still carry text differs. A spacer that
    // collapsed, or one drawn at a guessed height, changes this number — and
    // that is the whole reason a spacer exists. The tolerance is a rounded
    // `offsetHeight` per window: a spacer that lost its text entirely costs
    // two thousand pixels, not two.
    const heldAtTop = await screen.page.evaluate(
      () => (document.querySelector('[data-reader-scroll]') as HTMLElement).scrollHeight,
    );
    expect(
      Math.abs(heldAtTop - heldAtBottom),
      `the file stood ${heldAtBottom}px tall at its end and ${heldAtTop}px tall back at its top`,
    ).toBeLessThanOrEqual(2 * (drawn + spacers));

    expect(await railTouches(screen), 'nothing further asked of the rail').toBe(0);
    // Back at the top of the file, and the ball with it — the same fact as at
    // the end, in the other direction, and the one that would still hold if
    // the ball had simply been pinned to `spanLo` all along. Asserted anyway:
    // a ball that tracks the reader downward and not upward is half a fix.
    const railHome = await railState(screen);
    expect(railHome.at, `the ball came home; it reads ${railHome.at}`).toBeCloseTo(0, 2);
    expect(railHome.tag).toContain('line 1');
    await screen.assertNoOverflow();
    await screen.shot('reader-eviction-home');
  });
}, 420_000);
