// @vitest-environment jsdom
//
// The file explorer, driven end to end.
//
// Everything the explorer is made of landed as unit tests: a view called with
// hand-made arguments, a model transition called with a hand-made event, a
// Rust reader called with a hand-made root. None of it had read a byte off a
// real disk through a real `tunneld`, a real `tunel-cp` and a real resident,
// and this repository's own history says that is the gap defects ship
// through — two of the ones the operator found on the phone were in the
// *server*, where no view test can reach.
//
// So these stories write real files into a resident's own working directory
// and then look at them from the app, the way the operator does: open the
// conversation, tap the folder, tap a row, type a path. What is asserted is
// the text on the screen and the bytes that were written, never a `data-`
// attribute standing in for either.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync, symlinkSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { loadExplorerLocation } from '../../src/store.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * The files these stories read, written to a real disk before the resident
 * that owns them exists.
 * ------------------------------------------------------------------------- */

/** Every line of it is asserted, character for character, off the reader. Two
 *  short lines and one long enough to have somewhere to go wrong. */
const NOTES = [
  'the quick brown fox',
  'jumps over the lazy dog',
  'and keeps going for a while so the window has something to carry',
].join('\n') + '\n';

const DEEP = 'this file is one folder down\n';

/** Not text, and named as though it were: a real PNG header, a NUL, and a
 *  stretch of bytes that is not valid UTF-8, under a `.txt` name. The server
 *  decides by what is in the file; nothing in this fixture would stop a build
 *  that decided by extension from calling it text. 2048 bytes exactly, so the
 *  size the refusal reports is a number this story can name. */
function notTextBytes(): Buffer {
  const b = Buffer.alloc(2048, 0xfe);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00]).copy(b, 0);
  return b;
}

/** Writes the fixtures into the directory the resident is about to be launched
 *  in, and returns it. Called before `startResident`, so the files are there
 *  from the moment the session is — `startResident` creates the same directory
 *  and adds `agents/mandate.md` beside them, which is why no story here
 *  asserts on the *whole* of a listing.
 *
 *  `Stack.dir` is all this needs; `server.ts` is untouched. */
function writeFixtures(stack: Stack, resident: string): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(path.join(dir, 'src'), { recursive: true });
  writeFileSync(path.join(dir, 'notes.md'), NOTES);
  writeFileSync(path.join(dir, 'src', 'deep.txt'), DEEP);
  return dir;
}

/* ---------------------------------------------------------------------------
 * Driving the screen.
 * ------------------------------------------------------------------------- */

/** Opens a session and then its files, the way a thumb does: the row in the
 *  list, then the folder button in the conversation's own header.
 *
 *  The button is drawn only where `onOpenFiles` is wired (`renderSession`
 *  returns null without it), so `phone.tap` failing here is the app having no
 *  way into the explorer at all — which is precisely the silent state the
 *  wiring brief warned about, invisible to every unit test. */
async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

/** Types a path into the field and presses Return — focus first, because the
 *  field is focused when a person types into it and the view's own guard
 *  against a heartbeat overwriting a half-typed path is keyed on that. */
function typePath(phone: Phone, text: string): void {
  const input = phone.$('[data-files-path]') as HTMLInputElement | null;
  if (!input) throw new Error(`no path field on screen; it reads: ${phone.screen().slice(0, 400)}`);
  input.focus();
  input.value = text;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
}

/** The names the listing is showing, in the order the server sent them. */
const listedNames = (phone: Phone): string[] =>
  phone.all('[data-entry]').map((r) => r.getAttribute('data-entry')!);

/** The file's text as the operator reads it: one entry per line, with the line
 *  numbers left out — those are the reader's own furniture, not the file's
 *  bytes. */
const readerLines = (phone: Phone): string[] =>
  phone.all('[data-reader-text] .lt').map((l) => l.textContent ?? '');

/* ---------------------------------------------------------------------------
 * The stories.
 * ------------------------------------------------------------------------- */

runIf('the folder in a conversation opens on that resident\'s own directory', async () => {
  await story('files-open', async (stack) => {
    writeFixtures(stack, 'alpha');
    // A second directory under the browse root, holding a name that must never
    // appear: the explorer is rooted at one resident's working directory, and
    // a build rooted at `browse_root` instead would list this one and pass
    // every other assertion in this story.
    mkdirSync(path.join(stack.dir, 'work', 'somebody-else'), { recursive: true });
    writeFileSync(path.join(stack.dir, 'work', 'somebody-else', 'not-for-alpha.txt'), 'nope\n');

    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await phone.until('the resident\'s own files are listed',
      () => phone.$('[data-entry="notes.md"]'), 15000);

    // What the operator reads: the names, and the folder they are in.
    expect(phone.screen()).toContain('notes.md');
    expect(listedNames(phone)).toContain('src');
    expect(listedNames(phone)).toContain('agents');

    // Rooted at the session, not at the server's browse root.
    expect(phone.screen()).not.toContain('not-for-alpha.txt');
    expect(phone.screen()).not.toContain('somebody-else');

    // At the root of the tree there is deliberately nothing above, so no row
    // offers to go there.
    expect(phone.$('[data-files-up]')).toBeNull();
    // And a file the server statted says how big it is.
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
    // Down one: what is in `src`, and none of what was above it.
    expect(phone.screen()).toContain('deep.txt');
    expect(phone.$('[data-entry="notes.md"]')).toBeNull();
    // The field says where the screen is standing, which is how the operator
    // knows a tap moved them at all.
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('src');

    // And back up, by the row that appeared for it.
    phone.tap('[data-files-up]');
    await phone.until('the root is listed again', () => phone.$('[data-entry="notes.md"]'), 10000);
    expect(phone.$('[data-entry="deep.txt"]')).toBeNull();
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('');
  });
}, 90000);

runIf('a file that is tapped is read, and it is the bytes that are on the disk', async () => {
  await story('files-read', async (stack) => {
    writeFixtures(stack, 'gamma');
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);

    phone.tap('[data-entry="notes.md"] .rowhit');
    await phone.until('the file is open', () => phone.$('[data-reader-text]'), 10000);

    // The file, line for line, as it was written to the disk — not a substring
    // of it and not a count of lines.
    expect(readerLines(phone)).toEqual([
      'the quick brown fox',
      'jumps over the lazy dog',
      'and keeps going for a while so the window has something to carry',
    ]);
    // The reader numbers from the line the window starts on, which for the top
    // of a file is 1.
    expect(phone.$('[data-reader-line]')?.textContent).toBe('1');
    // And the header says which file is open, which is the whole of how the
    // operator tells one from its sibling.
    expect(phone.$('[data-files-title]')?.textContent).toBe('notes.md');
    expect(phone.$('[data-files-error]')).toBeNull();
  });
}, 90000);

runIf('a typed path naming a file lands in the reader, with nothing refused on the way', async () => {
  await story('files-typed-path', async (stack) => {
    writeFixtures(stack, 'delta');
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);

    // A path naming a file, typed from the root — the server resolves what it
    // names, and the phone never guesses from the text. One ask: an earlier
    // contract asked for a listing first and corrected itself on the error,
    // which put a refusal on screen for the most ordinary use of this field.
    typePath(phone, 'src/deep.txt');
    await phone.until('the file is open', () => phone.$('[data-reader-text]'), 10000);

    expect(readerLines(phone)).toEqual(['this file is one folder down']);
    expect(phone.$('[data-files-title]')?.textContent).toBe('deep.txt');
    // Nothing was refused on the way to it. This is the assertion the fix is
    // about: a build that asked for a listing would have shown "there is
    // nothing at that path" before correcting itself, and the operator would
    // have read it.
    expect(phone.$('[data-files-error]')).toBeNull();
    expect(phone.screen()).not.toContain('nothing at that path');
  });
}, 90000);

runIf('a path that leaves the session\'s directory is refused, and the folder stays put', async () => {
  await story('files-outside', async (stack) => {
    const dir = writeFixtures(stack, 'epsilon');
    // Something real, and outside: a file in the stack's own directory, above
    // the browse root, reached by a link sitting innocently inside the
    // session. Nothing in the *text* of the path says it leaves — no `..`, no
    // leading slash — so a phone that decided containment for itself would
    // send this and draw whatever came back. The decision is the server's,
    // made after the link is resolved.
    const secret = path.join(stack.dir, 'outside-the-session.txt');
    writeFileSync(secret, 'this is not the resident\'s to show\n');
    symlinkSync(secret, path.join(dir, 'shortcut.txt'));

    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="notes.md"]'), 15000);
    const before = listedNames(phone);

    // The listing does not offer it at all: the server drops a link that
    // resolves out of the root, so no row exists that would refuse when it was
    // tapped. Measured here rather than assumed — the first version of this
    // story expected the row to be listed and reddened on it.
    expect(before).not.toContain('shortcut.txt');
    // Which is why the refusal has to be provoked by typing the name. An
    // operator who knows a file is there can ask for it whether or not the
    // folder offered it, and that ask is the one the boundary answers.
    typePath(phone, 'shortcut.txt');
    await phone.until('the server refuses it', () => phone.$('[data-files-error]'), 10000);

    // The server's own sentence, rendered as it stands.
    expect(phone.screen()).toContain('that path is not inside this session\'s directory');
    // Not a syllable of the file it points at.
    expect(phone.screen()).not.toContain('this is not the resident\'s to show');
    // The reader never opened, and the listing underneath is exactly the one
    // that was there before — a refusal is a sentence on top of where the
    // operator already was, not a screen that replaces it.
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

    // Out of the explorer entirely, back to the conversation.
    phone.tap('[data-files-back]');
    await phone.until('the conversation is back', () => phone.$('[data-chat]'), 10000);
    expect(phone.$('[data-files-shell]')).toBeNull();

    // The location is written down asynchronously, on the answer rather than
    // on the tap. Waited for rather than assumed, so that what this story
    // fails on is the app opening in the wrong place — not a race between an
    // IndexedDB transaction and a thumb. Whether the write survives a reload
    // is the store's own test; what is measured here is that the app asks for
    // it and uses the answer.
    await until('the location is written down',
      async () => (await loadExplorerLocation(modelId)) === 'src', 10000);

    phone.tap(`[data-open-files="${modelId}"]`);
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]'), 10000);
    await phone.until('it opened on the folder that was left',
      () => phone.$('[data-entry="deep.txt"]'), 10000);

    // Where they were, not the root they started from.
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('src');
    expect(phone.$('[data-entry="notes.md"]')).toBeNull();
  });
}, 90000);

runIf('a file that is not text says so, by what is in it and not by its name', async () => {
  await story('files-not-text', async (stack) => {
    const dir = writeFixtures(stack, 'eta');
    // A `.txt` that is not text. The claim the name makes is the thing the
    // server has to ignore.
    writeFileSync(path.join(dir, 'looks-like-text.txt'), notTextBytes());

    const modelId = await stack.startResident('eta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="looks-like-text.txt"]'), 15000);

    phone.tap('[data-entry="looks-like-text.txt"] .rowhit');
    await phone.until('the reader answers for it', () => phone.$('[data-reader-refused]'), 10000);

    expect(phone.screen()).toContain('Not a text file.');
    expect(phone.$('[data-reader-refused]')?.getAttribute('data-reader-refused')).toBe('not_text');
    // The size is the only fact about the file left, and it is worth saying:
    // it tells a real 2 KB file from an empty one nothing could read.
    expect(phone.screen()).toContain('2.0 KB');
    // Not a byte of it on the screen, and no window of text at all.
    expect(phone.$('[data-reader-text]')).toBeNull();
    // The text file beside it is still readable, so this is a statement about
    // this file rather than a reader that has stopped working.
    phone.tap('[data-files-back]');
    await phone.until('the folder is back', () => phone.$('[data-entry="notes.md"]'), 10000);
    phone.tap('[data-entry="notes.md"] .rowhit');
    await phone.until('the text file opens', () => phone.$('[data-reader-text]'), 10000);
    expect(readerLines(phone)[0]).toBe('the quick brown fox');
  });
}, 90000);
