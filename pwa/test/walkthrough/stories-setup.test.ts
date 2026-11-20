// @vitest-environment jsdom
//
// Adding a device, end to end: `sudo tunneld add-device` at the computer and
// the app on a device that has never paired, both real, talking to a real
// `tunneld`.
//
// The command runs as a child process the story types into (`addDevice` in
// `server.ts`). Only `wg` and `tunel-updated` are stubs: the stub `wg` reports
// a handshake for the peer the command added and records every change, and the
// stub `tunel-updated` lists the deploy-key fingerprints the stack's fake
// updater has seen and records each `trust`. Everything between them is the
// product: the pairing session the command opens on `admin.sock`, the code the
// phone's own pairing screen shows and sends, the approval, the address the
// command waits for, and the fingerprint the phone shows after its deploy key
// is made.
//
// The person in the middle is the story. It reads the code off the phone's
// screen and types it at the computer, and later reads the fingerprint the same
// way. Every sentence asserted here is a row of
// the operator-approved wording for this screen.
import { test, expect } from 'vitest';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { addDevice, binariesBuilt, until, type DeskRun, type Stack } from './server.js';
import { crossStackBinaries } from '../helpers/cross-stack-binaries.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { PAIR_RETRY_MAX_MS } from '../../src/views/pairing.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

// The computer's words, from the wording table.
const G0 = 'Add a device to Tunel. This takes about five minutes. Press Ctrl-C at any time to stop. Nothing is left half set up.';
const G1 = 'What should this device be called? (for example iPad)';
const G2B = 'Connected.';
const G3_END = 'Press Enter when done.';
const G4 = 'Step 4 of 6. App.';
const G5 = 'Step 5 of 6. Pairing.';
const G5_ASK = "Type the code shown in your device's Tunel app:";
const G6 = 'Set one up now? (yes/no)';
const G6A = 'On the device, open Settings and tap Set up deploy key.';
const G6B = 'Type the fingerprint shown on the device:';
const G6C = 'Trusted.';
const G8 = 'Stopped. The WireGuard entry for this device was removed.';

/** How long a phone that asked before the computer's pairing step opened may
 *  wait before it asks again, and so how long the computer may wait to find
 *  its request: the phone's longest pause, twice, as the device layer's
 *  pairing story allows. */
const PHONE_ASKS_AGAIN_MS = PAIR_RETRY_MAX_MS * 2;

function enrolledNames(stack: Stack): string[] {
  const file = path.join(stack.dir, 'registry.json');
  if (!existsSync(file)) return [];
  const reg = JSON.parse(readFileSync(file, 'utf8')) as { devices?: { name: string }[] };
  return (reg.devices ?? []).map((d) => d.name);
}

/** Opens Settings as soon as the app the pairing entered draws its gear,
 *  whether or not its link is up yet: Settings opens at once, and asks for
 *  the device list once the link can carry it. */
function openSettings(phone: Phone): void {
  phone.tap('[data-open-settings]');
}

/** The code the phone's pairing screen shows, digits only. */
function codeOnScreen(phone: Phone): string {
  const shown = phone.$('[data-pair-code]');
  if (!shown) throw new Error(`no pairing code on the screen; it reads: ${phone.screen().slice(0, 400)}`);
  return (shown.textContent ?? '').replace(/\s/g, '');
}

/** Steps 1 to 4 at the computer, with the phone opened on its pairing screen
 *  at step 4, where the guide says to open it. Returns once step 5 has asked
 *  for the code and the phone's request is waiting at the daemon. */
async function upToTheCode(stack: Stack, desk: DeskRun, phone: Phone, name: string): Promise<void> {
  await desk.waitFor(G1);
  expect(desk.output()).toContain(G0);
  desk.type(name);
  // Step 2: the stub `wg` reports a handshake for the new peer at once.
  await desk.waitFor(G2B);
  await desk.waitFor(G3_END);
  desk.type('');
  await desk.waitFor(G4);
  await phone.openUnpaired();
  desk.type('');
  await desk.waitFor(G5);
  const opened = Date.now();
  await phone.until(
    'the phone has asked to pair since the computer opened its pairing step',
    () => phone.pairRequestWaitingSince(opened),
    PHONE_ASKS_AGAIN_MS,
  );
}

/** Types `code` at step 5 and returns once the computer has answered it.
 *  Typed again only when the computer found no request at all (it asks for
 *  the code again with nothing before it), which is the instant between the
 *  phone's request leaving and the daemon holding it. */
async function typeCode(desk: DeskRun, code: string): Promise<void> {
  for (let attempt = 0; attempt < 5; attempt++) {
    const asks = desk.count(G5_ASK);
    const wrong = desk.count('That code does not match.');
    desk.type(code);
    await until('the computer has answered the code', () =>
      desk.count('Paired as') > 0 || desk.count(G5_ASK) > asks || desk.output().includes('Pairing could not start.'));
    if (desk.count(G5_ASK) === asks || desk.count('That code does not match.') > wrong) return;
  }
  throw new Error(`the computer never found the phone's request\nthe terminal reads:\n${desk.output()}`);
}

runIf('add-device pairs a phone by the code it shows, names it, and trusts the deploy key whose fingerprint it shows', async () => {
  await story('setup-happy', async (stack) => {
    const desk = addDevice(stack);
    const phone = new Phone(stack);
    await upToTheCode(stack, desk, phone, 'iPad');

    // P1, exactly as the wording table has it.
    expect(phone.$('[data-pairing="code"]')).not.toBeNull();
    expect(phone.screen()).toContain('Pair this device.');
    expect(phone.screen()).toContain('Type this code on the computer:');
    expect(phone.$('[data-pair-fallback]')?.textContent).toBe('Paste from the computer instead');
    const code = codeOnScreen(phone);
    expect(code).toMatch(/^\d{6}$/);

    await typeCode(desk, code);
    await desk.waitFor('Paired as iPad.');

    // The phone was told, and is in the app.
    await phone.until('the phone has paired and entered the app', () => phone.$('[data-open-settings]'), 15_000);
    expect(phone.$('[data-pairing]')).toBeNull();
    expect(enrolledNames(stack)).toEqual(['iPad']);

    // Its Settings row: the name typed at the computer, and "This device".
    openSettings(phone);
    await phone.until('the devices list marks this device', () => phone.$('[data-device] [data-this-one]'), 10_000);
    const own = phone.$('[data-device] [data-this-one]')!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('.name')?.textContent).toBe('iPad');
    expect(own.querySelector('[data-this-one]')?.textContent).toBe('This device');

    // Step 6: the computer asks, the phone makes its key and shows K4.
    await desk.waitFor(G6);
    desk.type('yes');
    await desk.waitFor(G6B);
    // G6a says where the fingerprint comes from, before G6b asks for it.
    const out = desk.output();
    expect(out.indexOf(G6A)).toBeGreaterThan(out.lastIndexOf(G6));
    expect(out.indexOf(G6A)).toBeLessThan(out.indexOf(G6B));
    // K7 on the phone: the key is not set up, and the command is in a box.
    expect(phone.$('[data-deploy-key-status]')?.textContent).toBe('No deploy key on this device.');
    expect(phone.$('[data-deploy-enroll-hint]')?.textContent)
      .toBe('To finish, run this on the computer:sudo tunneld add-device --key-only');
    phone.tap('[data-deploy-enroll-toggle]');
    phone.typeInto('[data-deploy-enroll-pin]', '2468');
    phone.typeInto('[data-deploy-enroll-pin2]', '2468');
    phone.tap('[data-deploy-enroll-submit]');
    await phone.until('the phone shows its fingerprint', () => phone.$('[data-deploy-enroll-fp-value]')?.textContent, 20_000);
    expect(phone.screen()).toContain('Type this on the computer:');
    const fp = phone.$('[data-deploy-enroll-fp-value]')!.textContent!;
    expect(fp).toMatch(/^[0-9a-f]{8}$/);
    // K4 is not K8, and not K7 either: a key is stored and is not set up
    // until Done, so no status line shows.
    expect((phone.$('[data-deploy-key-status]') as HTMLElement).hidden).toBe(true);
    expect(phone.$('[data-deploy-enroll-toggle]')?.textContent).toBe('Set up deploy key');

    desk.type(fp);
    await desk.waitFor(G6C);
    await desk.waitFor('Done. iPad is added, with a deploy key.');
    expect(await desk.exited).toBe(0);
    // The key the computer trusted is the one the phone showed, and nothing
    // else was trusted.
    expect(desk.trustCalls()).toEqual([`trust ${fp}`]);
    // The tunnel stays: one peer added, none removed.
    const calls = desk.wgCalls();
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatch(/^set wg0 peer \S+ allowed-ips 10\.7\.0\.2\/32$/);
    await phone.until('the paired app has finished startup', () => phone.appStarted());
  }, { fakeTunnelAddresses: true });
}, 120_000);

runIf('a wrong code is refused with the tries left, and the right one still pairs', async () => {
  await story('setup-wrong-code', async (stack) => {
    const desk = addDevice(stack);
    const phone = new Phone(stack);
    await upToTheCode(stack, desk, phone, 'iPad');
    const code = codeOnScreen(phone);
    const wrong = String((Number(code) + 1) % 1_000_000).padStart(6, '0');

    await typeCode(desk, wrong);
    await desk.waitFor('That code does not match. 2 tries left.');
    expect(enrolledNames(stack)).toEqual([]);
    expect(phone.$('[data-pairing="code"]')).not.toBeNull();

    await typeCode(desk, code);
    await desk.waitFor('Paired as iPad.');
    await phone.until('the phone has paired and entered the app', () => phone.$('[data-open-settings]'), 15_000);
    expect(enrolledNames(stack)).toEqual(['iPad']);

    await desk.waitFor(G6);
    desk.type('no');
    await desk.waitFor('Done. iPad is added.');
    expect(await desk.exited).toBe(0);
    expect(desk.trustCalls()).toEqual([]);
    await phone.until('the paired app has finished startup', () => phone.appStarted());
  }, { fakeTunnelAddresses: true });
}, 120_000);

runIf('Ctrl-C before pairing removes the WireGuard entry it made, and pairs nothing', async () => {
  await story('setup-ctrl-c', async (stack) => {
    const desk = addDevice(stack);
    const phone = new Phone(stack);
    await upToTheCode(stack, desk, phone, 'iPad');

    const added = desk.wgCalls();
    expect(added).toHaveLength(1);
    const key = /^set wg0 peer (\S+) allowed-ips /.exec(added[0]!)![1]!;

    desk.interrupt();
    await desk.waitFor(G8);
    expect(await desk.exited).toBe(1);
    // Exactly the peer it added, by its key, from the live interface; and the
    // config is as it was before the run.
    expect(desk.wgCalls()).toEqual([added[0], `set wg0 peer ${key} remove`]);
    expect(desk.wgConf().trimEnd()).toBe(desk.wgConfBefore.trimEnd());
    expect(enrolledNames(stack)).toEqual([]);
    // The phone is still asking, on the same screen.
    expect(phone.$('[data-pairing="code"]')).not.toBeNull();
  }, { fakeTunnelAddresses: true });
}, 120_000);

runIf('a Safari tab says to open Tunel from the Home Screen, asks nothing, and still pairs by pasting', async () => {
  await story('setup-safari-tab', async (stack) => {
    const phone = new Phone(stack);
    await phone.openUnpaired({ standalone: false });
    expect(phone.$('[data-pairing="home"]')).not.toBeNull();
    expect(phone.screen()).toContain('Open Tunel from the Home Screen to pair.');
    expect(phone.$('[data-pair-code]')).toBeNull();
    expect(phone.serverKeyAsks).toBe(0);
    expect(phone.pairRequestsMade()).toBe(0);

    phone.tap('[data-pair-fallback]');
    await phone.until('the fallback screen is up', () => phone.$('[data-pairing="paste"]'));
    const printed = execFileSync(crossStackBinaries.tunneld, ['pair', '--config', path.join(stack.dir, 'tunneld.toml')], { encoding: 'utf8' });
    const payload = /^payload: (.*)$/m.exec(printed)![1]!;
    phone.typeInto('[data-pair-name]', 'Tab iPad');
    phone.typeInto('[data-pair-text]', payload);
    phone.tap('[data-pair-submit]');
    await phone.until('the phone has paired and entered the app', () => phone.$('[data-open-settings]'), 15_000);
    expect(enrolledNames(stack)).toEqual(['Tab iPad']);
    expect(phone.serverKeyAsks).toBe(0);
    expect(phone.pairRequestsMade()).toBe(0);
    await phone.until('the paired app has finished startup', () => phone.appStarted());
  });
}, 120_000);

runIf('the paste fallback pairs with the text the computer printed and the name typed on the phone', async () => {
  await story('setup-paste', async (stack) => {
    const phone = new Phone(stack);
    await phone.openUnpaired();
    phone.tap('[data-pair-fallback]');
    await phone.until('the fallback screen is up', () => phone.$('[data-pairing="paste"]'));
    expect(phone.screen()).toContain('Name this device');
    expect(phone.screen()).toContain('From the computer');
    expect(phone.$('[data-pair-text]')?.getAttribute('placeholder')).toBe('Paste the text the computer printed.');

    // What `tunneld pair` prints, the line an operator copies.
    const printed = execFileSync(crossStackBinaries.tunneld, ['pair', '--config', path.join(stack.dir, 'tunneld.toml')], { encoding: 'utf8' });
    const payload = /^payload: (.*)$/m.exec(printed)![1]!;
    phone.typeInto('[data-pair-name]', 'Spare iPad');
    phone.typeInto('[data-pair-text]', payload);
    phone.tap('[data-pair-submit]');

    await phone.until('the phone has paired and entered the app', () => phone.$('[data-open-settings]'), 15_000);
    expect(enrolledNames(stack)).toEqual(['Spare iPad']);
    openSettings(phone);
    await phone.until('the devices list marks this device', () => phone.$('[data-device] [data-this-one]'), 10_000);
    const own = phone.$('[data-device] [data-this-one]')!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('.name')?.textContent).toBe('Spare iPad');
    await phone.until('the paired app has finished startup', () => phone.appStarted());
  });
}, 120_000);
