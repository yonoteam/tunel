// @vitest-environment jsdom
import { test, expect, afterEach } from 'vitest';
import { undo as cmUndo, isolateHistory, insertNewline } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import { Transaction } from '@codemirror/state';
import './helpers/jsdom-ranges.js';
import {
  langFor, lineEndingOf, mountEditor,
  type EditorHandle, type EditorLang,
} from '../src/editor/editor.js';

const mounted: EditorHandle[] = [];
afterEach(() => {
  while (mounted.length) mounted.pop()!.destroy();
  document.body.replaceChildren();
});

function mount(text: string, onDirty: (d: boolean) => void = () => {}, lang: EditorLang = 'plain') {
  const parent = document.createElement('div');
  document.body.appendChild(parent);
  const h = mountEditor(parent, { text, lang, onDirty });
  mounted.push(h);
  return { h, parent };
}

function nextFrame(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()));
}

// The view is reached through the DOM so tests can type as a person would,
// as a user-input transaction, without widening the module's API.
function viewOf(parent: HTMLElement): EditorView {
  const dom = parent.querySelector('.cm-editor') as HTMLElement;
  const view = EditorView.findFromDOM(dom);
  if (!view) throw new Error('no editor view under the parent');
  return view;
}

function typeAt(view: EditorView, from: number, to: number, insert: string) {
  view.dispatch({
    changes: { from, to, insert },
    userEvent: 'input.type',
    annotations: isolateHistory.of('full'),
  });
}

test('langFor names the language of every extension the editor highlights, and plain otherwise', () => {
  const cases: [string, EditorLang][] = [
    ['notes/a.md', 'markdown'], ['README.markdown', 'markdown'], ['paper/main.tex', 'latex'],
    ['src/lib.rs', 'rust'], ['site/index.html', 'html'], ['old.htm', 'html'],
    ['a.ml', 'ocaml'], ['a.mli', 'ocaml'], ['x.ts', 'typescript'], ['x.js', 'javascript'],
    ['s.css', 'css'], ['p.json', 'json'], ['Cargo.toml', 'toml'], ['run.py', 'python'],
    ['go.sh', 'shell'], ['Makefile', 'plain'], ['a.txt', 'plain'], ['a.md.bak', 'plain'],
    ['dir.md/file', 'plain'], ['.md', 'plain'],
  ];
  for (const [path, lang] of cases) expect(langFor(path), path).toBe(lang);
});

test('an appended window grows the text, is not undoable, and leaves the file clean', () => {
  const { h } = mount('first\n');
  h.append('second\n');
  h.append('third');
  h.finishLoading();
  expect(h.text()).toBe('first\nsecond\nthird');
  expect(h.isDirty()).toBe(false);
  expect(h.undo()).toBe(false);
  expect(h.text()).toBe('first\nsecond\nthird');
});

test('insertAtCursor types at the selection head and never takes focus', () => {
  const { h } = mount('hello world');
  const other = document.createElement('input');
  document.body.appendChild(other);
  other.focus();
  h.replaceSpan(0, 0, '');
  h.insertAtCursor('X');
  expect(document.activeElement).toBe(other);
  expect(h.text()).toBe('Xhello world');
  expect(h.selection()).toEqual({ from: 1, to: 1 });
  h.insertAtCursor('Y');
  expect(h.text()).toBe('XYhello world');
  expect(document.activeElement).toBe(other);
});

test('replaceSpan can stay out of the history and can leave the caret after the text', () => {
  const { h } = mount('one two');
  const other = document.createElement('input');
  document.body.appendChild(other);
  other.focus();
  h.replaceSpan(3, 3, ' big', { history: false, cursorAfter: true });
  expect(h.text()).toBe('one big two');
  expect(h.selection()).toEqual({ from: 7, to: 7 });
  expect(h.isDirty()).toBe(true);
  expect(h.undo()).toBe(false);
  h.replaceSpan(3, 7, '', { history: false });
  h.replaceSpan(3, 3, ' red\nfox', { cursorAfter: true });
  expect(h.text()).toBe('one red\nfox two');
  expect(h.selection()).toEqual({ from: 11, to: 11 });
  expect(document.activeElement).toBe(other);
  expect(h.undo()).toBe(true);
  expect(h.text()).toBe('one two');
  expect(h.undo()).toBe(false);
});

test('a CRLF file comes back byte-exact', () => {
  const { h } = mount('a\r\nb');
  expect(h.text()).toBe('a\r\nb');
  expect(h.isDirty()).toBe(false);
});

test('a CRLF split across two windows is one line break, not two', () => {
  // Split after the separator is known.
  const known = mount('x\r\na\r');
  known.h.append('\nb\r\n');
  known.h.finishLoading();
  expect(known.h.text()).toBe('x\r\na\r\nb\r\n');
  expect(viewOf(known.parent).state.doc.lines).toBe(4);
  expect(viewOf(known.parent).state.readOnly).toBe(false);

  // Split at the file's very first line break, which decides the separator.
  const first = mount('a\r');
  first.h.append('\nb\r\nc');
  first.h.finishLoading();
  expect(first.h.text()).toBe('a\r\nb\r\nc');
  expect(viewOf(first.parent).state.doc.lines).toBe(3);
  expect(viewOf(first.parent).state.readOnly).toBe(false);
});

test('a trailing carriage return at the end of the file is kept once the last window arrives', () => {
  const { h } = mount('a\nb\r');
  h.finishLoading();
  expect(h.text()).toBe('a\nb\r');
  expect(h.isDirty()).toBe(false);
});

test('lineEndingOf tells LF, CRLF and a mix apart', () => {
  expect(lineEndingOf('a\nb\r\nc')).toBe('mixed');
  expect(lineEndingOf('a\r\nb\r\n')).toBe('\r\n');
  expect(lineEndingOf('a\nb\n')).toBe('\n');
  expect(lineEndingOf('no break')).toBe('\n');
});

test('a file whose first line break arrives in the second window keeps CRLF exactly', () => {
  const { h, parent } = mount('one line without a break ');
  h.append('still the first line\r\nsecond\r\n');
  h.append('third\r\n');
  h.finishLoading();
  expect(h.text()).toBe('one line without a break still the first line\r\nsecond\r\nthird\r\n');
  const view = viewOf(parent);
  expect(view.state.doc.lines).toBe(4);
  // Enter in this file writes the file's own separator.
  view.dispatch({ selection: { anchor: view.state.doc.length } });
  expect(insertNewline(view)).toBe(true);
  expect(h.text().endsWith('third\r\n\r\n')).toBe(true);
});

test('a typed or pasted line break follows the file’s own separator', () => {
  const { h, parent } = mount('a\r\nb');
  const view = viewOf(parent);
  typeAt(view, 1, 1, 'x\ny');
  expect(h.text()).toBe('ax\r\ny\r\nb');
  h.insertAtCursor('1\n2');
  expect(lineEndingOf(h.text())).toBe('\r\n');
});

test('a mixed file opens editable and clean, as Linux text', () => {
  const { h, parent } = mount('a\nb\r\nc\r\nd');
  const view = viewOf(parent);
  expect(h.text()).toBe('a\nb\nc\nd');
  expect(h.text()).not.toContain('\r\n');
  expect(h.isDirty()).toBe(false);
  expect(view.state.readOnly).toBe(false);
  expect(parent.textContent).not.toContain('mixes line endings');
  expect(view.state.doc.lines).toBe(4);
  h.replaceSpan(1, 1, 'X');
  expect(h.isDirty()).toBe(true);
  expect(h.text()).toBe('aX\nb\nc\nd');
  typeAt(view, 0, 0, 'p\r\nq');
  expect(h.text()).toBe('p\nqaX\nb\nc\nd');
});

test('a mixed file whose mix shows in the third window converts what was loaded and keeps an edit', () => {
  const { h, parent } = mount('a\r\n');
  h.append('b\r\n');
  h.replaceSpan(0, 0, 'E');
  expect(h.text()).toBe('Ea\r\nb\r\n');
  h.append('c\nd\r\ne');
  h.finishLoading();
  expect(h.text()).toBe('Ea\nb\nc\nd\ne');
  expect(viewOf(parent).state.readOnly).toBe(false);
  expect(parent.textContent).not.toContain('mixes line endings');
  expect(h.isDirty()).toBe(true);
  // Windows after the mix are converted too.
  const lf = mount('a\n');
  lf.h.append('b\n');
  lf.h.append('c\r\nd');
  lf.h.append('\r\ne\r\n');
  lf.h.finishLoading();
  expect(lf.h.text()).toBe('a\nb\nc\nd\ne\n');
  expect(lf.h.isDirty()).toBe(false);
  expect(viewOf(lf.parent).state.readOnly).toBe(false);
});

test('a mixed file stays clean when marked saved and dirty only by a real edit', () => {
  const { h } = mount('a\nb\r\nc');
  expect(h.isDirty()).toBe(false);
  h.replaceSpan(0, 0, 'z');
  h.markSaved();
  expect(h.isDirty()).toBe(false);
  h.undo();
  expect(h.isDirty()).toBe(true);
});

test('a lone carriage return in a mixed file stays in its line', () => {
  const { h, parent } = mount('a\rb\nc\r\nd');
  expect(h.text()).toBe('a\rb\nc\nd');
  expect(viewOf(parent).state.doc.lines).toBe(3);
  expect(h.isDirty()).toBe(false);
});

test('a CRLF file split in many windows still comes back byte for byte', () => {
  const { h } = mount('a\r\nb\r');
  h.append('\nc\r\n');
  h.append('d');
  h.finishLoading();
  expect(h.text()).toBe('a\r\nb\r\nc\r\nd');
  expect(h.isDirty()).toBe(false);
});

test('an LF file stays editable after setReadOnly(true) then false', () => {
  const { h, parent } = mount('a\nb');
  h.setReadOnly(true);
  expect(viewOf(parent).state.readOnly).toBe(true);
  h.setReadOnly(false);
  expect(viewOf(parent).state.readOnly).toBe(false);
});

test('undoing every edit makes the file clean again', () => {
  const { h, parent } = mount('abc\ndef');
  const view = viewOf(parent);
  typeAt(view, 3, 3, '!');
  typeAt(view, 0, 1, 'Z');
  h.replaceSpan(5, 7, 'xy');
  expect(h.isDirty()).toBe(true);
  while (h.undo()) { /* until history is empty */ }
  expect(h.text()).toBe('abc\ndef');
  expect(h.isDirty()).toBe(false);
});

// History is never pruned: CodeMirror's default keeps 100 events, and any finite
// retention would leave the opening text out of reach. Each edit is isolated so
// it is its own history event, or the test would prove nothing.
test('after 10,050 separate edits, undo reaches the opening text and the file is clean', { timeout: 60_000 }, () => {
  const { h, parent } = mount('start');
  const view = viewOf(parent);
  const EDITS = 10_050;
  for (let i = 0; i < EDITS; i++) {
    const end = view.state.doc.length;
    view.dispatch({
      changes: { from: end, insert: String(i % 10) },
      annotations: [isolateHistory.of('full'), Transaction.userEvent.of('input.type')],
    });
  }
  expect(h.text().length).toBe('start'.length + EDITS);
  let undone = 0;
  while (cmUndo(view)) undone++;
  expect(undone).toBe(EDITS);
  expect(h.text()).toBe('start');
  expect(h.isDirty()).toBe(false);
});

test('an edit is dirty at once, before any animation frame runs, and the screen hears of it on the next frame', async () => {
  const seen: boolean[] = [];
  const { h } = mount('abc', (d) => seen.push(d));
  h.replaceSpan(1, 2, 'B');
  expect(h.isDirty()).toBe(true);
  expect(seen).toEqual([]);
  await nextFrame();
  expect(seen).toEqual([true]);
  h.replaceSpan(3, 3, 'd');
  await nextFrame();
  // Still dirty: no second notification, because the state did not flip.
  expect(seen).toEqual([true]);
});

test('an edit retyped identically by hand is clean', async () => {
  const seen: boolean[] = [];
  const { h, parent } = mount('hello', (d) => seen.push(d));
  const view = viewOf(parent);
  typeAt(view, 4, 5, '');
  expect(h.isDirty()).toBe(true);
  await nextFrame();
  typeAt(view, 4, 4, 'o');
  expect(h.isDirty()).toBe(false);
  await nextFrame();
  expect(seen).toEqual([true, false]);
});

test('markSaved makes the current text the baseline', () => {
  const { h } = mount('a');
  h.replaceSpan(1, 1, 'b');
  expect(h.isDirty()).toBe(true);
  h.markSaved();
  expect(h.isDirty()).toBe(false);
  expect(h.undo()).toBe(true);
  expect(h.isDirty()).toBe(true);
});

test('restore puts a kept draft in as one undoable change, byte for byte, even while read-only', () => {
  const { h } = mount('one\r\ntwo\r\n');
  h.finishLoading();
  h.restore('one\r\nTWO\r\nthree\rstill three\r\n');
  expect(h.text()).toBe('one\r\nTWO\r\nthree\rstill three\r\n');
  expect(h.isDirty()).toBe(true);
  expect(h.undo()).toBe(true);
  expect(h.text()).toBe('one\r\ntwo\r\n');
  expect(h.isDirty()).toBe(false);
  h.setReadOnly(true);
  h.restore('one\r\nmine\r\n');
  expect(h.text()).toBe('one\r\nmine\r\n');
});

// Mutation: holding a point marks the document saved.
test('holding the text under a pinch leaves the text and the dirty state alone', () => {
  const { h } = mount('hello');
  h.replaceSpan(5, 5, '!');
  h.holdAt({ x: 0, y: 0 })(2);
  expect(h.text()).toBe('hello!');
  expect(h.isDirty()).toBe(true);
});
