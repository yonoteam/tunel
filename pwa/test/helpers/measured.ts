import { readFileSync } from 'node:fs';
import { join } from 'node:path';

/** One stored body from the 2026-10-20 capture fixture, by its `_shape`, with
 *  the naming key taken off so the reader sees exactly what the shim stored. */
export function measured(shape: string): Record<string, unknown> {
  const path = join(__dirname, '../fixtures/harness-2026-10-20/trace-records.jsonl');
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (line.trim() === '') continue;
    const { _shape, ...body } = JSON.parse(line) as Record<string, unknown>;
    if (_shape === shape) return body;
  }
  throw new Error(`no fixture line for ${shape}`);
}
