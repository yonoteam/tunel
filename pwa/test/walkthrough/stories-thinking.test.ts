// @vitest-environment jsdom
//
// The model thinking, and the model's words formatted, driven end to end.
//
// Operator, verbatim: "change those messages to a little animation of two
// engines rotating in just above the text-box on the right. This does not
// apply to the messages that say 'thinking' but that one can actually read the
// content and see the model's thoughts, only to those that say 'unrecognised
// message' and that actually represent the model thinking."
//
// And: "the messages that the agents send tend to be in markdown. However,
// tunel displays them plainly and reading the tables the agents make is
// difficult."
//
// The unit tests hand the tail made-up frames. What only this layer can say is
// whether a real harness's thinking record — Claude's `thinking_tokens`, a
// Codex reasoning item the shim now keeps when it *starts* — survives the
// shim, the store and the link and puts the gears up on a real app, and
// whether the reply that follows takes them down again and arrives as a table.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** Sends a message from the composer, the way a thumb does. */
function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

const gears = (phone: Phone) => phone.$('.composer [data-thinking]');
const lastModelBubble = (phone: Phone) => phone.all('.tline.is-model .tbubble').at(-1) ?? null;

/** The two halves every story here asserts, harness aside. */
async function thinkThenAnswer(phone: Phone): Promise<void> {
  // Whatever unrecognised rows the session already drew (the fake Codex
  // server's start-up config warning is one), and no more after thinking.
  const rawBefore = phone.all('[data-raw]').map((r) => r.textContent);
  say(phone, 'think-slowly');
  await phone.until('the gears turn while the model thinks', () => gears(phone)?.hidden === false, 20000);
  // Nothing about the thinking is drawn as a row: not an unrecognised record.
  expect(phone.all('[data-raw]').map((r) => r.textContent)).toEqual(rawBefore);
  expect(phone.screen()).not.toContain('thinking_tokens');
  expect(gears(phone)?.getAttribute('aria-label')).toBe('Thinking');

  say(phone, 'answer-with-a-table');
  await phone.until('the answer lands as a table', () => lastModelBubble(phone)?.querySelector('table'), 20000);
  await phone.until('the gears are put away', () => gears(phone)?.hidden === true, 10000);
  expect(lastModelBubble(phone)?.textContent).not.toContain('|---|');
  expect(lastModelBubble(phone)?.querySelector('strong')?.textContent).toBe('There are 2 files.');
  expect(phone.all('[data-raw]').map((r) => r.textContent)).toEqual(rawBefore);
}

runIf('a Claude session thinking turns the gears, and its table reply puts them away', async () => {
  await story('thinking-claude', async (stack) => {
    const modelId = await stack.startResident('thinker');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    // A turn first, so the session is known to be taking messages.
    say(phone, 'hello');
    await phone.until('the resident answers', () => phone.screen().includes('echo: hello'), 20000);
    expect(gears(phone)?.hidden).toBe(true);

    await thinkThenAnswer(phone);
  });
}, 90000);

runIf('a Codex session thinking turns the gears as its reasoning starts, and its table reply puts them away', async () => {
  await story('thinking-codex', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // Launched the way the operator launches one: Stack.startResident starts
    // only the default harness.
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
    phone.typeInto('[data-resident-name]', 'codex-thinker');
    phone.typeInto('[data-new-dir]', 'codex-thinker');
    phone.tap('[data-harness="codex"]');
    phone.tap('[data-create-launch]');
    await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
    // The control plane acks a launch before the shim has dialled in, and a
    // message in that window is refused, so it waits for the resident to read
    // running — the same settling `stories-codex.test.ts` does.
    const modelId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
    await phone.untilTakesMessages(modelId);
    say(phone, 'still there');
    await phone.until('the resident answers on the newly opened session',
      () => phone.screen().includes('echo: still there'), 20000);
    expect(gears(phone)?.hidden).toBe(true);

    await thinkThenAnswer(phone);
  });
}, 120000);
