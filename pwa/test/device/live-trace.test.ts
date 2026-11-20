// Device stories for reading a trace while the resident is still working.
//
// Separate from `stories.test.ts` because the condition under test is one that
// file deliberately arranges *not* to reach: its trace stories seed records
// into the store before the session is opened, so the app's own trace cache
// (512 records per channel, `pwa/src/cache.ts`) never fills and never evicts.
// A session watched live crosses that line by itself, and everything past it
// behaves differently — the frame list stops growing and starts sliding, which
// is a different question about the same screen.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** What the reader is actually looking at: the text of the first row whose box
 *  crosses the top edge of the trace pane.
 *
 *  Read rather than `scrollTop`, and that distinction is the whole point of
 *  the story below. When rows are evicted from above the viewport, the content
 *  slides up while `scrollTop` reports the same number — so a story asserting
 *  on the number alone passes green while the text moves under the reader's
 *  eyes. This asks the question a person would ask. */
async function readingAtTop(screen: Screen): Promise<string> {
  return screen.page.$eval('[data-tail]', (el) => {
    const pane = el as HTMLElement;
    const edge = pane.getBoundingClientRect().top;
    for (const row of Array.from(pane.querySelectorAll('[data-key]'))) {
      // `> edge + 1` and not `>= edge`: a row whose bottom lands exactly on
      // the edge is scrolled past, and subpixel geometry makes "exactly" a
      // coin toss between two runs.
      if (row.getBoundingClientRect().bottom > edge + 1) return (row.textContent ?? '').slice(0, 60);
    }
    return '(nothing)';
  });
}

/** The `data-key` of the topmost row the tail holds. It names the frame's own
 *  sequence, so a change to it is proof that records were evicted from the
 *  front — the condition this story exists to put the view under, and one
 *  nothing else here would notice happening or not happening. */
async function oldestRowKey(screen: Screen): Promise<string> {
  return screen.page.$eval(
    '[data-tail]', (el) => (el.querySelector('[data-key]')?.getAttribute('data-key') ?? '(none)'),
  );
}

runIf('a reader scrolled back holds their place while the cache turns over', async () => {
  await deviceStory('live-trace-turnover', async (stack, screen) => {
    const modelId = await stack.startResident('flood');
    await screen.open();
    await screen.tap('flood');

    // Six hundred records arriving *live* into an already-subscribed channel,
    // which is what fills the cache. One `say-a-lot` rather than a loop of
    // `emitRecord`: the fake harness answers a single message with 600
    // numbered records, where 600 round trips would be unpaced and
    // unconfirmed.
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    await screen.waitForText('record-600', 60_000);
    // The tail is pinned to the bottom and the flood is still landing when the
    // first `record-600` appears; this waits for the view to come to rest
    // before anything is measured against it — the turn's own closing reply
    // drawn, and the tail pinned beneath it.
    await screen.waitForText('echo: say-a-lot', 60_000);
    await screen.waitFor(async () => screen.page.$eval('[data-tail]', (el) => {
      const e = el as HTMLElement;
      return e.scrollHeight - e.scrollTop - e.clientHeight < 8;
    }), 'the tail to be pinned beneath the last record');

    const held = await screen.page.$eval('[data-tail]', (el) => el.querySelectorAll('[data-key]').length);
    // The instrument check, not a property of the app: unless the cache is
    // actually full, every assertion below measures the ordinary append path
    // and this story proves nothing about eviction at all.
    expect(held).toBeGreaterThan(400);

    // A reader who has scrolled back to read something, well clear of the
    // bottom. Positioned by script — this layer has no touch drag (see
    // `scrollBy`'s doc comment in `screen.ts`) — and the assertions below are
    // about what the view does to a position, not about how it was reached.
    const max = await screen.page.$eval(
      '[data-tail]', (el) => (el as HTMLElement).scrollHeight - (el as HTMLElement).clientHeight,
    );
    await screen.page.$eval('[data-tail]', (el, top) => { (el as HTMLElement).scrollTop = top; }, Math.round(max * 0.4));
    // The scroll event, and whatever the app does about it, run in the next
    // frame's update.
    await screen.nextFrame();

    const readingBefore = await readingAtTop(screen);
    const oldestBefore = await oldestRowKey(screen);
    expect(readingBefore).toContain('record-');

    // What one arriving record costs, with the cache full. The frame list is
    // no longer growing — a record arrives and the oldest is evicted — so this
    // used to be the whole tail destroyed and rebuilt, once per record, for as
    // long as the resident kept working.
    const rebuilt = await screen.countRebuilds('[data-tail]', async () => {
      await stack.emitRecord(modelId, 'one more while the reader is scrolled back');
      await screen.waitForText('one more while the reader is scrolled back', 30_000);
    });
    // The floor is not decoration: a zero here would mean the observer saw
    // nothing at all, and every assertion below would be measuring a screen
    // that never changed. The ceiling is the defect — one message is two
    // records in and one or two evicted out, a handful of nodes, and must not
    // scale with `held`.
    expect(rebuilt).toBeGreaterThan(0);
    expect(rebuilt).toBeLessThan(20);
    expect(rebuilt).toBeLessThan(held);

    // Records really did fall off the front. Without this the story would
    // still pass on a build where the cache never evicted, having measured the
    // plain append path under a misleading name.
    expect(await oldestRowKey(screen)).not.toBe(oldestBefore);

    // Five more, paced roughly the way a working resident speaks, because the
    // complaint is about reading while records land rather than about one
    // arrival. Each pair evicts an older pair, so this is five turnovers.
    for (let i = 0; i < 5; i += 1) {
      await stack.emitRecord(modelId, `drip ${i}`);
      await testWindow(1000, 'the pace a working resident speaks at');
    }
    await screen.waitForText('echo: drip 4', 30_000);
    await screen.nextFrame();

    // The defect, stated as the reader would state it: the text I am reading
    // must still be the text I am reading. Not `scrollTop` — that number was
    // unchanged across this same sequence while the conversation slid ten
    // records upward, which is why it is not what is asserted on.
    expect(await readingAtTop(screen)).toBe(readingBefore);
    await screen.shot('reader-held-place');

    // And the reader is still where a reader is, not parked at either end: an
    // implementation that answered by pinning to the bottom, or by dumping
    // them at the top, would satisfy nothing above but is worth ruling out
    // explicitly.
    const where = await screen.page.$eval('[data-tail]', (el) => {
      const e = el as HTMLElement;
      return { top: e.scrollTop, fromBottom: e.scrollHeight - e.scrollTop - e.clientHeight };
    });
    expect(where.top).toBeGreaterThan(100);
    expect(where.fromBottom).toBeGreaterThan(100);
  });
}, 300_000);
