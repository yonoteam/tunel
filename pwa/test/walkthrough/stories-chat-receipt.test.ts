// @vitest-environment jsdom
//
// Withhold a real `chat_ack` through `Phone.withholdChatReceipt` and await
// the app's real `CHAT_RECEIPT_TIMEOUT_MS` on screen. Missing acknowledgement
// must produce delivery uncertainty without restoring or resending the text.
// A late receipt must replace that status with its actual outcome.
//
// Keep these stories separate so vitest can run files concurrently.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { CHAT_RECEIPT_TIMEOUT_MS } from '../../src/model/chat.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The wait bound allows timer delivery and redraw after the app deadline under CPU load. */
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
    // Establish delivery independently of the withheld receipt through the resident reply.
    await phone.until('the model answers', () => phone.screen().includes('echo: are you there'), 15000);
    await phone.until('the line says delivery unknown',
      () => phone.$('[data-chat-status="unknown"]'), CHAT_RECEIPT_TIMEOUT_MS + WAIT_MS);

    const line = phone.$('[data-chat-status="unknown"]')!;
    expect(line.textContent).toBe('Delivery unknown: "are you there"');
    // Delivery uncertainty must not appear as a duplicate message or red failure.
    expect(line.querySelector('.tbubble, .chat-fail')).toBeNull();
    expect(phone.screen()).not.toContain('Not delivered');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');

    // Establish transport receipt before releasing it to app dispatch.
    await phone.until('the receipt has reached the link',
      () => phone.frames('control').some((f) => f.type === 'chat_ack'), WAIT_MS);
    held.release();
    await phone.until('the delivery unknown line goes', () => !phone.$('[data-chat-status]'), WAIT_MS);
    expect(phone.screen()).toContain('echo: are you there');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');
  });
}, 120000);
