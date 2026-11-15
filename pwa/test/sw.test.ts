import { test, expect, vi } from 'vitest';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { notificationFromPush, parsePushPayload, PUSH_KINDS } from '../src/push.js';

const REPO = path.resolve(__dirname, '../..');

test('the words the server actually sends each wake the phone', () => {
  // The bytes, whole and literal — the same three literals
  // `crates/tunneld/tests/push.rs` asserts it writes, read here from the other
  // side of a protocol whose only previous statement was that both ends
  // happened to spell the same strings. This test used to assert
  // `approval_pending`, a kind nothing sends and nothing ever sent.
  expect(notificationFromPush(JSON.parse('{"kind":"resident_exited"}')))
    .toEqual({ title: 'tunel', body: 'wake: resident_exited' });
  expect(notificationFromPush(JSON.parse('{"kind":"approval_requested"}')))
    .toEqual({ title: 'tunel', body: 'wake: approval_requested' });
  expect(notificationFromPush(JSON.parse('{"kind":"trace_store_failed"}')))
    .toEqual({ title: 'tunel', body: 'wake: trace_store_failed' });  expect(notificationFromPush(JSON.parse('{"kind":"deploy_requested"}')))
    .toEqual({ title: 'tunel', body: 'wake: deploy_requested' });
});

test('this worker names exactly the push kinds the server names', async () => {
  // The push payload is a protocol of its own — it does not ride a frame, and
  // it is read here in a worker that holds none of the app's state. Nothing
  // generates either side, so this reads the enum out of the Rust source, the
  // way `wire.test.ts` reads `PROTO_V`: a mirror written by hand is the
  // duplication rather than a check on it.
  const rust = await readFile(path.join(REPO, 'crates/tunneld/src/push.rs'), 'utf8');
  const arms = /pub fn as_wire\(self\) -> &'static str \{\s*match self \{([\s\S]*?)\n {8}\}/.exec(rust);
  expect(arms, 'PushKind::as_wire not found in crates/tunneld/src/push.rs').not.toBeNull();
  const words = [...arms![1]!.matchAll(/=>\s*"([^"]*)"/g)].map((m) => m[1]!);
  expect(words.length, 'no wire words parsed out of PushKind::as_wire').toBeGreaterThan(0);
  expect([...words].sort()).toEqual([...PUSH_KINDS].sort());
});

test('a wake-up that does not say what it is about still wakes the phone', () => {
  // Every one of these produces the bare wake today, and must keep producing
  // it: the notification is what makes the operator open the app, and an app
  // opened for a reason it cannot name is still an app opened. A parser that
  // dropped the notification instead would be silence — which on this path is
  // indistinguishable from the server having nothing to say.
  for (const junk of [
    null, undefined, 'resident_exited', 42, [], ['resident_exited'],
    {}, { kind: 5 }, { kind: null }, { kind: '' }, { kinds: ['resident_exited'] },
  ]) {
    expect(notificationFromPush(junk), `${JSON.stringify(junk)} changed the wake-up`)
      .toEqual({ title: 'tunel', body: 'wake' });
    expect(parsePushPayload(junk)).toBeNull();
  }
});

test('a kind newer than this app still reaches the operator, with its word', () => {
  // The control plane mints these words and is a separate binary; a word this
  // app does not have is a newer server, not a malformed one. Rejecting it
  // would cost a real notification to gain nothing — nothing here acts on the
  // word, it is displayed.
  expect(parsePushPayload({ kind: 'resident_disappeared' })).toEqual({ kind: 'resident_disappeared' });
  expect(notificationFromPush({ kind: 'resident_disappeared' }))
    .toEqual({ title: 'tunel', body: 'wake: resident_disappeared' });
  // And a field beside it costs nothing either, for the same reason.
  expect(parsePushPayload({ kind: 'resident_exited', seen_at: 17 })).toEqual({ kind: 'resident_exited' });
});

test('a new worker takes over immediately instead of waiting behind the old one', async () => {
  // Without skipWaiting a freshly installed worker stays in "waiting" while the
  // previous one keeps controlling the page, so a deploy reaches an installed
  // app a launch or two later — or, on iOS, not until it is removed and
  // re-added. That cost several rounds of "force-close and reopen" that
  // changed nothing.
  const handlers: Record<string, (e: unknown) => void> = {};
  let skipWaiting = false;
  vi.resetModules();
  vi.stubGlobal('self', {
    addEventListener: (k: string, fn: (e: unknown) => void) => { handlers[k] = fn; },
    skipWaiting: () => { skipWaiting = true; return Promise.resolve(); },
    clients: { claim: () => Promise.resolve() },
  });
  vi.stubGlobal('caches', {
    open: () => Promise.resolve({ addAll: () => Promise.resolve() }),
    keys: () => Promise.resolve([]),
    delete: () => Promise.resolve(true),
    match: () => Promise.resolve(undefined),
  });

  await import('../src/sw.js');
  // `skipWaiting` is the tail of the promise the worker hands to `waitUntil`,
  // so the install is only finished once that promise is.
  let installing: Promise<unknown> | undefined;
  handlers.install!({ waitUntil: (p: Promise<unknown>) => { installing = p; } });
  await installing;

  expect(skipWaiting).toBe(true);
  vi.unstubAllGlobals();
});

test('the shell caches the stylesheet, so the app is styled offline', async () => {
  const src = await readFile(new URL('../src/sw.ts', import.meta.url), 'utf8');
  expect(src).toContain("'/app.css'");
});

// The preview URL (`/preview/<token>`) is a capability: possession of it is
// what authorises the fetch, and the server answers it `no-store`. These two
// tests exercise `handleFetch` directly rather than the `fetch` listener,
// which is the seam extracted for exactly this purpose.
function fakeFetchEvent(url: string) {
  const e = {
    request: { url },
    respondWithCalled: false,
    respondWithPromise: undefined as Promise<unknown> | undefined,
    respondWith(p: Promise<unknown>) { e.respondWithCalled = true; e.respondWithPromise = p; },
  };
  return e;
}

async function importSw() {
  vi.resetModules();
  vi.stubGlobal('self', {
    addEventListener: () => {},
    skipWaiting: () => Promise.resolve(),
    clients: { claim: () => Promise.resolve() },
  });
  vi.stubGlobal('caches', {
    open: () => Promise.resolve({ addAll: () => Promise.resolve() }),
    keys: () => Promise.resolve([]),
    delete: () => Promise.resolve(true),
    match: () => Promise.resolve(undefined),
  });
  vi.stubGlobal('fetch', () => Promise.resolve(new Response('')));
  return import('../src/sw.js');
}

test('never intercepts a preview', async () => {
  const { handleFetch } = await importSw();
  const e = fakeFetchEvent('https://10.7.0.1:8443/preview/abc');
  handleFetch(e as unknown as FetchEvent);
  expect(e.respondWithCalled).toBe(false);
  vi.unstubAllGlobals();
});

test('never intercepts dictation capabilities for any method', async () => {
  const { handleFetch } = await importSw();
  for (const method of ['GET', 'POST', 'DELETE']) {
    const e = fakeFetchEvent(`https://10.7.0.1:8443/dictation/token/chunk/0`);
    (e.request as { url: string; method?: string }).method = method;
    handleFetch(e as unknown as FetchEvent);
    expect(e.respondWithCalled).toBe(false);
  }
  vi.unstubAllGlobals();
});

test('still serves the app shell from the cache', async () => {
  const { handleFetch } = await importSw();
  const e = fakeFetchEvent('https://10.7.0.1:8443/app.js');
  handleFetch(e as unknown as FetchEvent);
  expect(e.respondWithCalled).toBe(true);
  // The chain `handleFetch` hands to `respondWith` is still pending; let it
  // settle against the stubbed `caches`/`fetch` before restoring the real
  // globals, or the restore races the microtask and the promise resolves
  // against a real, unmocked `fetch`.
  await e.respondWithPromise;
  vi.unstubAllGlobals();
});
