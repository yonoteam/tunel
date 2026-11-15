import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';

const RUST = path.resolve(__dirname, '../../../crates/proto/src/preview.rs');

/** Evaluates the small arithmetic a Rust byte constant is written as —
 *  `32 * 1024 * 1024`, underscores and all — without handing the file's text
 *  to an evaluator. Sums of products and nothing else; anything the shape does
 *  not cover comes back `null` and fails the test loudly rather than quietly
 *  agreeing. */
function value(expr: string): number | null {
  const terms = expr.replace(/_/g, '').split('+');
  let total = 0;
  for (const term of terms) {
    let product = 1;
    for (const factor of term.split('*')) {
      const n = Number(factor.trim());
      if (!Number.isFinite(n)) return null;
      product *= n;
    }
    total += product;
  }
  return total;
}

// The phone refuses a file over this ceiling before asking, because the wire
// has no refusal shape for a preview and the server's answer to one is
// silence. That only helps while the two numbers agree: a ceiling that moved
// in Rust and not here would have the phone refusing files the server would
// serve, or asking for ones it will not — and nothing would fail. The
// authority is Rust's; this is the app checking it has not drifted.
test('the preview ceiling is the server’s own, to the byte', () => {
  const src = readFileSync(RUST, 'utf8');
  const found = /pub const PREVIEW_MAX_BYTES: u64 = ([^;]+);/.exec(src);
  expect(found, `${RUST} no longer declares PREVIEW_MAX_BYTES the way this test reads it`)
    .not.toBeNull();
  const rust = value(found![1]!);
  expect(rust, `PREVIEW_MAX_BYTES is written as "${found![1]!.trim()}", which this test cannot read`)
    .not.toBeNull();
  expect(PREVIEW_MAX_BYTES).toBe(rust);
});
