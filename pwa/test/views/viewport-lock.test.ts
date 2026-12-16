// @vitest-environment jsdom
// The page's one viewport lock: attached once at boot, it sizes and moves the
// root of whatever screen is drawn from the visual viewport. These tests stub the viewport the
// way a phone reports it and check what the lock writes.
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { attachViewportLock, heldOffset, lockScreen, OFFSET_HOLD_MS } from '../../src/views/viewport-lock.js';

let viewport: EventTarget & { height: number; offsetTop: number; scale: number };

function viewportIs(values: { height: number; offsetTop: number; scale: number }, layoutH: number): void {
  if (!viewport) {
    viewport = Object.assign(new EventTarget(), values);
    vi.stubGlobal('visualViewport', viewport);
  } else {
    Object.assign(viewport, values);
  }
  Object.defineProperty(document.documentElement, 'clientHeight', { value: layoutH, configurable: true });
}

function newColumn(): HTMLElement {
  const column = document.createElement('div');
  document.body.appendChild(column);
  return column;
}

// Frames are queued and run only when a test says so: otherwise each
// assertion follows the immediate read that every event and nudge makes.
let frames: FrameRequestCallback[] = [];
let clock = 0;

beforeEach(() => {
  frames = [];
  clock = 0;
  vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => { frames.push(cb); return frames.length; });
  vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});
});

/** Run frames 16 ms apart, the clock starting where the last run left it,
 * until `ms` have passed or none is queued. */
function runFrames(ms: number): void {
  const end = clock + ms;
  while (frames.length > 0 && clock < end) {
    clock += 16;
    for (const cb of frames.splice(0)) cb(clock);
  }
}

/** Frames until an offset read now has stood past the lock's wait. */
const holdOut = (): void => runFrames(OFFSET_HOLD_MS + 32);

afterEach(() => {
  viewport = undefined as unknown as typeof viewport;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.replaceChildren();
});

test('a keyboard sizes and moves the column and uncovers the bottom', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  const lock = attachViewportLock(window);
  try {
    const column = newColumn();
    lockScreen(column);
    expect(column.style.height).toBe('457px');
    expect(column.style.transform, 'an offset waits to be seen standing').toBe('');
    holdOut();
    expect(column.style.transform).toBe('translateY(21px)');
    expect(column.hasAttribute('data-bottom-covered')).toBe(true);
  } finally { lock.close(); }
});

test('a pinch does not count as a keyboard', () => {
  viewportIs({ height: 396.5, offsetTop: 0, scale: 2 }, 793);
  const lock = attachViewportLock(window);
  try {
    const column = newColumn();
    lockScreen(column);
    expect(column.hasAttribute('data-bottom-covered')).toBe(false);
  } finally { lock.close(); }
});

test('values restored without an event are read again on a nudge and the document scroll is undone', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  const scrollTo = vi.spyOn(window, 'scrollTo').mockImplementation(() => {});
  const lock = attachViewportLock(window);
  try {
    const column = newColumn();
    lockScreen(column);
    expect(column.style.height).toBe('457px');
    viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
    Object.defineProperty(window, 'scrollY', { value: 12, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
    expect(scrollTo).toHaveBeenCalledWith(0, 0);
    expect(column.style.height).toBe('793px');
    expect(column.style.transform).toBe('');
  } finally {
    lock.close();
    Object.defineProperty(window, 'scrollY', { value: 0, configurable: true });
  }
});

test('a column that left the document is not written again', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  const lock = attachViewportLock(window);
  try {
    const a = newColumn();
    lockScreen(a);
    expect(a.style.height).toBe('457px');
    a.remove();
    const b = newColumn();
    lockScreen(b);
    viewportIs({ height: 600, offsetTop: 0, scale: 1 }, 793);
    expect(() => viewport.dispatchEvent(new Event('resize'))).not.toThrow();
    expect(a.style.height).toBe('457px');
    expect(b.style.height).toBe('600px');
  } finally { lock.close(); }
});

test('lockScreen without an attached lock does nothing', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  const column = newColumn();
  expect(() => lockScreen(column)).not.toThrow();
  expect(column.getAttribute('style')).toBeNull();
  expect(column.hasAttribute('data-bottom-covered')).toBe(false);
});

// Every screen hands its root to the same lock and receives the same writes.
// `root` stands for `#app`, drawn into by every view.
function appRoot(columnClass = ''): { root: HTMLElement; column: HTMLElement | null } {
  const root = document.createElement('div');
  root.id = 'app';
  document.body.appendChild(root);
  if (columnClass === '') return { root, column: null };
  const column = document.createElement('div');
  column.className = columnClass;
  root.appendChild(column);
  return { root, column };
}

function written(e: HTMLElement): { height: string; transform: string; covered: boolean } {
  return { height: e.style.height, transform: e.style.transform, covered: e.hasAttribute('data-bottom-covered') };
}

function withLock(run: () => void): void {
  const lock = attachViewportLock(window);
  try { run(); } finally { lock.close(); }
}

test.each([
  ['a conversation column', 'session-column', '.session-column'],
  ['a files column', 'files-column', '.files-column'],
  ['the root itself when it holds no column', '', '#app'],
])('%s is the element locked, with the same writes under a keyboard and under an offset', (_what, cls, locked) => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  withLock(() => {
    const { root } = appRoot(cls);
    lockScreen(root);
    holdOut();
    const target = root.ownerDocument.querySelector<HTMLElement>(locked)!;
    expect(written(target)).toEqual({ height: '457px', transform: 'translateY(21px)', covered: true });
    viewportIs({ height: 793, offsetTop: 59, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('scroll'));
    holdOut();
    expect(written(target)).toEqual({ height: '793px', transform: 'translateY(59px)', covered: false });
    if (target !== root) expect(written(root)).toEqual({ height: '', transform: '', covered: false });
  });
});

test('a hidden column is passed over for the one on show', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  withLock(() => {
    const { root, column: hidden } = appRoot('files-column');
    hidden!.hidden = true;
    const shown = document.createElement('div');
    shown.className = 'files-column';
    root.appendChild(shown);
    lockScreen(root);
    expect(written(shown).height).toBe('457px');
    expect(written(hidden!).height).toBe('');
  });
});

test('the element the lock leaves is clean', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  withLock(() => {
    const { root } = appRoot();
    lockScreen(root);
    holdOut();
    expect(written(root)).toEqual({ height: '457px', transform: 'translateY(21px)', covered: true });
    const column = document.createElement('div');
    column.className = 'session-column';
    root.appendChild(column);
    lockScreen(root);
    expect(written(root)).toEqual({ height: '', transform: '', covered: false });
    expect(written(column).height).toBe('457px');
  });
});

test('the same element again writes nothing', () => {
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    lockScreen(root);
    const observer = new MutationObserver(() => {});
    observer.observe(column!, { attributes: true });
    lockScreen(root);
    lockScreen(root);
    expect(observer.takeRecords()).toHaveLength(0);
    observer.disconnect();
  });
});

test('a replaced lock stops writing the element it held', () => {
  viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
  const first = attachViewportLock(window);
  const { root: rootA } = appRoot();
  lockScreen(rootA);
  const second = attachViewportLock(window);
  const rootB = document.createElement('div');
  document.body.appendChild(rootB);
  lockScreen(rootB);
  try {
    // rootA stays in the document, so a listener left behind could still write it.
    const held = rootA.style.height;
    viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('resize'));
    expect(rootA.style.height).toBe(held);
    expect(rootB.style.height).toBe('457px');
    // Closing the replaced handle changes nothing.
    first.close();
    viewportIs({ height: 600, offsetTop: 0, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('resize'));
    expect(rootB.style.height).toBe('600px');
  } finally { second.close(); first.close(); }
});

test('a closed lock takes its writes off the element it held', () => {
  // `run()` replaces the lock `main()` attached for pairing; `#app` must not
  // keep pairing's translation into the next screen.
  viewportIs({ height: 457, offsetTop: 21, scale: 1 }, 793);
  const lock = attachViewportLock(window);
  const { root } = appRoot();
  lockScreen(root);
  holdOut();
  expect(written(root).transform).toBe('translateY(21px)');
  lock.close();
  expect(written(root)).toEqual({ height: '', transform: '', covered: false });
});

// After a keyboard in landscape a phone was recorded reporting a visible
// height of 0, and keeping it after the keyboard went and after the turn back
// to portrait. A 0 carries no keyboard boundary: the column takes the layout.
test('a_zero_visual_height_sizes_the_column_to_the_layout', () => {
  viewportIs({ height: 0, offsetTop: 0, scale: 1 }, 793);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    lockScreen(root);
    expect(written(column!)).toEqual({ height: '793px', transform: '', covered: false });
    viewportIs({ height: 0, offsetTop: 59, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('scroll'));
    holdOut();
    expect(written(column!)).toEqual({ height: '793px', transform: 'translateY(59px)', covered: false });
  });
});

test('a_resize_before_the_layout_updates_is_corrected_by_the_relock_frames', () => {
  // Frames run when the test says so, not never as in the rest of the file.
  const queued: FrameRequestCallback[] = [];
  vi.mocked(window.requestAnimationFrame).mockImplementation((cb) => { queued.push(cb); return queued.length; });
  viewportIs({ height: 0, offsetTop: 0, scale: 1 }, 414);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    lockScreen(root);
    expect(column!.style.height).toBe('414px');
    expect(queued, 'no earlier nudge has frames pending').toHaveLength(0);
    // The turn back: the window's resize is read while the layout is still
    // the landscape one, and the portrait layout lands before the next frame.
    window.dispatchEvent(new Event('resize'));
    Object.defineProperty(document.documentElement, 'clientHeight', { value: 896, configurable: true });
    while (queued.length > 0) queued.shift()!(0);
    expect(column!.style.height).toBe('896px');
  });
});

// The phone reports an offset for 24 to 93 ms after a turn back to portrait;
// the device stories feed the recorded ones. Here, what the recorder reads.
test('an_offset_is_held_while_it_waits_and_a_change_of_value_or_scroll_starts_the_wait_again', () => {
  viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    lockScreen(root);
    expect(heldOffset()).toBeNull();
    viewportIs({ height: 734, offsetTop: 59, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('resize'));
    expect(heldOffset()).toBe(59);
    expect(written(column!)).toEqual({ height: '734px', transform: '', covered: false });
    runFrames(OFFSET_HOLD_MS - 32);
    // Another value: the wait starts again.
    viewportIs({ height: 734, offsetTop: 60, scale: 1 }, 793);
    runFrames(OFFSET_HOLD_MS - 32);
    expect(heldOffset()).toBe(60);
    expect(column!.style.transform).toBe('');
    holdOut();
    expect(heldOffset()).toBeNull();
    expect(column!.style.transform).toBe('translateY(60px)');
    // Zero at once.
    viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('scroll'));
    expect(column!.style.transform).toBe('');
  });
});

test('an_offset_is_written_on_the_first_frame_it_has_stood_OFFSET_HOLD_MS_and_a_pulse_shorter_by_a_millisecond_never_is', () => {
  /** Run the queued frames once, at timestamp `at`. */
  const frameAt = (at: number): void => { for (const cb of frames.splice(0)) cb(at); };
  viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    lockScreen(root);
    frames.splice(0);
    // A pulse: the wait counts from the first frame that reads it, and the
    // reading is back at 0 a millisecond before the wait is out.
    viewportIs({ height: 734, offsetTop: 59, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('scroll'));
    frameAt(1000);
    frameAt(1000 + OFFSET_HOLD_MS - 1);
    expect(column!.style.transform).toBe('');
    viewportIs({ height: 734, offsetTop: 0, scale: 1 }, 793);
    frameAt(1000 + OFFSET_HOLD_MS);
    expect(column!.style.transform).toBe('');
    expect(heldOffset()).toBeNull();
    // The same offset standing: held a millisecond short, written on the frame at the wait.
    viewportIs({ height: 734, offsetTop: 59, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('scroll'));
    frameAt(2000);
    frameAt(2000 + OFFSET_HOLD_MS - 1);
    expect(column!.style.transform).toBe('');
    expect(heldOffset()).toBe(59);
    frameAt(2000 + OFFSET_HOLD_MS);
    expect(column!.style.transform).toBe('translateY(59px)');
    expect(heldOffset()).toBeNull();
  });
});

// A focused field draws its ring outside its `.field`, so the reveal
// measures the field, with as much margin as fits up to REVEAL_MARGIN_PX.
test('a_box_in_a_field_is_revealed_by_the_field_with_the_margin_that_fits', () => {
  viewportIs({ height: 793, offsetTop: 0, scale: 1 }, 793);
  withLock(() => {
    const { root, column } = appRoot('session-column');
    const scroller = document.createElement('div');
    scroller.style.overflowY = 'auto';
    const field = document.createElement('div');
    field.className = 'field';
    const input = document.createElement('input');
    field.append(input);
    scroller.append(field);
    column!.append(scroller);
    Object.defineProperties(scroller, { scrollHeight: { value: 1000 }, clientHeight: { value: 100 }, clientTop: { value: 0 } });
    let top = 0;
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => top, set: (v: number) => { top = v; } });
    scroller.getBoundingClientRect = () => new DOMRect(0, 0, 393, 100);
    // The field is 60px tall at 90, its input 57px inside its border.
    field.getBoundingClientRect = () => new DOMRect(0, 90 - top, 393, 60);
    input.getBoundingClientRect = () => new DOMRect(1.5, 91.5 - top, 390, 57);
    lockScreen(root);
    input.focus();
    // The keyboard leaves 100px, the scroller's own height.
    viewportIs({ height: 100, offsetTop: 0, scale: 1 }, 793);
    viewport.dispatchEvent(new Event('resize'));
    // The field's bottom (150) 8px above the visible bottom (100).
    expect(top).toBe(58);
    // 9px of room to spare: 4.5 on each side.
    top = 0;
    field.getBoundingClientRect = () => new DOMRect(0, 90 - top, 393, 90);
    input.getBoundingClientRect = () => new DOMRect(1.5, 91.5 - top, 390, 87);
    viewportIs({ height: 99, offsetTop: 0, scale: 1 }, 793);
    Object.defineProperty(scroller, 'clientHeight', { value: 100 });
    viewport.dispatchEvent(new Event('resize'));
    expect(top).toBe(85.5);
  });
});
