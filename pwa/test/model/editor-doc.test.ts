import { expect, test } from 'vitest';
import {
  initialNavigation, openFiles, fileListing, openFileInEditor, editorWindow, editorHashed, editorDirty,
  leaveEditor, fileWrite, resolveConflict, editorReadUnanswered, editorRetry,
  type EditedReport, type FileWindowEvent,
} from '../../src/model/navigation.js';
import {
  TOO_LARGE_TO_EDIT_SHA256, draftKey, editorReadOnly, utf8Bytes,
} from '../../src/model/editor-doc.js';
import { EDIT_MAX_BYTES } from '../../src/model/editor-limits.js';
import type { PreparedSave } from '../../src/model/editor-save.js';
import type { Effect, NavigationState, Transition } from '../../src/model/types.js';

const M = 'm1';
const P = 'src/notes.md';
const KEY = draftKey(M, P);
const ENTRY = { name: 'notes.md', kind: 'file', size: 12, modified: 1 };

function win(offset: number, text: string, total: number, extra: Partial<FileWindowEvent> = {}): FileWindowEvent {
  return { kind: 'file-window', modelId: M, path: P, total, offset, length: utf8Bytes(text), text, ...extra };
}

/** A listing of `src` with the file opened from it. */
function listed(): NavigationState {
  const opened = openFiles(initialNavigation, M, 'src').state;
  return fileListing(opened, {
    kind: 'file-listing', modelId: M, path: 'src', entries: [ENTRY],
  }).state;
}

function open(s: NavigationState = listed()): Transition<NavigationState> {
  return openFileInEditor(s, M, P, { kind: 'listing', folder: 'src' });
}

/** Opened, every window landed, hashed as `sha`. */
function loaded(text: string, sha: string, s?: NavigationState): Transition<NavigationState> {
  const t = editorWindow(open(s).state, win(0, text, utf8Bytes(text)));
  return editorHashed(t.state, M, P, sha);
}

function save(text: string, parts: string[] = [text], id = 'up1'): PreparedSave {
  return { text, textSha256: `sha(${text})`, uploadId: id, parts };
}

const edited = (text: string, s: PreparedSave | null = save(text)): EditedReport => ({ dirty: true, text, save: s });

const writes = (effects: readonly Effect[]) => effects.filter((e) => e.kind === 'send-write-part');
const reads = (effects: readonly Effect[]) => effects.filter((e) => e.kind === 'send-read');

test('opening a file asks for its first window and remembers it as the last file', () => {
  const t = open();
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 0 }]);
  expect(t.state.editor).toMatchObject({ modelId: M, path: P, loaded: '', complete: false });
  expect(t.state.lastFile).toEqual({ [M]: P });
});

test('windows join in order and the next offset is asked until the file is whole', () => {
  // Two-byte and four-byte characters: offsets count bytes, not string indices.
  const a = 'é\r';
  const b = '\n😀 end';
  const total = utf8Bytes(a + b);
  const one = editorWindow(open().state, win(0, a, total));
  expect(one.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: utf8Bytes(a) }]);
  expect(one.state.editor?.complete).toBe(false);
  const two = editorWindow(one.state, win(utf8Bytes(a), b, total));
  expect(two.effects).toEqual([]);
  expect(two.state.editor).toMatchObject({ loaded: a + b, complete: true, total });
});

test('a window that does not abut what is loaded is dropped', () => {
  const one = editorWindow(open().state, win(0, 'abc', 10));
  const stale = editorWindow(one.state, win(7, 'xyz', 10));
  expect(stale.state).toBe(one.state);
  expect(stale.effects).toEqual([]);
});

test('a first window over the ceiling opens the reader with the too-large line, and the ceiling itself is taken', () => {
  const big = editorWindow(open().state, win(0, 'head', EDIT_MAX_BYTES + 1));
  expect(big.state.editor).toBeUndefined();
  expect(big.state.files?.file).toMatchObject({ path: P, total: EDIT_MAX_BYTES + 1, tooLargeToEdit: true });
  expect(big.state.files?.entries).toEqual([ENTRY]);

  const exact = editorWindow(open().state, win(0, 'head', EDIT_MAX_BYTES));
  expect(exact.state.editor?.loaded).toBe('head');
  expect(exact.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 4 }]);
});

test('a later window refused as not text makes the file read-only, and leaving with an edit writes nothing', () => {
  const one = editorWindow(open().state, win(0, 'text then ', 100));
  const stuck = editorWindow(one.state, win(10, '', 100, { length: 0, refused: 'not_text' }));
  expect(stuck.state.editor?.stuck).toBe('not_text');
  expect(editorReadOnly(stuck.state.editor!)).toBe(true);
  const left = leaveEditor(stuck.state, { kind: 'back' }, edited('TEXT then '));
  expect(writes(left.effects)).toEqual([]);
  expect(left.state.drafts[KEY]).toEqual({ kind: 'partial', text: 'TEXT then ', loadedText: 'text then ' });
  expect(left.state.editor).toBeUndefined();
});

test('an edit made while loading is kept and comes back on reopening, with the rest of the file after it', () => {
  const one = editorWindow(open().state, win(0, 'first ', 12));
  const left = leaveEditor(one.state, { kind: 'back' }, edited('FIRST ', null));
  expect(writes(left.effects)).toEqual([]);
  expect(left.state.drafts[KEY]).toEqual({ kind: 'partial', text: 'FIRST ', loadedText: 'first ' });

  const again = editorWindow(open(left.state).state, win(0, 'first ', 12));
  const whole = editorWindow(again.state, win(6, 'second', 12));
  const hashed = editorHashed(whole.state, M, P, 'disk');
  expect(hashed.effects).toEqual([{ kind: 'restore-editor-text', modelId: M, path: P, text: 'FIRST second' }]);
  expect(hashed.state.editor?.failed).toBeUndefined();
});

test('reopening a file whose same later window refuses again restores the partial draft read-only', () => {
  const one = editorWindow(open().state, win(0, 'abc', 9));
  const stuck = editorWindow(one.state, win(3, '', 9, { length: 0, refused: 'not_text' }));
  const left = leaveEditor(stuck.state, { kind: 'back' }, edited('ABC'));

  const again = editorWindow(open(left.state).state, win(0, 'abc', 9));
  const stuckAgain = editorWindow(again.state, win(3, '', 9, { length: 0, refused: 'not_text' }));
  expect(stuckAgain.effects).toEqual([{ kind: 'restore-editor-text', modelId: M, path: P, text: 'ABC' }]);
  expect(editorReadOnly(stuckAgain.state.editor!)).toBe(true);
  const leftAgain = leaveEditor(stuckAgain.state, { kind: 'back' }, edited('ABC'));
  expect(writes(leftAgain.effects)).toEqual([]);
});

test('an unanswered window pauses loading and a retry asks for the same offset', () => {
  const one = editorWindow(open().state, win(0, 'abc', 9));
  const quiet = editorReadUnanswered(one.state, M, P);
  expect(quiet.state.editor?.unanswered).toBe(true);
  expect(editorRetry(quiet.state).effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 3 }]);
});

test('hashing records the base, and the screen copy of dirty is set and cleared', () => {
  const t = loaded('body', 'h0');
  expect(t.state.editor?.baseSha256).toBe('h0');
  const dirty = editorDirty(t.state, true);
  expect(dirty.state.editor?.dirty).toBe(true);
  expect(editorDirty(dirty.state, true).state).toBe(dirty.state);
  expect(editorDirty(dirty.state, false).state.editor?.dirty).toBeUndefined();
});

test('leaving without an edit writes nothing and goes at once', () => {
  const t = loaded('body', 'h0');
  const left = leaveEditor(t.state, { kind: 'back' }, { dirty: false, text: 'body', save: null });
  expect(writes(left.effects)).toEqual([]);
  expect(left.state.editor).toBeUndefined();
  // Nothing is kept either: there was nothing to keep.
  expect(left.state.drafts).toEqual({});
});

test('an edit made just before leaving is saved even though the screen copy of dirty is unset', () => {
  const t = loaded('body', 'h0');
  expect(t.state.editor?.dirty).toBeUndefined();
  const left = leaveEditor(t.state, { kind: 'back' }, edited('body!'));
  expect(writes(left.effects)).toEqual([{
    kind: 'send-write-part', modelId: M, path: P, uploadId: 'up1', part: 0, parts: 1, baseSha256: 'h0', text: 'body!',
  }]);
  expect(left.state.editor?.saving?.leaveTo).toEqual({ kind: 'back' });
});

test('while a save is in flight the editor is read-only and another leave does nothing', () => {
  const t = loaded('body', 'h0');
  const saving = leaveEditor(t.state, { kind: 'back' }, edited('body!'));
  expect(editorReadOnly(saving.state.editor!)).toBe(true);
  expect(leaveEditor(saving.state, { kind: 'chat' }, edited('body!?')).state).toBe(saving.state);
});

test('parts go one after another, and saved lands the text, drops the draft and carries out the held leave', () => {
  const t = loaded('ab', 'h0');
  const withDraft = { ...t.state, drafts: { [KEY]: { kind: 'partial' as const, text: 'x', loadedText: '' } } };
  const s3 = save('abcdef', ['ab', 'cd', 'ef']);
  const p0 = leaveEditor(withDraft, { kind: 'back' }, edited('abcdef', s3));
  const ans = (part: number, outcome: 'received' | 'saved', ns: NavigationState) => fileWrite(ns, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part, outcome,
  });
  const p1 = ans(0, 'received', p0.state);
  expect(writes(p1.effects)).toMatchObject([{ part: 1, parts: 3, text: 'cd', baseSha256: 'h0' }]);
  const p2 = ans(1, 'received', p1.state);
  expect(writes(p2.effects)).toMatchObject([{ part: 2, text: 'ef' }]);
  // An answer for a part already passed changes nothing.
  expect(ans(0, 'received', p2.state).state).toBe(p2.state);
  const done = ans(2, 'saved', p2.state);
  expect(done.state.editor).toBeUndefined();
  expect(done.state.drafts[KEY]).toBeUndefined();
  expect(done.state.files?.path).toBe('src');
});

test('saved on a leave that keeps the file shows the saved text as the new base', () => {
  const t = loaded('ab', 'h0');
  const s1 = save('abc');
  const p0 = leaveEditor(t.state, { kind: 'rendered' }, edited('abc', s1));
  const done = fileWrite({ ...p0.state, editor: { ...p0.state.editor!, dirty: true } }, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'saved',
  });
  expect(done.state.rendered).toBe(true);
  expect(done.state.editor).toMatchObject({ loaded: 'abc', baseSha256: 'sha(abc)', complete: true, total: 3 });
  expect(done.state.editor?.dirty).toBeUndefined();
  expect(done.state.editor?.saving).toBeUndefined();
});

test('a torn read answered changed shows the conflict and writes nothing more', () => {
  // The first window is from one version of the file, the second from a
  // version a resident wrote while the phone was loading.
  const one = editorWindow(open().state, win(0, 'old-', 8));
  const two = editorWindow(one.state, win(4, 'NEW!', 8));
  const hashed = editorHashed(two.state, M, P, 'sha(old-NEW!)');
  const p0 = leaveEditor(hashed.state, { kind: 'back' }, edited('old-NEW!?'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk-sha',
  });
  expect(changed.effects).toEqual([]);
  expect(changed.state.editor?.conflict).toMatchObject({ diskSha256: 'disk-sha', leaveTo: { kind: 'back' } });
  expect(changed.state.editor?.conflict?.diskTooLarge).toBeUndefined();
  expect(editorReadOnly(changed.state.editor!)).toBe(true);
  // The leave is held: the file is still open under the sheet.
  expect(changed.state.editor?.path).toBe(P);
});

test('a refused save keeps a whole draft, marks it failed, and still leaves', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const refused = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'refused', reason: 'busy',
  });
  expect(refused.state.drafts[KEY]).toEqual({ kind: 'whole', text: 'abc', baseSha256: 'h0', textSha256: 'sha(abc)' });
  expect(refused.state.editor).toBeUndefined();
});

test('a part left unanswered in the middle of a save keeps a whole draft and leaves', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'chat' }, edited('abcd', save('abcd', ['ab', 'cd'])));
  const p1 = fileWrite(p0.state, { kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'received' });
  const dropped = fileWrite(p1.state, { kind: 'write-unanswered', modelId: M, path: P, uploadId: 'up1', part: 1 });
  expect(writes(dropped.effects)).toEqual([]);
  expect(dropped.state.drafts[KEY]).toMatchObject({ kind: 'whole', text: 'abcd', baseSha256: 'h0' });
  expect(dropped.state.editor).toBeUndefined();
  expect(dropped.state.openModel).toBe(M);
});

test('a failed save shown again restores the draft and says it was not saved', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const failed = fileWrite(p0.state, { kind: 'write-unanswered', modelId: M, path: P, uploadId: 'up1', part: 0 });
  const again = loaded('ab', 'h0', failed.state);
  expect(again.effects).toEqual([{ kind: 'restore-editor-text', modelId: M, path: P, text: 'abc' }]);
  expect(again.state.editor?.failed).toBe(true);
});

test('a whole draft whose own hash is on disk was saved after all, and is dropped without a conflict', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const lost = fileWrite(p0.state, { kind: 'write-unanswered', modelId: M, path: P, uploadId: 'up1', part: 0 });
  const again = loaded('abc', 'sha(abc)', lost.state);
  expect(again.effects).toEqual([]);
  expect(again.state.drafts[KEY]).toBeUndefined();
  expect(again.state.editor?.failed).toBeUndefined();
  expect(again.state.editor?.conflict).toBeUndefined();
});

test('a whole draft made against an older version is restored, and its save names that version', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const lost = fileWrite(p0.state, { kind: 'write-unanswered', modelId: M, path: P, uploadId: 'up1', part: 0 });
  const again = loaded('zz', 'h1', lost.state);
  expect(again.effects).toEqual([{ kind: 'restore-editor-text', modelId: M, path: P, text: 'abc' }]);
  const left = leaveEditor(again.state, { kind: 'back' }, edited('abc', save('abc', ['abc'], 'up2')));
  // The server sees the older base, answers changed, and the sheet opens.
  expect(writes(left.effects)).toMatchObject([{ baseSha256: 'h0' }]);
});

test('Save my version sends the version prepared against the disk', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk',
  });
  const mine = resolveConflict(changed.state, 'mine', save('abc', ['abc'], 'up2'));
  expect(writes(mine.effects)).toEqual([{
    kind: 'send-write-part', modelId: M, path: P, uploadId: 'up2', part: 0, parts: 1, baseSha256: 'disk', text: 'abc',
  }]);
  expect(mine.state.editor?.conflict).toBeUndefined();
  const done = fileWrite(mine.state, { kind: 'file-write', modelId: M, path: P, uploadId: 'up2', part: 0, outcome: 'saved' });
  expect(done.state.editor).toBeUndefined();
});

test('Use the version on disk drops the edit and its draft and carries out the leave', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk',
  });
  // A draft kept from an earlier failed save of the same file goes too.
  const kept = { ...changed.state, drafts: { [KEY]: { kind: 'whole' as const, text: 'abc', baseSha256: 'h0', textSha256: 'sha(abc)' } } };
  const disk = resolveConflict(kept, 'disk');
  expect(writes(disk.effects)).toEqual([]);
  expect(reads(disk.effects)).toEqual([]);
  expect(disk.state.editor).toBeUndefined();
  expect(disk.state.drafts[KEY]).toBeUndefined();
});

test('Use the version on disk on a switch to the rendered view reads the file afresh', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'rendered' }, edited('abc'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk',
  });
  const disk = resolveConflict(changed.state, 'disk');
  expect(disk.state.rendered).toBe(true);
  expect(disk.state.editor).toMatchObject({ loaded: '', complete: false });
  expect(disk.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 0 }]);
});

test('Compare reads the version on disk into the sheet', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: 'disk',
  });
  const cmp = resolveConflict(changed.state, 'compare');
  expect(cmp.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 0 }]);
  const one = editorWindow(cmp.state, win(0, 'disk ', 9));
  expect(one.effects).toEqual([{ kind: 'send-read', modelId: M, path: P, offset: 5 }]);
  const two = editorWindow(one.state, win(5, 'text', 9));
  expect(two.state.editor?.conflict?.diskText).toBe('disk text');
  // What was loaded and the held save are untouched.
  expect(two.state.editor?.loaded).toBe('ab');
  expect(two.state.editor?.conflict?.save.text).toBe('abc');
});

test('a changed answer carrying the too-large marker is not treated as a hash', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const changed = fileWrite(p0.state, {
    kind: 'file-write', modelId: M, path: P, uploadId: 'up1', part: 0, outcome: 'changed', sha256: TOO_LARGE_TO_EDIT_SHA256,
  });
  expect(changed.state.editor?.conflict?.diskTooLarge).toBe(true);
  // A save against the marker would name a file that cannot exist.
  expect(resolveConflict(changed.state, 'mine', save('abc', ['abc'], 'up2')).state).toBe(changed.state);
});

test('an answer for another upload changes nothing', () => {
  const t = loaded('ab', 'h0');
  const p0 = leaveEditor(t.state, { kind: 'back' }, edited('abc'));
  const other = fileWrite(p0.state, { kind: 'file-write', modelId: M, path: P, uploadId: 'other', part: 0, outcome: 'saved' });
  expect(other.state).toBe(p0.state);
});

test('utf8Bytes counts bytes as the server does', () => {
  for (const s of ['', 'a', 'é', '€', '😀', 'a\r\nb', '\ud800x']) {
    expect(utf8Bytes(s)).toBe(new TextEncoder().encode(s).length);
  }
});
