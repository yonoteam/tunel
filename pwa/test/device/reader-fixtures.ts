// Keep shared helpers outside test files so Vitest can run reader stories
// across workers without importing and rerunning another file’s stories. The
// coverage and simulator limits are described in `stories-reader.test.ts`.
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import type { Screen } from './screen.js';

/** The shared scroller selector supports checking that the reader has no
 * second scrolling control. */
export const SCROLLER = '[data-reader-scroll]';


/** Each fixed-width line includes the newline so gutter numbers independently
 * identify byte offsets. Use 256 bytes per line, four times the 64-byte
 * fixture in `files.test.ts`, to reduce scrolling without changing the
 * assertions.
 *
 * In the measured WebKit layout, rows were 20.8px high and trailing whitespace
 * under `white-space:pre-wrap` did not wrap, so each fixture line occupied one
 * row at every tested width. A 64-byte-line window drew 385 rows at 8007px.
 * A 256-byte-line window drew 97 rows at 2017px. Crossing thirty-three windows
 * at 8007px with arrow keys would take minutes, so the wider fixture reduces
 * input cost. */
export const LINE_BYTES = 256;

/** The reader shows only files the editor will not take, larger than
 * `EDIT_MAX_BYTES` (4 MiB), so the fixture is just past it: 16,500 lines of
 * 256 bytes. That is far past `MAX_LOADED_WINDOWS` (32), so eviction is
 * certain. It is also past `LINE_COUNT_CEILING` (4 MiB), so the server sends
 * no `first_line` and the reader draws no gutter: positions are read from the
 * line numbers written into the text instead (`gutters`). */
export const LEDGER_LINES = 16_500;
export const EDIT_MAX_BYTES = 4 * 1024 * 1024;

/** Repeat the line number in both text and gutter so each returned window can
 * be checked independently. */
export function ledgerText(lines: number): string {
  let out = '';
  for (let i = 1; i <= lines; i += 1) {
    out += `L${String(i).padStart(6, '0')}`.padEnd(LINE_BYTES - 1, ' ') + '\n';
  }
  return out;
}

/** Fixed-width lines recover the window’s byte offset to within one line. */
export const offsetOf = (firstLine: number): number => (firstLine - 1) * LINE_BYTES;

/** The function generates stable prose of the requested size instead of a
 * changing repository document. The reader regression concerns files around 500
 * lines, not a specific document. Serialized window fit depends on escaping: backtick-dense
 * edits shortened loaded spans below the distances two stories scrolled. This
 * broke the stories three times in one day, reported as the reader returning
 * to the top of the file.
 *
 * Include word breaks because one unbroken string lays out differently from
 * the prose the fixture represents. */
export function proseFixture(bytes: number): string {
  let out = '';
  for (let i = 1; out.length < bytes; i += 1) {
    out += `- paragraph ${i} of a file sized for this story, long enough that the `
      + 'reader has to wrap it and load more than one window to reach the end.\n';
  }
  return out.slice(0, out.lastIndexOf('\n', bytes) + 1);
}


/** Seed after launch because `startResident` creates the directory. The
 * explorer reads files on demand, so launch-time capture is unnecessary. */
export function seed(stackDir: string, resident: string, files: Record<string, string>): void {
  const work = path.join(stackDir, 'work', resident);
  for (const [rel, body] of Object.entries(files)) {
    const full = path.join(work, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
}

/** The fixture matches the mixed-byte fixture in
 * `test/walkthrough/stories-reader.test.ts` without importing a test file and
 * rerunning its stories.
 *
 * The UTF-8 head must exceed `WINDOW_TARGET_BYTES + 3`, the server’s read
 * size. Any invalid byte rejects that entire read. With 25,000 bytes of text,
 * the first window loads and a subsequent window fails. A failure in the first
 * window is the different case covered by `stories-files.test.ts`.
 *
 * Use `0xff` for invalid UTF-8. NULs and spaces are valid UTF-8 and would
 * never produce the intended refusal. */
export const TEXT_HEAD = 'text\n'.repeat(5000);
/** Past `EDIT_MAX_BYTES`, so it opens in the reader rather than the editor. */
export const mixedBytes = (): Buffer =>
  Buffer.concat([Buffer.from(TEXT_HEAD), Buffer.alloc(EDIT_MAX_BYTES, 0xff)]);

/** The helper writes binary fixtures such as `0xff` buffers, which the
 * string-only `seed` helper cannot write. Match the walkthrough fixture without
 * importing its test file. */
export function writeFixture(stackDir: string, resident: string, name: string, body: string | Buffer): void {
  const dir = path.join(stackDir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, name), body);
}


/** Keep the helper outside a test file to avoid importing and rerunning its
 * real stacks. Use locator `.tap()` because the SVG-only folder button has no
 * visible text for `Screen.tap`. The locator also checks that the button
 * receives the event, rejecting controls blocked by another element. */
export async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

/** Wait on the established `[data-reader-text]` marker so mutation runs against
 * the pre-windowed reader reach behavioral assertions. Waiting on
 * `[data-reader-window]` would instead fail on markup absent from that
 * implementation. */
export async function openInReader(screen: Screen, resident: string, name: string): Promise<void> {
  await screen.open();
  await screen.tap(resident);
  await openFiles(screen);
  await screen.waitForText(name);
  // The row opens the editor, which hands a file this large to the reader.
  await screen.tap(name);
  await screen.waitForSelector('[data-reader-text]');
  await screen.waitForSelector('[data-too-large-to-edit]');
}

/** Line numbers in file order, read from the ledger's own text (`L000123`)
 * because a file this large has no gutter. A row cut by a window boundary
 * carries no whole number and is skipped. Evicted windows have no rows, so the
 * endpoints identify the first and last lines whose text remains loaded, even
 * when those lines are offscreen. */
export async function gutters(screen: Screen): Promise<number[]> {
  return await screen.page.$$eval(
    '[data-reader-text] .lt',
    (nodes) => nodes.flatMap((n) => {
      const m = /^L(\d{6})\s*$/.exec(n.textContent ?? '');
      return m ? [Number(m[1])] : [];
    }),
  );
}

export const firstGutter = async (screen: Screen): Promise<number> => (await gutters(screen))[0] ?? 0;
export const lastGutter = async (screen: Screen): Promise<number> => (await gutters(screen)).at(-1) ?? 0;

/** Wait between read requests so gutter measurements do not capture an
 * incomplete response. */
export async function settled(screen: Screen): Promise<void> {
  await screen.waitFor(
    async () => (await screen.count('[data-reader-loading]')) === 0,
    'the reader to finish loading the piece it asked for',
  );
}

/** Geometry stories need real scroll positions and events without one driver
 * command per arrow key. Assigning `scrollTop` makes WebKit dispatch the
 * reader’s scroll event. Wait for it, then for drawn-frame settling. A
 * separate reader story exercises keyboard scrolling on this element. */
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

/** The helper counts actual scroll events from `moveReader` so a no-op
 * assignment cannot count as movement. */
export async function directReaderMoves(screen: Screen): Promise<number> {
  return await screen.page.evaluate(
    () => (window as unknown as { __readerDirectMoves?: number }).__readerDirectMoves ?? 0,
  );
}

/** Read `offsetTop` relative to the scroller, as established by
 * `.reader-body { position:relative }`. This measures the space occupied by
 * preceding windows. Match both window and spacer attributes because eviction
 * must preserve that space at the same byte offset. */
export async function roomAbove(screen: Screen, offset: number): Promise<number> {
  return await screen.page.evaluate((off) => {
    const e = document.querySelector(
      `[data-reader-window="${off}"], [data-reader-spacer="${off}"]`,
    ) as HTMLElement | null;
    return e ? e.offsetTop : -1;
  }, offset);
}

/** Read the line intersecting the scroller viewport. The first loaded gutter
 * may be hundreds of lines offscreen after refill, so it cannot validate the
 * rail’s visible reading position. Rect intersections require WebKit geometry,
 * which jsdom does not provide. */
export async function topOfScreen(
  screen: Screen,
): Promise<{ line: number; windowFirstLine: number; windowLines: number }> {
  return await screen.page.evaluate(() => {
    const sc = document.querySelector('[data-reader-scroll]') as HTMLElement;
    const box = sc.getBoundingClientRect();
    const numberOf = (row: Element | null | undefined): number => {
      const m = /^L(\d{6})\s*$/.exec(row?.querySelector('.lt')?.textContent ?? '');
      return m ? Number(m[1]) : 0;
    };
    for (const node of Array.from(document.querySelectorAll('.rline'))) {
      const r = node.getBoundingClientRect();
      // Skip a row a window boundary cut: it carries no whole number.
      if (r.bottom > box.top && r.top < box.bottom && numberOf(node) > 0) {
        const win = node.closest('[data-reader-window]');
        const rows = Array.from(win?.querySelectorAll('.rline') ?? []);
        return {
          line: numberOf(node),
          windowFirstLine: rows.map(numberOf).find((n) => n > 0) ?? 0,
          windowLines: rows.length,
        };
      }
    }
    return { line: 0, windowFirstLine: 0, windowLines: 0 };
  });
}

/** Read the rail’s displayed position and tag without touching it. */
export async function railState(screen: Screen): Promise<{ at: number; tag: string }> {
  return await screen.page.evaluate(() => ({
    at: Number(document.querySelector('[data-reader-ball]')?.getAttribute('data-rail-at') ?? '-1'),
    tag: document.querySelector('[data-reader-tag]')?.textContent ?? '',
  }));
}

/** Listen on the document in capture phase so rail rebuilds cannot detach the
 * event counter. Counting pointer, touch and click events establishes that a
 * story did not use the rail. */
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
