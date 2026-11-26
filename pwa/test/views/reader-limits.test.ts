import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';

const REPO = path.resolve(__dirname, '../../..');
const constants = JSON.parse(readFileSync(path.join(REPO, 'crates/proto/tests/constants.json'), 'utf8'));

// The client rejects oversized previews before requesting them.
// The server has no preview-specific refusal response, so disagreement
// with Rust's ceiling would reject supported files or request files
// that receive no preview. Rust defines the authoritative limit, and
// writes it to `crates/proto/tests/constants.json`.
test('the preview ceiling is the server’s own, to the byte', () => {
  expect(PREVIEW_MAX_BYTES).toBe(constants.preview_max_bytes);
});
