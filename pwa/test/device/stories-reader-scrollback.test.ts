// Check scroll-position stability in WebKit. Separate test files let Vitest
// run long reader stories concurrently. See `stories-reader.test.ts` for
// simulator limits and `reader-fixtures.ts` for shared fixtures.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, HOME_SCREEN, teardownLiveDeviceStory } from './screen.js';
import { assertEarlierSpacerSwap } from './history-spacer-proof.js';
import { deviceCanRun } from './prerequisites.js';
import { SCROLLER, EDIT_MAX_BYTES, proseFixture, seed, openInReader, settled, watchRail, railTouches,
  moveReader, directReaderMoves } from './reader-fixtures.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('scrolling back up leaves the text where it was', async () => {
  await deviceStory('reader-stable', async (stack, screen) => {
    // The reader shows only files the editor will not take, so the fixture is
    // just past `EDIT_MAX_BYTES`. The rail is drawn, and the story asserts it
    // is never touched.
    const body = proseFixture(EDIT_MAX_BYTES + 64 * 1024);
    console.log(`reading a ${Buffer.byteLength(body, 'utf8')}-byte fixture`);
    expect(body.length, 'past EDIT_MAX_BYTES, so it opens in the reader')
      .toBeGreaterThan(EDIT_MAX_BYTES);

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notes.md': body });
    await openInReader(screen, 'alpha', 'notes.md');
    await watchRail(screen);

    // The reader fetches only within one viewport of the loaded span's end.
    // Wrapped window height and engine scroll steps vary, so advance until both
    // a second window and a known depth are reached. Stopping at the second
    // window alone made later fixed-distance scrolls depend on the fixture's
    // wrapping and sometimes clamp to an edge.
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

    // Read the second window's offset from the DOM. Serialized payload size,
    // not `WINDOW_TARGET_BYTES` alone, determines its boundary.
    const second = await screen.secondWindowOffset();
    expect(second, 'the second window begins somewhere past the first').toBeGreaterThan(0);

    // Move away from the file end before measuring. Clamping could make an
    // overscroll and the intended scroll return the same offset, hiding displacement.
    await moveReader(screen, -6000);
    await settled(screen);

    // Require a baseline away from both edges. Rebuilding the reader shell
    // on every render was measured to reset this offset to zero while leaving
    // the before/after box comparison unchanged.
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

    // Equal scroll distances must restore both scroll offset and text position.
    // Reflow, lost window height or unnecessary scroll correction can move the
    // text despite restoring the offset.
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
    expect(await railTouches(screen), 'nothing was asked of the rail').toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('reader-stable');
  });
}, 180_000);

runIf('a file opened by the rail prepends through the shared spacer without a scroll write', async () => {
  await deviceStory('file-reader-spacer', async (stack, screen) => {
    await stack.startResident('reader');
    seed(stack.dir, 'reader', { 'notes.md': proseFixture(EDIT_MAX_BYTES + 128 * 1024) });
    await openInReader(screen, 'reader', 'notes.md');
    const rail = screen.page.locator('[data-reader-rail] [role="slider"]');
    await rail.press('End');
    const first = screen.page.locator('[data-reader-window]').first();
    await expect.poll(async () => Number(await first.getAttribute('data-reader-window'))).toBeGreaterThan(100_000);
    await first.waitFor();
    await settled(screen);
    expect((await assertEarlierSpacerSwap(screen, SCROLLER, 'data-reader-window')).added).toBeGreaterThan(0);
    await screen.shot('file-reader-prepend', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 180_000);
