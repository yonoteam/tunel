// Run a live harness through the daemon stack and inspect it in WebKit at
// iPhone metrics. Record observations in `smoke-report.json` beside traces
// and screenshots, then report all findings in one final assertion.
// The harness-compat wrapper selects the harness and a cheap-model binary.
// This smoke spends real turns and is not a gate. The gate uses fixtures.
import { test, expect, afterEach } from 'vitest';
import { readdirSync, readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const harness = process.env.TUNEL_SUBAGENT_SMOKE;
const bin = process.env.TUNEL_SUBAGENT_SMOKE_BIN;
const runIf = test.runIf((harness === 'claude' || harness === 'codex') && bin !== undefined && deviceReady());

// Use the concurrent-siblings capture prompt for each harness.
const PROMPT = harness === 'codex'
  ? 'Spawn two sub-agents with spawn_agent in parallel, in one step, task names sib-a and sib-b. Each sub-agent\'s message: "Reply with exactly: child <name> done". End your turn as soon as the sub-agents are spawned; do not wait for them.'
  : 'In one single message, make two Agent tool calls in parallel, both with run_in_background: true. Descriptions: "sib-a", "sib-b". Each sub-agent\'s prompt: "Reply with exactly: child <description> done". End your turn as soon as the sub-agents are launched; do not wait for them and do not summarise them.';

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
    // Wait for shim registration. Launch acknowledgement precedes it, and
    // chat sent in that interval is refused.
    await expect.poll(() => stack.registryState(ownerId), { timeout: 60_000 }).toBe('running');
    await page.locator('[data-chat]').fill(PROMPT);
    await screen.slide('[data-send]');

    await page.locator('[data-session-pane="spawned"]').tap({ timeout: 180_000 });
    const rows = page.locator('[data-spawned-child]:not([data-spawned-unidentified])');
    let dots: (string | null)[] = [];
    // Record an expired child wait as a finding so the smoke can inspect
    // remaining evidence before its final assertion.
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

    // Check child reply channels separately from the parent's channel.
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
      // Unrecognized records render as raw JSON and can indicate a changed
      // harness protocol.
      const raw = await page.locator('[data-tail] [data-raw]').count();
      if (raw > 0) findings.push(`${id}: ${raw} unrecognised record(s) on screen`);
      await page.locator('[data-back]').tap();
      await page.locator('[data-session-pane="spawned"][aria-selected="true"]').waitFor();
    }
    // The prompt itself names the expected child text. Look for a duplicate
    // in model replies, excluding the prompt record.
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
