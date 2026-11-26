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

// Resolve bare @noble/* imports to committed vendor code so the shipped
// bundle does not depend on node_modules resolution or network access.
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

// Build once with a placeholder id, hash that output with the other
// precached assets, then build the shipped app with the resulting id. This
// avoids deriving an id from bytes that already contain that id.
// The shipped pass is a deterministic function of the placeholder pass, so
// changes to shipped source or digested assets must change the id. The id
// cannot be recomputed from shipped `app.js` alone. Tests compare the
// worker's cache name with the app's id and check CSS-only invalidation.
const UNBUILT = '"tunel-shell-unbuilt"';
// `/editor.js` is loaded at run time, only when a file is edited, so
// CodeMirror never lands in `app.js` (a build test checks it).
const appPass = (define) => esbuild.build({
  ...common, entryPoints: ['src/app.ts'], outfile: `${outdir}/app.js`, splitting: false, define,
  external: ['/editor.js'],
});

await appPass({ ...versionDefines, __BUILD_ID__: UNBUILT });
await esbuild.build({
  ...common,
  entryPoints: ['src/dictation-worklet.ts'],
  outfile: `${outdir}/dictation-worklet.js`,
  splitting: false,
});
await esbuild.build({
  ...common,
  entryPoints: ['src/editor/editor.ts'],
  outfile: `${outdir}/editor.js`,
  splitting: false,
});
// The PDF viewer runs in its own sandboxed frame and imports pdf.js at run
// time from `/pdfjs/`, copied unchanged from the pinned `pdfjs-dist`. The legacy
// build is the one shipped: the modern build calls built-ins that iOS 18's
// Safari lacks unguarded (`Math.sumPrecise`, the `Uint8Array` base64 and hex
// methods, `Float16Array`) and every PDF failed to open there. The legacy build
// polyfills them. `Promise.withResolvers` is native from Safari 17.4.
await esbuild.build({
  ...common,
  entryPoints: ['src/pdf-viewer/viewer.ts'],
  outfile: `${outdir}/pdf-viewer.js`,
  splitting: false,
  external: ['/pdfjs/*'],
});
await mkdir(`${outdir}/pdfjs`, { recursive: true });
for (const name of ['pdf.min.mjs', 'pdf.worker.min.mjs']) {
  await cp(`node_modules/pdfjs-dist/legacy/build/${name}`, `${outdir}/pdfjs/${name}`);
}

// Hash every precached asset so a change to any of them changes the cache
// name. The worker evicts only differently named caches. Hashing `app.js`
// alone left installed phones using stale CSS after stylesheet-only deploys.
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
