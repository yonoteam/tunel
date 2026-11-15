// Real server + WebKit proof of the native task identity presentation. Native
// metadata is a durable fixture, not a live Codex claim; native_adapter.rs
// separately proves Hume's versioned raw metadata becomes this projection.
import { test, expect, afterEach } from 'vitest';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

runIf('Codex task labels lead nicknames and duplicate task labels open distinct children', async () => {
  await deviceStory('native-task-label', async (stack, screen) => {
    await screen.open();
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill('Identity parent');
    await page.locator('[data-new-dir]').fill('identity-parent');
    await page.locator('[data-harness="codex"]').tap();
    await page.locator('[data-create-launch]').tap();
    await page.locator('[data-session]').waitFor();
    const ownerId = (await page.locator('[data-session]').getAttribute('data-session'))!;
    const registryPath = path.join(stack.dir, 'residents.json');
    const registry = () => JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, any>;
    await expect.poll(() => registry()[ownerId]?.session_id, { timeout: 30_000 }).toBeTruthy();
    const ownerSession = registry()[ownerId].session_id as string;
    expect(registry()[ownerId].harness).toBe('codex');
    const rows = ['Hume', 'Newton', 'Legacy nickname'].map((name, index) => {
      const agent = `identity-agent-${index}`;
      const hash = createHash('sha256');
      for (const component of [ownerId, ownerSession, agent]) {
        const bytes = Buffer.from(component);
        const size = Buffer.alloc(8); size.writeBigUInt64BE(BigInt(bytes.length));
        hash.update(size); hash.update(bytes);
      }
      return { id: `native-${hash.digest('hex')}`, name, agent, label: index < 2 ? 'astra_pwa_correction' : undefined };
    });
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const records: Record<string, unknown> = {};
      for (const row of rows) {
        records[row.id] = {
          key: { execution_owner_id: ownerId, harness_session_id: ownerSession, native_agent_id: row.agent },
          parent_thread_id: ownerSession, display_name_hint: row.name, native_task_label: row.label,
          model_id: row.id, generation: 1, source_cursor: 0, scope: 'owner-unit', state: 'completed',
          capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
            model_selection: false, compaction: false, file_root: false },
          tombstoned: false, created_at: Date.now(), updated_at: Date.now(),
        };
        writeFileSync(path.join(traceDir, `trace%2F${row.id}.jsonl`), `${JSON.stringify({
          v: 2, channel: `trace/${row.id}`, model_id: row.id, seq: 1, ts: Date.now(),
          type: 'trace', content_type: 'application/json', body: {
            event_id: `identity-${row.agent}`, raw: { method: 'native/history', params: {
              threadId: row.agent, turnId: 'completed-turn', item: {
                id: `answer-${row.agent}`, type: 'agentMessage', text: `Completed task receipt belonging only to ${row.name}.`,
              },
            } },
          },
        })}\n`);
      }
      const control = path.join(traceDir, 'control');
      mkdirSync(control, { recursive: true });
      writeFileSync(path.join(control, 'native.json'), JSON.stringify({ records }));
    });
    // Startup has now materialized the NativeStore bindings. Complete the
    // fixture's trace-ingestion side effects only while CP is stopped, just
    // as production ingestion writes source activity and byte accounting.
    // Otherwise the row claims epoch-zero activity despite holding a receipt.
    await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
      const projected = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, any>;
      for (const row of rows) {
        const frames = readFileSync(path.join(traceDir, `trace%2F${row.id}.jsonl`), 'utf8');
        const receipt = JSON.parse(frames.trim());
        expect(projected[row.id], `${row.name}: native binding projected before trace accounting`).toBeDefined();
        projected[row.id].last_trace_ts = receipt.ts;
        projected[row.id].disk_bytes = Buffer.byteLength(frames);
      }
      writeFileSync(registryPath, JSON.stringify(projected));
    });
    for (const row of rows) {
      const frames = readFileSync(path.join(stack.dir, 'traces', `trace%2F${row.id}.jsonl`), 'utf8');
      const receipt = JSON.parse(frames.trim());
      expect(receipt.channel).toBe(`trace/${row.id}`);
      expect(receipt.body.raw.params.item.text).toBe(`Completed task receipt belonging only to ${row.name}.`);
      expect(registry()[row.id].last_trace_ts, `${row.name}: durable source activity`).toBe(receipt.ts);
      expect(registry()[row.id].disk_bytes, `${row.name}: durable trace bytes`).toBe(Buffer.byteLength(frames));
    }
    await page.reload();
    await page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-finished-children] button').tap();
    for (const row of rows) {
      const open = page.locator(`[data-open-spawned-child="${row.id}"]`);
      await open.waitFor();
      expect(await open.getAttribute('aria-label')).toBe(row.label ? `Open ${row.label} (${row.name})` : `Open ${row.name}`);
      if (row.label) {
        expect(await open.locator('.spawned-task-label').textContent()).toBe(row.label);
        expect(await open.locator('.spawned-nickname').textContent()).toBe(row.name);
        const geometry = await open.evaluate((node) => {
          const label = node.querySelector('.spawned-task-label')!;
          const nick = node.querySelector('.spawned-nickname')!;
          return { primaryTop: label.getBoundingClientRect().top, nicknameTop: nick.getBoundingClientRect().top,
            primaryFont: parseFloat(getComputedStyle(label).fontSize), nicknameFont: parseFloat(getComputedStyle(nick).fontSize),
            height: node.getBoundingClientRect().height };
        });
        expect(geometry.primaryTop).toBeLessThan(geometry.nicknameTop);
        expect(geometry.primaryFont).toBeGreaterThan(geometry.nicknameFont);
        expect(geometry.height).toBeGreaterThanOrEqual(44);
      } else expect(await open.locator('.spawned-task-label').count()).toBe(0);
    }
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      // Two frames to start the scheme's transitions, then every finite one finished.
      await page.evaluate(async () => {
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        await Promise.all(document.getAnimations()
          .filter((a) => a.effect?.getComputedTiming().endTime !== Infinity)
          .map((a) => a.finished.catch(() => undefined)));
      });
      await screen.assertNoOverflow();
      await screen.shot(`spawned-task-label-${colorScheme}`, { fullPage: false });
    }
    await page.locator('[data-edit-residents]').tap();
    const humeBox = page.getByRole('checkbox', { name: 'astra_pwa_correction (Hume)', exact: true });
    const newtonBox = page.getByRole('checkbox', { name: 'astra_pwa_correction (Newton)', exact: true });
    await humeBox.tap();
    expect(await humeBox.isChecked()).toBe(true);
    expect(await newtonBox.isChecked()).toBe(false);
    expect(await humeBox.getAttribute('data-bulk-select')).toBe(rows[0]!.id);
    await screen.shot('edit-task-label-dark', { fullPage: false });
    await page.locator('[data-bulk-done]').tap();
    for (const row of rows.slice(0, 2)) {
      await page.locator(`[data-open-spawned-child="${row.id}"]`).tap();
      await page.locator(`[data-session="${row.id}"]`).waitFor();
      // A mounted session is not a delivered tail. Wait on the record using
      // the device suite's normal semantic readiness primitive, then assert
      // the exact child's contents immediately (never retry the tap or seed
      // the browser cache). Full-suite diagnosis measured the receipt arriving
      // after the old expect.poll default deadline, intact on the same route.
      const receipt = `Completed task receipt belonging only to ${row.name}.`;
      await screen.waitForText(receipt);
      expect(await page.locator(`[data-session="${row.id}"] [data-tail]`).innerText()).toContain(receipt);
      const other = rows.find((candidate) => candidate.label && candidate.id !== row.id)!;
      expect(await page.locator('[data-tail]').innerText()).not.toContain(`belonging only to ${other.name}`);
      await screen.shot(`child-${row.name.toLowerCase()}`, { fullPage: false });
      await page.locator('[data-back]').tap();
      await page.locator(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`).waitFor();
    }
  });
}, 180_000);
