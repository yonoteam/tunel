// @vitest-environment jsdom
//
// The way into a session's files, driven through `run()`'s own handlers and
// drawn with the real views.
//
// Nothing here is mocked except the connection. That is the point: the folder
// button in the session header is drawn *only* where `onOpenFiles` is wired
// (it is optional on `Handlers`, and `renderSession` draws nothing without
// it), so a build that forgot the wiring has no way into the explorer at all
// and every view test still passes. A test that handed `renderSession` a
// handlers object of its own would prove nothing about the app; this one asks
// the app what it drew.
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

// Every app a test opens is stopped after it (see the helper).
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
      // `extra` is everything past the file's name. A preview asks for a file
      // and nothing else, so anything recorded here is an option that came
      // back.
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

/** A running app with one session open, and the element everything is drawn
 *  into. */
async function openSession(): Promise<HTMLElement> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), root));
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  // Frames coalesce into one paint, so the list is not on screen the instant
  // the map arrives.
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  // A single-resident workspace opens its conversation directly from the
  // actual resident control on the workspace landing.
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  return root;
}

/** Taps the folder button and waits for the explorer, which opens only once
 *  the store has said where it was last. */
async function tapFiles(root: HTMLElement): Promise<void> {
  const btn = root.querySelector('[data-open-files="m1"]') as HTMLElement | null;
  expect(btn, 'the session header has no way into its files').not.toBeNull();
  btn!.click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
}

test('a session offers a way into its files, and it opens the explorer', async () => {
  const root = await openSession();
  await tapFiles(root);
  // Not "the handler fired": the screen changed. A control present, tappable
  // and inert is the defect this repository has paid for more than once.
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
  // And nowhere else's: a location is per session, and a phone holds several.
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
  // Out to the conversation, and back in.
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
  // `running` is the daemon declining to remove a live resident. Dropping the
  // location on that would send the operator back to the root of a session
  // that is still there, for a removal that did not happen.
  await saveExplorerLocation('m1', 'src/daemon');
  await openSession();
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'running' });
  await testWindow(10, 'room for a mistaken asynchronous removal to land');
  expect(await loadExplorerLocation('m1')).toBe('src/daemon');
});

test('a tap the operator moves on from does not open the explorer over where they went', async () => {
  // Where the explorer was last is read from IndexedDB, which answers a beat
  // later. Leaving the conversation inside that beat is a real sequence on a
  // phone, and an explorer that opened anyway would sit over the session list.
  const root = await openSession();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  (root.querySelector('[data-back]') as HTMLElement).click();
  await testWindow(20, 'the stored location answers inside this; an explorer opening late would open here');
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  expect(mocks.reads).toEqual([]);
});

/* ---------------------------------------------------------------------------
 * The preview, through the app's own handlers: a document tapped in the
 * listing, the answer that says where it can be fetched, and the silence that
 * is the only other thing the wire can produce.
 *
 * A preview is a PDF and nothing else: the control plane decides from the
 * file's first bytes (`preview::verify`) and answers only for a PDF, which the
 * app hands to the engine's own viewer.
 * ------------------------------------------------------------------------- */

/** Where the app sent this view, and a way to make the engine refuse.
 *
 *  jsdom declares `Location.assign` non-configurable, so the whole `location`
 *  is replaced on the window with a plain object for the length of one test —
 *  the walkthrough's `Phone` does the same, for the same reason. */
function standInLocation(opts: { refuse?: boolean } = {}): { assigned: string[]; restore(): void } {
  const real = window.location;
  const assigned: string[] = [];
  const stand = {
    href: real.href, origin: real.origin, protocol: real.protocol, host: real.host,
    hostname: real.hostname, port: real.port, pathname: real.pathname,
    search: real.search, hash: real.hash, toString: () => real.href,
    replace: () => { throw new Error('the app must never replace its own history entry'); },
    reload: () => {},
    assign: (u: string) => {
      if (opts.refuse === true) throw new Error('this engine will not navigate');
      assigned.push(u);
    },
  };
  Object.defineProperty(window, 'location', { configurable: true, value: stand });
  return {
    assigned,
    restore: () => Object.defineProperty(window, 'location', { configurable: true, value: real }),
  };
}

/** The explorer open on a folder holding a document and a source file. */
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

  // A preview and not a read: the two are different asks, and only one of them
  // is signed.
  expect(mocks.previews).toEqual([{ modelId: 'm1', path: 'state-of-play.pdf', extra: [] }]);
  expect(mocks.reads).toEqual([]);
  // The screen changed, rather than a handler having fired: the explorer is
  // gone and the preview says it is opening.
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  expect(root.querySelector('[data-preview-status]')?.textContent).toMatch(/opening/i);
});

test('the answer sends this view to the document and leaves the folder behind', async () => {
  const root = await standingOnAPage();
  const location = standInLocation();
  try {
    (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
    mocks.onCb!({ kind: 'preview-ready', modelId: 'm1', token: 'tok-1', previewKind: 'pdf' });

    expect(location.assigned).toEqual(['/preview/tok-1']);
    // Closed before the view left, so the folder is what the way back lands
    // on. Nothing is framed, and nothing asks for the file a second time.
    expect(root.querySelector('[data-preview-shell]')).toBeNull();
    expect(root.querySelector('[data-entry="state-of-play.pdf"]')).not.toBeNull();
    expect(root.querySelector('iframe')).toBeNull();
    expect(mocks.previews).toHaveLength(1);
    expect(mocks.reads).toEqual([]);
  } finally {
    location.restore();
  }
});

test('an engine that will not navigate leaves Open, and no switch or source control', async () => {
  const root = await standingOnAPage();
  const location = standInLocation({ refuse: true });
  try {
    (root.querySelector('[data-entry="state-of-play.pdf"] .rowhit') as HTMLElement).click();
    mocks.onCb!({ kind: 'preview-ready', modelId: 'm1', token: 'tok-1', previewKind: 'pdf' });

    const out = root.querySelector('[data-preview-open]') as HTMLAnchorElement;
    expect(out.getAttribute('href')).toBe('/preview/tok-1');
    expect(out.textContent).toBe('Open');
    expect(root.querySelector('iframe')).toBeNull();
    expect(root.querySelector('[data-scripts-switch]')).toBeNull();
    expect(root.querySelector('[data-preview-source]')).toBeNull();
    // The bar holds the way back and nothing else.
    expect(Array.from(root.querySelectorAll('.filesnav button, .filesnav input, .filesnav a'))
      .map((c) => c.getAttribute('data-preview-back') !== null)).toEqual([true]);
  } finally {
    location.restore();
  }
});

// The whole of what four server-side failures produce. Nothing arrives on the
// wire for any of them, so this is the only thing between the operator and a
// screen that says "Opening…" forever.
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
  // Before any answer, and after the deadline has spoken: the two states the
  // way back is tapped from.
  mocks.onCb!({ kind: 'preview-unanswered', modelId: 'm1', path: 'state-of-play.pdf' });

  (root.querySelector('[data-preview-back]') as HTMLElement).click();
  expect(root.querySelector('[data-preview-shell]')).toBeNull();
  expect(root.querySelector('[data-entry="state-of-play.pdf"]')).not.toBeNull();
  expect(mocks.reads).toEqual([]);
});
