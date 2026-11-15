// The fixtures and readings the reader's device stories share. They live
// here, outside any test file, so the stories can be spread over several
// files that vitest runs in parallel — importing from a test file would run
// its stories a second time. `stories-reader.test.ts` says what the stories
// establish and what a pass here cannot claim.
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import type { Screen } from './screen.js';

/** The one element that scrolls. Named once: every assertion below is about
 *  there being exactly one of these and no second control beside it. */
export const SCROLLER = '[data-reader-scroll]';

/* ---------------------------------------------------------------------------
 * The fixtures
 * ------------------------------------------------------------------------- */

/** Every line of the ledger fixture is exactly this many bytes, newline
 *  included — the same trick `files.test.ts` uses, at four times the width.
 *  A byte offset into the file and a line number stay the same fact in two
 *  units, so a gutter number still says which byte the server was asked for.
 *
 *  Four times wider than the 64 of `files.test.ts` for a reason that is
 *  measured rather than aesthetic. The reader's rows are 20.8px whatever they
 *  contain, and trailing whitespace hangs under `white-space:pre-wrap`, so one
 *  fixture line is one row at any of these widths — but a window is cut by
 *  *bytes*, so a wider line means fewer rows per window and less of the file
 *  to travel through. Confirmed against the real engine before it was chosen:
 *  at 64 bytes a window draws 385 rows and stands 8007px tall, at 256 it draws
 *  97 rows and stands 2017px. The eviction story below has to scroll past
 *  thirty-three windows, and 33 x 8007px of keyboard-driven scrolling is
 *  several minutes of arrow keys for exactly the same assertions. */
export const LINE_BYTES = 256;

/** Enough lines to pass `MAX_LOADED_WINDOWS` (32) with room to spare: 900 KiB
 *  against windows the server cuts at 24,579 bytes is 37 of them, so eviction
 *  is certain rather than marginal. Also comfortably under the server's
 *  `LINE_COUNT_CEILING` (4 MiB), above which `first_line` is not reported and
 *  the gutter these stories read the position out of is not drawn at all. */
export const LEDGER_LINES = 3600;

/** `L000692`, padded to the fixed line width. The number is in the line's own
 *  text as well as in the gutter beside it, so a window can be checked
 *  against itself. */
export function ledgerText(lines: number): string {
  let out = '';
  for (let i = 1; i <= lines; i += 1) {
    out += `L${String(i).padStart(6, '0')}`.padEnd(LINE_BYTES - 1, ' ') + '\n';
  }
  return out;
}

/** The byte a window starts at, read out of its own gutter. Exact to within
 *  one line, because the fixture's lines are a fixed width. */
export const offsetOf = (firstLine: number): number => (firstLine - 1) * LINE_BYTES;

/** Prose-shaped filler of about `bytes`, for a story that needs a file of a
 *  known size rather than a particular file.
 *
 *  **Why this exists.** Two stories used to read a large Markdown file
 *  from this repository. The complaint that commissioned the reader was general — *"a
 *  500 line file"* — naming such a file as an
 *  example of the **size**, not as the subject, so reading the real one proved
 *  nothing its size does not. What it did do is couple both stories to a
 *  document that changes every round: a window is cut by *serialized* fit, so
 *  backtick-dense prose returns fewer characters, shortens the loaded span, and
 *  drops the reader below the distances the stories scroll. They broke that way
 *  three times in one day, each time reporting that the *reader* had gone back
 *  to the top of the file — true, and about something else entirely.
 *
 *  Wrapping prose rather than one long run: the reader wraps, and a fixture
 *  with no break opportunities lays out differently from the text it stands in
 *  for. */
export function proseFixture(bytes: number): string {
  let out = '';
  for (let i = 1; out.length < bytes; i += 1) {
    out += `- paragraph ${i} of a file sized for this story, long enough that the `
      + 'reader has to wrap it and load more than one window to reach the end.\n';
  }
  return out.slice(0, out.lastIndexOf('\n', bytes) + 1);
}


/** Seeds one resident's own working directory. Written after the launch, not
 *  before: `startResident` creates the directory itself, and the explorer
 *  reads the filesystem on demand rather than from anything captured at
 *  launch. */
export function seed(stackDir: string, resident: string, files: Record<string, string>): void {
  const work = path.join(stackDir, 'work', resident);
  for (const [rel, body] of Object.entries(files)) {
    const full = path.join(work, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
}

/** Text first and then bytes that are not text at all.
 *
 *  Copied from `test/walkthrough/stories-reader.test.ts` rather than
 *  invented fresh, for the same reason every other helper in this file is a
 *  copy and not an import: this is a proven fixture for the exact defect
 *  under test, and a second version of it is a second thing that could
 *  disagree with the one already trusted.
 *
 *  The head has to be longer than one window's whole read — the server
 *  reads `WINDOW_TARGET_BYTES + 3` at a time and refuses the lot if any of
 *  it is not UTF-8 — or the *first* window is the refused one, which is a
 *  different screen (`stories-files.test.ts` covers it, in jsdom). 25,000
 *  bytes of text clears that, so the first window is ordinary and the
 *  second is the one the server will not serve.
 *
 *  0xff rather than NULs or spaces: both of those are perfectly good text as
 *  far as `from_utf8` is concerned, and a fixture made of them would never
 *  be refused at all. */
export const TEXT_HEAD = 'text\n'.repeat(5000);
export const mixedBytes = (): Buffer =>
  Buffer.concat([Buffer.from(TEXT_HEAD), Buffer.alloc(30000, 0xff)]);

/** Writes one file into a resident's own working directory, bytes and all —
 *  `seed` above only ever takes a `string`, and a `Buffer` of 0xff is not
 *  one. Copied from the walkthrough alongside `mixedBytes`, for the same
 *  reason. */
export function writeFixture(stackDir: string, resident: string, name: string, body: string | Buffer): void {
  const dir = path.join(stackDir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, name), body);
}

/* ---------------------------------------------------------------------------
 * Reaching the reader
 * ------------------------------------------------------------------------- */

/** Opens the explorer the way a finger does: through the folder button in the
 *  session header.
 *
 *  Copied from `files.test.ts` rather than imported, for the reason the
 *  walkthrough's later story files copy `story()`: importing a helper out of
 *  a test file loads that file, and vitest then runs its stories a second
 *  time — three more real stacks, in a worker already running one.
 *
 *  A locator `.tap()` and not `Screen.tap`, which takes visible text — the
 *  button's only content is an SVG glyph. */
export async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

/** Opens a resident's file in the reader, and returns once the first window
 *  of text is on screen.
 *
 *  Waits on `[data-reader-text]` and not `[data-reader-window]` deliberately.
 *  Both are stamped on the same element by the reader this branch builds, but
 *  only the first exists in the reader that shipped before it — so a story
 *  run against the old code gets *past* this line and fails on an assertion
 *  about behaviour, rather than timing out here on markup the old reader
 *  never drew. That distinction is the difference between a story that is
 *  evidence and one that merely goes red. */
export async function openInReader(screen: Screen, resident: string, name: string): Promise<void> {
  await screen.open();
  await screen.tap(resident);
  await openFiles(screen);
  await screen.waitForText(name);
  await screen.tap(name);
  await screen.waitForSelector('[data-reader-text]');
}

/** Every gutter number on screen, in document order.
 *
 *  Windows are drawn in file order and an evicted one draws no gutter at all,
 *  so the first entry is the topmost line the reader is holding text for and
 *  the last is the bottom-most. */
export async function gutters(screen: Screen): Promise<number[]> {
  return await screen.page.$$eval(
    '[data-reader-line]',
    (nodes) => nodes.map((n) => Number(n.textContent)),
  );
}

export const firstGutter = async (screen: Screen): Promise<number> => (await gutters(screen))[0] ?? 0;
export const lastGutter = async (screen: Screen): Promise<number> => (await gutters(screen)).at(-1) ?? 0;

/** Waits out whatever the reader is fetching, so a reading of the gutter is
 *  taken between round trips rather than in the middle of one. */
export async function settled(screen: Screen): Promise<void> {
  await screen.waitFor(
    async () => (await screen.count('[data-reader-loading]')) === 0,
    'the reader to finish loading the piece it asked for',
  );
}

/** Moves the real WebKit reader without one driver command per Arrow key.
 *
 * Geometry stories need the browser's real scroll position and event, not a
 * particular input mechanism. Assigning `scrollTop` still makes WebKit
 * dispatch the event the reader consumes; wait for that event first, then
 * for the browser's drawn-frame settle signal. The ordinary reader story
 * separately proves keyboard scrolling on this same element. */
export async function moveReader(screen: Screen, dy: number): Promise<number> {
  await screen.page.$eval(
    SCROLLER,
    (node, delta) => new Promise<void>((resolve) => {
      const el = node as HTMLElement;
      const before = el.scrollTop;
      const moved = (): void => {
        const state = window as unknown as { __readerDirectMoves?: number };
        state.__readerDirectMoves = (state.__readerDirectMoves ?? 0) + 1;
        resolve();
      };
      el.addEventListener('scroll', moved, { once: true });
      el.scrollTop += delta;
      if (el.scrollTop === before) {
        el.removeEventListener('scroll', moved);
        resolve();
      }
    }),
    dy,
  );
  return await screen.waitForScrollSettle(SCROLLER);
}

/** Number of actual scroll-event moves made through `moveReader`. */
export async function directReaderMoves(screen: Screen): Promise<number> {
  return await screen.page.evaluate(
    () => (window as unknown as { __readerDirectMoves?: number }).__readerDirectMoves ?? 0,
  );
}

/** How far into the file a window begins, in pixels, whether it still has its
 *  text or has been evicted down to a spacer.
 *
 *  `offsetTop` against the scroller — which is what `.reader-body` being
 *  `position:relative` in the stylesheet is for — so this is the sum of the
 *  room every window above it is holding, and nothing else. The selector
 *  names both attributes because eviction swaps one for the other on the same
 *  offset, and the whole point of asking is that the answer is the same
 *  either way. */
export async function roomAbove(screen: Screen, offset: number): Promise<number> {
  return await screen.page.evaluate((off) => {
    const e = document.querySelector(
      `[data-reader-window="${off}"], [data-reader-spacer="${off}"]`,
    ) as HTMLElement | null;
    return e ? e.offsetTop : -1;
  }, offset);
}

/** What the reader can actually see at the top of its viewport, and the window
 *  that line belongs to.
 *
 *  Not `firstGutter`, which is the first gutter number in *document* order —
 *  the topmost line the reader is holding text for, which after a refill sits
 *  hundreds of lines above the screen. The rail reports where the operator is
 *  looking, so what it is checked against has to be what the operator can see.
 *  Measured by overlapping rects against the scroller's own box, which is the
 *  one question jsdom cannot answer and this layer exists for. */
export async function topOfScreen(
  screen: Screen,
): Promise<{ line: number; windowFirstLine: number; windowLines: number }> {
  return await screen.page.evaluate(() => {
    const sc = document.querySelector('[data-reader-scroll]') as HTMLElement;
    const box = sc.getBoundingClientRect();
    for (const node of Array.from(document.querySelectorAll('.rline'))) {
      const r = node.getBoundingClientRect();
      if (r.bottom > box.top && r.top < box.bottom) {
        const win = node.closest('[data-reader-window]');
        return {
          line: Number(node.querySelector('[data-reader-line]')?.textContent ?? '0'),
          windowFirstLine: Number(win?.querySelector('[data-reader-line]')?.textContent ?? '0'),
          windowLines: win?.querySelectorAll('.rline').length ?? 0,
        };
      }
    }
    return { line: 0, windowFirstLine: 0, windowLines: 0 };
  });
}

/** Where the ball is drawn and what its tag says — the two things an operator
 *  reads off the rail without touching it. */
export async function railState(screen: Screen): Promise<{ at: number; tag: string }> {
  return await screen.page.evaluate(() => ({
    at: Number(document.querySelector('[data-reader-ball]')?.getAttribute('data-rail-at') ?? '-1'),
    tag: document.querySelector('[data-reader-tag]')?.textContent ?? '',
  }));
}

/** Counts every pointer, touch and click event that reached the rail, from
 *  the moment this is installed.
 *
 *  Bound on the document in the capture phase rather than on the rail itself:
 *  the rail is an element the reader can rebuild, and a listener attached to
 *  the node that exists now would stop counting the moment it did. This is
 *  what turns "the rail was not used" from an absence of evidence into a
 *  measurement. */
export async function watchRail(screen: Screen): Promise<void> {
  await screen.page.evaluate(() => {
    const w = window as unknown as { __railTouches: number };
    w.__railTouches = 0;
    for (const type of ['pointerdown', 'pointermove', 'pointerup', 'mousedown', 'touchstart', 'click']) {
      document.addEventListener(type, (e: Event) => {
        const target = e.target as Element | null;
        if (target?.closest?.('[data-reader-rail]')) w.__railTouches += 1;
      }, true);
    }
  });
}

export const railTouches = async (screen: Screen): Promise<number> =>
  await screen.page.evaluate(() => (window as unknown as { __railTouches: number }).__railTouches);
