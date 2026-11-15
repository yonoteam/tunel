import { afterAll, beforeAll, expect, test } from 'vitest';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { headlessShellCandidates } from '../scripts/chrome-candidates.mjs';

let home;
let missingCacheHome;
let nonDirectoryCacheHome;

beforeAll(async () => {
  const scratch = path.resolve(process.cwd(), '..', 'agents', 'tmp');
  await mkdir(scratch, { recursive: true });
  home = await mkdtemp(path.join(scratch, 'chrome-candidates-'));

  const cache = path.join(home, '.cache', 'ms-playwright');
  await mkdir(path.join(cache, 'chromium_headless_shell-1200'), { recursive: true });
  await mkdir(path.join(cache, 'chromium_headless_shell-1232'), { recursive: true });
  await mkdir(path.join(cache, 'chromium-9999'), { recursive: true });
  await writeFile(path.join(cache, 'chromium_headless_shell-9999'), 'not a directory');
  await writeFile(path.join(cache, 'notes'), 'not a browser');

  missingCacheHome = await mkdtemp(path.join(scratch, 'chrome-candidates-'));
  nonDirectoryCacheHome = await mkdtemp(path.join(scratch, 'chrome-candidates-'));
  await mkdir(path.join(nonDirectoryCacheHome, '.cache'), { recursive: true });
  await writeFile(path.join(nonDirectoryCacheHome, '.cache', 'ms-playwright'), 'not a directory');
});

afterAll(async () => {
  await Promise.all([
    rm(home, { recursive: true, force: true }),
    rm(missingCacheHome, { recursive: true, force: true }),
    rm(nonDirectoryCacheHome, { recursive: true, force: true }),
  ]);
});

test('discovers all headless-shell revisions newest first and omits nonmatching files', () => {
  const candidates = headlessShellCandidates(home);

  expect(candidates).toEqual([
    path.join(home, '.cache', 'ms-playwright', 'chromium_headless_shell-1232', 'chrome-headless-shell-linux64', 'chrome-headless-shell'),
    path.join(home, '.cache', 'ms-playwright', 'chromium_headless_shell-1200', 'chrome-headless-shell-linux64', 'chrome-headless-shell'),
  ]);
  expect(candidates).not.toContain(path.join(home, '.cache', 'ms-playwright', 'chromium_headless_shell-9999'));
  expect(candidates).not.toContain(path.join(home, '.cache', 'ms-playwright', 'chromium-9999'));
});

test('returns no candidates when the Playwright cache is absent', () => {
  expect(headlessShellCandidates(missingCacheHome)).toEqual([]);
});

test('rethrows an error when the Playwright cache path is not a directory', () => {
  let thrown;
  try {
    headlessShellCandidates(nonDirectoryCacheHome);
  } catch (err) {
    thrown = err;
  }

  expect(thrown).toMatchObject({ code: 'ENOTDIR' });
});
