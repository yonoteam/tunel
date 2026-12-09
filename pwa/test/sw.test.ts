import { test, expect, vi } from 'vitest';
import { readFile } from 'node:fs/promises';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { notificationFromPush, parsePushPayload, PUSH_BODY, PUSH_KINDS, PUSH_TITLE } from '../src/push.js';

const REPO = path.resolve(__dirname, '../..');
const constants = JSON.parse(readFileSync(path.join(REPO, 'crates/proto/tests/constants.json'), 'utf8'));

test('approval and ended notifications identify the resident by name', () => {
  for (const kind of ['approval_requested', 'resident_exited']) {
    expect(notificationFromPush({ kind, name: 'Garden' }).body).toContain('Garden');
    expect(parsePushPayload({ kind, name: 'Garden', seen_at: 17 })).toEqual({ kind, name: 'Garden' });
    for (const name of [null, 17, {}, []]) {
      expect(parsePushPayload({ kind, name })).toEqual({ kind });
    }
  }
});

test('unknown and unreadable pushes use the same fallback', () => {
  expect(notificationFromPush({ kind: 'new_kind' })).toEqual(notificationFromPush(null));
});

test('the words the server actually sends each wake the phone', () => {
  for (const kind of PUSH_KINDS) {
    const describe: (name?: string) => string = PUSH_BODY[kind];
    for (const name of [undefined, 'Garden', '']) {
      const notification = notificationFromPush({ kind, name });
      expect(notification).toEqual({ title: PUSH_TITLE, body: describe(name) });
      expect(notification.body).not.toContain('undefined');
    }
  }
});

test('this worker names exactly the push kinds the server names', () => {
  // Push uses its own protocol outside frames, read by a worker without app
  // state. Compare against the wire words of every `PushKind::ALL` entry, which
  // Rust writes to `crates/proto/tests/constants.json`, rather than a second
  // manual list that could repeat the same omission.
  expect(constants.push_kinds.length).toBeGreaterThan(0);
  expect([...constants.push_kinds].sort()).toEqual([...PUSH_KINDS].sort());
});

test('a wake-up that does not say what it is about still wakes the phone', () => {
  // Even unreadable payloads must notify. Dropping them would make the
  // operator unable to distinguish an unknown event from no server activity.
  for (const junk of [
    null, undefined, 'resident_exited', 42, [], ['resident_exited'],
    {}, { kind: 5 }, { kind: null }, { kind: '' }, { kinds: ['resident_exited'] },
  ]) {
    expect(notificationFromPush(junk), `${JSON.stringify(junk)} changed the wake-up`)
      .toEqual({ title: PUSH_TITLE, body: PUSH_BODY.unknown() });
    expect(parsePushPayload(junk)).toBeNull();
  }
});

test('a kind newer than this app still reaches the operator', () => {
  // A newer server can add a kind before the app updates. Keep the wake-up
  // with generic text so unknown words do not cost the notification.
  expect(parsePushPayload({ kind: 'resident_disappeared' })).toEqual({ kind: 'resident_disappeared' });
  expect(notificationFromPush({ kind: 'resident_disappeared' }))
    .toEqual({ title: PUSH_TITLE, body: PUSH_BODY.unknown() });
  for (const kind of ['toString', 'constructor', '__proto__']) {
    expect(notificationFromPush({ kind, name: 'Garden' }))
      .toEqual({ title: PUSH_TITLE, body: PUSH_BODY.unknown() });
  }
  // Extra notification fields also grant no authority and may be ignored.
  expect(parsePushPayload({ kind: 'resident_exited', seen_at: 17 })).toEqual({ kind: 'resident_exited' });
});

test('push events show one notification and keep unreadable events visible', async () => {
  const handlers: Record<string, (e: unknown) => void> = {};
  const show = vi.fn(() => Promise.resolve());
  vi.resetModules();
  vi.stubGlobal('self', {
    addEventListener: (kind: string, handler: (e: unknown) => void) => { handlers[kind] = handler; },
    registration: { showNotification: show },
  });
  try {
    await import('../src/sw.js');
    const cases = [
      ...PUSH_KINDS.flatMap((kind) => [undefined, 'Garden'].map((name) => ({
        data: { kind, name }, body: (PUSH_BODY[kind] as (name?: string) => string)(name),
      }))),
      { data: { kind: 'new_kind', name: 'Garden' }, body: PUSH_BODY.unknown() },
      { data: null, body: PUSH_BODY.unknown() },
    ];
    for (const { data, body } of cases) {
      show.mockClear();
      let pending: Promise<unknown> | undefined;
      handlers.push!({
        data: { json: () => { if (data === null) throw new Error('invalid JSON'); return data; } },
        waitUntil: (p: Promise<unknown>) => { pending = p; },
      });
      expect(pending).toBeInstanceOf(Promise);
      await pending;
      expect(show).toHaveBeenCalledExactlyOnceWith(PUSH_TITLE, { body });
    }
  } finally {
    vi.unstubAllGlobals();
  }
});

test('a new worker takes over immediately instead of waiting behind the old one', async () => {
  // Without `skipWaiting` the new worker stays waiting while the old one
  // controls the page, delaying a deploy by a launch or two. On iOS, the
  // update did not arrive until the app was removed and re-added.
  // Force-closing and reopening changed nothing.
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
  // Await the install event's `waitUntil` promise because it includes
  // `skipWaiting` after precaching.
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

// Possession of `/preview/<token>` authorises fetch, and the server returns
// `no-store`. Test `handleFetch` directly to ensure the worker does not
// intercept capability URLs.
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
  // Await the pending response before restoring globals. Otherwise the
  // promise may call real `fetch` instead of the stub after restoration.
  await e.respondWithPromise;
  vi.unstubAllGlobals();
});

test('the editor is precached with the shell', async () => {
  const handlers: Record<string, (e: unknown) => void> = {};
  let cached: string[] = [];
  vi.resetModules();
  vi.stubGlobal('self', {
    addEventListener: (k: string, fn: (e: unknown) => void) => { handlers[k] = fn; },
    skipWaiting: () => Promise.resolve(),
    clients: { claim: () => Promise.resolve() },
  });
  vi.stubGlobal('caches', {
    open: () => Promise.resolve({ addAll: (urls: string[]) => { cached = urls; return Promise.resolve(); } }),
    keys: () => Promise.resolve([]),
    delete: () => Promise.resolve(true),
    match: () => Promise.resolve(undefined),
  });
  await import('../src/sw.js');
  let installing: Promise<unknown> | undefined;
  handlers.install!({ waitUntil: (p: Promise<unknown>) => { installing = p; } });
  await installing;
  expect(cached).toContain('/editor.js');
  vi.unstubAllGlobals();
});

// The PDF viewer frame is an opaque origin, so its own fetches never reach
// this worker. The app's request for the viewer page is the one that could,
// and it goes to the network so the server's CSP and revalidation apply.
test('never intercepts the PDF viewer or pdf.js', async () => {
  const { handleFetch } = await importSw();
  for (const p of ['/pdf-viewer.html', '/pdf-viewer.js', '/pdfjs/pdf.min.mjs', '/pdfjs/pdf.worker.min.mjs']) {
    const e = fakeFetchEvent(`https://10.7.0.1:8443${p}`);
    handleFetch(e as unknown as FetchEvent);
    expect(e.respondWithCalled, p).toBe(false);
  }
  vi.unstubAllGlobals();
});
