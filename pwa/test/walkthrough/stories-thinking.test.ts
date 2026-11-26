// @vitest-environment jsdom
//
// Animate gears for contentless thinking signals, preserve readable thinking content,
// and render replies as Markdown. These stories
// send Claude `thinking_tokens` and Codex reasoning-start records through the real shim,
// store and connection. Check that the app shows gears during thinking, then hides them
// and renders the reply as a table. Unit tests with supplied frames do not establish that
// integration. Separate files let vitest run stories in parallel.
//
// Content-free thinking signals appeared as unrecognised messages. Replace them
// with two rotating gears just above the composer's right side, while keeping
// readable thinking content visible as text.
//
// Replies commonly contain Markdown, but plain rendering made their tables difficult
// to read. Render Markdown so those tables remain readable.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

const gears = (phone: Phone) => phone.$('.composer [data-thinking]');
const lastModelBubble = (phone: Phone) => phone.all('.tline.is-model .tbubble').at(-1) ?? null;

async function thinkThenAnswer(phone: Phone): Promise<void> {
  // Preserve existing raw rows, including the fake Codex startup warning, without adding
  // one for thinking.
  const rawBefore = phone.all('[data-raw]').map((r) => r.textContent);
  say(phone, 'think-slowly');
  await phone.until('the gears turn while the model thinks', () => gears(phone)?.hidden === false, 20000);
  // A contentless thinking signal must not add an unrecognised-record row.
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
    // Verify message delivery before testing thinking state.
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
    // Launch Codex through the app because `Stack.startResident` starts only the default
    // harness.
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
    phone.typeInto('[data-resident-name]', 'codex-thinker');
    phone.typeInto('[data-new-dir]', 'codex-thinker');
    phone.tap('[data-harness="codex"]');
    phone.tap('[data-create-launch]');
    await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
    // Launch acknowledgement can precede shim connection, when chat is still refused.
    // Wait for `running`, as the Codex launch stories do.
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
