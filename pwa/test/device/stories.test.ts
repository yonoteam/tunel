// Measure app geometry, pointer capture and rendered text in WebKit at iPhone
// metrics against a real stack. The jsdom walkthrough cannot check those properties.
import { test, expect, afterEach } from 'vitest';
import { testWindow } from '../helpers/test-window.js';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { waitForHistoryReserve } from './history-spacer-proof.js';
import path from 'node:path';
// Use a second enrolled device to send a payload the app would not construct.
// This checks malformed-command refusal without modifying the app build.
import { Conn } from '../../src/connection/conn.js';
import { generateDeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { wsTransport } from '../integration/ws-transport.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook provides teardown then, matching the walkthrough's `live`/`afterEach` pattern.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('a running session is on screen when the app opens', async () => {
  await deviceStory('cold-open', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();

    // The `open()` call waits for pairing, not the first activity-map frame.
    // The app initially renders an empty list, so wait for the resident rather
    // than reading the screen immediately after pairing.
    await screen.page.getByText('alpha', { exact: false }).first().waitFor({ timeout: ACTION_TIMEOUT });

    const body = await screen.text();
    expect(body).toContain('alpha');

    // The `[data-session]` attribute belongs
    // to an open session shell and is absent on this cold-open list. A positive
    // row size checks geometry that jsdom cannot measure.
    const listing = await screen.box('[data-resident-open]');
    expect(listing.height).toBeGreaterThan(0);
    expect(listing.width).toBeGreaterThan(0);

    await screen.shot('session-list');
  });
}, 120_000);

runIf('no screen pushes content off the side of the phone', async () => {
  await deviceStory('no-overflow', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.assertNoOverflow();
    await screen.shot('list');

    await screen.tap('alpha');
    await screen.assertNoOverflow();
    await screen.shot('session');
  });
}, 120_000);

runIf('the composer does not zoom the phone when it takes focus', async () => {
  await deviceStory('composer-font', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');

    // iOS zooms focused fields below 16px and may remain zoomed after blur.
    // Read computed size because either stylesheet or inline rules can set it.
    const size = await screen.computed('textarea', 'font-size');
    expect(parseFloat(size)).toBeGreaterThanOrEqual(16);
  });
}, 120_000);

runIf('sliding to confirm actually stops the resident', async () => {
  await deviceStory('slide-to-stop', async (stack, screen) => {
    const modelId = await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');

    // Scope the target check to Stop: Send renders first, so an unscoped
    // `.slider [data-slider-knob]` selector would measure the wrong control.
    const knob = await screen.box('[data-stop] [data-slider-knob]');
    expect(knob.height).toBeGreaterThanOrEqual(44);

    // The fallback can make sliding work even when pointer capture fails, so
    // observe capture directly. Capture retargets subsequent events to the knob.
    // The document fallback only listens during the capture phase without
    // `stopPropagation` or `preventDefault`, so other hit-tested elements also
    // receive events. A forced-fallback mutation shows that fallback works but
    // cannot establish that the normal Stop path uses capture.
    await screen.page.evaluate(() => {
      const proto = HTMLElement.prototype as unknown as {
        setPointerCapture: (id: number) => void;
      };
      const orig = proto.setPointerCapture;
      (window as unknown as { __captureCalls: boolean[] }).__captureCalls = [];
      proto.setPointerCapture = function (this: HTMLElement, id: number) {
        orig.call(this, id);
        (window as unknown as { __captureCalls: boolean[] }).__captureCalls.push(true);
      };
    });

    await screen.slide('[data-stop]');

    const captureCalls = await screen.page.evaluate(
      () => (window as unknown as { __captureCalls: boolean[] }).__captureCalls,
    );
    expect(captureCalls.length).toBeGreaterThan(0);

    // Require the server registry to confirm stopping, beyond the app's visual response.
    await expect.poll(
      () => stack.registryState(modelId),
      { timeout: 30_000, interval: 250 },
    ).toBe('stopped');

    await screen.shot('after-stop');
  });
}, 180_000);

runIf('a brush across the knob does not stop anything', async () => {
  await deviceStory('slide-threshold', async (stack, screen) => {
    const modelId = await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');

    // A quarter-track drag is below the 0.75 threshold and must not trigger Stop.
    const track = await screen.box('[data-stop]');
    const knob = await screen.box('[data-stop] [data-slider-knob]');
    const y = knob.y + knob.height / 2;
    await screen.page.mouse.move(knob.x + knob.width / 2, y);
    await screen.page.mouse.down();
    await screen.page.mouse.move(track.x + track.width * 0.25, y, { steps: 6 });
    await screen.page.mouse.up();

    await testWindow(2000, 'a brush that stopped anything would have done it in this');
    // Require `running` exactly. Merely excluding `stopped` would also accept
    // an unrelated death reported as `unreachable` or a `handed-off` resident.
    // The `registryState` helper reads the server's current record from disk.
    expect(stack.registryState(modelId)).toBe('running');
  });
}, 180_000);

runIf('a redraw does not destroy what the operator is typing', async () => {
  await deviceStory('typing-survives', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');

    const field = screen.page.locator('.composer .field textarea').first();
    await field.click();
    await field.type('half a thought');

    // Starting beta changes the activity map and rerenders alpha's screen even
    // though beta is not displayed there. Observe `replaceChildren` to require
    // a render before checking draft preservation. Otherwise a missing activity
    // update could leave this test passing without exercising a redraw.
    await screen.page.evaluate(() => {
      const orig = Element.prototype.replaceChildren;
      (window as unknown as { __redraws: number }).__redraws = 0;
      Element.prototype.replaceChildren = function (this: Element, ...nodes: (Node | string)[]) {
        (window as unknown as { __redraws: number }).__redraws += 1;
        return orig.apply(this, nodes);
      };
    });

    // Replacing the root destroys the composer and dismisses the iOS keyboard.
    // The simulator can check preserved text and focus, though not the keyboard itself.
    await stack.startResident('beta');
    await expect.poll(
      () => screen.page.evaluate(() => (window as unknown as { __redraws: number }).__redraws),
      { timeout: 20_000 },
    ).toBeGreaterThan(0);

    expect(await field.inputValue()).toBe('half a thought');
    expect(await screen.page.evaluate(
      () => document.activeElement?.tagName.toLowerCase(),
    )).toBe('textarea');
  });
}, 180_000);

runIf('a tool call in a trace is something you can actually see', async () => {
  await deviceStory('tool-call-visible', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');

    // Request the fixture's `tool_use` through the composer and Send slider so
    // the disclosure comes from the resident trace rather than an injected frame.
    await screen.type('.composer .field textarea', 'use-a-tool please');
    await screen.slide('[data-send]');

    // A disclosure previously rendered as a blank, zero-height strip while
    // existence and handler tests passed.
    const toggle = screen.page.locator('summary').first();
    await toggle.waitFor({ state: 'attached', timeout: 30_000 });
    const box = await screen.box('summary');
    expect(box.height).toBeGreaterThanOrEqual(44);
    expect(box.width).toBeGreaterThan(0);

    await screen.shot('trace-tool-call');
  });
}, 180_000);

runIf('a record with no break opportunity stays inside its own bubble', async () => {
  await deviceStory('unbreakable-record-contained', async (stack, screen) => {
    const modelId = await stack.startResident('alpha');
    // The fixture emits `BEGIN-`, 200,000 copies of `q`, and `-END` to force
    // frame splitting. Seed before subscribing so this checks stored-tail loading
    // rather than live delivery timing. Use the later long-URL reply for
    // representative token-containment measurements.
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-something-enormous');
    await screen.open();
    await screen.tap('alpha');
    await screen.waitForText('BEGIN-', 30_000);

    // The walkthrough checks record delivery. Keep element-overflow coverage
    // here, alongside the line-box check for the representative reply below.
    // The line-box check was shown by mutation to detect the reported overflow.
    await screen.assertNoOverflow();

    // The 200,000-character frame-split fixture exposes engine layout limits.
    // On the development host, contained line boxes still painted outside. In a
    // fresh Ubuntu guest, line boxes also extended outside, partly one q per line.
    // Use the representative reply for line-box containment.
    // Clipping it (`overflow:hidden` on `.tbubble`) hides the overhang and
    // takes real characters with it — the record's `-END` never appears.
    // The giant fixture tests frame splitting, not an ordinary message shape.
    await stack.emitRecord(modelId, 'say-a-long-token');
    await screen.waitForText('storage.example.com', 30_000);

    const token = 'A'.repeat(380);
    const expectedReply = `Fetch it from https://storage.example.com/o/${token}?sig=${token}`;
    const longToken = screen.page.locator('.tbubble').filter({ hasText: expectedReply });
    expect(await longToken.count()).toBe(1);
    expect(await longToken.textContent()).toBe(expectedReply);
    const rowKey = await longToken.evaluate((node) => node.closest('[data-key]')?.getAttribute('data-key'));
    expect(rowKey).toBeTruthy();
    const tokenSelector = `[data-key="${rowKey}"] .tbubble`;
    expect(await screen.count(tokenSelector)).toBe(1);
    const tokenBox = await screen.box(tokenSelector);
    expect(tokenBox.width).toBeGreaterThan(0);
    expect(tokenBox.height).toBeGreaterThan(0);

    // A contained bubble can still paint glyphs outside its box, which
    // `assertNoOverflow` cannot detect. Measure line boxes for a representative
    // signed URL. Checking only `overflow-wrap: anywhere` previously passed
    // without establishing containment.
    await screen.assertTextInsideItsBox(tokenSelector);
    await screen.shot('long-token', { fullPage: false });

    // Keep the geometry assertion primary. The computed property check
    // identifies a regression to `word-break:break-word`, which does not provide
    // the min-content sizing required here.
    const bubbleWrap = await screen.computed(tokenSelector, 'overflow-wrap');
    expect(bubbleWrap).toBe('anywhere');

    await screen.shot('unbreakable-record');
  });
}, 120_000);

runIf('a handoff is marked on the phone, not silently missing', async () => {
  await deviceStory('handoff-marker', async (stack, screen) => {
    const modelId = await stack.startResident('handy');
    await screen.open();
    await screen.tap('handy');
    // Wait for initial rendering before timing the marker. First paint took
    // seconds under load without a writable WebKit shader cache. See `Screen.open`.
    await screen.waitForText('echo: be the handy resident');

    // Use the one-shot CLI handoff path, as in the walkthrough, and check
    // its result through WebKit rendering.
    stack.handoffResident(modelId);
    // Match the lifecycle subtype to check marker delivery independently of
    // label layout. The separate explanation assertion checks its meaning.
    // The one-shot handoff kills the resident, confirms termination, then records
    // the pending trace mark in the registry. The shim socket can close before
    // that registry write, so the socket-close drain can find no pending mark.
    // The reconciliation thread's sliced registry watch must drain the mark
    // promptly. Without it, the marker waited for a full reconciliation pass,
    // measured here at 26.9s. Keep the timeout below `RECONCILE_INTERVAL` to detect
    // loss of the watch, with room for kill, registry write, drain, delivery and
    // WebKit rendering. In-process timing is checked by
    // `crates/tunel-cp/tests/handoff_marker.rs`. This times the conversation mark,
    // not the activity row's state update.
    await screen.waitForSelector('[data-lifecycle="handed_off"]', 5_000);
    // Check the explanation rather than the label: CSS uppercases the label in
    // `innerText`. The explanation tells the operator that subsequent terminal
    // conversation is not recorded here.
    await screen.waitForText('Anything said there is not recorded here', 20_000);

    await screen.tap('Pick up');
    await screen.waitForSelector('[data-lifecycle="picked_up"]', 20_000);

    await screen.shot('handoff-marker');
  });
}, 150_000);

// Use the smallest displayed fixture record number to detect earlier history
// without assuming how many records the message and echo add.
async function earliestRecordNumber(screen: Screen): Promise<number> {
  const body = await screen.text();
  const numbers = [...body.matchAll(/record-(\d+)/g)].map((m) => Number(m[1]));
  if (numbers.length === 0) throw new Error(`no "record-N" text on screen: ${body.slice(0, 600)}`);
  return Math.min(...numbers);
}

runIf('the trace tail stays scrollable after loading earlier records', async () => {
  await deviceStory('trace-scrolls-after-loading', async (stack, screen) => {
    const modelId = await stack.startResident('long');
    // Each `say-a-lot` emits 600 numbered records plus the message and echo.
    // Two calls seed about 1,204 records, compared with 2,768 in the report,
    // without hundreds of individual round trips. Seed before subscribing to
    // avoid measuring live `TraceCache` eviction instead of history loading.
    // Repeated record numbers are sufficient: only the minimum number is compared.
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    await stack.emitRecord(modelId, 'say-a-lot');
    await screen.open();
    await screen.tap('long');
    await screen.waitForText('record-600', 30_000);

    await waitForHistoryReserve(screen, '[data-tail]');
    const earliestBefore = await earliestRecordNumber(screen);
    // Scroll to the oldest drawn row, the top of the rows rather than the top
    // of the pane. Above it is the history spacer's blank reserve. A reader
    // left there is moved to the oldest row once the page lands, which is
    // within the window's first third, so a second page follows. That second
    // page is the window reading on, not part of one page's cost.
    const rebuiltOnLoad = await screen.countRebuilds('[data-tail]', async () => {
      await screen.page.locator('[data-tail]').evaluate((node) => {
        const spacer = node.querySelector('[data-history-spacer]');
        if (!spacer) throw new Error('the trace tail has no [data-history-spacer] to scroll past');
        node.scrollTop = spacer.getBoundingClientRect().height;
        node.dispatchEvent(new Event('scroll'));
      });
      await screen.waitFor(async () => (await earliestRecordNumber(screen)) < earliestBefore,
        'the earlier rows are drawn', 30_000);
    });
    expect(rebuiltOnLoad).toBeGreaterThan(0);
    expect(rebuiltOnLoad).toBeLessThan(110);

    // Count rendered rows rather than stored records. The redraw cost and
    // scroll stability depend on the roughly 200 loaded records after one page.
    const rowCount = await screen.page.$eval(
      '[data-tail]', (el) => el.querySelectorAll('[data-key]').length,
    );
    expect(rowCount).toBeGreaterThan(150);

    // Establish room to scroll upward, away from the top of the rows where
    // the history load leaves the reader.
    await screen.page.$eval('[data-tail]', (el) => { (el as HTMLElement).scrollTop = (el as HTMLElement).scrollHeight; });

    // Keyboard scrolling exercises native engine scrolling, not touch dragging.
    // The `scrollBy` helper waits for animation to settle. Fixed delays previously
    // sampled mid-animation, independently of its focus/blur cycle.
    const beforeScroll = await screen.scrollTop('[data-tail]');
    const afterScroll = await screen.scrollBy('[data-tail]', -600);
    expect(afterScroll).toBeLessThan(beforeScroll);

    // Set a fresh position to separate arrival stability from keyboard-animation
    // timing.
    const readingPosition = await screen.page.$eval('[data-tail]', (el) => {
      const reserve = el.querySelector('[data-history-spacer]')?.getBoundingClientRect().height ?? 0;
      const travel = Math.max(0, el.scrollHeight - el.clientHeight - reserve);
      return Math.round(reserve + travel * 0.4);
    });
    await screen.page.$eval(
      '[data-tail]', (el, top) => { (el as HTMLElement).scrollTop = top; }, readingPosition,
    );
    // Require a stable baseline before comparing arrival positions.
    const scrolledTo = await screen.waitForScrollSettle('[data-tail]');

    // Require a rendered live arrival so stability is checked against an actual update.
    const rebuiltOnArrival = await screen.countRebuilds('[data-tail]', async () => {
      await stack.emitRecord(modelId, 'one more while the reader is scrolled back');
      await screen.waitForText('one more while the reader is scrolled back', 30_000);
    });
    // Compare against the history-load measurement on this screen. A live arrival
    // must update its new rows, not remove and rebuild all `rowCount` existing rows.
    expect(rebuiltOnArrival).toBeGreaterThan(0);
    expect(rebuiltOnArrival).toBeLessThan(10);
    expect(rebuiltOnArrival).toBeLessThan(rowCount);
    await screen.shot('after-live-record-while-scrolled-back');

    // An appended record changes nothing above the viewport, so the reading
    // position must remain within a few pixels. Checking only a positive offset
    // would also accept repinning to the new bottom.
    const settleTolerancePx = 5;
    expect(Math.abs((await screen.scrollTop('[data-tail]')) - scrolledTo)).toBeLessThanOrEqual(settleTolerancePx);
    // Check for delayed displacement as well as the first settled reading:
    // the report was that the trace behaved "as a unit".
    await testWindow(500, 'a scroll that snapped away after settling would have moved in this');
    expect(Math.abs((await screen.scrollTop('[data-tail]')) - scrolledTo)).toBeLessThanOrEqual(settleTolerancePx);

    // Require an overflowing scroll box after the update. Computed overflow
    // alone would still pass if the pane had collapsed.
    expect(await screen.computed('[data-tail]', 'overflow-y')).toBe('auto');
    const metrics = await screen.page.$eval('[data-tail]', (el) => ({
      scrollHeight: (el as HTMLElement).scrollHeight,
      clientHeight: (el as HTMLElement).clientHeight,
    }));
    expect(metrics.scrollHeight).toBeGreaterThan(metrics.clientHeight);
    // A collapsed client height makes the overflow inequality easier to satisfy.
    // Require a substantial client height independently.
    expect(metrics.clientHeight).toBeGreaterThan(200);

    await screen.shot('after-scroll-back');
  });
}, 180_000);

runIf('a record arriving costs one row, not the whole conversation', async () => {
  await deviceStory('one-record-one-row', async (stack, screen) => {
    const modelId = await stack.startResident('costly');
    // Seed 600 numbered records with one request before subscribing. Hundreds
    // of individual live requests would also produce operator records and cross
    // the cache capacity, measuring eviction rather than redraw cost.
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    await screen.open();
    await screen.tap('costly');
    // Wait for the newest fixture record to establish tail delivery, beyond
    // merely opening the session screen.
    await screen.waitForText('record-600', 30_000);

    // Measure the row count rather than assuming `OPEN_TAIL`: removing and
    // re-adding the tail costs mutations proportional to that count. Retain DOM
    // references on the page so an identical rebuild cannot pass the identity
    // check. Node cannot retain the page's DOM objects.
    const rowsOnScreen = await screen.page.evaluate(() => {
      const rows = Array.from(document.querySelectorAll('[data-tail] > [data-key]'));
      (window as unknown as { __marked: Element[] }).__marked = rows;
      return rows.length;
    });
    expect(rowsOnScreen).toBeGreaterThan(50);

    const rebuilt = await screen.countRebuilds('[data-tail]', async () => {
      await stack.emitRecord(modelId, 'just one more');
      await screen.waitForText('just one more', 30_000);
    });

    // A relative ceiling could accept a cheaper full redraw. This message adds
    // the operator record and echo, so allow only their rows and nearby markers
    // under a fixed ceiling independent of conversation size.
    expect(rebuilt).toBeGreaterThan(0);
    expect(rebuilt).toBeLessThan(10);

    // Require existing node identities. Mutation counts cannot distinguish
    // appending two rows from replacing two existing rows, which can close
    // expanded disclosures or interrupt taps.
    const survived = await screen.page.evaluate(() => {
      const tail = document.querySelector('[data-tail]') as HTMLElement;
      const marked = (window as unknown as { __marked?: Element[] }).__marked ?? [];
      return marked.filter((n) => n.isConnected && n.parentElement === tail).length;
    });
    expect(survived).toBe(rowsOnScreen);
  });
}, 180_000);

runIf('the trace tail can be scrolled and its rebuilds counted', async () => {
  await deviceStory('screen-can-scroll', async (stack, screen) => {
    const modelId = await stack.startResident('scrolly');
    await screen.open();
    await screen.tap('scrolly');
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 60; i++) await stack.emitRecord(modelId, `line ${i}`);
    // The operator record can arrive before the harness reply.
    await screen.waitForText('echo: line 59', 30_000);
    await screen.nextFrame();

    // Position at the bottom to provide upward scroll room. The keyboard scroll
    // then measures movement rather than fixture placement.
    const before = await screen.page.$eval('[data-tail]', (el) => {
      const tail = el as HTMLElement;
      tail.scrollTop = tail.scrollHeight;
      return tail.scrollTop;
    });
    expect(before).toBeGreaterThan(0);
    await screen.scrollBy('[data-tail]', -400);
    // WebKit can report two equal positions before the keyboard-scroll animation
    // starts. Poll for subsequent movement rather than treating that early pair
    // as the final position. The `viewport.test.ts` story polls for movement
    // for the same reason.
    await expect
      .poll(() => screen.scrollTop('[data-tail]'), { timeout: 5_000, interval: 100 })
      .toBeLessThan(before);

    const rebuilt = await screen.countRebuilds('[data-tail]', async () => {
      await stack.emitRecord(modelId, 'one more');
      await screen.waitForText('one more', 30_000);
    });
    // Require a nonzero mutation count to establish that arrival was observed,
    // then cap it independently of existing row count. The expensive full-redraw
    // comparison remains in `trace-scrolls-after-loading`, where history loading
    // still rebuilds the tail.
    // This used to read `toBeGreaterThan(60)`, checking the redraw the tail
    // performed then — `replaceChildren()` on every arriving record — and it
    // is the assertion that failed when appending replaced it.
    expect(rebuilt).toBeGreaterThan(0);
    expect(rebuilt).toBeLessThan(10);
  });
}, 180_000);

runIf('a command refused with no session to name collects at the top of the list', async () => {
  await deviceStory('refused-commands', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();
    await screen.page.getByText('alpha', { exact: false }).first().waitFor({ timeout: ACTION_TIMEOUT });

    // Send a signed launch whose `create` value is a string instead of a boolean
    // from a second enrolled device. It must fail with `wrong_type`. A launch
    // names no session, so its refusal belongs on the landing, not in a conversation.
    const conn = new Conn({
      keys: generateDeviceKeys(),
      cache: new TraceCache(4),
      connect: () => wsTransport(stack.wsUrl),
    });
    try {
      await conn.pair({
        token: stack.token(),
        server_pub_hex: stack.serverPubHex,
        ca_fingerprint: '',
        ws_url: stack.wsUrl,
        wg_endpoint: '',
        wg_subnet_base: '10.7.0',
      });
      conn.sendLaunch(path.join(stack.dir, 'work', 'nowhere'), 'yes' as unknown as boolean,
        'claude-code', 'Invalid launch', false);

      // Wait on the entry. CSS uppercases the heading in `innerText`, so check
      // its original wording through `textContent` separately.
      await screen.waitForText('Launch refused \u00b7');
      expect(await screen.page.locator('[data-refusals-heading]').textContent())
        .toBe('1 command refused');

      // Check visible text before opening the disclosure. Hidden DOM text
      // does not establish that the operator can read it.
      expect(await screen.text()).not.toContain('Launch was refused. It was not understood.');

      // The `summary` element is included by `assertTargets`. A generic clickable
      // `div` would be omitted unless explicitly marked for measurement.
      const target = await screen.box('[data-refusal] summary');
      expect(target.height).toBeGreaterThanOrEqual(44);

      // DOM order does not establish vertical placement.
      const row = await screen.box('[data-resident]');
      expect(target.y).toBeLessThan(row.y);

      await screen.assertNoOverflow();
      await screen.shot('refused-collected');

      // Require the tap to reveal the reason, beyond existence and handler checks.
      await screen.tap('Launch refused ·');
      await screen.waitForText('Launch was refused. It was not understood.');
      await screen.shot('refused-reason');

      // Activity-map updates rerender the landing. Rebuilding an open `details`
      // node was measured to close the reason while the operator was reading it.
      const modelId = await stack.startResident('beta');
      await stack.waitForResidentSession(modelId);
      for (let i = 0; i < 3; i++) await stack.emitRecord(modelId, `line ${i}`);
      await screen.waitForText('beta');
      expect(await screen.text()).toContain('Launch was refused. It was not understood.');

      await screen.assertNoOverflow();
      expect(await screen.text()).toContain('alpha');
    } finally {
      conn.dispose();
    }
  });
}, 180_000);
