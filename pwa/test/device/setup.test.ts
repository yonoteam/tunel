// Adding a device, in real WebKit at iPhone and iPad metrics, against a real
// `tunneld` and a real `tunneld add-device` typed into by the story
// (`addDevice` in `../walkthrough/server.ts`, with `wg` and `tunel-updated`
// stubbed). One story per device size walks the screens a person meets:
//
// - P1, the code to type at the computer, and P2, the paste fallback;
// - the device list in Settings with the device in hand renamed;
// - K4, the deploy key's fingerprint to type at the computer.
//
// The code and the fingerprint are read off the page and typed at the
// computer, as the operator does. Every step is photographed for review.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)` or iPad
// metrics, never on a device.
import { test, expect, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { addDevice, until, type DeskRun } from '../walkthrough/server.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const G5_ASK = "Type the code shown in your device's Tunel app:";

/** Types `code` at the computer's step 5 and returns once it was answered.
 *  Typed again only when the computer found no request yet (a bare re-ask),
 *  the instant between the page's request leaving and the daemon holding it. */
async function typeCode(desk: DeskRun, code: string): Promise<void> {
  for (let attempt = 0; attempt < 20; attempt++) {
    const asks = desk.count(G5_ASK);
    desk.type(code);
    await until('the computer has answered the code', () =>
      desk.count('Paired as') > 0 || desk.count(G5_ASK) > asks || desk.output().includes('Pairing could not start.'));
    if (desk.count(G5_ASK) === asks) return;
  }
  throw new Error(`the computer never found the page's request\nthe terminal reads:\n${desk.output()}`);
}

async function shownCode(screen: Screen): Promise<string> {
  await screen.waitForSelector('[data-pair-code]');
  return (await screen.page.locator('[data-pair-code]').first().getAttribute('data-pair-code'))!;
}

function enrolledNames(dir: string): string[] {
  const reg = JSON.parse(readFileSync(path.join(dir, 'registry.json'), 'utf8')) as { devices?: { name: string }[] };
  return (reg.devices ?? []).map((d) => d.name);
}

const DEVICES = '[data-settings-devices]';
const GROUP = '[data-settings-group="deploy-key"]';

for (const [label, suffix, device] of [
  ['the phone', '', undefined],
  ['an iPad', '-ipad', 'iPad (gen 7)'],
] as const) runIf(`a device is added from the computer on ${label}: P1, P2, the device list with rename, and K4`, async () => {
  await deviceStory(`setup${suffix}`, async (stack, screen) => {
    const desk = addDevice(stack);
    await desk.waitFor('What should this device be called?');
    desk.type('iPad');
    await desk.waitFor('Connected.');
    await desk.waitFor('Press Enter when done.');
    desk.type('');
    await desk.waitFor('Step 4 of 6. App.');
    desk.type('');
    await desk.waitFor('Step 5 of 6. Pairing.');

    // P1.
    await screen.open({ unpaired: true });
    await screen.waitForText('Pair this device.');
    await screen.waitForText('Type this code on the computer:');
    expect(await shownCode(screen)).toMatch(/^\d{6}$/);
    expect(await screen.page.locator('[data-pair-fallback]').first().innerText()).toBe('Paste from the computer instead');
    await screen.assertNoOverflow();
    await screen.shot('p1-code', { fullPage: false });

    // P2, then back to P1 by reopening the app, which draws a new code.
    await screen.page.locator('[data-pair-fallback]').tap();
    await screen.waitForSelector('[data-pairing="paste"]');
    await screen.waitForText('Name this device');
    await screen.waitForText('From the computer');
    expect(await screen.page.locator('[data-pair-text]').getAttribute('placeholder')).toBe('Paste the text the computer printed.');
    const name = await screen.box('[data-pair-name]');
    const text = await screen.box('[data-pair-text]');
    expect(name.y + name.height, 'the name field comes first').toBeLessThanOrEqual(text.y);
    await screen.assertNoOverflow();
    await screen.shot('p2-paste', { fullPage: false });
    await screen.reload();
    const code = await shownCode(screen);

    // The code typed at the computer pairs the page.
    await typeCode(desk, code);
    await desk.waitFor('Paired as iPad.');
    await screen.page.waitForSelector('[data-pairing]', { state: 'detached', timeout: ACTION_TIMEOUT });
    await screen.waitForSelector('[data-open-settings]');
    expect(enrolledNames(stack.dir)).toEqual(['iPad']);

    // The device list: the name from the computer and "This device", then
    // Rename. Opened the moment the gear is drawn, linked or not: Settings
    // opens at once and asks for the list once the link is up.
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-device] [data-this-one]', 20_000);
    await screen.page.locator(DEVICES).first().scrollIntoViewIfNeeded();
    const list = await screen.page.locator(DEVICES).first().innerText();
    expect(list).toContain('Devices paired with this server.');
    expect(list).toContain('iPad');
    expect(list).toContain('This device');
    await screen.assertNoOverflow();
    await screen.shot('device-list', { of: DEVICES });
    await screen.page.locator('[data-rename]').first().tap();
    await screen.waitForSelector('[data-rename-input]');
    await screen.page.locator('[data-rename-input]').first().fill('Work iPad');
    await screen.shot('rename-open', { of: DEVICES });
    await screen.page.locator('[data-rename-save]').first().tap();
    await screen.page.waitForFunction(() => {
      const own = document.querySelector('[data-device] [data-this-one]')?.closest('[data-device]');
      return own?.querySelector('.name')?.textContent === 'Work iPad';
    }, undefined, { timeout: 10_000 });
    expect(enrolledNames(stack.dir)).toEqual(['Work iPad']);
    await screen.shot('renamed', { of: DEVICES });

    // Step 6 and K4.
    await desk.waitFor('Set one up now? (yes/no)');
    desk.type('yes');
    await desk.waitFor('Type the fingerprint shown on the device:');
    await screen.page.locator(GROUP).first().scrollIntoViewIfNeeded();
    await screen.tap('Set up deploy key');
    await screen.waitForSelector('[data-deploy-enroll-pin]');
    await screen.type('[data-deploy-enroll-pin]', '2468');
    await screen.type('[data-deploy-enroll-pin2]', '2468');
    await screen.page.getByText('Create key').first().scrollIntoViewIfNeeded();
    await screen.tap('Create key');
    await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
    await screen.waitForText('Type this on the computer:');
    const fp = (await screen.page.locator('[data-deploy-enroll-fp-value]').first().innerText()).trim();
    expect(fp).toMatch(/^[0-9a-f]{8}$/);
    await screen.assertNoOverflow();
    await screen.shot('k4-fingerprint', { of: GROUP });

    desk.type(fp);
    await desk.waitFor('Trusted.');
    await desk.waitFor('Done. iPad is added, with a deploy key.');
    expect(await desk.exited).toBe(0);
    expect(desk.trustCalls()).toEqual([`trust ${fp}`]);
  }, { fakeTunnelAddresses: true }, device ? { device } : {});
}, 180_000);
