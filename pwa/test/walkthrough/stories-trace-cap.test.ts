// @vitest-environment jsdom
//
// A front-evicted span can vanish after the phone opens. A correlated
// empty read of the remaining older interval confirms the available start.
import { test, expect } from 'vitest';
import { readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, channelFile, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { added, demand, keys, start } from './history-demand.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/** Inspect the server's trace file independently of the phone's cached view. */
function storeHolds(stack: Stack, modelId: string): { bytes: number; lo: number; hi: number; records: number } {
  const file = channelFile(path.join(stack.dir, 'traces'), `trace/${modelId}`);
  const seqs = readFileSync(file, 'utf8')
    .split('\n')
    .filter((l) => l.length > 0)
    .map((l): number => {
      try {
        return (JSON.parse(l) as { seq?: number }).seq ?? -1;
      } catch {
        return -1;
      }
    })
    .filter((n) => n >= 0);
  if (seqs.length === 0) return { bytes: statSync(file).size, lo: 0, hi: 0, records: 0 };
  return {
    bytes: statSync(file).size,
    lo: Math.min(...seqs),
    hi: Math.max(...seqs),
    records: seqs.length,
  };
}

// Retain more than `OPEN_TAIL` records after eviction so the opening tail still produces
// a gap marker. Keep the cap low enough that `say-a-lot` exceeds it several times,
// avoiding a production-sized trace allocation.
const CAP = 120_000;

runIf('a conversation outgrows the store, and the walk into what is gone stops', async () => {
  await story('trace-cap', async (stack) => {
    const modelId = await stack.startResident('capped');
    const first = new Phone(stack);
    await first.open();
    await openSession(first, modelId);

    await first.untilTakesMessages(modelId);
    say(first, 'say-a-lot');
    await first.until(
      'the resident has said all of it',
      () => first.screen().includes('record-600'),
      90000,
    );

    // Verify eviction in the stored file rather than inferring it from config or UI. The
    // 600-record fixture exceeds the configured cap several times.
    await first.until(
      'the store comes down to its cap',
      () => storeHolds(stack, modelId).bytes <= CAP,
      20000,
    );
    const held = storeHolds(stack, modelId);
    expect(held.lo, 'nothing was evicted, so the rest of this proves nothing')
      .toBeGreaterThan(1);
    expect(held.records, 'less than an opening tail survived, so no marker can appear')
      .toBeGreaterThan(100);

    // Restart to empty the tunnel ring, forcing the next phone's history to come from
    // retained store records.
    await stack.restartTunnel();

    const second = new Phone(stack);
    await second.open();
    await openSession(second, modelId);
    await second.until(
      'the end of the conversation is on screen',
      () => second.screen().includes('record-600'),
      30000,
    );
    // The store has evicted the beginning, rather than merely leaving it outside the
    // rendered tail.
    expect(second.screen()).not.toContain('record-001');
    expect(start(second)).toBe(false);

    // A record larger than the cap evicts all preceding records in one append, making the
    // opening range refer entirely to unavailable history.
    const topBefore = storeHolds(stack, modelId).hi;
    say(second, 'say-something-enormous');
    await second.until(
      'the store has evicted past everything the marker names',
      () => storeHolds(stack, modelId).lo > topBefore,
      60000,
    );

    const boundary = keys(second);
    demand(second);
    await added(second, boundary);
    expect(start(second), 'an empty correlated interval confirms the retained floor').toBe(true);

    // An unavailable history range must not prevent reading retained conversation text.
    expect(second.screen()).toContain('BEGIN-');
  }, { traceCapBytes: CAP });
}, 300000);
