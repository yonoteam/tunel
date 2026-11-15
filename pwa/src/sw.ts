/// <reference lib="webworker" />
import { notificationFromPush } from './push.js';

const sw = self as unknown as ServiceWorkerGlobalScope;
// Substituted at build time with a name derived from the app bundle's own
// bytes. `fetch` below is cache-first and `activate` deletes only caches whose
// name differs from this one, so a name that does not change with the bundle
// pins every installed app to the JavaScript it already has — silently, with
// no error anywhere. Deriving it removes the need to remember.
//
// No fallback on purpose. A build that fails to substitute this leaves a free
// identifier, so the worker throws on load and does not install — loud, and
// the app simply goes to the network. A fallback would instead let it install
// under a name that never changes, which is the silent failure being removed.
// A test asserts the built worker carries the derived name.
declare const __SHELL_CACHE__: string;
const SHELL = __SHELL_CACHE__;
const ASSETS = ['/', '/app.js', '/app.css', '/manifest.webmanifest', '/dictation-worklet.js'];

sw.addEventListener('install', (e) => {
  // Take over as soon as the new cache is filled, rather than waiting for every
  // client of the previous worker to go away. Without this a deploy reaches an
  // installed app a launch or two late — and on iOS often not at all until the
  // app is removed and re-added, because the old worker survives a force-close.
  // Paired with `clients.claim()` below, a reopened app is on the new bundle.
  (e as ExtendableEvent).waitUntil(
    caches.open(SHELL).then((c) => c.addAll(ASSETS)).then(() => sw.skipWaiting()),
  );
});
sw.addEventListener('activate', (e) => {
  (e as ExtendableEvent).waitUntil(
    caches.keys()
      .then((names) => Promise.all(names.filter((n) => n !== SHELL).map((n) => caches.delete(n))))
      .then(() => sw.clients.claim()),
  );
});
export function handleFetch(ev: FetchEvent) {
  // Offline app shell: cache-first for GET navigations/assets; never intercept
  // /ws. Also never intercept a preview: `/preview/<token>` is a capability
  // URL (possession of the token is what authorises the fetch) and the server
  // answers it `no-store`. This worker is match-then-network with no runtime
  // `cache.put` anywhere — only the four precached assets ever populate the
  // cache — so nothing here can cache a preview today. The exclusion guards
  // against a caching handler someone adds later, not one that exists now.
  const p = new URL(ev.request.url).pathname;
  if (p.startsWith('/ws') || p.startsWith('/preview/') || p.startsWith('/dictation/')) return;
  ev.respondWith(caches.match(ev.request).then((hit) => hit ?? fetch(ev.request)));
}
sw.addEventListener('fetch', (e) => handleFetch(e as FetchEvent));
sw.addEventListener('push', (e) => {
  const ev = e as PushEvent;
  let data: unknown = null;
  try { data = ev.data?.json(); } catch { data = null; }
  const n = notificationFromPush(data);
  ev.waitUntil(sw.registration.showNotification(n.title, { body: n.body }));
});
