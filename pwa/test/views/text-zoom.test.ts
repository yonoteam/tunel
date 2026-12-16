// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { installTextZoom, textZoomOf } from '../../src/views/text-zoom.js';
import { fingersOn } from '../helpers/fingers.js';

function setup() {
  const target = document.createElement('div');
  installTextZoom(target);
  return { target, finger: fingersOn(target) };
}
// Mutation: no clamp.
test('two fingers moving apart double the text, and stop at 300%', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 200); finger('pointerup', 2, 200);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('2');
  finger('pointerup', 1, 0);
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 1000); finger('pointerup', 2, 1000);
  expect(textZoomOf(target)).toBe(3);
});

// Mutation: minimum scale is 1.
test('two fingers moving together halve it, and stop at 50%', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 50); finger('pointerup', 2, 50);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('0.5');
  finger('pointerup', 1, 0); finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 10); finger('pointerup', 2, 10);
  expect(textZoomOf(target)).toBe(0.5);
});
// Mutation: start a pinch with one pointer.
test('one finger never scales', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointermove', 1, 300); finger('pointerup', 1, 300);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('');
});
// Mutation: restart the pinch when the third finger lands.
test('a third finger starts nothing and the first two still decide', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100); finger('pointerdown', 3, 900);
  finger('pointermove', 2, 200); finger('pointerup', 3, 900); finger('pointermove', 2, 250); finger('pointerup', 2, 250);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('2.5');
  const clamped = setup();
  clamped.finger('pointerdown', 1, 0); clamped.finger('pointerdown', 2, 100);
  clamped.finger('pointermove', 2, 400); clamped.finger('pointerdown', 3, 900);
  clamped.finger('pointermove', 2, 200); clamped.finger('pointerup', 3, 900);
  clamped.finger('pointerup', 2, 200);
  expect(clamped.target.style.getPropertyValue('--text-zoom')).toBe('2');
});
// Mutation: process moves without an active pinch.
test('a finger lifting first ends the pinch at its last scale, and the other finger alone changes nothing', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100); finger('pointermove', 2, 200); finger('pointerup', 1, 0);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('2');
  finger('pointermove', 2, 600);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('2');
});
// Mutation: write the size on every move.
test('while the fingers move the text is laid out at its new width and scaled to fit, and the size is set when they lift', () => {
  const { target, finger } = setup();
  Object.defineProperty(target, 'offsetWidth', { value: 300 });
  Object.defineProperty(target, 'offsetHeight', { value: 600 });
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100); finger('pointermove', 2, 150);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('');
  expect(target.style.transform).toBe('scale(1.5)');
  expect(target.style.width).toBe('200px');
  expect(target.style.height).toBe('400px');
  expect(target.style.marginRight).toBe('100px');
  finger('pointerup', 2, 150);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('1.5');
  for (const name of ['transform', 'transform-origin', 'width', 'height', 'margin-right', 'margin-bottom', 'flex', 'box-sizing']) {
    expect(target.style.getPropertyValue(name), name).toBe('');
  }
});
// Mutation: keep the landing distance when one of three fingers lifts.
test('one of the first two fingers lifting with a third down carries the scale on without a jump', () => {
  const { target, finger } = setup();
  finger('pointerdown', 1, 0); finger('pointerdown', 2, 100); finger('pointermove', 2, 200);
  finger('pointerdown', 3, 600); finger('pointerup', 1, 0);
  finger('pointermove', 3, 700); finger('pointerup', 3, 700);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('2.5');
});
// A target that scrolls itself, holding one paragraph whose place on screen
// follows the pinch's scale and the scroll, as laid-out text would.
function scrolledText(target: HTMLElement) {
  let top = 0;
  Object.defineProperty(target, 'scrollTop', { get: () => top, set: (v: number) => { top = v; } });
  const line = document.createElement('p');
  target.appendChild(line);
  line.getBoundingClientRect = () => {
    const k = Number(/scale\(([\d.]+)\)/.exec(target.style.transform)?.[1] ?? 1);
    return { top: 100 * k - top, bottom: 100 * k - top + 50, height: 50, left: 0, right: 0, width: 0, x: 0, y: 0, toJSON() {} };
  };
}
// Mutations: handle `pointercancel` as a lift; cancel without holding the text at scale 1.
test('a cancelled pinch keeps the size, the styles and the place', () => {
  const target = document.createElement('div');
  target.style.setProperty('--text-zoom', '1.25');
  installTextZoom(target);
  scrolledText(target);
  const finger = fingersOn(target);
  finger('pointerdown', 1, 0, 100); finger('pointerdown', 2, 100, 100); finger('pointermove', 2, 150, 100);
  expect(target.scrollTop, 'the text was held under the fingers while they moved').not.toBe(0);
  finger('pointercancel', 2, 150, 100); finger('pointercancel', 1, 0, 100);
  expect(target.style.getPropertyValue('--text-zoom')).toBe('1.25');
  for (const name of ['transform', 'transform-origin', 'width', 'height', 'margin-right', 'margin-bottom', 'flex', 'box-sizing']) {
    expect(target.style.getPropertyValue(name), name).toBe('');
  }
  expect(target.scrollTop, 'the scroll back where it was before the pinch').toBe(0);

  const held = vi.fn();
  const anchored = document.createElement('div');
  installTextZoom(anchored, () => held);
  const other = fingersOn(anchored);
  other('pointerdown', 1, 0); other('pointerdown', 2, 100); other('pointermove', 2, 150); other('pointercancel', 2, 150);
  expect(held).toHaveBeenLastCalledWith(1);
  expect(anchored.style.getPropertyValue('--text-zoom')).toBe('');
});

import { vi, afterEach } from 'vitest';
import '../helpers/jsdom-ranges.js';
import { renderEditorScreen, clearEditor, type EditorScreenView, type EditorScreenHandlers } from '../../src/views/editor-screen.js';
import { renderFiles, type FilesView, type FilesHandlers } from '../../src/views/files.js';
import { renderAppFrame, type AppFrameHandlers } from '../../src/views/app-frame.js';
import { mountEditor, langFor } from '../../src/editor/editor.js';
import type { AppScreenState } from '../../src/model/types.js';

const restore = vi.fn();
const holdAt = vi.fn(() => restore);
const mod = { langFor, mountEditor: (...args: Parameters<typeof mountEditor>) => {
  const handle = mountEditor(...args);
  return { ...handle, holdAt };
} };
const handlers = {
  onFileBack: vi.fn(), onEditorSwitch: vi.fn(), onEditorDirty: vi.fn(), onEditorPath: vi.fn(),
  onOpenFile: vi.fn(), onEditorRetry: vi.fn(), onEditorConflict: vi.fn(), onPdfFailed: vi.fn(),
  onJumpTo: vi.fn(), onReadWindow: vi.fn(), onReaderIdle: vi.fn(),
  onListDir: vi.fn(), onOpenPath: vi.fn(), onCloseFiles: vi.fn(),
} satisfies EditorScreenHandlers & FilesHandlers & AppFrameHandlers;
const doc = (path = 'a.md') => ({ modelId: 'm1', path, from: { kind: 'listing' as const, folder: '' },
  total: 2, loaded: 'hi', bytes: 2, complete: true, baseSha256: 'a'.repeat(64) });
const editor = (path = 'a.md', rendered = false): EditorScreenView => ({ modelId: 'm1', path,
  resident: 'resident', back: 'Files', doc: doc(path), rendered, switchable: true, module: mod });
const root = () => { const el = document.createElement('div'); document.body.appendChild(el); return el; };
function pinch(target: HTMLElement) {
  const f = fingersOn(target);
  f('pointerdown', 1, 0); f('pointerdown', 2, 100); f('pointermove', 2, 200); f('pointerup', 2, 200); f('pointerup', 1, 0);
}
afterEach(() => { for (const el of document.body.children) clearEditor(el as HTMLElement); document.body.replaceChildren(); holdAt.mockClear(); restore.mockClear(); });

// Mutation: install on the column.
test('the file screen zooms its text, not its bars, and not the viewport', () => {
  const meta = document.createElement('meta'); meta.name = 'viewport'; meta.content = 'width=device-width, initial-scale=1, maximum-scale=1'; document.head.appendChild(meta);
  const host = root(); renderEditorScreen(host, editor(), handlers);
  const body = host.querySelector('[data-file-body]') as HTMLElement; pinch(body);
  expect(body.style.getPropertyValue('--text-zoom')).toBe('2');
  expect(holdAt).toHaveBeenCalledWith({ x: 50, y: 0 });
  expect(restore).toHaveBeenLastCalledWith(2);
  for (const selector of ['[data-session-top]', '.pathfield', '[data-edit-bar]']) expect(host.querySelector(selector)!.hasAttribute('style')).toBe(false);
  expect(meta.content).toBe('width=device-width, initial-scale=1, maximum-scale=1');
  meta.remove();
});
// Mutation: rebuild the body on a mode change.
test('the App switch keeps the scale; another file starts at 100%', () => {
  const host = root(); renderEditorScreen(host, editor('a.md', true), handlers);
  pinch(host.querySelector('[data-file-body]') as HTMLElement);
  renderEditorScreen(host, editor('a.md'), handlers);
  expect((host.querySelector('[data-file-body]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('2');
  renderEditorScreen(host, editor('b.md'), handlers);
  expect((host.querySelector('[data-file-body]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('');
});
// Mutation: keep the scroller in listing mode.
test('the reader starts at 100% when the same file is opened again from the listing', () => {
  const host = root(); const listing: FilesView = { modelId: 'm1', path: '', entries: [] };
  const reading: FilesView = { ...listing, file: { path: 'a.txt', total: 2, windows: [{ offset: 0, length: 2, text: 'hi' }], prefix: [], deadTop: false, deadBottom: false } };
  renderFiles(host, reading, handlers); pinch(host.querySelector('[data-reader-scroll]') as HTMLElement);
  expect((host.querySelector('[data-reader-scroll]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('2');
  renderFiles(host, listing, handlers); renderFiles(host, reading, handlers);
  expect((host.querySelector('[data-reader-scroll]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('');
});
// Mutation: keep the pane hidden.
test("an app's Source opened again starts at 100%", () => {
  const host = root(); const app: AppScreenState = { modelId: 'm1', path: 'a.md', screen: 'ab'.repeat(16), openNonce: 'n1', generation: 0, from: { kind: 'listing', folder: '' } };
  const src = editor();
  renderAppFrame(host, app, handlers, 'https://10.7.0.1:8443/', src);
  pinch(host.querySelector('[data-file-body]') as HTMLElement);
  expect((host.querySelector('[data-file-body]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('2');
  renderAppFrame(host, app, handlers, 'https://10.7.0.1:8443/');
  renderAppFrame(host, app, handlers, 'https://10.7.0.1:8443/', src);
  expect((host.querySelector('[data-file-body]') as HTMLElement).style.getPropertyValue('--text-zoom')).toBe('');
});

// Mutation: let the browser have every touch move.
test('a move with two fingers down is kept from the browser, and a move with one is not', () => {
  const { target } = setup();
  const move = (fingers: number) => {
    const event = new Event('touchmove', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'touches', { value: { length: fingers } });
    target.dispatchEvent(event);
    return event.defaultPrevented;
  };
  expect(move(2)).toBe(true);
  expect(move(3)).toBe(true);
  expect(move(1)).toBe(false);
});
