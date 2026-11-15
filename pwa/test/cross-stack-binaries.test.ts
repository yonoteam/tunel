import { afterEach, expect, test, vi } from 'vitest';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const REPO = path.resolve(__dirname, '../..');
const SCRATCH = path.join(REPO, 'agents', 'tmp', `cross-stack-binaries-${process.pid}`);
const ORIGINAL_DEBUG_DIR = process.env.TUNEL_CARGO_DEBUG_DIR;
const BINARY_NAMES = ['tunneld', 'tunel-cp', 'tunel-resident'];

afterEach(() => {
  if (ORIGINAL_DEBUG_DIR === undefined) delete process.env.TUNEL_CARGO_DEBUG_DIR;
  else process.env.TUNEL_CARGO_DEBUG_DIR = ORIGINAL_DEBUG_DIR;
  vi.resetModules();
  rmSync(SCRATCH, { recursive: true, force: true });
});

async function walkthroughSees(files: string[]): Promise<boolean> {
  const debugDir = path.join(SCRATCH, files.join('-') || 'none');
  mkdirSync(debugDir, { recursive: true });
  for (const file of files) writeFileSync(path.join(debugDir, file), 'fresh custom-target binary\n');

  process.env.TUNEL_CARGO_DEBUG_DIR = debugDir;
  vi.resetModules();
  return (await import('./walkthrough/server.js')).binariesBuilt;
}

test('walkthrough requires every binary from the gate-provided debug directory', async () => {
  expect(await walkthroughSees(BINARY_NAMES)).toBe(true);
  for (const missing of BINARY_NAMES) {
    expect(await walkthroughSees(BINARY_NAMES.filter((name) => name !== missing))).toBe(false);
  }
});

test('cross-stack harnesses refuse an unresolved gate-provided directory', async () => {
  process.env.TUNEL_CARGO_DEBUG_DIR = 'relative-target/debug';
  vi.resetModules();
  await expect(import('./helpers/cross-stack-binaries.js')).rejects.toThrow(
    /TUNEL_CARGO_DEBUG_DIR.*absolute/i,
  );
});
