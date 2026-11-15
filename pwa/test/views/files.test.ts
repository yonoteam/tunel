// @vitest-environment jsdom
import { test, describe, it, expect, vi, beforeEach } from 'vitest';
import {
  renderFiles, fileSize, type FilesView, type FileSpanView, type FilesHandlers,
} from '../../src/views/files.js';
import type { LoadedWindow } from '../../src/views/reader-span.js';
import { RAIL_ABOVE_BYTES, WINDOW_TARGET_BYTES } from '../../src/views/reader-limits.js';
import type { FileEntry } from '../../src/frame-body.js';

const h: FilesHandlers & Record<string, ReturnType<typeof vi.fn>> = {
  onListDir: vi.fn(), onReadFile: vi.fn(), onJumpTo: vi.fn(), onReadWindow: vi.fn(),
  onReaderIdle: vi.fn(), onOpenPath: vi.fn(), onCloseFiles: vi.fn(), onPreview: vi.fn(),
  onOpenApp: vi.fn(),
};

beforeEach(() => {
  for (const f of Object.values(h)) f.mockClear();
  document.body.replaceChildren();
});

const entry = (over: Partial<FileEntry> & { name: string }): FileEntry =>
  ({ kind: 'file', size: 0, modified: 0, ...over });

/** The listing the frames are drawn from: two folders, then three files, in
 *  the order the server sent them. */
const view = (over: Partial<FilesView> = {}): FilesView => ({
  modelId: 'dotfiles-db55',
  path: 'crates/tunel-cp/src',
  entries: [
    entry({ name: 'bin', kind: 'dir', modified: 1_000 }),
    entry({ name: 'daemon', kind: 'dir', modified: 2_000 }),
    entry({ name: 'browse.rs', size: 8_601, modified: 3_000 }),
    entry({ name: 'launcher.rs', size: 42_000, modified: 4_000 }),
  ],
  ...over,
});

/** Mounts a screen with handlers of the caller's choosing. Spying on one
 *  handler is a fresh object rather than a mutation of `h`, so a story that
 *  watches one ask cannot leave the shared table pointing at its own spy. */
function mountWith(handlers: FilesHandlers, v: FilesView): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderFiles(root, v, handlers);
  return root;
}

function mount(v: FilesView): HTMLElement {
  return mountWith(h, v);
}

const pathField = (root: HTMLElement): HTMLInputElement =>
  root.querySelector('[data-files-path]') as HTMLInputElement;

const rowNames = (root: HTMLElement): string[] =>
  Array.from(root.querySelectorAll('[data-entry]')).map((r) => r.getAttribute('data-entry')!);

// The defect this screen is most likely to ship. `tunel-cp` sends a heartbeat
// every few seconds and the app re-renders on every frame, so this runs
// constantly while the operator stands still — and a redraw that replaces a
// focused input dismisses the iOS keyboard mid-word, taking what was typed
// with it. Asserting the element *exists* afterwards is exactly the assertion
// that passes against the bug: a replacement exists too.
test('a re-render leaves the half-typed path, and the keyboard, alone', () => {
  const root = mount(view());

  const input = pathField(root);
  input.focus();
  input.value = 'crates/tunel-cp/src/rea';
  expect(document.activeElement).toBe(input);

  renderFiles(root, view(), h); // same data, another heartbeat

  const after = pathField(root);
  expect(after.value).toBe('crates/tunel-cp/src/rea');
  expect(document.activeElement).toBe(after);    // on iOS, losing this dismisses the keyboard
  expect(after).toBe(input);                     // the same node, not a replacement
});

test('Return goes to the typed path', () => {
  const root = mount(view());
  const input = pathField(root);
  input.focus();
  input.value = 'crates/tunel-cp/src/read.rs';
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

  expect(h.onOpenPath).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/read.rs');
  // Nothing is committed as a directory listing or a file window from here:
  // a typed path names either, and which one it is is not the view's to guess.
  expect(h.onListDir).not.toHaveBeenCalled();
  expect(h.onReadFile).not.toHaveBeenCalled();
});

test('Escape puts the path back to the directory on screen', () => {
  const root = mount(view());
  const input = pathField(root);
  input.focus();
  input.value = '/etc/tunel/tunneld.toml';
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));

  expect(input.value).toBe('crates/tunel-cp/src');
  expect(h.onOpenPath).not.toHaveBeenCalled();
});

test('dismissing the keyboard puts the path back too', () => {
  const root = mount(view());
  const input = pathField(root);
  input.focus();
  input.value = '/etc/tunel/tunneld.toml';
  input.blur();

  expect(input.value).toBe('crates/tunel-cp/src');
  expect(h.onOpenPath).not.toHaveBeenCalled();
});

// A row already knows which of the two it is, so a row is where they are told
// apart — the server resolves a path by what it names, but a folder row asking
// for names and a file row asking for the top of its text is what the tap
// means, and each says so.
//
// This test did not move when that contract changed under it (`2eb2275`): what
// it asserts is which handler a row calls and with what, and neither answer
// depends on how the server reads an absent offset.
test('a folder row asks for a listing and a file row asks for a window', () => {
  const root = mount(view());
  const rows = Array.from(root.querySelectorAll('[data-entry]')) as HTMLElement[];
  const tap = (name: string) =>
    (rows.find((r) => r.getAttribute('data-entry') === name)!
      .querySelector('button') as HTMLButtonElement).click();

  tap('bin');
  expect(h.onListDir).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/bin');
  expect(h.onReadFile).not.toHaveBeenCalled();

  tap('browse.rs');
  expect(h.onReadFile).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/browse.rs', 0);
  expect(h.onListDir).toHaveBeenCalledTimes(1); // the file row asked for no listing
});

// The operator's decisions, taken from their phone: tapping a page opens it as
// an app ("simply tapping the file opens the app view"), a PDF is shown as the
// document it is, and everything else is read as text. The row is where the
// screens part, and it parts on the name it is already showing.
test('a page opens as an app, a PDF as a document, and everything else as text', () => {
  const root = mount(view({
    entries: [
      entry({ name: 'state-of-play.html', size: 58_000, modified: 5 }),
      entry({ name: 'index.htm', size: 900, modified: 5 }),
      entry({ name: 'report.PDF', size: 1_887_437, modified: 5 }),
      entry({ name: 'read.rs', size: 8_601, modified: 5 }),
      entry({ name: 'htmlish', size: 12, modified: 5 }),
    ],
  }));
  const tap = (name: string) =>
    (root.querySelector(`[data-entry="${name}"] .rowhit`) as HTMLButtonElement).click();

  tap('state-of-play.html');
  tap('index.htm');
  expect(vi.mocked(h.onOpenApp).mock.calls).toEqual([
    ['dotfiles-db55', 'crates/tunel-cp/src/state-of-play.html'],
    ['dotfiles-db55', 'crates/tunel-cp/src/index.htm'],
  ]);
  // Upper case is the same extension: nothing about a filesystem says a name
  // is lower case, and `report.PDF` framed as text is a screen of mojibake.
  tap('report.PDF');
  expect(vi.mocked(h.onPreview).mock.calls).toEqual([
    ['dotfiles-db55', 'crates/tunel-cp/src/report.PDF', 1_887_437],
  ]);
  expect(h.onReadFile).not.toHaveBeenCalled();

  // A name that merely contains the letters is not an extension.
  tap('read.rs');
  tap('htmlish');
  expect(vi.mocked(h.onReadFile).mock.calls).toEqual([
    ['dotfiles-db55', 'crates/tunel-cp/src/read.rs', 0],
    ['dotfiles-db55', 'crates/tunel-cp/src/htmlish', 0],
  ]);
  expect(h.onPreview).toHaveBeenCalledTimes(1);
  expect(h.onOpenApp).toHaveBeenCalledTimes(2);
});

test('a file row carries its size and a folder row does not', () => {
  const root = mount(view());
  const meta = (name: string) =>
    root.querySelector(`[data-entry="${name}"] .meta`)!.textContent!;

  expect(meta('browse.rs')).toContain('8.4 KB');
  expect(meta('bin')).not.toMatch(/\d+(\.\d+)? ?[KMG]?B/);
});

// The app never computes containment: `resolve_within` is the only interpreter
// of a device-supplied path, so what a refusal says is the server's sentence
// rendered, and the listing under it stays exactly where it was — nothing is
// lost by getting a path wrong.
test('a refusal is the server’s own words, and the listing beneath it does not move', () => {
  const root = mount(view());
  const before = rowNames(root);

  renderFiles(root, view({ error: 'that path is not inside this session’s directory' }), h);

  const line = root.querySelector('[data-files-error]') as HTMLElement;
  expect(line.textContent).toBe('that path is not inside this session’s directory');
  expect(rowNames(root)).toEqual(before);
  // Above the listing, not in place of it.
  expect(line.compareDocumentPosition(root.querySelector('[data-entry]')!))
    .toBe(Node.DOCUMENT_POSITION_FOLLOWING);
});

test('what a capped listing left out is said, and an uncapped one says nothing', () => {
  const root = mount(view());
  expect(root.querySelector('[data-files-truncated]')).toBeNull();

  renderFiles(root, view({ truncated: 1_240 }), h);
  expect((root.querySelector('[data-files-truncated]') as HTMLElement).textContent)
    .toContain('1240');
});

// `~` is the resident's own working directory and there is nothing above it.
test('the way up stops at the resident’s own directory', () => {
  const root = mount(view());
  const up = root.querySelector('[data-files-up]') as HTMLButtonElement;
  up.click();
  expect(h.onListDir).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp');

  renderFiles(root, view({ path: '', entries: [] }), h);
  expect(root.querySelector('[data-files-up]')).toBeNull();
});

// ---------------------------------------------------------------------------
// The reader, and the rail beside it.
//
// **Which half of the rail is covered here, and which is not.** jsdom
// implements no `PointerEvent` constructor and no `setPointerCapture`, so
// `pointerCapture` in `views/pointer.ts` always answers `false` here and the
// gesture below runs entirely through `documentFallback` — plain capture-phase
// listeners on the document. That is the half these tests exercise, and it is
// the half they may claim. **The real capture branch is the device layer's**, in
// Playwright WebKit at iPhone metrics, where a spy on `setPointerCapture` is
// the only thing that can tell the two apart; nothing below distinguishes
// them, and a test here that said it did would be a test that cannot fail.
//
// jsdom also reports zero for every geometric measurement, so the rail's real
// dimensions are equally out of reach. `measurable()` states them instead: the
// arithmetic from a pointer's travel to a byte offset is what is under test,
// with the geometry supplied rather than measured. That the rail is really 300
// device pixels tall with a 44px ball is, again, the device layer's to measure.

const POINTER_ID = 1;

function pointer(type: string, clientY: number): MouseEvent {
  const e = new MouseEvent(type, { clientY, bubbles: true });
  // A real pointer stream carries one, and `pointerCapture` returns early
  // without ever reaching the capture attempt when it is absent — so an event
  // without it would exercise a different branch than the one a phone runs.
  Object.defineProperty(e, 'pointerId', { value: POINTER_ID, configurable: true });
  return e;
}

/** The height the rail and its ball have in a browser and have not here. The
 *  ball's travel is the difference, so a drag of 128px is half of it. */
const RAIL_HEIGHT = 300;
const BALL_HEIGHT = 44;
const SPAN = RAIL_HEIGHT - BALL_HEIGHT;

const railOf = (root: HTMLElement) => root.querySelector('[data-reader-rail]') as HTMLElement;
const ballOf = (root: HTMLElement) => root.querySelector('[data-reader-ball]') as HTMLElement;
const tagOf = (root: HTMLElement) => root.querySelector('[data-reader-tag]') as HTMLElement;

function measurable(root: HTMLElement): HTMLElement {
  Object.defineProperty(railOf(root), 'clientHeight', { value: RAIL_HEIGHT, configurable: true });
  Object.defineProperty(ballOf(root), 'offsetHeight', { value: BALL_HEIGHT, configurable: true });
  return root;
}

/** Presses the ball, carries it `by` pixels down the document, and — unless
 *  told otherwise — lets go there. Only the press lands on the ball: every
 *  move and the release go to the document, which is the whole point of the
 *  fallback and is what a finger does the moment it leaves a 44px disc. */
function drag(root: HTMLElement, by: number, release = true): void {
  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointermove', by));
  if (release) document.dispatchEvent(pointer('pointerup', by));
}

const READ_PATH_MODEL = 'dotfiles-db55';
const READ_PATH = 'crates/tunel-cp/src/browse.rs';
const READ_TEXT = 'let root = root.canonicalize()?;\nif requested.is_empty() {\n';

/** The default size of a reader fixture built by `span`/`reading` below.
 *  Above `RAIL_ABOVE_BYTES` on purpose — these are the fixtures the rail-drag
 *  tests drive, so a file this test suite calls "the reader" must actually
 *  carry a rail, or every test that presses the ball fails on a null query
 *  before it gets to the arithmetic it is written to check. */
const READER_TOTAL = 300_000;

/** A reader holding the windows it is given, of a file `total` bytes long.
 *
 *  Everything the rail is placed from is stated here rather than measured, for
 *  the reason `measurable()` gives: jsdom reports zero for every rect, and the
 *  arithmetic from the span to the ball is what these tests are about. */
const span = (
  windows: readonly LoadedWindow[],
  over: Partial<FileSpanView> = {},
): FileSpanView => ({
  path: READ_PATH, total: READER_TOTAL,
  windows, prefix: [], deadTop: false, deadBottom: false, ...over,
});

/** The reader holding one window — what a tap, or a rail jump, puts on screen
 *  before anything has been scrolled into it. `over` names the window it holds
 *  and `fileOver` the file around it, since a refusal is a fact about the file
 *  and holds no window at all. */
const reading = (
  over: Partial<LoadedWindow> & { total?: number; refused?: string; loading?: boolean } = {},
  viewOver: Partial<FilesView> = {},
): FilesView => {
  const { total, refused, loading, ...win } = over;
  return view({
    file: span(refused !== undefined ? [] : [{ offset: 0, length: 20_000, text: READ_TEXT, ...win }], {
      ...(total !== undefined ? { total } : {}),
      ...(refused !== undefined ? { refused } : {}),
      ...(loading !== undefined ? { loading } : {}),
    }),
    ...viewOver,
  });
};

// The failing state this is written against: the drag moves nothing, or the
// ball moves and the read is asked for at offset 0 regardless of where it was
// carried. The window under the ball is the only part of the file that is
// fetched, so an offset that does not follow the finger fetches the wrong one.
test('a drag through the document fallback asks for the window under the ball', () => {
  const root = measurable(mount(reading()));

  drag(root, SPAN / 2, false);
  // The ball follows the finger before the release, or there is nothing to aim
  // with: the tag says where you are landing while you are still holding it.
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(0.5, 3);
  expect(tagOf(root).textContent).toContain('50%');

  document.dispatchEvent(pointer('pointerup', SPAN / 2));

  // Half of a 300 KB file: the last window a read can start begins one
  // window's worth short of the end, at 275 424, so half way is 137 712 — not
  // 150 000, because the ball's travel maps onto the offsets a window can
  // actually start at, and not 40 000, because how much of the file is
  // *loaded* is no longer part of that arithmetic. A span grows as the reader
  // scrolls, and a rail whose bottom moved with it would be a control that
  // changes meaning while a thumb is on it.
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, (READER_TOTAL - WINDOW_TARGET_BYTES) / 2);
});

test('a drag part way down asks for a proportionally smaller offset', () => {
  const root = measurable(mount(reading()));
  drag(root, SPAN / 4);
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, (READER_TOTAL - WINDOW_TARGET_BYTES) / 4);
});

// A tap on the ball, not a drag: a finger goes down and comes up without
// travelling. The whole defence against it is that where the ball reports it
// is and what a release at that fraction asks for are the *same* number — the
// early return in `ask` compares them. Let those two expressions disagree and
// an ordinary tap throws the span away and refetches somewhere else entirely,
// which walks the reader off what it was reading a tap at a time. Every other
// test here moves the pointer, so this is the one shape that catches it.
test('a tap on the ball that goes nowhere asks for nothing and moves nothing', () => {
  const root = measurable(mount(reading({ offset: 60_000 })));
  const wasAt = ballOf(root).getAttribute('data-rail-at');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
  expect(ballOf(root).getAttribute('data-rail-at')).toBe(wasAt);
  // And the text is still there: `ask` replaces the whole body with a waiting
  // line, so a span taken away is what this looks like on screen.
  expect((root.querySelector('[data-reader-text]') as HTMLElement)?.textContent)
    .toContain('canonicalize');
});

/* ---------------------------------------------------------------------------
 * Where the ball points once the reader has scrolled
 * ------------------------------------------------------------------------- */

/** A span of `count` whole windows, each carrying the line it starts on.
 *  `first_line` is a round hundred per window so a tag can be read at a
 *  glance and cannot be confused with an offset. */
const scrolledSpan = (count: number): FileSpanView => span(
  Array.from({ length: count }, (_, i) => ({
    offset: i * WINDOW_TARGET_BYTES,
    length: WINDOW_TARGET_BYTES,
    text: `window ${i}\n`,
    first_line: i * 100 + 1,
  })),
);

/** Gives the scroller and its windows the geometry jsdom has none of, and
 *  then scrolls it.
 *
 *  Declared rather than measured, the same trade `measurable()` above makes
 *  for the rail: jsdom reports zero for every rect, and what these tests are
 *  about is the arithmetic from "which window is on screen" to "where the ball
 *  points". Each window is given a thousand pixels, so a `scrollTop` of
 *  `n * 1000` puts window `n` at the top of the viewport — which real WebKit
 *  answers for real in `pwa/test/device/stories-reader.test.ts`, where none of
 *  this is stubbed.
 *
 *  A `scroll` event and not a re-render, because that is the path the product
 *  takes: scrolling schedules no render at all, so the ball would sit still
 *  between two windows arriving if the scroll listener did not move it. */
function scrollTo(root: HTMLElement, topWindow: number): HTMLElement {
  const sc = scrollerOf(root);
  Object.defineProperty(sc, 'clientHeight', { value: 500, configurable: true });
  Object.defineProperty(sc, 'scrollTop', { value: topWindow * 1000 + 200, configurable: true });
  root.querySelectorAll('[data-reader-window]').forEach((node, i) => {
    Object.defineProperty(node, 'offsetTop', { value: i * 1000, configurable: true });
    Object.defineProperty(node, 'offsetHeight', { value: 1000, configurable: true });
  });
  sc.dispatchEvent(new Event('scroll'));
  return root;
}

// The defect this is written against, and the reason it could exist at all:
// while the reader held one window, the top of the span *was* where the reader
// was, and the ball read `spanLo`. The span now grows downward as the operator
// scrolls and eviction blanks a window's text without moving the span's start,
// so `spanLo` stays at zero all the way through a large file — the ball pinned
// at the top of its track and the tag reading `line 1 · 0%` at the last line.
test('the ball reports where the reader has scrolled to, not where the span begins', () => {
  const root = measurable(mount(view({ file: scrolledSpan(12) })));
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(0, 3);

  scrollTo(root, 3);

  const at = 3 * WINDOW_TARGET_BYTES / (READER_TOTAL - WINDOW_TARGET_BYTES);
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(at, 3);
  // And the tag names the line at the top of the gutter, not the first line of
  // the file. A ball that moved while the words beside it did not would be the
  // same lie in the other direction.
  expect(tagOf(root).textContent).toContain('line 301');
  expect(tagOf(root).textContent).toContain(`${Math.round(at * 100)}%`);
});

// The inverse `ask` depends on, now around the *visible* offset rather than
// the top of the span. The tap story above pins it where nothing is
// measurable; this pins it where the two numbers actually differ, which is
// every moment after the operator has scrolled.
test('a tap on the ball after scrolling still asks for nothing', () => {
  const root = scrollTo(measurable(mount(view({ file: scrolledSpan(12) }))), 5);
  const wasAt = ballOf(root).getAttribute('data-rail-at');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
  expect(ballOf(root).getAttribute('data-rail-at')).toBe(wasAt);
});

// The end of the file is where the inverse is hardest to keep: the last window
// begins past the last offset a ball can ask for, so the position is clamped
// into the travel — and the guard has to compare against the clamped number,
// or a tap at the foot of the rail asks for an offset the ball is not at and
// throws the reader back up the file.
test('at the end of a file the ball is at the foot of the rail, and a tap there asks for nothing', () => {
  // Thirteen windows reaches 319 488 bytes, past the 275 424 a ball can point
  // at, so the last one is beyond the travel by construction.
  const root = scrollTo(measurable(mount(view({ file: scrolledSpan(13) }))), 12);
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(1, 3);
  expect(tagOf(root).textContent).toContain('line 1201');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
});

// The other half of the same rule, and the reason the offset is not simply
// computed from a rect: with no measurable travel the control cannot know
// where it was carried, so it asks for nothing. Asking for offset 0 — the
// arithmetic a zero span produces on its own — would silently throw the
// operator back to the top of the file every time.
test('a rail with no measurable travel refuses the gesture rather than asking for offset 0', () => {
  const root = mount(reading({ offset: 60_000 }));
  drag(root, 120);
  expect(h.onJumpTo).not.toHaveBeenCalled();
});

test('a window from the middle of a file is drawn, with the ball where it starts', () => {
  const root = mount(reading({ offset: 60_000, text: 'fn first_line(file: &mut File) {\n' }));

  // The ball reports where the reader is over the offsets a read can start at
  // — 60 000 of a possible 275 424 — computed from `total` and the span, which
  // are real numbers here where geometry is not. *Here* that is the top of the
  // span, because nothing in this fixture is measurable and `railOffset` falls
  // back to it; the scrolled cases above are where the two differ. Over the
  // travel and not over `total` because this has to be the exact inverse of
  // the offset a release asks for.
  expect(Number(ballOf(root).getAttribute('data-rail-at')))
    .toBeCloseTo(60_000 / (READER_TOTAL - WINDOW_TARGET_BYTES), 3);
  expect((root.querySelector('[data-reader-text]') as HTMLElement).textContent)
    .toContain('fn first_line');
});

// The reader holds a run of the file, not the last window that arrived. The
// failing state this is written against is a body rebuilt from one window: the
// operator scrolls, the next window lands, and what they were reading is
// replaced by what comes after it rather than joined to it.
test('every window the reader holds is drawn, in the order they sit in the file', () => {
  const root = mount(view({
    file: span([
      { offset: 0, length: 9, text: 'the top\n', first_line: 1 },
      { offset: 9, length: 9, text: 'the next\n', first_line: 2 },
    ]),
  }));
  const drawn = Array.from(root.querySelectorAll('[data-reader-text]'));
  expect(drawn.map((w) => w.getAttribute('data-reader-window'))).toEqual(['0', '9']);
  expect(root.querySelector('[data-reader]')?.textContent).toContain('the top');
  expect(root.querySelector('[data-reader]')?.textContent).toContain('the next');
  // Each window numbers from its own first line, so the numbers keep counting
  // across the join rather than starting again at the second window.
  expect(Array.from(root.querySelectorAll('[data-reader-line]')).map((n) => n.textContent))
    .toEqual(['1', '2']);
});

// Asking for the next window must not take away the one being read: that is
// the whole difference between a reader that grows and one that pages.
test('a window in flight waits under the text rather than in place of it', () => {
  const root = mount(reading({ loading: true }));
  expect(root.querySelector('[data-reader-text]')?.textContent).toContain('canonicalize');
  expect(root.querySelector('[data-reader-loading]')).not.toBeNull();
});

// The server counts lines up to a ceiling and stops. Above it `first_line` is
// absent — absent rather than zero, because a 1-based line number has no value
// meaning "unknown" — and the reader shows how far through the file it is
// instead of pretending to a number it was not given.
test('line numbers where the server counted them, a percentage where it did not', () => {
  const root = mount(reading({ offset: 60_000, first_line: 4_190, text: 'a\nb\nc\n' }));

  expect(Array.from(root.querySelectorAll('[data-reader-line]')).map((n) => n.textContent))
    .toEqual(['4190', '4191', '4192']);
  expect(tagOf(root).textContent).toContain('line 4190');

  renderFiles(root, reading({ offset: 60_000, text: 'a\nb\nc\n' }), h);
  expect(root.querySelector('[data-reader-line]')).toBeNull();
  // 60 000 of a 275 424 scrub span (READER_TOTAL − WINDOW_TARGET_BYTES) is
  // ~21.8%, which rounds to 22.
  expect(tagOf(root).textContent).toBe('22%');
});

// `refused` is set instead of `text`. Each word gets its own sentence, chosen
// here rather than sent by the server — and a screen with the sentence missing
// is the defect: a reader showing nothing at all says the app broke, when what
// happened is that the file is a PNG.
test('each refusal word has its own sentence, and not_text does not leave an empty reader', () => {
  const root = mount(reading({ refused: 'not_text', total: 24_576 }));
  const banner = root.querySelector('[data-reader-refused]') as HTMLElement;
  expect(banner.getAttribute('data-reader-refused')).toBe('not_text');
  expect(banner.textContent).toBe('Not a text file.');
  expect(root.querySelector('[data-reader-text]')).toBeNull();
  // Not an empty screen: the sentence, and how big the file is. No paragraph
  // about extensions: the approved line is the whole answer.
  expect(root.querySelector('.reader-note')?.textContent).toBe('24 KB.');
  expect(root.textContent).not.toMatch(/extension/);

  renderFiles(root, reading({ refused: 'unreadable' }), h);
  const unreadable = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(unreadable).not.toContain('Not a text');

  renderFiles(root, reading({ refused: 'too_large' }), h);
  const tooLarge = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(tooLarge).not.toBe(unreadable);

  // A word this build has no sentence for still says something, rather than
  // rendering the wire word or nothing at all.
  renderFiles(root, reading({ refused: 'a_word_from_a_newer_server' }), h);
  const unknown = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(unknown.length).toBeGreaterThan(10);
  expect(unknown).not.toContain('a_word_from_a_newer_server');
});

// The listing screen's rule, on the screen that opens on top of it: opening a
// file must not replace the input the operator is typing a path into.
test('opening the reader leaves the half-typed path, and the keyboard, alone', () => {
  const root = mount(view());
  const input = pathField(root);
  input.focus();
  input.value = 'crates/tunel-cp/src/brow';

  renderFiles(root, reading(), h);

  const after = pathField(root);
  expect(after).toBe(input);
  expect(after.value).toBe('crates/tunel-cp/src/brow');
  expect(document.activeElement).toBe(after);
});

// The way out of the reader is the folder it was opened from, not the chat.
test('the reader’s way back is the folder the file is in', () => {
  const root = mount(reading());
  (root.querySelector('[data-files-back]') as HTMLButtonElement).click();
  expect(h.onListDir).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src');
  expect(h.onCloseFiles).not.toHaveBeenCalled();
});

// A gesture nobody can perform is not an affordance. The rail is a `role`
// rather than a native control, so the keyboard path is its own code and its
// own test.
test('the keyboard moves through the file a window at a time', () => {
  const root = mount(reading({ offset: 20_000 }));
  const ball = ballOf(root);

  // One window per press, sized by what a read comes back with — not by how
  // much of the file happens to be loaded, or a span grown by scrolling would
  // make each press jump further than the last.
  ball.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, 20_000 + WINDOW_TARGET_BYTES);

  ball.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true }));
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, 0);
});

// ---------------------------------------------------------------------------
// The reader as a span: what makes an ordinary file readable by scrolling
// alone, with the rail left for the files that are too big to scroll.
//
// jsdom reports zero for every measurement and lays nothing out, so every
// geometry these stories depend on is stated by `giveGeometry` rather than
// measured. What that leaves out — momentum scrolling, a real scroll height,
// the correction a prepend makes to `scrollTop` — is the device layer's.

/** The reader for one file, holding exactly the windows it is given. */
const readerView = (
  over: { total: number; windows: readonly LoadedWindow[] } & Partial<FileSpanView>,
): FilesView => ({
  modelId: 'm1',
  path: '',
  entries: [],
  file: { path: 'f.md', prefix: [], deadTop: false, deadBottom: false, ...over },
});

/** More windows than the reader may keep text for, so an idle pass has
 *  something to evict. */
const bigSpan = (): { total: number; windows: readonly LoadedWindow[] } => ({
  total: 400_000,
  windows: Array.from({ length: 40 }, (_, i) => (
    { offset: i * 9_000, length: 9_000, text: `window ${i}\n`, first_line: i + 1 }
  )),
});

const scrollerOf = (root: HTMLElement) =>
  root.querySelector('[data-reader-scroll]') as HTMLElement;

/** One window at the top of the file. The tests below are only about
 *  `total` — whether the rail is drawn at all — so the window itself is
 *  otherwise irrelevant and kept minimal. */
const w0 = (): LoadedWindow => ({ offset: 0, length: 100, text: 'x' });

describe('when the rail is drawn', () => {
  // The complaint this round exists for, as a number: a large Markdown file
  // of 33,932 bytes and must reach its end with one scrolling
  // control.
  it('draws no rail for a file of 33,932 bytes', () => {
    expect(mount(readerView({ total: 33_932, windows: [w0()] }))
      .querySelector('[data-reader-rail]')).toBe(null);
  });

  it('draws the rail for a file the size of the app bundle', () => {
    expect(mount(readerView({ total: 412 * 1024, windows: [w0()] }))
      .querySelector('[data-reader-rail]')).not.toBe(null);
  });

  it('draws no rail exactly at the threshold', () => {
    expect(mount(readerView({ total: RAIL_ABOVE_BYTES, windows: [w0()] }))
      .querySelector('[data-reader-rail]')).toBe(null);
  });
});

describe('the reader as a span', () => {
  it('draws every window it holds, in order', () => {
    const root = mount(readerView({ total: 40, windows: [
      { offset: 0, length: 20, text: 'first\n', first_line: 1 },
      { offset: 20, length: 20, text: 'second\n', first_line: 2 },
    ] }));
    expect([...root.querySelectorAll('[data-reader-window]')]
      .map((b) => b.getAttribute('data-reader-window'))).toEqual(['0', '20']);
  });

  // The app re-renders on every frame it receives, and a resident streaming
  // output while the operator reads a file is the ordinary case — so this runs
  // dozens of times a second with nothing about the file having changed. One
  // window was a handful of nodes; a span is up to `MAX_LOADED_WINDOWS` of
  // them, one `.rline` per line, and rebuilding that under a finger is the same
  // jank the idle timer exists to keep away from a moving gesture.
  //
  // Node identity is the assertion, because a rebuild leaves a screen that
  // looks identical: the row is either the one that was there or a replacement
  // for it.
  it('leaves the text where it is when a re-render draws the same span', () => {
    const windows: readonly LoadedWindow[] = [
      { offset: 0, length: 20, text: 'first\nsecond\n', first_line: 1 },
    ];
    const root = mount(readerView({ total: 40, windows }));
    const row = root.querySelector('[data-reader-window="0"]') as HTMLElement;

    renderFiles(root, readerView({ total: 40, windows }), h);
    expect(root.querySelector('[data-reader-window="0"]')).toBe(row);

    // And a real change still lands in the frame it arrives in, rather than
    // waiting for the reader to be still.
    renderFiles(root, readerView({ total: 40, windows: [
      ...windows, { offset: 20, length: 20, text: 'third\n', first_line: 3 },
    ] }), h);
    expect(root.querySelector('[data-reader-window="0"]')).not.toBe(row);
    expect([...root.querySelectorAll('[data-reader-window]')]
      .map((b) => b.getAttribute('data-reader-window'))).toEqual(['0', '20']);
  });

  it('draws an evicted window as a spacer of its measured height', () => {
    const root = mount(readerView({ total: 100000, windows: [
      { offset: 0, length: 9000, height: 900 },
      { offset: 9000, length: 9000, text: 'here\n', first_line: 40 },
    ] }));
    const sp = root.querySelector('[data-reader-spacer="0"]') as HTMLElement;
    expect(sp.style.height).toBe('900px');
    expect(sp.textContent).toBe('');
  });

  // The size is the only fact left about a file that was refused, and `total`
  // comes off every answer including a refusal's — a file being appended to is
  // the ordinary case, and `too_large` is the refusal it earns twice. So the
  // same word at the same path is not the same screen, and a body drawn against
  // a signature that leaves `total` out keeps the first byte count beside the
  // second refusal.
  it('redraws a second refusal that names a different size', () => {
    const refused = (total: number) =>
      readerView({ total, windows: [], refused: 'too_large' });

    const root = mount(refused(24_576));
    expect(root.querySelector('[data-reader]')?.textContent).toContain(fileSize(24_576));

    renderFiles(root, refused(98_304), h);
    const shown = root.querySelector('[data-reader]')?.textContent ?? '';
    expect(shown).toContain(fileSize(98_304));
    expect(shown).not.toContain(fileSize(24_576));
  });

  // jsdom fixes every measurement at zero, so without this guard the reader is
  // "near" the top and the bottom of every file at once — which with eviction
  // is a prepend/append loop that never terminates.
  it('asks for nothing while it has no height', () => {
    const spy = vi.fn();
    mountWith({ ...h, onReadWindow: spy },
      readerView({ total: 40000, windows: [{ offset: 0, length: 100, text: 'x' }] }));
    expect(spy).not.toHaveBeenCalled();
  });

  it('asks for the next window when a reader with height nears the bottom', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy },
      readerView({ total: 40000, windows: [{ offset: 0, length: 9000, text: 'x' }] }));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 9000);
  });

  it('asks for a spacer it has scrolled back into', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({ total: 100000, windows: [
      { offset: 0, length: 9000, height: 900 },
      { offset: 9000, length: 9000, text: 'here', first_line: 40 },
    ] }));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 0 });
    giveGeometry(root.querySelector('[data-reader-spacer="0"]') as HTMLElement,
      { offsetTop: 0, offsetHeight: 900 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // The order above cannot be read off that story alone: a span starting at
  // offset 0 has nothing above it, so the edge answers `null` there whichever
  // way round the two are asked. This is the case where both have an answer —
  // a hole under the reader's eyes and an edge they are approaching — and the
  // hole is the one that wins, because it is the part of the file they are
  // looking at right now.
  it('prefers a spacer under the eye to the edge it is approaching', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({ total: 100000, windows: [
      { offset: 24576, length: 9000, height: 900 },
      { offset: 33576, length: 9000, text: 'here', first_line: 40 },
    ] }));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 0 });
    giveGeometry(root.querySelector('[data-reader-spacer="24576"]') as HTMLElement,
      { offsetTop: 0, offsetHeight: 900 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 24576);
    expect(spy).not.toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // A rail jump lands a span that starts wherever the ball asked for, and the
  // reader is at the top of it because that is where every span is drawn from.
  // Reaching for the window above it on sight walks the jump backwards: the
  // ball is placed at the top of the span, so a span that grows upwards slides
  // the ball away from where the finger just let it go. Only a scroll says the
  // operator wants what is above.
  it('does not reach above a span it has only just been given', () => {
    const spy = vi.fn();
    const handlers = { ...h, onReadWindow: spy };
    const held = readerView({ total: 100000, windows: [{ offset: 24576, length: 9000, text: 'x' }] });
    const root = mountWith(handlers, held);
    const sc = scrollerOf(root);
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 0 });

    renderFiles(root, held, handlers);   // a heartbeat, with the geometry known
    expect(spy).not.toHaveBeenCalled();

    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // Downwards is not the same claim. A file whose text does not fill the screen
  // it was opened on has reached its own end with nothing left to scroll, so
  // the gesture that would ask for the rest is never coming.
  it('fills a screen the file did not fill, with no gesture at all', () => {
    const spy = vi.fn();
    const handlers = { ...h, onReadWindow: spy };
    const held = readerView({ total: 40000, windows: [{ offset: 0, length: 9000, text: 'x' }] });
    const root = mountWith(handlers, held);
    giveGeometry(scrollerOf(root), { clientHeight: 600, scrollHeight: 500, scrollTop: 0 });

    renderFiles(root, held, handlers);
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 9000);
  });

  it('does not ask again at an edge the server refused', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({
      total: 90000, deadBottom: true, windows: [{ offset: 0, length: 8192, text: 'x' }],
    }));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).not.toHaveBeenCalled();
  });

  // The defect this closes: a refusal at the edge of a span that already has
  // text used to leave the reader looking merely stuck, with nothing on
  // screen saying why or what to do about it.
  it('says the operator\'s sentence at a dead edge, with the text that is already held still on screen', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({
      total: 90000, deadBottom: true, refusedBottom: 'not_text',
      windows: [{ offset: 0, length: 8192, text: 'still readable up to here' }],
    }));
    const sc = scrollerOf(root);
    expect(sc.textContent).toContain('still readable up to here');
    expect(sc.textContent).toContain('Either try to reload the file or the file is corrupted.');

    // Four more scrolls past the dead edge draw no further ask, and the
    // sentence stays exactly what it was — this is the "asked once and not
    // again" property the story pins, checked here at the view rather than
    // through the whole stack.
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    for (let i = 0; i < 4; i += 1) sc.dispatchEvent(new Event('scroll'));
    expect(spy).not.toHaveBeenCalled();
    expect(sc.textContent).toContain('Either try to reload the file or the file is corrupted.');
  });

  it('says the sentence at the top when the top edge is the one the server refused, without touching the bottom', () => {
    const root = mountWith(h, readerView({
      total: 90000, deadTop: true, refusedTop: 'unreadable',
      windows: [{ offset: 24576, length: 8192, text: 'held from the middle' }],
    }));
    const sc = scrollerOf(root);
    const kids = [...sc.children];
    expect(kids[0]?.textContent).toContain('Either try to reload the file or the file is corrupted.');
    expect(sc.textContent).toContain('held from the middle');
  });

  // The waiting line goes at the end that was asked for. Below the span it is
  // an answer to "what comes next"; above it, it is an answer to "what came
  // before" — and a spinner drawn at the foot of the screen for a window being
  // fetched off the top says the reader is loading in the direction the
  // operator is not travelling.
  it('waits at the end it asked from', () => {
    const held: LoadedWindow[] = [{ offset: 24576, length: 9000, text: 'held\n' }];
    const waiting = (root: HTMLElement) => {
      const kids = [...scrollerOf(root).children];
      return {
        first: kids[0]?.hasAttribute('data-reader-loading') === true,
        last: kids[kids.length - 1]?.hasAttribute('data-reader-loading') === true,
      };
    };

    // Off the top: a scroller at rest against its first line asks for what
    // comes before the span.
    const up = vi.fn();
    const upHandlers = { ...h, onReadWindow: up };
    const above = mountWith(upHandlers, readerView({ total: 100000, windows: held }));
    giveGeometry(scrollerOf(above), { clientHeight: 600, scrollHeight: 2000, scrollTop: 0 });
    scrollerOf(above).dispatchEvent(new Event('scroll'));
    expect(up).toHaveBeenCalledWith('m1', 'f.md', 0);
    renderFiles(above, readerView({ total: 100000, windows: held, loading: true }), upHandlers);
    expect(waiting(above)).toEqual({ first: true, last: false });

    // Off the bottom: the same span, approached from the other end.
    const down = vi.fn();
    const downHandlers = { ...h, onReadWindow: down };
    const below = mountWith(downHandlers, readerView({ total: 100000, windows: held }));
    giveGeometry(scrollerOf(below), { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    scrollerOf(below).dispatchEvent(new Event('scroll'));
    expect(down).toHaveBeenCalledWith('m1', 'f.md', 33576);
    renderFiles(below, readerView({ total: 100000, windows: held, loading: true }), downHandlers);
    expect(waiting(below)).toEqual({ first: false, last: true });
  });

  it('does not evict while the reader is still scrolling', () => {
    vi.useFakeTimers();
    const spy = vi.fn();
    const root = mountWith({ ...h, onReaderIdle: spy }, readerView(bigSpan()));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 90000, scrollTop: 40000 });
    sc.dispatchEvent(new Event('scroll'));
    vi.advanceTimersByTime(100);
    sc.dispatchEvent(new Event('scroll'));   // still moving: the timer restarts
    vi.advanceTimersByTime(100);
    expect(spy).not.toHaveBeenCalled();
    vi.advanceTimersByTime(60);              // 150ms of stillness
    expect(spy).toHaveBeenCalled();
    vi.useRealTimers();
  });
});

// jsdom reports zero for every measurement; these are the four the reader
// reads, redefined per element. `writable` because one of them is written as
// well as read — a prepend corrects `scrollTop` in the frame it inserts, and a
// property redefined as a bare value throws where a real element assigns.
function giveGeometry(el: HTMLElement, m: Record<string, number>) {
  for (const [k, v] of Object.entries(m)) {
    Object.defineProperty(el, k, { configurable: true, writable: true, value: v });
  }
}

// The operator's (a): the red line under the path carries the 44px ×. No
// nonce reaches this screen, so a dismissal belongs to one spell of the error
// being on screen: it stays away through redraws, and the same refusal after a
// new ask — which clears the error first — shows again.
test('a refusal under the path can be put away, and comes back after asking again', () => {
  const said = 'That folder is outside the allowed area.';
  const root = mount(view({ error: said }));
  const line = root.querySelector('[data-files-error]') as HTMLElement;
  expect(line.textContent).toBe(said);
  (line.querySelector('[data-dismiss]') as HTMLElement).click();
  expect(root.querySelector('[data-files-error]')).toBeNull();
  renderFiles(root, view({ error: said }), h); // a heartbeat
  expect(root.querySelector('[data-files-error]')).toBeNull();
  renderFiles(root, view({ loading: true }), h); // asked again
  renderFiles(root, view({ error: said }), h); // and refused again
  expect(root.querySelector('[data-files-error]')?.textContent).toBe(said);
});
