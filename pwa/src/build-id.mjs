import { createHash } from 'node:crypto';

/// Names the service worker's shell cache after every asset it will serve.
///
/// The worker serves the shell cache-first and, on activate, deletes only
/// caches whose name differs from the current one. A name that does not change
/// with what is shipped therefore pins every installed app to the assets it
/// already has -- silently, with no error anywhere, for as long as the app
/// stays installed. Deriving the name from the assets' own bytes is what
/// removes the need to remember to change it -- for any one of them, not only
/// the JavaScript bundle. A stylesheet-only change hashed nothing here once;
/// that pinned every installed phone to the old CSS forever, with no signal
/// anywhere that the deploy had done nothing.
///
/// Truncated to 12 hex characters: this distinguishes builds, it does not
/// defend against anyone. The bundle's integrity is the tunnel's problem, and
/// the tunnel already solves it.
export function shellCacheName(...parts) {
  const digest = createHash('sha256');
  for (const part of parts) digest.update(part);
  return `tunel-shell-${digest.digest('hex').slice(0, 12)}`;
}

/// Every asset the service worker's `ASSETS` list precaches, mapped to the
/// source file whose bytes must enter `shellCacheName` for that mapping to
/// mean anything. A path precached in `sw.ts` with no entry here is exactly
/// the defect this file exists to prevent, reopened for a new asset -- so a
/// test walks `sw.ts`'s own `ASSETS` array and checks every entry appears as a
/// key below.
export const DIGESTED_ASSETS = {
  '/': 'public/index.html',
  '/app.js': 'dist/app.js',
  '/app.css': 'public/app.css',
  '/manifest.webmanifest': 'public/manifest.webmanifest',
  '/dictation-worklet.js': 'dist/dictation-worklet.js',
};
