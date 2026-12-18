// @vitest-environment jsdom
import { test, describe, it, expect, vi, beforeEach } from 'vitest';
import {
  renderFiles, fileSize, type FilesView, type FileSpanView, type FilesHandlers,
} from '../../src/views/files.js';
import type { LoadedWindow } from '../../src/views/reader-span.js';
import { RAIL_ABOVE_BYTES, WINDOW_TARGET_BYTES } from '../../src/views/reader-limits.js';
import type { FileEntry } from '../../src/frame-body.js';

const h: FilesHandlers & Record<string, ReturnType<typeof vi.fn>> = {
  onListDir: vi.fn(), onOpenFile: vi.fn(), onFileBack: vi.fn(), onJumpTo: vi.fn(), onReadWindow: vi.fn(),
  onReaderIdle: vi.fn(), onOpenPath: vi.fn(), onCloseFiles: vi.fn(),
};

beforeEach(() => {
  for (const f of Object.values(h)) f.mockClear();
  document.body.replaceChildren();
});

const entry = (over: Partial<FileEntry> & { name: string }): FileEntry =>
  ({ kind: 'file', size: 0, modified: 0, ...over });

// The fixture preserves the server's order: two folders, then two files.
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

// Pass a fresh handler table for each spy so one test cannot redirect
// a shared handler used by another.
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

// Mutation: omit the listing row size from the open call.
test('every file row calls the one open handler with its folder and size', () => {
  const names = ['notes.txt', 'page.html', 'paper.pdf', 'tunel-app.toml'];
  const sizes = [3, 10, 1887437, 40];
  const root = mount(view({ modelId: 'm1', path: 'Programs/yearly',
    entries: names.map((name, i) => entry({ name, size: sizes[i] })) }));
  for (const name of names) {
    const button = root.querySelector(`[data-entry="${name}"] .rowhit`) as HTMLButtonElement;
    expect(button.getAttribute('aria-label')).toBe(`${name === 'paper.pdf' ? 'View' : 'Open'} ${name}`);
    button.click();
  }
  expect(vi.mocked(h.onOpenFile).mock.calls).toEqual(names.map((name, i) =>
    ['m1', `Programs/yearly/${name}`, { kind: 'listing', folder: 'Programs/yearly' }, sizes[i]]));
});

// A redraw that replaces a focused path field loses its value and dismisses
// the iOS keyboard. Check identity and focus: existence alone also passes
// for a replacement node.
// Incoming activity and trace frames cause redraws even while the operator
// is typing without changing the file data. Heartbeat frames are filtered out.
test('a re-render leaves the half-typed path, and the keyboard, alone', () => {
  const root = mount(view());

  const input = pathField(root);
  input.focus();
  input.value = 'crates/tunel-cp/src/rea';
  expect(document.activeElement).toBe(input);

  renderFiles(root, view(), h); // Simulate an unrelated redraw with unchanged file data.

  const after = pathField(root);
  expect(after.value).toBe('crates/tunel-cp/src/rea');
  expect(document.activeElement).toBe(after);    // Losing focus dismisses the iOS keyboard.
  expect(after).toBe(input);
});

test('Return goes to the typed path', () => {
  const root = mount(view());
  const input = pathField(root);
  input.focus();
  input.value = 'crates/tunel-cp/src/read.rs';
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

  expect(h.onOpenPath).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/read.rs');
  // A typed path may name either a directory or a file. Let the server
  // resolve it instead of choosing a read kind in the view.
  expect(h.onListDir).not.toHaveBeenCalled();
  expect(h.onOpenFile).not.toHaveBeenCalled();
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

// Listing rows carry their kind, so their handlers can explicitly request
// a directory listing or open the file in the editor.
test('a folder row asks for a listing and a file row opens the file', () => {
  const root = mount(view());
  const rows = Array.from(root.querySelectorAll('[data-entry]')) as HTMLElement[];
  const tap = (name: string) =>
    (rows.find((r) => r.getAttribute('data-entry') === name)!
      .querySelector('button') as HTMLButtonElement).click();

  tap('bin');
  expect(h.onListDir).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/bin');
  expect(h.onOpenFile).not.toHaveBeenCalled();

  tap('browse.rs');
  expect(h.onOpenFile).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp/src/browse.rs',
    { kind: 'listing', folder: 'crates/tunel-cp/src' }, 8_601);
  expect(h.onListDir).toHaveBeenCalledTimes(1);
});

// Mutation: omit the listing size from the unified open call.
test('case-insensitive extensions and plain names use the same open handler', () => {
  const entries = [entry({ name: 'index.htm', size: 900 }), entry({ name: 'report.PDF', size: 1_887_437 }),
    entry({ name: 'read.rs', size: 8_601 }), entry({ name: 'htmlish', size: 12 })];
  const root = mount(view({ entries }));
  for (const e of entries) (root.querySelector('[data-entry="' + e.name + '"] .rowhit') as HTMLElement).click();
  expect(vi.mocked(h.onOpenFile).mock.calls).toEqual(entries.map((e) =>
    ['dotfiles-db55', 'crates/tunel-cp/src/' + e.name, { kind: 'listing', folder: 'crates/tunel-cp/src' }, e.size]));
});

test('a file row carries its size and a folder row does not', () => {
  const root = mount(view());
  const meta = (name: string) =>
    root.querySelector(`[data-entry="${name}"] .meta`)!.textContent!;

  expect(meta('browse.rs')).toContain('8.4 KB');
  expect(meta('bin')).not.toMatch(/\d+(\.\d+)? ?[KMG]?B/);
});

// The app does not check path containment. Only the server's `resolve_within`
// interprets device-supplied paths.
// Display its refusal and retain the listing so a bad path loses no context.
test('a refusal is the server’s own words, and the listing beneath it does not move', () => {
  const root = mount(view());
  const before = rowNames(root);

  renderFiles(root, view({ error: 'that path is not inside this session’s directory' }), h);

  const line = root.querySelector('[data-files-error]') as HTMLElement;
  expect(line.textContent).toBe('that path is not inside this session’s directory');
  expect(rowNames(root)).toEqual(before);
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

// The explorer's `~` means the resident's working directory, its upper boundary.
test('the way up stops at the resident’s own directory', () => {
  const root = mount(view());
  const up = root.querySelector('[data-files-up]') as HTMLButtonElement;
  up.click();
  expect(h.onListDir).toHaveBeenCalledWith('dotfiles-db55', 'crates/tunel-cp');

  renderFiles(root, view({ path: '', entries: [] }), h);
  expect(root.querySelector('[data-files-up]')).toBeNull();
});

// jsdom has neither `PointerEvent` nor `setPointerCapture`. These gestures
// exercise `documentFallback`, using capture-phase document listeners.
// Only the device tests in WebKit at iPhone metrics exercise real pointer
// capture and spy on `setPointerCapture` to distinguish that branch.
//
// jsdom geometry is zero. The `measurable` helper supplies a 300px rail
// and 44px ball to test pointer-to-byte arithmetic, not actual dimensions.
// The device layer measures those dimensions.

const POINTER_ID = 1;

function pointer(type: string, clientY: number): MouseEvent {
  const e = new MouseEvent(type, { clientY, bubbles: true });
  // Without a pointer id, `pointerCapture` returns before attempting capture,
  // so include the id present in a real pointer stream.
  Object.defineProperty(e, 'pointerId', { value: POINTER_ID, configurable: true });
  return e;
}

// Supply rail and ball heights absent from jsdom layout. Their difference
// is the travel range, so 128px is half the range.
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

// This exercises fallback tracking when the pointer leaves the 44px ball.
// The distance `by` is pixels, and release can be deferred.
function drag(root: HTMLElement, by: number, release = true): void {
  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointermove', by));
  if (release) document.dispatchEvent(pointer('pointerup', by));
}

const READ_PATH_MODEL = 'dotfiles-db55';
const READ_PATH = 'crates/tunel-cp/src/browse.rs';
const READ_TEXT = 'let root = root.canonicalize()?;\nif requested.is_empty() {\n';

// Keep the rail fixtures above `RAIL_ABOVE_BYTES` so drag tests reach
// the arithmetic instead of failing to find a ball.
const READER_TOTAL = 300_000;

// The span supplies file bytes and windows. Rail placement is tested
// against supplied geometry because jsdom cannot measure layout.
const span = (
  windows: readonly LoadedWindow[],
  over: Partial<FileSpanView> = {},
): FileSpanView => ({
  path: READ_PATH, total: READER_TOTAL,
  windows, prefix: [], deadTop: false, deadBottom: false, ...over,
});

// Start with the single window shown after opening or jumping.
// The `over` argument mixes window fields with file-level total, refusal
// and loading fields. A refused file contains no window.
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

// A drag must update both the ball and the requested offset.
// Moving only the ball, or always requesting zero, fetches the wrong window.
test('a drag through the document fallback asks for the window under the ball', () => {
  const root = measurable(mount(reading()));

  drag(root, SPAN / 2, false);
  // Update the ball and tag during the drag so the operator can aim
  // before releasing.
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(0.5, 3);
  expect(tagOf(root).textContent).toContain('50%');

  document.dispatchEvent(pointer('pointerup', SPAN / 2));

  // Map travel to readable start offsets, ending at 275424 bytes for
  // this 300000-byte file. Half travel therefore requests 137712, not 150000.
  // Do not scale by the loaded span: its growth during scrolling must not
  // change the meaning of a held rail control.
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, (READER_TOTAL - WINDOW_TARGET_BYTES) / 2);
});

test('a drag part way down asks for a proportionally smaller offset', () => {
  const root = measurable(mount(reading()));
  drag(root, SPAN / 4);
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, (READER_TOTAL - WINDOW_TARGET_BYTES) / 4);
});

// The position shown by the ball and the release offset must be inverse
// calculations. Otherwise a stationary tap passes the early-return guard
// in `ask`, discards the span and reloads at another position. Drag tests
// alone cannot detect that regression.
test('a tap on the ball that goes nowhere asks for nothing and moves nothing', () => {
  const root = measurable(mount(reading({ offset: 60_000 })));
  const wasAt = ballOf(root).getAttribute('data-rail-at');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
  expect(ballOf(root).getAttribute('data-rail-at')).toBe(wasAt);
  // An unintended `ask` would replace the text with its waiting line.
  expect((root.querySelector('[data-reader-text]') as HTMLElement)?.textContent)
    .toContain('canonicalize');
});

// Use first-line numbers in hundreds to distinguish them readily
// from the byte offsets in these windows.
const scrolledSpan = (count: number): FileSpanView => span(
  Array.from({ length: count }, (_, i) => ({
    offset: i * WINDOW_TARGET_BYTES,
    length: WINDOW_TARGET_BYTES,
    text: `window ${i}\n`,
    first_line: i * 100 + 1,
  })),
);

// Supply 1000px per window because jsdom has no layout. A scroll position
// of `n * 1000` places window `n` at the viewport top. The device story
// in `pwa/test/device/stories-reader.test.ts` uses real WebKit geometry.
// Dispatch `scroll` without rendering: product scrolling schedules no
// render, so the listener must move the ball between window arrivals.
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

// The span start stays at zero as windows append and evicted text
// becomes spacers. Using `spanLo` for position would keep the ball
// at the top and report line 1 even at the end of a large file.
test('the ball reports where the reader has scrolled to, not where the span begins', () => {
  const root = measurable(mount(view({ file: scrolledSpan(12) })));
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(0, 3);

  scrollTo(root, 3);

  const at = 3 * WINDOW_TARGET_BYTES / (READER_TOTAL - WINDOW_TARGET_BYTES);
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(at, 3);
  expect(tagOf(root).textContent).toContain('line 301');
  expect(tagOf(root).textContent).toContain(`${Math.round(at * 100)}%`);
});

// After scrolling, visible offset differs from span start. The stationary
// tap guard must compare with the visible offset in this case too.
test('a tap on the ball after scrolling still asks for nothing', () => {
  const root = scrollTo(measurable(mount(view({ file: scrolledSpan(12) }))), 5);
  const wasAt = ballOf(root).getAttribute('data-rail-at');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
  expect(ballOf(root).getAttribute('data-rail-at')).toBe(wasAt);
});

// Clamp the visible position to the last readable start offset before
// comparing it with a release. Otherwise a stationary tap at the end
// would discard the span and move the reader backward.
test('at the end of a file the ball is at the foot of the rail, and a tap there asks for nothing', () => {
  // Thirteen windows cover 319488 bytes. The final window starts
  // beyond the rail's maximum start offset of 275424.
  const root = scrollTo(measurable(mount(view({ file: scrolledSpan(13) }))), 12);
  expect(Number(ballOf(root).getAttribute('data-rail-at'))).toBeCloseTo(1, 3);
  expect(tagOf(root).textContent).toContain('line 1201');

  ballOf(root).dispatchEvent(pointer('pointerdown', 0));
  document.dispatchEvent(pointer('pointerup', 0));

  expect(h.onJumpTo).not.toHaveBeenCalled();
});

// Without measurable travel, no drag offset can be calculated.
// Request nothing instead of deriving zero and resetting the reader
// to the start of the file.
test('a rail with no measurable travel refuses the gesture rather than asking for offset 0', () => {
  const root = mount(reading({ offset: 60_000 }));
  drag(root, 120);
  expect(h.onJumpTo).not.toHaveBeenCalled();
});

test('a window from the middle of a file is drawn, with the ball where it starts', () => {
  const root = mount(reading({ offset: 60_000, text: 'fn first_line(file: &mut File) {\n' }));

  // With no geometry, `railOffset` falls back to span start, 60000.
  // Normalize by the readable start-offset range of 275424, not total
  // file size, so a release is the exact inverse of ball placement.
  expect(Number(ballOf(root).getAttribute('data-rail-at')))
    .toBeCloseTo(60_000 / (READER_TOTAL - WINDOW_TARGET_BYTES), 3);
  expect((root.querySelector('[data-reader-text]') as HTMLElement).textContent)
    .toContain('fn first_line');
});

// Append new windows to the held text. Rebuilding from only the latest
// window would replace what the operator was reading on every response.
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
  // Continue line numbers from each window's own `first_line` across the join.
  expect(Array.from(root.querySelectorAll('[data-reader-line]')).map((n) => n.textContent))
    .toEqual(['1', '2']);
});

test('a window in flight waits under the text rather than in place of it', () => {
  const root = mount(reading({ loading: true }));
  expect(root.querySelector('[data-reader-text]')?.textContent).toContain('canonicalize');
  expect(root.querySelector('[data-reader-loading]')).not.toBeNull();
});

// Above the server's line-counting ceiling, `first_line` is absent.
// Zero cannot mean unknown for one-based line numbers. Show a percentage
// instead of inventing a line number.
test('line numbers where the server counted them, a percentage where it did not', () => {
  const root = mount(reading({ offset: 60_000, first_line: 4_190, text: 'a\nb\nc\n' }));

  expect(Array.from(root.querySelectorAll('[data-reader-line]')).map((n) => n.textContent))
    .toEqual(['4190', '4191', '4192']);
  expect(tagOf(root).textContent).toContain('line 4190');

  renderFiles(root, reading({ offset: 60_000, text: 'a\nb\nc\n' }), h);
  expect(root.querySelector('[data-reader-line]')).toBeNull();
  // The fraction 60000 / 275424 rounds to 22%.
  expect(tagOf(root).textContent).toBe('22%');
});

// A refusal replaces text and must explain why the reader is empty.
// The client maps refusal words to sentences, including `not_text`
// for binary files such as PNGs.
test('each refusal word has its own sentence, and not_text does not leave an empty reader', () => {
  const root = mount(reading({ refused: 'not_text', total: 24_576 }));
  const banner = root.querySelector('[data-reader-refused]') as HTMLElement;
  expect(banner.getAttribute('data-reader-refused')).toBe('not_text');
  expect(banner.textContent).toBe('Not a text file.');
  expect(root.querySelector('[data-reader-text]')).toBeNull();
  // Mutation: retain the size line under a refusal.
  expect(root.querySelector('.reader-note')).toBeNull();
  expect(root.textContent).not.toMatch(/extension/);

  renderFiles(root, reading({ refused: 'unreadable' }), h);
  const unreadable = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(unreadable).not.toContain('Not a text');

  renderFiles(root, reading({ refused: 'too_large' }), h);
  const tooLarge = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(tooLarge).not.toBe(unreadable);

  renderFiles(root, reading({ refused: 'a_word_from_a_newer_server' }), h);
  const unknown = (root.querySelector('[data-reader-refused]') as HTMLElement).textContent!;
  expect(unknown.length).toBeGreaterThan(10);
  expect(unknown).not.toContain('a_word_from_a_newer_server');
});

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

// Mutation: wire the reader Back to onCloseFiles.
test('the reader’s Back is the one Back', () => {
  const root = mount(reading());
  const back = root.querySelector('[data-files-back]') as HTMLButtonElement;
  expect(back.textContent).toBe('Files');
  back.click();
  expect(h.onFileBack).toHaveBeenCalledOnce();
  expect(h.onListDir).not.toHaveBeenCalled();
  expect(h.onCloseFiles).not.toHaveBeenCalled();
  renderFiles(root, { ...reading(), readerBack: 'Chat' }, h);
  expect(back.textContent).toBe('Chat');
});

test('a file too large to edit says so above its text', () => {
  const root = mount({ ...reading(), file: { ...reading().file!, tooLargeToEdit: true } });
  expect(root.querySelector('[data-too-large-to-edit]')!.textContent)
    .toBe('This file is too large to edit.');
  renderFiles(root, reading(), h);
  expect(root.querySelector('[data-too-large-to-edit]')).toBeNull();
});

// The rail uses an ARIA role rather than a native control, so keyboard
// movement needs its own implementation and test.
test('the keyboard moves through the file a window at a time', () => {
  const root = mount(reading({ offset: 20_000 }));
  const ball = ballOf(root);

  // Step by `WINDOW_TARGET_BYTES`, independent of the growing loaded span,
  // so successive key presses do not jump farther.
  ball.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, 20_000 + WINDOW_TARGET_BYTES);

  ball.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true }));
  expect(h.onJumpTo).toHaveBeenCalledWith(READ_PATH_MODEL, READ_PATH, 0);
});

// Supply reader geometry through `giveGeometry` because jsdom has no
// layout. Momentum, real scroll height and prepend corrections to
// `scrollTop` require the device layer.

const readerView = (
  over: { total: number; windows: readonly LoadedWindow[] } & Partial<FileSpanView>,
): FilesView => ({
  modelId: 'm1',
  path: '',
  entries: [],
  file: { path: 'f.md', prefix: [], deadTop: false, deadBottom: false, ...over },
});

// Exceed the retained-text limit so an idle pass has windows to evict.
const bigSpan = (): { total: number; windows: readonly LoadedWindow[] } => ({
  total: 400_000,
  windows: Array.from({ length: 40 }, (_, i) => (
    { offset: i * 9_000, length: 9_000, text: `window ${i}\n`, first_line: i + 1 }
  )),
});

const scrollerOf = (root: HTMLElement) =>
  root.querySelector('[data-reader-scroll]') as HTMLElement;

// Use a minimal first window because these tests vary only total size
// to decide whether the rail appears.
const w0 = (): LoadedWindow => ({ offset: 0, length: 100, text: 'x' });

describe('when the rail is drawn', () => {
  // The reported 33932-byte Markdown file must be readable through one
  // scrolling control without a rail.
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

  // Incoming trace frames can arrive dozens of times a second while the operator
  // reads an unchanged file. The app coalesces their redraws into animation frames.
  // Rebuilding up to `MAX_LOADED_WINDOWS` of line nodes would disrupt
  // scrolling despite unchanged content, defeating the idle timer's protection
  // against DOM changes during a gesture. Check node identity because
  // a replacement would look identical.
  it('leaves the text where it is when a re-render draws the same span', () => {
    const windows: readonly LoadedWindow[] = [
      { offset: 0, length: 20, text: 'first\nsecond\n', first_line: 1 },
    ];
    const root = mount(readerView({ total: 40, windows }));
    const row = root.querySelector('[data-reader-window="0"]') as HTMLElement;

    renderFiles(root, readerView({ total: 40, windows }), h);
    expect(root.querySelector('[data-reader-window="0"]')).toBe(row);

    // Apply changed windows immediately, without waiting for scrolling to stop.
    renderFiles(root, readerView({ total: 40, windows: [
      ...windows, { offset: 20, length: 20, text: 'third\n', first_line: 3 },
    ] }), h);
    expect(root.querySelector('[data-reader-window="0"]')).toBe(row);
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

  // Mutation: retain the size line under a refusal after its size changes.
  it('a refusal has no size line even after the file grows', () => {
    const refused = (total: number) =>
      readerView({ total, windows: [], refused: 'too_large' });

    const root = mount(refused(24_576));
    expect(root.querySelector('[data-reader]')?.textContent).toBe('This file is too large to open.');

    renderFiles(root, refused(98_304), h);
    const shown = root.querySelector('[data-reader]')?.textContent ?? '';
    expect(shown).toBe('This file is too large to open.');
    expect(root.querySelector('.reader-note')).toBeNull();
    expect(shown).not.toContain(fileSize(24_576));
  });

  // Zero geometry would make both file edges appear near at once,
  // causing an endless prepend/append loop with eviction.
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
    // Prefetch starts one viewport before the end, well before the conversation follow threshold.
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 799 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).not.toHaveBeenCalled();
    sc.scrollTop = 800;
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
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1 });
    giveGeometry(root.querySelector('[data-reader-spacer="0"]') as HTMLElement,
      { offsetTop: 0, offsetHeight: 900 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // A span at zero cannot test refill priority because no prepend exists.
  // Use a nonzero span with both a visible spacer and an available edge
  // request, then prioritize refilling the text currently on screen.
  it('prefers a spacer under the eye to the edge it is approaching', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({ total: 100000, windows: [
      { offset: 24576, length: 9000, height: 900 },
      { offset: 33576, length: 9000, text: 'here', first_line: 40 },
    ] }));
    const sc = root.querySelector('[data-reader-scroll]') as HTMLElement;
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1 });
    giveGeometry(root.querySelector('[data-reader-spacer="24576"]') as HTMLElement,
      { offsetTop: 0, offsetHeight: 900 });
    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 24576);
    expect(spy).not.toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // A rail jump starts the viewport at the new span's first line.
  // Immediately prepending would move the ball backward from its release
  // position. Require a scroll event before loading above the new span.
  it('does not reach above a span it has only just been given', () => {
    const spy = vi.fn();
    const handlers = { ...h, onReadWindow: spy };
    const held = readerView({ total: 100000, windows: [{ offset: 24576, length: 9000, text: 'x' }] });
    const root = mountWith(handlers, held);
    const sc = scrollerOf(root);
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1 });

    renderFiles(root, held, handlers);   // Simulate a redraw after layout becomes measurable.
    expect(spy).not.toHaveBeenCalled();

    sc.dispatchEvent(new Event('scroll'));
    expect(spy).toHaveBeenCalledWith('m1', 'f.md', 0);
  });

  // If loaded text does not fill the viewport, no downward scroll is
  // possible. Append without a gesture to make the rest of the file reachable.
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

  it('says the operator\'s sentence at a dead edge, with the text that is already held still on screen', () => {
    const spy = vi.fn();
    const root = mountWith({ ...h, onReadWindow: spy }, readerView({
      total: 90000, deadBottom: true, refusedBottom: 'not_text',
      windows: [{ offset: 0, length: 8192, text: 'still readable up to here' }],
    }));
    const sc = scrollerOf(root);
    expect(sc.textContent).toContain('still readable up to here');
    expect(sc.textContent).toContain('The rest of this file couldn’t be read. Try again.');

    // Repeated scrolls at a refused edge must neither request again
    // nor change the explanation. This checks the view-side guard.
    giveGeometry(sc, { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    for (let i = 0; i < 4; i += 1) sc.dispatchEvent(new Event('scroll'));
    expect(spy).not.toHaveBeenCalled();
    expect(sc.textContent).toContain('The rest of this file couldn’t be read. Try again.');
  });

  it('says the sentence at the top when the top edge is the one the server refused, without touching the bottom', () => {
    const root = mountWith(h, readerView({
      total: 90000, deadTop: true, refusedTop: 'unreadable',
      windows: [{ offset: 24576, length: 8192, text: 'held from the middle' }],
    }));
    const sc = scrollerOf(root);
    const kids = [...sc.children];
    expect(kids[1]?.textContent).toContain('The rest of this file couldn’t be read. Try again.');
    expect(sc.textContent).toContain('held from the middle');
  });

  // Place loading status at the requested edge so its direction agrees
  // with the operator's scrolling direction.
  it('waits at the end it asked from', () => {
    const held: LoadedWindow[] = [{ offset: 24576, length: 9000, text: 'held\n' }];
    const waiting = (root: HTMLElement) => {
      const kids = [...scrollerOf(root).children];
      return {
        first: kids[1]?.querySelector('[data-reader-loading]') !== null
          && kids[1]?.hasAttribute('data-history-status') === true,
        last: kids.at(-1)?.querySelector('[data-reader-loading]') !== null
          && kids.at(-1)?.hasAttribute('data-history-end') === true,
      };
    };

    const up = vi.fn();
    const upHandlers = { ...h, onReadWindow: up };
    const above = mountWith(upHandlers, readerView({ total: 100000, windows: held }));
    giveGeometry(scrollerOf(above), { clientHeight: 600, scrollHeight: 2000, scrollTop: 1 });
    scrollerOf(above).dispatchEvent(new Event('scroll'));
    expect(up).toHaveBeenCalledWith('m1', 'f.md', 0);
    renderFiles(above, readerView({ total: 100000, windows: held, loading: true }), upHandlers);
    expect(waiting(above)).toEqual({ first: true, last: false });

    const down = vi.fn();
    const downHandlers = { ...h, onReadWindow: down };
    const below = mountWith(downHandlers, readerView({ total: 100000, windows: held }));
    giveGeometry(scrollerOf(below), { clientHeight: 600, scrollHeight: 2000, scrollTop: 1500 });
    scrollerOf(below).dispatchEvent(new Event('scroll'));
    expect(down).toHaveBeenCalledWith('m1', 'f.md', 33576);
    renderFiles(below, readerView({ total: 100000, windows: held, loading: true }), downHandlers);
    expect(waiting(below)).toEqual({ first: false, last: true });
  });

  it('evicts once after shared settlement, even when scrollend precedes finger release', () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
    const spy = vi.fn();
    const root = mountWith({ ...h, onReaderIdle: spy }, readerView(bigSpan()));
    document.body.append(root);
    try {
      const sc = scrollerOf(root);
      giveGeometry(sc, { clientHeight: 600, scrollHeight: 90000, scrollTop: 40000 });
      sc.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
      expect(spy).not.toHaveBeenCalled();

      const touch = (type: string, count: number) => {
        const event = new Event(type);
        Object.defineProperty(event, 'touches', { value: { length: count } });
        sc.dispatchEvent(event);
      };
      touch('touchstart', 1);
      sc.dispatchEvent(new Event('scrollend'));
      vi.advanceTimersByTime(150);
      expect(spy).not.toHaveBeenCalled();
      touch('touchend', 0);
      vi.advanceTimersByTime(149);
      expect(spy).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1);
      expect(spy).toHaveBeenCalledTimes(1);
      sc.dispatchEvent(new Event('scrollend'));
      expect(spy).toHaveBeenCalledTimes(1);
    } finally { root.remove(); vi.useRealTimers(); }
  });
});

// Supply the geometry jsdom cannot measure. Keep properties writable
// because prepending assigns `scrollTop` in its insertion frame.
// A read-only stub would throw where a real element allows assignment.
function giveGeometry(el: HTMLElement, m: Record<string, number>) {
  for (const [k, v] of Object.entries(m)) {
    Object.defineProperty(el, k, { configurable: true, writable: true, value: v });
  }
}

// The path error needs the common 44px dismiss control. With no nonce,
// dismissal lasts for one continuous appearance: redraws stay hidden,
// but a new request clears the error and permits the same refusal again.
test('a refusal under the path can be put away, and comes back after asking again', () => {
  const said = 'That folder is outside the allowed area.';
  const root = mount(view({ error: said }));
  const line = root.querySelector('[data-files-error]') as HTMLElement;
  expect(line.textContent).toBe(said);
  (line.querySelector('[data-dismiss]') as HTMLElement).click();
  expect(root.querySelector('[data-files-error]')).toBeNull();
  renderFiles(root, view({ error: said }), h); // Simulate an unrelated redraw.
  expect(root.querySelector('[data-files-error]')).toBeNull();
  renderFiles(root, view({ loading: true }), h);
  renderFiles(root, view({ error: said }), h);
  expect(root.querySelector('[data-files-error]')?.textContent).toBe(said);
});

test('a row that opens in the editor is named Open, a PDF View, a folder Open', () => {
  const root = mount(view({
    entries: [entry({ name: 'bin', kind: 'dir' }), entry({ name: 'read.rs' }), entry({ name: 'a.pdf' })],
  }));
  const label = (name: string) =>
    root.querySelector(`[data-entry="${name}"] .rowhit`)!.getAttribute('aria-label');
  expect(label('read.rs')).toBe('Open read.rs');
  expect(label('bin')).toBe('Open bin');
  expect(label('a.pdf')).toBe('View a.pdf');
});

// Mutation: show only the generic listing error and omit its disclosure.
test('an unlisted listing error keeps its words behind the triangle across redraws', () => {
  const v = { ...view(), error: 'Couldn’t open. Try again.', errorDetail: 'reading /srv/private: denied' };
  const root = mount(v);
  const disclosure = root.querySelector<HTMLDetailsElement>('[data-files-error] details.unfold')!;
  expect(disclosure).not.toBeNull();
  expect(disclosure.open).toBe(false);
  expect(disclosure.querySelector('summary')?.textContent).toBe(v.error);
  expect(disclosure.querySelector('[data-unfold-text]')?.textContent)
    .toBe('The folder could not be opened.\n\n' + v.errorDetail);
  expect(rowNames(root)).toEqual(['bin', 'daemon', 'browse.rs', 'launcher.rs']);
  disclosure.open = true;
  disclosure.dispatchEvent(new Event('toggle'));
  renderFiles(root, v, h);
  expect(root.querySelector<HTMLDetailsElement>('details')?.open).toBe(true);
  renderFiles(root, view(), h);
  renderFiles(root, v, h);
  expect(root.querySelector<HTMLDetailsElement>('details')?.open).toBe(false);
  renderFiles(root, { ...v, errorDetail: '' }, h);
  expect(root.querySelector('details')).toBeNull();
});

// An empty folder is the computer's own thing, not Tunel's, so it says nothing.
// The word for a wait is Loading, on the left inside the reader and centred for the list.
test('an empty folder draws no text, and a wait draws the one word', async () => {
  const { LOADING } = await import('../../src/views/parts.js');
  const empty = mount(view({ entries: [] }));
  expect(empty.querySelector('.browse-loading'), 'no text stands in for an empty folder').toBeNull();
  expect(empty.querySelectorAll('.entries-slot > :not(.is-up)')).toHaveLength(0);
  expect(empty.querySelector('[data-files-empty]')).toBeNull();
  const waiting = mount(view({ entries: [], loading: true }));
  expect(waiting.querySelector('.browse-loading')?.textContent).toBe(LOADING);
  const reading_ = mount(reading({ loading: true }));
  expect(reading_.querySelector('[data-reader-loading]')?.textContent).toBe(LOADING);
});
