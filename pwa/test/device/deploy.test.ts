// These WebKit stories measure deploy cards and the Settings enrolment control
// against the walkthrough’s real `tunneld`/`tunel-cp` stack and fake updater.
// The jsdom walkthrough checks integration but reports zero geometry and does
// not implement pointer capture.
//
// The stories check the card summary at first reading, and the target count,
// serial and full hash after opening the summary line's disclosure. Slide-then-PIN approval must take pointer
// capture before authorizing a root install, and enrolment must start closed.
// Author `display:flex` rules on `.deployenroll-panel` and
// `.deployenroll-fingerprint` can override the UA `[hidden]{display:none}`
// rule regardless of specificity. Checking only an opened panel misses that
// failure.
//
// A pass is confirmed in simulator (WebKit, iPhone or iPad metrics). Safe-area
// insets, Web Push and the real iOS keyboard remain outside this harness. See
// `README.md`.
import { test, expect, afterEach } from 'vitest';
import { createHash, generateKeyPairSync } from 'node:crypto';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Vitest can time out while `deviceStory` is still awaiting and cannot run its
// `finally`. This hook stops `tunneld`, `tunel-cp` and the fake updater on
// that path. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** Enrolment is a prerequisite for approval: an empty pinned-signer set rejects
 * every `deploy_response`. This uses WebKit fields and the fake updater’s
 * fingerprint response, like the jsdom `enrolDeployKey` in
 * `test/walkthrough/stories-deploy.test.ts`.
 *
 * The Settings control must preserve a half-typed PIN across list updates.
 * Return to the list after enrolment because deploy cards wait there while
 * Settings is open, rather than interrupting PIN entry. */
async function enrolDeployKey(screen: Screen, pin: string): Promise<string> {
  await screen.waitForSelector('[data-open-settings]');
  // Use a selector because the gear has an aria-label but no visible text for
  // `screen.tap`.
  await screen.page.locator('[data-open-settings]').first().tap();
  await screen.waitForSelector('[data-deploy-enroll-toggle]');
  // Weekly limits place this control below the fold at iPhone 11 metrics. Scroll
  // before the coordinate hit check.
  await screen.page.getByText('Set up deploy key').first().scrollIntoViewIfNeeded();
  await screen.tap('Set up deploy key');
  await screen.waitForSelector('[data-deploy-enroll-pin]');
  await screen.type('[data-deploy-enroll-pin]', pin);
  await screen.type('[data-deploy-enroll-pin2]', pin);
  // The Conversation group places this action below the fold at iPhone 11
  // metrics. Scroll before the coordinate hit check.
  await screen.page.getByText('Create key').first().scrollIntoViewIfNeeded();
  await screen.tap('Create key');
  await screen.page.waitForFunction(
    () => {
      const el = document.querySelector('[data-deploy-enroll-fp-value]');
      return !!(el && el.textContent && el.textContent.trim().length > 0);
    },
    undefined,
    { timeout: ACTION_TIMEOUT },
  );
  // Read the fingerprint before navigating away from Settings, which removes its
  // element.
  const fingerprint =
    (await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim();
  await screen.page.locator('[data-settings-back]').first().tap();
  await screen.waitForSelector('[data-open-settings]');
  return fingerprint;
}


for (const [label, story, device] of [
  ['the phone', 'deploy-card-fits', undefined],
  ['an iPad', 'deploy-card-fits-ipad', 'iPad (gen 7)'],
] as const) runIf(`a staged card fits ${label}, and its first reading is legible`, async () => {
  await deviceStory(story, async (stack, screen) => {
    // Stage before opening to exercise the `update` backlog subscription, as
    // `deploy-from-bed` does in the jsdom walkthrough. This also avoids racing a
    // live publish against the first render.
    const { requestId, serial } = await stack.stageDeployCard({
      claimed_commit: 'cafefeed000',
      claimed_summary: 'a claim long enough to be worth reading, not a placeholder word',
    });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    await screen.open();
    await screen.waitForSelector(`[data-deploy-request="${requestId}"]`);
    await screen.assertNoOverflow();

    // Every slider shares `.slider-knob` in `app.css`, including Stop, kill switch
    // and Send. A recorded reduction to 24px failed this WebKit size check.
    // jsdom cannot measure that mutation.
    const knob = await screen.box('[data-deploy-slide] [data-slider-knob]');
    expect(knob.height, 'the deploy slide knob is a finger target').toBeGreaterThanOrEqual(44);
    expect(knob.width, 'the deploy slide knob is a finger target').toBeGreaterThanOrEqual(44);

    // Closed `<details>` children remain in the DOM without layout boxes. Check
    // the first-reading fields with details closed so DOM presence alone cannot
    // pass.
    const viewport = screen.page.viewportSize()!;
    for (const selector of ['[data-deploy-claimed-summary]', '[data-deploy-consequence]']) {
      const box = await screen.box(selector);
      expect(box.x, `${selector} sits inside the phone`).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width, `${selector} sits inside the phone`).toBeLessThanOrEqual(viewport.width + 0.5);
    }
    await screen.assertTextInsideItsBox('[data-deploy-claimed]');
    await screen.assertTextInsideItsBox('[data-deploy-consequence]');
    // The fake updater omits `watchdog`, reproducing a server without automatic
    // rollback.
    expect(await screen.page.locator('[data-deploy-consequence]').first().innerText())
      .toBe('Restarts Tunel. No automatic rollback on this computer.');
    expect(await screen.page.locator('[data-deploy-unverified]').count()).toBe(0);
    
    expect(await screen.page.locator('[data-deploy-details]').first().evaluate((d) => (d as HTMLDetailsElement).open),
      'the facts start closed').toBe(false);
    const FACTS = '[data-deploy-details] [data-unfold-text]';
    expect(await screen.page.locator(FACTS).first().isVisible(),
      'the hash and target count are not drawn while the facts are closed').toBe(false);
    await screen.shot('card-on-list');
    await screen.page.locator('[data-deploy-details] summary').first().tap();
    // The full hash, the target count and the serial are lines of the opened
    // facts, written as text for the resident.
    const facts = (await screen.page.locator(FACTS).first().innerText()).split('\n');
    expect(facts.find((l) => l.startsWith('Bundle ')), 'quarantine\'s own full hash, not a placeholder')
      .toMatch(/^Bundle [0-9a-f]{64}$/);
    expect(facts.find((l) => l.startsWith('Total '))).toMatch(/^Total \d+ targets? · /);
    expect(facts).toContain(`Serial ${serial}`);
    expect(facts).toContain('cafefeed000');
    const factsBox = await screen.box(FACTS);
    expect(factsBox.x + factsBox.width, 'the facts sit inside the phone').toBeLessThanOrEqual(viewport.width + 0.5);
    await screen.assertNoOverflow();
    await screen.assertTextInsideItsBox(FACTS);
    const summaryBox = await screen.box('[data-deploy-details] summary');
    expect(summaryBox.height, 'the disclosure is a finger target').toBeGreaterThanOrEqual(44);
    await screen.shot('card-details-open');
  }, {}, device ? { device } : {});
}, 60_000);


runIf('the deploy-enrolment panel starts closed, not merely emptied', async () => {
  await deviceStory('deploy-enroll-closed', async (stack, screen) => {
    await screen.open();
    await screen.waitForSelector('[data-open-settings]');
    // Use a selector because the icon-only gear has no visible text for
    // `screen.tap`.
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-deploy-enroll]');

    // Check before opening the control. The hidden attribute alone can pass while
    // author CSS still lays the panel out as `display:flex`. A closed panel and
    // fingerprint block must have no box.
    await expect(screen.box('[data-deploy-enroll-panel]'), 'the enrolment panel starts closed').rejects.toThrow();
    await expect(
      screen.box('[data-deploy-enroll-fingerprint]'),
      'the fingerprint block starts closed',
    ).rejects.toThrow();
    expect(await screen.computed('[data-deploy-enroll-panel]', 'display')).toBe('none');

    await screen.assertNoOverflow();
    await screen.shot('settings-enroll-closed');

    // A panel that never opens would also pass the closed-state checks.
    await screen.page.getByText('Set up deploy key').first().scrollIntoViewIfNeeded();
    await screen.tap('Set up deploy key');
    await screen.waitForSelector('[data-deploy-enroll-pin]');
    const panelBox = await screen.box('[data-deploy-enroll-panel]');
    expect(panelBox.height, 'the panel actually opens on tap').toBeGreaterThan(0);
    await screen.assertNoOverflow();
    await screen.shot('masthead-open');
  });
}, 60_000);

runIf('the deploy slide takes real pointer capture, and a real approval installs', async () => {
  await deviceStory('deploy-approve-gesture', async (stack, screen) => {
    await screen.open();

    await enrolDeployKey(screen, '4242');

    const { requestId } = await stack.stageDeployCard({ claimed_commit: 'abc123ef' });
    await screen.waitForSelector(`[data-deploy-request="${requestId}"]`);

    // The document-level fallback can make the gesture succeed without pointer
    // capture. Spy on capture as well as checking the outcome, as the stop-slider
    // story does.
    await screen.page.evaluate(() => {
      const proto = HTMLElement.prototype as unknown as { setPointerCapture: (id: number) => void };
      const orig = proto.setPointerCapture;
      (window as unknown as { __captureCalls: number[] }).__captureCalls = [];
      proto.setPointerCapture = function (this: HTMLElement, id: number) {
        orig.call(this, id);
        (window as unknown as { __captureCalls: number[] }).__captureCalls.push(id);
      };
    });

    await screen.slide('[data-deploy-slide]');

    const captureCalls = await screen.page.evaluate(
      () => (window as unknown as { __captureCalls: number[] }).__captureCalls,
    );
    expect(captureCalls.length, 'the deploy slide took real pointer capture').toBeGreaterThan(0);

    await screen.waitForSelector('[data-deploy-pin]:not([disabled])');

    // Below 16px, iOS Safari zooms into a focused field and does not zoom back out
    // on blur. The deploy PIN shares the `.field input` font rule with the
    // composer.
    const fontSize = await screen.computed('[data-deploy-pin]', 'font-size');
    expect(parseFloat(fontSize), 'the deploy PIN field must not zoom iOS').toBeGreaterThanOrEqual(16);

    await screen.type('[data-deploy-pin]', '4242');
    // The confirm arrow sits inside the PIN box and is a finger target.
    const go = await screen.box('[data-deploy-submit]');
    expect(go.height, 'the confirm arrow is a finger target').toBeGreaterThanOrEqual(44);
    expect(go.width, 'the confirm arrow is a finger target').toBeGreaterThanOrEqual(44);
    await screen.page.touchscreen.tap(go.x + go.width / 2, go.y + go.height / 2);

    // The fake updater reports installed only after Node’s `crypto.verify` accepts
    // the signature sent through the real link. That verifier is independent of
    // the device’s noble implementation and production’s Rust ed25519-dalek. See
    // `fixtures/fake-updater.mjs`.
    await screen.waitForSelector('[data-deploy-result="installed"]', 30_000);
    expect(await screen.text()).toContain('Deploy installed');
    await screen.assertNoOverflow();
    await screen.shot('card-approved');
  });
}, 90_000);

// Measure deploy-key setup at iPhone and iPad metrics, including reloads
// before Done and before the server echoes the key. Each white box must span
// its containing column, and screenshots record each step.

async function fullWidth(screen: Screen, column: string, boxes: string[]): Promise<void> {
  const measured = await screen.page.evaluate(([col, sels]) => {
    const c = document.querySelector(col as string) as HTMLElement;
    const cs = getComputedStyle(c);
    const inner = c.getBoundingClientRect().width - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight)
      - parseFloat(cs.borderLeftWidth) - parseFloat(cs.borderRightWidth);
    return (sels as string[]).map((s) => {
      const e = document.querySelector(s) as HTMLElement | null;
      return [s, inner, e ? parseFloat(getComputedStyle(e).width) : -1] as const;
    });
  }, [column, boxes] as const);
  for (const [sel, inner, w] of measured) {
    expect(Math.abs(w - inner), `${sel} is the column's width (${w} in ${inner})`).toBeLessThanOrEqual(0.5);
  }
}

const GROUP = '[data-settings-group="deploy-key"]';
const PANEL = '[data-deploy-enroll-panel]';

async function openSettingsAtKey(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-settings]');
  await screen.page.locator('[data-open-settings]').first().tap();
  await screen.waitForSelector('[data-deploy-enroll-toggle]');
  await screen.page.locator(GROUP).first().scrollIntoViewIfNeeded();
}

for (const [label, suffix, device] of [
  ['the phone', '', undefined],
  ['an iPad', '-ipad', 'iPad (gen 7)'],
] as const) runIf(`the deploy key is set up from Settings on ${label}, and a reload lands on the same step`, async () => {
  await deviceStory(`deploy-key-setup${suffix}`, async (_stack, screen) => {
    await screen.open();
    await openSettingsAtKey(screen);

    expect(await screen.page.locator('[data-deploy-key-status]').first().innerText()).toBe('No deploy key on this device.');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', '[data-deploy-enroll-hint] .codebox']);
    await screen.assertNoOverflow();
    await screen.shot('k7-no-key', { of: GROUP });

    await screen.tap('Set up deploy key');
    await screen.waitForSelector('[data-deploy-enroll-pin]');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await screen.type('[data-deploy-enroll-pin]', '2468');
    await screen.type('[data-deploy-enroll-pin2]', '2468');
    expect(parseFloat(await screen.computed('[data-deploy-enroll-pin]', 'font-size'))).toBeGreaterThanOrEqual(16);
    await screen.shot('k1-pin-form', { of: GROUP });
    await screen.page.getByText('Create key').first().scrollIntoViewIfNeeded();
    await screen.tap('Create key');

    await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
    const fp = (await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim();
    expect(fp).toMatch(/^[0-9a-f]{8}$/);
    expect(await screen.page.locator('[data-deploy-enroll-pin]').first().inputValue()).toBe('');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await fullWidth(screen, PANEL, ['[data-deploy-enroll-fp-value]', '[data-deploy-enroll-done]']);
    expect(await screen.computed('[data-deploy-enroll-fp-value]', 'white-space')).toBe('pre');
    await screen.assertNoOverflow();
    await screen.shot('k4-fingerprint', { of: GROUP });

    await screen.reload();
    await openSettingsAtKey(screen);
    await screen.waitForSelector('[data-deploy-enroll-fp-value]');
    expect((await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim()).toBe(fp);

    await screen.tap('Done');
    await screen.waitForText('Deploy key set up on this device.');
    expect(await screen.page.locator('[data-deploy-enroll-toggle]').first().innerText()).toBe('Replace key');
    await screen.shot('k8-set-up', { of: GROUP });
    await screen.reload();
    await openSettingsAtKey(screen);
    await screen.waitForText('Deploy key set up on this device.');
    expect(await screen.page.locator('[data-deploy-enroll-fp-value]').count()).toBe(0);
  }, {}, device ? { device } : {});
}, 90_000);

for (const [label, suffix, device] of [
  ['the phone', '', undefined],
  ['an iPad', '-ipad', 'iPad (gen 7)'],
] as const) runIf(`a key the server never echoed is offered again after a reload on ${label} (K5)`, async () => {
  await deviceStory(`deploy-key-unsent${suffix}`, async (_stack, screen) => {
    await screen.open();
    // Seed `sent: false` between storage save and the server echo, then reload to
    // exercise recovery of an unsent key.
    const pub = (generateKeyPairSync('ed25519').publicKey.export({ format: 'der', type: 'spki' }) as Buffer)
      .subarray(-32).toString('hex');
    const expected = createHash('sha256').update(pub).digest('hex').slice(0, 8);
    await screen.page.evaluate(async (publicHex) => {
      const db = await new Promise<IDBDatabase>((resolve, reject) => {
        const req = indexedDB.open('tunel', 1);
        req.onsuccess = () => resolve(req.result); req.onerror = () => reject(req.error);
      });
      await new Promise<void>((resolve, reject) => {
        const tx = db.transaction('keys', 'readwrite');
        const request = tx.objectStore('keys').put({
          salt: '00'.repeat(16), nonce: '11'.repeat(12), ciphertext: 'AAAA',
          argon2: { t: 2, m: 19456, p: 1, dkLen: 32 }, public_hex: publicHex, sent: false, done: false,
        }, 'deploy');
        const writeError = () => request.error ?? tx.error ?? new Error('IndexedDB seed transaction failed');
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(writeError());
        tx.onabort = () => reject(writeError());
      });
      db.close();
    }, pub);
    await screen.reload();
    await openSettingsAtKey(screen);

    await screen.waitForText('The key is not on the computer yet.');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await fullWidth(screen, PANEL, ['[data-deploy-enroll-resend]']);
    await screen.assertNoOverflow();
    await screen.shot('k5-not-sent', { of: GROUP });

    // Comparing with the stored public key’s fingerprint detects generating a
    // replacement instead of resending the key.
    await screen.tap('Send again');
    await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
    expect((await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim()).toBe(expected);
    await screen.shot('k5-sent-k4', { of: GROUP });
  }, {}, device ? { device } : {});
}, 90_000);
