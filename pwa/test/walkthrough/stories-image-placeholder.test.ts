// @vitest-environment jsdom
//
// Check image placeholders in owner and child conversations through real
// daemons and shim. The fake emits image Read shapes measured from Claude
// Code on 14 November 2026: the owner record includes image bytes twice,
// the child once. Keep this file separate for vitest concurrency.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

const PLACEHOLDER = 'Image (png, 1 KB) not shown.';
/** Exclude this PNG base64 prefix from both screen and transported trace. */
const PNG_BASE64 = 'iVBORw0KGgo';

runIf('an image read shows as one line, in a session and in its sub-agent', async () => {
  await story('image-placeholder', async (stack) => {
    const ownerId = await stack.startResident('reader');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
    phone.openResident(ownerId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(ownerId);

    phone.typeInto('[data-chat]', 'read-an-image');
    phone.slide('[data-send]');
    await phone.until('the turn finishes', () => phone.screen().includes('echo: read-an-image'), 15000);
    expect(phone.screen()).toContain(PLACEHOLDER);
    expect(phone.screen()).toContain('words beside the image');
    expect(phone.screen()).not.toContain(PNG_BASE64);
    const ownerTrace = phone.frames(`trace/${ownerId}`).map((frame) => JSON.stringify(frame.body)).join('\n');
    expect(ownerTrace).toContain(PLACEHOLDER);
    expect(ownerTrace).not.toContain(PNG_BASE64);

    phone.typeInto('[data-chat]', 'child-reads-an-image');
    phone.slide('[data-send]');
    await phone.until('the parent finishes its turn',
      () => phone.screen().includes('echo: child-reads-an-image'), 15000);

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the finished count is offered', () => phone.$('[data-finished-children]'), 10000);
    phone.tap('[data-finished-children] button');
    await phone.until('the image reader is a row under the parent',
      () => phone.all('[data-spawned-child]').some((row) => row.textContent?.includes('img-reader')), 10000);
    const child = phone.all('[data-spawned-child]')
      .find((row) => row.textContent?.includes('img-reader'))!
      .getAttribute('data-spawned-child')!;
    phone.tap(`[data-open-spawned-child="${child}"]`);
    await phone.until('the child shows its image read as one line',
      () => phone.screen().includes('words beside the child image'), 10000);
    expect(phone.screen()).toContain(PLACEHOLDER);
    expect(phone.screen()).not.toContain(PNG_BASE64);
    const childTrace = phone.frames(`trace/${child}`).map((frame) => JSON.stringify(frame.body)).join('\n');
    expect(childTrace).toContain(PLACEHOLDER);
    expect(childTrace).not.toContain(PNG_BASE64);
  });
}, 90000);
