import { configDefaults, defineConfig } from 'vitest/config';
import path from 'node:path';

export default defineConfig({
  resolve: { alias: { '@vendor': path.resolve(import.meta.dirname, 'vendor') } },
  // The real value is derived from the app bundle by build.mjs; tests import
  // the worker's source directly and never run the build. Defining it here
  // rather than giving the source a fallback keeps the shipped bundle naming
  // exactly one cache, so grepping for it cannot turn up a decoy.
  define: {
    __SHELL_CACHE__: '"tunel-shell-under-test"',
    __BUILD_ID__: '"tunel-shell-under-test"',
    __APP_VERSION__: '"0.0.0-test"',
    __APP_RELEASED__: 'false',
  },
  test: {
    globals: true,
    // Browser storage belongs to jsdom/the Phone fixture, never Node's native feature.
    execArgv: ['--no-experimental-webstorage'],
    environment: 'node',
    // `test/device/**` needs the real built bundle (`pwa/dist/`) to serve,
    // which only exists after `npm run build` has run. `binariesBuilt` in
    // `walkthrough/server.ts` guards the cargo binaries but has no way to
    // check for the bundle, so on a clean checkout — where `scripts/check.sh`
    // runs the PWA test gates before `pwa-build` — an unguarded default run
    // would 404 rather than skip. Excluding the directory here, rather than
    // teaching every device test to check for `pwa/dist`, keeps that
    // ordering someone else's problem to fix once, not each test's problem to
    // guard against. `configDefaults.exclude` has to be spread in explicitly:
    // vitest's `exclude` replaces the defaults instead of extending them, and
    // writing this without the spread would silently stop `node_modules` and
    // `dist` themselves from being ignored by the default run.
    //
    // The exclusion is lifted only when `TUNEL_RUN_DEVICE=1` — the env var
    // `npm run test:device` sets. Vitest's `exclude` wins over any test path
    // named on the command line, so `vitest run test/device` with this glob
    // unconditionally present would collect nothing at all; a static
    // exclusion would make the device gate itself unrunnable, not merely
    // absent from the default suite.
    exclude: [
      ...configDefaults.exclude,
      ...(process.env.TUNEL_RUN_DEVICE === '1' ? [] : ['test/device/**']),
    ],
  },
});
