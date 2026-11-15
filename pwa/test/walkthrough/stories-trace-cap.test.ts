// @vitest-environment jsdom
//
// A conversation longer than the server keeps.
//
// The trace store now has a floor: past `trace_cap_bytes` a channel's oldest
// records are dropped, so a resident that talks for weeks bounds the disk
// instead of filling it. Nothing happens to the resident — the cap is on the
// stored trace, never on the conversation — and the phone is told what is no
// longer there by the same gap marker an eviction has always produced.
//
// The assertion this file exists for is the second one. A gap marker names a
// span of sequences, and a walk into a span the store no longer holds gets an
// empty page back every time it asks. `seq_bounds`'s own doc comment warns
// about exactly this: a marker for records that were never written, or are no
// longer written, is a control nothing can ever satisfy. The app already ends
// a walk on an empty page rather than retrying it (`advance` in
// `conn-gap.ts`), and this is where that is checked against a real store that
// has really evicted — because the store had no eviction until now, and the
// only proof that the two halves fit together is to drive both.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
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

/** Opens a session from the list, the way a thumb does. */
async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

/** Sends a message from the composer, the way a thumb does. */
function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/** What the control plane's store actually holds for the one resident in this
 *  stack — the server's own answer, read off the file, not the phone's picture
 *  of it. The trace channel is `trace/<model_id>`, and every byte outside
 *  `[A-Za-z0-9_-]` is percent-encoded into the filename, so the slash is the
 *  `%2F` this looks for. */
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

// Big enough that what survives an eviction is still more than the hundred
// records a session opens on (`OPEN_TAIL`, `conn.ts`) — otherwise the opening
// tail carries the whole channel and there is no marker to walk at all — and
// small enough that one `say-a-lot` goes past it several times over. The
// shipped ceiling is measured in tens of megabytes and no story could reach it.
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

    // The floor is real, and it is the server's file that says so — not a
    // screen, not a config. Six hundred records is several times the cap.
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

    // The ring goes, so everything the next phone is shown has to come out of
    // the store — which is the half of the conversation the store still has.
    await stack.restartTunnel();

    const second = new Phone(stack);
    await second.open();
    await openSession(second, modelId);
    await second.until(
      'the end of the conversation is on screen',
      () => second.screen().includes('record-600'),
      30000,
    );
    // The beginning is not merely off screen: it is off the server.
    expect(second.screen()).not.toContain('record-001');
    expect(second.$('.gapmark'), 'the phone was not told anything is missing').toBeTruthy();

    // Now take away what the marker names. One record larger than the whole
    // cap evicts everything before it in a single append — the shape a long
    // quiet session reaches over days, reached here in one turn.
    const topBefore = storeHolds(stack).hi;
    say(second, 'say-something-enormous');
    await second.until(
      'the store has evicted past everything the marker names',
      () => storeHolds(stack).lo > topBefore,
      60000,
    );

    // Counting the asks, not driving the app: every range request the app
    // sends goes through this one method, and a marker that spins is a marker
    // that sends them for ever. The controls below are tapped the way a thumb
    // taps them.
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

    // The tap that walks into a span the server no longer has. Whichever
    // control the marker is offering — one page or the whole of it — the walk
    // has nowhere to go.
    const control = second.$('[data-expand-all]') ?? second.$('[data-expand-some]');
    expect(control, 'the marker offered nothing to tap').toBeTruthy();
    second.tap(second.$('[data-expand-all]') ? '[data-expand-all]' : '[data-expand-some]');

    // Three seconds is many heartbeats. The walk is allowed a handful of asks
    // — it does not know the span is gone until a page comes back empty — but
    // it has to stop, and stop for good. Under a walk that retried an empty
    // page this climbs for as long as anyone watches.
    await testWindow(1000, 'a bounded walk has done all its asking inside this');
    const afterOneSecond = asks;
    expect(afterOneSecond, 'the tap started no walk at all').toBeGreaterThan(0);
    await testWindow(3000, 'nothing may ask again in this');
    expect(asks, 'the walk into an evicted span never stopped asking').toBe(afterOneSecond);
    expect(asks, 'the walk asked far more times than a bounded walk could')
      .toBeLessThan(10);

    // And the session is still usable: a marker that cannot be satisfied must
    // not take the conversation with it.
    expect(second.screen()).toContain('BEGIN-');
  }, { traceCapBytes: CAP });
}, 300000);
