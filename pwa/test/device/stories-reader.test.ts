// Reading a file to its end, measured — real WebKit, real iPhone metrics,
// against the same real `tunneld`/`tunel-cp`/resident stack the walkthrough
// boots.
//
// The complaint this answers is the operator's own, verbatim: *"it is a bit
// annoying that a 500 line file needs two
// scroll bars. One to load, and one to navigate."* Everything else in this
// repository that touches the reader answers it with declared geometry — the
// unit tests hand `renderReader` windows they made up, and the walkthrough
// runs in jsdom, which reports zero for every measurement and therefore
// cannot tell a scroller that reaches the end of a file from one that stops
// dead at the first window. These stories are the only place a file is
// actually read to its end by actually scrolling. Two are here; the two
// longest have files of their own, `stories-reader-scrollback.test.ts` and
// `stories-reader-eviction.test.ts`, so vitest runs them in parallel rather
// than one after another. Their shared fixtures are in `reader-fixtures.ts`.
//
// **What a pass here can and cannot claim.** Playwright's WebKit exposes only
// `tap` on its `touchscreen` — there is no touch-move primitive to synthesize
// a swipe with, and `Screen.scrollBy` says so in its own doc comment. So this
// is a real scroll in a real engine at iPhone metrics, driven from the
// keyboard: it proves the container scrolls, that scrolling it loads the rest
// of the file, and that the text does not move under the reader while that
// happens. It is not a finger, and it does not answer "does it feel like one
// scroll" — only the operator's own phone answers that.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { SCROLLER, proseFixture, seed, TEXT_HEAD, mixedBytes, writeFixture, openInReader, firstGutter, lastGutter, settled } from './reader-fixtures.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and a real resident on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('a 34 KB file reaches its end with one scrolling control', async () => {
  await deviceStory('reader-one-control', async (stack, screen) => {
    // **A fixture at the size the complaint was about, not the file it named.**
    // The operator's complaint was general — *"a 500 line file"* — with a large
    // Markdown file as an example of the size, not as the subject. Reading the real file therefore
    // proved nothing its *size* does not, while coupling the story to a
    // document that changes every round: it broke three times in one day on
    // ordinary edits to it, each time reporting something about the reader.
    // A fixed size costs nothing and cannot drift.
    const body = proseFixture(34 * 1024);
    // Counted in **bytes**, not in `String.length`: every ceiling either end of
    // this compares bytes, and the two agree for ASCII and for nothing else.
    const bytes = Buffer.byteLength(body, 'utf8');
    console.log(`reading a ${bytes}-byte fixture`);
    expect(bytes, 'more than one window, so scrolling has to load').toBeGreaterThan(24 * 1024);
    expect(bytes, 'under RAIL_ABOVE_BYTES, so it is a file read by scrolling').toBeLessThan(256 * 1024);
    const lastLine = body.split('\n').filter((l, i, all) => i < all.length - 1 || l !== '').length;

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notes.md': body });
    await openInReader(screen, 'alpha', 'notes.md');

    // The complaint itself, as one number. Two scroll bars is one too many:
    // this file is short enough to reach end to end by scrolling, so the rail
    // is not drawn beside it at all.
    expect(
      await screen.count('[data-reader-rail]'),
      'a file this short is read by scrolling alone — a rail beside it is the second scroll bar',
    ).toBe(0);
    expect(await firstGutter(screen), 'a file opens at its top').toBe(1);
    await screen.assertNoOverflow();
    await screen.shot('reader-one-control-top');

    // And the one control that is left actually reaches the end of the file.
    // Not "a second window appeared": the last number in the gutter is the
    // last line of the file, which is the operator's own test of whether a
    // file can be read.
    const before = await screen.scrollTop(SCROLLER);
    let last = await lastGutter(screen);
    expect(last, 'one window is not the whole file').toBeLessThan(lastLine);
    for (let i = 0; i < 40 && last < lastLine; i += 1) {
      await screen.scrollBy(SCROLLER, 8000);
      await settled(screen);
      last = await lastGutter(screen);
    }
    expect(await screen.scrollTop(SCROLLER), 'the reader scrolled').toBeGreaterThan(before);
    // By attribute, not `:nth-of-type(2)`: that counts tags among siblings and
    // a spacer is a sibling too, so it would silently select the wrong node.
    expect(
      await screen.count('[data-reader-window]'),
      'the rest of the file was loaded by scrolling, with nothing else touched',
    ).toBeGreaterThanOrEqual(2);
    expect(last, `scrolling reached line ${lastLine}, the last line of the file`).toBe(lastLine);
    expect(await screen.count('[data-reader-rail]'), 'and still no second control').toBe(0);

    await screen.assertNoOverflow();
    await screen.shot('reader-one-control-end');
  });
}, 180_000);


runIf('a refusal at the edge of a held span says why, in a sentence that fits its box', async () => {
  await deviceStory('reader-edge-refusal', async (stack, screen) => {
    writeFixture(stack.dir, 'beta', 'mixed.bin', mixedBytes());
    await stack.startResident('beta');
    await openInReader(screen, 'beta', 'mixed.bin');

    // Scoped past `.reader-refusal .banner` on purpose: that is
    // `windowRefusal`'s banner, for a file with nothing on screen at all —
    // this story is about the other one, drawn straight into `.reader-body`
    // beside text that is still there, and the two must never be confused
    // for one another by a selector loose enough to match both.
    const BANNER = '.reader-body > .banner.is-halt';

    // The first window is ordinary text; the edge the server refuses is
    // further down, past almost all of it (`TEXT_HEAD` is sized to fill
    // most of one window). One End key per stride, a real keyboard scroll in
    // the real engine: the journey is not what this story asserts (loading
    // by scrolling is the eviction and scroll-back stories'), and walking it
    // in arrow presses cost 1,500 round trips that timed out under load.
    let refused = false;
    for (let i = 0; i < 10 && !refused; i += 1) {
      await screen.page.$eval(SCROLLER, (el) => {
        el.setAttribute('tabindex', '-1');
        (el as HTMLElement).focus();
      });
      await screen.page.keyboard.press('End');
      await screen.waitForScrollSettle(SCROLLER);
      await settled(screen);
      refused = (await screen.count(BANNER)) > 0;
    }
    expect(refused, 'the reader reached the edge the server refuses').toBe(true);

    // The text already held is still there — the banner sits beside it, not
    // instead of it.
    expect(await screen.count('[data-reader-text]')).toBeGreaterThan(0);

    // The measurement this story exists for: the operator's own sentence,
    // painted where it can actually be read, not merely present in the DOM.
    await screen.assertTextInsideItsBox(BANNER);
    await screen.assertNoOverflow();
    await screen.shot('reader-edge-refusal');
  });
}, 120_000);
