// The pairing screens, in real WebKit at iPhone metrics, against a real
// `tunneld`. A device opened for the first time shows a code. The desk side
// of `sudo tunneld add-device` is driven here through the daemon's own
// `admin.sock`, exactly the two requests the command sends: open a pairing
// step for the device's tunnel address, then approve the code typed.
//
// The operator's layout rules for the fallback (verbatim, 9 November): "It
// should be the width of the screen with some margins and 3 lines of
// characters tall at least. The name text box should probably go before the
// key textbox."
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`.
import { test, expect, afterEach } from 'vitest';
import net from 'node:net';
import path from 'node:path';
import { readFileSync } from 'node:fs';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { until } from '../walkthrough/server.js';
import { PAIR_RETRY_MAX_MS } from '../../src/views/pairing.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** One request on the daemon's `admin.sock`, one answer line. */
function admin(dir: string, request: unknown): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection(path.join(dir, 'admin.sock'));
    let buf = '';
    sock.on('data', (d) => { buf += d.toString(); });
    sock.on('end', () => {
      try { resolve(JSON.parse(buf.trim()) as Record<string, unknown>); } catch (e) { reject(e); }
    });
    sock.on('error', reject);
    sock.write(`${JSON.stringify(request)}\n`);
  });
}

function enrolledNames(dir: string): string[] {
  const reg = JSON.parse(readFileSync(path.join(dir, 'registry.json'), 'utf8')) as { devices?: { name: string }[] };
  return (reg.devices ?? []).map((d) => d.name);
}

/** Every listed box sits inside the column with a margin on each side. */
async function inMargins(screen: Screen, selectors: string[]): Promise<void> {
  const width = await screen.page.evaluate(() => document.documentElement.clientWidth);
  for (const sel of selectors) {
    const b = await screen.box(sel);
    expect(b.x, `${sel} has a left margin`).toBeGreaterThanOrEqual(8);
    expect(width - (b.x + b.width), `${sel} has a right margin`).toBeGreaterThanOrEqual(8);
    expect(b.width, `${sel} spans the column`).toBeGreaterThanOrEqual(width - 48);
  }
}

runIf('a new device shows a code, and the code typed at the computer pairs it', async () => {
  await deviceStory('pairing-by-code', async (stack, screen) => {
    await screen.open({ unpaired: true });
    await screen.resize(390, 844);
    await screen.waitForSelector('[data-pair-code]');
    await screen.waitForText('Pair this device.');
    await screen.waitForText('Type this code on the computer:');
    await screen.assertNoOverflow();
    await inMargins(screen, ['[data-pair-code]', '[data-pair-fallback]']);
    expect((await screen.box('[data-pair-fallback]')).height).toBeGreaterThanOrEqual(44);
    await screen.shot('p1-code-390x844', { fullPage: false });

    const opened = await admin(stack.dir, { open_pairing: { peer_ip: '10.7.0.5', name: 'iPad', ttl_ms: 15 * 60_000 } });
    const session = opened['session'] as string;
    expect(session, JSON.stringify(opened)).toBeTruthy();
    // The phone asked before the step opened and was told so. It asks again
    // within its longest wait, still showing the same code.
    const answer = await until('the computer approves the code the phone shows', async () => {
      const code = await screen.page.locator('[data-pair-code]').getAttribute('data-pair-code');
      const a = await admin(stack.dir, { approve_pairing: { session, code } });
      return a['paired'] ? a : null;
    }, PAIR_RETRY_MAX_MS * 2);
    expect(answer['paired']).toBeTruthy();
    await screen.page.waitForSelector('[data-pairing]', { state: 'detached' });
    await screen.waitForSelector('[data-open-settings]');
    expect(enrolledNames(stack.dir)).toContain('iPad');
    await screen.shot('p1-paired-landing-390x844', { fullPage: false });
  }, { fakeTunnelAddresses: true });
}, 120_000);

// P0, with the engine's own answer: a WebKit tab is not the app opened from
// the Home Screen, so it says where to open it and asks nothing.
runIf('a Safari tab shows P0, asks for no code, and the paste route is still there', async () => {
  await deviceStory('pairing-safari-tab', async (_stack, screen) => {
    await screen.open({ unpaired: true, standalone: false });
    await screen.resize(390, 844);
    await screen.waitForSelector('[data-pairing="home"]');
    await screen.waitForText('Open Tunel from the Home Screen to pair.');
    expect(await screen.page.locator('[data-pair-code]').count()).toBe(0);
    const asked = await screen.page.evaluate(() =>
      performance.getEntriesByType('resource').map((e) => e.name).filter((n) => n.includes('/server-key') || n.includes('/ws')));
    expect(asked).toEqual([]);
    await screen.assertNoOverflow();
    expect((await screen.box('[data-pair-fallback]')).height).toBeGreaterThanOrEqual(44);
    await screen.shot('p0-safari-tab-390x844', { fullPage: false });
    await screen.page.locator('[data-pair-fallback]').tap();
    await screen.waitForSelector('[data-pairing="paste"]');
  });
}, 120_000);

runIf('the fallback: a name, then the computer text at least three lines tall, then Pair', async () => {
  await deviceStory('pairing-by-paste', async (stack, screen) => {
    await screen.open({ unpaired: true });
    await screen.resize(390, 844);
    await screen.page.locator('[data-pair-fallback]').tap();
    await screen.waitForSelector('[data-pairing="paste"]');
    await screen.assertNoOverflow();
    await inMargins(screen, ['[data-pair-name]', '[data-pair-text]', '[data-pair-submit]']);
    const name = await screen.box('[data-pair-name]');
    const text = await screen.box('[data-pair-text]');
    expect(name.y + name.height, 'the name field comes first').toBeLessThanOrEqual(text.y);
    const line = parseFloat(await screen.computed('[data-pair-text]', 'line-height'));
    expect(text.height, 'three lines of the computer text').toBeGreaterThanOrEqual(3 * line);
    expect(parseFloat(await screen.computed('[data-pair-text]', 'font-size'))).toBeGreaterThanOrEqual(16);
    expect(await screen.page.locator('[data-pair-text]').getAttribute('placeholder')).toBe('Paste the text the computer printed.');
    await screen.shot('p2-paste-390x844', { fullPage: false });

    await screen.page.locator('[data-pair-text]').fill(stack.pairUrl());
    await screen.page.locator('[data-pair-submit]').tap();
    await screen.waitForText('Enter a name.');
    await screen.shot('p2-no-name-390x844', { fullPage: false });

    await screen.page.locator('[data-pair-name]').fill('Spare iPad');
    await screen.page.locator('[data-pair-submit]').tap();
    await screen.page.waitForSelector('[data-pairing]', { state: 'detached' });
    await screen.waitForSelector('[data-open-settings]');
    expect(enrolledNames(stack.dir)).toContain('Spare iPad');
  });
}, 120_000);
