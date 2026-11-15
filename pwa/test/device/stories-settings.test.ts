// Settings → Weekly limits, measured in real WebKit at 390×844.
//
// Operator, verbatim: "Can we make tunel track the weekly session limits for
// both harnesses in the settings page? With a similar circle that we use for
// compaction?" Chosen from the phone: "Weekly ring + 5-hour line", checked
// "When Settings opens", and the "Check again" button.
//
// jsdom measures nothing, so the button's 44px, the group staying inside the
// phone's width, and how the rings sit beside the names are proven only here.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { writeFileSync } from 'node:fs';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

runIf('Weekly limits: both rings beside their names, and a 44px Check again', async () => {
  await deviceStory('settings-weekly-limits', async (_stack, screen) => {
    await screen.open();
    await screen.resize(390, 844);
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-settings-group="weekly-limits"] [data-limit="codex"] [data-limit-pct="4"]', 20_000);
    await screen.waitForSelector('[data-limit="claude-code"] [data-limit-pct="86"]');
    await screen.waitForText('5-hour window: 60%');

    await screen.assertNoOverflow();
    const button = await screen.box('[data-limits-check]');
    expect(button.height, 'Check again is a 44px target').toBeGreaterThanOrEqual(44);
    // The ring sits level with its harness's name, left of it, as drawn in
    // the design.
    const ring = await screen.box('[data-limit="claude-code"] .limit-ring');
    const name = await screen.box('[data-limit="claude-code"] .setting-word');
    expect(ring.x + ring.width, 'the ring is left of the name').toBeLessThanOrEqual(name.x);
    expect(ring.width).toBeGreaterThanOrEqual(34);
    // The answer arrives after the group is drawn, so each row's height is
    // reserved for it: an answer that grew a row would move the deploy-key
    // panel below it under the operator's finger. Both rows — one with two
    // lines under its name, one with one — stand at exactly the reserved
    // height, which is also the height of a row still checking.
    const reserved = await screen.computed('[data-limit="claude-code"]', 'min-height');
    for (const h of ['claude-code', 'codex']) {
      const row = await screen.box(`[data-limit="${h}"]`);
      expect(Math.abs(row.height - parseFloat(reserved)), `${h} row stands at its reserved height`).toBeLessThanOrEqual(0.5);
    }
    await screen.shot('settings-weekly-limits-390x844', { fullPage: false });
  });
}, 90_000);

/* ---------------------------------------------------------------------------
 * The device list, at iPhone and iPad metrics: each row says what it is
 * (name, "This device" or when it last connected, then enrolment day and
 * fingerprint), Rename is on the device in hand only, and its field is the
 * column's width. A record with an address carries the slider; one without
 * carries nothing, and the desk note is not drawn.
 * ------------------------------------------------------------------------- */

function seedTwo(registryPath: string): void {
  const hex = (seed: string) => seed.repeat(64).slice(0, 64);
  const day = (y: number, m: number, d: number) => Date.UTC(y, m - 1, d, 12);
  writeFileSync(registryPath, JSON.stringify({
    devices: [
      { device_id: hex('b'), name: 'iPad', noise_pub: hex('bn'), sign_pub: hex('b'),
        enrolled_at: day(2026, 11, 7), last_ip: '10.7.0.9', last_seen_at: day(2026, 8, 23) },
      { device_id: hex('c'), name: 'iphone', noise_pub: hex('cn'), sign_pub: hex('c'),
        enrolled_at: day(2026, 7, 28) },
    ],
    tokens: [],
  }, null, 2));
}

for (const [label, suffix, device] of [
  ['the phone', '', undefined],
  ['an iPad', '-ipad', 'iPad (gen 7)'],
] as const) runIf(`the device list tells devices apart, and the device in hand renames itself, on ${label}`, async () => {
  await deviceStory(`settings-devices${suffix}`, async (_stack, screen) => {
    await screen.open();
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-device] [data-this-one]', 20_000);
    await screen.waitForSelector('[data-revoke]');
    const devices = '[data-settings-devices]';
    await screen.page.locator(devices).first().scrollIntoViewIfNeeded();

    const text = await screen.page.locator(devices).first().innerText();
    expect(text).toContain('Devices paired with this server.');
    expect(text).toContain('This device');
    expect(text).toContain('Last connected 23 August');
    expect(text).toContain('Last connection unknown');
    expect(text).toContain('Enrolled 7 November 2026 · bbbbbbbbbbbbbbbb');
    expect(text).toContain('Slide to remove this device');
    expect(text).not.toContain('tunneld revoke');
    expect(await screen.page.locator('[data-rename]').count()).toBe(1);
    const rename = await screen.box('[data-rename]');
    expect(rename.height, 'Rename is a finger target').toBeGreaterThanOrEqual(44);
    // Drawn as the landing's Edit button.
    expect(await screen.page.locator('[data-rename]').first().getAttribute('class')).toBe('home-edit-button');
    // Closed until Rename is tapped, measured: an author `display` rule
    // outranks `[hidden]`, which jsdom cannot see.
    expect(await screen.computed('[data-rename-editor]', 'display')).toBe('none');
    await screen.assertNoOverflow();
    await screen.shot('device-list', { of: devices });

    // Rename open: the name field is the column's width.
    await screen.page.locator('[data-rename]').first().tap();
    await screen.waitForSelector('[data-rename-input]');
    const widths = await screen.page.evaluate(() => {
      const tail = document.querySelector('[data-device] [data-this-one]')!.closest('[data-device]')!
        .querySelector('[data-device-tail]') as HTMLElement;
      const field = tail.querySelector('[data-rename-editor] .field') as HTMLElement;
      return [tail.getBoundingClientRect().width, parseFloat(getComputedStyle(field).width)];
    });
    expect(Math.abs(widths[0]! - widths[1]!), 'the name field is the column\'s width').toBeLessThanOrEqual(0.5);
    expect(parseFloat(await screen.computed('[data-rename-input]', 'font-size'))).toBeGreaterThanOrEqual(16);
    await screen.page.locator('[data-rename-input]').first().fill('Work iPhone');
    await screen.shot('rename-open', { of: devices });
    await screen.page.locator('[data-rename-save]').first().tap();
    await screen.page.waitForFunction(() => {
      const own = document.querySelector('[data-device] [data-this-one]')?.closest('[data-device]');
      return own?.querySelector('.name')?.textContent === 'Work iPhone';
    }, undefined, { timeout: 10_000 });
    await screen.shot('renamed', { of: devices });
  }, { fakeTunnelAddresses: true, seedRegistry: seedTwo }, device ? { device } : {});
}, 90_000);
