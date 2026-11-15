// @vitest-environment jsdom
//
// History across a deploy: a conversation a person opens while the tunnel is
// restarting. See `stories.test.ts`'s header for what a walkthrough story is
// and why one is allowed to be slow.
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** How long the fake harness may take to say all of `say-a-lot` — the same
 *  allowance the long-conversation story gives it. */
const SAY_A_LOT_MS = 60000;
/** How long a phone may take to come back after the tunnel does: the app's
 *  own reconnect backoff plus the control plane's redial, as the
 *  long-conversation story allows for a listing after a restart. */
const RECONNECT_MS = 20000;

// "I cannot load the previous conversations from any of the residents that
// were there before the deploy" … "It seems they were all taking some time to
// load"
//
// Quantity: the opened conversation showing its newest record, `record-600`,
// and exactly one `.gapmark` offering `[data-expand-some]` — with the
// conversation opened once and never reopened.
//
// The conversation is opened in the stretch where the old `tunneld` has gone
// and the new one is not up yet, which is what a deploy does to a phone
// already showing the list. The ring is empty after the restart, so the only
// place that history can come from is the control plane's store, and only a
// tail asked for again once the link is back brings it.
runIf('a quiet conversation opened while the tunnel restarts shows its history', async () => {
  await story('history-across-restart', async (stack) => {
    const first = new Phone(stack);
    await first.open();
    const modelId = await stack.startResident('kappa');
    await first.until('the session is listed', () => first.$(`[data-model="${modelId}"]`), 10000);
    first.openResident(modelId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));
    await first.untilTakesMessages(modelId);
    first.typeInto('[data-chat]', 'say-a-lot');
    first.slide('[data-send]');
    await first.until('the resident has said all of it',
      () => first.screen().includes('record-600'), SAY_A_LOT_MS);
    first.tap('[data-back]');
    await first.until('the first phone is back on the list', () => !first.$('[data-chat]'));

    // A fresh phone: its own cache, holding none of this conversation.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed on the second phone',
      () => second.$(`[data-model="${modelId}"]`), 10000);

    // The first phone's own open was answered with a tail too, before any of
    // this, so only what the log gains from here on is about the second.
    const logPath = path.join(stack.dir, 'server.log');
    let logBefore = 0;
    let opens = 0;
    await stack.restartTunnel(async () => {
      logBefore = readFileSync(logPath).length;
      // A positive signal that the link is gone, never a fixed interval: the
      // open must land while there is no link, not merely soon after a kill.
      await second.until('the second phone has seen its link go',
        () => second.connectionState() !== undefined && second.connectionState() !== 'live');
      second.openResident(modelId);
      opens += 1;
    });

    await second.until('the end of the conversation is on screen',
      () => second.screen().includes('record-600'), RECONNECT_MS);

    expect(opens, 'the conversation was opened once and never reopened').toBe(1);
    expect(second.all('.gapmark').length, 'one marker accounts for what the tail left behind').toBe(1);
    expect(second.$('[data-expand-some]'), 'the marker offers an earlier page').toBeTruthy();

    // The server's own account of where the tail went, after the restart.
    // Read once the screen shows it, so the line is already written.
    const log = readFileSync(logPath).subarray(logBefore).toString('utf8');
    const relayed = log.split('\n').filter((line) =>
      line.includes('tail answer relayed') && line.includes(`trace/${modelId}`));
    expect(relayed.length, 'tunneld logged relaying the tail for this conversation').toBeGreaterThan(0);
  });
}, 180000);
