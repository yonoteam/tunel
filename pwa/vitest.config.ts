import { configDefaults, defineConfig } from 'vitest/config';
import path from 'node:path';

export default defineConfig({
  resolve: { alias: { '@vendor': path.resolve(import.meta.dirname, 'vendor') } },
  // Tests import the worker source without building it. Define the test values
  // here so shipped source needs no fallback cache name that could be mistaken
  // for the build-derived cache name when inspecting a bundle.
  define: {
    __SHELL_CACHE__: '"tunel-shell-under-test"',
    __BUILD_ID__: '"tunel-shell-under-test"',
    __APP_VERSION__: '"0.0.0-test"',
    __APP_RELEASED__: 'false',
  },
  test: {
    globals: true,
    // Use jsdom or the Phone fixture for browser storage, avoiding Node's native storage.
    execArgv: ['--no-experimental-webstorage'],
    environment: 'node',
    // Device tests serve `pwa/dist/`, which requires `npm run build` first.
    // The `binariesBuilt` guard checks cargo binaries, not the app bundle, so
    // a direct default test run on a clean checkout could return HTTP 404
    // instead of skipping. Exclude device tests centrally to avoid repeating
    // that prerequisite check in every test. The script `scripts/check.sh`
    // runs `pwa-build` before the device gate.
    // Spread `configDefaults.exclude` because Vitest replaces its defaults
    // with this list. Omitting them would include `node_modules` and `dist`.
    //
    // The command `npm run test:device` sets `TUNEL_RUN_DEVICE=1` to lift the
    // exclusion. Vitest applies exclusions even to command-line paths, so an
    // unconditional glob would also prevent the device gate from collecting tests.
    exclude: [
      ...configDefaults.exclude,
      ...(process.env.TUNEL_RUN_DEVICE === '1' ? [] : ['test/device/**']),
    ],
  },
});
