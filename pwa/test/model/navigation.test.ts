import { test, expect } from 'vitest';
import {
  initialNavigation, openSession, back, openBrowser, closeBrowser, listing, browseError,
  openSettings,
  openSpawnedPane, openSpawnedChild, showConversationPane, reconcileSpawnedNavigation,
  clearBrowseError, browseNotice, openFiles, closeFiles, listDir, readFile, openPath, openPathLink,
  fileListing, fileWindow, readUnanswered, filesError, readJump, readerIdle,
  openPreview, closePreview, previewReady, previewUnanswered,
  type ListingEvent, type FileWindowEvent,
} from '../../src/model/navigation.js';
import { directChildren } from '../../src/model/workspaces.js';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';
import { nextRefill } from '../../src/views/reader-span.js';
import type { NavigationState } from '../../src/model/types.js';

// This is the seam a lossy shim lived on undetected: app.ts's own listing
// handler used to turn a real `sessions` count into `entry.occupied ? 1 : 0`
// and always report `modified: 0`, and nothing here would have failed. These
// tests exercise the extracted function directly, so a shim like that once
// again fails a plain assertion instead of only showing up as a dead "in
// use" indicator on a real phone.

// A browser opened with nothing established yet — the state `listing` sees
// on the very first reply to a request `openBrowser` just sent.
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
  expect(listing(opened, e).state.browsing?.error).toBe('outside the root');
});

test('a refused listing keeps the trail it already had, rather than snapping to the path that was refused', () => {
  // A refusal frame never carries `root` — the server never resolved a
  // directory to describe one from — and it names what was asked for, not
  // where the browse actually is. Replacing state wholesale with that would
  // move the screen to a path that does not exist and forget the root it
  // needs to draw a trail through at all.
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
  expect(view?.error).toBe('no such directory');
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

// The tests above ported from `pwa/test/listing-view.test.ts` end here.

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

// The guard that stops a listing which arrives after the user has already
// closed the browser from reopening it — pinned directly, rather than only
// through the walkthrough, because a plain state transition is where this
// belongs.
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
  // Hands the same state back, so a caller can tell nothing changed.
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

/* ---------------------------------------------------------------------------
 * The file explorer, inside one conversation.
 * ------------------------------------------------------------------------- */

/** The explorer, opened at the session root and answered with one folder. */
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
  const opened = openPathLink(initialNavigation, 'm1', 'a/b/gone.md');
  expect(opened.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b/gone.md' }]);
  const refused = fileListing(opened.state, {
    kind: 'file-listing', modelId: 'm1', path: 'a/b/gone.md', entries: [], error: 'File is gone.',
  });
  expect(refused.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b' }]);
  const entries = [{ name: 'sibling.md', kind: 'file' as const, size: 4, modified: 0 }];
  const nearest = fileListing(refused.state, { kind: 'file-listing', modelId: 'm1', path: 'a/b', entries });
  expect(nearest.state.files).toMatchObject({ path: 'a/b', entries, error: 'File is gone.', loading: false });

  let walk = refused;
  for (const [missing, parent] of [['a/b', 'a'], ['a', '']]) {
    walk = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: missing!, entries: [], error: 'Folder is gone.' });
    expect(walk.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: parent }]);
  }
  const root = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: '', entries });
  expect(root.state.files).toMatchObject({ path: '', entries, error: 'File is gone.', loading: false });
  const rootRefused = fileListing(walk.state, { kind: 'file-listing', modelId: 'm1', path: '', entries: [], error: 'Root refused.' });
  expect(rootRefused.effects).toEqual([]);
  expect(rootRefused.state.files?.error).toBe('File is gone.');

  const binary = fileWindow(opened.state, { kind: 'file-window', modelId: 'm1', path: 'a/b/gone.md',
    total: 4, offset: 0, length: 0, text: '', refused: 'not_text' });
  expect(binary.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a/b' }]);
  expect(binary.state.files?.error).toBe('Not a text file.');
  const parentIsFile = fileWindow(refused.state, { kind: 'file-window', modelId: 'm1', path: 'a/b',
    total: 4, offset: 0, length: 4, text: 'file' });
  expect(parentIsFile.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'a' }]);
  expect(parentIsFile.state.files?.error).toBe('File is gone.');
  const read = fileWindow(opened.state, { kind: 'file-window', modelId: 'm1', path: 'a/b/gone.md',
    total: 4, offset: 0, length: 4, text: 'okay' });
  expect(read.state.files?.pathLink).toBeUndefined();
  expect(openPath(refused.state, 'm1', 'elsewhere').state.files?.pathLink).toBeUndefined();
  expect(listDir(refused.state, 'm1', '').state.files?.pathLink).toBeUndefined();
  expect(readFile(refused.state, 'm1', 'elsewhere', 0).state.files?.pathLink).toBeUndefined();
});

test('opening the explorer asks for the path it was given, and says it is waiting', () => {
  // The path is the caller's, because where the operator was last is in the
  // store and the model may not reach it. What this pins is that the value is
  // carried through rather than replaced by a root of its own choosing.
  const t = openFiles({ ...initialNavigation, openModel: 'm1' }, 'm1', 'src/daemon');
  expect(t.state.files).toEqual({ modelId: 'm1', path: 'src/daemon', entries: [], loading: true });
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: 'src/daemon' }]);
  // The conversation stays open underneath: closing the explorer is a return,
  // not a navigation, and the trace has to still be there when it happens.
  expect(t.state.openModel).toBe('m1');
});

test('a session with nowhere remembered opens at its own root', () => {
  const t = openFiles({ ...initialNavigation, openModel: 'm1' }, 'm1', '');
  expect(t.state.files?.path).toBe('');
  expect(t.effects).toEqual([{ kind: 'send-read', modelId: 'm1', path: '' }]);
});

test('a typed path is one ask with no offset — nothing here probes and nothing retries', () => {
  // The failing shape is two effects, or one carrying an offset: either makes
  // the app decide what the path names, which is a decision about somebody
  // else's filesystem that only the control plane can take.
  const t = openPath(standing(), 'm1', 'src/read.rs');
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
  // On the answer, never on the tap: a path that was refused is not a place
  // the operator was, and reopening onto one would greet them with the same
  // refusal and no way back.
  expect(s.effects).toEqual([{ kind: 'save-explorer-location', modelId: 'm1', path: 'src' }]);
});

test('a refused listing keeps the folder that was on screen and says why', () => {
  const s = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: '../../etc', entries: [],
    error: 'that path is outside this session',
  });
  expect(s.state.files?.path).toBe('');
  expect(s.state.files?.entries).toHaveLength(2);
  expect(s.state.files?.error).toBe('that path is outside this session');
  expect(s.state.files?.loading).toBe(false);
  // Nothing is written down for somewhere the explorer never got to.
  expect(s.effects).toEqual([]);
});

test('a window turns the screen into the reader without losing the folder under it', () => {
  const s = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'notes.md',
    total: 400, offset: 0, length: 120, text: 'hello', first_line: 1,
  });
  // The whole span, and nothing invented: one window where one window came
  // back, both edges still open, and the wire's own `first_line` carried
  // through on the window it describes rather than hoisted onto the file.
  expect(s.state.files?.file).toEqual({
    modelId: 'm1', path: 'notes.md', total: 400,
    windows: [{ offset: 0, length: 120, text: 'hello', first_line: 1 }],
    prefix: [], deadTop: false, deadBottom: false,
    refused: undefined, loading: false,
  });
  // Kept, so coming back out of the file does not re-fetch the folder.
  expect(s.state.files?.entries).toHaveLength(2);
  expect(s.effects).toEqual([{ kind: 'save-explorer-location', modelId: 'm1', path: 'notes.md' }]);
});

test('a file the server would not read still opens the reader, and is not written down', () => {
  // `not_text` is a fact about the file the operator tapped and the reader is
  // the screen that says it. What would be wrong is reopening onto it later.
  const s = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'icon.png',
    total: 24576, offset: 0, length: 0, text: '', refused: 'not_text',
  });
  expect(s.state.files?.file?.refused).toBe('not_text');
  expect(s.effects).toEqual([]);
});

test('another window of the open file keeps the span on screen while it is asked for', () => {
  // The rail must not jump to the top of a file it is halfway down, and the
  // reader keeps showing what it has: so the *file* is marked loading and the
  // span itself is left standing.
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'big.log',
    total: 8192, offset: 0, length: 1024, text: 'page 0',
  }).state;
  const scrubbing = readFile(open, 'm1', 'big.log', 4096).state;
  expect(scrubbing.files?.file?.windows).toEqual([{ offset: 0, length: 1024, text: 'page 0' }]);
  expect(scrubbing.files?.file?.loading).toBe(true);
  // The listing is not what waits: it is behind the reader with nothing in
  // flight for it, and a `loading` here would put a "Loading…" line under a
  // file the operator is reading.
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

test('a read nobody answered is said out loud rather than left as a spinner', () => {
  const waiting = listDir(standing(), 'm1', 'src').state;
  const s = readUnanswered(waiting, { kind: 'read-unanswered', modelId: 'm1', path: 'src' });
  expect(s.state.files?.loading).toBe(false);
  expect(s.state.files?.error).toContain('Nothing came back');
});

test('an unanswered scrub stops the reader waiting too, not only the listing', () => {
  const open = fileWindow(standing(), {
    kind: 'file-window', modelId: 'm1', path: 'big.log',
    total: 8192, offset: 0, length: 1024, text: 'page 0',
  }).state;
  const scrubbing = readFile(open, 'm1', 'big.log', 4096).state;
  const s = readUnanswered(scrubbing, { kind: 'read-unanswered', modelId: 'm1', path: 'big.log' });
  expect(s.state.files?.file?.loading).toBe(false);
  expect(s.state.files?.error).toContain('Nothing came back');
});

test('an answer this build cannot read is a different sentence from one that never came', () => {
  const s = filesError(standing());
  expect(s.state.files?.error).toBe('That answer could not be read.');
  expect(s.state.files?.loading).toBe(false);
});

test('an answer for a session the explorer is not on is dropped, state and all', () => {
  const here = standing();
  const other = fileListing(here, { kind: 'file-listing', modelId: 'm2', path: 'src', entries: [] });
  // By reference, so the shell can tell nothing changed without a deep
  // comparison — the same contract `listing` holds to.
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
  // Otherwise a session opened next would show the last one's files over it.
  expect(back(standing()).state.files).toBeNull();
  expect(openSession(standing(), 'm2').state.files).toBeNull();
  expect(openBrowser(standing()).state.files).toBeNull();
});

test('every ask clears the refusal the last one earned', () => {
  const refused = fileListing(standing(), {
    kind: 'file-listing', modelId: 'm1', path: 'nope', entries: [], error: 'no',
  }).state;
  expect(listDir(refused, 'm1', 'src').state.files?.error).toBeUndefined();
  expect(openPath(refused, 'm1', 'src').state.files?.error).toBeUndefined();
  expect(readFile(refused, 'm1', 'notes.md', 0).state.files?.error).toBeUndefined();
});

/* ---------------------------------------------------------------------------
 * The reader holds a span of the file, not one window.
 * ------------------------------------------------------------------------- */

/** The explorer with a read of `path` in flight and nothing yet on screen —
 *  what `fileWindow` sees when the first answer to a tap arrives. */
function openedOn(modelId: string, path: string): NavigationState {
  const opened = openFiles({ ...initialNavigation, openModel: modelId }, modelId, '').state;
  return readFile(opened, modelId, path, 0).state;
}

/** One `file_window` answer. `total` is large enough that no window in these
 *  tests reaches the end of the file, so nothing here passes or fails on a
 *  file that happens to have run out. */
const windowEvent = (
  over: Partial<FileWindowEvent> & { offset: number },
): FileWindowEvent => ({
  kind: 'file-window', modelId: 'm1', path: 'a.md',
  total: 1_000_000, length: 0, text: '', ...over,
});

/** A reader holding one window that ends at `hi`. */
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

// The defect this closes: an edge refusal used to record only that the edge
// was dead, dropping the server's own word for why — which is what the
// reader needs in order to say anything about it at all.
test('carries the refused word for the edge it killed, rather than dropping it', () => {
  const s = fileWindow(spanEndingAt(9000), windowEvent({ offset: 9000, refused: 'not_text' })).state;
  expect(s.files!.file!.refusedBottom).toBe('not_text');
  expect(s.files!.file!.refusedTop).toBeUndefined();
  // The text already held stays exactly where it was — a refusal at the edge
  // of a span must not throw the span away.
  expect(s.files!.file!.windows.map((w) => w.offset)).toEqual([0]);
});

// Without this the answer to a jump does not abut the span, `admit` discards
// it, and dragging the rail moves nothing.
test('empties the span when the rail jumps, so the answer has somewhere to land', () => {
  let s = fileWindow(openedOn('m1', 'big.js'), windowEvent({ offset: 0, length: 9000, text: 'top' })).state;
  s = readJump(s, { modelId: 'm1', path: 'big.js', offset: 300000 }).state;
  expect(s.files!.file!.windows).toHaveLength(0);
  s = fileWindow(s, windowEvent({ offset: 300000, length: 9000, text: 'far' })).state;
  expect(s.files!.file!.windows.map((x) => x.offset)).toEqual([300000]);
});

/* ---------------------------------------------------------------------------
 * Coming to rest: the only thing that takes text away.
 * ------------------------------------------------------------------------- */

/** A reader holding `count` windows of 9 000 bytes, joined end to end. */
function spanOf(count: number): NavigationState {
  let s = openedOn('m1', 'a.md');
  for (let i = 0; i < count; i += 1) {
    s = fileWindow(s, windowEvent({ offset: i * 9_000, length: 9_000, text: `w${i}` })).state;
  }
  return s;
}

const heightsFor = (s: NavigationState, px: number) =>
  s.files!.file!.windows.map((w) => ({ offset: w.offset, height: px }));

// The two halves of eviction, and the second is the one that matters on a
// phone: text goes, and the room it took stays. A window that lost its place as
// well as its words would move the rest of the file under a resting thumb.
test('coming to rest drops the far end of the span and leaves the room it held', () => {
  const held = spanOf(34);
  const s = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: heightsFor(held, 400),
  }).state;

  const windows = s.files!.file!.windows;
  expect(windows).toHaveLength(34);
  // Kept near the bottom, so the two furthest from it are the two at the top.
  expect(windows.filter((w) => w.text === undefined).map((w) => w.offset)).toEqual([0, 9_000]);
  expect(windows[0]!.height).toBe(400);
  expect(windows[0]!.length).toBe(9_000);
});

// The measurement is a fact only a laid-out screen has, and it arrives with the
// ask rather than being written onto the span by the view — every field of a
// window is readonly for that reason. A spacer left without one holds no room
// at all, which is the defect eviction exists to avoid.
test('a window nobody measured is not given a height that was guessed', () => {
  const held = spanOf(34);
  const s = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: [],
  }).state;
  expect(s.files!.file!.windows[0]!.text).toBeUndefined();
  expect(s.files!.file!.windows[0]!.height).toBeUndefined();
});

// A refusal answering a *refill* names an offset **inside** the span, not one
// beyond an edge: the reader asked for a spacer's text back. Recorded against
// an edge — which is what an offset below `spanHi` used to mean here — the hole
// it actually refused is never marked, `nextRefill` hands the same offset back
// on every gesture that passes it, and the loader re-asks a window the server
// has already said it will not serve. The edge, meanwhile, is killed for a
// request nobody made against it.
test('a refusal answering a refill marks the hole it refused, not an edge', () => {
  const held = spanOf(34);
  const evicted = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'bottom', heights: heightsFor(held, 400),
  }).state;
  // The precondition the defect needs: a spacer on screen, and the loader
  // asking for it.
  expect(nextRefill(evicted.files!.file!, [0])).toBe(0);

  const s = fileWindow(evicted, windowEvent({ offset: 0, refused: 'not_text' })).state;
  expect(nextRefill(s.files!.file!, [0])).toBeNull();
  // Neither edge was what the server turned down, so neither is blamed for it:
  // a span whose top was killed by a mid-span refusal can never load upward
  // again.
  expect(s.files!.file!.deadTop).toBe(false);
  expect(s.files!.file!.deadBottom).toBe(false);
  // The spacer keeps its place and the room it held; only its text is still
  // missing, and now permanently.
  expect(s.files!.file!.windows).toHaveLength(34);
  expect(s.files!.file!.windows[0]!.offset).toBe(0);
  expect(s.files!.file!.windows[0]!.height).toBe(400);
  // And the screen still shows the text it was showing: a refusal with a span
  // held is not the reader's refusal screen.
  expect(s.files!.file!.refused).toBeUndefined();
});

// A reader under the cap reports its stillness like any other, and nothing
// should come of it — handed back by reference, so the app can tell that the
// screen does not need drawing again.
test('a span under the cap comes back unchanged, by reference', () => {
  const held = spanOf(3);
  const t = readerIdle(held, {
    modelId: 'm1', path: 'a.md', keepNear: 'top', heights: [],
  });
  expect(t.state).toBe(held);
});

// The timer was armed on a screen the operator may already have left. Nothing
// about a file that is no longer open is this transition's to act on.
test('stillness reported for a file the explorer has left changes nothing', () => {
  const held = spanOf(34);
  expect(readerIdle(held, {
    modelId: 'm1', path: 'somewhere-else.md', keepNear: 'top', heights: heightsFor(held, 400),
  }).state).toBe(held);
  expect(readerIdle(held, {
    modelId: 'm2', path: 'a.md', keepNear: 'top', heights: heightsFor(held, 400),
  }).state).toBe(held);
});

/* ---------------------------------------------------------------------------
 * The preview: one file shown as the document it is, over the explorer.
 * ------------------------------------------------------------------------- */

test('opening a preview asks for one, and says it is waiting rather than showing nothing', () => {
  const t = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024);
  expect(t.state.preview)
    .toEqual({ modelId: 'm1', path: 'paper.pdf', total: 58 * 1024 });
  expect(t.effects).toEqual([{ kind: 'send-preview', modelId: 'm1', path: 'paper.pdf' }]);
  // The listing stays underneath: back out of a preview is a return to the
  // folder, and re-fetching it would be a round trip for something already
  // held.
  expect(t.state.files?.entries).toHaveLength(2);
});

// The device knows the size — it tapped a row that carried one — and the
// server's answer to a file over its ceiling is silence, because there is no
// refusal shape on this wire. Asking anyway spends a round trip to reach a
// ten-second timeout whose sentence cannot name the size.
test('a file over the preview ceiling is refused here rather than asked for', () => {
  const t = openPreview(standing(), 'm1', 'huge.pdf', PREVIEW_MAX_BYTES + 1);
  expect(t.effects).toEqual([]);
  expect(t.state.preview?.refused).toBe('too_large');
  expect(t.state.preview?.total).toBe(PREVIEW_MAX_BYTES + 1);
  // The ceiling is the server's, to the byte: a file exactly at it is served.
  expect(openPreview(standing(), 'm1', 'big.pdf', PREVIEW_MAX_BYTES).effects)
    .toEqual([{ kind: 'send-preview', modelId: 'm1', path: 'big.pdf' }]);
});

test('the answer says where the document is and what it turned out to be', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  const t = previewReady(asked, {
    kind: 'preview-ready', modelId: 'm1', token: 'abc', previewKind: 'pdf',
  });
  expect(t.state.preview?.token).toBe('abc');
  expect(t.state.preview?.kind).toBe('pdf');
  // The path and the size are this end's, from the row that was tapped: the
  // answer carries neither.
  expect(t.state.preview?.path).toBe('paper.pdf');
  expect(t.state.preview?.total).toBe(58 * 1024);
  expect(t.effects).toEqual([]);
});

// A refusal outlives nothing and asks nothing: a file refused on its size was
// never sent for, and the state carries no way to ask again.
test('a file refused on its size sends nothing', () => {
  const refused = openPreview(standing(), 'm1', 'huge.pdf', PREVIEW_MAX_BYTES + 1);
  expect(refused.effects).toEqual([]);
  expect(refused.state.preview?.refused).toBe('too_large');
});

// An answer after the deadline spoke is still an answer: the document
// replaces the sentence.
test('an answer that arrives after the deadline clears it', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  const late = previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm1', path: 'paper.pdf' }).state;
  const t = previewReady(late, { kind: 'preview-ready', modelId: 'm1', token: 't2', previewKind: 'pdf' });
  expect(t.state.preview?.unanswered).toBeUndefined();
  expect(t.state.preview?.token).toBe('t2');
});

// The whole of what four separate server-side failures produce. A screen that
// never grows an arm for it is a screen that waits forever.
test('a preview nobody answered is said out loud rather than left waiting', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  const t = previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm1', path: 'paper.pdf' });
  expect(t.state.preview?.unanswered).toBe(true);
  expect(t.state.preview?.token).toBeUndefined();
});

test('an answer for a session the operator is no longer previewing is dropped', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  const other = previewReady(asked, {
    kind: 'preview-ready', modelId: 'm2', token: 'abc', previewKind: 'pdf',
  });
  expect(other.state).toBe(asked);
  expect(previewUnanswered(asked, { kind: 'preview-unanswered', modelId: 'm2', path: 'paper.pdf' }).state)
    .toBe(asked);
  // And one that arrives after the screen was closed cannot reopen it.
  const closed = closePreview(asked).state;
  expect(previewReady(closed, {
    kind: 'preview-ready', modelId: 'm1', token: 'abc', previewKind: 'pdf',
  }).state).toBe(closed);
});

test('closing a preview returns to the folder it was opened from', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  const closed = closePreview(asked).state;
  expect(closed.preview).toBeNull();
  expect(closed.files?.entries).toHaveLength(2);
  expect(closed.openModel).toBe('m1');
});

// Every way out of the explorer takes the preview with it. A preview left
// standing is a screen drawn over whatever the operator went to next — the
// session list, another conversation, the folder picker.
test('leaving takes the preview with it, whichever way out is taken', () => {
  const asked = openPreview(standing(), 'm1', 'paper.pdf', 58 * 1024).state;
  expect(closeFiles(asked).state.preview).toBeNull();
  expect(back(asked).state.preview).toBeNull();
  expect(openSession(asked, 'm2').state.preview).toBeNull();
  expect(openBrowser(asked).state.preview).toBeNull();
  expect(openFiles(asked, 'm1', '').state.preview).toBeNull();
});
