// Every slider that spans the screen sits at the Send slider's distance from
// both screen edges: Stop, a sub-agent's red Cancel and its parent's Stop,
// and a device's remove slider in Settings. On the deploy and root cards the
// approve slider is followed by a red decline slider; after the approve slide
// the PIN box, its confirm arrow inside, takes the slider's place and decline
// stays below. Measured in WebKit at 414×896 (the Home Screen app's size),
// with every control above the fold.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, never
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const W = 414;
const H = 896;

interface Edges { left: number; right: number; top: number; bottom: number }

async function edges(screen: Screen, selector: string): Promise<Edges> {
  return screen.page.evaluate((sel) => {
    const r = document.querySelector(sel)!.getBoundingClientRect();
    return { left: r.left, right: window.innerWidth - r.right, top: r.top, bottom: r.bottom };
  }, selector);
}

/** The native control store's id for a sub-agent, as the control plane derives it. */
function nativeId(ownerId: string, sessionId: string, agent: string): string {
  const hash = createHash('sha256');
  for (const component of [ownerId, sessionId, agent]) {
    const bytes = Buffer.from(component);
    const size = Buffer.alloc(8); size.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(size); hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

/** One running native sub-agent the operator may cancel, under `owner`. */
async function seedCancellableChild(stack: Stack, owner: string): Promise<string> {
  let id = '';
  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { session_id: string }>;
    const sessionId = registry[owner]!.session_id;
    id = nativeId(owner, sessionId, 'survey');
    const control = path.join(traceDir, 'control');
    mkdirSync(control, { recursive: true });
    const now = Date.now();
    writeFileSync(path.join(control, 'native.json'), `${JSON.stringify({ records: { [id]: {
      key: { execution_owner_id: owner, harness_session_id: sessionId, native_agent_id: 'survey' },
      parent_thread_id: sessionId, display_name_hint: 'survey', model_id: id,
      generation: 1, source_cursor: 0, scope: 'owner-unit', state: 'running',
      capabilities: { direct_input: false, cooperative_cancel: true, context_usage: false,
        model_selection: false, compaction: false, file_root: false },
      tombstoned: false, created_at: now, updated_at: now,
    } } }, null, 2)}\n`);
  });
  return id;
}

/** This phone plus one other device with a tunnel address, so Settings
 *  offers the other's remove slider. */
function seedTwo(registryPath: string): void {
  const hex = (seed: string) => seed.repeat(64).slice(0, 64);
  writeFileSync(registryPath, JSON.stringify({
    devices: [
      { device_id: hex('b'), name: 'ipad', noise_pub: hex('bn'), sign_pub: hex('b'),
        enrolled_at: Date.UTC(2026, 10, 7), last_ip: '10.7.0.9', last_seen_at: Date.UTC(2026, 7, 23) },
    ],
    tokens: [],
  }, null, 2));
}

// Mutation: drop `.native-actionbar > .slider`'s margin; Cancel and the
// parent's Stop touch the screen edges and the left-edge check fails.
runIf('every slider across the screen keeps the Send slider\'s edges, and Cancel is a red slider', async () => {
  await deviceStory('sliders-one-edge', async (stack, screen) => {
    const owner = await stack.startResident('planner');
    await stack.waitForResidentSession(owner);
    const child = await seedCancellableChild(stack, owner);
    await screen.open({ viewport: { width: W, height: H } });
    expect(screen.page.viewportSize()).toEqual({ width: W, height: H });

    // Settings first: a device's remove slider.
    await screen.waitForSelector('[data-open-settings]');
    await screen.page.locator('[data-open-settings]').first().tap();
    await screen.waitForSelector('[data-revoke]', 20_000);
    await screen.page.locator('[data-revoke]').first().scrollIntoViewIfNeeded();
    const revoke = await edges(screen, '[data-revoke]');
    await screen.assertNoOverflow();
    await screen.page.locator('[data-settings-back]').first().tap();

    await screen.tap('planner');
    await screen.waitForSelector('[data-send]');
    const send = await edges(screen, '[data-send]');
    expect(send.left, 'the Send slider sits in from the screen edge').toBeGreaterThan(0);
    expect([revoke.left, revoke.right], 'a device\'s remove slider').toEqual([send.left, send.left]);
    const stop = await edges(screen, '[data-stop]');
    expect([stop.left, stop.right], 'Stop').toEqual([send.left, send.left]);

    await screen.page.locator('[data-session-pane="spawned"]').tap();
    await screen.page.locator(`[data-open-spawned-child="${child}"]`).first().tap();
    await screen.waitForSelector('[data-cancel-native]');
    await screen.waitForSelector('[data-native-owner-stop]');
    expect(await screen.page.locator('[data-cancel-native]').first().getAttribute('class'))
      .toContain('slider--halt');
    const sendHere = await edges(screen, '[data-send]');
    for (const sel of ['[data-cancel-native]', '[data-native-owner-stop]']) {
      const e = await edges(screen, sel);
      expect([e.left, e.right], sel).toEqual([sendHere.left, sendHere.left]);
      expect(e.bottom, `${sel} is above the fold`).toBeLessThanOrEqual(H);
    }
    const knob = await screen.box('[data-cancel-native] [data-slider-knob]');
    expect(knob.height, 'the Cancel knob is a finger target').toBeGreaterThanOrEqual(44);
    await screen.assertNoOverflow();
    await screen.shot('sub-agent-cancel-414x896', { fullPage: false });
  }, { fakeTunnelAddresses: true, seedRegistry: seedTwo });
}, 120_000);

/** The approve section's visible controls of a card, top to bottom. */
async function drawn(screen: Screen, kind: 'deploy' | 'root'): Promise<string[]> {
  return screen.page.evaluate((k) => {
    const section = document.querySelector(`[data-${k}-approve-section]`)!;
    return Array.from(section.children)
      .filter((c) => (c as HTMLElement).getBoundingClientRect().height > 0)
      .sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top)
      .flatMap((c) => c.hasAttribute(`data-${k}-slide`) ? ['approve']
        : c.classList.contains('pin-box') ? ['pin box']
          : c.hasAttribute(`data-${k}-decline`) ? ['decline'] : []);
  }, kind);
}

// Mutation: put the root card's decline slider back above the approve
// slider; its order reads decline, approve.
runIf('the deploy and root cards: approve, red decline below, then the PIN box in the slider\'s place', async () => {
  await deviceStory('approve-decline-cards', async (stack, screen) => {
    const { requestId: deployId } = await stack.stageDeployCard({ claimed_summary: 'Weekly limits show the reset time' });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === deployId,
    );
    const { requestId: rootId } = await stack.stageRootCard({ argv: ['/usr/bin/apt-get', 'install', '-y', 'ripgrep'], cwd: '/home/op' });
    await screen.open({ viewport: { width: W, height: H } });
    expect(screen.page.viewportSize()).toEqual({ width: W, height: H });
    await screen.waitForSelector(`[data-deploy-request="${deployId}"]`);
    await screen.waitForSelector(`[data-root-card="${rootId}"]`);

    for (const kind of ['deploy', 'root'] as const) {
      expect(await drawn(screen, kind), `${kind} before the slide`).toEqual(['approve', 'decline']);
      expect(await screen.page.locator(`[data-${kind}-decline]`).first().getAttribute('class')).toContain('slider--halt');
      const approve = await edges(screen, `[data-${kind}-slide]`);
      const decline = await edges(screen, `[data-${kind}-decline]`);
      expect([decline.left, decline.right], `${kind}: both sliders keep the card's inset`)
        .toEqual([approve.left, approve.right]);
      expect(decline.bottom, `${kind}: decline is above the fold`).toBeLessThanOrEqual(H);
    }
    expect(await screen.page.locator('[data-root-card] button', { hasText: /^Decline$/ }).count(),
      'the root card has no Decline button').toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('cards-before-slide-414x896', { fullPage: false });

    for (const kind of ['deploy', 'root'] as const) {
      await screen.slide(`[data-${kind}-slide]`);
      await screen.waitForSelector(`[data-${kind}-pin]:not([disabled])`);
      expect(await drawn(screen, kind), `${kind} after the slide`).toEqual(['pin box', 'decline']);
      const box = await edges(screen, `[data-${kind}-approve-section] .pin-box`);
      const go = await edges(screen, `[data-${kind}-submit]`);
      expect(go.left, `${kind}: the arrow is inside the PIN box`).toBeGreaterThanOrEqual(box.left);
      expect(go.right, `${kind}: the arrow is inside the PIN box`).toBeGreaterThanOrEqual(box.right);
      expect(go.top).toBeGreaterThanOrEqual(box.top);
      expect(go.bottom).toBeLessThanOrEqual(box.bottom);
      const goBox = await screen.box(`[data-${kind}-submit]`);
      expect(goBox.height, `${kind}: the arrow is a finger target`).toBeGreaterThanOrEqual(44);
      const decline = await edges(screen, `[data-${kind}-decline]`);
      expect(decline.bottom, `${kind}: decline is above the fold after the slide`).toBeLessThanOrEqual(H);
      expect(parseFloat(await screen.computed(`[data-${kind}-pin]`, 'font-size'))).toBeGreaterThanOrEqual(16);
    }
    await screen.assertNoOverflow();
    await screen.shot('cards-after-slide-414x896', { fullPage: false });
  });
}, 120_000);
