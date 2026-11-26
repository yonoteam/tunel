import { test, expect } from 'vitest';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
// @ts-expect-error - plain .mjs helper shared with build.mjs, no types
import { shellCacheName, DIGESTED_ASSETS } from '../src/build-id.mjs';

const pwa = path.resolve(__dirname, '..');

// Keep cache naming deterministic so rebuilding identical assets does not invalidate
// installed apps.
test('the same bundle always names the same cache', () => {
  expect(shellCacheName('abc')).toBe(shellCacheName('abc'));
});

// A changed cache name triggers service-worker cache replacement. Reusing a name for
// changed assets would leave installed apps serving old bytes.
test('a changed bundle names a different cache', () => {
  expect(shellCacheName('abc')).not.toBe(shellCacheName('abd'));
});

// Use a plain identifier compatible with Cache Storage names and readable in logs.
test('the cache name is a plain identifier', () => {
  expect(shellCacheName('abc')).toMatch(/^tunel-shell-[0-9a-f]{8,}$/);
});

// Verify build wiring, not only the naming helper. The shipped bundle embeds its id, so
// hashing it directly would include the digest result. Replacing that literal with the
// build placeholder reconstructs the exact pre-substitution inputs. Include every
// digested asset to catch a worker named from only part of the bundle.
test('the built service worker names the cache after every digested asset, not only the bundle', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const sw = readFileSync(path.join(pwa, 'dist/sw.js'), 'utf8');
  const name = sw.match(/tunel-shell-[0-9a-f]{12}/)?.[0];
  expect(name).toBeDefined();

  const inputs = Object.values(DIGESTED_ASSETS as Record<string, string>)
    .map((rel) => readFileSync(path.join(pwa, rel), 'utf8'))
    .map((text) => text.split(name!).join('tunel-shell-unbuilt'));
  expect(shellCacheName(...inputs)).toBe(name);
});

// Embed identity in the executing bundle and match the adjacent worker. Reading
// `caches.keys()` could display a newly installed cache before the page reloads onto
// that build, misidentifying which code is running.
// The header id distinguishes a fix that did not work from a build that never arrived.
test('the built bundle carries the same build id as the worker it ships with', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const sw = readFileSync(path.join(pwa, 'dist/sw.js'), 'utf8');
  const app = readFileSync(path.join(pwa, 'dist/app.js'), 'utf8');

  const name = sw.match(/tunel-shell-[0-9a-f]{12}/)?.[0];
  expect(name).toBeDefined();
  expect(app).toContain(name);
});

test('the production build emits and digests a standalone dictation worklet', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const worklet = readFileSync(path.join(pwa, 'dist/dictation-worklet.js'), 'utf8');
  expect(worklet).toContain('registerProcessor');
  expect(worklet).not.toMatch(/\bimport\s/);
  expect(DIGESTED_ASSETS['/dictation-worklet.js']).toBe('dist/dictation-worklet.js');

  const assets = Object.keys(DIGESTED_ASSETS as Record<string, string>);
  const inputs = Object.values(DIGESTED_ASSETS as Record<string, string>)
    .map((rel) => readFileSync(path.join(pwa, rel), 'utf8'));
  const at = assets.indexOf('/dictation-worklet.js');
  const changed = inputs.map((text, i) => i === at ? `${text}\n/* changed */` : text);
  expect(shellCacheName(...changed)).not.toBe(shellCacheName(...inputs));
});

// A manual version string could override the derived name and prevent cache
// invalidation for changed assets.
test('no hand-maintained version string survives in the built worker', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const sw = readFileSync(path.join(pwa, 'dist/sw.js'), 'utf8');
  expect(sw).not.toMatch(/tunel-shell-v\d+/);
});

// Compare the worker's `ASSETS` with `DIGESTED_ASSETS`. A precached asset omitted from
// the digest can change without invalidating the installed cache, as a stylesheet-only
// deploy demonstrated.
test('every asset the service worker precaches is covered by the digest', () => {
  const swSrc = readFileSync(path.join(pwa, 'src/sw.ts'), 'utf8');
  const match = swSrc.match(/const ASSETS = \[([^\]]*)\]/);
  expect(match).not.toBeNull();
  const captured = match?.[1];
  expect(captured).toBeDefined();
  const assets = captured!
    .split(',')
    .map((s) => s.trim().replace(/^'|'$/g, ''))
    .filter((s) => s.length > 0);
  expect(assets.length).toBeGreaterThan(0);
  for (const url of assets) {
    expect(Object.keys(DIGESTED_ASSETS)).toContain(url);
  }
});

// A stylesheet-only change must alter the cache name. Hashing only JavaScript would
// leave the worker unchanged and its cache-first fetch path serving old CSS.
//
// Change real stylesheet bytes in memory. Editing the tracked stylesheet for two builds
// would affect parallel test readers and could leave modified input and output after
// interruption or an OOM kill. The build-output test verifies the digest inputs, and
// this test verifies CSS affects that digest.
test('a change to app.css alone moves the built cache name', () => {
  const assets = Object.keys(DIGESTED_ASSETS as Record<string, string>);
  const inputs = Object.values(DIGESTED_ASSETS as Record<string, string>)
    .map((rel) => readFileSync(path.join(pwa, rel), 'utf8'));

  const cssIndex = assets.indexOf('/app.css');
  expect(cssIndex).toBeGreaterThanOrEqual(0);
  const withOneMoreRule = inputs.map((text, i) =>
    (i === cssIndex ? `${text}\n/* one more rule */\n` : text),
  );

  expect(shellCacheName(...withOneMoreRule)).not.toBe(shellCacheName(...inputs));
});

// The editor is a separate module the app loads only when a file is edited.
// It must be precached and digested like the app, or an installed phone keeps
// an old editor after a deploy, and CodeMirror must stay out of `app.js`.
test('the build emits the editor as its own digested module and keeps CodeMirror out of the app', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  expect(DIGESTED_ASSETS['/editor.js']).toBe('dist/editor.js');
  const editor = readFileSync(path.join(pwa, 'dist/editor.js'), 'utf8');
  const app = readFileSync(path.join(pwa, 'dist/app.js'), 'utf8');
  // The probe can see CodeMirror where it is bundled.
  expect(editor).toContain('@codemirror');
  expect(editor).toMatch(/export\s*\{[^}]*\bmountEditor\b/);
  expect(app).not.toContain('@codemirror');
});

// The PDF viewer page, its script and pdf.js are served from the bundle at the
// paths the server allows. pdf.js is loaded at run time, never bundled into
// the viewer script.
test('the build emits the PDF viewer and copies the pinned legacy pdf.js beside it', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const pkg = JSON.parse(readFileSync(path.join(pwa, 'package.json'), 'utf8'));
  expect(pkg.devDependencies['pdfjs-dist']).toMatch(/^\d+\.\d+\.\d+$/);
  for (const name of ['pdf.min.mjs', 'pdf.worker.min.mjs']) {
    const shipped = readFileSync(path.join(pwa, 'dist/pdfjs', name));
    // The legacy build, never the modern one: the modern build calls
    // built-ins unguarded (`Math.sumPrecise`, `Promise.withResolvers`) that
    // the operator's iOS 18 phone lacks, and every PDF failed to open there.
    // The legacy build bundles polyfills for them.
    const legacy = readFileSync(path.join(pwa, 'node_modules/pdfjs-dist/legacy/build', name));
    const modern = readFileSync(path.join(pwa, 'node_modules/pdfjs-dist/build', name));
    expect(shipped.equals(legacy), `${name} is the legacy build`).toBe(true);
    expect(shipped.equals(modern), `${name} is not the modern build`).toBe(false);
  }
  const html = readFileSync(path.join(pwa, 'dist/pdf-viewer.html'), 'utf8');
  expect(html).toContain('<script type="module" src="/pdf-viewer.js"></script>');
  // The viewer page's CSP allows no inline script.
  expect(html.replace('<script type="module" src="/pdf-viewer.js"></script>', '')).not.toMatch(/<script/i);
  const viewer = readFileSync(path.join(pwa, 'dist/pdf-viewer.js'), 'utf8');
  expect(viewer).toContain('/pdfjs/pdf.min.mjs');
  expect(viewer).not.toContain('pdfjs-dist');
});
