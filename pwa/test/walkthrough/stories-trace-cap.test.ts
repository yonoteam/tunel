// @vitest-environment jsdom
//
// The store drops a channel's oldest records past `trace_cap_bytes` to bound disk use
// without stopping the resident. The gap marker reports unavailable records.
//
// Pagination into an evicted sequence span receives an empty page. The app must terminate
// it in `advance` in `conn-gap.ts`, rather than repeatedly requesting data that no longer
// exists. These stories verify that behavior against a real evicting store. Separate
// files let vitest run stories in parallel.
import { test, expect } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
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

/** Inspect the server's trace file independently of the phone's cached view. Channel
 * filenames percent-encode bytes outside `[A-Za-z0-9_-]`, making the slash in
 * `trace/<model_id>` become `%2F`. */
function storeHolds(stack: Stack): { bytes: number; lo: number; hi: number; records: number } {
  const traces = path.join(stack.dir, 'traces');
  const name = readdirSync(traces).find((f) => f.startsWith('trace%2F'));
  if (name === undefined) throw new Error('the resident has not written a trace yet');
  const file = path.join(traces, name);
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
      () => storeHolds(stack).bytes <= CAP,
      20000,
    );
    const held = storeHolds(stack);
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
    expect(second.$('.gapmark'), 'the phone was not told anything is missing').toBeTruthy();

    // A record larger than the cap evicts all preceding records in one append, making the
    // marker refer entirely to unavailable history.
    const topBefore = storeHolds(stack).hi;
    say(second, 'say-something-enormous');
    await second.until(
      'the store has evicted past everything the marker names',
      () => storeHolds(stack).lo > topBefore,
      60000,
    );

    // Every range request the app sends passes through `requestRange`, so counting its
    // calls covers all retries without changing their behavior. Retrying an empty page
    // indefinitely would make this count keep increasing.
    let asks = 0;
    second.asThisDevice((conn) => {
      const conn_ = conn as unknown as {
        requestRange: (c: string, f: number, t: number, p?: number) => void;
      };
      const real = conn_.requestRange.bind(conn_);
      conn_.requestRange = (c, f, t, p): void => {
        asks += 1;
        real(c, f, t, p);
      };
    });

    // Either offered expansion control must terminate when its range has been evicted.
    const control = second.$('[data-expand-all]') ?? second.$('[data-expand-some]');
    expect(control, 'the marker offered nothing to tap').toBeTruthy();
    second.tap(second.$('[data-expand-all]') ? '[data-expand-all]' : '[data-expand-some]');

    // Allow requests until an empty response establishes that the span is unavailable.
    // After that response, retries must stop across further heartbeats.
    await testWindow(1000, 'a bounded walk has done all its asking inside this');
    const afterOneSecond = asks;
    expect(afterOneSecond, 'the tap started no walk at all').toBeGreaterThan(0);
    await testWindow(3000, 'nothing may ask again in this');
    expect(asks, 'the walk into an evicted span never stopped asking').toBe(afterOneSecond);
    expect(asks, 'the walk asked far more times than a bounded walk could')
      .toBeLessThan(10);

    // An unavailable history range must not prevent reading retained conversation text.
    expect(second.screen()).toContain('BEGIN-');
  }, { traceCapBytes: CAP });
}, 300000);
