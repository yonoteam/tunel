// @vitest-environment jsdom
//
// Open a conversation during tunnel restart to exercise history resubscription
// through the real app and daemons.
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The wait allows the same `say-a-lot` completion bound as the long-conversation story. */
const SAY_A_LOT_MS = 60000;
/** The wait allows the app reconnect backoff plus the control-plane redial delay. */
const RECONNECT_MS = 20000;

// A phone opened old conversations slowly or without history after deploy.
// Open during the actual tunnel outage, then require `record-600` and one
// expandable gap without reopening. The replacement tunnel has an empty
// ring, so only a renewed store-backed tail request can supply the history.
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

    // Use an empty cache so previously delivered frames cannot satisfy replay checks.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed on the second phone',
      () => second.$(`[data-model="${modelId}"]`), 10000);

    // Count only log entries after this point because the first phone also
    // requested a tail before the restart.
    const logPath = path.join(stack.dir, 'server.log');
    let logBefore = 0;
    let opens = 0;
    await stack.restartTunnel(async () => {
      logBefore = readFileSync(logPath).length;
      // Require a non-live connection before opening, rather than assuming
      // that a recent kill has already reached the phone.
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

    // Read the relay log after screen delivery establishes that its line
    // has been written.
    const log = readFileSync(logPath).subarray(logBefore).toString('utf8');
    const relayed = log.split('\n').filter((line) =>
      line.includes('tail answer relayed') && line.includes(`trace/${modelId}`));
    expect(relayed.length, 'tunneld logged relaying the tail for this conversation').toBeGreaterThan(0);
  });
}, 180000);
