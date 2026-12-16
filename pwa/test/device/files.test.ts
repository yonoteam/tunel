// These stories measure the explorer and reader in WebKit at iPhone metrics
// against the walkthrough’s real `tunneld`/`tunel-cp`/resident stack. The
// jsdom view and walkthrough tests cannot measure geometry or run
// `PointerEvent` and `setPointerCapture`.
// The reader’s unit tests exercise only the document-level fallback.
//
// Check rail pointer capture and the correspondence between drag position and
// returned bytes, folder-button and rail-ball target sizes, horizontal
// overflow, and header layout with long ids, paths and filenames.
//
// A pass is confirmed in simulator (WebKit, iPhone metrics). Safe-area insets,
// Web Push and the real iOS keyboard are outside this harness. See
// `README.md`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';
import { openFiles, seed } from './reader-fixtures.js';

// Vitest timeouts can leave `deviceStory` awaiting without running its
// `finally`. This hook stops `tunneld`, `tunel-cp` and residents on that path.
// See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));


/** The fixed byte width includes the newline so gutter line numbers
 * independently identify the returned byte offset. */
const LINE_BYTES = 64;

/** The reader shows only files the editor will not take, larger than
 * `EDIT_MAX_BYTES` (4 MiB): 66,000 lines of 64 bytes, about 4.03 MiB. That is
 * also past `LINE_COUNT_CEILING` (4 MiB), so the server sends no
 * `first_line` and the reader draws no gutter. The window's position is read
 * from the line numbers written into the text. */
const LINES = 66_000;
const TOTAL_BYTES = LINES * LINE_BYTES;

/** Repeat each line number in the text and gutter so their agreement checks
 * that the server and app display the same file region. */
function ledgerText(): string {
  let out = '';
  for (let i = 1; i <= LINES; i += 1) {
    out += `L${String(i).padStart(6, '0')}`.padEnd(LINE_BYTES - 1, ' ') + '\n';
  }
  return out;
}

interface ReaderState {
  /** The server’s `first_line` determines a byte-offset interval because fixture
   * lines have fixed widths. */
  firstLine: number;
  /** After a gesture, `railFraction` in `views/files.ts` recomputes the position
   * from the returned file span and visible offset. Comparing it with drag
   * geometry checks the response rather than a retained pointer position. */
  railAt: number;
  loading: boolean;
  /** The field holds the second line’s full text and gutter number for comparison.
   * The first line is skipped because byte-window boundaries can cut it mid-line. */
  second: { gutter: number; text: string } | null;
}

/** With no gutter, the window's first line is read from the text: the
 * second row is always whole, and the first row holds the line before it. */
async function readerState(screen: Screen): Promise<ReaderState> {
  return await screen.page.evaluate(() => {
    const ball = document.querySelector('[data-reader-ball]');
    const rows = Array.from(document.querySelectorAll('.rline'));
    const secondRow = rows[1];
    const secondText = (secondRow?.querySelector('.lt')?.textContent ?? '').trimEnd();
    const secondNum = Number(/^L(\d{6})$/.exec(secondText)?.[1] ?? '0');
    return {
      firstLine: secondNum > 0 ? secondNum - 1 : 0,
      railAt: Number(ball?.getAttribute('data-rail-at') ?? '-1'),
      loading: document.querySelector('[data-reader-loading]') !== null,
      second: secondRow ? { gutter: secondNum, text: secondText } : null,
    };
  });
}

/** The helper uses the app’s rail travel calculation,
 * `clientHeight - ball.offsetHeight` in `buildRail`, so the drag fraction uses
 * measured geometry. */
async function railSpan(screen: Screen): Promise<number> {
  return await screen.page.evaluate(() => {
    const rail = document.querySelector('[data-reader-rail]') as HTMLElement;
    const ball = document.querySelector('[data-reader-ball]') as HTMLElement;
    return rail.clientHeight - ball.offsetHeight;
  });
}

/** The helper uses multiple pointer moves to exercise tracking across the rail.
 * One jump would not. Negative `dy` drags upward. Waiting for a different first
 * line makes a release that issues no read time out instead of passing. */
async function dragBall(screen: Screen, dy: number): Promise<ReaderState> {
  const before = await readerState(screen);
  const ball = await screen.box('[data-reader-ball]');
  const x = ball.x + ball.width / 2;
  const y = ball.y + ball.height / 2;
  await screen.page.mouse.move(x, y);
  await screen.page.mouse.down();
  await screen.page.mouse.move(x, y + dy, { steps: 12 });
  await screen.page.mouse.up();
  try {
    await screen.page.waitForFunction(
      (was: number) => {
        if (document.querySelector('[data-reader-loading]') !== null) return false;
        const second = document.querySelectorAll('.rline')[1]?.querySelector('.lt')?.textContent ?? '';
        const n = Number(/^L(\d{6})/.exec(second)?.[1] ?? '0');
        return n > 0 && n - 1 !== was;
      },
      before.firstLine,
      { timeout: ACTION_TIMEOUT },
    );
  } catch {
    // Report the unchanged file position and rail state so a drag that issues no
    // read is distinguishable from a generic browser timeout.
    const stuck = await readerState(screen);
    throw new Error(
      `the ball was carried ${Math.round(dy)}px and the reader never moved through the file: `
      + `it still starts at line ${stuck.firstLine} after ${ACTION_TIMEOUT}ms `
      + `(the ball settled back at ${stuck.railAt} of the rail, loading=${stuck.loading})`,
    );
  }
  return await readerState(screen);
}

/** For first line `L`, the window starts in
 * `[(L - 1) * LINE_BYTES, L * LINE_BYTES)`. The returned offset is therefore
 * accurate to one fixed-width line. */
const offsetOf = (firstLine: number): number => (firstLine - 1) * LINE_BYTES;


// A name from the operator's references folder that ran 117 px off the screen.
const LONG_NAME = 'sweller_vanmerrienboer_paas2019_cognitive_architecture.pdf';

runIf('the folder button opens an explorer that fits the phone', async () => {
  await deviceStory('files-explorer', async (stack, screen) => {
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', {
      'README.md': '# alpha\n\nwhat this resident is for.\n',
      'notes/monday.md': 'a short note\n',
      'notes/tuesday.md': 'another short note\n',
      [`notes/${LONG_NAME}`]: '',
    });

    await screen.open();
    await screen.tap('alpha');

    // Measure the 44px target in WebKit with the server-assigned id in the header,
    // supplementing the Chromium `check:targets` render.
    await screen.waitForSelector('[data-open-files]');
    const button = await screen.box('[data-open-files]');
    expect(button.height, 'the folder button is a finger target').toBeGreaterThanOrEqual(44);
    expect(button.width, 'the folder button is a finger target').toBeGreaterThanOrEqual(44);
    // A 44px target can still be unreachable beyond the viewport. Check
    // containment separately from size.
    const viewport = screen.page.viewportSize()!;
    expect(button.x).toBeGreaterThanOrEqual(0);
    expect(button.x + button.width).toBeLessThanOrEqual(viewport.width + 0.5);
    await screen.shot('session-header');

    await openFiles(screen);
    await screen.waitForText('README.md');
    await screen.assertNoOverflow();
    await screen.shot('explorer');

    // Entering a server-listed subfolder checks overflow on another listing,
    // including the route back up.
    await screen.tap('notes');
    await screen.waitForText('tuesday.md');
    await screen.assertNoOverflow();
    expect(await screen.text()).toContain('monday.md');
    // A name longer than its row ends in an ellipsis before the chevron,
    // rather than running under it and off the screen.
    const row = await screen.page.evaluate((name) => {
      const r = document.querySelector(`[data-entry="${name}"]`)!;
      const box = (r.querySelector('.name') as HTMLElement).getBoundingClientRect();
      return {
        nameRight: box.right, chevLeft: r.querySelector('.chev')!.getBoundingClientRect().left,
        clipped: (r.querySelector('.name') as HTMLElement).scrollWidth > (r.querySelector('.name') as HTMLElement).clientWidth,
        ellipsis: getComputedStyle(r.querySelector('.name')!).textOverflow,
        label: r.querySelector('.rowhit')!.getAttribute('aria-label'),
      };
    }, LONG_NAME);
    expect(row.clipped, 'the long name is cut').toBe(true);
    expect(row.ellipsis).toBe('ellipsis');
    expect(row.nameRight, 'the name stops before the chevron').toBeLessThanOrEqual(row.chevLeft);
    expect(row.label, 'the full name is still the row\u2019s label').toContain(LONG_NAME);
    await screen.shot('explorer-subfolder');
  });
}, 180_000);

runIf('the rail is carried by a real pointer and moves through the file', async () => {
  await deviceStory('files-reader', async (stack, screen) => {
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'ledger.txt': ledgerText() });

    await screen.open();
    await screen.tap('alpha');
    await openFiles(screen);
    await screen.waitForText('ledger.txt');
    // The row opens the editor, which hands a file this large to the reader.
    await screen.tap('ledger.txt');
    await screen.waitForSelector('[data-reader-rail]');
    await screen.waitForSelector('[data-too-large-to-edit]');
    expect(await screen.count('[data-reader-line]'), 'a file this large has no gutter').toBe(0);

    // The ball’s `role="slider"` is outside `assertTargets` selectors unless it
    // opts in with `data-tap`. Check height only: the rail is intentionally 34px
    // wide and its drawn disc is narrower. The hit area spans the rail width.
    const ball = await screen.box('[data-reader-ball]');
    expect(ball.height, 'the rail ball is a finger target').toBeGreaterThanOrEqual(44);

    await screen.assertNoOverflow();
    const top = await readerState(screen);
    expect(top.firstLine, 'a file opens at its top').toBe(1);
    expect(top.second?.text).toBe('L000002');
    expect(top.railAt).toBeCloseTo(0, 3);
    await screen.shot('reader-top');

    // The document-level fallback can make a drag pass without pointer capture. It
    // listens in the capture phase rather than retargeting the event stream, so it
    // can expose other elements to events during a drag. Assert capture calls
    // explicitly to detect regression to that fallback. This is the only story
    // exercising the rail’s real pointer-capture branch.
    await screen.page.evaluate(() => {
      const proto = HTMLElement.prototype as unknown as { setPointerCapture: (id: number) => void };
      const orig = proto.setPointerCapture;
      (window as unknown as { __captureCalls: number[] }).__captureCalls = [];
      proto.setPointerCapture = function (this: HTMLElement, id: number) {
        orig.call(this, id);
        (window as unknown as { __captureCalls: number[] }).__captureCalls.push(id);
      };
    });

    const span = await railSpan(screen);
    expect(span, 'a rail with no travel refuses the gesture outright').toBeGreaterThan(100);

    // Overshoot the bottom to exercise clamping and derive the scrub span
    // (`total - length`) from the returned gutter. This avoids copying
    // `WINDOW_TARGET_BYTES` into the correspondence check.
    const bottom = await dragBall(screen, span * 1.5);
    expect(
      (await screen.page.evaluate(() => (window as unknown as { __captureCalls: number[] }).__captureCalls)).length,
      'the ball took the pointer capture rather than falling back to the document',
    ).toBeGreaterThan(0);
    expect(bottom.railAt).toBeCloseTo(1, 3);
    expect(bottom.firstLine, 'the bottom of the rail is not the top of the file').toBeGreaterThan(1);
    // At the foot of the rail the tag reads the whole way: a file this large
    // has no line numbers, so the percentage alone.
    expect(await screen.page.evaluate(() => document.querySelector('[data-reader-tag]')?.textContent)).toBe('100%');
    // A tap on the ball with no travel left asks for nothing: the last window
    // starts past the rail's last offset, and the no-op guard compares
    // clamped values. Otherwise the tap would drop the span and fetch again.
    const still = await screen.box('[data-reader-ball]');
    await screen.page.touchscreen.tap(still.x + still.width / 2, still.y + still.height / 2);
    await testWindow(500, 'a tap that asked for a window would have started fetching it in this');
    const after = await readerState(screen);
    expect(after.loading, 'the tap fetched nothing').toBe(false);
    expect(after.firstLine, 'a tap on the ball with no travel left the reader where it was').toBe(bottom.firstLine);
    expect(after.railAt).toBeCloseTo(bottom.railAt, 2);
    const scrubSpan = offsetOf(bottom.firstLine);
    expect(scrubSpan, 'the file scrubs over most of itself').toBeGreaterThan(TOTAL_BYTES / 2);
    expect(scrubSpan).toBeLessThan(TOTAL_BYTES);

    // An interior target checks which bytes the drag requested. The changed-text
    // wait in `dragBall` alone would accept the wrong region.
    const target = 0.6;
    const back = await dragBall(screen, -span * (1 - target));

    // Derive the requested offset from measured rail travel and scrub span,
    // independently of the app’s calculation.
    const wanted = target * scrubSpan;
    const landed = offsetOf(back.firstLine);
    // Allow three pixels of rail travel and two lines of quantization. This
    // fixture keeps that budget below 1% of `wanted`, so an error of a screenful
    // fails.
    const tolerance = 3 * (scrubSpan / span) + 2 * LINE_BYTES;
    expect(
      Math.abs(landed - wanted),
      `the ball was carried to ${(target * 100).toFixed(0)}% of the rail, which is byte ${Math.round(wanted)}, `
      + `but the window on screen starts at line ${back.firstLine} — byte ${landed}`,
    ).toBeLessThanOrEqual(tolerance);

    expect(back.second).not.toBeNull();
    expect(back.second!.text).toBe(`L${String(back.second!.gutter).padStart(6, '0')}`);

    // Correct fetched bytes do not ensure the ball stays at the corresponding
    // position after the response. Check its final position separately.
    expect(back.railAt).toBeCloseTo(target, 2);

    // Check overflow with the tag, interior window and ball drawn together.
    await screen.assertNoOverflow();
    await screen.shot('reader-dragged');
  });
}, 240_000);

runIf('a long id, a long path and a long file name leave both headers intact', async () => {
  // The control plane truncates the 55-character name to 48 characters and
  // appends its 11-character suffix. Use a server-generated id so the test checks
  // the id format the server produces.
  const RESIDENT = 'a-session-directory-name-long-enough-to-fill-the-header';
  const DEEP = 'a-directory-with-a-deliberately-long-name/another-long-directory-name-here';
  const FILE = 'a-file-name-long-enough-to-run-off-the-right-hand-edge-of-a-phone.md';

  await deviceStory('files-long-names', async (stack, screen) => {
    const modelId = await stack.startResident(RESIDENT);
    expect(modelId.length, 'the session header is being given a genuinely long id').toBeGreaterThan(50);
    seed(stack.dir, RESIDENT, { [`${DEEP}/${FILE}`]: 'one\ntwo\nthree\n' });

    await screen.open();
    await screen.tap(RESIDENT);
    await screen.waitForSelector('[data-open-files]');

    const viewport = screen.page.viewportSize()!;
    // A long id can push the folder button out of the bar. The `margin-left:auto`
    // and `flex:none` constraints must preserve its visible geometry, which a
    // presence check cannot measure.
    const button = await screen.box('[data-open-files]');
    expect(button.height).toBeGreaterThanOrEqual(44);
    expect(button.width).toBeGreaterThanOrEqual(44);
    expect(
      button.x + button.width,
      'a long session id must not push the folder button past the right edge',
    ).toBeLessThanOrEqual(viewport.width + 0.5);
    // Containment alone accepts a back button whose label wraps over two
    // lines. Count the label text's line boxes with a Range (the drawn
    // bracket is an element and is left out), avoiding a font-dependent
    // pixel limit.
    const sessionBack = await screen.page.evaluate(() => {
      const btn = document.querySelector('[data-back]') as HTMLElement;
      const range = document.createRange();
      range.selectNodeContents(btn.lastChild!);
      const rects = Array.from(range.getClientRects());
      const box = btn.getBoundingClientRect();
      return {
        lines: rects.length,
        text: btn.textContent ?? '',
        height: box.height,
        right: box.x + box.width,
      };
    });
    expect(
      sessionBack.lines,
      `a long session id must not wrap the back button: "${sessionBack.text}" is drawn `
      + `over ${sessionBack.lines} lines`,
    ).toBe(1);
    // The back and folder buttons should have equal height. A taller back button
    // indicates reflow.
    expect(
      sessionBack.height,
      'the back button is a single-line control, the same height as the folder button beside it',
    ).toBeCloseTo(button.height, 1);
    expect(sessionBack.right).toBeLessThanOrEqual(button.x + 0.5);
    await screen.assertNoOverflow();
    await screen.shot('session-long-id');

    await openFiles(screen);
    await screen.waitForText('a-directory-with-a-deliberately-long-name');
    await screen.assertNoOverflow();

    // Pasting the full path reproduces a returning operator’s navigation and
    // inserts the long value into the field in one action.
    await screen.type('[data-files-path]', DEEP);
    await screen.page.locator('[data-files-path]').first().press('Enter');
    await screen.waitForText(FILE.slice(0, 32));
    await screen.assertNoOverflow();
    await screen.shot('deep-listing');

    await screen.tap(FILE.slice(0, 32));
    // The row opens the file in the editor, on its rendered view.
    await screen.waitForSelector('[data-file-rendered]');
    await screen.assertNoOverflow();

    // The `.session-top h2` rule uses `min-width:0` and ellipsis so a long name
    // shrinks the title without displacing Back or the App switch.
    const title = await screen.box('[data-file-title]');
    expect(title.x + title.width).toBeLessThanOrEqual(viewport.width + 0.5);
    expect(title.height, 'the file name is ellipsised onto one line, not wrapped').toBeLessThan(40);
    const sw = await screen.box('[data-editor-screen] .word-switch');
    expect(sw.x + sw.width, 'the App switch stays on screen').toBeLessThanOrEqual(viewport.width + 0.5);
    expect(sw.x, 'the App switch is right of the title').toBeGreaterThanOrEqual(title.x + title.width - 0.5);
    const back = await screen.box('[data-file-back]');
    expect(back.height, 'the way out of a file is a finger target').toBeGreaterThanOrEqual(44);
    expect(back.x).toBeGreaterThanOrEqual(0);
    expect(back.x + back.width).toBeLessThanOrEqual(viewport.width + 0.5);
    // The bar can fit horizontally while reflowing to two rows. Check height
    // separately.
    const nav = await screen.box('[data-editor-screen] > [data-session-top]');
    expect(nav.height, 'the explorer bar is still one row').toBeLessThan(80);
    await screen.shot('file-long-name');
  });
}, 180_000);
