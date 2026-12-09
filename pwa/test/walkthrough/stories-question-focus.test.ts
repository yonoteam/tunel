// @vitest-environment jsdom
//
// A question card's text field keeps the operator's focus while the rest of
// the phone keeps moving. On a phone, replacing the focused field closes the
// iOS keyboard the tap just opened. The phone redraws the open session on every
// activity map, and another resident speaking publishes one. These stories
// focus the field the way a tap does, let another resident speak, and require
// the same field to still hold focus and the typed words afterwards, for a
// Claude card and for a Codex card. The keyboard itself is outside jsdom; the
// device layer emulates its viewport change.
//
// Keep helpers in this file or a plain module. Importing a test file would
// register its stories again.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

/** Wait past the next animation frame. The app coalesces redraws through
 * `render-schedule.ts`, so a redraw scheduled before this callback has run
 * when it resolves. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

function seed(stack: Stack, resident: string, name: string, body: string): void {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, name), body);
}

/** Open a file from the session's Files and come back to the chat, as an
 * operator reading what a resident wrote does. */
async function visitAFile(phone: Phone, modelId: string, name: string): Promise<void> {
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`), 15000);
  phone.tap(`[data-entry="${name}"] .rowhit`);
  await phone.until('the file is open', () => phone.$('[data-file-back]'), 15000);
  phone.tap('[data-file-back]');
  await phone.until('the folder is back', () => phone.$('[data-files-back="chat"]'), 15000);
  phone.tap('[data-files-back="chat"]');
  await phone.until('the chat is back', () => phone.$('[data-chat]'), 15000);
  await phone.until('the header offers the file again', () => phone.$('[data-open-last-file]'), 15000);
}

function startTyping(phone: Phone, card: string, words: string): HTMLInputElement {
  const note = phone.$(`${card} input[data-answer-note]`) as HTMLInputElement | null;
  if (!note) throw new Error(`no note box on ${card}; the screen reads: ${phone.screen().slice(0, 400)}`);
  note.focus();
  expect(document.activeElement, 'the tap put the caret in the note box').toBe(note);
  phone.typeInto(`${card} input[data-answer-note]`, words);
  return note;
}

async function anotherResidentSpeaks(phone: Phone, stack: Stack, other: string, words: string): Promise<void> {
  const since = phone.latestModelsSequence();
  await stack.emitRecord(other, words);
  await phone.until('the activity map moves on', () => phone.latestModelsSequence() > since, 20000);
  await nextAnimationFrame();
}

function rebuilds(phone: Phone): string | null {
  return phone.$('[data-tail]')?.getAttribute('data-tail-rebuilds') ?? null;
}

function stillTyping(
  phone: Phone, card: string, note: HTMLInputElement, words: string, before: string | null, when: string,
): void {
  const reason = phone.$('[data-tail]')?.getAttribute('data-tail-rebuild');
  expect(rebuilds(phone), `${when}, the trace was redrawn (${reason ?? 'no reason'}) under the field being typed in`)
    .toBe(before);
  expect(note.isConnected, 'the note box being typed in was taken off the screen').toBe(true);
  expect(phone.$(`${card} input[data-answer-note]`)).toBe(note);
  expect(document.activeElement, 'the note box lost the caret, which closes the keyboard on a phone').toBe(note);
  expect(note.value).toBe(words);
}

/** Type into the card's note box while another resident speaks: first as
 * the session is opened, then again after a file of this resident has been
 * looked at, which leaves the header offering it again. */
async function typeThroughActivity(
  phone: Phone, stack: Stack, modelId: string, card: string, other: string,
): Promise<string> {
  // Let the card's own arrival finish redrawing before the tap.
  await phone.activityMapSettled();
  await nextAnimationFrame();
  const FIRST = 'after the';
  let note = startTyping(phone, card, FIRST);
  let before = rebuilds(phone);
  await anotherResidentSpeaks(phone, stack, other, 'meanwhile, elsewhere');
  stillTyping(phone, card, note, FIRST, before, 'before any file was opened');

  note.blur();
  await visitAFile(phone, modelId, 'plan.txt');
  await phone.until('the card is back', () => phone.$(`${card} input[data-answer-note]`), 15000);
  await phone.activityMapSettled();
  await nextAnimationFrame();
  const WORDS = 'after the freeze';
  note = startTyping(phone, card, WORDS);
  before = rebuilds(phone);
  await anotherResidentSpeaks(phone, stack, other, 'and again, elsewhere');
  stillTyping(phone, card, note, WORDS, before, 'after a file was opened');
  return WORDS;
}

runIf('question-focus-claude: typing in a Claude question card survives another resident speaking', async () => {
  await story('question-focus-claude', async (stack) => {
    seed(stack, 'asker', 'plan.txt', 'the plan\n');
    const modelId = await stack.startResident('asker');
    const other = await stack.startResident('chatter');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
    await phone.untilTakesMessages(modelId);
    await phone.untilTakesMessages(other);

    say(phone, 'ask-three-questions');
    const card = '[data-approval="walkthrough-req-6"]';
    await phone.until('the card reaches the phone', () => phone.$(`${card} input[data-answer-note]`), 20000);
    const WORDS = await typeThroughActivity(phone, stack, modelId, card, other);
    phone.tap(`${card} [data-answer]`);
    await phone.until('the harness was told the note', () => phone.screen().includes(WORDS)
      && phone.screen().includes('decision-was-deny'), 25000);
  });
}, 120000);

async function launchCodex(phone: Phone, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="codex"]');
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers', () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

runIf('question-focus-codex: typing in a Codex question card survives another resident speaking', async () => {
  await story('question-focus-codex', async (stack) => {
    const other = await stack.startResident('chatter');
    const phone = new Phone(stack);
    await phone.open();
    await phone.untilTakesMessages(other);
    const modelId = await launchCodex(phone, 'codex-asker');
    seed(stack, 'codex-asker', 'plan.txt', 'the plan\n');

    say(phone, 'ask-three-questions');
    await phone.until('the card reaches the phone', () => phone.$('[data-approval] input[data-answer-note]'), 25000);
    const card = `[data-approval="${phone.$('[data-approval]')!.getAttribute('data-approval')!}"]`;
    const WORDS = await typeThroughActivity(phone, stack, modelId, card, other);

    phone.tap(`${card} [data-answer]`);
    await phone.until('the resident says back what it was told',
      () => phone.screen().includes('three-answers-were:') && phone.screen().includes(WORDS), 25000);
  });
}, 180000);
