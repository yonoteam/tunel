import type { ConnEvent } from '../connection/conn.js';
import type { BackOutcome } from '../diagnostics/schema.js';
import type { BrowseView } from '../views/types.js';
// Share the reader's pure window arithmetic so model state and rendered
// spans follow identical rules. The module has no DOM dependency despite
// residing beside the view, which uses it on every scroll.
import {
  admit, emptySpan, evict, markRefill, markRefused, spanHi, type Span, type WindowHeight,
} from '../views/reader-span.js';
// Check the server's mirrored preview limit before sending: the tapped row
// already supplies the file size.
import { PREVIEW_MAX_BYTES } from '../views/reader-limits.js';
import type {
  AppScreenState, Draft, EditorDoc, Effect, FileSpanState, FilesState, LeaveTarget, NavigationState, OpenedFrom,
  Origin, PdfAsk, PreviewState, Transition,
} from './types.js';
import { fileView } from './file-view.js';
import type { PreparedSave } from './editor-save.js';
import { EDIT_MAX_BYTES } from './editor-limits.js';
import {
  TOO_LARGE_TO_EDIT_SHA256, draftFitsWhole, draftKey, emptyDoc, partialFit, pdfSiblingOf,
  texPdfSibling, utf8Bytes,
} from './editor-doc.js';
import type { ActivityRow } from './types.js';
import { conversationChannel, directChildren, unidentifiedOwnerOf } from './workspaces.js';
import { readRefusalSentence } from './refusals.js';
import { browseError as browseWords, listingError } from './server-words.js';

/** The model reuses connection event types to prevent model and transport shape drift. */
export type ListingEvent = Extract<ConnEvent, { kind: 'listing' }>;
export type FileListingEvent = Extract<ConnEvent, { kind: 'file-listing' }>;
export type FileWindowEvent = Extract<ConnEvent, { kind: 'file-window' }>;

/** The path a window's read asked for. Through a symbolic link the server
 * names the window by the file the link resolves to, while the editor and a
 * typed path know it by the name the operator opened. */
export function askedPath(e: FileWindowEvent): string {
  return e.requestedPath ?? e.path;
}
export type ReadUnansweredEvent = Extract<ConnEvent, { kind: 'read-unanswered' }>;
export type ReadReleasedEvent = Extract<ConnEvent, { kind: 'read-queue-released' }>;

/** The view requests windows by byte offset. These are local events, not
 * `ConnEvent` payloads. Omit `kind`: dispatch selects `readWindow` or
 * `readJump`, and a second discriminator could contradict that selection. */
export interface ReadWindowAsk {
  readonly modelId: string;
  readonly path: string;
  readonly offset: number;
}

export const initialNavigation: NavigationState =
  {
    openModel: null,
    conversationPane: 'conversation', spawnedStack: [],
    browsing: null, files: null, found: null, preview: null,
    compactFor: null, modelPickerFor: null, settings: false,
    rendered: false, fileStack: [], lastFile: {}, drafts: {},
  };

/** Drop the open file and its stack. Screens that replace everything use
 * this. Drafts and the last file stay: they outlive the screen. */
function withoutEditor(s: NavigationState): NavigationState {
  if (s.editor === undefined && !s.rendered && s.fileStack.length === 0) return s;
  const { editor: ed, ...rest } = s;
  // A save in flight or a conflict holds text the operator typed. Its
  // answer will find no open file, so keep the text as a failed save's.
  const held = ed?.saving ? { save: ed.saving.save, base: ed.saving.base }
    : ed?.conflict ? { save: ed.conflict.save, base: ed.conflict.base } : null;
  const drafts = held && ed
    ? {
      ...s.drafts,
      [draftKey(ed.modelId, ed.path)]: {
        kind: 'whole' as const, text: held.save.text, baseSha256: held.base, textSha256: held.save.textSha256,
      },
    }
    : s.drafts;
  // A window still on its way would otherwise land in the explorer's
  // reader. Drop it, as a closed Source's read is dropped.
  const reading = ed !== undefined
    && ((!ed.complete && ed.stuck === undefined) || ed.conflict?.comparing !== undefined);
  return {
    ...rest, rendered: false, fileStack: [], drafts,
    ...(reading ? { orphanRead: { modelId: ed.modelId, path: ed.path } } : {}),
  };
}

function closedEditor(s: NavigationState): NavigationState {
  return { ...withoutEditor(s), fileStack: s.fileStack };
}

/** The transition clears `browsing` because `app.ts` renders the browser ahead of sessions.
 * Subscribe `from-zero` to include frames emitted before subscription and
 * the history of stopped sessions, which a live-only subscription would omit. */
export function openSession(s: NavigationState, id: string): Transition<NavigationState> {
  return {
    state: {
      ...withoutEditor(s), openModel: id,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: null, files: null, found: null, preview: null,
      compactFor: null, modelPickerFor: null, settings: false,
    },
    effects: [{ kind: 'subscribe', channel: `trace/${id}`, mode: 'from-zero' }],
  };
}

/** Back within the conversation tree, or from it to the session list. */
export function back(s: NavigationState): Transition<NavigationState> {
  // Closing a found conversation restores its owner's Spawned pane.
  if (s.found !== null) return { state: { ...s, found: null }, effects: [] };
  if (s.openModel !== null && s.conversationPane === 'spawned') {
    return { state: { ...s, conversationPane: 'conversation' }, effects: [] };
  }
  if (s.openModel !== null && s.spawnedStack.length > 0) {
    const parentId = s.spawnedStack[s.spawnedStack.length - 1]!;
    return {
      state: {
        ...s, openModel: parentId, conversationPane: 'spawned',
        spawnedStack: s.spawnedStack.slice(0, -1),
        files: null, found: null, preview: null, compactFor: null, modelPickerFor: null,
      },
      effects: [{ kind: 'subscribe', channel: `native-unattributed/${parentId}`, mode: 'from-zero' }],
    };
  }
  return { state: closeConversation(s), effects: [] };
}

/** Close the whole conversation tree regardless of its foremost pane. */
export function closeConversation(s: NavigationState): NavigationState {
  return {
    ...s, openModel: null,
    conversationPane: 'conversation', spawnedStack: [],
    files: null, found: null, preview: null,
    compactFor: null, modelPickerFor: null, settings: false,
  };
}

/** Removal replaces every route over the conversation. Keep unsaved text
 * locally: this resident can no longer accept a save. */
export function closeRemovedConversation(s: NavigationState, edited?: EditedReport): Transition<NavigationState> {
  const ed = s.editor;
  let kept = s;
  if (ed && !ed.saving && !ed.conflict && edited?.dirty) {
    const base = ed.writeBase ?? ed.baseSha256;
    const draft: Draft = !ed.complete || ed.stuck !== undefined || base === undefined
      ? { kind: 'partial', text: edited.text, loadedText: ed.loaded }
      : { kind: 'whole', text: edited.text, baseSha256: base, textSha256: edited.save?.textSha256 ?? '' };
    kept = withDrafts(s, draftKey(ed.modelId, ed.path), draft);
  }
  const app = kept.app;
  const { app: _app, ...closed } = withoutEditor(app ? orphaning(kept, app) : kept);
  return {
    state: closeConversation({ ...closed, browsing: null }),
    effects: app ? [{ kind: 'send-close-app', modelId: app.modelId, path: app.path, screen: app.screen }] : [],
  };
}

/** Subscribe to the owner's durable unidentified-native channel separately
 * from conversation traces. Its records never enter the parent conversation. */
export function openSpawnedPane(s: NavigationState, ownerId: string): Transition<NavigationState> {
  if (s.openModel !== ownerId) return { state: s, effects: [] };
  return {
    state: {
      ...s, conversationPane: 'spawned', files: null, found: null, preview: null,
      compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'subscribe', channel: `native-unattributed/${ownerId}`, mode: 'from-zero' }],
  };
}

/** Subscribe only to the selected child's channel. Record ancestry so
 * Conversation Back restores its parent's Spawned pane. */
export function openSpawnedChild(
  s: NavigationState, parentId: string, childId: string,
): Transition<NavigationState> {
  // Both the Spawned pane and spawn-outcome links in the parent's
  // conversation open children. Back returns to the Spawned pane in either case.
  if (s.openModel !== parentId) return { state: s, effects: [] };
  return {
    state: {
      ...s, openModel: childId, conversationPane: 'conversation',
      spawnedStack: [...s.spawnedStack, parentId],
      files: null, found: null, preview: null, compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'subscribe', channel: conversationChannel(childId), mode: 'from-zero' }],
  };
}

/** Found Claude Code conversations are read-only and use their own paging
 * requests, not trace-channel subscriptions. */
export function openFound(
  s: NavigationState, ownerId: string, foundId: string,
): Transition<NavigationState> {
  if (s.openModel !== ownerId) return { state: s, effects: [] };
  return {
    state: {
      ...s, found: { ownerId, foundId }, files: null, preview: null,
      compactFor: null, modelPickerFor: null,
    },
    effects: [],
  };
}

/** The transition preserves ancestry and the root workspace breadcrumb when changing panes. */
export function showConversationPane(s: NavigationState, ownerId: string): Transition<NavigationState> {
  if (s.openModel !== ownerId || s.conversationPane === 'conversation') return { state: s, effects: [] };
  return { state: { ...s, conversationPane: 'conversation' }, effects: [] };
}

/** The reconciliation retains only parent links supported by the activity map. Return unchanged
 * state by identity to avoid rebuilding the session shell. Unidentified-owner
 * ids come from owner-scoped projections, never labels or a global id map. */
export function reconcileSpawnedNavigation(
  s: NavigationState,
  rows: readonly ActivityRow[],
  fallbackOwnerIds: ReadonlySet<string>,
): NavigationState {
  if (s.openModel === null) return s;
  const byId = new Map(rows.map((row) => [row.id, row]));
  // Unidentified conversations have no activity row. Validate their named
  // owner instead.
  const unidentified = unidentifiedOwnerOf(s.openModel);
  if (unidentified !== undefined) {
    const parent = s.spawnedStack[s.spawnedStack.length - 1];
    if (parent === unidentified && byId.has(unidentified)) return s;
    return s.spawnedStack.length === 0 ? s : { ...s, spawnedStack: [] };
  }
  if (!byId.has(s.openModel)) {
    // Keep an open conversation readable after its row disappears. Remove
    // only ancestry and pane state no longer supported by the activity map.
    if (s.spawnedStack.length === 0 && s.conversationPane === 'conversation') return s;
    return { ...s, conversationPane: 'conversation', spawnedStack: [] };
  }
  const selectedOwner = byId.get(s.openModel)!;
  const corroboratedIndependent = selectedOwner.execution_kind === 'independent'
    && selectedOwner.execution_owner_id === selectedOwner.id
    && selectedOwner.authority_owner_id === selectedOwner.id;

  const ancestry: string[] = [];
  let expectedChild = s.openModel;
  for (let i = s.spawnedStack.length - 1; i >= 0; i -= 1) {
    const parentId = s.spawnedStack[i]!;
    const child = byId.get(expectedChild);
    if (!child || child.parent_id !== parentId || !byId.has(parentId)) break;
    ancestry.unshift(parentId);
    expectedChild = parentId;
  }
  const stack = ancestry;
  const pane = s.conversationPane === 'spawned'
    && directChildren(rows, s.openModel).length === 0
    && (selectedOwner.finished_children ?? 0) === 0
    && !fallbackOwnerIds.has(s.openModel) && !corroboratedIndependent
    ? 'conversation' : s.conversationPane;
  if (stack.length === s.spawnedStack.length && pane === s.conversationPane) return s;
  return { ...s, spawnedStack: stack, conversationPane: pane };
}

export function openBrowser(s: NavigationState): Transition<NavigationState> {
  return {
    state: {
      ...withoutEditor(s), openModel: null,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: { path: '', parent: null, entries: [] }, files: null, found: null, preview: null, settings: false,
      compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'send-browse', path: '' }],
  };
}

export function closeBrowser(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, browsing: null }, effects: [] };
}

/** The transition copies server `sessions` counts, `modified` times, `root`,
 * and `here_sessions` unchanged. Independence from DOM and connection access
 * lets unit tests detect substituted 0-or-1 counts before view-level forwarding.
 * Late listings cannot reopen a closed browser. Clear launch notices on
 * every listing because they refer to the previous launch attempt.
 * On refusal, the echoed request path has no resolved directory or root.
 * Retain the established listing and annotate its error instead of navigating
 * to that path. The open-browser guard guarantees a prior view exists. */
export function listing(s: NavigationState, e: ListingEvent): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  const prev: BrowseView = s.browsing;
  if (e.error !== undefined) {
    const { line, detail } = browseWords(e.reason, e.error);
    return { state: { ...s, browsing: { ...prev, error: line, errorDetail: detail, notice: undefined, noticeDetail: undefined } }, effects: [] };
  }
  return {
    state: {
      ...s,
      browsing: {
        path: e.path,
        parent: e.parent,
        entries: e.entries,
        root: e.root,
        here_sessions: e.here_sessions,
        error: e.error,
        notice: undefined,
        noticeDetail: undefined,
      },
    },
    effects: [],
  };
}

/** Annotate the open browse view without replacing its established listing.
 * The shell need not reconstruct `BrowseView` to report a launch outcome. */
export function browseNotice(
  s: NavigationState, notice: string, noticeDetail?: string, noticeTone?: 'progress' | 'refusal',
): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return { state: { ...s, browsing: { ...s.browsing, notice, noticeDetail, noticeTone } }, effects: [] };
}

/** The transition clears the previous launch error before another attempt so it cannot
 * appear to answer the new request. Preserve the established listing. */
export function clearBrowseError(s: NavigationState): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return { state: { ...s, browsing: { ...s.browsing, error: undefined, errorDetail: undefined } }, effects: [] };
}

/** Attribute only listing errors to the open directory. Other transport
 * errors remain on the list, without an implied directory association. */
export function browseError(s: NavigationState): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return {
    state: { ...s, browsing: { ...s.browsing, error: 'This folder could not be read.', errorDetail: undefined, notice: undefined, noticeDetail: undefined } },
    effects: [],
  };
}

/* The explorer sends taps and typed paths through `send-read`. The control
 * plane resolves the path and returns a directory or file. Keep `file` until
 * the answer selects a screen rather than guessing a typed path's kind.
 * Clear errors on new requests and replace them on answers so visible
 * refusals always refer to the latest request. */

/** Distinguish a deadline without a response from an explicit read refusal. */
const NO_ANSWER = 'Couldn’t open. Try again.';

const UNREADABLE_ANSWER = 'Couldn’t read that. Try again.';

/** The caller supplies the persisted path because the pure model cannot
 * access storage. Use `''` for the session root when no path was saved.
 * Set `loading` explicitly to distinguish a pending read from an empty folder. */
export function openFiles(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  return {
    state: { ...withoutOrphan(s), files: { modelId, path, entries: [], loading: true }, preview: null },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

function pathLinkRefused(s: NavigationState, path: string, error: string, errorDetail?: string): Transition<NavigationState> | null {
  const files = s.files;
  if (!files?.pathLink || files.pathLink.path !== path) return null;
  const original = files.pathLink.error ?? error;
  const originalDetail = files.pathLink.error !== undefined ? files.pathLink.errorDetail : errorDetail;
  if (path === '') {
    return { state: { ...s, files: { ...files, pathLink: undefined, error: original, errorDetail: originalDetail, loading: false } }, effects: [] };
  }
  const parent = path.slice(0, Math.max(0, path.lastIndexOf('/')));
  return {
    state: { ...s, files: { ...files, error: original, errorDetail: originalDetail, loading: true,
      pathLink: { path: parent, error: original, errorDetail: originalDetail } } },
    effects: [{ kind: 'send-read', modelId: files.modelId, path: parent }],
  };
}

/** Discard the listing on close. Reopening reads the persisted location
 * afresh instead of displaying stale filesystem contents. */
export function closeFiles(s: NavigationState): Transition<NavigationState> {
  return { state: { ...withoutEditor(s), files: null, found: null, preview: null }, effects: [] };
}

/** The transition leaves the reader immediately while retaining the previous folder until
 * the new listing arrives. Clearing it would blank navigation and remove
 * the prior directory needed to display a refusal in context. */
export function listDir(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  const ret = s.files.readerReturn;
  const shown = s.files.file;
  // The reader's Back names the file's folder. For a file the editor would
  // not take, Back goes where the file was opened from instead.
  if (ret && shown && s.files.modelId === modelId && path === parentOf(shown.path)) return readerBack(s, ret);
  const { file: _leaving, pathLink: _link, readerReturn: _r, typed: _t, ...rest } = s.files;
  return {
    state: { ...withoutOrphan(s), files: { ...rest, loading: true, error: undefined, errorDetail: undefined } },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

/** Shared explorer and app Source fields let both readers use the same
 * transitions and window rules. */
interface ReaderHost {
  readonly file?: FileSpanState;
  readonly loading?: boolean;
  readonly error?: string;
  readonly errorDetail?: string;
}

/** Route app-file events to Source only while it is open. After Source
 * closes, discard its events instead of converting the listing beneath
 * the app into a file reader. Route other events to their session's explorer. */
function readerRoute(s: NavigationState, modelId: string, path: string): 'source' | 'files' | null {
  const a = s.app;
  if (a && a.modelId === modelId && a.path === path) return a.source ? 'source' : null;
  if (isOrphan(s, modelId, path)) return null;
  return mine(s, modelId) ? 'files' : null;
}

function isOrphan(s: NavigationState, modelId: string, path: string): boolean {
  const o = s.orphanRead;
  return o !== undefined && o.modelId === modelId && o.path === path;
}

/** The function clears orphan tracking only when a new read supersedes it. `Conn.sendRead`
 * holds one active read and drops superseded answers, deadlines, and queued
 * follow-ups. Do not clear on an answer: reopening Source can queue another
 * read for the same file, released by that first answer. Clearing then would
 * route the follow-up's release, window, or deadline into the listing. */
function withoutOrphan(s: NavigationState): NavigationState {
  if (s.orphanRead === undefined) return s;
  const { orphanRead: _o, ...rest } = s;
  return rest;
}

function inReader(
  s: NavigationState, route: 'source' | 'files', f: <T extends ReaderHost>(host: T) => T,
): NavigationState {
  if (route === 'source') return { ...s, app: { ...s.app!, source: f(s.app!.source!) } };
  return { ...s, files: f(s.files!) };
}

/** The function marks the existing file loading without resetting its span or scroll rail.
 * Reads for another path mark the listing loading and keep it displayed until
 * the answer identifies a directory or file. */
function arming<T extends ReaderHost>(host: T, path: string): T {
  const here = host.file;
  return here && here.path === path
    ? { ...host, file: { ...here, loading: true }, error: undefined, errorDetail: undefined }
    : { ...host, loading: true, error: undefined, errorDetail: undefined };
}

/** The transition preserves the displayed span until `fileWindow` interprets the answer. */
export function readFile(
  s: NavigationState, modelId: string, path: string, offset: number,
): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  return {
    state: { ...withoutOrphan(s), files: arming({ ...s.files, pathLink: undefined, readerReturn: undefined }, path) },
    effects: [{ kind: 'send-read', modelId, path, offset }],
  };
}

/** Request offsets computed by `nextRequest` in `views/reader-span.ts`.
 * Continuation windows must abut the span or refill a spacer for `admit` to
 * accept them. Use `readJump` for arbitrary offsets or the reader will not move. */
export function readWindow(s: NavigationState, e: ReadWindowAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  return {
    state: inReader(route === 'files' ? withoutOrphan(s) : s, route, (host) => arming(host, e.path)),
    effects: [{ kind: 'send-read-window', modelId: e.modelId, path: e.path, offset: e.offset }],
  };
}

/** The transition clears the span before sending a scrubber jump. Otherwise `admit` rejects
 * a distant, noncontiguous window and leaves old text under the new rail
 * position. Retain `path` and `total` so the reader stays open while loading. */
export function readJump(s: NavigationState, e: ReadWindowAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  const cleared = <T extends ReaderHost>(host: T): T => {
    const here = host.file;
    return here
      ? {
        ...host,
        file: {
          ...here, windows: [], prefix: [],
          deadTop: false, deadBottom: false, refusedTop: undefined, refusedBottom: undefined,
        },
      }
      : host;
  };
  return {
    state: inReader(route === 'files' ? withoutOrphan(s) : s, route, (host) => arming(cleared(host), e.path)),
    effects: [{ kind: 'send-read-window', modelId: e.modelId, path: e.path, offset: e.offset }],
  };
}

/** A queued read has been sent by the connection. Its predecessor's answer
 * cleared `loading`, so restore loading here without sending another frame.
 * Queue release has no send effect that would otherwise update that flag. */
export function readReleased(s: NavigationState, e: ReadReleasedEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => arming(host, e.path)), effects: [] };
}

/** After scrolling stops, the view reports its nearest span edge and measured
 * window heights. Pass measurements through events rather than mutating
 * readonly windows from the view. Only laid-out DOM can supply these heights. */
export interface ReaderIdleAsk {
  readonly modelId: string;
  readonly path: string;
  readonly keepNear: 'top' | 'bottom';
  readonly heights: readonly WindowHeight[];
}

/** Evict distant text only after scrolling stops, retaining measured spacer
 * heights. Never evict on answer arrival: removing a window requires a
 * `scrollTop` correction, which interrupts iOS momentum scrolling. Mid-scroll
 * layout is also unsettled and cannot supply reliable spacer measurements.
 * Drop delayed idle events after the reader has moved to another file. */
export function readerIdle(s: NavigationState, e: ReaderIdleAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  const prev: ReaderHost | null | undefined = route === 'source' ? s.app?.source
    : route === 'files' ? s.files : null;
  const here = prev?.file;
  if (!route || !here || here.path !== e.path) return { state: s, effects: [] };

  const measured = new Map(e.heights.map((m) => [m.offset, m.height]));
  const windows = here.windows.map((w) => {
    const px = measured.get(w.offset);
    return px !== undefined && px !== w.height ? { ...w, height: px } : w;
  });
  const remeasured: Span = windows.every((w, i) => w === here.windows[i])
    ? here
    : { ...here, windows };
  const next = evict(remeasured, e.keepNear);
  if (next === here) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => ({ ...host, file: { ...here, ...next } })), effects: [] };
}

/** Send one read without an offset and let the server resolve a typed path
 * to a directory or file. A browse-then-retry approach costs two round trips
 * and briefly displays a refusal for valid file paths. Preserve `file` until
 * the answer to avoid flashing the folder when opening a sibling file. */
export function openPath(s: NavigationState, modelId: string, path: string, screen: string): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  return {
    state: {
      ...withoutOrphan(s),
      files: { ...s.files, pathLink: undefined, readerReturn: undefined, loading: true, error: undefined, errorDetail: undefined,
        typed: { path, screen } },
    },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

/** The control channel is per device, not per screen. Ignore answers after
 * the explorer closes or switches sessions so late responses cannot reopen
 * it or replace another session's listing. */
function mine(s: NavigationState, modelId: string): FilesState | null {
  return s.files && s.files.modelId === modelId ? s.files : null;
}

/** A refused listing echoes an unresolved path. Preserve the last directory
 * and annotate its error rather than navigating to a nonexistent location.
 * Successful listings close the file reader and persist the location only
 * after the answer, so refused paths are never restored on reopening. */
export function fileListing(s: NavigationState, e: FileListingEvent): Transition<NavigationState> {
  const prev = mine(s, e.modelId);
  if (!prev) return { state: s, effects: [] };
  if (e.error !== undefined) {
    const { line, detail } = listingError(e.error);
    const fallback = pathLinkRefused(s, e.path, line, detail);
    if (fallback) return fallback;
    const { typed: _t, ...kept } = prev;
    return { state: { ...s, files: { ...kept, error: line, errorDetail: detail, loading: false } }, effects: [] };
  }
  return {
    state: {
      ...s,
      files: {
        modelId: prev.modelId,
        path: e.path,
        entries: e.entries,
        truncated: e.truncated,
        error: prev.pathLink?.error,
        errorDetail: prev.pathLink?.errorDetail,
        loading: false,
      },
    },
    effects: [{ kind: 'save-explorer-location', modelId: e.modelId, path: e.path }],
  };
}

/** The transition matches spans by path, not offset or sequence: existing text may begin in
 * the middle of a file. Start a fresh span only when the file changes.
 * With no text held, a refusal describes the whole file and retains its size
 * for display. With text held, preserve it and mark the refused edge or
 * spacer so the reader stops retrying that range and can explain the failure.
 * Never persist refused locations, which would reopen onto only an error. */
export function fileWindow(s: NavigationState, e: FileWindowEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  if (route === 'files' && s.files?.pathLink?.error !== undefined) {
    // A parent may have become a regular file. Continue toward a folder
    // rather than displaying that file as the fallback.
    const fallback = pathLinkRefused(s, e.path, s.files.pathLink.error);
    if (fallback) return fallback;
  }
  if (route === 'files' && e.refused !== undefined) {
    const fallback = pathLinkRefused(s, e.path, readRefusalSentence(e.refused));
    if (fallback) return fallback;
  }
  if (route === 'files' && s.files?.typed?.path === askedPath(e) && e.offset === 0) return typedFileLanded(s, e);
  return {
    state: inReader(s, route, (host) => ({ ...landed(host, e), ...(route === 'files' ? { pathLink: undefined } : {}) })),
    // Persist explorer locations only. Source displays the app's own file,
    // which must not become the explorer's next restored location.
    effects: e.refused === undefined && route === 'files'
      ? [{ kind: 'save-explorer-location', modelId: e.modelId, path: e.path }]
      : [],
  };
}

/** The first answer to a typed path selects its file screen. Preserve the
 * file that was left, or return to the typed path's own folder. */
function typedFileLanded(s: NavigationState, e: FileWindowEvent): Transition<NavigationState> {
  const { typed, file: _f, pathLink: _p, readerReturn: _r, ...listingOnly } = s.files!;
  const { screen, left } = typed!;
  const path = askedPath(e);
  const view = fileView(path);
  if (e.refused === undefined || (view.kind === 'pdf' && e.refused === 'not_text')) {
    const from: Origin = left ? { kind: 'file', path: left.path } : { kind: 'listing', folder: parentOf(path) };
    const base = { ...s, files: { ...listingOnly, loading: false }, fileStack: left?.stack ?? [] };
    if (view.kind === 'app') return openFile(base, e.modelId, path, from, { screen });
    if (view.kind === 'pdf') return openFile(base, e.modelId, path, from, { screen, size: e.total });
    const opened = openFile(base, e.modelId, path, from, { screen });
    return editorWindow(opened.state, e);
  }
  return { state: { ...s, files: landed<FilesState>(listingOnly, e) }, effects: [] };
}

function landed<T extends ReaderHost>(host: T, e: FileWindowEvent): T {
  const here = host.file;
  // Refresh size even on refusal: files may grow between reads.
  const held: Span = here && here.path === e.path
    ? { ...here, total: e.total }
    : emptySpan(e.modelId, e.path, e.total);
  // Refills name spacers inside the span. Classifying every offset below
  // `spanHi` as a top-edge refusal would mark the wrong range.
  const spacer = held.windows.some((w) => w.offset === e.offset && w.text === undefined);
  const span = e.refused !== undefined
    ? (held.windows.length === 0
      ? held
      : spacer
        ? markRefill(held, e.offset, e.refused)
        : markRefused(held, e.offset >= spanHi(held) ? 'bottom' : 'top', e.refused))
    : admit(held, {
      offset: e.offset, length: e.length, text: e.text,
      ...(e.first_line !== undefined ? { first_line: e.first_line } : {}),
    });
  return {
    ...host,
    file: {
      ...span,
      // Whole-file refusals replace only empty readers. Edge and refill
      // refusals remain in the span so existing text stays readable.
      refused: span.windows.length === 0 ? e.refused : undefined,
      loading: false,
    },
    error: undefined,
    errorDetail: undefined,
    loading: false,
  };
}

/** Replace the spinner with deadline feedback. Clear both loading flags:
 * scrubbing loads the file, while a row tap loads the listing, and this
 * event does not identify which operation timed out. */
export function readUnanswered(s: NavigationState, e: ReadUnansweredEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  // A typed path that got no answer is no longer waiting for one.
  const base = route === 'files' && s.files?.typed !== undefined
    ? { ...s, files: (({ typed: _t, ...f }) => f)(s.files) } : s;
  return { state: inReader(base, route, (host) => settled(host, NO_ANSWER)), effects: [] };
}

/** Distinguish unreadable responses from no response. */
export function filesError(s: NavigationState): Transition<NavigationState> {
  if (s.preview?.checking) {
    const { checking: _checking, ...preview } = s.preview;
    return { state: { ...s, preview: { ...preview, unanswered: true } }, effects: [] };
  }
  // This event names no file. Open Source owns the connection's one read
  // and supersedes explorer reads. A read from closed Source remains orphaned
  // until another request supersedes it, so its parse error has no screen target.
  if (!s.app?.source && s.orphanRead !== undefined) return { state: s, effects: [] };
  const route = s.app?.source ? 'source' : s.files ? 'files' : null;
  if (!route) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => settled(host, UNREADABLE_ANSWER)), effects: [] };
}

function settled<T extends ReaderHost>(host: T, error: string): T {
  return {
    ...host,
    error,
    errorDetail: undefined,
    loading: false,
    ...(host.file ? { file: { ...host.file, loading: false } } : {}),
  };
}

/* A PDF opens in a preview, retaining its origin for Back.
 * The server answers a refused preview at once with its cause
 * (`preview_refused`). Known oversized files are also refused locally before
 * sending, which only saves a round trip. */

/** The transition rejects files exceeding the mirrored `PREVIEW_MAX_BYTES` locally. The
 * server would refuse them too, with its cause, so the local check only saves
 * a round trip.
 * Retain the listing's `total` for immediate size and refusal display. */
function openPreview(
  s: NavigationState, modelId: string, path: string, total: number, from: Origin,
): Transition<NavigationState> {
  if (total > PREVIEW_MAX_BYTES) {
    return {
      state: { ...s, preview: { modelId, path, total, from, refused: 'too_large' } },
      effects: [],
    };
  }
  return {
    state: { ...s, preview: { modelId, path, total, from } },
    effects: [{ kind: 'send-preview', modelId, path }],
  };
}

/** The function ignores late replies after closing or replacing a preview. Match the
 * session only: `Conn` supersedes its single outstanding preview and emits
 * the request's model id rather than trusting the response's model id.
 * A read-first open sends no preview until its size is known and accepted;
 * its read failure must not take an earlier preview's still-pending answer. */
function minePreview(s: NavigationState, modelId: string): PreviewState | null {
  const p = s.preview;
  return p && p.total !== undefined && p.refused === undefined && p.modelId === modelId ? p : null;
}

/** The extension selects the preview screen, but the server identifies PDF
 * content from its first bytes. Store that server-supplied kind and token.
 * Non-PDF content receives a cause-specific refusal. */
export function previewReady(
  s: NavigationState, e: Extract<ConnEvent, { kind: 'preview-ready' }>,
): Transition<NavigationState> {
  const prev = minePreview(s, e.modelId);
  if (!prev) return withPdfAsk(s, e.modelId, { token: e.token });
  return {
    state: {
      ...s,
      preview: {
        ...prev, token: e.token, kind: e.previewKind, unanswered: undefined,
      },
    },
    effects: [],
  };
}

/** A correlated refusal ends the opening state with the server's cause. */
export function previewRefused(
  s: NavigationState, e: Extract<ConnEvent, {kind: 'preview-refused'}>,
): Transition<NavigationState> {
  const prev = minePreview(s, e.modelId);
  if (!prev) return withPdfAsk(s, e.modelId, {refused: e.reason});
  if (prev.path !== e.path) return {state: s, effects: []};
  return {state: {...s, preview: {...prev, refused: e.reason,
    token: undefined, kind: undefined, unanswered: undefined}}, effects: []};
}

/** Lost answers and generic refusals from older servers use deadline feedback. */
export function previewUnanswered(
  s: NavigationState, e: Extract<ConnEvent, { kind: 'preview-unanswered' }>,
): Transition<NavigationState> {
  const prev = minePreview(s, e.modelId);
  if (!prev) return withPdfAsk(s, e.modelId, { unanswered: true });
  return { state: { ...s, preview: { ...prev, unanswered: true } }, effects: [] };
}

/** The answer to the PDF a `.tex` file's App view asked for. `Conn` keeps
 * one preview outstanding, and the preview screen and the file screen are
 * never open together, so the resident identifies the ask. Only an ask
 * still waiting takes it. */
function withPdfAsk(s: NavigationState, modelId: string, answer: PdfAsk): Transition<NavigationState> {
  const ed = s.editor;
  if (!ed || ed.modelId !== modelId || !s.rendered || !ed.pdf
    || ed.pdf.token !== undefined || ed.pdf.unanswered || ed.pdf.refused !== undefined) return { state: s, effects: [] };
  return { state: { ...s, editor: { ...ed, pdf: answer } }, effects: [] };
}

/** The in-app viewer could not fetch or draw the document behind `token`.
 * It says so the way an ask that got no answer does. A failure from a frame
 * that has since been replaced changes nothing. */
export function pdfFailed(s: NavigationState, token: string): Transition<NavigationState> {
  const p = s.preview;
  if (p && p.token === token) {
    const { token: _t, ...rest } = p;
    return { state: { ...s, preview: { ...rest, unanswered: true } }, effects: [] };
  }
  const ed = s.editor;
  if (ed?.pdf?.token === token) return { state: { ...s, editor: { ...ed, pdf: { unanswered: true } } }, effects: [] };
  return { state: s, effects: [] };
}

/** A `.tex` file's App view is shown: ask for its PDF afresh, since every
 * view mounts a new frame. Without a confirmed PDF it waits for the answer
 * to the sibling's resolve. */
function askPdf(s: NavigationState): Transition<NavigationState> {
  const ed = s.editor;
  const pdf = ed ? pdfSiblingOf(ed) : null;
  if (!ed || pdf === null || !s.rendered) return { state: s, effects: [] };
  return {
    state: { ...s, editor: { ...ed, pdf: {} } },
    effects: [{ kind: 'send-preview', modelId: ed.modelId, path: pdf }],
  };
}


/* Frame a folder containing `tunel-app.toml`, or a page, on its own origin.
 * Remember where the file was opened for Back. Every send,
 * including automatic reopens on page return or reconnect, records a nonce.
 * Match answers only against the newest nonce. */

export type AppReadyEvent = Extract<ConnEvent, { kind: 'app-ready' }>;
export function pageZoomAllowed(s: NavigationState): boolean {
  const a = s.app;
  return a !== undefined && a.manifest === false && a.origin !== undefined
    && !a.refused && !a.boundary && !a.unanswered && !a.source && s.editor === undefined;
}
export type AppRefusedEvent = Extract<ConnEvent, { kind: 'app-refused' }>;
export type AppBoundaryEvent = Extract<ConnEvent, { kind: 'app-refused-boundary' }>;
export type AppUnansweredEvent = Extract<ConnEvent, { kind: 'app-unanswered' }>;

/** The caller generates a fresh 128-bit hex `screen` id because the pure
 * model cannot use `crypto`. A late `close_app` from an older screen must not
 * stop this app. Keep `openNonce` empty until `appOpenSent` records the send. */
function openApp(
  s: NavigationState, modelId: string, path: string, screen: string, from: Origin,
): Transition<NavigationState> {
  const app: AppScreenState = {
    modelId, path, screen, openNonce: '', generation: 0, from,
  };
  return { state: { ...s, preview: null, app }, effects: [{ kind: 'send-open-app', modelId, path, screen }] };
}

/** The transition reuses the screen id on page return or reconnect. Preserve the displayed
 * app until the answer, whose `started` flag determines frame reload. Clear
 * prior refusals and deadlines because the new request may succeed. */
export function reopenApp(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, unanswered: _u, ...rest } = a;
  return {
    state: { ...s, app: rest },
    effects: [{ kind: 'send-open-app', modelId: a.modelId, path: a.path, screen: a.screen }],
  };
}

/** The transition does not attach a sent nonce to a screen closed or replaced during sending. */
export function appOpenSent(s: NavigationState, screen: string, nonce: string): NavigationState {
  if (!s.app || s.app.screen !== screen) return s;
  return { ...s, app: { ...s.app, openNonce: nonce } };
}

function mineApp(s: NavigationState, nonce: string): AppScreenState | null {
  return s.app && s.app.openNonce !== '' && s.app.openNonce === nonce ? s.app : null;
}

/** Increment `generation` only for `started: true`, triggering frame reload
 * after a new process starts. Reuse the frame for an already running process. */
export function appReady(s: NavigationState, e: AppReadyEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, unanswered: _u, manifest: _m, ...rest } = a;
  return {
    state: {
      ...s,
      app: {
        ...rest, name: e.name, origin: e.origin, ...(e.manifest !== undefined ? { manifest: e.manifest } : {}),
        generation: e.started ? a.generation + 1 : a.generation,
      },
    },
    effects: [],
  };
}

/** The transition ignores `superseded`: a newer open request already replaced this one. */
export function appRefused(s: NavigationState, e: AppRefusedEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a || e.reason === 'superseded') return { state: s, effects: [] };
  const { boundary: _b, unanswered: _u, ...rest } = a;
  return {
    state: {
      ...s,
      app: { ...rest, refused: { reason: e.reason, ...(e.detail !== undefined ? { detail: e.detail } : {}) } },
    },
    effects: [],
  };
}

/** A boundary refusal terminates the open without an app-ready answer. */
export function appBoundaryRefused(s: NavigationState, e: AppBoundaryEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, unanswered: _u, ...rest } = a;
  return { state: { ...s, app: { ...rest, boundary: e.reason } }, effects: [] };
}

export function appUnanswered(s: NavigationState, e: AppUnansweredEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, ...rest } = a;
  return { state: { ...s, app: { ...rest, unanswered: true } }, effects: [] };
}

/** The function tracks a pending initial or continuation Source read after its screen closes. */
function orphaning(s: NavigationState, a: AppScreenState): NavigationState {
  const src = a.source;
  const out = src !== undefined && (src.loading === true || src.file?.loading === true);
  return out ? { ...s, orphanRead: { modelId: a.modelId, path: a.path } } : s;
}

/** Notify `tunel-cp` on leaving the app screen so it cancels a pending open
 * and stops the app. Restore the retained originating screen. */
function closeApp(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a) return { state: s, effects: [] };
  const under = s.editor?.from.kind === 'app' ? fromAppSource(s) : { state: s, effects: [] };
  const { app: _app, ...rest } = orphaning(under.state, a);
  const back = backTo(rest, a.modelId, a.from);
  return { state: back.state, effects: [...under.effects,
    { kind: 'send-close-app', modelId: a.modelId, path: a.path, screen: a.screen }, ...back.effects] };
}

/** The `back` and `openSession` transitions clear `compactFor` when leaving
 * a conversation so its context sheet cannot reappear over another conversation. */
export function openCompact(s: NavigationState, id: string): Transition<NavigationState> {
  return { state: { ...s, compactFor: id }, effects: [] };
}

export function closeCompact(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, compactFor: null }, effects: [] };
}


/** Session navigation clears the model sheet, as for the context sheet.
 * The sheets have independent controls and state. Do not add mutual exclusion
 * without a product decision. Opening both requires two separate taps. */
export function openModelPicker(s: NavigationState, id: string): Transition<NavigationState> {
  return { state: { ...s, modelPickerFor: id }, effects: [] };
}

export function closeModelPicker(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, modelPickerFor: null }, effects: [] };
}


/** Session, browser, and Back navigation clear Settings. Otherwise `app.ts`
 * render precedence could hide one open screen while retaining its state. */
export function openSettings(s: NavigationState): Transition<NavigationState> {
  return {
    state: {
      ...withoutEditor(s), openModel: null,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: null, files: null, found: null, preview: null, settings: true,
      compactFor: null, modelPickerFor: null,
    },
    effects: [],
  };
}

export function closeSettings(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, settings: false }, effects: [] };
}


/* The editor. One file is open at a time, wherever it is shown, and it
 * loads whole through windowed reads from offset 0. Leaving the file is
 * the only save: every way out goes through `leaveEditor`, which writes the
 * edits first and holds the leave until the save's answer. */

/** What the app layer reads from the editor, once and synchronously, at the
 * moment of a leave. `save` is prepared only when the edit is saveable:
 * dirty, the file complete and not stuck. */
export interface EditedReport {
  readonly dirty: boolean;
  readonly text: string;
  readonly save: PreparedSave | null;
}

/** The report for an editor that is not on screen, such as under a
 * rendered view: nothing can have been typed since it was last left. */
export const NOT_EDITED: EditedReport = { dirty: false, text: '', save: null };

export type FileWriteEvent = Extract<ConnEvent, { kind: 'file-write' }>;
export type WriteUnansweredEvent = Extract<ConnEvent, { kind: 'write-unanswered' }>;

const unchanged = (s: NavigationState): Transition<NavigationState> => ({ state: s, effects: [] });

function isOpen(s: NavigationState, modelId: string, path: string): EditorDoc | null {
  const ed = s.editor;
  return ed && ed.modelId === modelId && ed.path === path ? ed : null;
}

/** Whether a read answer for this file belongs to the editor rather than
 * the explorer's reader. The editor's file wins: its reads are the newest. */
export function editorOwnsRead(s: NavigationState, modelId: string, path: string): boolean {
  return isOpen(s, modelId, path) !== null;
}

/** A fresh document for a file read from the start, numbered so the screen
 * replaces an editor holding earlier text for the same file. Comparing
 * lengths cannot tell: a file that was empty when opened starts at zero. */
function freshDoc(
  s: NavigationState, modelId: string, path: string, from: OpenedFrom,
): { editor: EditorDoc; editorLoads: number } {
  const load = (s.editorLoads ?? 0) + 1;
  return { editor: { ...emptyDoc(modelId, path, from), load }, editorLoads: load };
}

function readAt(modelId: string, path: string, offset: number): Effect {
  return { kind: 'send-read', modelId, path, offset };
}

function withDrafts(s: NavigationState, key: string, draft: Draft | undefined): NavigationState {
  const drafts = { ...s.drafts };
  if (draft === undefined) delete drafts[key];
  else drafts[key] = draft;
  return { ...s, drafts };
}

function parentOf(path: string): string {
  return path.slice(0, Math.max(0, path.lastIndexOf('/')));
}

/** The shell supplies a fresh app screen id and, for a row, its known size. */
export interface OpenOpts { readonly screen: string; readonly size?: number }

/** Open a file on its appropriate screen, saving the current editor first. */
export function openFile(
  s: NavigationState, modelId: string, path: string, from: Origin, opts: OpenOpts, edited?: EditedReport,
): Transition<NavigationState> {
  if (s.editor) return leaveEditor(s, { kind: 'open', path, from, screen: opts.screen }, edited);
  const base = { ...s, lastFile: { ...s.lastFile, [modelId]: path } };
  const view = fileView(path);
  if (view.kind === 'text') return openFileInEditor(base, modelId, path, from, view.rendered);
  if (view.kind === 'app') return openApp(base, modelId, path, opts.screen, from);
  if (opts.size !== undefined) return openPreview(base, modelId, path, opts.size, from);
  return { state: { ...withoutOrphan(base), preview: { modelId, path, from, checking: true } },
    effects: [{ kind: 'send-read', modelId, path }] };
}

/** A checking PDF owns only the answer to its own pending read. */
export function previewOwnsRead(s: NavigationState, modelId: string, path: string): boolean {
  return s.preview?.checking === true && s.preview.modelId === modelId && s.preview.path === path;
}

/** Settle a checking PDF, or show the read refusal over its nearest folder. */
export function previewRead(s: NavigationState, e: FileWindowEvent | FileListingEvent | ReadUnansweredEvent): Transition<NavigationState> {
  const p = s.preview;
  const path = e.kind === 'file-window' ? askedPath(e) : e.path;
  if (!p || !previewOwnsRead(s, e.modelId, path)) return unchanged(s);
  if (e.kind === 'read-unanswered') {
    const { checking: _checking, ...preview } = p;
    return { state: { ...s, preview: { ...preview, unanswered: true } }, effects: [] };
  }
  if (e.kind === 'file-window' && (e.refused === undefined || e.refused === 'not_text')) {
    return openPreview(s, e.modelId, path, e.total, p.from);
  }
  const base: NavigationState = { ...s, preview: null, fileStack: [],
    files: { modelId: e.modelId, path: '', entries: [], loading: true, pathLink: { path } } };
  return e.kind === 'file-window' ? fileWindow(base, { ...e, path }) : fileListing(base, e);
}

function reopenTop(s: NavigationState, modelId: string): Transition<NavigationState> {
  const top = s.fileStack[s.fileStack.length - 1];
  if (!top) return toChat(s, modelId);
  const view = fileView(top.path);
  return { state: { ...withoutOrphan(s), ...freshDoc(s, top.modelId, top.path, top.from),
    rendered: view.kind === 'text' && view.rendered, fileStack: s.fileStack.slice(0, -1),
    lastFile: { ...s.lastFile, [top.modelId]: top.path } }, effects: [readAt(top.modelId, top.path, 0)] };
}

function backTo(s: NavigationState, modelId: string, from: Origin): Transition<NavigationState> {
  if (from.kind === 'chat') return toChat(s, modelId);
  if (from.kind === 'file') return reopenTop(s, modelId);
  if (s.files?.modelId === modelId) {
    if (s.files.path === from.folder && !s.files.file) return unchanged(s);
    return listDir(s, modelId, from.folder);
  }
  return openFiles(s, modelId, from.folder);
}

/** Where the file screen's Back leaves the editor for: an app's source
 * closes the app, any other file goes back. */
export function fileBackTarget(s: NavigationState): LeaveTarget {
  return { kind: s.editor?.from.kind === 'app' ? 'close-app' : 'back' };
}

/** Leave the foremost file screen, saving an editor before navigating. */
export function fileBack(s: NavigationState, edited?: EditedReport): Transition<NavigationState> {
  if (s.editor) return leaveEditor(s, fileBackTarget(s), edited);
  if (s.app) return closeApp(s);
  if (s.preview) {
    const p = s.preview;
    const t = backTo({ ...s, preview: null }, p.modelId, p.from);
    // Reopening a stacked file clears old orphans; mark this read afterward.
    return p.checking ? { ...t, state: { ...t.state, orphanRead: { modelId: p.modelId, path: p.path } } } : t;
  }
  const files = s.files;
  if (!files?.file) return unchanged(s);
  if (files.readerReturn) return readerBack(s, files.readerReturn);
  return listDir(s, files.modelId, parentOf(files.file.path));
}

/** Start the text document on the side chosen by its file type. The unified
 * open has already saved and stacked the file being left. */
function openFileInEditor(
  s: NavigationState, modelId: string, path: string, from: Origin, rendered: boolean,
): Transition<NavigationState> {
  return {
    state: {
      ...withoutOrphan(s), ...freshDoc(s, modelId, path, from), preview: null,
      rendered, lastFile: { ...s.lastFile, [modelId]: path },
    },
    effects: [readAt(modelId, path, 0)],
  };
}

/** A file the editor will not take is shown by today's reader instead,
 * over the explorer's listing for that resident. */
function toReader(s: NavigationState, ed: EditorDoc, e: FileWindowEvent, tooLarge: boolean): Transition<NavigationState> {
  // The reader takes this file's windows from here on.
  const closed = withoutOrphan(ed.from.kind === 'app' ? closedEditor(s) : withoutEditor(s));
  const mark = <T extends { readonly file?: FileSpanState }>(host: T): T =>
    tooLarge && host.file ? { ...host, file: { ...host.file, tooLargeToEdit: true } } : host;
  // An app's own file is read over the app, where Back already returns.
  if (ed.from.kind === 'app') {
    if (!s.app || s.app.modelId !== ed.modelId || s.app.path !== ed.path) return unchanged(s);
    return { state: { ...closed, app: { ...s.app, source: mark(landed({}, e)) } }, effects: [] };
  }
  const created = !(s.files && s.files.modelId === ed.modelId);
  const base: FilesState = created ? { modelId: ed.modelId, path: parentOf(ed.path), entries: [] } : s.files!;
  const files: FilesState = {
    ...mark(landed({ ...base, pathLink: undefined }, e)),
    readerReturn: { from: ed.from, stack: s.fileStack, createdListing: created },
  };
  return { state: { ...closed, files }, effects: [] };
}

/** A file opened from a reply whose first window was refused. */
function linkRefused(s: NavigationState, ed: EditorDoc, e: FileWindowEvent): Transition<NavigationState> {
  const closed = withoutOrphan(withoutEditor(s));
  const files: FilesState = { modelId: ed.modelId, path: '', entries: [], loading: true, pathLink: { path: ed.path } };
  return fileWindow({ ...closed, files }, e);
}

/** The editor's path answered with a listing: it is a folder, or it is
 * gone. Show it in the explorer as a path link would: a folder is listed,
 * and a refusal walks up to the nearest folder that can be, with the error
 * above it. */
export function editorListing(s: NavigationState, e: FileListingEvent): Transition<NavigationState> {
  const ed = isOpen(s, e.modelId, e.path);
  if (!ed || ed.bytes !== 0 || ed.complete) return unchanged(s);
  const closed = withoutOrphan(withoutEditor(s));
  const kept = closed.files && closed.files.modelId === ed.modelId ? closed.files : null;
  const base: FilesState = kept ?? { modelId: ed.modelId, path: '', entries: [] };
  return fileListing({ ...closed, files: { ...base, loading: true, pathLink: { path: ed.path } } }, e);
}

/** Back from the reader showing a file the editor would not take. */
function readerBack(s: NavigationState, ret: NonNullable<FilesState['readerReturn']>): Transition<NavigationState> {
  const files = s.files!;
  const { file: _f, readerReturn: _r, ...listing } = files;
  const kept: FilesState | null = ret.createdListing ? null : { ...listing, loading: false };
  switch (ret.from.kind) {
    case 'listing':
      if (kept) {
        return kept.path === ret.from.folder ? { state: { ...s, files: kept }, effects: [] }
          : listDir({ ...s, files: kept }, files.modelId, ret.from.folder);
      }
      return openFiles({ ...s, files: null }, files.modelId, ret.from.folder);
    case 'file': {
      const top = ret.stack[ret.stack.length - 1];
      if (!top) return toChat({ ...s, files: kept }, files.modelId);
      return reopenTop({ ...s, files: kept, fileStack: ret.stack }, files.modelId);
    }
    case 'chat':
      return toChat({ ...s, files: null }, files.modelId);
  }
}

/** Append a window and ask for the next until the file is complete. The
 * first window decides whether the editor takes the file at all: one over
 * `EDIT_MAX_BYTES`, or one refused outright, opens in the reader. A later
 * refusal leaves what was loaded on screen, read-only. */
export function editorWindow(s: NavigationState, e: FileWindowEvent): Transition<NavigationState> {
  // Matched by the path the read asked for: the document keeps the name it
  // was opened under, and saves to it, when that name is a link.
  const ed = isOpen(s, e.modelId, askedPath(e));
  if (!ed) return unchanged(s);
  if (ed.conflict?.comparing) return compareWindow(s, ed, e);
  if (ed.complete || ed.stuck !== undefined || e.offset !== ed.bytes) return unchanged(s);
  if (e.refused !== undefined) {
    // A link from a reply is re-read when tapped. If the file has gone, the
    // explorer shows the read's error over the nearest folder, as it did
    // before the editor.
    if (ed.bytes === 0 && ed.from.kind === 'chat') return linkRefused(s, ed, e);
    if (ed.bytes === 0) return toReader(s, ed, e, false);
    return stuckAt(s, ed, e.refused === 'not_text' ? 'not_text' : 'unreadable');
  }
  if (e.total > EDIT_MAX_BYTES) {
    // The file grew past the ceiling while loading. Keep what is held, and
    // never save it.
    if (ed.bytes === 0) return toReader(s, ed, e, true);
    return stuckAt(s, ed, 'unreadable');
  }
  const bytes = ed.bytes + e.length;
  // An empty window short of the size means the file shrank. Stop there:
  // the save's hash check refuses a file that changed under the read.
  const complete = bytes >= e.total || e.length === 0;
  const { unanswered: _u, ...rest } = ed;
  const editor: EditorDoc = {
    ...rest, loaded: ed.loaded + e.text, bytes, complete, total: complete ? bytes : e.total,
  };
  return {
    state: { ...s, editor },
    effects: complete ? [] : [readAt(ed.modelId, ed.path, bytes)],
  };
}

/** Loading stopped at a refused window. A partial draft made on the text
 * held is restored read-only. Any other draft is kept and not applied. */
function stuckAt(s: NavigationState, ed: EditorDoc, stuck: 'not_text' | 'unreadable'): Transition<NavigationState> {
  const { unanswered: _u, ...rest } = ed;
  const doc: EditorDoc = { ...rest, stuck };
  const draft = s.drafts[draftKey(ed.modelId, ed.path)];
  if (draft === undefined) return { state: { ...s, editor: doc }, effects: [] };
  const fit = draft.kind === 'partial' ? partialFit(draft, ed.loaded) : { kind: 'keep' as const };
  if (fit.kind === 'restore') {
    return {
      state: { ...s, editor: shownIf(s, doc) },
      effects: [{ kind: 'restore-editor-text', modelId: ed.modelId, path: ed.path, text: fit.text }],
    };
  }
  return { state: { ...s, editor: { ...doc, draftUnmatched: true } }, effects: [] };
}

function compareWindow(s: NavigationState, ed: EditorDoc, e: FileWindowEvent): Transition<NavigationState> {
  const c = ed.conflict!;
  const cmp = c.comparing!;
  if (e.offset !== cmp.bytes) return unchanged(s);
  const { comparing: _c, ...settledConflict } = c;
  const { unanswered: _u, ...doc } = ed;
  if (e.refused !== undefined) {
    return { state: { ...s, editor: { ...doc, conflict: { ...settledConflict, compareRefused: e.refused } } }, effects: [] };
  }
  if (e.total > EDIT_MAX_BYTES) {
    return { state: { ...s, editor: { ...doc, conflict: { ...settledConflict, diskTooLarge: true } } }, effects: [] };
  }
  const text = cmp.text + e.text;
  const bytes = cmp.bytes + e.length;
  if (bytes >= e.total || e.length === 0) {
    return { state: { ...s, editor: { ...doc, conflict: { ...settledConflict, diskText: text } } }, effects: [] };
  }
  return {
    state: { ...s, editor: { ...doc, conflict: { ...c, comparing: { text, bytes } } } },
    effects: [readAt(ed.modelId, ed.path, bytes)],
  };
}

/** A window of the editor's file got no answer, or an answer that could
 * not be read. Loading pauses until `editorRetry`. */
export function editorReadUnanswered(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  const ed = isOpen(s, modelId, path);
  if (!ed || ed.unanswered) return unchanged(s);
  return { state: { ...s, editor: { ...ed, unanswered: true } }, effects: [] };
}

/** Whether the editor is waiting on a read, so a read error that names no
 * file is its own. */
export function editorLoading(s: NavigationState): boolean {
  const ed = s.editor;
  if (!ed) return false;
  return ed.conflict?.comparing !== undefined || (!ed.complete && ed.stuck === undefined);
}

/** Ask again for the window that got no answer. */
export function editorRetry(s: NavigationState): Transition<NavigationState> {
  const ed = s.editor;
  if (!ed || !ed.unanswered) return unchanged(s);
  const { unanswered: _u, ...doc } = ed;
  const cmp = ed.conflict?.comparing;
  if (cmp) return { state: { ...s, editor: doc }, effects: [readAt(ed.modelId, ed.path, cmp.bytes)] };
  if (ed.complete || ed.stuck !== undefined) return { state: { ...s, editor: doc }, effects: [] };
  return { state: { ...s, editor: doc }, effects: [readAt(ed.modelId, ed.path, ed.bytes)] };
}

/** The app layer hashed `loaded` once the file was complete. Record the
 * hash, then meet any kept draft with the loaded file. */
export function editorHashed(s: NavigationState, modelId: string, path: string, sha256: string): Transition<NavigationState> {
  const ed = isOpen(s, modelId, path);
  if (!ed || !ed.complete || ed.stuck !== undefined || ed.baseSha256 !== undefined) return unchanged(s);
  return applyDraft({ ...s, editor: { ...ed, baseSha256: sha256 } });
}

/** Mark a restored draft as shown when the editor is on screen to take it. */
function shownIf(s: NavigationState, doc: EditorDoc): EditorDoc {
  return s.rendered ? doc : { ...doc, draftShown: true };
}

/** Meet the open, hashed file with its kept draft, if any. */
function applyDraft(s: NavigationState): Transition<NavigationState> {
  const ed = s.editor!;
  const key = draftKey(ed.modelId, ed.path);
  const draft = s.drafts[key];
  if (draft === undefined || ed.baseSha256 === undefined) return { state: s, effects: [] };
  const fit = draftFitsWhole(draft, ed.loaded, ed.baseSha256);
  const restore = (text: string): Effect => ({ kind: 'restore-editor-text', modelId: ed.modelId, path: ed.path, text });
  switch (fit.kind) {
    case 'drop': {
      const { failed: _f, ...doc } = ed;
      return { state: { ...withDrafts(s, key, undefined), editor: doc }, effects: [] };
    }
    case 'restore': {
      const doc: EditorDoc = draft.kind === 'whole' ? { ...ed, failed: true } : ed;
      return { state: { ...s, editor: shownIf(s, doc) }, effects: [restore(fit.text)] };
    }
    case 'restoreAgainst':
      return {
        state: { ...s, editor: shownIf(s, { ...ed, failed: true, writeBase: fit.base }) },
        effects: [restore(fit.text)],
      };
    case 'keep':
      return { state: { ...s, editor: { ...ed, draftUnmatched: true } }, effects: [] };
  }
}

export function editorDirty(s: NavigationState, dirty: boolean): Transition<NavigationState> {
  const ed = s.editor;
  if (!ed || (ed.dirty === true) === dirty) return unchanged(s);
  const { dirty: _d, ...rest } = ed;
  return { state: { ...s, editor: dirty ? { ...rest, dirty: true } : rest }, effects: [] };
}

function partEffect(ed: EditorDoc, save: PreparedSave, part: number, base: string): Effect {
  return {
    kind: 'send-write-part', modelId: ed.modelId, path: ed.path, uploadId: save.uploadId,
    part, parts: save.parts.length, baseSha256: base, text: save.parts[part]!,
  };
}

/** A file the editor can save: whole, not stuck, and hashed. Edits to any
 * other file are kept as a partial draft. */
function saveable(ed: EditorDoc): ed is EditorDoc & { readonly baseSha256: string } {
  return ed.complete && ed.stuck === undefined && ed.baseSha256 !== undefined;
}

/** What a leave from the editor does, decided from what `leaveEditor`
 * decides from: `leave` goes now (a clean editor, an edit kept as a draft,
 * or no editor at all), `save-then-leave` starts the save and waits for it,
 * `ignored-saving` and `conflict` do nothing while a save or its conflict is
 * open, and `guarded` does nothing for another reason. The diagnostics
 * recorder names a Back with it, so the name is the decision itself.
 *
 * The decision comes from `edited.dirty`, read from the editor at this
 * moment, never from the throttled `dirty` field. A clean leave goes at
 * once. Edits to a file not yet whole, or stuck, or with no prepared save,
 * are kept as a draft and nothing is written. Otherwise the save starts and
 * the leave waits for its answer. While a save or a conflict is open, a
 * leave does nothing. A leave that stays on the file (the app hidden, or
 * about to reload) only starts a save that can start: the editor keeps
 * everything else, and the next real leave decides it. */
export function backOutcome(s: NavigationState, to: LeaveTarget, edited?: EditedReport): BackOutcome {
  const ed = s.editor;
  if (!ed) return 'leave';
  if (ed.saving) return 'ignored-saving';
  if (ed.conflict) return 'conflict';
  const canSave = saveable(ed);
  if (to.kind === 'stay' && (s.rendered || edited?.dirty !== true || edited.save === null || !canSave)) return 'guarded';
  if (edited === undefined && !s.rendered) return 'guarded';
  if (edited?.dirty !== true || !canSave || edited.save === null) return 'leave';
  return 'save-then-leave';
}

/** Every way out of the editor, as `backOutcome` decides it. */
export function leaveEditor(s: NavigationState, to: LeaveTarget, edited?: EditedReport): Transition<NavigationState> {
  switch (backOutcome(s, to, edited)) {
    case 'ignored-saving':
    case 'conflict':
    case 'guarded':
      return unchanged(s);
    case 'leave':
      return leaveNow(s, to, edited);
    case 'save-then-leave': {
      // `backOutcome` chose this only for a whole, hashed file with a save.
      const ed = s.editor!;
      const save = edited!.save!;
      const base = ed.writeBase ?? ed.baseSha256!;
      return {
        state: { ...s, editor: { ...ed, saving: { save, next: 0, leaveTo: to, base } } },
        effects: [partEffect(ed, save, 0, base)],
      };
    }
  }
}

/** A leave with no save to wait for. Edits go into a draft. */
function leaveNow(s: NavigationState, to: LeaveTarget, edited: EditedReport | undefined): Transition<NavigationState> {
  const ed = s.editor;
  if (!ed) return performLeave(s, to);
  const key = draftKey(ed.modelId, ed.path);
  // No report comes only from the rendered view, where nothing was typed.
  const report = edited ?? NOT_EDITED;
  if (!report.dirty) {
    // A clean report from an editor that was given the kept draft means the
    // operator undid it. A draft never shown in an editor stays.
    const undone = edited !== undefined && ed.draftShown === true;
    return performLeave(undone ? withDrafts(s, key, undefined) : s, to);
  }
  if (!saveable(ed)) {
    return performLeave(withDrafts(s, key, { kind: 'partial', text: report.text, loadedText: ed.loaded }), to);
  }
  // The app could not prepare a save, as for a text grown past the
  // ceiling. Keep the edit against this file. No text hashes to the
  // empty string, so the draft is never mistaken for a landed save.
  const base = ed.writeBase ?? ed.baseSha256;
  const draft: Draft = { kind: 'whole', text: report.text, baseSha256: base, textSha256: '' };
  return performLeave({ ...withDrafts(s, key, draft), editor: { ...ed, failed: true } }, to);
}

/** Carry out a leave whose save, if any, has ended. */
function performLeave(s: NavigationState, to: LeaveTarget): Transition<NavigationState> {
  const ed = s.editor;
  if (!ed) return unchanged(s);
  const closed = withoutEditor(s);
  switch (to.kind) {
    case 'rendered':
      // An app's rendered view is the app itself, so the source closes. A
      // file's own rendered view draws the loaded text, so it stays.
      if (ed.from.kind === 'app') return fromAppSource(s);
      return askPdf({ ...s, rendered: true });
    case 'open': {
      const fileStack = to.from.kind === 'file'
        ? [...s.fileStack, { modelId: ed.modelId, path: ed.path, from: ed.from }] : [];
      return openFile({ ...closedEditor(s), fileStack }, ed.modelId, to.path, to.from, { screen: to.screen });
    }
    case 'back':
      return backFromFile(s, ed);
    case 'chat':
      return toChat(closed, ed.modelId);
    case 'resident':
      return openSession(closed, to.modelId);
    case 'close-app':
      return closeApp(s);
    case 'stay':
      return { state: s, effects: [] };
    case 'path': {
      const files = closed.files;
      const hasListing = files && files.modelId === ed.modelId;
      const t = hasListing ? openPath(closed, ed.modelId, to.path, to.screen)
        : openFiles(closed, ed.modelId, to.path);
      return { state: { ...t.state, files: { ...t.state.files!, typed: { path: to.path, screen: to.screen,
        left: { path: ed.path, stack: [...s.fileStack, { modelId: ed.modelId, path: ed.path, from: ed.from }] } } } },
        effects: t.effects };
    }
  }
}

/** The screen the shell draws for this navigation. This is the one place
 * that orders the screens: an app's frame (with the editor as its source
 * when the open file came from the app), the file screen, a preview, the
 * explorer, a found conversation, Settings, the folder browser, the
 * conversation, and last the workspace list. The shell draws from it and the
 * diagnostics recorder names the screen from it. */
export type ScreenRoute =
  | { readonly kind: 'app'; readonly source: boolean }
  | { readonly kind: 'editor' }
  | { readonly kind: 'preview' }
  | { readonly kind: 'files' }
  | { readonly kind: 'found' }
  | { readonly kind: 'settings' }
  | { readonly kind: 'browsing' }
  | { readonly kind: 'conversation'; readonly modelId: string }
  | { readonly kind: 'workspaces' };

export function screenRoute(s: NavigationState): ScreenRoute {
  const ed = s.editor;
  if (s.app !== undefined) return { kind: 'app', source: ed !== undefined && ed.from.kind === 'app' };
  if (ed !== undefined && ed.from.kind !== 'app') return { kind: 'editor' };
  if (s.preview !== null) return { kind: 'preview' };
  if (s.files !== null) return { kind: 'files' };
  if (s.found !== null) return { kind: 'found' };
  if (s.settings) return { kind: 'settings' };
  if (s.browsing !== null) return { kind: 'browsing' };
  if (s.openModel !== null) return { kind: 'conversation', modelId: s.openModel };
  return { kind: 'workspaces' };
}

/** The resident whose conversation is the screen, or null when anything is
 * drawn instead of it (`screenRoute`) or its Spawned pane is shown. The
 * sheets (context, model) are drawn over the conversation and do not leave it. */
export function chatOnScreen(s: NavigationState): string | null {
  const route = screenRoute(s);
  return route.kind === 'conversation' && s.conversationPane === 'conversation' ? route.modelId : null;
}

/** Arriving at a conversation from anywhere else (Back from a file, the
 * explorer or a sub-agent's pane, the file the forward bracket opened, or
 * opening the resident from the list) asks again for each record the phone
 * could not join. `drawn` is the conversation on screen at the previous
 * draw: a redraw of the same conversation asks nothing, so each arrival
 * asks once. The shell compares drawn screens rather than transitions
 * because some routes back (closing the explorer) change navigation
 * outside `apply`. */
export function arrivedAtChat(drawn: string | null, now: NavigationState): Effect[] {
  const chat = chatOnScreen(now);
  if (chat === null || chat === drawn) return [];
  return [{ kind: 'refetch-unjoined', modelId: chat }];
}

function toChat(s: NavigationState, modelId: string): Transition<NavigationState> {
  if (s.openModel !== modelId) return openSession(s, modelId);
  return { state: { ...s, files: null, preview: null }, effects: [] };
}

/** Back returns to where the file was opened from: the file that held the
 * link, on its rendered view, since links are tapped there; the app's
 * view; the folder listing; or the chat. */
function backFromFile(s: NavigationState, ed: EditorDoc): Transition<NavigationState> {
  const closed = withoutEditor(s);
  switch (ed.from.kind) {
    case 'file': {
      return reopenTop(closedEditor(s), ed.modelId);
    }
    case 'app':
      return fromAppSource(s);
    case 'listing': {
      const folder = ed.from.folder;
      const files = closed.files;
      if (files && files.modelId === ed.modelId) {
        if (files.path === folder && !files.file) return { state: closed, effects: [] };
        return listDir(closed, ed.modelId, folder);
      }
      return openFiles(closed, ed.modelId, folder);
    }
    case 'chat':
      return toChat(closed, ed.modelId);
  }
}

/** Close Source and show the app without consuming its originating file. */
function fromAppSource(s: NavigationState): Transition<NavigationState> {
  return { state: closedEditor(s), effects: [] };
}

/** The App switch. On is a leave to the rendered view, saving first like
 * any leave. Off shows the editor for the same file: the open one, or the
 * app's own file. */
export function showRendered(s: NavigationState, on: boolean, edited?: EditedReport): Transition<NavigationState> {
  if (on) {
    // An app's file the editor would not take is in the reader over the
    // app. Turning App on closes that reader and shows the app.
    if (!s.editor && s.app?.source) {
      const a = s.app;
      const { source: _source, ...rest } = a;
      return { state: { ...orphaning(s, a), app: rest }, effects: [] };
    }
    if (!s.editor || s.rendered) return unchanged(s);
    return leaveEditor(s, { kind: 'rendered' }, edited);
  }
  // Source belongs to the app. Its originating file stays on the stack
  // until the app closes.
  const ed = s.editor;
  if (s.app && !(ed && ed.from.kind === 'app')) {
    const a = s.app;
    return { state: { ...withoutOrphan(s), ...freshDoc(s, a.modelId, a.path, { kind: 'app' }), rendered: false },
      effects: [readAt(a.modelId, a.path, 0)] };
  }
  if (ed) {
    if (!s.rendered) return unchanged(s);
    // The PDF's frame goes with the rendered view, and so does its token.
    const { pdf: _pdf, ...doc } = ed;
    // The editor is drawn again, so a kept draft is offered again.
    return applyDraft({ ...s, rendered: false, editor: doc });
  }
  return unchanged(s);
}

/** The answer to one part of the save in flight. */
export function fileWrite(s: NavigationState, e: FileWriteEvent | WriteUnansweredEvent): Transition<NavigationState> {
  const ed = isOpen(s, e.modelId, e.path);
  const sv = ed?.saving;
  if (!ed || !sv || sv.save.uploadId !== e.uploadId || e.part !== sv.next) return unchanged(s);
  const key = draftKey(ed.modelId, ed.path);
  const { saving: _s, ...idle } = ed;
  if (e.kind === 'write-unanswered' || e.outcome === 'refused') {
    const draft: Draft = { kind: 'whole', text: sv.save.text, baseSha256: sv.base, textSha256: sv.save.textSha256 };
    return performLeave({ ...withDrafts(s, key, draft), editor: { ...idle, failed: true } }, sv.leaveTo);
  }
  switch (e.outcome) {
    case 'received': {
      const next = sv.next + 1;
      // The last part is answered `saved` or `changed`, never `received`.
      if (next >= sv.save.parts.length) return unchanged(s);
      return {
        state: { ...s, editor: { ...ed, saving: { ...sv, next } } },
        effects: [partEffect(ed, sv.save, next, sv.base)],
      };
    }
    case 'saved': {
      const {
        dirty: _d, failed: _f, writeBase: _w, draftUnmatched: _m, ...rest
      } = idle;
      const bytes = utf8Bytes(sv.save.text);
      const editor: EditorDoc = {
        ...rest, loaded: sv.save.text, bytes, total: bytes, complete: true, baseSha256: sv.save.textSha256,
      };
      const t = performLeave({ ...withDrafts(s, key, undefined), editor }, sv.leaveTo);
      if (sv.leaveTo.kind !== 'stay') return t;
      return { state: t.state, effects: [...t.effects, { kind: 'mark-editor-saved', modelId: ed.modelId, path: ed.path }] };
    }
    case 'changed': {
      const diskSha256 = e.sha256 ?? '';
      return {
        state: {
          ...s,
          editor: {
            ...idle,
            conflict: {
              diskSha256, save: sv.save, leaveTo: sv.leaveTo, base: sv.base,
              ...(diskSha256 === TOO_LARGE_TO_EDIT_SHA256 ? { diskTooLarge: true as const } : {}),
              ...(e.sha256 === undefined ? { diskUnknown: true as const } : {}),
            },
          },
        },
        effects: [],
      };
    }
  }
}

/** The conflict sheet's three answers. `mine` sends `resend`, which the app
 * prepared from the same text against the version on disk. It is not
 * offered for a file grown past the ceiling, whose marker is no hash, nor
 * when the answer named no hash at all.
 * `disk` drops the edit and its draft and carries out the leave, reading
 * the file afresh when the leave keeps it open. `compare` reads the version
 * on disk into `conflict.diskText`. */
export function resolveConflict(
  s: NavigationState, choice: 'mine' | 'disk' | 'compare', resend?: PreparedSave,
): Transition<NavigationState> {
  const ed = s.editor;
  const c = ed?.conflict;
  if (!ed || !c) return unchanged(s);
  const { conflict: _c, ...idle } = ed;
  switch (choice) {
    case 'mine': {
      if (!resend || c.diskTooLarge || c.diskUnknown) return unchanged(s);
      return {
        state: { ...s, editor: { ...idle, saving: { save: resend, next: 0, leaveTo: c.leaveTo, base: c.diskSha256 } } },
        effects: [partEffect(ed, resend, 0, c.diskSha256)],
      };
    }
    case 'disk': {
      const made = freshDoc(s, ed.modelId, ed.path, ed.from);
      const fresh: EditorDoc = { ...made.editor, ...(ed.resolved ? { resolved: ed.resolved } : {}) };
      const t = performLeave({
        ...withDrafts(s, draftKey(ed.modelId, ed.path), undefined), editor: fresh, editorLoads: made.editorLoads,
      }, c.leaveTo);
      // Read only for a file that stays open. A read for a closed file
      // would answer into the explorer's reader.
      return t.state.editor === fresh ? { state: t.state, effects: [...t.effects, readAt(ed.modelId, ed.path, 0)] } : t;
    }
    case 'compare': {
      if (c.comparing || c.diskText !== undefined) return unchanged(s);
      const { compareRefused: _r, ...rest } = c;
      return {
        state: { ...s, editor: { ...ed, conflict: { ...rest, comparing: { text: '', bytes: 0 } } } },
        effects: [readAt(ed.modelId, ed.path, 0)],
      };
    }
  }
}

/** Resolved link candidates for the open file. For a `.tex` file this is
 * also where its PDF is learned: found at exactly its sibling path, the App
 * view asks for it; answered missing, or found anywhere else, the file has
 * no rendered view, and one it opened on gives way to the editor. Nothing
 * can have been typed there, so nothing is saved. */
export function editorResolved(
  s: NavigationState, modelId: string, path: string, results: ReadonlyMap<string, string | null>,
): Transition<NavigationState> {
  const ed = isOpen(s, modelId, path);
  if (!ed) return unchanged(s);
  const resolved: Record<string, string> = { ...ed.resolved };
  let changed = false;
  for (const [candidate, found] of results) {
    if (found !== null && resolved[candidate] !== found) { resolved[candidate] = found; changed = true; }
  }
  const next: NavigationState = changed ? { ...s, editor: { ...ed, resolved } } : s;
  const sibling = texPdfSibling(path);
  if (sibling === null || !results.has(sibling) || ed.pdfMissing) return { state: next, effects: [] };
  const doc = next.editor!;
  if (pdfSiblingOf(doc) === null) {
    const missing: NavigationState = { ...next, editor: { ...doc, pdfMissing: true } };
    return s.rendered ? applyDraft({ ...missing, rendered: false }) : { state: missing, effects: [] };
  }
  return doc.pdf ? { state: next, effects: [] } : askPdf(next);
}

/** The open file's resolve batch got no usable answer: busy, unanswered,
 * malformed or never sent. A `.tex` file still waiting on its App view for
 * the answer that would confirm its PDF is shown in the editor at once,
 * with no switch, rather than left loading. Its PDF is not known missing:
 * the batch is asked again, and a later answer naming the sibling offers
 * the switch, off, without changing the view. */
export function editorResolveFailed(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  const ed = isOpen(s, modelId, path);
  if (!ed || !s.rendered || texPdfSibling(path) === null || pdfSiblingOf(ed) !== null || ed.pdfMissing) {
    return unchanged(s);
  }
  return applyDraft({ ...s, rendered: false });
}
