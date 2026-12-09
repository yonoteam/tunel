import { test, expect } from 'vitest';
import {
  initialNavigation, openSession, back, openBrowser, closeBrowser, listing, browseError,
  openSettings,
  openSpawnedPane, openSpawnedChild, showConversationPane, reconcileSpawnedNavigation,
  clearBrowseError, browseNotice, openFiles, closeFiles, listDir, readFile, openPath, previewRead,
  fileListing, fileWindow, readUnanswered, filesError, readJump, readerIdle,
  openFile, fileBack, previewReady, previewUnanswered,
  type ListingEvent, type FileWindowEvent,
} from '../../src/model/navigation.js';
import { directChildren } from '../../src/model/workspaces.js';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';
import { nextRefill } from '../../src/views/reader-span.js';
import type { NavigationState } from '../../src/model/types.js';

// Converting a listing to an occupied boolean loses session counts, and
// defaulting `modified` to zero loses timestamps. Test the extracted
// projection directly so those changes fail assertions before they disable
// the phone's in-use indicator.

const opened = openBrowser(initialNavigation).state;

test('entries pass through with their real sessions count and mtime, not a synthesized occupied flag', () => {
  const e: ListingEvent = {
    kind: 'listing', path: '/a', parent: null,
    entries: [
      { name: 'busy', sessions: 3, modified: 1_700_000_000_000 },
      { name: 'quiet', sessions: 0, modified: 1_650_000_000_000 },
    ],
  };
  const view = listing(opened, e).state.browsing;
  expect(view?.entries).toEqual([
    { name: 'busy', sessions: 3, modified: 1_700_000_000_000 },
    { name: 'quiet', sessions: 0, modified: 1_650_000_000_000 },
  ]);
});

test('root and here_sessions are carried onto the view', () => {
  const e: ListingEvent = {
    kind: 'listing', path: '/home/op/Programs', parent: '/home/op',
    root: '/home/op', here_sessions: 2, entries: [],
  };
  const view = listing(opened, e).state.browsing;
  expect(view?.root).toBe('/home/op');
  expect(view?.here_sessions).toBe(2);
});

test('root and here_sessions are left undefined rather than fabricated when the server does not send them', () => {
  const e: ListingEvent = { kind: 'listing', path: '/a', parent: null, entries: [] };
  const view = listing(opened, e).state.browsing;
  expect(view?.root).toBeUndefined();
  expect(view?.here_sessions).toBeUndefined();
});

test('a fresh listing clears whatever notice the last launch attempt left on this screen', () => {
  const e: ListingEvent = { kind: 'listing', path: '/a', parent: null, entries: [] };
  expect(listing(opened, e).state.browsing?.notice).toBeUndefined();
});

test('a refused listing carries the error the server gave, rather than losing it', () => {
  const e: ListingEvent = {
    kind: 'listing', path: '/x', parent: null, entries: [], error: 'outside the root',
  };
  expect(listing(opened, e).state.browsing?.error).toBe('This folder could not be read.');
  expect(listing(opened, e).state.browsing).toHaveProperty('errorDetail', 'reason: none\nerror: outside the root');
});

test('the picker’s error is the mapped line, with the detail kept for the ▸', () => {
  const event = { kind: 'listing' as const, path: '/x', parent: null, entries: [], error: 'raw /x' };
  const unknown = listing(opened, { ...event, reason: 'future' }).state;
  expect(unknown.browsing).toMatchObject({
    error: 'This folder could not be read.', errorDetail: 'reason: future\nerror: raw /x',
  });
  const known = listing(unknown, { ...event, reason: 'missing' }).state;
  expect(known.browsing?.error).toBe('That folder does not exist.');
  expect(known.browsing).toHaveProperty('errorDetail', undefined);
  expect(clearBrowseError(unknown).state.browsing).toHaveProperty('errorDetail', undefined);
  expect(browseError(unknown).state.browsing).toHaveProperty('errorDetail', undefined);
  const success = listing(unknown, { kind: 'listing', path: '/', parent: null, entries: [] }).state;
  expect(success.browsing?.error).toBeUndefined();
  expect(success.browsing).not.toHaveProperty('errorDetail');
});

test('a file listing error from the server is mapped, and an unlisted one keeps its words for the ▸', () => {
  const event = { kind: 'file-listing' as const, modelId: 'm1', path: 'gone', entries: [] };
  const unknown = fileListing(standing(), { ...event, error: 'raw /srv/path' }).state;
  expect(unknown.files).toMatchObject({ error: 'Couldn’t open. Try again.', errorDetail: 'raw /srv/path' });
  for (const [error, line] of [
    ['that path is not inside this session\'s directory', 'That folder is outside this resident.'],
    ['there is nothing at that path', 'Nothing is there any more.'],
    ['that directory could not be read', 'This folder could not be read.'],
    ['that session\'s directory could not be read', 'This folder could not be read.'],
  ] as const) {
    const known = fileListing(unknown, { ...event, error }).state;
    expect(known.files?.error).toBe(line);
    expect(known.files).toHaveProperty('errorDetail', undefined);
  }
  expect(listDir(unknown, 'm1', '').state.files).toHaveProperty('errorDetail', undefined);
  const success = fileListing(unknown, event).state;
  expect(success.files?.error).toBeUndefined();
  expect(success.files).toHaveProperty('errorDetail', undefined);
});

test('the first path-link refusal keeps its mapped line and detail through parent fallback', () => {
  for (const error of ['raw /srv/first', 'there is nothing at that path']) {
    const state = standing();
    const start = { ...state, files: { ...state.files!, pathLink: { path: 'a/b' } } };
    const first = fileListing(start, { kind: 'file-listing', modelId: 'm1', path: 'a/b', entries: [], error }).state;
    const expected = error === 'raw /srv/first'
      ? { error: 'Couldn’t open. Try again.', errorDetail: error }
      : { error: 'Nothing is there any more.', errorDetail: undefined };
    expect(first.files).toMatchObject(expected);
    expect(first.files?.pathLink).toMatchObject({ path: 'a', ...expected });
    const next = fileListing(first, {
      kind: 'file-listing', modelId: 'm1', path: 'a', entries: [], error: 'a different raw refusal',
    }).state;
    expect(next.files).toMatchObject(expected);
    for (const terminal of [{}, { error: 'yet another raw refusal' }]) {
      const last = fileListing(next, { kind: 'file-listing', modelId: 'm1', path: '', entries: [], ...terminal }).state;
      expect(last.files).toMatchObject(expected);
      expect(last.files?.pathLink).toBeUndefined();
    }
    const fileParent = fileWindow(first, {
      kind: 'file-window', modelId: 'm1', path: 'a', offset: 0, total: 1, length: 1, text: 'x',
    }).state;
    expect(fileParent.files).toMatchObject(expected);
    expect(fileParent.files?.pathLink).toMatchObject({ path: '', ...expected });
  }
});

test('new reads, timeouts and unreadable answers clear the previous listing detail', () => {
  const state = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: 'gone', entries: [], error: 'raw /srv/path',
  }).state;
  const nextStates = [
    readFile(state, 'm1', 'a.txt', 0).state,
    openPath(state, 'm1', 'a.txt', 'screen').state,
    readUnanswered(state, { kind: 'read-unanswered', modelId: 'm1', path: 'gone' }).state,
    filesError(state).state,
    fileWindow(state, { kind: 'file-window', modelId: 'm1', path: 'a.txt', offset: 0, total: 1, length: 1, text: 'x' }).state,
  ];
  for (const next of nextStates) expect(next.files).toHaveProperty('errorDetail', undefined);
});

test('a refused listing keeps the trail it already had, rather than snapping to the path that was refused', () => {
  // A refused listing names the requested path and lacks a resolved root.
  // Replacing the current listing with it would navigate to a nonexistent
  // path and discard the root needed for breadcrumbs.
  const prev = {
    path: '/home/op/a/b', parent: '/home/op/a', root: '/home/op',
    entries: [{ name: 'b', sessions: 0, modified: 0 }],
  };
  const state = { ...initialNavigation, browsing: prev };
  const refusal: ListingEvent = {
    kind: 'listing', path: '/home/op/a/b/gone', parent: null,
    entries: [], error: 'no such directory',
  };
  const view = listing(state, refusal).state.browsing;
  expect(view?.path).toBe('/home/op/a/b');
  expect(view?.root).toBe('/home/op');
  expect(view?.entries).toEqual(prev.entries);
  expect(view?.error).toBe('This folder could not be read.');
});

test('a good listing still replaces state wholesale, even with a previous view on hand', () => {
  const prev = {
    path: '/home/op/a', parent: '/home/op', root: '/home/op', entries: [],
  };
  const state = { ...initialNavigation, browsing: prev };
  const e: ListingEvent = {
    kind: 'listing', path: '/home/op/a/c', parent: '/home/op/a',
    root: '/home/op', entries: [{ name: 'd', sessions: 0, modified: 5 }],
  };
  const view = listing(state, e).state.browsing;
  expect(view?.path).toBe('/home/op/a/c');
  expect(view?.entries).toEqual([{ name: 'd', sessions: 0, modified: 5 }]);
});

test('path and parent pass through unchanged', () => {
  const e: ListingEvent = { kind: 'listing', path: '/a/b', parent: '/a', entries: [] };
  const view = listing(opened, e).state.browsing;
  expect(view?.path).toBe('/a/b');
  expect(view?.parent).toBe('/a');
});


test('opening a session leaves the browser and asks for the stream from its beginning', () => {
  const browsing = openBrowser(initialNavigation).state;
  const r = openSession(browsing, 'm1');
  expect(r.state.openModel).toBe('m1');
  expect(r.state.browsing).toBeNull();
  expect(r.effects).toEqual([
    { kind: 'subscribe', channel: 'trace/m1', mode: 'from-zero' },
  ]);
});

test('back leaves the browser alone and only closes the session', () => {
  const browsing = openBrowser(initialNavigation).state;
  const opened2 = openSession(browsing, 'm1').state;
  const r = back(opened2);
  expect(r.state.openModel).toBeNull();
  expect(r.effects).toEqual([]);
});

test('Spawned pane subscribes to its owner fallback channel and child opens subscribe only to that child trace', () => {
  const owner = openSession(initialNavigation, 'owner-1').state;
  const pane = openSpawnedPane(owner, 'owner-1');
  expect(pane.state.openModel).toBe('owner-1');
  expect(pane.state.conversationPane).toBe('spawned');
  expect(pane.effects).toEqual([
    { kind: 'subscribe', channel: 'native-unattributed/owner-1', mode: 'from-zero' },
  ]);

  const child = openSpawnedChild(pane.state, 'owner-1', 'child-1');
  expect(child.state.openModel).toBe('child-1');
  expect(child.state.conversationPane).toBe('conversation');
  expect(child.state.spawnedStack).toEqual(['owner-1']);
  expect(child.effects).toEqual([
    { kind: 'subscribe', channel: 'trace/child-1', mode: 'from-zero' },
  ]);
  expect(child.effects).not.toContainEqual(expect.objectContaining({ channel: 'trace/owner-1' }));
});

test('child and deeper-child Back restore each immediate parent Spawned pane before conversation Back', () => {
  const root = openSession(initialNavigation, 'root').state;
  const rootPane = openSpawnedPane(root, 'root').state;
  const child = openSpawnedChild(rootPane, 'root', 'child').state;
  const childPane = openSpawnedPane(child, 'child').state;
  const grandchild = openSpawnedChild(childPane, 'child', 'grandchild').state;

  const toChildPane = back(grandchild).state;
  expect(toChildPane).toMatchObject({
    openModel: 'child', conversationPane: 'spawned', spawnedStack: ['root'],
  });
  const toChildConversation = back(toChildPane).state;
  expect(toChildConversation).toMatchObject({
    openModel: 'child', conversationPane: 'conversation', spawnedStack: ['root'],
  });
  const toRootPane = back(toChildConversation).state;
  expect(toRootPane).toMatchObject({
    openModel: 'root', conversationPane: 'spawned', spawnedStack: [],
  });
});

test('only immediate children are shown at each navigation level', () => {
  const rows = [
    { id: 'root', parent_id: undefined },
    { id: 'child-a', parent_id: 'root' },
    { id: 'child-b', parent_id: 'root' },
    { id: 'grandchild', parent_id: 'child-a' },
  ] as never;
  expect(directChildren(rows, 'root').map((row) => row.id)).toEqual(['child-a', 'child-b']);
  expect(directChildren(rows, 'child-a').map((row) => row.id)).toEqual(['grandchild']);
});

test('activity refresh preserves an unchanged open child route but prunes stale ancestry', () => {
  const rows = [
    { id: 'root', parent_id: undefined },
    { id: 'child', parent_id: 'root' },
  ] as never;
  const opened = openSpawnedChild(
    openSpawnedPane(openSession(initialNavigation, 'root').state, 'root').state,
    'root', 'child',
  ).state;
  const same = reconcileSpawnedNavigation(opened, rows, new Set());
  expect(same).toBe(opened);
  expect(same.openModel).toBe('child');

  const pruned = reconcileSpawnedNavigation(same, [rows[1]] as never, new Set());
  expect(pruned.openModel).toBe('child');
  expect(pruned.spawnedStack).toEqual([]);
  expect(back(pruned).state.openModel).toBeNull();
});

test('activity refresh preserves an empty Spawned pane for a corroborated independent owner', () => {
  const owner = {
    id: 'owner', execution_kind: 'independent',
    execution_owner_id: 'owner', authority_owner_id: 'owner',
  };
  const pane = openSpawnedPane(openSession(initialNavigation, 'owner').state, 'owner').state;

  const refreshed = reconcileSpawnedNavigation(pane, [owner] as never, new Set());

  expect(refreshed).toBe(pane);
  expect(refreshed).toMatchObject({ openModel: 'owner', conversationPane: 'spawned' });
});

test('activity refresh still closes an empty Spawned pane for missing or non-corroborated owners', () => {
  const pane = openSpawnedPane(openSession(initialNavigation, 'owner').state, 'owner').state;
  const nonCorroborated = {
    id: 'owner', execution_kind: 'independent',
    execution_owner_id: 'different-owner', authority_owner_id: 'owner',
  };

  const missing = reconcileSpawnedNavigation(pane, [], new Set());
  const nonCorroboratedRefresh = reconcileSpawnedNavigation(pane, [nonCorroborated] as never, new Set());

  expect(missing.conversationPane).toBe('conversation');
  expect(nonCorroboratedRefresh.conversationPane).toBe('conversation');
});

test('switching back to Conversation preserves root history and clears only the spawned pane', () => {
  const s = openSpawnedPane(openSession(initialNavigation, 'root').state, 'root').state;
  const returned = showConversationPane(s, 'root');
  expect(returned.state.openModel).toBe('root');
  expect(returned.state.conversationPane).toBe('conversation');
  expect(returned.effects).toEqual([]);
});

test('opening the browser asks the server to list the root', () => {
  const r = openBrowser(initialNavigation);
  expect(r.state.browsing).toEqual({ path: '', parent: null, entries: [] });
  expect(r.effects).toEqual([{ kind: 'send-browse', path: '' }]);
});

test('closing the browser clears it and asks for nothing', () => {
  const browsing = openBrowser(initialNavigation).state;
  const r = closeBrowser(browsing);
  expect(r.state.browsing).toBeNull();
  expect(r.effects).toEqual([]);
});

// A late listing must not reopen a browser the operator already closed.
// Check the state transition directly as well as through the walkthrough.
test('a listing that arrives after the browser is closed does not reopen it', () => {
  const e: ListingEvent = { kind: 'listing', path: '/a', parent: null, entries: [] };
  const r = listing(initialNavigation, e);
  expect(r.state.browsing).toBeNull();
  expect(r.effects).toEqual([]);
});

test('a browse error is ignored once the browser is closed', () => {
  const r = browseError(initialNavigation);
  expect(r.state.browsing).toBeNull();
});

test('a browse error annotates the open browser without discarding it', () => {
  const browsing = openBrowser(initialNavigation).state;
  const r = browseError(browsing);
  expect(r.state.browsing?.error).toBe('This folder could not be read.');
  expect(r.state.browsing?.path).toBe('');
});

test('a launch notice lands on the browse screen without discarding the listing', () => {
  const browsing = listing(openBrowser(initialNavigation).state,
    { kind: 'listing', path: '/a', parent: null, entries: [{ name: 'x', sessions: 0, modified: 0 }] }).state;
  const r = browseNotice(browsing, 'starting…');
  expect(r.state.browsing?.notice).toBe('starting…');
  expect(r.state.browsing?.path).toBe('/a');
  expect(r.state.browsing?.entries).toHaveLength(1);
});

test('a launch notice for a browser that is already closed lands nowhere', () => {
  const r = browseNotice(initialNavigation, 'starting…');
  expect(r.state.browsing).toBeNull();
  // Preserve identity so callers can detect no change without deep comparison.
  expect(r.state).toBe(initialNavigation);
});

test('asking for a launch clears the last error without discarding the listing', () => {
  const browsing = listing(openBrowser(initialNavigation).state,
    { kind: 'listing', path: '/a', parent: null, entries: [{ name: 'x', sessions: 0, modified: 0 }] }).state;
  const withError = browseError(browsing).state;
  const r = clearBrowseError(withError);
  expect(r.state.browsing?.error).toBeUndefined();
  expect(r.state.browsing?.path).toBe('/a');
  expect(r.state.browsing?.entries).toHaveLength(1);
});

test('a transition does not mutate its argument', () => {
  const before = openBrowser(initialNavigation).state;
  listing(before, { kind: 'listing', path: '/a', parent: null, entries: [] });
  expect(before.browsing).toEqual({ path: '', parent: null, entries: [] });
});


function standing(): NavigationState {
  const opened = openFiles({ ...initialNavigation, openModel: 'm1' }, 'm1', '').state;
  return fileListing(opened, {
    kind: 'file-listing', modelId: 'm1', path: '',
    entries: [
      { name: 'src', kind: 'dir', size: 0, modified: 2 },
      { name: 'notes.md', kind: 'file', size: 40, modified: 1 },
    ],
  }).state;
}

test('a_refused_path_link_lands_on_the_nearest_existing_folder', () => {
  const opened = openFile(initialNavigation, 'm1', 'a/b/gone.pdf', { kind: 'chat' }, { screen: 'screen1' });
  expect(opened.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b/gone.pdf' }]);
  const refused = previewRead(opened.state, {
    kind: 'file-listing', modelId: 'm1', path: 'a/b/gone.pdf', entries: [], error: 'File is gone.',
  });
  expect(refused.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b' }]);
  const entries = [{ name: 'sibling.md', kind: 'file' as const, size: 4, modified: 0 }];
  const nearest = fileListing(refused.state, { kind: 'file-listing', modelId: 'm1', path: 'a/b', entries });
  expect(nearest.state.files).toMatchObject({ path: 'a/b', entries, error: 'Couldn’t open. Try again.', errorDetail: 'File is gone.', loading: false });

  let walk = refused;
  for (const [missing, parent] of [['a/b', 'a'], ['a', '']]) {
    walk = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: missing!, entries: [], error: 'Folder is gone.' });
    expect(walk.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: parent }]);
  }
  const root = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: '', entries });
  expect(root.state.files).toMatchObject({ path: '', entries, error: 'Couldn’t open. Try again.', errorDetail: 'File is gone.', loading: false });
  const rootRefused = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: '', entries: [], error: 'Root refused.' });
  expect(rootRefused.effects).toEqual([]);
  expect(rootRefused.state.files).toMatchObject({ error: 'Couldn’t open. Try again.', errorDetail: 'File is gone.' });

  const binary = previewRead(opened.state, { kind: 'file-window', modelId: 'm1', path: 'a/b/gone.pdf',
    total: 4, offset: 0, length: 0, text: '', refused: 'unreadable' });
  expect(binary.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b' }]);
  expect(binary.state.files?.error).toBe('This file could not be read.');
  const parentIsFile = fileWindow(refused.state, { kind: 'file-window', modelId: 'm1', path: 'a/b',
    total: 4, offset: 0, length: 4, text: 'file' });
  expect(parentIsFile.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a' }]);
  expect(parentIsFile.state.files).toMatchObject({ error: 'Couldn’t open. Try again.', errorDetail: 'File is gone.' });
  const read = previewRead(opened.state, { kind: 'file-window', modelId: 'm1', path: 'a/b/gone.pdf',
    total: 4, offset: 0, length: 4, text: 'okay' });
  expect(read.state.files?.pathLink).toBeUndefined();
  expect(openPath(refused.state, 'm1', 'elsewhere', 'screen1').state.files?.pathLink).toBeUndefined();
  expect(listDir(refused.state, 'm1', '').state.files?.pathLink).toBeUndefined();
  expect(readFile(refused.state, 'm1', 'elsewhere', 0).state.files?.pathLink).toBeUndefined();
});

test('opening the explorer asks for the path it was given, and says it is waiting', () => {
  // The caller supplies the stored explorer location because this model
  // cannot read storage. Do not replace that path with the session root.
  const t = openFiles({ ...initialNavigation, openModel: 'm1' }, 'm1', 'src/daemon');
  expect(t.state.files).toEqual({ modelId: 'm1', path: 'src/daemon', entries: [], loading: true });
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'src/daemon' }]);
  // Keep the underlying conversation and trace for return from the explorer.
  expect(t.state.openModel).toBe('m1');
});

test('a session with nowhere remembered opens at its own root', () => {
  const t = openFiles({ ...initialNavigation, openModel: 'm1' }, 'm1', '');
  expect(t.state.files?.path).toBe('');
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: '' }]);
});

test('a typed path is one ask with no offset — nothing here probes and nothing retries', () => {
  // Probing or adding an offset would guess whether this path is a file.
  // Only the control plane can determine its type from the filesystem.
  const t = openPath(standing(), 'm1', 'src/read.rs', 'screen1');
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'src/read.rs' }]);
  expect(Object.keys(t.effects[0]!)).not.toContain('offset');
});

test('a folder row asks for names and a file row asks for the top of the file', () => {
  expect(listDir(standing(), 'm1', 'src').effects)
    .toEqual([{ kind: 'send-read', modelId: 'm1', path: 'src' }]);
  expect(readFile(standing(), 'm1', 'notes.md', 0).effects)
    .toEqual([{ kind: 'send-read', modelId: 'm1', path: 'notes.md', offset: 0 }]);
});

test('a listing replaces the folder on screen and writes down where that is', () => {
  const s = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: 'src',
    entries: [{ name: 'read.rs', kind: 'file', size: 9, modified: 3 }],
    truncated: 2,
  });
  expect(s.state.files).toEqual({
    modelId: 'm1', path: 'src',
    entries: [{ name: 'read.rs', kind: 'file', size: 9, modified: 3 }],
    truncated: 2, error: undefined, loading: false,
  });
  // Save location only after success. Saving on tap could reopen a refused
  // path repeatedly with no navigable location underneath.
  expect(s.effects).toEqual([{ kind: 'save-explorer-location', modelId: 'm1', path: 'src' }]);
});

test('a refused listing keeps the folder that was on screen and says why', () => {
  const s = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: '../../etc', entries: [],
    error: 'that path is outside this session',
  });
  expect(s.state.files?.path).toBe('');
  expect(s.state.files?.entries).toHaveLength(2);
  expect(s.state.files?.error).toBe('Couldn’t open. Try again.');
  expect(s.state.files).toHaveProperty('errorDetail', 'that path is outside this session');
  expect(s.state.files?.loading).toBe(false);
  // A refused path is not a successful explorer location to persist.
  expect(s.effects).toEqual([]);
});

test('a window turns the screen into the reader without losing the folder under it', () => {
  const s = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'notes.md',
    total: 400, offset: 0, length: 120, text: 'hello', first_line: 1,
  });
  // Preserve `first_line` on its window, not on the whole file. One window
  // does not establish either end of this larger file.
  expect(s.state.files?.file).toEqual({
    modelId: 'm1', path: 'notes.md', total: 400,
    windows: [{ offset: 0, length: 120, text: 'hello', first_line: 1 }],
    prefix: [], deadTop: false, deadBottom: false,
    refused: undefined, loading: false,
  });
  // Retain folder entries to return without re-fetching them.
  expect(s.state.files?.entries).toHaveLength(2);
  expect(s.effects).toEqual([{ kind: 'save-explorer-location', modelId: 'm1', path: 'notes.md' }]);
});

test('a file the server would not read still opens the reader, and is not written down', () => {
  // Show `not_text` on the reader for the selected file, but do not persist
  // a location that would reopen to a refusal.
  const s = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'icon.png',
    total: 24576, offset: 0, length: 0, text: '', refused: 'not_text',
  });
  expect(s.state.files?.file?.refused).toBe('not_text');
  expect(s.effects).toEqual([]);
});

test('another window of the open file keeps the span on screen while it is asked for', () => {
  // Preserve the loaded span while requesting another window, or the rail
  // would jump to the top and the displayed text would disappear.
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'big.log',
    total: 8192, offset: 0, length: 1024, text: 'page 0',
  }).state;
  const scrubbing = readFile(open, 'm1', 'big.log', 4096).state;
  expect(scrubbing.files?.file?.windows).toEqual([{ offset: 0, length: 1024, text: 'page 0' }]);
  expect(scrubbing.files?.file?.loading).toBe(true);
  // This request belongs to the reader. Marking the listing as loading
  // would display Loading beneath text already available to read.
  expect(scrubbing.files?.loading).toBe(false);
});

test('a tap on a different file waits on the listing, not in a reader with no file in it', () => {
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'a.txt',
    total: 10, offset: 0, length: 10, text: 'a',
  }).state;
  const other = readFile(open, 'm1', 'b.txt', 0).state;
  expect(other.files?.file?.path).toBe('a.txt');
  expect(other.files?.loading).toBe(true);
});

test('leaving a file goes back to the folder immediately rather than blanking it', () => {
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'notes.md',
    total: 10, offset: 0, length: 10, text: 'a',
  }).state;
  const back = listDir(open, 'm1', '').state;
  expect(back.files?.file).toBeUndefined();
  expect(back.files?.entries).toHaveLength(2);
  expect(back.files?.loading).toBe(true);
});

test('an unanswered read reads Couldn’t open. Try again.', () => {
  const waiting = listDir(standing(), 'm1', 'src').state;
  const s = readUnanswered(waiting, { kind: 'read-unanswered', modelId: 'm1', path: 'src' });
  expect(s.state.files?.loading).toBe(false);
  expect(s.state.files?.error).toBe('Couldn’t open. Try again.');
});

test('an unanswered scrub stops the reader waiting too, not only the listing', () => {
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'big.log',
    total: 8192, offset: 0, length: 1024, text: 'page 0',
  }).state;
  const scrubbing = readFile(open, 'm1', 'big.log', 4096).state;
  const s = readUnanswered(scrubbing, { kind: 'read-unanswered', modelId: 'm1', path: 'big.log' });
  expect(s.state.files?.file?.loading).toBe(false);
  expect(s.state.files?.error).toBe('Couldn’t open. Try again.');
});

test('an answer this build cannot read is a different sentence from one that never came', () => {
  const s = filesError(standing());
  expect(s.state.files?.error).toBe('Couldn’t read that. Try again.');
  expect(s.state.files?.loading).toBe(false);
});

test('an answer for a session the explorer is not on is dropped, state and all', () => {
  const here = standing();
  const other = fileListing(here, { kind: 'file-listing', modelId: 'm2', path: 'src', entries: [] });
  // Preserve identity so the shell can skip deep comparison, as for `listing`.
  expect(other.state).toBe(here);
  expect(other.effects).toEqual([]);
  const closed = closeFiles(here).state;
  expect(fileWindow(closed, {
    kind: 'file-window', modelId: 'm1', path: 'a', total: 1, offset: 0, length: 1, text: 'x',
  }).state).toBe(closed);
});

test('closing the explorer drops the directory and leaves the conversation open', () => {
  const closed = closeFiles(standing()).state;
  expect(closed.files).toBeNull();
  expect(closed.openModel).toBe('m1');
});

test('leaving the session takes the explorer with it', () => {
  // Clearing explorer state prevents another session showing these files.
  expect(back(standing()).state.files).toBeNull();
  expect(openSession(standing(), 'm2').state.files).toBeNull();
  expect(openBrowser(standing()).state.files).toBeNull();
});

test('every ask clears the refusal the last one earned', () => {
  const refused = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: 'nope', entries: [], error: 'no',
  }).state;
  expect(listDir(refused, 'm1', 'src').state.files?.error).toBeUndefined();
  expect(openPath(refused, 'm1', 'src', 'screen1').state.files?.error).toBeUndefined();
  expect(readFile(refused, 'm1', 'notes.md', 0).state.files?.error).toBeUndefined();
});


function openedOn(modelId: string, path: string): NavigationState {
  const opened = openFiles({ ...initialNavigation, openModel: modelId }, modelId, '').state;
  return readFile(opened, modelId, path, 0).state;
}

/** The helper sets `total` beyond every test window so EOF cannot affect admission. */
const windowEvent = (
  over: Partial<FileWindowEvent> & { offset: number },
): FileWindowEvent => ({
  kind: 'file-window', modelId: 'm1', path: 'a.md',
  total: 1_000_000, length: 0, text: '', ...over,
});

const spanEndingAt = (hi: number): NavigationState =>
  fileWindow(openedOn('m1', 'a.md'), windowEvent({ offset: 0, length: hi, text: 'one' })).state;

test('admits a second window into the span rather than replacing the first', () => {
  let s = fileWindow(openedOn('m1', 'a.md'), windowEvent({ offset: 0, length: 9000, text: 'one' })).state;
  s = fileWindow(s, windowEvent({ offset: 9000, length: 9000, text: 'two' })).state;
  expect(s.files!.file!.windows.map((x) => x.offset)).toEqual([0, 9000]);
});

test('starts a new span when a different file is opened', () => {
  let s = fileWindow(openedOn('m1', 'a.md'), windowEvent({ offset: 0, length: 9000, text: 'one' })).state;
  s = fileWindow(s, windowEvent({ path: 'b.md', offset: 0, length: 10, text: 'other' })).state;
  expect(s.files!.file!.path).toBe('b.md');
  expect(s.files!.file!.windows).toHaveLength(1);
});

test('records a refusal against the edge that was asked for', () => {
  const s = fileWindow(spanEndingAt(9000), windowEvent({ offset: 9000, refused: 'not_text' })).state;
  expect(s.files!.file!.deadBottom).toBe(true);
});

// Keep the server's refusal reason as well as the dead-edge flag so the
// reader can explain why loading stopped.
test('carries the refused word for the edge it killed, rather than dropping it', () => {
  const s = fileWindow(spanEndingAt(9000), windowEvent({ offset: 9000, refused: 'not_text' })).state;
  expect(s.files!.file!.refusedBottom).toBe('not_text');
  expect(s.files!.file!.refusedTop).toBeUndefined();
  // An edge refusal must not discard the span already displayed.
  expect(s.files!.file!.windows.map((w) => w.offset)).toEqual([0]);
});

// A jump answer does not abut the existing span. Clear that span or `admit`
// rejects the answer and dragging the rail changes no displayed text.
test('empties the span when the rail jumps, so the answer has somewhere to land', () => {
  let s = fileWindow(openedOn('m1', 'big.js'), windowEvent({ offset: 0, length: 9000, text: 'top' })).state;
  s = readJump(s, { modelId: 'm1', path: 'big.js', offset: 300000 }).state;
  expect(s.files!.file!.windows).toHaveLength(0);
  s = fileWindow(s, windowEvent({ offset: 300000, length: 9000, text: 'far' })).state;
  expect(s.files!.file!.windows.map((x) => x.offset)).toEqual([300000]);
});

// Evict rendered text only when `readerIdle` reports scrolling has stopped.

function spanOf(count: number): NavigationState {
  let s = openedOn('m1', 'a.md');
  for (let i = 0; i < count; i += 1) {
    s = fileWindow(s, windowEvent({ offset: i * 9_000, length: 9_000, text: `w${i}` })).state;
  }
  return s;
}

const heightsFor = (s: NavigationState, px: number) =>
  s.files!.file!.windows.map((w) => ({ offset: w.offset, height: px }));

// Eviction must preserve the measured space as well as remove text, or the
// rest of the file would shift beneath the operator's resting finger.
test('coming to rest drops the far end of the span and leaves the room it held', () => {
  const held = spanOf(34);
  const s = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: heightsFor(held, 400),
  }).state;

  const windows = s.files!.file!.windows;
  expect(windows).toHaveLength(34);
  expect(windows.filter((w) => w.text === undefined).map((w) => w.offset)).toEqual([0, 9_000]);
  expect(windows[0]!.height).toBe(400);
  expect(windows[0]!.length).toBe(9_000);
});

// Only a laid-out screen can measure window height. Pass measurements with
// the idle event instead of mutating readonly windows from the view. Without
// measured height, a spacer cannot preserve the removed text's space.
test('a window nobody measured is not given a height that was guessed', () => {
  const held = spanOf(34);
  const s = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: [],
  }).state;
  expect(s.files!.file!.windows[0]!.text).toBeUndefined();
  expect(s.files!.file!.windows[0]!.height).toBeUndefined();
});

// A refill requests text for a spacer inside the span. Mark that spacer
// refused, not an edge, or `nextRefill` will keep requesting the same refused
// window on every pass. Marking the top edge dead would also prevent upward
// loading even though the server did not refuse that edge.
test('a refusal answering a refill marks the hole it refused, not an edge', () => {
  const held = spanOf(34);
  const evicted = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: heightsFor(held, 400),
  }).state;
  // Establish a visible spacer requiring refill before applying its refusal.
  expect(nextRefill(evicted.files!.file!, [0])).toBe(0);

  const s = fileWindow(evicted, windowEvent({ offset: 0, refused: 'not_text' })).state;
  expect(nextRefill(s.files!.file!, [0])).toBeNull();
  // A refusal inside the span must not disable loading at either edge.
  expect(s.files!.file!.deadTop).toBe(false);
  expect(s.files!.file!.deadBottom).toBe(false);
  // Keep the refused spacer's offset and measured height to preserve layout.
  expect(s.files!.file!.windows).toHaveLength(34);
  expect(s.files!.file!.windows[0]!.offset).toBe(0);
  expect(s.files!.file!.windows[0]!.height).toBe(400);
  // A refill refusal must preserve readable text instead of showing the
  // whole-file refusal view.
  expect(s.files!.file!.refused).toBeUndefined();
});

// Preserve state identity under the cap so the shell can skip a redraw.
test('a span under the cap comes back unchanged, by reference', () => {
  const held = spanOf(3);
  const t = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'top', heights: [],
  });
  expect(t.state).toBe(held);
});

// An idle timer can fire after navigation. Ignore its former file and
// session rather than evicting text in the newly opened reader.
test('stillness reported for a file the explorer has left changes nothing', () => {
  const held = spanOf(34);
  expect(readerIdle(held, {
    modelId: 'm1', path: 'somewhere-else.md', keepNear: 'top', heights: heightsFor(held, 400),
  }).state).toBe(held);
  expect(readerIdle(held, {
    modelId: 'm2', path: 'a.md', keepNear: 'top', heights: heightsFor(held, 400),
  }).state).toBe(held);
});


test('opening a preview asks for one, and says it is waiting rather than showing nothing', () => {
  const t = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 });
  expect(t.state.preview)
    .toEqual({ modelId: 'm1', path: 'paper.pdf', total: 58 * 1024, from: { kind: 'listing', folder: '' } });
  expect(t.effects).toEqual([{ kind: 'send-preview', modelId: 'm1', path: 'paper.pdf' }]);
  // Keep the folder listing to return from preview without another round trip.
  expect(t.state.files?.entries).toHaveLength(2);
});

// The tapped row includes size. Reject oversized files locally because the
// server has no preview-specific refusal frame: requesting anyway would
// wait for a ten-second timeout that cannot explain the size limit.
test('a file over the preview ceiling is refused here rather than asked for', () => {
  const t = openFile(standing(), 'm1', 'huge.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: PREVIEW_MAX_BYTES + 1 });
  expect(t.effects).toEqual([]);
  expect(t.state.preview?.refused).toBe('too_large');
  expect(t.state.preview?.total).toBe(PREVIEW_MAX_BYTES + 1);
  // Match the server's inclusive byte limit.
  expect(openFile(standing(), 'm1', 'big.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: PREVIEW_MAX_BYTES }).effects)
    .toEqual([{ kind: 'send-preview', modelId: 'm1', path: 'big.pdf' }]);
});

test('the answer says where the document is and what it turned out to be', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  const t = previewReady(asked, {
    kind: 'preview-ready', modelId: 'm1', token: 'abc', previewKind: 'pdf',
  });
  expect(t.state.preview?.token).toBe('abc');
  expect(t.state.preview?.kind).toBe('pdf');
  // Preview answers omit path and size. Preserve both from the tapped row.
  expect(t.state.preview?.path).toBe('paper.pdf');
  expect(t.state.preview?.total).toBe(58 * 1024);
  expect(t.effects).toEqual([]);
});

test('a file refused on its size sends nothing', () => {
  const refused = openFile(standing(), 'm1', 'huge.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: PREVIEW_MAX_BYTES + 1 });
  expect(refused.effects).toEqual([]);
  expect(refused.state.preview?.refused).toBe('too_large');
});

test('an answer that arrives after the deadline clears it', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  const late = previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm1', path: 'paper.pdf' }).state;
  const t = previewReady(late, { kind: 'preview-ready', modelId: 'm1', token: 't2', previewKind: 'pdf' });
  expect(t.state.preview?.unanswered).toBeUndefined();
  expect(t.state.preview?.token).toBe('t2');
});

// Server preview failures produce an unanswered event. Without applying it,
// the preview screen would remain pending indefinitely.
test('a preview nobody answered is said out loud rather than left waiting', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  const t = previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm1', path: 'paper.pdf' });
  expect(t.state.preview?.unanswered).toBe(true);
  expect(t.state.preview?.token).toBeUndefined();
});

test('an answer for a session the operator is no longer previewing is dropped', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  const other = previewReady(asked, {
    kind: 'preview-ready', modelId: 'm2', token: 'abc', previewKind: 'pdf',
  });
  expect(other.state).toBe(asked);
  expect(previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm2', path: 'paper.pdf' }).state)
    .toBe(asked);
  const closed = fileBack(asked).state;
  expect(previewReady(closed, {
    kind: 'preview-ready', modelId: 'm1', token: 'abc', previewKind: 'pdf',
  }).state).toBe(closed);
});

test('closing a preview returns to the folder it was opened from', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  const closed = fileBack(asked).state;
  expect(closed.preview).toBeNull();
  expect(closed.files?.entries).toHaveLength(2);
  expect(closed.openModel).toBe('m1');
});

// Clear preview on every exit so it cannot overlay the session list,
// another conversation or the folder picker after navigation.
test('leaving takes the preview with it, whichever way out is taken', () => {
  const asked = openFile(standing(), 'm1', 'paper.pdf', { kind: 'listing', folder: '' }, { screen: 'screen1', size: 58 * 1024 }).state;
  expect(closeFiles(asked).state.preview).toBeNull();
  expect(back(asked).state.preview).toBeNull();
  expect(openSession(asked, 'm2').state.preview).toBeNull();
  expect(openBrowser(asked).state.preview).toBeNull();
  expect(openFiles(asked, 'm1', '').state.preview).toBeNull();
});
