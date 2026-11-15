// Scrolling back up through a file the reader has loaded, measured in real WebKit.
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
import { SCROLLER, proseFixture, seed, openInReader, settled,
  moveReader, directReaderMoves } from './reader-fixtures.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and a real resident on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('scrolling back up leaves the text where it was', async () => {
  await deviceStory('reader-stable', async (stack, screen) => {
    // A fixture, not a real repository file — see `proseFixture`. Sized well
    // above one window so the strides below reach a second, and well under the
    // rail threshold so this stays a story about scrolling with no rail.
    const body = proseFixture(64 * 1024);
    console.log(`reading a ${Buffer.byteLength(body, 'utf8')}-byte fixture`);
    expect(body.length, 'more than one window, so scrolling has to load')
      .toBeGreaterThan(24 * 1024);
    expect(body.length, 'under the rail threshold, so no rail is drawn')
      .toBeLessThan(256 * 1024);

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notes.md': body });
    await openInReader(screen, 'alpha', 'notes.md');

    // Scrolled in strides rather than in one jump, because the reader asks for
    // the next window only within one viewport of the end of what it holds and
    // a single stride is not guaranteed to get there: a window of wrapped
    // prose is many thousands of pixels tall, and how far a stride travels is
    // the engine's own scroll step, not a number this test may assume.
    // **Down until a second window is loaded *and* there is room below to
    // scroll back into.** The window condition alone is where this story kept
    // breaking: the strides stop the moment the second window arrives, so the
    // reader ends up wherever that happened to be — a function of how far a
    // window's worth of *this* text wraps, which is a property of the file and
    // not of the reader. The fixed distances below then had nothing to work
    // with, and the story failed saying the reader had gone back to the top.
    // Scrolling to a known depth makes those distances valid by construction
    // rather than by luck.
    // Generous rather than exact: the file's wrapping and window admission
    // decide how many strides reach a second window. Starting at a known depth
    // keeps the later journey away from either clamped edge.
    const DEPTH = 20_000;
    for (
      let i = 0;
      i < 20 && ((await screen.count('[data-reader-window]')) < 2
        || (await screen.scrollTop(SCROLLER)) < DEPTH);
      i += 1
    ) {
      await moveReader(screen, 8000);
      await settled(screen);
    }
    expect(
      await screen.count('[data-reader-window]'),
      'scrolling loaded the next window of the file',
    ).toBeGreaterThanOrEqual(2);
    expect(
      await screen.scrollTop(SCROLLER),
      'the strides reached a depth the journey below can be taken from',
    ).toBeGreaterThanOrEqual(DEPTH);

    // The second window's own offset, read off the element rather than
    // computed: the server cuts a window by serialized fit, so its start is
    // not `WINDOW_TARGET_BYTES` and a story that said so would be asserting
    // against arithmetic nobody does.
    const second = await screen.secondWindowOffset();
    expect(second, 'the second window begins somewhere past the first').toBeGreaterThan(0);

    // Off the bottom before anything is measured. Loading the last window
    // leaves the reader against the end of the file, and every one of the
    // assertions below is worth less there: an over-scroll and an exact scroll
    // both land on the same clamped number, so a reader that came back to the
    // wrong place would still read as having come back to the right one. The
    // screenshot said so before this line existed — it showed the last line of
    // the file, which is not where a story about scrolling away and back is
    // supposed to be standing.
    await moveReader(screen, -6000);
    await settled(screen);

    // Where the reader is, before anything else is asked. This assertion is
    // not scaffolding for the one below it — it is half of what "leaves the
    // text where it was" means, and the half a comparison of two boxes cannot
    // make on its own. The window that just arrived was drawn into a scroller
    // the reader is *still positioned in*; a redraw that rebuilt that
    // scroller would have sent the file back to its first line, and a
    // before/after comparison taken either side of that would agree with
    // itself at zero and pass. Measured, not reasoned: rebuilding the shell
    // on every render leaves this at 0 and every other assertion here intact.
    const anchorTop = await screen.scrollTop(SCROLLER);
    const room = await screen.page.evaluate(() => {
      const sc = document.querySelector('[data-reader-scroll]') as HTMLElement;
      return sc.scrollHeight - sc.clientHeight;
    });
    expect(
      anchorTop,
      'the text that arrived did not send the reader back to the top of the file',
    ).toBeGreaterThan(4000);
    expect(
      anchorTop,
      'the reader is somewhere in the middle of the file, so coming back to here is arithmetic and not a clamp',
    ).toBeLessThan(room - 500);
    const anchor = await screen.box(`[data-reader-window="${second}"]`);

    // Away and back to the same place. The scroll offset returns to where it
    // started, so the text must too — a reader that reflowed, dropped a
    // window's height, or corrected a scroll it did not need to correct puts
    // the same window somewhere else.
    await moveReader(screen, -4000);
    await settled(screen);
    expect(
      await screen.scrollTop(SCROLLER),
      'the text really was scrolled away from before it was scrolled back to',
    ).toBeLessThan(anchorTop - 1000);
    await moveReader(screen, 4000);
    await settled(screen);

    expect(
      await screen.scrollTop(SCROLLER),
      'the same direct WebKit distance each way puts the scroller back where it was',
    ).toBe(anchorTop);
    const after = await screen.box(`[data-reader-window="${second}"]`);
    expect(
      Math.abs(after.y - anchor.y),
      `the second window sat at y=${anchor.y} before scrolling away and y=${after.y} after coming back`,
    ).toBeLessThan(2);
    expect(
      await directReaderMoves(screen),
      'the large geometry journeys use direct WebKit scroll events, not hundreds of driver commands',
    ).toBeGreaterThanOrEqual(4);
    await screen.assertNoOverflow();
    await screen.shot('reader-stable');
  });
}, 180_000);
