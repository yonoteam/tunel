// PDFs in the app: a `.pdf` row's preview and a `.tex` file's App view. The
// `.tex` file's PDF is its sibling, `<name>.pdf` in the same folder, asked
// through the open file's resolve batches and taken only when the answer is
// exactly that path.
import { expect, test } from 'vitest';
import {
  hasRenderedView, isMarkdown, pdfSiblingOf, texPdfSibling, utf8Bytes,
} from '../../src/model/editor-doc.js';
import { editorHashed, editorWindow, openPreview, type EditedReport } from '../../src/model/navigation.js';
import { apply, initialState, type AppEvent } from '../../src/model/app-model.js';
import { nextFileBatch } from '../../src/model/path-links.js';
import type { AppState, Effect } from '../../src/model/types.js';

const M = 'm1';
const TEX = 'paper/intro.tex';
const PDF = 'paper/intro.pdf';

function step(s: AppState, e: AppEvent): { state: AppState; effects: readonly Effect[] } {
  return apply(s, e);
}
function run(s: AppState, ...events: AppEvent[]): AppState {
  for (const e of events) s = apply(s, e).state;
  return s;
}
const previews = (effects: readonly Effect[]) => effects.filter((e) => e.kind === 'send-preview');

/** The `.tex` file opened from the chat on its App view, as the shell opens it. */
function texOpen(path = TEX): AppState {
  return run(initialState, { kind: 'ui-open-session', modelId: M },
    { kind: 'ui-open-file', modelId: M, path, from: { kind: 'chat' }, rendered: hasRenderedView(path) });
}

/** Ask `candidates` for the open file and answer them with `results`. */
function resolve(s: AppState, path: string, candidates: string[], results: (string | null)[]): { state: AppState; effects: readonly Effect[] } {
  s = run(s, { kind: 'ui-file-resolve-wanted', modelId: M, path, candidates });
  expect(nextFileBatch(s.pathLinks, M)?.candidates).toEqual(candidates);
  s = run(s, { kind: 'file-path-request', modelId: M, nonce: 'n1' });
  return step(s, {
    kind: 'resolve-paths', modelId: M, nonce: 'n1',
    answer: { nonce: 'n1', results: results.map((p) => (p === null ? null : { path: p })) },
  });
}

/** Land the file's text whole, and hash it. */
function landed(s: AppState, path: string, text: string): AppState {
  const nav = editorWindow(s.navigation, {
    kind: 'file-window', modelId: M, path, total: utf8Bytes(text), offset: 0, length: utf8Bytes(text), text,
  }).state;
  return { ...s, navigation: editorHashed(nav, M, path, `sha(${text})`).state };
}

test('a .tex file has a rendered view and opens on it; its PDF is the sibling of the same name', () => {
  expect(hasRenderedView('paper/intro.tex')).toBe(true);
  expect(hasRenderedView('paper/INTRO.TEX')).toBe(true);
  expect(hasRenderedView('notes/a.md')).toBe(true);
  expect(hasRenderedView('src/main.rs')).toBe(false);
  expect(isMarkdown('paper/intro.tex')).toBe(false);
  expect(isMarkdown('notes/a.markdown')).toBe(true);
  expect(texPdfSibling('paper/intro.tex')).toBe('paper/intro.pdf');
  expect(texPdfSibling('intro.tex')).toBe('intro.pdf');
  expect(texPdfSibling('a/b.c/thesis.TeX')).toBe('a/b.c/thesis.pdf');
  expect(texPdfSibling('paper/intro.md')).toBe(null);
  expect(texPdfSibling('paper/.tex')).toBe(null);
});

test('the sibling found at exactly its own path opens the PDF view and asks for the document', () => {
  const s = texOpen();
  expect(s.navigation.rendered).toBe(true);
  const t = resolve(s, TEX, [PDF], [PDF]);
  const ed = t.state.navigation.editor!;
  expect(pdfSiblingOf(ed)).toBe(PDF);
  expect(t.state.navigation.rendered).toBe(true);
  expect(ed.pdf).toEqual({});
  expect(previews(t.effects)).toEqual([{ kind: 'send-preview', modelId: M, path: PDF }]);
});

test('an answer naming a PDF anywhere else is no sibling: the editor shows, with no switch', () => {
  // The resolver's suffix rule can answer `intro.pdf` with a file of that
  // name in another folder. That is not this file's PDF.
  const t = resolve(texOpen(), TEX, [PDF], ['old/paper/intro.pdf']);
  const ed = t.state.navigation.editor!;
  expect(pdfSiblingOf(ed)).toBe(null);
  expect(ed.pdfMissing).toBe(true);
  expect(t.state.navigation.rendered).toBe(false);
  expect(previews(t.effects)).toEqual([]);
});

test('no sibling at all: the editor shows, with no switch', () => {
  const t = resolve(texOpen(), TEX, [PDF], [null]);
  expect(t.state.navigation.editor!.pdfMissing).toBe(true);
  expect(t.state.navigation.rendered).toBe(false);
  expect(previews(t.effects)).toEqual([]);
});

test('the answer to the PDF ask lands on the .tex file’s view, and a missing answer says so', () => {
  const asked = resolve(texOpen(), TEX, [PDF], [PDF]).state;
  const ready = run(asked, { kind: 'preview-ready', modelId: M, token: 'tok', previewKind: 'pdf' });
  expect(ready.navigation.editor!.pdf).toEqual({ token: 'tok' });
  const none = run(asked, { kind: 'preview-unanswered', modelId: M, path: PDF });
  expect(none.navigation.editor!.pdf).toEqual({ unanswered: true });
  // Another resident's answer is not this file's.
  expect(apply(asked, { kind: 'preview-ready', modelId: 'm2', token: 'x', previewKind: 'pdf' }).state).toBe(asked);
});

test('a frame that could not show its document says nothing came back; a stale one changes nothing', () => {
  const asked = resolve(texOpen(), TEX, [PDF], [PDF]).state;
  const ready = run(asked, { kind: 'preview-ready', modelId: M, token: 'tok', previewKind: 'pdf' });
  expect(apply(ready, { kind: 'ui-pdf-failed', token: 'older' }).state).toBe(ready);
  expect(run(ready, { kind: 'ui-pdf-failed', token: 'tok' }).navigation.editor!.pdf).toEqual({ unanswered: true });
});

test('the same for a .pdf row’s preview', () => {
  let s = run(initialState, { kind: 'ui-open-session', modelId: M });
  s = { ...s, navigation: openPreview({ ...s.navigation, files: { modelId: M, path: '', entries: [] } }, M, 'a.pdf', 10).state };
  s = run(s, { kind: 'preview-ready', modelId: M, token: 'tok', previewKind: 'pdf' });
  expect(s.navigation.preview?.token).toBe('tok');
  expect(apply(s, { kind: 'ui-pdf-failed', token: 'older' }).state).toBe(s);
  const failed = run(s, { kind: 'ui-pdf-failed', token: 'tok' }).navigation.preview!;
  expect(failed.unanswered).toBe(true);
  expect(failed.token).toBeUndefined();
});

test('App off shows the editor; App on again asks for a fresh document, saving first', () => {
  let s = landed(run(resolve(texOpen(), TEX, [PDF], [PDF]).state,
    { kind: 'preview-ready', modelId: M, token: 'tok', previewKind: 'pdf' }), TEX, '\\section{A}');
  s = run(s, { kind: 'ui-show-rendered', on: false });
  expect(s.navigation.rendered).toBe(false);
  // Turned on with an edit: the save goes first, and nothing is asked yet.
  const text = '\\section{B}';
  const edited: EditedReport = {
    dirty: true, text, save: { text, textSha256: `sha(${text})`, uploadId: 'up1', parts: [text] },
  };
  const saving = step(s, { kind: 'ui-show-rendered', on: true, edited });
  expect(saving.effects.map((e) => e.kind)).toEqual(['send-write-part']);
  expect(saving.state.navigation.rendered).toBe(false);
  const saved = step(saving.state, { kind: 'file-write', modelId: M, path: TEX, uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(saved.state.navigation.rendered).toBe(true);
  // The old frame's token is not reused: the frame is new, so is the ask.
  expect(saved.state.navigation.editor!.pdf).toEqual({});
  expect(previews(saved.effects)).toEqual([{ kind: 'send-preview', modelId: M, path: PDF }]);
});

test('a .tex file opened on its editor asks nothing until App is turned on', () => {
  let s = run(initialState, { kind: 'ui-open-session', modelId: M },
    { kind: 'ui-open-file', modelId: M, path: TEX, from: { kind: 'chat' }, rendered: false });
  const t = resolve(s, TEX, [PDF], [PDF]);
  expect(t.state.navigation.rendered).toBe(false);
  expect(pdfSiblingOf(t.state.navigation.editor!)).toBe(PDF);
  expect(previews(t.effects)).toEqual([]);
  s = t.state;
  const on = step(s, { kind: 'ui-show-rendered', on: true, edited: { dirty: false, text: '', save: null } });
  expect(on.state.navigation.rendered).toBe(true);
  expect(previews(on.effects)).toEqual([{ kind: 'send-preview', modelId: M, path: PDF }]);
});

test('Markdown is untouched: no PDF is asked for', () => {
  const s = run(initialState, { kind: 'ui-open-session', modelId: M },
    { kind: 'ui-open-file', modelId: M, path: 'notes/a.md', from: { kind: 'chat' }, rendered: true });
  const t = resolve(s, 'notes/a.md', ['notes/a.pdf'], ['notes/a.pdf']);
  expect(t.state.navigation.rendered).toBe(true);
  expect(t.state.navigation.editor!.pdf).toBeUndefined();
  expect(t.state.navigation.editor!.pdfMissing).toBeUndefined();
  expect(previews(t.effects)).toEqual([]);
});

/* A sibling lookup that gets no usable answer: the file is shown in the
 * editor at once, without a switch, rather than left on Loading. */

function askedSibling(): AppState {
  let s = run(texOpen(), { kind: 'ui-file-resolve-wanted', modelId: M, path: TEX, candidates: [PDF] });
  s = run(s, { kind: 'file-path-request', modelId: M, nonce: 'n1' });
  expect(s.navigation.rendered).toBe(true);
  return s;
}

for (const [what, e] of [
  ['busy', { kind: 'resolve-paths', modelId: M, nonce: 'n1', answer: { nonce: 'n1', busy: true } }],
  ['unanswered', { kind: 'resolve-paths-unanswered', modelId: M, nonce: 'n1' }],
  ['malformed', { kind: 'resolve-paths', modelId: M, nonce: 'n1', answer: { nonce: 'n1', results: [] } }],
  ['unsent', { kind: 'path-request-unsent', nonce: 'n1' }],
] as const) {
  test(`a ${what} sibling lookup shows the editor at once, with no switch`, () => {
    const t = step(askedSibling(), e as AppEvent);
    const ed = t.state.navigation.editor!;
    expect(t.state.navigation.rendered).toBe(false);
    expect(pdfSiblingOf(ed)).toBe(null);
    expect(ed.pdfMissing, 'not known missing: it may still be found').toBeUndefined();
    expect(previews(t.effects)).toEqual([]);
    // The batch is asked again, as before.
    expect(nextFileBatch(t.state.pathLinks, M)?.candidates).toEqual([PDF]);
  });
}

test('a later answer confirming the sibling offers the switch, off, and changes no view', () => {
  let s = step(askedSibling(), { kind: 'resolve-paths', modelId: M, nonce: 'n1', answer: { nonce: 'n1', busy: true } }).state;
  s = run(s, { kind: 'file-path-request', modelId: M, nonce: 'n2' });
  const t = step(s, { kind: 'resolve-paths', modelId: M, nonce: 'n2', answer: { nonce: 'n2', results: [{ path: PDF }] } });
  expect(t.state.navigation.rendered).toBe(false);
  expect(pdfSiblingOf(t.state.navigation.editor!)).toBe(PDF);
  expect(previews(t.effects)).toEqual([]);
});

test('a failed lookup for a .tex file opened on its editor changes nothing', () => {
  let s = run(initialState, { kind: 'ui-open-session', modelId: M },
    { kind: 'ui-open-file', modelId: M, path: TEX, from: { kind: 'chat' }, rendered: false });
  s = run(s, { kind: 'ui-file-resolve-wanted', modelId: M, path: TEX, candidates: [PDF] },
    { kind: 'file-path-request', modelId: M, nonce: 'n1' });
  const t = apply(s, { kind: 'resolve-paths-unanswered', modelId: M, nonce: 'n1' });
  expect(t.state.navigation.rendered).toBe(false);
  expect(t.state.navigation.editor).toEqual(s.navigation.editor);
});

test('App off lets go of the PDF token', () => {
  let s = run(resolve(texOpen(), TEX, [PDF], [PDF]).state,
    { kind: 'preview-ready', modelId: M, token: 'tok', previewKind: 'pdf' });
  expect(s.navigation.editor!.pdf).toEqual({ token: 'tok' });
  s = run(s, { kind: 'ui-show-rendered', on: false });
  expect(s.navigation.editor!.pdf).toBeUndefined();
});
