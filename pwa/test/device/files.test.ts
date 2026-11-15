// The explorer and the reader, measured — real WebKit at real iPhone metrics,
// against the same real `tunneld`/`tunel-cp`/resident stack the walkthrough
// boots.
//
// These do not restate the walkthrough. `pwa/test/views/files.test.ts` and the
// walkthrough's own stories already prove the explorer is wired; both run in
// jsdom, which reports zero for every geometric measurement and implements
// neither `PointerEvent` nor `setPointerCapture`. The reader's own unit tests
// say so in their comments and deliberately cover only the document-level
// fallback branch. Four things are therefore only ever answered here:
//
//   1. that the rail's real `setPointerCapture` branch runs, and that carrying
//      the ball actually moves through the file — the text changes, and the
//      offset that came back corresponds to where the finger went;
//   2. that the folder button and the rail's ball are 44px in WebKit, not only
//      in the Chromium `check:targets` renders;
//   3. that neither the explorer nor the reader pushes anything off the side
//      of the phone — the defect class that motivated this whole layer;
//   4. that a long session id, a long path and a long file name leave the two
//      headers intact and the folder button on screen.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`: safe-area insets, Web Push and the real iOS keyboard
// are outside what this harness can see at all (`README.md` in this
// directory).
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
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

/* ---------------------------------------------------------------------------
 * The fixture file, and why its shape is load bearing
 * ------------------------------------------------------------------------- */

/** Every line of the scrub fixture is exactly this many bytes, newline
 *  included. That is the whole trick behind the correspondence assertion
 *  below: a byte offset into the file and a line number are the same fact in
 *  two units, so a window's first line number says exactly which byte the
 *  server was asked for — without the test having to be told. */
const LINE_BYTES = 64;

/** Big enough to draw a rail at all. `RAIL_ABOVE_BYTES` (256 KB,
 *  `src/views/reader-limits.ts`) is the threshold `renderReader` now applies
 *  before the server's own window ceiling ever enters into it — a file at or
 *  under that size is read by scrolling alone and gets no rail, deliberately,
 *  because a ball that cannot move is an inert control. 4864 lines is 304 KB,
 *  comfortably above the threshold, which leaves about 92% of the file
 *  (`1 - WINDOW_TARGET_BYTES / TOTAL_BYTES`) as travel.
 *
 *  Also comfortably under `LINE_COUNT_CEILING` (4 MB), above which the server
 *  stops reporting `first_line` and the gutter — the thing this file reads the
 *  offset out of — is not drawn at all. */
const LINES = 4864;
const TOTAL_BYTES = LINES * LINE_BYTES;

/** `L000692`, padded to the fixed line width. The number is in the line's own
 *  text as well as in the gutter beside it, so a window can be checked against
 *  itself: a gutter that says 692 next to a line that says `L000692` is the
 *  server and the app agreeing about which part of the file is on screen. */
function ledgerText(): string {
  let out = '';
  for (let i = 1; i <= LINES; i += 1) {
    out += `L${String(i).padStart(6, '0')}`.padEnd(LINE_BYTES - 1, ' ') + '\n';
  }
  return out;
}

/** Seeds one resident's own working directory. Written after the launch, not
 *  before: `startResident` creates the directory itself, and the explorer
 *  reads the filesystem on demand rather than from anything captured at
 *  launch. */
function seed(stackDir: string, resident: string, files: Record<string, string>): void {
  const work = path.join(stackDir, 'work', resident);
  for (const [rel, body] of Object.entries(files)) {
    const full = path.join(work, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
}

/* ---------------------------------------------------------------------------
 * Reaching the two screens
 * ------------------------------------------------------------------------- */

/** Opens the explorer the way a finger does: through the folder button in the
 *  session header.
 *
 *  A locator `.tap()` and not `Screen.tap`, which takes visible text — the
 *  button's only content is an SVG glyph. The locator route is the stronger
 *  one anyway: its actionability check requires *this* element to be the one
 *  that receives the event, which is the check standing between "present,
 *  wired and inert" and a green test. */
async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

interface ReaderState {
  /** The first line number in the gutter, which is `first_line` as the server
   *  computed it — and therefore the byte offset it answered at. */
  firstLine: number;
  /** Where the ball is, as the app itself records it. After a gesture settles
   *  this is recomputed from the *server's answer* (`railFraction(file)` in
   *  `views/files.ts`), not from where the finger went, which is what makes
   *  comparing it against the gesture's own geometry meaningful. */
  railAt: number;
  loading: boolean;
  /** The second rendered line: gutter number and the line's own text. The
   *  first is skipped because a window is a slice of bytes, not of lines, so
   *  it is normally cut mid-line. */
  second: { gutter: number; text: string } | null;
}

async function readerState(screen: Screen): Promise<ReaderState> {
  return await screen.page.evaluate(() => {
    const gutters = Array.from(document.querySelectorAll('[data-reader-line]'));
    const ball = document.querySelector('[data-reader-ball]');
    const rows = Array.from(document.querySelectorAll('.rline'));
    const secondRow = rows[1];
    const secondNum = secondRow?.querySelector('[data-reader-line]')?.textContent ?? '';
    const secondText = secondRow?.querySelector('.lt')?.textContent ?? '';
    return {
      firstLine: Number(gutters[0]?.textContent ?? '0'),
      railAt: Number(ball?.getAttribute('data-rail-at') ?? '-1'),
      loading: document.querySelector('[data-reader-loading]') !== null,
      second: secondRow ? { gutter: Number(secondNum), text: secondText.trimEnd() } : null,
    };
  });
}

/** The rail's travel in px, read the way the app reads it — `clientHeight`
 *  less the ball's own height, which is exactly the arithmetic in `span()`
 *  inside `buildRail`. Measured rather than assumed so the gesture below is
 *  expressed as a fraction of the real control. */
async function railSpan(screen: Screen): Promise<number> {
  return await screen.page.evaluate(() => {
    const rail = document.querySelector('[data-reader-rail]') as HTMLElement;
    const ball = document.querySelector('[data-reader-ball]') as HTMLElement;
    return rail.clientHeight - ball.offsetHeight;
  });
}

/** Carries the ball `dy` px down the rail with a real pointer and waits for
 *  the window that lands.
 *
 *  Stepped, not a single jump: one `pointermove` proves nothing about a
 *  gesture being tracked, and it is the tracking that the capture branch
 *  exists for. Negative `dy` drags upward.
 *
 *  Returns once the reader has settled on a window whose first line differs
 *  from the one it started on — a release that asked for nothing at all would
 *  time out here rather than pass. */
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
        const first = document.querySelector('[data-reader-line]');
        return first !== null && Number(first.textContent) !== was;
      },
      before.firstLine,
      { timeout: ACTION_TIMEOUT },
    );
  } catch {
    // Said in the product's own terms rather than as a bare timeout on a
    // `waitForFunction`: the state this catches is a rail that is carried and
    // asks for nothing, which is the whole defect the story is written
    // against and deserves to name itself.
    const stuck = await readerState(screen);
    throw new Error(
      `the ball was carried ${Math.round(dy)}px and the reader never moved through the file: `
      + `it still starts at line ${stuck.firstLine} after ${ACTION_TIMEOUT}ms `
      + `(the ball settled back at ${stuck.railAt} of the rail, loading=${stuck.loading})`,
    );
  }
  return await readerState(screen);
}

/** The byte the window on screen starts at, read out of its own gutter. Exact
 *  to within one line, because the fixture's lines are a fixed width: the
 *  window whose first line is `L` began somewhere in
 *  `[(L-1) * LINE_BYTES, L * LINE_BYTES)`. */
const offsetOf = (firstLine: number): number => (firstLine - 1) * LINE_BYTES;

/* ---------------------------------------------------------------------------
 * The stories
 * ------------------------------------------------------------------------- */

runIf('the folder button opens an explorer that fits the phone', async () => {
  await deviceStory('files-explorer', async (stack, screen) => {
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', {
      'README.md': '# alpha\n\nwhat this resident is for.\n',
      'notes/monday.md': 'a short note\n',
      'notes/tuesday.md': 'another short note\n',
    });

    await screen.open();
    await screen.tap('alpha');

    // The way in, before it is used. A 44px rule the Chromium `check:targets`
    // render already applies — but in WebKit, at real iPhone metrics, against
    // a header the server's own model id is sitting in.
    await screen.waitForSelector('[data-open-files]');
    const button = await screen.box('[data-open-files]');
    expect(button.height, 'the folder button is a finger target').toBeGreaterThanOrEqual(44);
    expect(button.width, 'the folder button is a finger target').toBeGreaterThanOrEqual(44);
    // On screen, not merely sized. A control 44px wide whose right edge is
    // past the bezel is unreachable, and that is a state a size assertion on
    // its own passes in.
    const viewport = screen.page.viewportSize()!;
    expect(button.x).toBeGreaterThanOrEqual(0);
    expect(button.x + button.width).toBeLessThanOrEqual(viewport.width + 0.5);
    await screen.shot('session-header');

    await openFiles(screen);
    await screen.waitForText('README.md');
    await screen.assertNoOverflow();
    await screen.shot('explorer');

    // A folder, and the row that goes back up out of it. Both are listings
    // the server produced, so this is also the second screen the overflow
    // check gets to see.
    await screen.tap('notes');
    await screen.waitForText('tuesday.md');
    await screen.assertNoOverflow();
    expect(await screen.text()).toContain('monday.md');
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
    await screen.tap('ledger.txt');
    await screen.waitForSelector('[data-reader-rail]');

    // The ball is a `role="slider"` carrying `data-tap`, not a `<button>`,
    // which puts it outside every selector `assertTargets` reaches except
    // that opt-in. Height only: the rail is 34px wide by design and the disc
    // it draws is smaller still — the hit area is the full height of the
    // rail's width, which is what `assertTargets` itself measures.
    const ball = await screen.box('[data-reader-ball]');
    expect(ball.height, 'the rail ball is a finger target').toBeGreaterThanOrEqual(44);

    await screen.assertNoOverflow();
    const top = await readerState(screen);
    expect(top.firstLine, 'a file opens at its top').toBe(1);
    expect(top.railAt).toBeCloseTo(0, 3);
    await screen.shot('reader-top');

    // Spying on `setPointerCapture` is normally the wrong instinct. It earns
    // its place for the reason `pointer.ts` and the stop slider's own story
    // both give: the document-level fallback silently covers for a capture
    // that never happened, so a regression to it changes nothing observable
    // about the gesture — and the fallback is the weaker route, listening in
    // the capture phase rather than retargeting the stream, so a stray finger
    // mid-drag reaches things real capture would have shielded it from. This
    // is the only thing in this repository that executes that branch.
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

    // First, all the way to the bottom — overshot, so the clamp is what
    // stops it. This is the measurement everything after it is expressed in:
    // at the foot of the rail the offset asked for *is* the scrub span
    // (`total - length`), so the file's own gutter reports it. Taking it from
    // the app this way, rather than restating `WINDOW_TARGET_BYTES` here,
    // keeps the correspondence check below free of any server constant.
    const bottom = await dragBall(screen, span * 1.5);
    expect(
      (await screen.page.evaluate(() => (window as unknown as { __captureCalls: number[] }).__captureCalls)).length,
      'the ball took the pointer capture rather than falling back to the document',
    ).toBeGreaterThan(0);
    expect(bottom.railAt).toBeCloseTo(1, 3);
    expect(bottom.firstLine, 'the bottom of the rail is not the top of the file').toBeGreaterThan(1);
    const scrubSpan = offsetOf(bottom.firstLine);
    expect(scrubSpan, 'a 304 KB file scrubs over most of itself').toBeGreaterThan(TOTAL_BYTES / 2);
    expect(scrubSpan).toBeLessThan(TOTAL_BYTES);

    // Now back up to a place that is neither end, and the assertion this
    // story exists for: the window that came back is the one the finger asked
    // for. `dragBall` already refuses to return until the text changed, so
    // what is left to check is *which* text.
    const target = 0.6;
    const back = await dragBall(screen, -span * (1 - target));

    // Where the finger went, in bytes, from the rail's measured travel and
    // the scrub span measured at the foot of it — nothing here comes from
    // inside the app's own arithmetic.
    const wanted = target * scrubSpan;
    const landed = offsetOf(back.firstLine);
    // A pixel of rail is this many bytes, so three pixels plus two lines of
    // quantisation is the whole error budget. On this fixture that is well
    // under 1% of `wanted`: a window off by even a screenful fails.
    const tolerance = 3 * (scrubSpan / span) + 2 * LINE_BYTES;
    expect(
      Math.abs(landed - wanted),
      `the ball was carried to ${(target * 100).toFixed(0)}% of the rail, which is byte ${Math.round(wanted)}, `
      + `but the window on screen starts at line ${back.firstLine} — byte ${landed}`,
    ).toBeLessThanOrEqual(tolerance);

    // And the window really is that part of the file, not a gutter counting
    // on its own: every line carries its own number in its text.
    expect(back.second).not.toBeNull();
    expect(back.second!.text).toBe(`L${String(back.second!.gutter).padStart(6, '0')}`);
    expect(back.second!.gutter).toBe(back.firstLine + 1);

    // And the ball is drawn where the file actually is. A separate fact from
    // the one above: that one is about which bytes came back, this one is
    // about where the control the operator is looking at ended up — a rail
    // whose ball snapped elsewhere after the window landed would still have
    // fetched the right text.
    expect(back.railAt).toBeCloseTo(target, 2);

    // The rail's tag, the mid-file window and the ball are all on screen at
    // once here — the state the reader spends its life in, and the one the
    // overflow check had not yet seen.
    await screen.assertNoOverflow();
    await screen.shot('reader-dragged');
  });
}, 240_000);

runIf('a long id, a long path and a long file name leave both headers intact', async () => {
  // 54 characters, which the control plane caps at 48 and then extends with
  // its own 11-character suffix: a genuinely long session id, produced by the
  // server the way a real one is rather than typed into a fixture.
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
    // The failure this is written against is the folder button being pushed
    // out of the bar by the id beside it — `margin-left:auto` and `flex:none`
    // are what stop it, and neither is visible to a test that only asks
    // whether the button exists.
    const button = await screen.box('[data-open-files]');
    expect(button.height).toBeGreaterThanOrEqual(44);
    expect(button.width).toBeGreaterThanOrEqual(44);
    expect(
      button.x + button.width,
      'a long session id must not push the folder button past the right edge',
    ).toBeLessThanOrEqual(viewport.width + 0.5);
    // And the way out of the session survived the same squeeze. This is a
    // separate fact from anything above it: the bar still fits the phone and
    // nothing overflows when the back button wraps — `‹` on one line and
    // `Sessions` on the next — so a containment check passes straight through
    // the defect. What is wrong in that state is the button's *line count*,
    // so that is what is measured: the range's client rects are its line
    // boxes, one per line, read from the rendered text rather than from any
    // pixel number a font change would falsify.
    const sessionBack = await screen.page.evaluate(() => {
      const btn = document.querySelector('[data-back]') as HTMLElement;
      const range = document.createRange();
      range.selectNodeContents(btn);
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
    // Its own size, beside the control it shares the bar with: the two are
    // both fixed affordances of the same height, and a back button taller
    // than the folder button is one that has reflowed.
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

    // Typed, not tapped: a pasted path is how a returning operator gets back
    // to where they were, and it is the one route that puts a path of this
    // length into the field in one go.
    await screen.type('[data-files-path]', DEEP);
    await screen.page.locator('[data-files-path]').first().press('Enter');
    await screen.waitForText(FILE.slice(0, 32));
    await screen.assertNoOverflow();
    await screen.shot('deep-listing');

    await screen.tap(FILE.slice(0, 32));
    await screen.waitForSelector('[data-reader]');
    await screen.assertNoOverflow();

    // The header did not break: the title gave way and the control did not.
    // `.filestitle` is `min-width:0` and ellipsised precisely so a name this
    // long collapses it rather than the bar around it, and the back button is
    // the thing that must survive that — it is the only way out of the file.
    const title = await screen.box('[data-files-title]');
    expect(title.x + title.width).toBeLessThanOrEqual(viewport.width + 0.5);
    expect(title.height, 'the file name is ellipsised onto one line, not wrapped').toBeLessThan(40);
    const back = await screen.box('[data-files-back]');
    expect(back.height, 'the way out of a file is a finger target').toBeGreaterThanOrEqual(44);
    expect(back.x).toBeGreaterThanOrEqual(0);
    expect(back.x + back.width).toBeLessThanOrEqual(viewport.width + 0.5);
    // Both controls in one row still: a bar that has grown to two rows has
    // reflowed, which is the other way this goes wrong.
    const nav = await screen.box('.filesnav');
    expect(nav.height, 'the explorer bar is still one row').toBeLessThan(80);
    await screen.shot('reader-long-name');
  });
}, 180_000);
