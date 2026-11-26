// @vitest-environment jsdom
//
// Drive `tunneld add-device` as a child process through `addDevice` in `server.ts`, with
// an unpaired app and real `tunneld`. Stub `wg` to report the added peer's handshake and
// record changes. Stub the updater CLI to list fingerprints recorded by the fake updater
// and record each `trust`.
//
// The pairing session on `admin.sock`, app code exchange, approval, assigned address and
// deploy-key fingerprint use product code. The story reads the phone's code and
// fingerprint and types them into the desk process, checking the operator-approved
// sentences.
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

// Repeat the approved terminal sentences so wording changes fail these stories.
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

/** The timeout allows twice the phone's longest retry interval, matching the device
 * pairing story. A request sent before the desk pairing step opens may need to be retried
 * before the desk finds it. */
const PHONE_ASKS_AGAIN_MS = PAIR_RETRY_MAX_MS * 2;

function enrolledNames(stack: Stack): string[] {
  const file = path.join(stack.dir, 'registry.json');
  if (!existsSync(file)) return [];
  const reg = JSON.parse(readFileSync(file, 'utf8')) as { devices?: { name: string }[] };
  return (reg.devices ?? []).map((d) => d.name);
}

/** Settings opens even before the paired app's link becomes live. Its device-list request
 * is deferred until the link is available. */
function openSettings(phone: Phone): void {
  phone.tap('[data-open-settings]');
}

function codeOnScreen(phone: Phone): string {
  const shown = phone.$('[data-pair-code]');
  if (!shown) throw new Error(`no pairing code on the screen; it reads: ${phone.screen().slice(0, 400)}`);
  return (shown.textContent ?? '').replace(/\s/g, '');
}

/** Open the phone at desk step 4 as instructed. Before returning from step 5, verify that
 * a new pairing request is waiting at the daemon. */
async function upToTheCode(stack: Stack, desk: DeskRun, phone: Phone, name: string): Promise<void> {
  await desk.waitFor(G1);
  expect(desk.output()).toContain(G0);
  desk.type(name);
  // The stub `wg` reports the new peer's handshake immediately.
  await desk.waitFor(G2B);
  await desk.waitFor(G3_END);
  desk.type('');
  await desk.waitFor(G4);
  await phone.openUnpaired();
  // Read the clock before letting the desk open its pairing step, not after seeing step 5.
  // The daemon admits a request only on a connection begun while the session was open, so
  // a waiting request was sent after this line. The desk prints step 5 after opening the
  // session, and a loaded runner can read that line late. A request sent in that gap is
  // the one waiting, and the phone sends no other while it waits, so a clock read after
  // step 5 waited for a request that never came. The bound is loose the other way: a
  // request sent after this line but before the session opened counts until its refusal
  // arrives, so setup-ctrl-c, where nothing retries, occasionally stops with no request
  // waiting, which its assertions still hold for.
  const askedFrom = Date.now();
  desk.type('');
  await desk.waitFor(G5);
  await phone.until(
    'the phone has asked to pair since the computer was told to open its pairing step',
    () => phone.pairRequestWaitingSince(askedFrom),
    PHONE_ASKS_AGAIN_MS,
  );
}

/** Retry only when the desk prompts again without reporting a mismatch: the phone request
 * may still be in transit. A wrong-code response must return to the caller, not be
 * retried as a missing request. */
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

    expect(phone.$('[data-pairing="code"]')).not.toBeNull();
    expect(phone.screen()).toContain('Pair this device.');
    expect(phone.screen()).toContain('Type this code on the computer:');
    expect(phone.$('[data-pair-fallback]')?.textContent).toBe('Paste from the computer instead');
    const code = codeOnScreen(phone);
    expect(code).toMatch(/^\d{6}$/);

    await typeCode(desk, code);
    await desk.waitFor('Paired as iPad.');

    await phone.until('the phone has paired and entered the app', () => phone.$('[data-open-settings]'), 15_000);
    expect(phone.$('[data-pairing]')).toBeNull();
    expect(enrolledNames(stack)).toEqual(['iPad']);

    openSettings(phone);
    await phone.until('the devices list marks this device', () => phone.$('[data-device] [data-this-one]'), 10_000);
    const own = phone.$('[data-device] [data-this-one]')!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('.name')?.textContent).toBe('iPad');
    expect(own.querySelector('[data-this-one]')?.textContent).toBe('This device');

    await desk.waitFor(G6);
    desk.type('yes');
    await desk.waitFor(G6B);
    // Explain how to obtain the fingerprint before requesting it.
    const out = desk.output();
    expect(out.indexOf(G6A)).toBeGreaterThan(out.lastIndexOf(G6));
    expect(out.indexOf(G6A)).toBeLessThan(out.indexOf(G6B));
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
    // While the fingerprint is displayed, the key is stored but setup is not complete
    // until Done. Hide both the not-set-up and completed status lines.
    expect((phone.$('[data-deploy-key-status]') as HTMLElement).hidden).toBe(true);
    expect(phone.$('[data-deploy-enroll-toggle]')?.textContent).toBe('Set up deploy key');

    desk.type(fp);
    await desk.waitFor(G6C);
    await desk.waitFor('Done. iPad is added, with a deploy key.');
    expect(await desk.exited).toBe(0);
    expect(desk.trustCalls()).toEqual([`trust ${fp}`]);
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
    // Cancellation must remove exactly the peer added by this run and restore its prior
    // configuration.
    expect(desk.wgCalls()).toEqual([added[0], `set wg0 peer ${key} remove`]);
    expect(desk.wgConf().trimEnd()).toBe(desk.wgConfBefore.trimEnd());
    expect(enrolledNames(stack)).toEqual([]);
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
