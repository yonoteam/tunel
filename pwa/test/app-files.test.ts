// @vitest-environment jsdom
// Exercise `run()` handlers with real views and only the connection mocked. The session
// folder control requires the optional `onOpenFiles` handler. A view test that supplies
// its own handler cannot detect missing app wiring, which would remove access to files
// entirely.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import { testWindow } from './helpers/test-window.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { ModelRow } from '../src/views/types.js';
import { loadExplorerLocation, saveExplorerLocation } from '../src/store.js';

const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  reads: [] as { modelId: string; path: string; offset?: number }[],
  previews: [] as { modelId: string; path: string; extra: unknown[] }[],
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return 'n1'; }
    sendRead(modelId: string, path: string, offset?: number): string {
      mocks.reads.push({ modelId, path, offset });
      return 'r1';
    }
    sendPreview(modelId: string, path: string, ...extra: unknown[]): string {
      // Record extra preview arguments to catch the reintroduction of preview options.
      mocks.previews.push({ modelId, path, extra });
      return 'p1';
    }
    hasPendingForget(): boolean { return false; }
    expandGap(): void {}
    dispose(): void {}
  },
}));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.reads = [];
  mocks.previews = [];
});

const ROW: ModelRow = {
  id: 'm1', state: 'running', last_activity: 1_700_000_000_000, dir: '/home/op/work',
  harness: 'claude-code',
};

async function openSession(): Promise<HTMLElement> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), root));
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  // Wait for the scheduled, coalesced render before querying the list.
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  return root;
}

/** The explorer opens after its stored location has loaded, so wait for that screen
 * before proceeding.
 */
async function tapFiles(root: HTMLElement): Promise<void> {
  const btn = root.querySelector('[data-open-files="m1"]') as HTMLElement | null;
  expect(btn, 'the session header has no way into its files').not.toBeNull();
  btn!.click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
}

test('a session offers a way into its files, and it opens the explorer', async () => {
  const root = await openSession();
  await tapFiles(root);
  // Verify navigation in the DOM so an inert control cannot pass by merely invoking a
  // handler.
  expect(root.querySelector('[data-files-shell]')).not.toBeNull();
  expect(root.querySelector('[data-files-path]')).not.toBeNull();
});

test('a session nobody has browsed opens at its own root', async () => {
  const root = await openSession();
  await tapFiles(root);
  expect(mocks.reads).toEqual([{ modelId: 'm1', path: '', offset: undefined }]);
});

test('opening the explorer goes back to where that session was left', async () => {
  await saveExplorerLocation('m1', 'src/daemon');
  const root = await openSession();
  await tapFiles(root);
  expect(mocks.reads).toEqual([{ modelId: 'm1', path: 'src/daemon', offset: undefined }]);
  // Remember explorer locations per session so browsing one cannot change another's
  // starting folder.
  expect(await loadExplorerLocation('m2')).toBeNull();
});

test('leaving the explorer and coming back returns to the folder it was on', async () => {
  const root = await openSession();
  await tapFiles(root);
  mocks.onCb!({
    kind: 'file-listing', modelId: 'm1', path: 'src',
    entries: [{ name: 'read.rs', kind: 'file', size: 9, modified: 1 }],
  });
  expect(root.querySelector('[data-entry="read.rs"]')).not.toBeNull();
  (root.querySelector('[data-files-back]') as HTMLElement).click();
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  mocks.reads = [];
  await tapFiles(root);
  expect(mocks.reads).toEqual([{ modelId: 'm1', path: 'src', offset: undefined }]);
});

test('a folder row asks for its names and a file row asks for the top of the file', async () => {
  const root = await openSession();
  await tapFiles(root);
  mocks.onCb!({
    kind: 'file-listing', modelId: 'm1', path: '',
    entries: [
      { name: 'src', kind: 'dir', size: 0, modified: 2 },
      { name: 'notes.md', kind: 'file', size: 40, modified: 1 },
    ],
  });
  mocks.reads = [];
  (root.querySelector('[data-entry="src"] .rowhit') as HTMLElement).click();
  (root.querySelector('[data-entry="notes.md"] .rowhit') as HTMLElement).click();
  expect(mocks.reads).toEqual([
    { modelId: 'm1', path: 'src', offset: undefined },
    { modelId: 'm1', path: 'notes.md', offset: 0 },
  ]);
});

test('a window puts the file on screen, and a read nobody answers says so', async () => {
  const root = await openSession();
  await tapFiles(root);
  mocks.onCb!({
    kind: 'file-window', modelId: 'm1', path: 'notes.md',
    total: 12, offset: 0, length: 12, text: 'hello there', first_line: 1,
  });
  expect(root.querySelector('[data-reader]')?.textContent).toContain('hello there');

  mocks.onCb!({ kind: 'read-unanswered', modelId: 'm1', path: 'notes.md' });
  const said = root.querySelector('[data-files-error]');
  expect(said?.textContent).toContain('Nothing came back');
});

test('forgetting a session takes its remembered location with it', async () => {
  await saveExplorerLocation('m1', 'src/daemon');
  await openSession();
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });
  await vi.waitFor(async () => expect(await loadExplorerLocation('m1')).toBeNull());
});

test('a removal that removed nothing leaves the location alone', async () => {
  // The `running` result refuses removal of a live resident. Retain its stored location
  // so a refused removal cannot reset the explorer to the root.
  await saveExplorerLocation('m1', 'src/daemon');
  await openSession();
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'running' });
  await testWindow(10, 'room for a mistaken asynchronous removal to land');
  expect(await loadExplorerLocation('m1')).toBe('src/daemon');
});

test('a tap the operator moves on from does not open the explorer over where they went', async () => {
  // IndexedDB returns the explorer location asynchronously. Leaving the conversation
  // before it returns must prevent a late explorer open over the landing.
  const root = await openSession();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  (root.querySelector('[data-back]') as HTMLElement).click();
  await testWindow(20, 'the stored location answers inside this; an explorer opening late would open here');
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  expect(mocks.reads).toEqual([]);
});

/* The control plane verifies PDF bytes in `preview::verify` before returning a preview
 * token. The app draws the PDF in its own sandboxed viewer frame. Exercise success,
 * a viewer failure and unanswered-preview status through app handlers.
 */

/** Replace the whole location object because jsdom makes `Location.assign`
 * non-configurable. The walkthrough's `Phone` uses the same approach.
 */
function standInLocation(): { assigned: string[]; restore(): void } {
  const real = window.location;
  const assigned: string[] = [];
  const stand = {
    href: real.href, origin: real.origin, protocol: real.protocol, host: real.host,
    hostname: real.hostname, port: real.port, pathname: real.pathname,
    search: real.search, hash: real.hash, toString: () => real.href,
    replace: () => { throw new Error('the app must never replace its own history entry'); },
    reload: () => {},
    assign: (u: string) => { assigned.push(u); },
  };
  Object.defineProperty(window, 'location', { configurable: true, value: stand });
  return {
    assigned,
    restore: () => Object.defineProperty(window, 'location', { configurable: true, value: real }),
  };
}

async function standingOnAPage(): Promise<HTMLElement> {
  const root = await openSession();
  await tapFiles(root);
  mocks.onCb!({
    kind: 'file-listing', modelId: 'm1', path: '',
    entries: [
      { name: 'state-of-play.pdf', kind: 'file', size: 58_000, modified: 1 },
      { name: 'read.rs', kind: 'file', size: 8_601, modified: 1 },
    ],
  });
  mocks.reads = [];
  return root;
}

test('tapping a document asks for a preview and puts the operator on the screen for it', async () => {
  const root = await standingOnAPage();
  (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();

  // Preview is signed and read is unsigned. Verify the tap requests only preview.
  expect(mocks.previews).toEqual([{ modelId: 'm1', path: 'state-of-play.pdf', extra: [] }]);
  expect(mocks.reads).toEqual([]);
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  expect(root.querySelector('[data-preview-status]')?.textContent).toMatch(/opening/i);
});

test('the answer draws the document in the app, and the view never leaves it', async () => {
  const root = await standingOnAPage();
  // In the document, as the app's root is: a frame off the page is let go.
  document.body.appendChild(root);
  const location = standInLocation();
  try {
    (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
    mocks.onCb!({ kind: 'preview-ready', modelId: 'm1', token: 'tok-1', previewKind: 'pdf' });

    expect(location.assigned, 'no hand-off to the phone\u2019s own viewer').toEqual([]);
    expect(root.querySelector('[data-preview-shell]')).not.toBeNull();
    const frame = root.querySelector('iframe[data-pdf-frame]') as HTMLIFrameElement;
    expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
    // The bar carries the way back and nothing else.
    expect(Array.from(root.querySelectorAll('.filesnav button, .filesnav input, .filesnav a'))
      .map((c) => c.getAttribute('data-preview-back') !== null)).toEqual([true]);
    expect(root.querySelector('[data-scripts-switch]')).toBeNull();
    expect(mocks.previews).toHaveLength(1);
    expect(mocks.reads).toEqual([]);

    // Further events redraw the screen, never the viewer.
    mocks.onCb!({ kind: 'status', state: 'live' } as ConnEvent);
    expect(root.querySelector('iframe[data-pdf-frame]')).toBe(frame);
  } finally {
    location.restore();
    root.remove();
  }
});

test('a viewer that cannot show the document says nothing came back', async () => {
  const root = await standingOnAPage();
  // In the document, so the frame has a window of its own to answer from.
  document.body.appendChild(root);
  try {
    (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
    mocks.onCb!({ kind: 'preview-ready', modelId: 'm1', token: 'tok-1', previewKind: 'pdf' });
    const frame = root.querySelector('iframe[data-pdf-frame]') as HTMLIFrameElement;
    expect(frame.contentWindow).not.toBeNull();
    window.dispatchEvent(new MessageEvent('message', { data: { t: 'fatal' }, source: frame.contentWindow }));
    expect(root.querySelector('iframe')).toBeNull();
    expect(root.querySelector('[data-preview-status]')?.getAttribute('data-preview-state')).toBe('unanswered');
  } finally {
    root.remove();
  }
});

// Server-side preview failures can leave no preview answer. The unanswered event must
// end the opening status so the operator is not left waiting indefinitely.
test('a preview nobody answered says so on the screen that is waiting', async () => {
  const root = await standingOnAPage();
  (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
  mocks.onCb!({ kind: 'preview-unanswered', modelId: 'm1', path: 'state-of-play.pdf' });

  expect(root.querySelector('iframe')).toBeNull();
  expect(root.querySelector('[data-preview-status]')?.getAttribute('data-preview-state')).toBe('unanswered');
});

test('going back from a preview returns to the folder without asking for it again', async () => {
  const root = await standingOnAPage();
  (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
  mocks.onCb!({ kind: 'preview-unanswered', modelId: 'm1', path: 'state-of-play.pdf' });

  (root.querySelector('[data-preview-back]') as HTMLElement).click();
  expect(root.querySelector('[data-preview-shell]')).toBeNull();
  expect(root.querySelector('[data-entry="state-of-play.pdf"]')).not.toBeNull();
  expect(mocks.reads).toEqual([]);
});
