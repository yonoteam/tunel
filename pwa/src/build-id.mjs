import { createHash } from 'node:crypto';

/// Derive the shell cache name from all precached assets. The worker serves
/// cache-first and deletes only caches with a different name on activation.
/// An unchanged name therefore leaves installed apps on stale assets without
/// an error. Including CSS prevents stylesheet-only deploys from remaining
/// invisible to installed phones.
/// The 12 hex characters distinguish builds, not authenticate content. The
/// encrypted tunnel provides bundle integrity.
export function shellCacheName(...parts) {
  const digest = createHash('sha256');
  for (const part of parts) digest.update(part);
  return `tunel-shell-${digest.digest('hex').slice(0, 12)}`;
}

/// Map every path in the worker's `ASSETS` list to its digest input.
/// An omitted path would allow changes to that asset without invalidating
/// the shell cache. A test checks every worker asset has an entry here.
export const DIGESTED_ASSETS = {
  '/': 'public/index.html',
  '/app.js': 'dist/app.js',
  '/app.css': 'public/app.css',
  '/manifest.webmanifest': 'public/manifest.webmanifest',
  '/dictation-worklet.js': 'dist/dictation-worklet.js',
  '/editor.js': 'dist/editor.js',
};
