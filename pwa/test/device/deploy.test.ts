// The deploy card and the masthead enrolment control, measured — real WebKit
// at real iPhone metrics, against the same real `tunneld`/`tunel-cp`/fake-
// updater stack `test/walkthrough/stories-deploy.test.ts` already proves is
// wired. That file runs in jsdom, which reports zero for every geometric
// measurement and implements neither `PointerEvent` nor `setPointerCapture`
// — so three things about this feature have never been checked anywhere
// else in this repository:
//
//   1. that the card and the masthead control actually fit a real iPhone —
//      no horizontal overflow, and the three fields the smaller-card
//      decision leaned on (the full hash, the serial, the stager's
//      summary, shown plainly) are on screen and not clipped, not just
//      present in the DOM;
//   2. that the slide-then-PIN approve gesture — the one departure from
//      "cards are tapped, not slid" (`views/deploy.ts`'s own module comment),
//      because this is the highest-consequence tap in the app: it installs
//      software as root — actually takes real pointer capture, not the
//      document-level fallback every jsdom slide test in this repository
//      exercises instead;
//   3. that the masthead's enrolment control starts closed. A Critical this
//      round was exactly this: `.deployenroll-panel` and
//      `.deployenroll-fingerprint` set `display:flex` as author rules, which
//      the UA stylesheet's `[hidden]{display:none}` loses to regardless of
//      specificity, so the PIN panel sat open on every session list before
//      the control was ever tapped. Both `check:targets` scenarios that
//      existed before the fix opened the panel before looking, so neither
//      ever rendered the closed state in a real browser — see `deploy-enroll-
//      closed` below, which deliberately looks before touching anything.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is
// not `confirmed on device` — see `README.md` in this directory for what
// this layer still cannot see (safe-area insets, Web Push, the real iOS
// keyboard).
import { test, expect, afterEach } from 'vitest';
import { createHash, generateKeyPairSync } from 'node:crypto';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and the fake updater on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** Runs the enrolment ceremony the way a thumb does: open Settings, open the
 *  panel, type the PIN twice with real WebKit fields, submit, wait for the
 *  fingerprint the fake updater answers with.
 *
 *  The gear is the first tap. The control used to sit in the session list's
 *  masthead and moved to a screen of its own, because a panel with two PIN
 *  fields hanging off the corner of a list that redraws every few seconds is
 *  where a half-typed PIN goes to die.
 *
 *  It leaves the operator on the list, not in Settings — a deploy card lands on
 *  the list, and a card that arrives while Settings is open waits until they
 *  come back. That is deliberate: the panel behind it holds a PIN, and yanking
 *  the screen out from under one is the failure this control is arranged to
 *  avoid. Mirrors
 *  `enrolDeployKey` in `test/walkthrough/stories-deploy.test.ts`'s jsdom
 *  version, but through Playwright — an approve card is refused by design
 *  until a device holds a key (`deploy-identity.ts`'s own module doc: an
 *  empty set of pinned signers refuses every `deploy_response`), so this is
 *  a prerequisite for the approve story below, not a story in its own right. */
async function enrolDeployKey(screen: Screen, pin: string): Promise<string> {
  await screen.waitForSelector('[data-open-settings]');
  // By selector, not by text: the gear is icon-only with an aria-label, and
  // `screen.tap` matches visible text.
  await screen.page.locator('[data-open-settings]').first().tap();
  await screen.waitForSelector('[data-deploy-enroll-toggle]');
  // Below the fold at iPhone 11 metrics once Settings carries Weekly limits
  // above the deploy key: scrolled to, as a thumb would, before the hit check.
  await screen.page.getByText('Set up deploy key').first().scrollIntoViewIfNeeded();
  await screen.tap('Set up deploy key');
  await screen.waitForSelector('[data-deploy-enroll-pin]');
  await screen.type('[data-deploy-enroll-pin]', pin);
  await screen.type('[data-deploy-enroll-pin2]', pin);
  // Below the fold at iPhone 11 metrics once Settings carries the
  // Conversation group above the deploy key: the document scrolls, as an
  // operator's thumb would, and the hit check then runs on what is on screen.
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
  // Read before leaving: the fingerprint is drawn on the settings screen, and
  // navigating away first would look for it where it no longer is.
  const fingerprint =
    (await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim();
  // Back to the list, which is where a deploy card lands.
  await screen.page.locator('[data-settings-back]').first().tap();
  await screen.waitForSelector('[data-open-settings]');
  return fingerprint;
}

/* ---------------------------------------------------------------------------
 * The card, on the session list it is drawn above — fits the phone, and its
 * non-negotiable fields are the ones actually on screen.
 * ------------------------------------------------------------------------- */

// The same story at iPhone metrics and at Playwright's own iPad descriptor.
for (const [label, story, device] of [
  ['the phone', 'deploy-card-fits', undefined],
  ['an iPad', 'deploy-card-fits-ipad', 'iPad (gen 7)'],
] as const) runIf(`a staged card fits ${label}, and its first reading is legible`, async () => {
  await deviceStory(story, async (stack, screen) => {
    // Staged before the phone opens — `deploy-from-bed`'s own footing in the
    // jsdom walkthrough, the case the `update` channel's backlog subscribe
    // exists for — and incidentally the simplest way to have a card already
    // on screen the instant the list first renders, rather than racing a
    // live publish against `screen.open()`.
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

    // The slide knob is a finger target on the identical footing as the stop
    // slider's own (`stories.test.ts`'s `slide-to-stop`): `.slider-knob` in
    // app.css is one rule shared by every slider in the app, so this is also
    // what the kill switch and the composer's Send knob are measured
    // against. Mutating it to 24px in app.css is the failing-state check
    // this story is written to catch — jsdom cannot see it at all, because
    // it reports zero for every geometric measurement regardless of what the
    // stylesheet says.
    const knob = await screen.box('[data-deploy-slide] [data-slider-knob]');
    expect(knob.height, 'the deploy slide knob is a finger target').toBeGreaterThanOrEqual(44);
    expect(knob.width, 'the deploy slide knob is a finger target').toBeGreaterThanOrEqual(44);

    // The short card's first reading is on screen, in WebKit, with the audit
    // facts closed behind one disclosure. Present in the DOM is not enough: a
    // closed `<details>` keeps its children in the tree and gives them no box.
    const viewport = screen.page.viewportSize()!;
    for (const selector of ['[data-deploy-claimed-summary]', '[data-deploy-inventory]', '[data-deploy-serial-value]',
      '[data-deploy-consequence]']) {
      const box = await screen.box(selector);
      expect(box.x, `${selector} sits inside the phone`).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width, `${selector} sits inside the phone`).toBeLessThanOrEqual(viewport.width + 0.5);
    }
    await screen.assertTextInsideItsBox('[data-deploy-claimed]');
    await screen.assertTextInsideItsBox('[data-deploy-consequence]');
    expect(await screen.text()).toContain(String(serial));
    // The fake updater is an old one that sends no `watchdog` flag.
    expect(await screen.page.locator('[data-deploy-consequence]').first().innerText())
      .toBe('Restarts Tunel. No automatic rollback on this server.');
    expect(await screen.page.locator('[data-deploy-inventory]').first().innerText()).toMatch(/^\d+ targets? · /);
    // The summary carries no label saying it is claimed or unverified.
    expect(await screen.page.locator('[data-deploy-unverified]').count()).toBe(0);
    
    // Closed: the hash has no box. Then opened by a tap, as a thumb would, and
    // the hash is on screen and fits.
    expect(await screen.page.locator('[data-deploy-details]').first().evaluate((d) => (d as HTMLDetailsElement).open),
      'the details start closed').toBe(false);
    expect(await screen.page.locator('[data-deploy-hash-full]').first().isVisible(),
      'the hash is not drawn while the details are closed').toBe(false);
    await screen.shot('card-on-list');
    await screen.page.locator('[data-deploy-details] summary').first().tap();
    const hashBox = await screen.box('[data-deploy-hash-full]');
    expect(hashBox.x + hashBox.width, 'the hash sits inside the phone').toBeLessThanOrEqual(viewport.width + 0.5);
    await screen.assertNoOverflow();
    await screen.assertTextInsideItsBox('[data-deploy-hash-full]');
    const summaryBox = await screen.box('[data-deploy-details] summary');
    expect(summaryBox.height, 'the disclosure is a finger target').toBeGreaterThanOrEqual(44);
    const fullHash = await screen.page.locator('[data-deploy-hash-full]').first().innerText();
    expect(fullHash, 'quarantine\'s own full hash, not a placeholder').toMatch(/^[0-9a-f]{64}$/);
    expect(await screen.page.locator('[data-deploy-claimed-commit]').first().innerText()).toContain('cafefeed000');
    await screen.shot('card-details-open');
  }, {}, device ? { device } : {});
}, 60_000);

/* ---------------------------------------------------------------------------
 * The masthead's enrolment control — closed by default, and still able to
 * open. The regression guard for the Critical this round: see the module
 * comment above for what broke and why nothing before this layer saw it.
 * ------------------------------------------------------------------------- */

runIf('the deploy-enrolment panel starts closed, not merely emptied', async () => {
  await deviceStory('deploy-enroll-closed', async (stack, screen) => {
    await screen.open();
    // Through the gear: this control lives on the settings screen now, not in
    // the session list's masthead.
    await screen.waitForSelector('[data-open-settings]');
    // By selector, not by text: `screen.tap` matches visible text and the gear
    // is icon-only with an aria-label. Same idiom the folder button uses in
    // `files.test.ts`.
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-deploy-enroll]');

    // Deliberately the first thing this story looks at, before anything
    // touches the control: `box()` throws when an element has no box at all
    // (`display:none` collapses it to nothing), which is the state a closed
    // panel and a closed fingerprint block must actually be in. Before the
    // fix, `panel.hidden = true` still computed `display:flex` — the boolean
    // attribute was set correctly and the box was there anyway.
    await expect(screen.box('[data-deploy-enroll-panel]'), 'the enrolment panel starts closed').rejects.toThrow();
    await expect(
      screen.box('[data-deploy-enroll-fingerprint]'),
      'the fingerprint block starts closed',
    ).rejects.toThrow();
    expect(await screen.computed('[data-deploy-enroll-panel]', 'display')).toBe('none');

    await screen.assertNoOverflow();
    await screen.shot('settings-enroll-closed');

    // Closed by default is not the same claim as inert: the control has to
    // still open when asked.
    await screen.page.getByText('Set up deploy key').first().scrollIntoViewIfNeeded();
    await screen.tap('Set up deploy key');
    await screen.waitForSelector('[data-deploy-enroll-pin]');
    const panelBox = await screen.box('[data-deploy-enroll-panel]');
    expect(panelBox.height, 'the panel actually opens on tap').toBeGreaterThan(0);
    await screen.assertNoOverflow();
    await screen.shot('masthead-open');
  });
}, 60_000);

/* ---------------------------------------------------------------------------
 * The gesture jsdom cannot run: real pointer capture on the one slider that
 * authorizes installing software as root, followed by a genuine approval
 * settling against the fake updater's own independent ed25519 verification.
 * ------------------------------------------------------------------------- */

runIf('the deploy slide takes real pointer capture, and a real approval installs', async () => {
  await deviceStory('deploy-approve-gesture', async (stack, screen) => {
    await screen.open();

    await enrolDeployKey(screen, '4242');

    const { requestId } = await stack.stageDeployCard({ claimed_commit: 'abc123ef' });
    await screen.waitForSelector(`[data-deploy-request="${requestId}"]`);

    // Spying on `setPointerCapture` is normally the wrong instinct — an
    // implementation detail a behavioural test should not care about. It
    // earns its place the same way it does for the stop slider
    // (`stories.test.ts`'s `slide-to-stop`): the document-level fallback
    // silently covers for a capture that never happened, so a regression to
    // it changes nothing observable about the gesture on its own, and this
    // is the only slider in the app that authorizes installing software as
    // root.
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

    // Below 16px, iOS Safari zooms the page into a focused field and does
    // not zoom back out once it blurs — the same rule the composer's own
    // font already carries (`app.css`'s `.field input`, which the PIN field
    // shares). This is the field the operator types the highest-consequence
    // PIN in this app into.
    const fontSize = await screen.computed('[data-deploy-pin]', 'font-size');
    expect(parseFloat(fontSize), 'the deploy PIN field must not zoom iOS').toBeGreaterThanOrEqual(16);

    await screen.type('[data-deploy-pin]', '4242');
    await screen.tap('Confirm PIN and install');

    // Settling as installed is possible only if the fake updater's own
    // independent ed25519 verification (Node's `crypto.verify`, a different
    // implementation from both the noble curve this device signed with and
    // the Rust ed25519-dalek a real daemon would use) accepted a signature
    // that crossed the whole real link — see `fixtures/fake-updater.mjs`'s
    // own module doc.
    await screen.waitForSelector('[data-deploy-result="installed"]', 30_000);
    expect(await screen.text()).toContain('Update installed');
    await screen.assertNoOverflow();
    await screen.shot('card-approved');
  });
}, 90_000);

/* ---------------------------------------------------------------------------
 * The deploy key, set up from Settings, at iPhone and iPad metrics: K7, the
 * PIN form (K1), the fingerprint to type (K4) surviving a reload, Done (K8),
 * and a key the server never echoed (K5) sent again after a reload. Every
 * white box is measured against the column it sits in (the operator's rule
 * 7), and each step is photographed.
 * ------------------------------------------------------------------------- */

/** The computed width of each selector against the content width of `column`. */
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

    // K7: no key, the button, and the command in a code box.
    expect(await screen.page.locator('[data-deploy-key-status]').first().innerText()).toBe('No deploy key on this device.');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', '[data-deploy-enroll-hint] .codebox']);
    await screen.assertNoOverflow();
    await screen.shot('k7-no-key', { of: GROUP });

    // K1: the PIN form.
    await screen.tap('Set up deploy key');
    await screen.waitForSelector('[data-deploy-enroll-pin]');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await screen.type('[data-deploy-enroll-pin]', '2468');
    await screen.type('[data-deploy-enroll-pin2]', '2468');
    expect(parseFloat(await screen.computed('[data-deploy-enroll-pin]', 'font-size'))).toBeGreaterThanOrEqual(16);
    await screen.shot('k1-pin-form', { of: GROUP });
    await screen.page.getByText('Create key').first().scrollIntoViewIfNeeded();
    await screen.tap('Create key');

    // K4: the fingerprint this device computed, in a code box, and Done.
    await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
    const fp = (await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim();
    expect(fp).toMatch(/^[0-9a-f]{8}$/);
    expect(await screen.page.locator('[data-deploy-enroll-pin]').first().inputValue()).toBe('');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await fullWidth(screen, PANEL, ['[data-deploy-enroll-fp-value]', '[data-deploy-enroll-done]']);
    expect(await screen.computed('[data-deploy-enroll-fp-value]', 'white-space')).toBe('pre');
    await screen.assertNoOverflow();
    await screen.shot('k4-fingerprint', { of: GROUP });

    // A reload before Done shows the same fingerprint again.
    await screen.reload();
    await openSettingsAtKey(screen);
    await screen.waitForSelector('[data-deploy-enroll-fp-value]');
    expect((await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim()).toBe(fp);

    // Done: K8.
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
    // A key stored with `sent: false`, as one is between the save and the
    // echo: written straight into the app's own storage, then the page is
    // reloaded, which is the moment this step exists for.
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

    await screen.waitForText('The key is not on the server yet.');
    await fullWidth(screen, GROUP, ['[data-deploy-enroll-toggle]', PANEL]);
    await fullWidth(screen, PANEL, ['[data-deploy-enroll-resend]']);
    await screen.assertNoOverflow();
    await screen.shot('k5-not-sent', { of: GROUP });

    // Send again sends that same key: the fingerprint shown is the one its
    // public half hashes to, so no new key was made.
    await screen.tap('Send again');
    await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
    expect((await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim()).toBe(expected);
    await screen.shot('k5-sent-k4', { of: GROUP });
  }, {}, device ? { device } : {});
}, 90_000);
