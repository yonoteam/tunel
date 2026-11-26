// @vitest-environment jsdom
//
// Exercise file reads through real disk, resident, control plane, tunnel
// and app. Separate view, model and reader tests cannot catch server defects
// in those connections. Assert displayed text against written bytes while
// driving conversation, folder, row and path controls.
// Keep this file separate for vitest concurrency.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync, symlinkSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { loadExplorerLocation } from '../../src/store.js';
import { editorIn } from '../../src/views/editor-screen.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));


/** The fixture contains short and longer lines to check complete reader content, character for character. */
const NOTES = [
  'the quick brown fox',
  'jumps over the lazy dog',
  'and keeps going for a while so the window has something to carry',
].join('\n') + '\n';

const DEEP = 'this file is one folder down\n';

/** The binary fixture uses a PNG header, NUL and invalid UTF-8 under a `.txt` name to distinguish
 * content detection from extension guessing. Keep exactly 2048 bytes so the
 * refusal's displayed size can be checked. */
function notTextBytes(): Buffer {
  const b = Buffer.alloc(2048, 0xfe);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00]).copy(b, 0);
  return b;
}

/** Seed before resident launch, which adds its mandate in the same directory.
 * Assert selected listing entries rather than an exhaustive fixture-only list. */
function writeFixtures(stack: Stack, resident: string): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(path.join(dir, 'src'), { recursive: true });
  writeFileSync(path.join(dir, 'notes.md'), NOTES);
  writeFileSync(path.join(dir, 'src', 'deep.txt'), DEEP);
  return dir;
}


/** Open files through the real session header. The control exists only when
 * `onOpenFiles` is wired, so this catches a missing app-to-view handler that
 * a direct view test would supply by hand. */
async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

/** Focus before typing because focused input protects a partial path from
 * heartbeat redraws. Submit with the same input and Return events as the UI. */
function typePath(phone: Phone, text: string): void {
  const input = phone.$('[data-files-path]') as HTMLInputElement | null;
  if (!input) throw new Error(`no path field on screen; it reads: ${phone.screen().slice(0, 400)}`);
  input.focus();
  input.value = text;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
}

const listedNames = (phone: Phone): string[] =>
  phone.all('[data-entry]').map((r) => r.getAttribute('data-entry')!);

/** Exclude reader line numbers when comparing displayed content to file bytes. */
const readerLines = (phone: Phone): string[] =>
  phone.all('[data-reader-text] .lt').map((l) => l.textContent ?? '');


runIf('the folder in a conversation opens on that resident\'s own directory', async () => {
  await story('files-open', async (stack) => {
    writeFixtures(stack, 'alpha');
    // Place another resident directory under `browse_root` to detect an
    // explorer incorrectly rooted there instead of at this resident's directory.
    mkdirSync(path.join(stack.dir, 'work', 'somebody-else'), { recursive: true });
    writeFileSync(path.join(stack.dir, 'work', 'somebody-else', 'not-for-alpha.txt'), 'nope\n');

    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await phone.until('the resident\'s own files are listed',
      () => phone.$('[data-entry="notes.md"]'), 15000);

    expect(phone.screen()).toContain('notes.md');
    expect(listedNames(phone)).toContain('src');
    expect(listedNames(phone)).toContain('agents');

    // Exclude sibling residents to verify the session directory boundary.
    expect(phone.screen()).not.toContain('not-for-alpha.txt');
    expect(phone.screen()).not.toContain('somebody-else');

    // Offer no Up route above the session root.
    expect(phone.$('[data-files-up]')).toBeNull();
    expect(phone.screen()).toContain('109 B');
  });
}, 90000);

runIf('a folder opens when it is tapped, and the way back up comes back', async () => {
  await story('files-descend', async (stack) => {
    writeFixtures(stack, 'beta');
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="src"]'), 15000);

    phone.tap('[data-entry="src"] .rowhit');
    await phone.until('the folder below is listed', () => phone.$('[data-entry="deep.txt"]'), 10000);
    expect(phone.screen()).toContain('deep.txt');
    expect(phone.$('[data-entry="notes.md"]')).toBeNull();
    // Require the displayed location to change along with listing contents.
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('src');

    phone.tap('[data-files-up]');
    await phone.until('the root is listed again', () => phone.$('[data-entry="notes.md"]'), 10000);
    expect(phone.$('[data-entry="deep.txt"]')).toBeNull();
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('');
  });
}, 90000);

runIf('a file that is tapped opens on its rendered view, and its editor holds the bytes that are on the disk', async () => {
  await story('files-read', async (stack) => {
    writeFixtures(stack, 'gamma');
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);

    phone.tap('[data-entry="notes.md"] .rowhit');
    // Markdown opens on its rendered view, with the App switch on.
    await phone.until('the file is drawn', () => phone.$('[data-file-rendered]'), 10000);
    expect(phone.$('[data-file-rendered]')!.textContent).toContain('jumps over the lazy dog');
    expect((phone.$('[data-file-switch]') as HTMLInputElement).checked).toBe(true);
    // Require the header to identify the file whose content is displayed.
    expect(phone.$('[data-file-title]')?.textContent).toBe('notes.md');

    phone.tap('[data-file-switch]');
    await phone.until('the file is in the editor', () => editorIn(phone.root, modelId, 'notes.md'), 10000);
    // Compare the whole text, rather than accepting a substring or line count.
    expect(editorIn(phone.root, modelId, 'notes.md')!.text()).toBe(NOTES);
    expect(phone.$('[data-files-error]')).toBeNull();
  });
}, 90000);

runIf('a typed path naming a file opens it in the editor, with nothing refused on the way', async () => {
  await story('files-typed-path', async (stack) => {
    writeFixtures(stack, 'delta');
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);

    // Resolve typed paths in one request. Listing first then correcting on
    // error exposed a spurious refusal during ordinary file navigation.
    typePath(phone, 'src/deep.txt');
    await phone.until('the file is open', () => editorIn(phone.root, modelId, 'src/deep.txt'), 10000);

    expect(editorIn(phone.root, modelId, 'src/deep.txt')!.text()).toBe('this file is one folder down\n');
    expect(phone.$('[data-file-title]')?.textContent).toBe('deep.txt');
    // Reject an intermediate listing error even if the reader later opens correctly.
    expect(phone.$('[data-files-error]')).toBeNull();
    expect(phone.screen()).not.toContain('nothing at that path');
  });
}, 90000);

runIf('a path that leaves the session\'s directory is refused, and the folder stays put', async () => {
  await story('files-outside', async (stack) => {
    const dir = writeFixtures(stack, 'epsilon');
    // Use a symlink inside the session pointing outside it, without `..` or
    // an absolute input path. Only server-side resolution can establish
    // containment for this otherwise ordinary-looking name.
    const secret = path.join(stack.dir, 'outside-the-session.txt');
    writeFileSync(secret, 'this is not the resident\'s to show\n');
    symlinkSync(secret, path.join(dir, 'shortcut.txt'));

    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);
    const before = listedNames(phone);

    // Observed here: the server omits links resolving outside the root.
    // An earlier version failed by expecting a listed row that refused on tap.
    expect(before).not.toContain('shortcut.txt');
    // Type the omitted name to exercise the explicit path boundary.
    typePath(phone, 'shortcut.txt');
    await phone.until('the server refuses it', () => phone.$('[data-files-error]'), 10000);

    // Preserve the server refusal detail on screen.
    expect(phone.screen()).toContain('that path is not inside this session\'s directory');
    expect(phone.screen()).not.toContain('this is not the resident\'s to show');
    // Retain the previous listing under the error instead of replacing it
    // with a reader or another screen.
    expect(phone.$('[data-reader-text]')).toBeNull();
    expect(listedNames(phone)).toEqual(before);
    expect(phone.screen()).toContain('notes.md');
  });
}, 90000);

runIf('leaving the files and coming back lands where the operator left', async () => {
  await story('files-return', async (stack) => {
    writeFixtures(stack, 'zeta');
    const modelId = await stack.startResident('zeta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="src"]'), 15000);

    phone.tap('[data-entry="src"] .rowhit');
    await phone.until('the folder below is listed', () => phone.$('[data-entry="deep.txt"]'), 10000);

    phone.tap('[data-files-back]');
    await phone.until('the conversation is back', () => phone.$('[data-chat]'), 10000);
    expect(phone.$('[data-files-shell]')).toBeNull();

    // Wait for asynchronous location storage, which occurs on the answer
    // rather than the tap, before reopening. Otherwise an IndexedDB race
    // could be mistaken for incorrect location restoration. Store tests
    // separately check persistence across reload.
    await until('the location is written down',
      async () => (await loadExplorerLocation(modelId)) === 'src', 10000);

    phone.tap(`[data-open-files="${modelId}"]`);
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]'), 10000);
    await phone.until('it opened on the folder that was left',
      () => phone.$('[data-entry="deep.txt"]'), 10000);

    // Restore the saved subdirectory rather than the initial root.
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('src');
    expect(phone.$('[data-entry="notes.md"]')).toBeNull();
  });
}, 90000);

runIf('a file that is not text says so, by what is in it and not by its name', async () => {
  await story('files-not-text', async (stack) => {
    const dir = writeFixtures(stack, 'eta');
    // Use a misleading extension to test content-based classification.
    writeFileSync(path.join(dir, 'looks-like-text.txt'), notTextBytes());

    const modelId = await stack.startResident('eta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="looks-like-text.txt"]'), 15000);

    // The editor takes no file that is not text: it opens in the reader.
    phone.tap('[data-entry="looks-like-text.txt"] .rowhit');
    await phone.until('the reader answers for it', () => phone.$('[data-reader-refused]'), 10000);

    expect(phone.screen()).toContain('Not a text file.');
    expect(phone.$('[data-reader-refused]')?.getAttribute('data-reader-refused')).toBe('not_text');
    // Display the size to distinguish unreadable binary content from an empty file.
    expect(phone.screen()).toContain('2.0 KB');
    expect(phone.$('[data-reader-text]')).toBeNull();
    // Read a neighboring text file to exclude a generally broken reader.
    // Back from it says where it goes: the folder it was opened from.
    expect(phone.$('[data-files-back]')?.textContent).toBe('Files');
    phone.tap('[data-files-back]');
    await phone.until('the folder is back', () => phone.$('[data-entry="notes.md"]'), 10000);
    phone.tap('[data-entry="notes.md"] .rowhit');
    await phone.until('the text file opens', () => phone.$('[data-file-rendered]'), 10000);
    expect(phone.$('[data-file-rendered]')!.textContent).toContain('the quick brown fox');
  });
}, 90000);
