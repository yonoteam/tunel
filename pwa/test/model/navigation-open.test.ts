import { expect, test } from 'vitest';
import { initialNavigation, openFile, fileBack, openPath, editorWindow, editorHashed, showRendered, leaveEditor, fileWrite, filesError, previewReady, previewUnanswered, reopenApp } from '../../src/model/navigation.js';
import type { NavigationState } from '../../src/model/types.js';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';
import { EDIT_MAX_BYTES } from '../../src/model/editor-limits.js';
import { readRefusalSentence } from '../../src/model/refusals.js';
import { fileView, originLabel } from '../../src/model/file-view.js';
import { apply, initialState } from '../../src/model/app-model.js';

const M = 'm1';
const S1 = 'screen1';
const S2 = 'screen2';
const chat = () => ({ ...initialNavigation, openModel: M });
const listingOf = (folder = 'docs', names: string[] = []) => ({ ...chat(), files: {
  modelId: M, path: folder, entries: names.map(name => ({ name, kind: 'file', size: 0, modified: 0 })),
} });
const win = (path: string, text: string) => ({ kind: 'file-window' as const, modelId: M, path, total: text.length, offset: 0, length: text.length, text });
const pdfAnswer = (path: string, total: number, requestedPath?: string) => ({ kind: 'file-window' as const, modelId: M, path, total, offset: 0, length: 0, text: '', refused: 'not_text', ...(requestedPath ? { requestedPath } : {}) });
const viaApply = (s: NavigationState, e: Parameters<typeof apply>[1]) => apply({ ...initialState, navigation: s }, e);
const land = (s: NavigationState, path: string, text: string) => editorHashed(editorWindow(s, win(path, text)).state, M, path, 'base').state;
const clean = { dirty: false, text: '', save: null };
const edited = (text: string) => ({ dirty: true, text, save: { text, textSha256: 'hash', uploadId: 'up', parts: [text] } });

test.each(['docs/a.txt', 'docs/a.html', 'docs/a.pdf'])('row %s returns to its folder', (path) => {
  const t = openFile(listingOf(), M, path, { kind: 'listing', folder: 'docs' }, { screen: S1, size: 10 });
  if (path.endsWith('.pdf')) {
    expect(t.state.preview?.total).toBe(10);
    expect(t.effects).toEqual([{ kind: 'send-preview', modelId: M, path }]);
  }
  const s = t.state.editor ? land(t.state, path, 'x') : t.state;
  const b = fileBack(s, clean);
  expect(b.state.files?.path).toBe('docs');
  expect(b.effects).toEqual(path.endsWith('.html')
    ? [{ kind: 'send-close-app', modelId: M, path, screen: S1 }] : []);
  const forward = openFile(b.state, M, b.state.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state;
  expect(forward.lastFile[M]).toBe(path);
  if (path.endsWith('.pdf')) expect(forward.preview?.checking).toBe(true);
  if (path.endsWith('.html')) expect(forward.app?.from).toEqual({ kind: 'chat' });
}); // mutation: discard the retained listing

test.each(['docs/c.txt', 'docs/p.html', 'docs/p.pdf'])('typed path %s from a folder chooses its screen after the answer', (path) => {
  const s = openPath(listingOf(), M, path, S1).state;
  const t = viaApply(s, path.endsWith('.pdf') ? pdfAnswer(path, 900) : win(path, 'text'));
  if (path.endsWith('.txt')) expect(t.state.navigation.editor?.from).toEqual({ kind: 'listing', folder: 'docs' });
  if (path.endsWith('.html')) {
    expect(t.state.navigation.app).toMatchObject({ screen: S1, from: { kind: 'listing', folder: 'docs' } });
    expect(t.state.navigation.editor).toBeUndefined();
    expect(fileBack(t.state.navigation).state.files?.path).toBe('docs');
  }
  if (path.endsWith('.pdf')) {
    expect(t.state.navigation.preview?.total).toBe(900);
    expect(t.effects).toEqual([{ kind: 'send-preview', modelId: M, path }]);
  }
  expect(t.state.navigation.lastFile[M]).toBe(path);
}); // mutations: drop the origin; ignore the file type

test('a new typed path replaces the pending screen and origin', () => {
  const file = openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  const pending = leaveEditor(file, { kind: 'path', path: 'docs/a.html', screen: S1 }).state;
  expect(pending.files?.typed?.left?.path).toBe('docs/a.md');
  const next = openPath(pending, M, 'docs/b.txt', S2).state;
  expect(next.files?.typed?.screen).toBe(S2);
  expect(next.files?.typed?.left).toBeUndefined();
}); // mutation: retain the prior screen

test.each(['docs/b.txt', 'docs/b.html', 'docs/b.pdf'])('a Markdown link to %s returns to the Markdown', (path) => {
  let s = openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = land(s, 'docs/a.md', '# a');
  const t = openFile(s, M, path, { kind: 'file', path: 'docs/a.md' }, { screen: S1 });
  expect(t.state.fileStack.map(x => x.path)).toEqual(['docs/a.md']);
  if (path.endsWith('.html')) {
    expect(t.state.editor).toBeUndefined();
    expect(t.state.app?.from).toEqual({ kind: 'file', path: 'docs/a.md' });
  }
  if (path.endsWith('.pdf')) {
    const answered = viaApply(t.state, pdfAnswer(path, 20));
    expect(answered.effects).toEqual([{ kind: 'send-preview', modelId: M, path }]);
    const afterPreview = fileBack(answered.state.navigation);
    expect(afterPreview.state.editor?.path).toBe('docs/a.md');
    expect(afterPreview.state.rendered).toBe(true);
  }
  const b = fileBack(t.state, clean);
  expect(b.state.editor).toMatchObject({ path: 'docs/a.md', bytes: 0 });
  expect(b.state.rendered).toBe(true);
  expect(b.effects).toContainEqual({ kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 });
  if (path.endsWith('.html')) {
    expect(b.state.fileStack).toEqual([]);
    expect(b.effects).toEqual([
      { kind: 'send-close-app', modelId: M, path, screen: S1 },
      { kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 },
    ]);
  }
  const chatAgain = fileBack(land(b.state, 'docs/a.md', '# a'), clean).state;
  expect(openFile(chatAgain, M, chatAgain.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state.editor?.path).toBe('docs/a.md');
}); // mutation: do not push the left file

test.each(['docs/c.txt', 'docs/p.html', 'docs/p.pdf'])('typed path %s saves first and returns to the left file', (path) => {
  let s = openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = showRendered(land(s, 'docs/a.md', 'old'), false).state;
  const saving = leaveEditor(s, { kind: 'path', path, screen: S1 }, edited('new'));
  expect(saving.effects.map(e => e.kind)).toEqual(['send-write-part']);
  const sent = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up', part: 0, outcome: 'saved' });
  expect(sent.effects).toEqual([{ kind: 'send-read', modelId: M, path }]);
  const landed = viaApply(sent.state, path.endsWith('.pdf') ? pdfAnswer(path, 900) : win(path, 'data'));
  const b = fileBack(landed.state.navigation, clean);
  expect(b.state.editor?.path).toBe('docs/a.md');
  expect(b.state.rendered).toBe(true);
  expect(b.state.lastFile[M]).toBe('docs/a.md');
  const folder = fileBack(land(b.state, 'docs/a.md', 'new'), clean).state;
  expect(folder.files?.path).toBe('docs');
  expect(openFile(folder, M, folder.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state.editor?.path).toBe('docs/a.md');
}); // mutation: omit typed.left

test('a page-shaped typed folder is listed', () => {
  const t = openPath(listingOf(), M, 'docs/site.html', S1);
  const r = viaApply(t.state, { kind: 'file-listing', modelId: M, path: 'docs/site.html', entries: [] });
  expect(r.state.navigation.files?.path).toBe('docs/site.html');
  expect(r.state.navigation.app).toBeUndefined();
}); // mutation: classify a typed path before its answer

test('PDF checking handles missing, oversized and unanswered reads', () => {
  const s = openFile(chat(), M, 'docs/p.pdf', { kind: 'chat' }, { screen: S1 }).state;
  const missing = viaApply(s, { kind: 'file-listing', modelId: M, path: 'docs/p.pdf', entries: [], error: 'No such file.' });
  expect(missing.state.navigation.preview).toBeNull();
  expect(missing.state.navigation.files?.pathLink).toEqual({ path: 'docs', error: 'Couldn’t open. Try again.', errorDetail: 'No such file.' });
  expect(missing.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs' }]);
  const oversized = viaApply(s, pdfAnswer('docs/p.pdf', PREVIEW_MAX_BYTES + 1));
  expect(oversized.state.navigation.preview?.refused).toBe('too_large');
  expect(oversized.effects).toEqual([]);
  const unanswered = viaApply(s, { kind: 'read-unanswered', modelId: M, path: 'docs/p.pdf' });
  expect(unanswered.state.navigation.preview?.unanswered).toBe(true);
  expect(unanswered.state.navigation.preview?.checking).toBeUndefined();
  expect(filesError(s).state.preview?.unanswered).toBe(true);
}); // mutations: keep the preview on refusal; skip the size check; skip checking on error

test('late PDF reads and preview replies cannot overwrite the next screen', () => {
  let s = openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = land(s, 'docs/a.md', '# a');
  s = openFile(s, M, 'docs/p.pdf', { kind: 'file', path: 'docs/a.md' }, { screen: S1 }).state;
  const b = fileBack(s).state;
  expect(b.orphanRead).toEqual({ modelId: M, path: 'docs/p.pdf' });
  expect(viaApply(b, pdfAnswer('docs/p.pdf', 10)).state.navigation.files?.file).toBeUndefined();
  expect(viaApply(b, win('docs/a.md', '# a')).state.navigation.editor?.loaded).toBe('# a');
  const checking = openFile(chat(), M, 'b.pdf', { kind: 'chat' }, { screen: S1 }).state;
  expect(previewReady(checking, { kind: 'preview-ready', modelId: M, token: 't', previewKind: 'pdf' }).state).toBe(checking);
  expect(previewUnanswered(checking, { kind: 'preview-unanswered', modelId: M, path: 'b.pdf' }).state).toBe(checking);
}); // mutations: orphan before reopening; accept preview replies while checking

test('a PDF through a symbolic link retains the requested name', () => {
  const s = openFile(chat(), M, 'link/x.pdf', { kind: 'chat' }, { screen: S1 }).state;
  const t = viaApply(s, pdfAnswer('real/x.pdf', 10, 'link/x.pdf'));
  expect(t.state.navigation.preview?.path).toBe('link/x.pdf');
  expect(t.effects).toEqual([{ kind: 'send-preview', modelId: M, path: 'link/x.pdf' }]);
}); // mutation: match the resolved path

test('app Source preserves the stack and last file and Back reopens Markdown', () => {
  let s = openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = land(s, 'docs/a.md', '# a');
  s = openFile(s, M, 'docs/page.html', { kind: 'file', path: 'docs/a.md' }, { screen: S1 }).state;
  const stack = s.fileStack;
  const last = s.lastFile;
  s = showRendered(s, false).state;
  expect(s.fileStack).toBe(stack);
  expect(s.lastFile).toBe(last);
  s = showRendered(land(s, 'docs/page.html', '<p>'), true, clean).state;
  expect(s.fileStack).toBe(stack);
  expect(s.lastFile).toBe(last);
  const b = fileBack(s);
  expect(b.state.editor?.path).toBe('docs/a.md');
  expect(b.state.rendered).toBe(true);
  expect(b.effects.map(e => e.kind)).toEqual(['send-close-app', 'send-read']);
}); // mutation: pop the stack when closing Source

for (const origin of ['link', 'typed path'] as const) {
  for (const answer of ['oversized', 'refused'] as const) {
    test.each([false, true])(`app Source reader from ${origin}, ${answer}, App restored %s keeps File Back`, (restoreApp) => {
      let s = land(openFile(listingOf(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state, 'docs/a.md', '# Before');
      if (origin === 'link') {
        s = openFile(s, M, 'docs/page.html', { kind: 'file', path: 'docs/a.md' }, { screen: S2 }).state;
      } else {
        s = leaveEditor(showRendered(s, false).state, { kind: 'path', path: 'docs/page.html', screen: S2 }, clean).state;
        s = viaApply(s, win('docs/page.html', '<p>')).state.navigation;
      }
      expect(s.fileStack.map(file => file.path)).toEqual(['docs/a.md']);
      expect(s.app?.from).toEqual({ kind: 'file', path: 'docs/a.md' });
      const stack = s.fileStack;
      const last = s.lastFile;
      s = showRendered(s, false).state;
      const first = answer === 'oversized'
        ? { ...win('docs/page.html', '<p>'), total: EDIT_MAX_BYTES + 1 }
        : { ...win('docs/page.html', ''), refused: 'unreadable' };
      s = viaApply(s, first).state.navigation;
      expect(s.editor).toBeUndefined();
      expect(s.app?.source?.file?.[answer === 'oversized' ? 'tooLargeToEdit' : 'refused'])
        .toBe(answer === 'oversized' ? true : 'unreadable');
      expect(s.fileStack).toBe(stack);
      expect(s.lastFile).toBe(last);
      if (restoreApp) s = showRendered(s, true).state;
      expect(s.fileStack).toBe(stack);
      expect(s.lastFile).toBe(last);
      const back = fileBack(s);
      expect(back.state.app).toBeUndefined();
      expect(back.state.editor).toMatchObject({ path: 'docs/a.md', bytes: 0, loaded: '' });
      expect(back.state.rendered).toBe(true);
      expect(back.state.fileStack).toEqual([]);
      expect(back.state.lastFile[M]).toBe('docs/a.md');
      expect(back.effects).toEqual([
        { kind: 'send-close-app', modelId: M, path: 'docs/page.html', screen: S2 },
        { kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 },
      ]);
      expect(land(back.state, 'docs/a.md', '# Fresh').editor?.loaded).toBe('# Fresh');
    }); // mutation: source-reader-drops-stack (use withoutEditor for Source fallback)
  }
}

for (const settlement of ['read-unanswered', 'parse-error', 'too-large'] as const) {
  test.each(['ready', 'unanswered'] as const)(`a PDF with ${settlement} and no preview request rejects an older %s outcome`, (outcome) => {
    const first = openFile(chat(), M, 'a.pdf', { kind: 'chat' }, { screen: S1, size: 10 });
    expect(first.effects).toEqual([{ kind: 'send-preview', modelId: M, path: 'a.pdf' }]);
    const checking = openFile(fileBack(first.state).state, M, 'b.pdf', { kind: 'chat' }, { screen: S2 });
    expect(checking.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'b.pdf' }]);
    const failed = viaApply(checking.state, settlement === 'read-unanswered'
      ? { kind: 'read-unanswered', modelId: M, path: 'b.pdf' }
      : settlement === 'parse-error' ? { kind: 'error', about: 'files', message: 'Unreadable window' }
        : pdfAnswer('b.pdf', PREVIEW_MAX_BYTES + 1));
    expect(failed.effects).toEqual(settlement === 'parse-error'
      ? [{ kind: 'report-error', message: 'Unreadable window' }] : []);
    expect(failed.state.navigation.preview).toMatchObject(settlement === 'too-large'
      ? { path: 'b.pdf', refused: 'too_large' } : { path: 'b.pdf', unanswered: true });
    const late = apply(failed.state, outcome === 'ready'
      ? { kind: 'preview-ready', modelId: M, token: 'a-token', previewKind: 'pdf' }
      : { kind: 'preview-unanswered', modelId: M, path: 'a.pdf' });
    expect(late.state).toBe(failed.state);
    expect(late.state.navigation.preview?.token).toBeUndefined();
    expect(late.effects).toEqual([]);
  }); // mutation: unrequested-preview-accepted (guard only checking in minePreview)
}

test('Back from Source saves before stopping the app', () => {
  let s = openFile(listingOf(), M, 'docs/page.html', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = land(showRendered(s, false).state, 'docs/page.html', '<p>');
  const t = fileBack(s, edited('<p>!'));
  expect(t.effects.map(e => e.kind)).toEqual(['send-write-part']);
  const done = fileWrite(t.state, { kind: 'file-write', modelId: M, path: 'docs/page.html', uploadId: 'up', part: 0, outcome: 'saved' });
  expect(done.effects.map(e => e.kind)).toEqual(['send-close-app']);
  expect(done.state.files?.path).toBe('docs');
}); // mutation: send Source Back to the file instead of the app

test('a typed path from plain text returns to its editor', () => {
  let s = openFile(listingOf(), M, 'docs/a.txt', { kind: 'listing', folder: 'docs' }, { screen: S1 }).state;
  s = land(s, 'docs/a.txt', 'a');
  const t = leaveEditor(s, { kind: 'path', path: 'docs/b.txt', screen: S1 }, clean);
  const next = viaApply(t.state, win('docs/b.txt', 'b')).state.navigation;
  const b = fileBack(next, clean);
  expect(b.state.editor?.path).toBe('docs/a.txt');
  expect(b.state.rendered).toBe(false);
  const appAsk = leaveEditor(s, { kind: 'path', path: 'docs/p.html', screen: S1 }, clean);
  const app = viaApply(appAsk.state, win('docs/p.html', '<p>')).state.navigation;
  const appBack = fileBack(app);
  expect(appBack.state.editor?.path).toBe('docs/a.txt');
  expect(appBack.state.rendered).toBe(false);
}); // mutation: always reopen a stacked file rendered

test('a second checking PDF owns only its own answer', () => {
  const first = openFile(chat(), M, 'a.pdf', { kind: 'chat' }, { screen: S1 }).state;
  const second = openFile(first, M, 'b.pdf', { kind: 'chat' }, { screen: S1 }).state;
  const old = viaApply(second, pdfAnswer('a.pdf', 10));
  expect(old.state.navigation.preview?.path).toBe('b.pdf');
  expect(old.state.navigation.preview?.checking).toBe(true);
  expect(viaApply(old.state.navigation, pdfAnswer('b.pdf', 20)).state.navigation.preview?.total).toBe(20);
}); // mutation: match the model alone

test('app reopen keeps its supplied screen, and UI Back uses fileBack', () => {
  const s = openFile(chat(), M, 'page.html', { kind: 'chat' }, { screen: S1 }).state;
  expect(reopenApp(s).effects).toEqual([{ kind: 'send-open-app', modelId: M, path: 'page.html', screen: S1 }]);
  expect(viaApply(s, { kind: 'ui-file-back' }).effects).toEqual([{ kind: 'send-close-app', modelId: M, path: 'page.html', screen: S1 }]);
}); // mutations: change the screen id; leave UI Back unhandled

test('a reply text file and a large reader both go Back to chat', () => {
  const opened = openFile(chat(), M, 'notes/plan.txt', { kind: 'chat' }, { screen: S1 }).state;
  expect(opened.editor?.from).toEqual({ kind: 'chat' });
  expect(opened.lastFile[M]).toBe('notes/plan.txt');
  const back = fileBack(land(opened, 'notes/plan.txt', 'p'), clean).state;
  expect([back.editor, back.files, back.openModel]).toEqual([undefined, null, M]);
  expect(openFile(back, M, back.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state.editor?.path).toBe('notes/plan.txt');
  const big = viaApply(opened, { ...win('notes/plan.txt', 'p'), total: EDIT_MAX_BYTES + 1 }).state.navigation;
  expect(fileBack(big).state.files).toBeNull();
}); // mutations: skip the last file; send the large reader to its folder

test('a PDF read refused as unreadable lands on its folder with the read sentence', () => {
  const s = openFile(chat(), M, 'docs/p.pdf', { kind: 'chat' }, { screen: S1 }).state;
  const t = viaApply(s, { ...pdfAnswer('docs/p.pdf', 10), refused: 'unreadable' });
  expect(t.state.navigation.files?.pathLink).toEqual({ path: 'docs', error: readRefusalSentence('unreadable') });
  const r = viaApply(t.state.navigation, { kind: 'file-listing', modelId: M, path: 'docs', entries: [] });
  expect(r.state.navigation.files?.error).toBe(readRefusalSentence('unreadable'));
}); // mutation: treat unreadable as not_text

test('checking a PDF supersedes an orphan and settles an unreadable answer', () => {
  const loading = openFile(chat(), M, 'other.txt', { kind: 'chat' }, { screen: S1 }).state;
  const closed = fileBack(loading, clean).state;
  expect(closed.orphanRead?.path).toBe('other.txt');
  const pdfOpen = openFile(closed, M, 'p.pdf', { kind: 'chat' }, { screen: S1 }).state;
  expect(pdfOpen.orphanRead).toBeUndefined();
  expect(filesError(pdfOpen).state.preview).toMatchObject({ unanswered: true });
  expect(filesError({ ...pdfOpen, orphanRead: { modelId: M, path: 'old' } }).state.preview).toMatchObject({ unanswered: true });
}); // mutations: preserve the orphan on open; check it before the preview

test('fileView names the screen by the last component', () => {
  expect(fileView('a/index.HTML')).toEqual({ kind: 'app' });
  expect(fileView('x.htm')).toEqual({ kind: 'app' });
  expect(fileView('Programs/yearly/tunel-app.toml')).toEqual({ kind: 'app' });
  expect(fileView('y/Tunel-App.toml')).toEqual({ kind: 'text', rendered: false });
  expect(fileView('p.PDF')).toEqual({ kind: 'pdf' });
  expect(fileView('n.md')).toEqual({ kind: 'text', rendered: true });
  expect(fileView('t.tex')).toEqual({ kind: 'text', rendered: true });
  expect(fileView('htmlish')).toEqual({ kind: 'text', rendered: false });
}); // mutation: match the manifest case-insensitively

test('Back says where it goes', () => {
  expect(originLabel({ kind: 'chat' })).toBe('Chat');
  expect(originLabel({ kind: 'listing', folder: 'docs' })).toBe('Files');
  expect(originLabel({ kind: 'file', path: 'docs/a-very-long-name.md' })).toBe('File');
}); // mutation: return the file name

test('a reply link to a page opens its app; Back to the chat stops it; forward reopens the app', () => {
  const t = openFile(chat(), M, 'site/page.html', { kind: 'chat' }, { screen: S1 });
  expect(t.state.app).toMatchObject({ path: 'site/page.html', screen: S1, from: { kind: 'chat' } });
  expect(t.effects).toEqual([{ kind: 'send-open-app', modelId: M, path: 'site/page.html', screen: S1 }]);
  expect(t.state.lastFile[M]).toBe('site/page.html');
  const b = fileBack(t.state);
  expect(b.state.app).toBeUndefined();
  expect(b.effects).toEqual([{ kind: 'send-close-app', modelId: M, path: 'site/page.html', screen: S1 }]);
  expect(openFile(b.state, M, b.state.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state.app?.screen).toBe(S2);
}); // mutation: skip lastFile for apps

test('a reply link to a PDF reads before preview and Back returns to chat', () => {
  const t = openFile(chat(), M, 'paper.pdf', { kind: 'chat' }, { screen: S1 });
  expect(t.state.preview).toEqual({ modelId: M, path: 'paper.pdf', from: { kind: 'chat' }, checking: true });
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'paper.pdf' }]);
  const r = apply({ ...initialState, navigation: t.state }, { kind: 'file-window', modelId: M, path: 'paper.pdf', total: 5000, offset: 0, length: 0, text: '', refused: 'not_text' });
  expect(r.state.navigation.preview).toEqual({ modelId: M, path: 'paper.pdf', from: { kind: 'chat' }, total: 5000 });
  expect(r.effects).toEqual([{ kind: 'send-preview', modelId: M, path: 'paper.pdf' }]);
  const b = fileBack(r.state.navigation).state;
  expect([b.preview, b.openModel]).toEqual([null, M]);
  expect(openFile(b, M, b.lastFile[M]!, { kind: 'chat' }, { screen: S2 }).state.preview?.checking).toBe(true);
}); // mutation: route the window to the explorer first
