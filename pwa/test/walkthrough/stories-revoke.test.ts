// @vitest-environment jsdom
//
// Taking one phone's access away, from another phone, end to end.
//
// The Rust side has its own tests for `revoke::run` against a fake helper, and
// `views.test.ts` drives the slider with hand-made rows. Neither can say what
// this file says: that a slide on a real screen reaches a real `tunneld`,
// which asks a helper about a real address, removes an identity, and hangs up
// on the phone it named — and that the phone it named is told nothing.
//
// **This is the first file that can reach the slider at all.** Every socket in
// the walkthrough arrives from loopback and `Registry::note_seen` refuses to
// record it, so without `fakeTunnelAddresses` no record carries a tunnel
// address, no row is revocable, and every story here would be a story about
// the desk-instruction branch. That knob and the fake helper beside it are
// what these stories are written on.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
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

/** Every stack here invents tunnel addresses and runs a helper that answers
 *  about them. Stories that seed a record add their own hook. */
const revocable: StackOptions = { fakeTunnelAddresses: true };

/** A registry record no stack could produce by pairing a phone.
 *
 *  `device_id` and `sign_pub` are the same 64 hex characters because the
 *  daemon makes them so (`Registry::enroll`), and the phone shows the first
 *  sixteen of them as the fingerprint the desk command names. Nothing here
 *  ever connects or signs, so the keys need to be well-shaped and no more. */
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

/** The id of the one row that is not the phone doing the looking, given the
 *  name the seeded row carries — or, with no name, the only other row. */
function otherDeviceId(phone: Phone, name?: string): string {
  const rows = phone.all('[data-device]')
    .filter((row) => row.querySelector('[data-this-one]') === null)
    .filter((row) => name === undefined || (row.textContent ?? '').includes(name));
  if (rows.length !== 1) {
    throw new Error(`expected exactly one other device row${name ? ` named ${name}` : ''}, found ${rows.length}`);
  }
  return rows[0]!.getAttribute('data-device')!;
}

/** What is on a screen, as elements rather than as words.
 *
 *  A signature per element: its tag, its classes, and the names of its `data-`
 *  markers. Not its text, which carries clocks and relative times that differ
 *  between two readings of the same screen — and not node identity, since this
 *  app rebuilds its header on every render by design.
 *
 *  Used to say that a screen gained nothing, which is the whole of what a
 *  revoked phone is owed. */
function elementSignatures(phone: Phone): Set<string> {
  const seen = new Set<string>();
  for (const node of phone.all('*')) {
    const markers = node.getAttributeNames().filter((a) => a.startsWith('data-')).sort();
    seen.add(`${node.tagName}|${node.className}|${markers.join(',')}`);
  }
  return seen;
}

/** Waits for a phone to be showing the link as lost, and then for it to be
 *  showing it as up again. A linked state is a dot named only by its
 *  `aria-label`; a lost one is words. Read off the label, because the dot has
 *  no text and a text comparison would read every state as lost. */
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

// The whole act, in the order it happens on the server: the peer, then the
// identity, then the socket. Each of the three is asserted by the only thing
// that can see it — the helper's journal, the row leaving the list, and the
// other phone's own sockets — because a revoke that did two of the three
// leaves a state the operator cannot tell from a revoke that did all three.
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

    // What an ordinary outage looks like on the phone that is about to be
    // revoked — taken now, from a drop this story causes itself, so the
    // comparison at the end is against this app's own reconnecting screen
    // rather than against a list of sentences somebody wrote down. The
    // operator's decision is that a revoked phone sees exactly this and
    // nothing more.
    b.dropLink();
    await linkLost(b);
    const ordinaryOutage = elementSignatures(b);
    await linkBack(b);

    a.slide(`[data-revoke="${bId}"]`);
    await a.until('the row for B is gone from the devices list',
      () => a.$(`[data-device="${bId}"]`) === null, 15000);

    // The peer. One ask, about that device, at the address this stack invented
    // for it — the step no screen can show, and the one that must not be
    // skipped, since an identity removed while a tunnel stays up is the
    // partial removal the whole ordering exists to prevent.
    const asked = stack.helperRequests();
    expect(asked.length, `the helper was asked ${asked.length} times`).toBe(1);
    expect(asked[0]!.action).toBe('revoke_device');
    expect(asked[0]!.device_id).toBe(bId);
    expect(String(asked[0]!.ip).startsWith(TEST_TUNNEL_ADDRESS_BASE)).toBe(true);

    // The socket. Every connection watches for its own id, so this is the
    // revoked phone's own socket going away rather than an entry being removed
    // from a map somewhere.
    await b.until('the revoked phone holds no open socket', () => b.openSocketCount() === 0, 5000);

    // And it stays away: the app reconnects on its own backoff, and every
    // attempt is refused at the handshake because the identity it presents is
    // no longer in the registry. The server's own log is where that refusal is
    // visible — it is deliberately never said on the wire.
    await b.until('the server refuses the revoked phone\'s resume', () => readFileSync(
      path.join(stack.dir, 'server.log'), 'utf8',
    ).includes('unknown device key; refusing resume'), 15000);
    await linkLost(b);

    // The operator's decision, and the reason this story took a snapshot of an
    // ordinary outage: a revoked phone is told nothing. No sentence, no
    // stop-retrying, no element that an ordinary dropped link does not also
    // produce.
    const afterRevoke = elementSignatures(b);
    const gained = [...afterRevoke].filter((sig) => !ordinaryOutage.has(sig));
    expect(gained, 'the revoked phone gained something an ordinary outage does not show').toEqual([]);
    // Elements rather than words, and the word list that was here first is why:
    // this screen shows a resident's working directory, so the story's own
    // stack directory (`revoke-full`) matched a search for "revok" and failed
    // an assertion about a sentence nobody had written. A list of forbidden
    // words is a guess at what a future sentence would say; "no element an
    // ordinary outage does not also produce" is the property itself.

    // The phone that did the revoking is untouched by any of it.
    expect(a.$('[data-link-lost]')).toBeNull();
    expect(a.all('[data-device]').length).toBe(1);
  }, revocable);
}, 120000);

// Absent, not disabled — on the one row where a working control would take
// this phone's own access away. Asserted on a stack where every other row
// *does* carry one, so it cannot pass by a screen that draws no sliders at
// all, which is what the same assertion proves on a stack with no addresses.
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

// A record from before the address was ever recorded. Nothing has positively
// removed its peer, so the phone offers no slider at all. The desk note the
// server still sends is not drawn, by the operator's ruling: every device
// paired from now on has an address, and the one old record is removed at the
// desk by a command given to the operator directly.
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
    // Its fingerprint is still on the row, on the quieter second line.
    expect(row.querySelector('[data-enrolled]')?.textContent).toContain(oldId.slice(0, 16));
    expect(row.querySelector('[data-last-connected]')?.textContent).toBe('Last connection unknown');
    // Nothing was asked of the helper: this row never offered the tap that
    // would ask.
    expect(stack.helperRequests()).toEqual([]);
  }, {
    ...revocable,
    seedRegistry: (registryPath) => seedDevice(registryPath, 'An August phone', 'a', null),
  });
}, 120000);

// The operator's decision of 5 September, and the only end-to-end cover for
// it. A record whose address the live interface no longer holds — the helper
// removed that peer already, or a desk `wg-revoke` did — is *finished* by a
// phone revoke. `unknown-address` means the tunnel half is already true, so
// the identity removal and the socket close run exactly as they would after a
// successful peer removal, and the row clears. Refusing there would leave a
// row no phone could ever clear, which is the partial removal that was ruled
// out.
runIf('a peer the interface no longer holds is still a full removal', async () => {
  await story('revoke-peer-already-gone', async (stack) => {
    const a = new Phone(stack);
    await a.open();
    a.tap('[data-open-settings]');
    await a.until('the devices list has the seeded record on it',
      () => a.all('[data-device]').length === 2, 10000);

    const goneId = otherDeviceId(a, 'A retired phone');
    // The row is offered a slider: the record carries an address, and that is
    // the whole of what makes a removal from the phone complete.
    a.slide(`[data-revoke="${goneId}"]`);
    await a.until('the retired phone\'s row is gone',
      () => a.$(`[data-device="${goneId}"]`) === null, 15000);

    // The ask was made and answered `unknown-address`; the run continued. A
    // build that treated that word as a refusal would leave the row exactly
    // where it was, with the same one journal entry behind it.
    const asked = stack.helperRequests();
    expect(asked.length).toBe(1);
    expect(asked[0]!.device_id).toBe(goneId);
    expect(asked[0]!.ip).toBe('10.7.0.9');
  }, {
    ...revocable,
    // Deliberately outside the base this stack's helper answers for, which is
    // what makes the helper say `unknown-address` — its own word for "no peer
    // here at that address", not a fixture failing to recognise something.
    seedRegistry: (registryPath) => seedDevice(registryPath, 'A retired phone', 'c', '10.7.0.9'),
  });
}, 120000);
