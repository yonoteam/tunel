// @vitest-environment jsdom
// A recording names the handler that ran only if the app's own handlers note
// it. The view tests supply their own handlers, so these drive the real ones
// in `app.ts` and the composer through the screens that draw them.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { ModelRow } from '../src/views/types.js';
import type { ActionName, BackOutcome } from '../src/diagnostics/schema.js';
import { mountEditor, langFor } from '../src/editor/editor.js';
import { editorIn } from '../src/views/editor-screen.js';
import { slide } from './gesture.js';

const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  noted: [] as string[],
  outcomes: [] as (BackOutcome | undefined)[],
  writes: [] as { uploadId: string }[],
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendListDevices(): boolean { return false; }
    sendUsageLimits(): null { return null; }
    cancelUsageDeadline(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return 'n1'; }
    sendRead(): string { return 'r1'; }
    sendResolvePaths(): boolean { return true; }
    writeFits(): boolean { return true; }
    sendWritePart(p: { uploadId: string }): string {
      mocks.writes.push(p);
      return `w${mocks.writes.length}`;
    }
    sendPreview(): string { return 'p1'; }
    hasPendingForget(): boolean { return false; }
    historyBounds(): undefined { return undefined; }
    retryNow(): void {}
    dispose(): void {}
  },
}));

// Record each note's name while keeping the real recording hook behind them.
vi.mock('../src/diagnostics/sources.js', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../src/diagnostics/sources.js')>();
  return {
    ...actual,
    noteDiagnosticAction: (doc: Document, name: ActionName, outcome?: BackOutcome) => {
      mocks.noted.push(name);
      if (name === 'back') mocks.outcomes.push(outcome);
      actual.noteDiagnosticAction(doc, name, outcome);
    },
  };
});

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.noted = [];
  mocks.outcomes = [];
  mocks.writes = [];
});

const ROW: ModelRow = {
  id: 'm1', state: 'running', last_activity: 1_700_000_000_000, dir: '/home/op/work',
  harness: 'claude-code',
};

/** Start the app on the workspace list showing m1. */
async function onWorkspaces(): Promise<HTMLElement> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  // The editor module from source, as the walkthrough uses it.
  opened(await run(state, keys, new TraceCache(512), root, {
    loadEditor: () => Promise.resolve({ mountEditor, langFor }),
  }));
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([ROW]) });
  await vi.waitFor(() => expect(root.querySelector('[data-resident-open="m1"]')).not.toBeNull());
  return root;
}

/** Open m1's explorer on a folder holding one PDF. */
async function inTheExplorer(): Promise<HTMLElement> {
  const root = await onWorkspaces();
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
  mocks.onCb!({
    kind: 'file-listing', modelId: 'm1', path: '',
    entries: [{ name: 'slides.pdf', kind: 'file', size: 58_000, modified: 1 }],
  });
  return root;
}

// Mutation: Back without the action note.
test('Back from a preview reports that it acted', async () => {
  const root = await inTheExplorer();
  (root.querySelector('[data-entry="slides.pdf"] .rowhit') as HTMLElement).click();
  mocks.onCb!({ kind: 'preview-unanswered', modelId: 'm1', path: 'slides.pdf' });
  const back = root.querySelector('[data-preview-back]') as HTMLElement;
  mocks.noted = [];
  back.click();
  expect(root.querySelector('[data-preview-shell]')).toBeNull();
  expect(mocks.noted).toEqual(['back']);
  expect(mocks.outcomes).toEqual(['leave']);
});

// Mutation: Back without the action note.
test('closing the file browser reports that it acted', async () => {
  const root = await inTheExplorer();
  const back = root.querySelector('[data-files-back]') as HTMLElement;
  mocks.noted = [];
  back.click();
  expect(root.querySelector('[data-files-shell]')).toBeNull();
  expect(mocks.noted).toEqual(['back']);
  expect(mocks.outcomes).toEqual(['leave']);
});

// Mutation: Settings' Back without the action note.
test("Settings' Back reports that it acted", async () => {
  const root = await onWorkspaces();
  (root.querySelector('[data-open-settings]') as HTMLElement).click();
  const back = root.querySelector('[data-settings-back]') as HTMLElement;
  mocks.noted = [];
  back.click();
  expect(root.querySelector('[data-settings-back]')).toBeNull();
  expect(mocks.noted).toEqual(['back']);
  expect(mocks.outcomes).toEqual(['leave']);
});

// Mutation: the launch browser's close without the action note.
test("closing the launch browser reports that it acted", async () => {
  const root = await onWorkspaces();
  mocks.onCb!({ kind: 'status', state: 'live' });
  (root.querySelector('[data-new-resident]') as HTMLElement).click();
  const back = root.querySelector('[data-close-browser]') as HTMLElement;
  mocks.noted = [];
  back.click();
  expect(root.querySelector('[data-browser-shell]')).toBeNull();
  expect(mocks.noted).toEqual(['back']);
  expect(mocks.outcomes).toEqual(['leave']);
});

// Mutation: `backOutcome` naming a Back during the save `leave`.
test("an edited file's Back records that it saves first, and a second Back during the save that it was ignored", async () => {
  const root = await onWorkspaces();
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  (root.querySelector('[data-open-files="m1"]') as HTMLElement).click();
  await vi.waitFor(() => expect(root.querySelector('[data-files-shell]')).not.toBeNull());
  mocks.onCb!({
    kind: 'file-listing', modelId: 'm1', path: '',
    entries: [{ name: 'notes.txt', kind: 'file', size: 6, modified: 1 }],
  });
  (root.querySelector('[data-entry="notes.txt"] .rowhit') as HTMLElement).click();
  mocks.onCb!({ kind: 'file-window', modelId: 'm1', path: 'notes.txt', total: 6, offset: 0, length: 6, text: 'hello\n' });
  await vi.waitFor(() => expect(editorIn(root, 'm1', 'notes.txt')).not.toBeNull());
  editorIn(root, 'm1', 'notes.txt')!.insertAtCursor('x');
  const back = () => (root.querySelector('[data-file-back]') as HTMLElement).click();
  mocks.noted = [];
  back();
  expect(mocks.writes).toHaveLength(1);
  back();
  expect(mocks.writes, 'the second Back starts no save').toHaveLength(1);
  expect(mocks.noted).toEqual(['back', 'back']);
  expect(mocks.outcomes).toEqual(['save-then-leave', 'ignored-saving']);
});

/** Open m1's conversation with the link up, so Stop and Send are live. */
async function inTheConversation(): Promise<HTMLElement> {
  const root = await onWorkspaces();
  mocks.onCb!({ kind: 'status', state: 'live' });
  (root.querySelector('[data-resident-open="m1"]') as HTMLElement).click();
  await vi.waitFor(() => expect(root.querySelector('[data-send]')).not.toBeNull());
  return root;
}

// Mutation: the New resident handler without its name.
test('New resident names its handler', async () => {
  const root = await onWorkspaces();
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.noted = [];
  (root.querySelector('[data-new-resident]') as HTMLElement).click();
  expect(root.querySelector('[data-browser-shell]')).not.toBeNull();
  expect(mocks.noted).toEqual(['new-resident']);
});

// Mutation: the Stop handler without its note.
test('a slid Stop names its handler', async () => {
  const root = await inTheConversation();
  mocks.noted = [];
  slide(root.querySelector('[data-stop]') as HTMLElement);
  expect(mocks.noted).toEqual(['stop']);
});

// Mutation: Send without its note.
test('a slid Send names its handler, and an empty one records nothing', async () => {
  const root = await inTheConversation();
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  mocks.noted = [];
  slide(root.querySelector('[data-send]') as HTMLElement);
  expect(mocks.noted, 'an empty composer sends nothing').toEqual([]);
  input.value = 'check the resolver';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  slide(root.querySelector('[data-send]') as HTMLElement);
  expect(input.value).toBe('');
  expect(mocks.noted).toEqual(['send']);
});
