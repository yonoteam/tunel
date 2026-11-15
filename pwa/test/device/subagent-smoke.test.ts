// The sub-agent smoke: one live run of a real harness through the real stack,
// read in WebKit at iPhone metrics. Not a gate and not fail-fast. It records
// what it saw in smoke-report.json beside its trace and screenshots, and fails
// once, at the end, listing everything it found wrong.
//
// Runs only from a harness-compat wrapper script, which names
// the harness and points the stack at a cheap-model wrapper of the installed
// binary. It spends real turns; nothing else in the suite does.
import { test, expect, afterEach } from 'vitest';
import { readdirSync, readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const harness = process.env.TUNEL_SUBAGENT_SMOKE;
const bin = process.env.TUNEL_SUBAGENT_SMOKE_BIN;
const runIf = test.runIf((harness === 'claude' || harness === 'codex') && bin !== undefined && deviceReady());

// The Step 1 capture's concurrent-siblings prompt for each harness.
const PROMPT = harness === 'codex'
  ? 'Spawn two sub-agents with spawn_agent in parallel, in one step, task names sib-a and sib-b. Each sub-agent\'s message: "Reply with exactly: child <name> done". End your turn as soon as the sub-agents are spawned; do not wait for them.'
  : 'In one single message, make two Agent tool calls in parallel, both with run_in_background: true. Descriptions: "sib-a", "sib-b". Each sub-agent\'s prompt: "Reply with exactly: child <description> done". End your turn as soon as the sub-agents are launched; do not wait for them and do not summarise them.';

/** Every text a channel's stored records carry, as one string. */
function channelText(dir: string, channel: string): string {
  const file = path.join(dir, 'traces', `${encodeURIComponent(channel)}.jsonl`);
  try { return readFileSync(file, 'utf8'); } catch { return ''; }
}

runIf(`a live ${harness} parent's sub-agents reach the phone apart from it`, async () => {
  await deviceStory(`subagent-smoke-${harness}`, async (stack, screen) => {
    const findings: string[] = [];
    const seen: Record<string, unknown> = { harness };
    await screen.open();
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill(`Smoke ${harness}`);
    await page.locator('[data-new-dir]').fill(`smoke-${harness}`);
    await page.locator(`[data-harness="${harness === 'codex' ? 'codex' : 'claude-code'}"]`).tap();
    await page.locator('[data-create-launch]').tap();
    await page.locator('[data-chat]').waitFor({ timeout: 60_000 });
    const ownerId = (await page.locator('[data-session]').getAttribute('data-session'))!;
    // A message typed before the resident's shim connects is refused (the
    // launch acks when the unit starts, not when the shim registers).
    await expect.poll(() => stack.registryState(ownerId), { timeout: 60_000 }).toBe('running');
    await page.locator('[data-chat]').fill(PROMPT);
    await screen.slide('[data-send]');

    // Children, as the phone draws them, given a few minutes to finish.
    await page.locator('[data-session-pane="spawned"]').tap({ timeout: 180_000 });
    const rows = page.locator('[data-spawned-child]:not([data-spawned-unidentified])');
    let dots: (string | null)[] = [];
    // A smoke records what it found rather than failing, so a wait that runs
    // out is a finding below, not an error here.
    await screen.waitFor(async () => {
      dots = await rows.locator('[data-status-dot]').evaluateAll((nodes) => nodes.map((n) => n.getAttribute('data-status-dot')));
      return dots.length >= 2 && dots.every((d) => d === 'inactive');
    }, 'two finished child rows', 240_000).catch(() => {});
    seen.children = dots.length;
    seen.dots = dots;
    seen.unidentified = await page.locator('[data-spawned-unidentified]').count();
    if (dots.length !== 2) findings.push(`expected two child rows, saw ${dots.length}`);
    if (!dots.every((d) => d === 'inactive')) findings.push(`children not all finished: ${dots.join(',')}`);
    await screen.shot('spawned-pane');

    // Each child opens on words of its own, none of which are the parent's.
    const parentText = channelText(stack.dir, `trace/${ownerId}`);
    const ids = await rows.evaluateAll((nodes) => nodes.map((n) => n.getAttribute('data-spawned-child')!));
    for (const [index, id] of ids.entries()) {
      await page.locator(`[data-open-spawned-child="${id}"]`).tap();
      await page.locator(`[data-session="${id}"]`).waitFor();
      const match = /child sib-[ab] done/.exec(channelText(stack.dir, `trace/${id}`));
      if (match) await screen.waitForText(match[0]).catch(() => {});
      await screen.shot(`child-${index}`);
      if (!match) findings.push(`${id}: no "child sib-x done" in its own conversation`);
      else if (!(await screen.text()).includes(match[0])) findings.push(`${id}: its words are stored but not on screen`);
      // A record the app has no reading for is drawn as raw JSON: legible to
      // nobody, and the first sign a harness has moved.
      const raw = await page.locator('[data-tail] [data-raw]').count();
      if (raw > 0) findings.push(`${id}: ${raw} unrecognised record(s) on screen`);
      await page.locator('[data-back]').tap();
      await page.locator('[data-session-pane="spawned"][aria-selected="true"]').waitFor();
    }
    // The parent's own prompt names the words; a child's reply in the parent
    // would be a second copy of them in a model record.
    const parentReplies = parentText.split('\n').filter((line) => /child sib-[ab] done/.test(line)
      && /"(assistant|agentMessage)"/.test(line) && !line.includes(PROMPT.slice(0, 40)));
    if (parentReplies.length > 0) findings.push(`a child's reply reached the parent: ${parentReplies[0]!.slice(0, 200)}`);
    seen.childChannels = readdirSync(path.join(stack.dir, 'traces')).filter((f) => f.startsWith('trace%2Fnative-')).length;

    const out = path.resolve(stack.dir, '..', '..', '..', 'device', `subagent-smoke-${harness}`);
    mkdirSync(out, { recursive: true });
    writeFileSync(path.join(out, 'smoke-report.json'), `${JSON.stringify({ ...seen, findings, stack: stack.dir }, null, 2)}\n`);
    expect(findings).toEqual([]);
  }, { claudeBin: harness === 'claude' ? bin : undefined, codexBin: harness === 'codex' ? bin : undefined });
}, 600_000);
