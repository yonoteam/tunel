// Reading a 500-line file required two scrollbars, one to load and one to navigate.
// Scrolling the text must also load it, without requiring a second scrollbar.
// Measure end-to-end scrolling in WebKit at
// iPhone metrics against the walkthrough daemon/resident stack. Unit tests
// and the jsdom walkthrough cannot measure whether scrolling reaches beyond
// the first window. Long stability and eviction stories have separate files
// so Vitest runs them concurrently. Shared fixtures are in `reader-fixtures.ts`.
// Playwright WebKit exposes touchscreen taps but no touch-move primitive.
// Keyboard or direct engine scrolling checks loading and text stability,
// not the feel of a finger swipe. A pass is simulator evidence. Thumb
// interaction requires a phone.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { SCROLLER, proseFixture, seed, TEXT_HEAD, mixedBytes, writeFixture, openInReader, firstGutter, lastGutter, settled } from './reader-fixtures.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('a 34 KB file reaches its end in the editor, with one scrolling control', async () => {
  await deviceStory('reader-one-control', async (stack, screen) => {
    // The reported failure concerned a 500-line file with a second scrolling
    // control. Such a file now opens whole in the editor, so the claim is
    // checked there: one scroller, no rail, and its last line reached.
    const body = proseFixture(34 * 1024);
    const bytes = Buffer.byteLength(body, 'utf8');
    expect(bytes, 'more than one read window').toBeGreaterThan(24 * 1024);
    const lines = body.split('\n').filter((l) => l !== '');
    const lastLine = lines[lines.length - 1]!;

    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notes.md': body });
    await screen.open();
    await screen.tap('alpha');
    await screen.waitForSelector('[data-open-files]');
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForText('notes.md');
    await screen.tap('notes.md');
    // Markdown opens rendered. The editor is the other side of the switch.
    await screen.waitForSelector('[data-file-rendered]');
    await screen.page.locator('[data-editor-screen] .word-switch').tap();
    await screen.waitForSelector('[data-editor-host] .cm-scroller');

    expect(await screen.count('[data-reader-rail]'), 'no rail beside the text').toBe(0);
    expect(await screen.count('.cm-scroller'), 'one scrolling control').toBe(1);
    expect(await screen.count(SCROLLER), 'no reader underneath').toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('reader-one-control-top');

    // Scroll the editor's own scroller to its end until the last line is
    // inside the scroller's visible box: drawn in the DOM is not on screen.
    const lastVisible = async (): Promise<boolean> => screen.page.$$eval('.cm-line', (rows, want) => {
      const box = (document.querySelector('.cm-scroller') as HTMLElement).getBoundingClientRect();
      const row = rows.find((r) => r.textContent === want);
      if (!row) return false;
      const r = row.getBoundingClientRect();
      return r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5;
    }, lastLine);
    for (let i = 0; i < 40 && !(await lastVisible()); i += 1) {
      await screen.page.$eval('.cm-scroller', (el) => { (el as HTMLElement).scrollTop = (el as HTMLElement).scrollHeight; });
      await screen.waitForScrollSettle('.cm-scroller');
    }
    expect(await lastVisible(), 'the last line of the file is on screen').toBe(true);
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

    // Select the edge-refusal message beside retained text. The separate
    // `.reader-refusal` one appears when no file text is displayed.
    const BANNER = '.reader-body .statusbanner.is-halt[data-reader-refused]';

    // The refused edge follows the text in `TEXT_HEAD`, near the next window.
    // Use End-key strides: this story measures the refusal, while the other
    // reader stories measure loading by scrolling. Arrow-key traversal cost
    // 1,500 driver round trips and timed out under load.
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

    // The edge refusal must preserve already loaded text.
    expect(await screen.count('[data-reader-text]')).toBeGreaterThan(0);

    // Check painted text containment, not merely presence in the DOM.
    await screen.assertTextInsideItsBox(BANNER);
    await screen.assertNoOverflow();
    await screen.shot('reader-edge-refusal');
  });
}, 120_000);
