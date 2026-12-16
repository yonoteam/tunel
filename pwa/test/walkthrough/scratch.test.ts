import { describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { scratchRootForRun } from './server';

describe('walkthrough scratch roots', () => {
  it('keeps defaults under tmp/t/ outside agents, separates device evidence, and fits AF_UNIX', () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
    const walkthroughRoot = scratchRootForRun(repoRoot, undefined, false);
    const deviceRoot = scratchRootForRun(repoRoot, undefined, true);
    expect(walkthroughRoot).not.toContain(`${path.sep}agents${path.sep}`);
    expect(deviceRoot).not.toContain(`${path.sep}agents${path.sep}`);
    expect(deviceRoot).not.toBe(walkthroughRoot);
    expect(path.basename(walkthroughRoot)).toMatch(/^walkthrough-[a-f0-9]{8}$/);
    expect(path.basename(deviceRoot)).toMatch(/^device-[a-f0-9]{8}$/);
    // Under the common checkout's tmp/t/, which scripts/run.sh empties.
    const commonRoot = path.dirname(execFileSync('git', ['rev-parse', '--path-format=absolute', '--git-common-dir'],
      { cwd: repoRoot, encoding: 'utf8' }).trim());
    expect(path.dirname(walkthroughRoot)).toBe(path.join(commonRoot, 'tmp', 't'));
    expect(path.dirname(deviceRoot)).toBe(path.join(commonRoot, 'tmp', 't'));

    // With a configured evidence root, `startStack` hashes labels longer than
    // 18 characters to 17. Eighteen is the longest unhashed label in that mode.
    expect(path.join(walkthroughRoot, 'x'.repeat(18), 'preview.sock').length).toBeLessThanOrEqual(107);
    expect(path.join(deviceRoot, 'x'.repeat(18), 'preview.sock').length).toBeLessThanOrEqual(107);
  });

  it('gives a later invocation a root an orphan from an earlier run cannot rejoin', () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
    const first = scratchRootForRun(repoRoot, undefined, false, 'run-a');
    const sameRun = scratchRootForRun(repoRoot, undefined, false, 'run-a');
    const later = scratchRootForRun(repoRoot, undefined, false, 'run-b');

    expect(sameRun).toBe(first);
    expect(later).not.toBe(first);
  });
});
