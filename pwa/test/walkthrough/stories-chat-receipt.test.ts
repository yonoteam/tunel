// @vitest-environment jsdom
//
// A message whose receipt is lost on the way back says it does not know
// whether it arrived, and never claims it did not: the words stay out of the
// composer and nothing is sent again. The receipt arriving later replaces the
// line with what it says.
//
// The receipt is lost deterministically (`Phone.withholdChatReceipt`): the
// server sends it and it reaches the link, but the app is not handed it. The
// app's deadline is its real `CHAT_RECEIPT_TIMEOUT_MS`, so this story waits it
// once. The wait is on the screen, with a ceiling, not a sleep.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { CHAT_RECEIPT_TIMEOUT_MS } from '../../src/model/chat.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** Room past the app's own deadline for the timer to fire and the screen to
 *  redraw under load. */
const WAIT_MS = 15_000;

runIf('a message whose receipt is lost says delivery unknown, and the receipt arriving later replaces it', async () => {
  await story('chat-receipt', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('receipt');
    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);

    const held = phone.withholdChatReceipt();
    phone.typeInto('[data-chat]', 'are you there');
    phone.slide('[data-send]');
    // The message did arrive: the resident answers it.
    await phone.until('the model answers', () => phone.screen().includes('echo: are you there'), 15000);
    await phone.until('the line says delivery unknown',
      () => phone.$('[data-chat-status="unknown"]'), CHAT_RECEIPT_TIMEOUT_MS + WAIT_MS);

    const line = phone.$('[data-chat-status="unknown"]')!;
    expect(line.textContent).toBe('Delivery unknown: "are you there"');
    // A quiet line, not a failure: no second copy of the words, no red mark.
    expect(line.querySelector('.tbubble, .chat-fail')).toBeNull();
    expect(phone.screen()).not.toContain('Not delivered');
    // The words were not put back in the composer.
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');

    // The receipt was sent and reached the link; only the app never had it.
    await phone.until('the receipt has reached the link',
      () => phone.frames('control').some((f) => f.type === 'chat_ack'), WAIT_MS);
    held.release();
    // It said delivered, so the line goes.
    await phone.until('the delivery unknown line goes', () => !phone.$('[data-chat-status]'), WAIT_MS);
    expect(phone.screen()).toContain('echo: are you there');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');
  });
}, 120000);
