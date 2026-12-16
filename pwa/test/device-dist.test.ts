import { afterEach, expect, test, vi } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const REPO = path.resolve(__dirname, '../..');
const SCRATCH = path.join(REPO, 'tmp', 't', 'device-dist-test');
const ORIGINAL = process.env.TUNEL_DEVICE_DIST;

afterEach(() => {
  if (ORIGINAL === undefined) delete process.env.TUNEL_DEVICE_DIST;
  else process.env.TUNEL_DEVICE_DIST = ORIGINAL;
  vi.resetModules();
});

/** Both reads of the chosen build under `TUNEL_DEVICE_DIST = dist`: the
 * directory a stack serves as `pwa_dir`, and whether the device layer sees a
 * built app there. */
async function withDist(dist: string | undefined): Promise<{ served: string; ready: boolean }> {
  if (dist === undefined) delete process.env.TUNEL_DEVICE_DIST;
  else process.env.TUNEL_DEVICE_DIST = dist;
  vi.resetModules();
  const { DEVICE_DIST } = await import('./walkthrough/server.js');
  const { deviceReady } = await import('./device/screen.js');
  return { served: DEVICE_DIST, ready: deviceReady() };
}

test('an unset TUNEL_DEVICE_DIST serves the checkout\'s own pwa/dist', async () => {
  expect((await withDist(undefined)).served).toBe(path.join(REPO, 'pwa', 'dist'));
});

test('TUNEL_DEVICE_DIST chooses the directory served, and the device layer looks for the app there', async () => {
  const empty = path.join(SCRATCH, 'empty');
  mkdirSync(empty, { recursive: true });
  const chosen = await withDist(empty);
  expect(chosen.served).toBe(empty);
  // No app.js in the chosen build: the device layer is not ready, whatever
  // the checkout's own pwa/dist holds.
  expect(chosen.ready).toBe(false);

  const built = path.join(SCRATCH, 'built');
  mkdirSync(built, { recursive: true });
  writeFileSync(path.join(built, 'app.js'), '// a stand-in build\n');
  // With app.js present, readiness is decided by the other prerequisites alone,
  // exactly as for the checkout's own build.
  expect((await withDist(built)).ready).toBe((await withDist(path.join(REPO, 'pwa', 'dist'))).ready);
});
