import { expect, test } from 'vitest';
import {
  initialNavigation, openFiles, fileListing, openSession, openFile, appOpenSent, editorWindow,
  editorHashed, leaveEditor, backOutcome, fileWrite, fileBack, showRendered, listDir, resolveConflict,
  fileWindow, editorListing, openPath, readUnanswered, type EditedReport, type FileWindowEvent,
} from '../../src/model/navigation.js';
import { draftKey, utf8Bytes } from '../../src/model/editor-doc.js';
import { EDIT_MAX_BYTES } from '../../src/model/editor-limits.js';
import { apply, initialState, type AppEvent } from '../../src/model/app-model.js';
import {
  MAX_RESOLVE_CANDIDATES, PathMessageCache, nextCandidates, nextFileBatch, noteMessage, pathRequestAllowed,
} from '../../src/model/path-links.js';
import type { PreparedSave } from '../../src/model/editor-save.js';
import type { AppState, Effect, NavigationState } from '../../src/model/types.js';

const M = 'm1';

function win(path: string, text: string, offset = 0, total = utf8Bytes(text)): FileWindowEvent {
  return { kind: 'file-window', modelId: M, path, total, offset, length: utf8Bytes(text), text };
}

function land(s: NavigationState, path: string, text: string, sha = `sha(${text})`): NavigationState {
  return editorHashed(editorWindow(s, win(path, text)).state, M, path, sha).state;
}

function save(text: string, id = 'up1'): PreparedSave {
  return { text, textSha256: `sha(${text})`, uploadId: id, parts: [text] };
}
const edited = (text: string): EditedReport => ({ dirty: true, text, save: save(text) });
const clean: EditedReport = { dirty: false, text: '', save: null };
const writes = (effects: readonly Effect[]) => effects.filter((e) => e.kind === 'send-write-part');

function listing(): NavigationState {
  const opened = openFiles(openSession(initialNavigation, M).state, M, 'docs').state;
  return fileListing(opened, {
    kind: 'file-listing', modelId: M, path: 'docs',
    entries: [{ name: 'a.md', kind: 'file', size: 3, modified: 1 }],
  }).state;
}

test('Back from a file opened from the listing returns to that folder', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const t = fileBack(s, clean);
  expect(t.state.editor).toBeUndefined();
  expect(t.state.files).toMatchObject({ modelId: M, path: 'docs', entries: [{ name: 'a.md' }] });
  // The listing was kept underneath, so nothing is fetched again.
  expect(t.effects).toEqual([]);
});

test('Back from a file opened from a chat link returns to the chat', () => {
  const chat = openSession(initialNavigation, M).state;
  const s = land(showRendered(openFile(chat, M, 'README.md', { kind: 'chat' }, { screen: 'screen1' }).state, false).state, 'README.md', 'r');
  const t = fileBack(s, clean);
  expect(t.state.editor).toBeUndefined();
  expect(t.state.openModel).toBe(M);
  expect(t.state.files).toBeNull();
  expect(t.effects).toEqual([]);
});

test('Back from a shown editor with no report from the editor does nothing', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  expect(fileBack(s).state).toBe(s);
});

test('Back with an edit saves first, then returns', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const saving = fileBack(s, edited('aaab'));
  expect(writes(saving.effects)).toHaveLength(1);
  expect(saving.state.editor?.path).toBe('docs/a.md');
  const done = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.editor).toBeUndefined();
  expect(done.state.files?.path).toBe('docs');
});

test('Back after a link to B from A’s rendered view returns to A, on its rendered view', () => {
  const a = land(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state,
    'docs/a.md', '[b](b.md)');
  expect(a.rendered).toBe(true);
  // A link tapped in the rendered view: the editor is not on screen.
  const toB = openFile(a, M, 'docs/b.md', { kind: 'file', path: 'docs/a.md' }, { screen: 'screen2' });
  expect(toB.state.editor).toMatchObject({ path: 'docs/b.md', from: { kind: 'file', path: 'docs/a.md' } });
  expect(toB.state.fileStack).toEqual([{ modelId: M, path: 'docs/a.md', from: { kind: 'listing', folder: 'docs' } }]);
  const b = land(showRendered(toB.state, false).state, 'docs/b.md', 'bbb');
  expect(b.rendered).toBe(false);

  const backToA = fileBack(b, clean);
  expect(backToA.state.editor).toMatchObject({ path: 'docs/a.md', from: { kind: 'listing', folder: 'docs' } });
  expect(backToA.state.rendered).toBe(true);
  expect(backToA.state.fileStack).toEqual([]);
  expect(backToA.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 }]);

  const a2 = land(backToA.state, 'docs/a.md', '[b](b.md)');
  const out = fileBack(a2);
  expect(out.state.editor).toBeUndefined();
  expect(out.state.files?.path).toBe('docs');
});

test('forward opens the resident’s last file as if from its chat', () => {
  const chat = openSession(initialNavigation, M).state;
  expect(chat.lastFile[M]).toBeUndefined();
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const left = leaveEditor(s, { kind: 'chat' }, clean);
  expect(left.state.lastFile).toEqual({ [M]: 'docs/a.md' });
  const t = openFile(left.state, M, left.state.lastFile[M]!, { kind: 'chat' }, { screen: 'screen2' });
  expect(t.state.editor).toMatchObject({ modelId: M, path: 'docs/a.md', from: { kind: 'chat' } });
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 }]);
  expect(fileBack(land(t.state, 'docs/a.md', 'aaa'), clean).state.openModel).toBe(M);
});

test('a leave to another resident opens that resident’s chat', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const t = leaveEditor(s, { kind: 'resident', modelId: 'm2' }, clean);
  expect(t.state.openModel).toBe('m2');
  expect(t.state.editor).toBeUndefined();
  expect(t.state.files).toBeNull();
});

function appView(): NavigationState {
  const opened = openFile(listing(), M, 'docs/page.html', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state;
  return appOpenSent(opened, 'screen1', 'n1');
}

test('HTML source: App off opens the editor on the same path, App on leaves through a save', () => {
  const app = appView();
  const off = showRendered(app, false);
  expect(off.state.editor).toMatchObject({ path: 'docs/page.html', from: { kind: 'app' } });
  expect(off.state.rendered).toBe(false);
  expect(off.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/page.html', offset: 0 }]);
  const src = land(off.state, 'docs/page.html', '<p>');
  expect(showRendered(src, true).state).toBe(src);

  const on = showRendered(src, true, edited('<p>hi'));
  expect(writes(on.effects)).toMatchObject([{ path: 'docs/page.html', text: '<p>hi' }]);
  expect(on.state.editor?.saving?.leaveTo).toEqual({ kind: 'rendered' });
  const done = fileWrite(on.state, { kind: 'file-write', modelId: M, path: 'docs/page.html', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.editor).toBeUndefined();
  expect(done.state.rendered).toBe(false);
  expect(done.state.app?.screen).toBe('screen1');
});

test('HTML source: App on leaves through a save and returns to the app’s view', () => {
  const src = land(showRendered(appView(), false).state, 'docs/page.html', '<p>');
  const saving = showRendered(src, true, edited('<p>!'));
  expect(writes(saving.effects)).toHaveLength(1);
  const done = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'docs/page.html', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.editor).toBeUndefined();
  expect(done.state.rendered).toBe(false);
  expect(done.state.app?.path).toBe('docs/page.html');
});

test('a Markdown file keeps its document under the rendered view and shows the editor again on App off', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const on = showRendered(s, true, clean);
  expect(on.state.rendered).toBe(true);
  expect(on.state.editor?.loaded).toBe('aaa');
  const off = showRendered(on.state, false);
  expect(off.state.rendered).toBe(false);
  expect(off.state.editor?.loaded).toBe('aaa');
});

/* Path resolution for the open file shares the chat's scheduler. */

function run(s: AppState, ...events: AppEvent[]): AppState {
  for (const e of events) s = apply(s, e).state;
  return s;
}

function withFile(path = 'docs/a.md'): AppState {
  return run(initialState, { kind: 'ui-open-session', modelId: M },
    { kind: 'ui-open-file', modelId: M, path, from: { kind: 'chat' }, screen: 'ab'.repeat(16) });
}

test('a file resolve asked while a chat batch is outstanding is sent after it and answered to the file', () => {
  const cache = new PathMessageCache();
  noteMessage(cache, M, 7, ['chat.md']);
  let s = withFile();
  const chat = nextCandidates(cache, M)!;
  s = run(s, { kind: 'path-request', modelId: M, nonce: 'chat1', candidates: chat.candidates, messages: chat.messages });
  s = run(s, { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates: ['docs/b.md', 'b.md'] });
  // The resident's one slot is taken by the chat.
  expect(pathRequestAllowed(s.pathLinks, M, 'file1')).toBe(false);
  const chatAnswer = apply(s, { kind: 'resolve-paths', modelId: M, nonce: 'chat1', answer: { nonce: 'chat1', results: [{ path: 'chat.md' }] } });
  expect(chatAnswer.effects).toMatchObject([{ kind: 'apply-path-results', modelId: M }]);
  expect(chatAnswer.state.navigation.editor?.resolved).toBeUndefined();
  s = chatAnswer.state;

  expect(pathRequestAllowed(s.pathLinks, M, 'file1')).toBe(true);
  expect(nextFileBatch(s.pathLinks, M)?.candidates).toEqual(['docs/b.md', 'b.md']);
  s = run(s, { kind: 'file-path-request', modelId: M, nonce: 'file1' });
  expect(nextFileBatch(s.pathLinks, M)).toBeNull();
  const fileAnswer = apply(s, { kind: 'resolve-paths', modelId: M, nonce: 'file1', answer: { nonce: 'file1', results: [{ path: 'docs/b.md' }, null] } });
  expect(fileAnswer.effects).toEqual([]);
  expect(fileAnswer.state.navigation.editor?.resolved).toEqual({ 'docs/b.md': 'docs/b.md' });
  expect(fileAnswer.state.pathLinks.pending.size).toBe(0);
});

test('seventy link candidates go in three batches', () => {
  const candidates = Array.from({ length: 70 }, (_, i) => `c${i}.md`);
  let s = run(withFile(), { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates });
  const sizes: number[] = [];
  // Bounded, so a scheduler that never empties its queue fails here rather than spins.
  for (let i = 0; i < 10 && nextFileBatch(s.pathLinks, M); i += 1) {
    const batch = nextFileBatch(s.pathLinks, M)!;
    sizes.push(batch.candidates.length);
    s = run(s, { kind: 'file-path-request', modelId: M, nonce: `n${i}` },
      { kind: 'resolve-paths', modelId: M, nonce: `n${i}`, answer: { nonce: `n${i}`, results: batch.candidates.map(() => null) } });
  }
  expect(sizes).toEqual([MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATES, 70 - 2 * MAX_RESOLVE_CANDIDATES]);
  s = run(s, { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates });
  expect(nextFileBatch(s.pathLinks, M)).toBeNull();
});

test('a busy answer, or no answer, puts a file batch back to be asked again', () => {
  let s = run(withFile(), { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates: ['x.md'] },
    { kind: 'file-path-request', modelId: M, nonce: 'n1' });
  s = run(s, { kind: 'resolve-paths', modelId: M, nonce: 'n1', answer: { nonce: 'n1', busy: true } });
  expect(nextFileBatch(s.pathLinks, M)?.candidates).toEqual(['x.md']);
  expect(s.pathLinks.pending.size).toBe(0);
  s = run(s, { kind: 'file-path-request', modelId: M, nonce: 'n2' }, { kind: 'resolve-paths-unanswered', modelId: M, nonce: 'n2' });
  expect(nextFileBatch(s.pathLinks, M)?.candidates).toEqual(['x.md']);
});

test('the app model routes the editor’s windows and save answers to the editor, not the explorer', () => {
  const s = run(withFile(), win('docs/a.md', 'aaa'), { kind: 'editor-hashed', modelId: M, path: 'docs/a.md', sha256: 'h' });
  expect(s.navigation.editor).toMatchObject({ loaded: 'aaa', baseSha256: 'h' });
  const saving = apply(s, { kind: 'ui-leave-editor', to: { kind: 'chat' }, edited: edited('aaab') });
  expect(writes(saving.effects)).toHaveLength(1);
  const done = apply(saving.state, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.navigation.editor).toBeUndefined();
  expect(done.state.navigation.openModel).toBe(M);
});

/* Kept drafts across leaves from the rendered view. */

const KEY_A = `${M}\u0000docs/a.md`;
const keptWhole = { kind: 'whole' as const, text: 'mine', baseSha256: 'old', textSha256: 'sha(mine)' };

test('a kept draft survives a leave from the rendered view, where it was never shown', () => {
  const start = { ...listing(), drafts: { [KEY_A]: keptWhole } };
  const opened = openFile(start, M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state;
  const s = land(opened, 'docs/a.md', 'disk', 'h1');
  expect(s.rendered).toBe(true);
  expect(fileBack(s).state.drafts[KEY_A]).toEqual(keptWhole);
  expect(openFile(s, M, 'docs/b.md', { kind: 'file', path: 'docs/a.md' }, { screen: 'screen2' }).state.drafts[KEY_A]).toEqual(keptWhole);
});

test('a restored draft the operator undid in a shown editor is dropped on a clean leave', () => {
  const start = { ...listing(), drafts: { [KEY_A]: keptWhole } };
  const s = land(showRendered(openFile(start, M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'disk', 'h1');
  expect(fileBack(s, clean).state.drafts[KEY_A]).toBeUndefined();
});

function largeFrom(from: Parameters<typeof openFile>[3], base: NavigationState, path = 'docs/big.log'): NavigationState {
  const opened = showRendered(openFile(base, M, path, from, { screen: 'screen1' }).state, false).state;
  return editorWindow(opened, win(path, 'head', 0, EDIT_MAX_BYTES + 1)).state;
}

test('Back from a large file opened from a chat link returns to the chat', () => {
  const s = largeFrom({ kind: 'chat' }, openSession(initialNavigation, M).state);
  expect(s.files?.file?.tooLargeToEdit).toBe(true);
  const t = listDir(s, M, 'docs');
  expect(t.state.files).toBeNull();
  expect(t.state.openModel).toBe(M);
  expect(t.effects).toEqual([]);
});

test('Back from a large file opened from the listing returns to the folder', () => {
  const s = largeFrom({ kind: 'listing', folder: 'docs' }, listing());
  const t = listDir(s, M, 'docs');
  expect(t.state.files?.file).toBeUndefined();
  expect(t.state.files?.path).toBe('docs');
});

test('Back from a large file opened from a file link returns to that file, and the stack is not left behind', () => {
  const a = land(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state,
    'docs/a.md', '[big](big.log)');
  const toBig = openFile(a, M, 'docs/big.log', { kind: 'file', path: 'docs/a.md' }, { screen: 'screen2' }).state;
  const s = editorWindow(toBig, win('docs/big.log', 'head', 0, EDIT_MAX_BYTES + 1)).state;
  expect(s.editor).toBeUndefined();
  expect(s.fileStack).toEqual([]);
  const t = listDir(s, M, 'docs');
  expect(t.state.editor).toMatchObject({ path: 'docs/a.md', from: { kind: 'listing', folder: 'docs' } });
  expect(t.state.rendered).toBe(true);
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 }]);
  const out = fileBack(land(t.state, 'docs/a.md', '[big](big.log)'));
  expect(out.state.files?.path).toBe('docs');
  expect(out.state.files?.file).toBeUndefined();
});

test('opening a session while a save is in flight keeps the edit as a draft', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa', 'h0');
  const saving = fileBack(s, edited('aaab')).state;
  const away = openSession(saving, 'm2').state;
  const late = fileWrite(away, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'refused' });
  expect(late.state.drafts[KEY_A]).toEqual({ kind: 'whole', text: 'aaab', baseSha256: 'h0', textSha256: 'sha(aaab)' });
});

test('opening a session while the conflict sheet is open keeps the edit as a draft', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa', 'h0');
  const saving = fileBack(s, edited('aaab')).state;
  const conflict = fileWrite(saving, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk' }).state;
  const away = openSession(conflict, 'm2').state;
  expect(away.drafts[KEY_A]).toEqual({ kind: 'whole', text: 'aaab', baseSha256: 'h0', textSha256: 'sha(aaab)' });
});

test('a changed answer with no hash does not offer Save my version', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa', 'h0');
  const saving = fileBack(s, edited('aaab')).state;
  const conflict = fileWrite(saving, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'changed' }).state;
  expect(conflict.editor?.conflict).toBeDefined();
  expect(resolveConflict(conflict, 'mine', save('aaab', 'up2')).state).toBe(conflict);
});

test('no resolve batch is sent for a file that has closed', () => {
  let s = run(withFile(), { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates: ['x.md'] });
  expect(nextFileBatch(s.pathLinks, M)).not.toBeNull();
  s = run(s, win('docs/a.md', 'aaa'), { kind: 'ui-leave-editor', to: { kind: 'chat' }, edited: clean });
  expect(s.navigation.editor).toBeUndefined();
  expect(nextFileBatch(s.pathLinks, M)).toBeNull();
  // Closed by opening another session, not through a leave.
  let t = run(withFile(), { kind: 'ui-file-resolve-wanted', modelId: M, path: 'docs/a.md', candidates: ['x.md'] });
  t = run(t, { kind: 'ui-open-session', modelId: 'm2' });
  expect(nextFileBatch(t.pathLinks, M)).toBeNull();
});

/* The leaves the file screen adds, the reader's own Back, and a
 * closed editor's read in flight. */

test('the app view Back from its source saves first, then stops the app', () => {
  const src = land(showRendered(appView(), false).state, 'docs/page.html', '<p>');
  const saving = fileBack(src, edited('<p>!'));
  expect(writes(saving.effects)).toHaveLength(1);
  expect(saving.state.app).toBeDefined();
  const done = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'docs/page.html', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.app).toBeUndefined();
  expect(done.state.editor).toBeUndefined();
  expect(done.effects).toEqual([{ kind: 'send-close-app', modelId: M, path: 'docs/page.html', screen: 'screen1' }]);
  expect(done.state.files?.path).toBe('docs');
});

test('the app view Back from a clean source stops the app at once', () => {
  const src = land(showRendered(appView(), false).state, 'docs/page.html', '<p>');
  const t = fileBack(src, clean);
  expect(t.state.app).toBeUndefined();
  expect(t.effects).toEqual([{ kind: 'send-close-app', modelId: M, path: 'docs/page.html', screen: 'screen1' }]);
});

test('a path typed on the file screen saves, then opens the explorer there', () => {
  const chat = openSession(initialNavigation, M).state;
  const s = land(showRendered(openFile(chat, M, 'README.md', { kind: 'chat' }, { screen: 'screen1' }).state, false).state, 'README.md', 'r');
  const saving = leaveEditor(s, { kind: 'path', path: 'docs', screen: 'screen2' }, edited('r!'));
  expect(writes(saving.effects)).toHaveLength(1);
  const done = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'README.md', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.editor).toBeUndefined();
  expect(done.state.files).toMatchObject({ modelId: M, path: 'docs', loading: true });
  expect(done.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs' }]);
  // With the listing already open underneath, the typed path is read there.
  const fromListing = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'a');
  const typed = leaveEditor(fromListing, { kind: 'path', path: 'src', screen: 'screen2' }, clean);
  expect(typed.state.files).toMatchObject({ modelId: M, path: 'docs', loading: true, entries: [{ name: 'a.md' }] });
  expect(typed.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'src' }]);
});

test('the reader Back returns where a large file was opened from, and to its folder otherwise', () => {
  const s = largeFrom({ kind: 'chat' }, openSession(initialNavigation, M).state);
  const t = fileBack(s);
  expect(t.state.files).toBeNull();
  expect(t.state.openModel).toBe(M);
  const plain = fileWindow(listing(), win('docs/a.md', 'aaa')).state;
  expect(plain.files?.file?.path).toBe('docs/a.md');
  const up = fileBack(plain);
  expect(up.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs' }]);
  expect(fileBack(listing()).state).toEqual(listing());
});

test('a window still on its way when the editor closes never lands in the explorer', () => {
  const s = showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state;
  const left = fileBack(s, clean).state;
  expect(left.editor).toBeUndefined();
  const late = fileWindow(left, win('docs/a.md', 'aaa'));
  expect(late.state.files?.file).toBeUndefined();
  expect(late.state).toBe(left);
  // A whole file left behind has no read in flight, so nothing is dropped.
  const whole = fileBack(land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa'), clean).state;
  expect(whole.orphanRead).toBeUndefined();
});

test('App on over a too-large app file closes the reader and shows the app', () => {
  const off = showRendered(appView(), false).state;
  const big = editorWindow(off, win('docs/page.html', '<p>', 0, EDIT_MAX_BYTES + 1)).state;
  expect(big.app?.source?.file?.tooLargeToEdit).toBe(true);
  expect(big.orphanRead).toBeUndefined();
  const on = showRendered(big, true).state;
  expect(on.app?.source).toBeUndefined();
  expect(on.app?.screen).toBe('screen1');
});

test('a reply link to a path that answers as a folder, or as gone, lands in the explorer as a path link does', () => {
  const chat = openSession(initialNavigation, M).state;
  const opened = showRendered(openFile(chat, M, 'docs/gone.md', { kind: 'chat' }, { screen: 'screen1' }).state, false).state;
  const gone = editorListing(opened, { kind: 'file-listing', modelId: M, path: 'docs/gone.md', entries: [], error: 'nothing at that path' });
  expect(gone.state.editor).toBeUndefined();
  expect(gone.state.files).toMatchObject({ modelId: M, pathLink: { path: 'docs', error: 'Couldn’t open. Try again.', errorDetail: 'nothing at that path' } });
  expect(gone.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs' }]);
  const folder = editorListing(opened, {
    kind: 'file-listing', modelId: M, path: 'docs/gone.md', entries: [{ name: 'x', kind: 'file', size: 1, modified: 1 }],
  });
  expect(folder.state.files).toMatchObject({ path: 'docs/gone.md', entries: [{ name: 'x' }] });
  // A listing for a file already loading is not the editor's.
  const loading = editorWindow(opened, win('docs/gone.md', 'abc', 0, 6)).state;
  expect(editorListing(loading, { kind: 'file-listing', modelId: M, path: 'docs/gone.md', entries: [] }).state).toBe(loading);
});

test('a reply link whose first window is refused walks up to the nearest folder, with the error', () => {
  const chat = openSession(initialNavigation, M).state;
  const opened = showRendered(openFile(chat, M, 'docs/a.bin', { kind: 'chat' }, { screen: 'screen1' }).state, false).state;
  const t = editorWindow(opened, { kind: 'file-window', modelId: M, path: 'docs/a.bin', total: 9, offset: 0, length: 0, text: '', refused: 'not_text' });
  expect(t.state.editor).toBeUndefined();
  expect(t.state.files?.pathLink).toMatchObject({ path: 'docs' });
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs' }]);
});

/* Opening a typed path in the editor. */

test('a typed path naming a text file opens it in the editor, with Back to its folder', () => {
  const asked = openPath(listing(), M, 'src/x.rs', 'screen1');
  expect(asked.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'src/x.rs' }]);
  const t = fileWindow(asked.state, win('src/x.rs', 'fn x() {}\n'));
  expect(t.state.editor).toMatchObject({
    path: 'src/x.rs', from: { kind: 'listing', folder: 'src' }, loaded: 'fn x() {}\n', complete: true,
  });
  expect(t.state.rendered).toBe(false);
  expect(t.state.files?.file).toBeUndefined();
  // The first window is the editor's: nothing is asked again.
  expect(t.effects).toEqual([]);
  const out = fileBack(land(t.state, 'src/x.rs', 'fn x() {}\n'), clean);
  expect(out.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'src' }]);
  const md = fileWindow(openPath(listing(), M, 'docs/a.md', 'screen1').state, win('docs/a.md', '# A\n')).state;
  expect(md.editor?.path).toBe('docs/a.md');
  expect(md.rendered).toBe(true);
});

test('a typed path naming a file too large to edit stays in the reader and says so', () => {
  const t = fileWindow(openPath(listing(), M, 'big.log', 'screen1').state, win('big.log', 'head', 0, EDIT_MAX_BYTES + 1));
  expect(t.state.editor).toBeUndefined();
  expect(t.state.files?.file).toMatchObject({ path: 'big.log', tooLargeToEdit: true });
  // A later window of the same reader is the reader's, not a new open.
  const later = fileWindow(t.state, win('big.log', 'more', 4, EDIT_MAX_BYTES + 1));
  expect(later.state.editor).toBeUndefined();
});

test('a path typed on the file screen that names a text file opens that file in the editor', () => {
  const chat = openSession(initialNavigation, M).state;
  const s = land(showRendered(openFile(chat, M, 'README.md', { kind: 'chat' }, { screen: 'screen1' }).state, false).state, 'README.md', 'r');
  const left = leaveEditor(s, { kind: 'path', path: 'docs/b.txt', screen: 'screen2' }, clean).state;
  const t = fileWindow(left, win('docs/b.txt', 'b'));
  expect(t.state.editor).toMatchObject({ path: 'docs/b.txt', from: { kind: 'file', path: 'README.md' } });
});

test('App off in an app opened from a rendered Markdown link shows the page, and Back returns to the Markdown', () => {
  const md = land(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state,
    'docs/a.md', '[page](page.html)');
  const app = appOpenSent(openFile(md, M, 'docs/page.html', { kind: 'file', path: 'docs/a.md' }, { screen: 'screen1' }).state, 'screen1', 'n1');
  const off = showRendered(app, false);
  expect(off.state.editor).toMatchObject({ path: 'docs/page.html', from: { kind: 'app' } });
  expect(off.state.rendered).toBe(false);
  expect(off.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/page.html', offset: 0 }]);
  const src = land(off.state, 'docs/page.html', '<p>');
  // App on preserves the file below the app without reopening its editor.
  const toApp = showRendered(src, true, clean);
  expect(toApp.state.app?.screen).toBe('screen1');
  expect(toApp.state.editor).toBeUndefined();
  expect(toApp.state.fileStack).toBe(src.fileStack);
  expect(toApp.state.lastFile).toBe(src.lastFile);
  expect(toApp.effects).toEqual([]);
  const closed = fileBack(toApp.state);
  expect(closed.state.app).toBeUndefined();
  expect(closed.state.editor?.path).toBe('docs/a.md');
  expect(closed.state.rendered).toBe(true);
  expect(closed.state.editor?.from).toEqual({ kind: 'listing', folder: 'docs' });
  expect(closed.effects).toEqual([
    { kind: 'send-close-app', modelId: M, path: 'docs/page.html', screen: 'screen1' },
    { kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 },
  ]);
  const direct = fileBack(src, clean);
  expect(direct.state.app).toBeUndefined();
  expect(direct.state.editor?.path).toBe('docs/a.md');
  expect(direct.state.rendered).toBe(true);
});

/* A typed path is dropped when it can no longer be the answer. */

test('listing a folder, or a read with no answer, drops a typed path so a later first window is not taken for it', () => {
  const typed = openPath(listing(), M, 'src/x.rs', 'screen1').state;
  expect(typed.files?.typed?.path).toBe('src/x.rs');
  const listed = listDir(typed, M, 'docs').state;
  expect(listed.files?.typed).toBeUndefined();
  expect(fileWindow(listed, win('src/x.rs', 'x')).state.editor).toBeUndefined();
  const silent = readUnanswered(typed, { kind: 'read-unanswered', modelId: M, path: 'src/x.rs' }).state;
  expect(silent.files?.typed).toBeUndefined();
  expect(fileWindow(silent, win('src/x.rs', 'x')).state.editor).toBeUndefined();
});

test('leaving an app source with nothing under it leaves no rendered view switched on', () => {
  const src = land(showRendered(appView(), false).state, 'docs/page.html', '<p>');
  const closed = fileBack(src, clean).state;
  expect(closed.editor).toBeUndefined();
  expect(closed.rendered).toBe(false);
  const backed = showRendered(src, true, clean).state;
  expect(backed.editor).toBeUndefined();
  expect(backed.rendered).toBe(false);
});

// Hiding the app or a deploy reload saves in place: the editor stays open
// on the file, and the saved text becomes its new base.
test('a leave that stays on the file saves, keeps the editor open, and takes the saved text as its base', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const saving = leaveEditor(s, { kind: 'stay' }, edited('aaab'));
  expect(writes(saving.effects)).toHaveLength(1);
  expect(saving.state.editor?.saving).toBeDefined();
  const done = fileWrite(saving.state, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'saved' });
  expect(done.state.editor).toMatchObject({
    path: 'docs/a.md', loaded: 'aaab', baseSha256: 'sha(aaab)', complete: true,
  });
  expect(done.state.editor?.saving).toBeUndefined();
  expect(done.state.rendered).toBe(false);
  expect(done.state.files?.file).toBeFalsy();
  expect(done.effects).toEqual([{ kind: 'mark-editor-saved', modelId: M, path: 'docs/a.md' }]);
  const left = fileBack(done.state, clean);
  expect(writes(left.effects)).toEqual([]);
  expect(left.state.editor).toBeUndefined();
});

test('a stay-on-file save that fails keeps the draft and the editor open, and a conflict shows its sheet there', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  const saving = leaveEditor(s, { kind: 'stay' }, edited('aaab')).state;
  const failed = fileWrite(saving, { kind: 'write-unanswered', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0 });
  expect(failed.state.editor).toMatchObject({ path: 'docs/a.md', failed: true });
  expect(failed.state.drafts[draftKey(M, 'docs/a.md')]).toMatchObject({ kind: 'whole', text: 'aaab' });
  expect(failed.effects).toEqual([]);

  const changed = fileWrite(saving, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'f'.repeat(64) });
  expect(changed.state.editor?.conflict).toMatchObject({ leaveTo: { kind: 'stay' } });
  const disk = resolveConflict(changed.state, 'disk');
  expect(disk.state.editor?.path).toBe('docs/a.md');
  expect(disk.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'docs/a.md', offset: 0 }]);
});

test('a stay-on-file leave of a clean editor, or of a file not yet whole, writes nothing and changes nothing', () => {
  const s = land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state, 'docs/a.md', 'aaa');
  expect(leaveEditor(s, { kind: 'stay' }, clean).state).toBe(s);
  const loading = editorWindow(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state,
    win('docs/a.md', 'aa', 0, 9)).state;
  const t = leaveEditor(loading, { kind: 'stay' }, { dirty: true, text: 'xaa', save: null });
  expect(t.state).toBe(loading);
  expect(t.effects).toEqual([]);
});

/* A file reached through a symbolic link. The server answers a read under the
 * path the link resolves to; the connection carries the path that was asked. */

function viaLink(text: string, offset = 0, total = utf8Bytes(text)): FileWindowEvent {
  return { ...win('docs/TOP.md', text, offset, total), requestedPath: 'TOP.md' };
}

test('a file opened through a link takes the answer to its own read and keeps the name tapped', () => {
  let s: AppState = { ...initialState, navigation: showRendered(openFile(listing(), M, 'TOP.md', { kind: 'listing', folder: '' }, { screen: 'screen1' }).state, false).state };
  const first = apply(s, viaLink('ab', 0, 4));
  expect(first.state.navigation.editor).toMatchObject({ path: 'TOP.md', loaded: 'ab', bytes: 2, complete: false });
  expect(first.effects).toEqual([{ kind: 'send-read', modelId: M, path: 'TOP.md', offset: 2 }]);
  s = apply(first.state, viaLink('cd', 2, 4)).state;
  expect(s.navigation.editor).toMatchObject({ path: 'TOP.md', loaded: 'abcd', complete: true });
  expect(s.navigation.files?.file).toBeUndefined();
});

test('a typed path naming a link opens the editor under the typed name, from the link\'s folder', () => {
  const asked = openPath(listing(), M, 'TOP.md', 'screen1');
  const t = fileWindow(asked.state, viaLink('# Top\n'));
  expect(t.state.editor).toMatchObject({ path: 'TOP.md', from: { kind: 'listing', folder: '' }, loaded: '# Top\n', complete: true });
  expect(t.state.rendered).toBe(true);
  expect(t.state.files?.file).toBeUndefined();
});

/* What a Back does, as the recorder names it. `backOutcome` decides from the
 * same inputs `leaveEditor` does, so the name is the decision itself. */

function shownEditor(sha?: string): NavigationState {
  return land(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state,
    'docs/a.md', 'aaa', sha);
}
const BACK = { kind: 'back' } as const;

test('Back on a clean editor leaves, and on an edited whole file saves first', () => {
  const s = shownEditor();
  expect(backOutcome(s, BACK, clean)).toBe('leave');
  expect(backOutcome(s, BACK, edited('aaab'))).toBe('save-then-leave');
});

test('Back decides from the immediate report, never from the throttled dirty flag', () => {
  const s = shownEditor();
  expect(s.editor?.dirty).toBeUndefined();
  expect(backOutcome(s, BACK, edited('aaab'))).toBe('save-then-leave');
  const flagged: NavigationState = { ...s, editor: { ...s.editor!, dirty: true } };
  expect(backOutcome(flagged, BACK, clean)).toBe('leave');
});

test('Back with an edit that cannot be saved leaves and keeps the draft', () => {
  const s = shownEditor();
  expect(backOutcome(s, BACK, { dirty: true, text: 'aaab', save: null })).toBe('leave');
  const loading = editorWindow(showRendered(openFile(listing(), M, 'docs/a.md', { kind: 'listing', folder: 'docs' }, { screen: 'screen1' }).state, false).state,
    win('docs/a.md', 'aa', 0, 9)).state;
  expect(backOutcome(loading, BACK, { dirty: true, text: 'xaa', save: null })).toBe('leave');
});

test('Back again while the save runs is ignored, and with the conflict sheet open names the conflict', () => {
  const saving = fileBack(shownEditor('h0'), edited('aaab')).state;
  expect(backOutcome(saving, BACK, edited('aaab'))).toBe('ignored-saving');
  const conflict = fileWrite(saving, { kind: 'file-write', modelId: M, path: 'docs/a.md', uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk' }).state;
  expect(backOutcome(conflict, BACK, edited('aaab'))).toBe('conflict');
});

test('the other guards of a leave are named guarded', () => {
  const s = shownEditor();
  // A shown editor that gave no report.
  expect(backOutcome(s, BACK)).toBe('guarded');
  // A leave that stays on the file with nothing it can save.
  expect(backOutcome(s, { kind: 'stay' }, clean)).toBe('guarded');
});

test('Back on a screen with no editor leaves', () => {
  expect(backOutcome(listing(), BACK)).toBe('leave');
  expect(backOutcome(initialNavigation, BACK)).toBe('leave');
});
