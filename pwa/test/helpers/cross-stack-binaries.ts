import path from 'node:path';

const REPO = path.resolve(__dirname, '../../..');
const configuredDir = process.env.TUNEL_CARGO_DEBUG_DIR;

if (configuredDir !== undefined && (!configuredDir || !path.isAbsolute(configuredDir))) {
  throw new Error('TUNEL_CARGO_DEBUG_DIR must be an absolute directory');
}

const debugDir = configuredDir ?? path.join(REPO, 'target', 'debug');

export const crossStackBinaries = {
  tunneld: path.join(debugDir, 'tunneld'),
  controlPlane: path.join(debugDir, 'tunel-cp'),
  resident: path.join(debugDir, 'tunel-resident'),
  /** Not a compiled binary — a stand-in for the root updater daemon,
   *  `tunel-updated`, the way `fixtures/fake-harness.sh` stands in for
   *  `claude`. Run with the Node binary itself
   *  (`spawn(process.execPath, [fakeUpdater, ...])`), never on its own —
   *  it carries no shebang requirement that way, and does not need
   *  `binariesBuilt`'s cargo-debug gate: it is source, always present in a
   *  checkout, and does not become stale the way a `target/debug` binary can. */
  fakeUpdater: path.join(REPO, 'pwa', 'test', 'walkthrough', 'fixtures', 'fake-updater.mjs'),
};
