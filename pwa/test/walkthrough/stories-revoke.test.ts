// @vitest-environment jsdom
//
// These stories revoke a phone through the app, real `tunneld` and a fake helper, then
// check identity removal and socket closure. Isolated `revoke::run` and slider-view tests
// cannot verify those components together. The revoked phone must receive no explanation
// beyond ordinary link loss.
//
// Walkthrough sockets arrive from loopback, which `Registry::note_seen` refuses to
// record. Enable `fakeTunnelAddresses` so rows have addresses and expose revoke sliders
// instead of only desk instructions. The fake helper responds to those addresses.
// Separate files let vitest run stories in parallel.
import { test, expect } from 'vitest';
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import {
  binariesBuilt, TEST_TUNNEL_ADDRESS_BASE, type StackOptions,
} from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** These stack options use synthetic tunnel addresses and the matching fake helper.
 * Seeded-record stories add their own registry hook. */
const revocable: StackOptions = { fakeTunnelAddresses: true };

/** Seed records unavailable through pairing. Match `Registry::enroll` by using the same 64
 * hex characters for `device_id` and `sign_pub`. The phone displays the first sixteen as
 * the desk fingerprint. These records never connect or sign, so key shape is sufficient. */
function seedDevice(
  registryPath: string, name: string, id: string, lastIp: string | null,
): void {
  const hex = (seed: string) => seed.repeat(64).slice(0, 64);
  writeFileSync(registryPath, JSON.stringify({
    devices: [{
      device_id: hex(id),
      name,
      noise_pub: hex(`${id}n`),
      sign_pub: hex(id),
      enrolled_at: 1_690_000_000_000,
      ...(lastIp === null ? {} : { last_ip: lastIp, last_seen_at: 1_690_000_000_000 }),
    }],
    tokens: [],
  }, null, 2));
}

function otherDeviceId(phone: Phone, name?: string): string {
  const rows = phone.all('[data-device]')
    .filter((row) => row.querySelector('[data-this-one]') === null)
    .filter((row) => name === undefined || (row.textContent ?? '').includes(name));
  if (rows.length !== 1) {
    throw new Error(`expected exactly one other device row${name ? ` named ${name}` : ''}, found ${rows.length}`);
  }
  return rows[0]!.getAttribute('data-device')!;
}

/** Compare element tags, classes and `data-` names to detect UI added by revocation.
 * Exclude text because clocks and relative times vary, and node identity because the
 * header is rebuilt on render. A revoked phone must gain no UI beyond ordinary link loss. */
function elementSignatures(phone: Phone): Set<string> {
  const seen = new Set<string>();
  for (const node of phone.all('*')) {
    const markers = node.getAttributeNames().filter((a) => a.startsWith('data-')).sort();
    seen.add(`${node.tagName}|${node.className}|${markers.join(',')}`);
  }
  return seen;
}

/** Read link state from `aria-label`: a linked indicator is a textless dot, so a text
 * comparison would classify every state as lost. */
async function linkLost(phone: Phone): Promise<void> {
  await phone.until('the link reads as lost',
    () => {
      const link = phone.$('[data-link-state]');
      return link !== null && link.getAttribute('aria-label') !== 'Linked';
    }, 10000);
}
async function linkBack(phone: Phone): Promise<void> {
  await phone.until('the link reads as up again',
    () => phone.$('[data-link-state]')?.getAttribute('aria-label') === 'Linked', 15000);
}

// Revocation removes the peer, identity and socket in that order. Check the helper
// journal, devices list and target phone's sockets separately, since any partial result
// can look complete on the revoking phone.
runIf('a phone revokes another phone, and what goes is the peer, the identity and the socket', async () => {
  await story('revoke-full', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const a = new Phone(stack);
    await a.open();
    const b = new Phone(stack);
    await b.open();
    await b.until('the session is listed on the phone being revoked',
      () => b.$(`[data-model="${modelId}"]`), 10000);

    a.tap('[data-open-settings]');
    await a.until('the devices list has both phones on it',
      () => a.all('[data-device]').length === 2, 10000);
    const bId = otherDeviceId(a);

    // Capture this app's ordinary reconnecting screen for comparison. The revoked phone
    // must show no additional explanation or behavior.
    b.dropLink();
    await linkLost(b);
    const ordinaryOutage = elementSignatures(b);
    await linkBack(b);

    a.slide(`[data-revoke="${bId}"]`);
    await a.until('the row for B is gone from the devices list',
      () => a.$(`[data-device="${bId}"]`) === null, 15000);

    // Verify the helper received the device's synthetic address. Removing identity
    // without first removing the peer leaves the tunnel active and violates the required
    // order.
    const asked = stack.helperRequests();
    expect(asked.length, `the helper was asked ${asked.length} times`).toBe(1);
    expect(asked[0]!.action).toBe('revoke_device');
    expect(asked[0]!.device_id).toBe(bId);
    expect(String(asked[0]!.ip).startsWith(TEST_TUNNEL_ADDRESS_BASE)).toBe(true);

    // Each connection watches its own id. Check the target phone's socket closure rather
    // than only an entry removed from a server map.
    await b.until('the revoked phone holds no open socket', () => b.openSocketCount() === 0, 5000);

    // Reconnect attempts must fail the handshake because the device key is absent from
    // the registry. Only the server log reports that reason, never a wire response.
    await b.until('the server refuses the revoked phone\'s resume', () => readFileSync(
      path.join(stack.dir, 'server.log'), 'utf8',
    ).includes('unknown device key; refusing resume'), 15000);
    await linkLost(b);

    // Revocation must add no sentence, stop-retrying control or other element beyond the
    // ordinary outage screen.
    const afterRevoke = elementSignatures(b);
    const gained = [...afterRevoke].filter((sig) => !ordinaryOutage.has(sig));
    expect(gained, 'the revoked phone gained something an ordinary outage does not show').toEqual([]);
    // Compare elements rather than forbidden words: displayed working-directory names
    // such as `revoke-full` can match a word search without being a revocation message.

    // Revoking another phone must preserve this phone's connection.
    expect(a.$('[data-link-lost]')).toBeNull();
    expect(a.all('[data-device]').length).toBe(1);
  }, revocable);
}, 120000);

// Omit the self-revoke slider entirely. Also require a slider on the other row, so a view
// omitting every slider cannot pass.
runIf('the phone in your hand carries no slider, on a screen where the other rows do', async () => {
  await story('revoke-not-yourself', async (stack) => {
    const a = new Phone(stack);
    await a.open();
    const b = new Phone(stack);
    await b.open();

    a.tap('[data-open-settings]');
    await a.until('the devices list has both phones on it',
      () => a.all('[data-device]').length === 2, 10000);

    const own = a.$('[data-device] [data-this-one]')!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('[data-revoke]')).toBeNull();
    const bId = otherDeviceId(a);
    expect(a.$(`[data-device="${bId}"] [data-revoke]`)).not.toBeNull();
    void stack;
  }, revocable);
}, 120000);

// Without a stored tunnel address, peer removal cannot be confirmed and no slider is
// offered.
// Deliberate choice: hide the desk note and remove addressless records with a separate desk command.
// The synthetic addresses here make the other paired rows revocable.
runIf('a record with no tunnel address shows no slider and no desk note', async () => {
  await story('revoke-desk-only', async (stack) => {
    const a = new Phone(stack);
    await a.open();
    a.tap('[data-open-settings]');
    await a.until('the devices list has the seeded record on it',
      () => a.all('[data-device]').length === 2, 10000);

    const oldId = otherDeviceId(a, 'An August phone');
    const row = a.$(`[data-device="${oldId}"]`)!;
    expect(row.querySelector('[data-revoke]')).toBeNull();
    expect(row.textContent).not.toContain('tunneld revoke');
    expect(row.querySelector('[data-enrolled]')?.textContent).toContain(oldId.slice(0, 16));
    expect(row.querySelector('[data-last-connected]')?.textContent).toBe('Last connection unknown');
    // An unavailable action must send no helper request.
    expect(stack.helperRequests()).toEqual([]);
  }, {
    ...revocable,
    seedRegistry: (registryPath) => seedDevice(registryPath, 'An August phone', 'a', null),
  });
}, 120000);

// Treat `unknown-address` as an already removed peer, including after desk `wg-revoke`.
// Continue identity removal and socket closure. Refusing would leave a device row that no
// phone could remove. This is the only end-to-end story for removal of an absent peer.
runIf('a peer the interface no longer holds is still a full removal', async () => {
  await story('revoke-peer-already-gone', async (stack) => {
    const a = new Phone(stack);
    await a.open();
    a.tap('[data-open-settings]');
    await a.until('the devices list has the seeded record on it',
      () => a.all('[data-device]').length === 2, 10000);

    const goneId = otherDeviceId(a, 'A retired phone');
    // A stored address permits requesting peer removal from the phone.
    a.slide(`[data-revoke="${goneId}"]`);
    await a.until('the retired phone\'s row is gone',
      () => a.$(`[data-device="${goneId}"]`) === null, 15000);

    // The helper returns `unknown-address`. The row must still disappear, rather than
    // remaining after a refusal with an otherwise identical journal entry.
    const asked = stack.helperRequests();
    expect(asked.length).toBe(1);
    expect(asked[0]!.device_id).toBe(goneId);
    expect(asked[0]!.ip).toBe('10.7.0.9');
  }, {
    ...revocable,
    // Use an address outside the fake helper's base so it returns `unknown-address`,
    // meaning the interface has no peer at that address.
    seedRegistry: (registryPath) => seedDevice(registryPath, 'A retired phone', 'c', '10.7.0.9'),
  });
}, 120000);
