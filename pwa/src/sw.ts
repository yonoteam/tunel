/// <reference lib="webworker" />
import { notificationFromPush } from './push.js';

const sw = self as unknown as ServiceWorkerGlobalScope;
// The build substitutes a name derived from precached asset bytes. Cache-first
// fetches and activation's deletion of differently named caches require a new
// name when assets change, or installed apps silently retain old JavaScript.
// No fallback: missing substitution must throw and prevent installation,
// leaving the app on network fetches. A constant fallback would silently
// retain stale assets. A test checks the built worker's derived name.
declare const __SHELL_CACHE__: string;
const SHELL = __SHELL_CACHE__;
const ASSETS = ['/', '/app.js', '/app.css', '/manifest.webmanifest', '/dictation-worklet.js', '/editor.js'];

const VIEWER_PATHS = ['/pdf-viewer.html', '/pdf-viewer.js'];

sw.addEventListener('install', (e) => {
  // Activate after caching without waiting for old clients to close. On iOS
  // a force-close can retain the old worker and delay a deploy until the app
  // is removed and re-added. Together with `clients.claim()`, this lets a
  // reopened app use the new bundle.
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
  // Use cached shell assets, then the network. Bypass WebSockets, previews,
  // and dictation. Preview URLs authorize access by token possession and
  // responses specify `no-store`. Only `ASSETS` populate this cache, with no
  // runtime `cache.put`, but keep the exclusion so future caching changes
  // cannot persist preview content.
  //
  // The PDF viewer page, its script and pdf.js also go to the network. The
  // viewer frame is an opaque origin, which no worker controls, so their
  // freshness is the server's revalidation, and the page keeps the server's
  // own CSP.
  const p = new URL(ev.request.url).pathname;
  if (p.startsWith('/ws') || p.startsWith('/preview/') || p.startsWith('/dictation/')) return;
  if (VIEWER_PATHS.includes(p) || p.startsWith('/pdfjs/')) return;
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
