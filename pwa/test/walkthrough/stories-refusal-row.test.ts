// @vitest-environment jsdom
//
// A stored record of a sub-agent line that was too large to keep reads as one
// plain line. The control plane no longer writes such a record, but servers
// already hold them, so the story puts one in the store the way the control
// plane wrote it: one line appended to the resident's trace file while the
// control plane is stopped, framed like the line before it.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { appendFileSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The store's file for a channel, by the same injective mapping as
 *  `file_for` in `crates/tunel-cp/src/store.rs`. */
function channelFile(traceDir: string, channel: string): string {
  const flat = [...Buffer.from(channel)].map((b) => {
    const c = String.fromCharCode(b);
    return /[A-Za-z0-9_-]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
  }).join('');
  return path.join(traceDir, `${flat}.jsonl`);
}

runIf('old refusal rows read as one line', async () => {
  await story('refusal-row', async (stack) => {
    const ownerId = await stack.startResident('refusal-row');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'before the refusal');

    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${ownerId}`);
      const lines = readFileSync(file, 'utf8').split('\n').filter((line) => line !== '');
      const last = JSON.parse(lines[lines.length - 1]!) as { seq: number; body: unknown };
      const refusal = {
        ...last,
        seq: last.seq + 1,
        body: {
          type: 'native_adapter_refused',
          reason: 'native envelope or raw record exceeded the fixed byte limit',
        },
      };
      appendFileSync(file, `${JSON.stringify(refusal)}\n`);
    });

    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
    phone.openResident(ownerId);
    await phone.until('the stored refusal is drawn',
      () => phone.screen().includes('A record was too large to show.')
        || phone.screen().includes('unrecognised record'), 15000);
    expect(phone.screen()).toContain('before the refusal');
    expect(phone.screen()).toContain('A record was too large to show.');
    expect(phone.screen()).not.toContain('unrecognised record');
  });
}, 90000);
