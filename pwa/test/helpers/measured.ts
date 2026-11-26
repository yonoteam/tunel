import { readFileSync } from 'node:fs';
import { join } from 'node:path';

/** Remove the fixture's `_shape` label so the input matches the body stored
 *  by the shim in the 2026-10-20 capture. */
export function measured(shape: string): Record<string, unknown> {
  const path = join(__dirname, '../fixtures/harness-2026-10-20/trace-records.jsonl');
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (line.trim() === '') continue;
    const { _shape, ...body } = JSON.parse(line) as Record<string, unknown>;
    if (_shape === shape) return body;
  }
  throw new Error(`no fixture line for ${shape}`);
}
