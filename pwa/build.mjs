import * as esbuild from 'esbuild';
import { cp, mkdir, readFile, rm } from 'node:fs/promises';
import path from 'node:path';
import { shellCacheName, DIGESTED_ASSETS } from './src/build-id.mjs';

const manifest = await readFile('../Cargo.toml', 'utf8');
const workspacePackage = manifest.match(/^\[workspace\.package\]\s*\n([\s\S]*?)(?=^\[|(?![\s\S]))/m)?.[1];
const workspaceVersion = workspacePackage?.match(/^version\s*=\s*"([^"]+)"\s*(?:#.*)?$/m)?.[1];
if (!workspaceVersion) throw new Error('Missing version in Cargo.toml [workspace.package]');

const releaseTag = process.env.TUNEL_RELEASE_TAG;
const appVersion = releaseTag === undefined ? workspaceVersion : releaseTag.replace(/^v/, '');
if (releaseTag !== undefined && appVersion.replace(/-rc\.\d+$/, '') !== workspaceVersion) {
  throw new Error(`TUNEL_RELEASE_TAG ${releaseTag} does not match the workspace version ${workspaceVersion}`);
}
const versionDefines = {
  __APP_VERSION__: JSON.stringify(appVersion),
  __APP_RELEASED__: JSON.stringify(releaseTag !== undefined),
};

const outdir = 'dist';
await rm(outdir, { recursive: true, force: true });
await mkdir(outdir, { recursive: true });

// Map bare @noble/* imports to the committed vendor copy so the shipped
// bundle never depends on node_modules resolution or a network.
const vendorNoble = {
  name: 'vendor-noble',
  setup(b) {
    b.onResolve({ filter: /^@noble\// }, (args) => ({
      path: path.resolve('vendor', args.path),
    }));
  },
};

const common = {
  bundle: true,
  format: 'esm',
  target: 'es2022',
  plugins: [vendorNoble],
  legalComments: 'linked',
  sourcemap: false,
};

// The app is built twice, and the reason is a circularity that cannot be
// removed, only broken at a chosen place: the bundle has to state its own
// build id, and the id is derived from the bundle's bytes. The first pass
// carries a placeholder and is never shipped — it exists to be hashed. The id
// is then derived from that pass, and the second pass is the bundle that ships,
// identical to the first but for the id inside it.
//
// The invariant this has to preserve is the only one that matters: the name
// moves whenever anything shipped changes. It does, because the second pass is
// a pure function of the first — any source or asset change moves the first
// pass, therefore the id, therefore the second. What it gives up is
// recomputing the id from the shipped `app.js` alone, since those bytes now
// contain the answer; the tests pin the fixed point from the other side, by
// asserting the built worker and the built bundle name the same cache and that
// a stylesheet-only change still moves it.
const UNBUILT = '"tunel-shell-unbuilt"';
const appPass = (define) => esbuild.build({
  ...common, entryPoints: ['src/app.ts'], outfile: `${outdir}/app.js`, splitting: false, define,
});

await appPass({ ...versionDefines, __BUILD_ID__: UNBUILT });
await esbuild.build({
  ...common,
  entryPoints: ['src/dictation-worklet.ts'],
  outfile: `${outdir}/dictation-worklet.js`,
  splitting: false,
});

// The worker is built against every asset it will actually serve — not only
// the JS bundle — so its cache name moves when any of them does. A
// hand-maintained name, or one derived from only one of several shipped
// assets, pins every installed app to what it already has, because the
// worker evicts only caches whose name differs. This is why a CSS-only change
// once shipped invisibly: only `app.js` entered the digest.
const digestInputs = [];
for (const rel of Object.values(DIGESTED_ASSETS)) {
  digestInputs.push(await readFile(rel, 'utf8'));
}
const buildId = shellCacheName(...digestInputs);

await appPass({ ...versionDefines, __BUILD_ID__: JSON.stringify(buildId) });
await esbuild.build({
  ...common,
  entryPoints: ['src/sw.ts'],
  outfile: `${outdir}/sw.js`,
  define: { __SHELL_CACHE__: JSON.stringify(buildId) },
});
await cp('public', outdir, { recursive: true });
console.log('built', outdir);
