// @vitest-environment jsdom
//
// The reader as a span, driven end to end.
//
// The reader stopped being one window with a rail to drag and became a span
// that grows as the operator scrolls, with the rail kept for files too long to
// reach the end of by scrolling. All of that landed as unit tests: a view
// called with hand-made windows, a span transition called with a hand-made
// answer, a Rust `window()` called with a hand-made root. Nothing in it had
// asked a real `tunel-cp` for a second window of a real file over a real Noise
// session — and this repository has shipped four controls that were present,
// wired and inert while every unit test passed.
//
// So these stories write a real file into a resident's own working directory,
// open it from the app the way a thumb does, and scroll. What is asserted is
// the text on the screen: the last line of a file that took several windows to
// reach, and the text that stays put when the server refuses what comes after
// it.
//
// Two things this file does differently from a unit test, both forced:
//
// **No offset is ever named.** The server cuts a window by *serialized* fit, so
// where one ends is a property of how the bytes escape into JSON. Selecting
// `[data-reader-window="24576"]` matches nothing on a newline-heavy file — on
// the fixed reader exactly as much as on the broken one — so what is counted
// here is windows, and what is read is lines.
//
// **The geometry is stated.** jsdom lays nothing out and reports zero for every
// measurement, and the reader has a deliberate guard that asks for nothing
// while it has no height. So the scroller is given a height, a document and a
// position before a scroll is dispatched, exactly as the reader's own unit
// tests do. What that leaves out — momentum, a real scroll height, the
// correction a prepend makes — belongs to the device layer.
//
// Its own file rather than more of `stories-files.test.ts`, because vitest runs
// files in parallel, so `openTheFiles` and `giveGeometry` are copied here
// deliberately. Importing them from a test file would run that file's stories
// a second time.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * The files these stories read.
 * ------------------------------------------------------------------------- */

/** A file of numbered lines, every one of them different, so that reaching the
 *  end of it is a thing this story can see rather than infer from a count.
 *
 *  Deliberately larger than one window and far smaller than `RAIL_ABOVE_BYTES`:
 *  it is exactly the file the round exists for — too long for one window, too
 *  short to be worth a rail. 3000 lines of eighteen bytes is 54,000. */
const LINE_COUNT = 3000;
const line = (n: number): string => `line ${String(n).padStart(4, '0')} of text`;
const NUMBERED = Array.from({ length: LINE_COUNT }, (_, i) => line(i + 1)).join('\n') + '\n';

/** Text first and then bytes that are not text at all.
 *
 *  The head has to be longer than one window's whole read — the server reads
 *  `WINDOW_TARGET_BYTES + 3` at a time and refuses the lot if any of it is not
 *  UTF-8 — or the *first* window is the refused one and this story would be
 *  about a file that cannot be opened, which `stories-files.test.ts` already
 *  covers. 25,000 bytes of text clears that, so the first window is ordinary
 *  and the second is the one the server will not serve.
 *
 *  0xff rather than NULs or spaces: both of those are perfectly good text as
 *  far as `from_utf8` is concerned, and a fixture made of them would never be
 *  refused at all. */
const TEXT_HEAD = 'text\n'.repeat(5000);
const mixedBytes = (): Buffer =>
  Buffer.concat([Buffer.from(TEXT_HEAD), Buffer.alloc(30000, 0xff)]);

/** Writes a file into the directory the resident is about to be launched in.
 *  Called before `startResident`, so the file is there from the moment the
 *  session is — `startResident` creates the same directory and adds
 *  `agents/mandate.md` beside it. */
function writeFixture(stack: Stack, resident: string, name: string, body: string | Buffer): void {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, name), body);
}

/* ---------------------------------------------------------------------------
 * Driving the screen.
 * ------------------------------------------------------------------------- */

/** Opens a session and then its files, the way a thumb does: the row in the
 *  list, then the folder button in the conversation's own header. Copied from
 *  `stories-files.test.ts`, which is where it belongs to. */
async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

/** jsdom reports zero for every measurement; these are the ones the reader
 *  reads, redefined per element. `writable` because one of them is written as
 *  well as read — a prepend corrects `scrollTop` in the frame it inserts, and a
 *  property redefined as a bare value throws where a real element assigns.
 *
 *  Copied from `test/views/files.test.ts` for the reason `story()` is copied. */
function giveGeometry(el: HTMLElement, m: Record<string, number>): void {
  for (const [k, v] of Object.entries(m)) {
    Object.defineProperty(el, k, { configurable: true, writable: true, value: v });
  }
}

/** The reader's scroller, laid out and standing in the middle of its own
 *  document — near neither end, so nothing is asked for until the story moves
 *  it. A reader with no height asks for nothing at all by design, so the
 *  height has to be stated before any of this means anything. */
function scrollerStandingStill(phone: Phone): HTMLElement {
  const sc = phone.$('[data-reader-scroll]');
  if (!sc) throw new Error(`no reader on screen; it reads: ${phone.screen().slice(0, 400)}`);
  giveGeometry(sc, { clientHeight: 600, scrollHeight: 3000, scrollTop: 1000 });
  return sc;
}

/** Moves the scroller to within a viewport of its own bottom and tells it so —
 *  a thumb dragging the text up, as far as a document that is not laid out can
 *  express one. */
function scrollToTheBottom(sc: HTMLElement): void {
  giveGeometry(sc, { scrollTop: 1900 });
  sc.dispatchEvent(new Event('scroll'));
}

/** The file's text as the operator reads it: one entry per line, with the line
 *  numbers left out — those are the reader's own furniture, not the file's
 *  bytes. */
const readerLines = (phone: Phone): string[] =>
  phone.all('[data-reader-text] .lt').map((l) => l.textContent ?? '');

/* ---------------------------------------------------------------------------
 * The stories.
 * ------------------------------------------------------------------------- */

runIf('a file of more than one window reaches its end with no rail to drag', async () => {
  await story('reader-span', async (stack) => {
    writeFixture(stack, 'alpha', 'long.md', NUMBERED);
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the file is listed', () => phone.$('[data-entry="long.md"]'), 15000);

    phone.tap('[data-entry="long.md"] .rowhit');
    await phone.until('the first window is drawn', () => phone.$('[data-reader-window]'), 15000);

    // The file it opened on: the first line of it, off the screen.
    expect(readerLines(phone)[0]).toBe(line(1));
    // Under the threshold, so there is nothing to drag. This is the complaint
    // the round exists for — a file this size used to get a rail and no other
    // way down — and it is also what makes the rest of this story mean
    // anything: with no rail on screen, the only thing that can produce a
    // second window is the scroll.
    expect(phone.$('[data-reader-rail]')).toBeNull();
    expect(phone.all('[data-reader-window]')).toHaveLength(1);
    expect(phone.screen()).not.toContain(line(LINE_COUNT));

    // Laid out, and standing in the middle of what it holds. A reader parked
    // away from both ends has not asked for anything, and is not about to: the
    // window it goes on to load has to be the scroll's doing and not merely
    // the next render's.
    const sc = scrollerStandingStill(phone);
    await testWindow(400, 'a reader standing still asks for nothing in this');
    expect(phone.all('[data-reader-window]')).toHaveLength(1);

    // The thumb. The ask is dispatched in the same turn the gesture is handled,
    // so the waiting line is on screen before this returns — that is this story
    // watching the reader ask, rather than inferring it from what arrives.
    scrollToTheBottom(sc);
    expect(phone.$('[data-reader-loading]')).not.toBeNull();
    await phone.until('a second window arrives',
      () => phone.all('[data-reader-window]').length >= 2, 15000);

    // And carrying on to the end of it, which is the whole claim: a thumb, and
    // no other control, reaches the last line of a file several windows long.
    // The scroll is re-dispatched while waiting because that is what a thumb
    // does; the reader's own in-flight guard means a second one during a load
    // asks for nothing.
    await phone.until('the last line of the file is on screen', () => {
      sc.dispatchEvent(new Event('scroll'));
      return phone.screen().includes(line(LINE_COUNT));
    }, 20000);

    // Still no rail once the whole file is held, and the top of it is still
    // there to scroll back to: 54 KB is well inside what the reader keeps.
    expect(phone.$('[data-reader-rail]')).toBeNull();
    expect(readerLines(phone)[0]).toBe(line(1));
    expect(phone.$('[data-files-error]')).toBeNull();
  });
}, 90000);

runIf('a window the server refuses leaves the text alone and is not asked for twice', async () => {
  await story('reader-refusal', async (stack) => {
    writeFixture(stack, 'beta', 'mixed.bin', mixedBytes());
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the file is listed', () => phone.$('[data-entry="mixed.bin"]'), 15000);

    phone.tap('[data-entry="mixed.bin"] .rowhit');
    await phone.until('the first window is drawn', () => phone.$('[data-reader-window]'), 15000);
    expect(readerLines(phone)[0]).toBe('text');

    // One scroll, and the ask is drawn in the same turn the gesture is
    // handled — so a waiting line on screen here is this story watching the
    // reader ask, not guessing that it did.
    const sc = scrollerStandingStill(phone);
    scrollToTheBottom(sc);
    expect(phone.$('[data-reader-loading]')).not.toBeNull();

    // The server will not serve what comes after the text, and the answer is a
    // refusal. The waiting line going away is that answer arriving: nothing
    // else clears it inside this story's lifetime.
    await phone.until('the server has answered',
      () => phone.$('[data-reader-loading]') === null, 15000);

    // A refusal at the edge of a span the operator is reading is an answer
    // about the *edge*, not about the file. The text they were reading is
    // still there and the refusal screen never took its place — replacing it
    // would take away what they had already been shown. What used to be
    // missing here is the operator's own sentence: the reader used to stop
    // advancing and say nothing at all about why.
    expect(phone.screen()).toContain('Either try to reload the file or the file is corrupted.');
    expect(readerLines(phone)[0]).toBe('text');
    expect(phone.all('[data-reader-window]')).toHaveLength(1);

    // And the edge is dead. Four more scrolls, and not one of them draws a
    // waiting line, because not one of them asks: a reader that kept asking
    // would put the same doomed offset on the wire on every scroll event for
    // as long as the file was open.
    for (let i = 0; i < 4; i++) sc.dispatchEvent(new Event('scroll'));
    expect(phone.$('[data-reader-loading]')).toBeNull();
    expect(phone.all('[data-reader-window]')).toHaveLength(1);
    expect(phone.screen()).toContain('Either try to reload the file or the file is corrupted.');
  });
}, 90000);
