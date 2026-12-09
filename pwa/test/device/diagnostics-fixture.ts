import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Stack } from '../walkthrough/server.js';

export const DIAGNOSTICS_FIXTURE_ROWS = 1_000;

export async function seedDiagnosticsHistory(stack: Stack): Promise<void> {
  const name = 'history-probe';
  const model = await stack.startResident(name);
  await stack.waitForResidentSession(model);
  await stack.withControlPlaneStopped(({ traceDir }) => {
    const rows = Array.from({ length: DIAGNOSTICS_FIXTURE_ROWS }, (_, index) => {
      const seq = index + 1;
      return JSON.stringify({
        v: 2, channel: `trace/${model}`, model_id: model, seq, ts: seq,
        type: 'trace', content_type: 'application/json',
        body: { type: 'assistant', message: { content: [{ type: 'text', text: `history row ${seq}` }] } },
      });
    });
    writeFileSync(join(traceDir, `trace%2F${model}.jsonl`), rows.join('\n') + '\n');
  });
}
