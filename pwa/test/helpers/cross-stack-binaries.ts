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
  /** Run the updater substitute with `spawn(process.execPath, [fakeUpdater,
   *  ...])` so it needs no shebang. Exclude it from `binariesBuilt`: this
   *  source file is present in the checkout and needs no Cargo rebuild. */
  fakeUpdater: path.join(REPO, 'pwa', 'test', 'walkthrough', 'fixtures', 'fake-updater.mjs'),
};
