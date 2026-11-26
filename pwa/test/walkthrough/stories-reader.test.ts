// @vitest-environment jsdom
//
// These stories read real files through `tunel-cp` over Noise, checking scroll-driven
// window loading and preservation of readable text after a later window is refused.
// Isolated view, span-transition and Rust `window()` tests do not exercise this
// integration. Four inert controls previously passed unit tests in this repository.
//
// Count windows and read lines instead of hard-coding offsets: window boundaries depend
// on serialized JSON size. A newline-heavy file need not produce a window at offset
// 24576.
//
// jsdom reports zero geometry, and the reader deliberately requests nothing at zero
// height. Supply height, scroll height and position before dispatching scroll. Momentum,
// actual scroll height and prepend correction require the device layer.
//
// Separate files let vitest run stories in parallel. Helpers are copied because importing
// a test file would run its stories twice.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { EDIT_MAX_BYTES } from '../../src/model/editor-limits.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));


/** The reader shows only files the editor will not take, larger than
 * `EDIT_MAX_BYTES`. Unique numbered lines identify the text by content. The
 * fixture's 240,000 eighteen-byte lines total 4,320,000 bytes. */
const LINE_COUNT = 240_000;
const line = (n: number): string => `line ${String(n).padStart(6, '0')} of te`;
const NUMBERED = Array.from({ length: LINE_COUNT }, (_, i) => line(i + 1)).join('\n') + '\n';

/** The text prefix is longer than `WINDOW_TARGET_BYTES + 3`, the server's read size, so
 * invalid UTF-8 causes refusal of a later window rather than preventing the file from
 * opening. A 25,000-byte prefix meets that constraint. Use `0xff`: NUL and space are
 * valid UTF-8 and would not trigger refusal. */
const TEXT_HEAD = 'text\n'.repeat(5000);
const mixedBytes = (): Buffer =>
  Buffer.concat([Buffer.from(TEXT_HEAD), Buffer.alloc(EDIT_MAX_BYTES, 0xff)]);

/** Write before launch so the fixture exists when the session starts. The helper
 * `startResident` reuses this directory and adds its mandate beside the file. */
function writeFixture(stack: Stack, resident: string, name: string, body: string | Buffer): void {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, name), body);
}


/** This helper follows the explorer flow in `stories-files.test.ts` without importing a
 * test file. */
async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}


/** Override jsdom's zero geometry per element. Keep properties writable: prepending
 * corrects `scrollTop` in the insertion frame, and a read-only override would throw on
 * that assignment. The view tests in `test/views/files.test.ts` use the same approach. */
function giveGeometry(el: HTMLElement, m: Record<string, number>): void {
  for (const [k, v] of Object.entries(m)) {
    Object.defineProperty(el, k, { configurable: true, writable: true, value: v });
  }
}

/** The reader has nonzero height and a position away from both ends. It must request
 * nothing until the story scrolls. */
function scrollerStandingStill(phone: Phone): HTMLElement {
  const sc = phone.$('[data-reader-scroll]');
  if (!sc) throw new Error(`no reader on screen; it reads: ${phone.screen().slice(0, 400)}`);
  giveGeometry(sc, { clientHeight: 600, scrollHeight: 3000, scrollTop: 1000 });
  return sc;
}

function scrollToTheBottom(sc: HTMLElement): void {
  giveGeometry(sc, { scrollTop: 1900 });
  sc.dispatchEvent(new Event('scroll'));
}

/** Read file text without the reader's generated line-number labels. */
const readerLines = (phone: Phone): string[] =>
  phone.all('[data-reader-text] .lt').map((l) => l.textContent ?? '');


runIf('a file too large to edit opens in the reader, says so, and scrolling loads its next window', async () => {
  await story('reader-span', async (stack) => {
    writeFixture(stack, 'alpha', 'long.md', NUMBERED);
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the file is listed', () => phone.$('[data-entry="long.md"]'), 15000);

    // The row opens the editor, which hands a file this large to the reader.
    phone.tap('[data-entry="long.md"] .rowhit');
    await phone.until('the first window is drawn', () => phone.$('[data-reader-window]'), 15000);

    expect(readerLines(phone)[0]).toBe(line(1));
    expect(phone.$('[data-too-large-to-edit]')!.textContent).toBe('This file is too large to edit on the phone.');
    expect(phone.$('[data-editor-screen]')).toBeNull();
    expect(phone.$('[data-files-back]')!.textContent).toBe('Files');
    expect(phone.all('[data-reader-window]')).toHaveLength(1);
    expect(phone.screen()).not.toContain(line(LINE_COUNT));

    // Verify that an idle reader away from both ends does not preload. The subsequent
    // window must result from the scroll event.
    const sc = scrollerStandingStill(phone);
    await testWindow(400, 'a reader standing still asks for nothing in this');
    expect(phone.all('[data-reader-window]')).toHaveLength(1);

    // Scroll dispatch synchronously draws the loading line. Check it before awaiting the
    // response to verify the request began.
    scrollToTheBottom(sc);
    expect(phone.$('[data-reader-loading]')).not.toBeNull();
    await phone.until('a second window arrives',
      () => phone.all('[data-reader-window]').length >= 2, 15000);

    // The text already read stays, and the second window starts where the
    // first ended.
    expect(readerLines(phone)[0]).toBe(line(1));
    const [w1, w2] = phone.all('[data-reader-window]');
    const firstEnd = Number(w1!.getAttribute('data-reader-window')) + new TextEncoder().encode(
      Array.from(w1!.querySelectorAll('.lt')).map((l) => l.textContent).join('\n')).length;
    expect(Number(w2!.getAttribute('data-reader-window'))).toBeGreaterThan(0);
    expect(Math.abs(Number(w2!.getAttribute('data-reader-window')) - firstEnd)).toBeLessThanOrEqual(1);
    expect(phone.$('[data-files-error]')).toBeNull();
    // Back from it returns to the folder it was opened from.
    phone.tap('[data-files-back]');
    await phone.until('the folder is back', () => phone.$('[data-entry="long.md"]') && !phone.$('[data-reader]'), 15000);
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

    // The loading line appears synchronously during scroll dispatch, establishing that a
    // request began.
    const sc = scrollerStandingStill(phone);
    scrollToTheBottom(sc);
    expect(phone.$('[data-reader-loading]')).not.toBeNull();

    // The refusal response clears the loading line. No other action here clears it.
    await phone.until('the server has answered',
      () => phone.$('[data-reader-loading]') === null, 15000);

    // A refused continuation must preserve the readable span and explain why loading
    // stopped. Replacing the span with a file-error screen would discard text already
    // displayed.
    expect(phone.screen()).toContain('Either try to reload the file or the file is corrupted.');
    expect(readerLines(phone)[0]).toBe('text');
    expect(phone.all('[data-reader-window]')).toHaveLength(1);

    // Mark the refused edge unavailable. Otherwise every scroll event could resend the
    // same rejected offset while the file remains open.
    for (let i = 0; i < 4; i++) sc.dispatchEvent(new Event('scroll'));
    expect(phone.$('[data-reader-loading]')).toBeNull();
    expect(phone.all('[data-reader-window]')).toHaveLength(1);
    expect(phone.screen()).toContain('Either try to reload the file or the file is corrupted.');
  });
}, 90000);
