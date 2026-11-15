import { test, expect } from 'vitest';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
// @ts-expect-error - plain .mjs helper shared with build.mjs, no types
import { shellCacheName, DIGESTED_ASSETS } from '../src/build-id.mjs';

const pwa = path.resolve(__dirname, '..');

// The same bundle must always name the same cache, or every build would
// invalidate every installed app for no reason.
test('the same bundle always names the same cache', () => {
  expect(shellCacheName('abc')).toBe(shellCacheName('abc'));
});

// And a changed bundle must name a different one, which is the whole point:
// the service worker evicts only caches whose name differs, so a new build
// under an unchanged name is never fetched by an installed app.
test('a changed bundle names a different cache', () => {
  expect(shellCacheName('abc')).not.toBe(shellCacheName('abd'));
});

// Cache names end up in the Cache Storage API and in logs; keep them boring.
test('the cache name is a plain identifier', () => {
  expect(shellCacheName('abc')).toMatch(/^tunel-shell-[0-9a-f]{8,}$/);
});

// The end of the chain: what the build actually emits has to agree with what
// the bundle hashes to. A helper that is correct but wired up wrongly would
// leave the original defect exactly in place.
//
// The shipped bundle now states its own id, so hashing it as it lies on disk
// would be hashing the answer. What is hashed is the pass before the id was
// substituted, and that pass is recoverable exactly: the two differ in nothing
// but that one string literal, so putting the placeholder back reconstructs
// the bytes that went into the digest. This still fails if the worker is named
// from anything other than every digested asset — which is the defect it was
// written for.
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

// The header's build id is what tells "a fix that did not work" from "a fix
// that never arrived", and reading it from `caches.keys()` names a cache that
// *exists* — which is not the same as the bundle that is *executing*. The
// worker fills the new cache during `install`, before any page has reloaded
// onto it. So the bundle has to carry its own identity in its own bytes, and
// it has to be the same identity the worker shipped alongside it, or the
// header names one build while the cache holds another.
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

// A hand-maintained version string is what this replaces. If one comes back,
// it will silently take precedence over the derived name and the defect
// returns with it.
test('no hand-maintained version string survives in the built worker', () => {
  execFileSync('node', ['build.mjs'], { cwd: pwa, stdio: 'pipe' });
  const sw = readFileSync(path.join(pwa, 'dist/sw.js'), 'utf8');
  expect(sw).not.toMatch(/tunel-shell-v\d+/);
});

// The whole point of hashing more than one file: an asset the worker precaches
// but nobody added to the digest is exactly how a CSS-only deploy shipped
// invisibly before this fix — the cache name never moved, so an installed
// phone never re-fetched anything. This walks sw.ts's own ASSETS array so a
// future asset added there without a matching DIGESTED_ASSETS entry fails
// here rather than shipping silently.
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

// Pins the actual invariant: a stylesheet-only change — no JS change at all —
// must move the built cache name, because the service worker serves its cache
// cache-first and only reinstalls when the name changes. A build hashing only
// dist/app.js would leave two such builds' sw.js byte-identical, so an
// installed phone would never re-fetch the new CSS.
//
// In memory, over the real stylesheet's bytes. Proving it by writing to
// `public/app.css`, building twice and restoring in a `finally` is how this was
// done first: it leaves a tracked file modified for the length of two builds —
// a file this suite's own parallel workers read — and an interrupt or an OOM
// kill leaves it that way, with `dist/` built from it. Nothing is lost by not
// touching it. The test above pins the built name to exactly these inputs;
// this one pins the stylesheet's bytes being among them.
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
