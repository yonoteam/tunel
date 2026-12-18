import { assertCrypto, CryptoUnsupportedError } from './env.js';
import { loadOrCreateDeviceKeys, hex } from './identity.js';
import {
  loadPairedState, savePairedState, parseBundle, loadDisplayPrefs, saveDisplayPrefs, DEFAULT_DISPLAY_PREFS,
  type DisplayPrefs, type PairedState,
  loadExplorerLocation, saveExplorerLocation, forgetExplorerLocation,
  loadDeployKey, saveDeployKey, markDeployKey, forgetDeployKey, loadDiagnostics, saveDiagnostics,
} from './store.js';
import { generateDeployKey, wrapDeployKey, deployFingerprint, deployFingerprintOfHex } from './deploy-identity.js';
import { TraceCache } from './cache.js';
import { Conn, type Transport, type ConnEvent } from './connection/conn.js';
import { isUnjoinedBody } from './connection/conn-rejoin.js';
import { renderSettings } from './views/settings.js';
import { versionLabel } from './model/version.js';
import { Recorder } from './diagnostics/recorder.js';
import { DIAG } from './diagnostics/schema.js';
import { installHistoryDiagnostics } from './diagnostics/history.js';
import { attachActivity, attachInteractions, browserVersion, noteDiagnosticAction, shownScreen } from './diagnostics/sources.js';
import { isStandalone, renderPairing } from './views/pairing.js';
import { renameAsked } from './model/devices.js';
import { renderSession } from './views/session.js';
import { attachViewportLock, DOCUMENT_NUDGES, lockScreen, WINDOW_NUDGES } from './views/viewport-lock.js';
import { ResidentHistoryWindow } from './views/session-tail.js';
import { renderBrowser } from './views/browse.js';
import { renderWorkspaces } from './views/workspaces.js';
import { renderFiles } from './views/files.js';
import { renderPreview } from './views/preview.js';
import { releaseDetachedPdfFrames } from './views/pdf-frame.js';
import { renderAppFrame } from './views/app-frame.js';
import {
  clearEditor, editorCaughtUp, editorIn, editorSaved, linkSpellings, linkTargets, renderEditorScreen,
  type EditorModule, type EditorScreenView,
} from './views/editor-screen.js';
import { pathCandidates } from './views/markdown.js';
import { pruneUnfolded, residentDisplayName } from './views/parts.js';
import { fitsWithWorstCase, prepareSave, sha256Hex } from './upload.js';
import { EDIT_MAX_BYTES } from './model/editor-limits.js';
import { isMarkdown, switchable, texPdfSibling, utf8Bytes } from './model/editor-doc.js';
import type { PreparedSave } from './model/editor-save.js';
import { originLabel } from './model/file-view.js';
import type { EditorDoc, Origin } from './model/types.js';
import { FoundFollow, renderFoundConversation } from './views/found-conversation.js';
import type { WindowHeight } from './views/reader-span.js';
import type {
  ApprovalDecision, Handlers, Harness, LaunchOn, LaunchRow, ListView,
} from './views/types.js';
import { renderDeployStatus, type DeployOverlayView } from './views/deploy.js';
import type { RootOverlayView } from './views/root-card.js';
import {
  rootApproving, rootSent, rootPinFailed, rootDeclining, rootSendFailed, rootResultDrawn, rootResultExpired, rootResultDismissed, ROOT_DONE_KEEP,
  rootCardExpired, rootNoKey,
  type RootCommand,
} from './model/root.js';
import { frameAffectsView, type Frame } from './wire.js';
import { coalesceRerender } from './render-schedule.js';
import { isLive } from './model/state.js';
import { initialState, apply, type AppEvent } from './model/app-model.js';
import {
  conversationChannel, descendants, groupWorkspaces, nativeControls, unidentifiedOwnerOf,
} from './model/workspaces.js';
import { projectSession } from './model/session-projection.js';
import {
  PathMessageCache, nextCandidates, nextFileBatch, pathRequestAllowed, performPathEffect,
} from './model/path-links.js';
import {
  closeBrowser, clearBrowseError, openFiles, closeFiles, listDir, openPath, readerIdle,
  openCompact, closeCompact, openModelPicker, closeModelPicker,
  reopenApp, pageZoomAllowed, NOT_EDITED, backOutcome, fileBackTarget, chatOnScreen, arrivedAtChat, screenRoute, type EditedReport,
} from './model/navigation.js';
import { applyViewport } from './viewport.js';
import { send as sendChat, recordSent, notSent, draftChanged } from './model/chat.js';
import { requestStop, requestResume, expireStop } from './model/lifecycle.js';
import { expireModelSwitch } from './model/harness-model.js';
import { INSTALLED_VISIBLE_MS } from './model/deploy.js';
import { stopBannerClass } from './views/session-status.js';
import { send as sendApproval } from './model/approvals.js';
import { toggleEdit } from './model/removal.js';
import {
  enterBulkSelection, leaveBulkSelection, toggleBulkSelection, selectAllBulkSelection,
  confirmBulkSelection, cancelBulkConfirmation, deepestFirst,
  isBulkRemovalEligible,
} from './model/bulk-removal.js';
import {
  beginTreeRemoval, cancelTreeRemoval, prepareTreeRemovalSend,
} from './model/tree-removal.js';
import { predictLaunchName, registeredNames } from './model/default-name.js';
import type { BulkRemovalScope } from './model/bulk-removal.js';
import { setNotify, pushResult, canReceiveAlerts } from './model/alerts.js';
import {
  approving, approved, pinFailed, deployDeclining, deployDeclineFailed,
  installedExpired, deployCardExpired, installedDrawn, visibleResult, deployKeyRestored, deployKeyDone,
  initialCommitWatch, commitConnected, commitSaw, moveToCandidate, type CommitStep, type CandidateEnv,
} from './model/deploy.js';
import type { AppState, Effect } from './model/types.js';
import { DictationController, type DictationSurface } from './dictation.js';
import { rowsUnion } from './model/finished.js';

// Embed the worker's content-derived shell cache name in the bundle at
// build time. It must identify these executing bytes, rather than be read
// from an external module or cache.
declare const __BUILD_ID__: string;
declare const __APP_VERSION__: string;
declare const __APP_RELEASED__: boolean;

/** Code pairing has no printed bundle URL. Connect to this page's origin,
 * which is also the only origin allowed by `connect-src 'self'`. */
function wsUrlHere(): string {
  return `${location.protocol === 'http:' ? 'ws:' : 'wss:'}//${location.host}/ws`;
}

/** Fetch the Noise key from this page's trusted origin. A 404 indicates
 * a server without code pairing, which supports pasted bundles only. */
async function fetchServerKey(): Promise<string | 'old-server'> {
  const res = await fetch('/server-key', { cache: 'no-store' });
  if (res.status === 404) return 'old-server';
  if (!res.ok) throw new Error(`server key: HTTP ${res.status}`);
  const body = await res.json() as { server_pub_hex?: unknown };
  const key = body.server_pub_hex;
  if (typeof key !== 'string' || !/^[0-9a-fA-F]{64}$/.test(key)) throw new Error('server key: malformed');
  return key;
}

export function wsTransport(url: string): Transport {
  const ws = new WebSocket(url);
  ws.binaryType = 'arraybuffer';
  const bin: ((b: Uint8Array) => void)[] = [];
  const closeCbs: ((code?: number) => void)[] = [];
  ws.addEventListener('message', (ev) => {
    if (ev.data instanceof ArrayBuffer) for (const cb of bin) cb(new Uint8Array(ev.data));
  });
  ws.addEventListener('close', (event) => { for (const cb of closeCbs) cb(event.code); });
  const ready = new Promise<void>((r) => ws.addEventListener('open', () => r()));
  return {
    send: (d) => { void ready.then(() => ws.send(d)); },
    onBinary: (cb) => bin.push(cb),
    onText: () => {},
    onClose: (cb) => closeCbs.push(cb),
    close: () => ws.close(),
  };
}

/** The key names storage for the candidate build last attempted by this tab's reload. This
 * prevents another reload if the page still loads the old build. Use
 * `sessionStorage` because an in-memory flag is lost on reload. This key
 * does not decide whether to send a deploy commit. */
const RELOADED_FOR_KEY = 'tunel-reloaded-for-build';

/** Set by `run` while it runs: save the open editor's changes in place,
 * settling once that save has its answer or its deadline. */
let saveBeforeReload: (() => Promise<void>) | null = null;

/** Reload the page once the open editor's changes are saved. Edits are held
 * only in memory, so a deploy reload would otherwise take them with it. */
function reloadAfterSaving(reload: () => void = () => location.reload()): void {
  const save = saveBeforeReload;
  if (!save) { reload(); return; }
  void save().then(reload, reload);
}

const candidateEnv: CandidateEnv = {
  hasController: () => 'serviceWorker' in navigator && navigator.serviceWorker.controller !== null,
  update: async () => {
    const reg = await navigator.serviceWorker.getRegistration();
    if (!reg) throw new Error('no service-worker registration');
    await reg.update();
  },
  reload: () => reloadAfterSaving(),
  reloadedFor: () => {
    try { return sessionStorage.getItem(RELOADED_FOR_KEY); } catch { return null; }
  },
  markReloaded: (build) => {
    try { sessionStorage.setItem(RELOADED_FOR_KEY, build); } catch { /* Attempt reload even when storage is unavailable. */ }
  },
};

/** Persist installed-result request ids as a newest-last JSON array.
 * Use `localStorage` so reloads and later visits do not show those results
 * again, including visits after this tab closes. */
const INSTALLED_SEEN_KEY = 'tunel-installed-seen';

function loadInstalledSeen(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(INSTALLED_SEEN_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  } catch { return []; }
}

/** Persist root requests shown to completion (`RootState.done`) across
 * reloads and later visits so their results do not reappear. */
const ROOT_DONE_KEY = 'tunel-root-done';

function loadRootDone(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(ROOT_DONE_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string').slice(-ROOT_DONE_KEEP) : [];
  } catch { return []; }
}

function saveRootDone(ids: readonly string[]): void {
  try { localStorage.setItem(ROOT_DONE_KEY, JSON.stringify(ids)); } catch { /* Without storage, this result can reappear on a later visit. */ }
}

function saveInstalledSeen(ids: readonly string[]): void {
  try { localStorage.setItem(INSTALLED_SEEN_KEY, JSON.stringify(ids)); } catch { /* Without storage, this result can reappear on a later visit. */ }
}

/** The renderer shows standalone deploy results in the landing's deploy slot, commonly
 * after reload when replay contains a result but no card. Pass null while
 * the view displays a card, since that view owns the slot then. A dismissed
 * result produces no node from `renderDeployStatus` and stays dismissed. */
function drawDeployStatus(root: HTMLElement, result: Parameters<typeof renderDeployStatus>[0] | null): void {
  const slot = root.querySelector('[data-home-deploy]');
  if (!slot) return;
  const old = slot.querySelector('[data-deploy-status]');
  if (!result) { old?.remove(); return; }
  const node = renderDeployStatus(result);
  if (node) slot.replaceChildren(node);
  else old?.remove();
}

/** Reload once when an existing worker controller changes, so the page
 * uses its new bundle immediately. Requiring an existing controller
 * avoids a reload on first installation. */
function reloadWhenTheWorkerChanges(): void {
  if (!('serviceWorker' in navigator) || !navigator.serviceWorker.controller) return;
  let reloading = false;
  navigator.serviceWorker.addEventListener('controllerchange', () => {
    if (reloading) return;
    reloading = true;
    reloadAfterSaving();
  });
}

async function main(): Promise<void> {
  reloadWhenTheWorkerChanges();
  const root = document.getElementById('app')!;
  // The page's viewport lock, before anything is drawn, so pairing is sized
  // and placed like every later screen. `run()` attaches its own, which
  // replaces this one.
  attachViewportLock(window);
  try { assertCrypto(); } catch (e) {
    if (e instanceof CryptoUnsupportedError) { root.textContent = 'This browser can’t run Tunel. Open it from the Home Screen in Safari.'; return; }
    throw e;
  }
  const keys = await loadOrCreateDeviceKeys();
  const cache = new TraceCache(512);
  let state = await loadPairedState();

  if (!state) {
    const fromFrag = location.hash.includes('#pair=') ? location.hash : undefined;
    let codeConn: Conn | null = null;
    const enter = async (paired: PairedState, conn: Conn | null) => {
      await savePairedState(paired);
      conn?.dispose(); // Close pairing before `run()` opens the resume connection.
      location.hash = '';
      await run(paired, keys, cache, root);
    };
    let lastConn: Conn | null = null;
    renderPairing(root, {
      fetchServerKey: () => fetchServerKey(),
      pairByCode: async (serverPubHex, code, onSent) => {
        codeConn?.dispose();
        const conn = new Conn({ keys, cache, connect: () => wsTransport(wsUrlHere()) });
        codeConn = conn;
        try {
          const paired = await conn.pairByCode(serverPubHex, wsUrlHere(), code, onSent);
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        }
      },
      pairByPaste: async (input, name) => {
        const bundle = parseBundle(input);
        const conn = new Conn({ keys, cache, connect: () => wsTransport(bundle.ws_url) });
        try {
          const paired = await conn.pair(bundle, name);
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        }
      },
      onPaired: (paired) => enter(paired, lastConn),
      abandon: () => { codeConn?.dispose(); codeConn = null; },
    }, { fragment: fromFrag });
    lockScreen(root);
    return;
  }
  await run(state, keys, cache, root);
}

/** Draft a relay through the parent's harness-specific messaging tool.
 * Identify the child by its task label, which the parent used to launch it. */
export function relayDraft(child: { harness?: string; native_task_label?: string; name: string }): string {
  const tool = child.harness === 'codex' ? 'send_message' : 'SendMessage';
  return `Use ${tool} to send your sub-agent "${child.native_task_label ?? child.name}" this message: `;
}

/** Start the preferences read at module load so the first `run` usually
 * awaits an already settled promise rather than a new IndexedDB task.
 * Use defaults if storage cannot be read. */
async function readDisplayPrefs(): Promise<DisplayPrefs> {
  try { return await loadDisplayPrefs(); } catch { return DEFAULT_DISPLAY_PREFS; }
}
/** The latest preferences let subsequent `run` calls render immediately. */
let displayPrefsLastRead: DisplayPrefs = DEFAULT_DISPLAY_PREFS;
/** Await this read only for the page's first `run`. Later calls render
 * from the last answer and refresh asynchronously. Blocking those calls
 * on an IndexedDB task can hang tests whose clock is fake. */
let displayPrefsAtStart: Promise<DisplayPrefs> | null = readDisplayPrefs().then((p) => (displayPrefsLastRead = p));

// The returned `stop()` handle closes this function's private connection
// and reconnect timer. Direct consumers can await startup and close the app
// without access to that connection.
export async function run(state: NonNullable<Awaited<ReturnType<typeof loadPairedState>>>, keys: Awaited<ReturnType<typeof loadOrCreateDeviceKeys>>, cache: TraceCache, root: HTMLElement, opts: {
  installedVisibleMs?: number;
  /** Lifetime of a green Stop line from its first visible draw. */
  stopVisibleMs?: number;
  /** Loads the editor bundle, once, when a file is first opened. */
  loadEditor?: () => Promise<EditorModule>;
  /** Reloads the page for a new build. */
  reload?: () => void;
} = {}): Promise<{ stop(): void }> {
  // Register a touch-event region for iOS. Without any touch listeners,
  // native gesture arbitration can consume the first tap after text editing,
  // requiring a second tap to activate a control. Registration is sufficient:
  // the empty passive capture handler preserves scrolling and other listeners.
  document.addEventListener('touchstart', () => {}, { capture: true, passive: true });
  // One viewport lock for the page. It sizes the root of whichever screen
  // is drawn (see `lockScreen` after each draw); its listeners last as long
  // as the page.
  const viewportLock = attachViewportLock(window);
  // Each model module updates its own state slice. The `apply` function
  // in model/app-model.ts coordinates rules across slices, such as link
  // loss closing removal mode and launch updates across navigation, trace,
  // activity and lifecycle. This shell owns DOM, connection and effect execution.
  let appState: AppState = {
    ...initialState,
    deploy: { ...initialState.deploy, installedSeen: loadInstalledSeen() },
    root: { ...initialState.root, done: loadRootDone() },
  };
  const currentRows = () => rowsUnion(appState.activity.models, appState.finished);
  const settleRoot = (next: AppState['root']): void => {
    const before = appState.root.done;
    appState = { ...appState, root: next };
    if (next.done !== before) saveRootDone(next.done);
  };
  // Load display preferences before first paint to avoid changing the
  // conversation's presentation after a visible frame.
  const firstRead = displayPrefsAtStart;
  displayPrefsAtStart = null;
  let displayPrefs: DisplayPrefs = firstRead !== null ? await firstRead : displayPrefsLastRead;
  // A late preferences read must not overwrite a switch changed in this app.
  let displayPrefsChosen = false;
  // Report the executing bundle's embedded id, matching the worker's shell
  // cache name. Reading `caches.keys()` can report a newly installed cache
  // before this page reloads, falsely identifying the running build.
  // Leave no fallback: failed build-time substitution must fail on the free
  // identifier rather than ship a constant build name.
  const buildId: string = __BUILD_ID__;
  const settingsBuildLabel = versionLabel(__APP_VERSION__, __APP_RELEASED__, buildId);
  const conn: Conn = new Conn({
    keys, cache, connect: () => wsTransport(state.wsUrl),
    diagnosticsLink: (link) => { if (recorder.on) recorder.record(DIAG.link({ t: 0, ...link })); },
  });
  let diagnosticsActivity: ReturnType<typeof attachActivity> | undefined;
  let diagnosticsInteractions: ReturnType<typeof attachInteractions> | undefined;
  let diagnosticsRouteKey = '';
  const shownRouteKey = () => {
    const n = appState.navigation;
    return JSON.stringify([n.settings, n.browsing !== null, n.openModel, n.conversationPane,
      n.found?.foundId, n.editor?.path, n.files?.file?.path, n.preview?.token, n.app?.screen]);
  };
  const recorder = new Recorder({
    now: Date.now, clock: () => performance.now(), send: (piece) => conn.sendDiagnostics(piece),
    load: loadDiagnostics, save: saveDiagnostics,
    later: (ms, action) => {
      const timer = setTimeout(action, ms);
      return () => clearTimeout(timer);
    },
    randomHex32: () => hex(crypto.getRandomValues(new Uint8Array(16))),
    attach: (recording) => {
      const size = (n: number) => Math.min(16_384, Math.max(0, Math.round(n)));
      diagnosticsActivity = attachActivity(document, window, (event) => recording.record(event), {
        build: buildId, display: isStandalone() ? 'home-screen' : 'browser',
        ...browserVersion(navigator.userAgent),
        screen_w: size(window.screen.width), screen_h: size(window.screen.height),
        viewport_w: size(window.innerWidth), viewport_h: size(window.innerHeight),
        dpr_pct: Math.min(800, Math.max(50, Math.round(window.devicePixelRatio * 100))),
        format_messages: displayPrefs.formatMessages, thinking_animation: displayPrefs.thinkingAnimation,
      }, (node) => {
        if (!root.contains(node)) return undefined;
        if (node.hasAttribute('data-found-tail')) {
          const id = node.closest('[data-found]')?.getAttribute('data-found');
          return id ? { pane: 'found', at: id } : undefined;
        }
        if (node.hasAttribute('data-reader-scroll')) {
          const path = node.closest('[data-reader]')?.getAttribute('data-reader');
          return path ? { pane: 'file', at: path } : undefined;
        }
        const shell = node.closest('[data-session]');
        const modelId = shell?.getAttribute('data-session');
        if (!modelId || node.hidden) return undefined;
        const child = node.hasAttribute('data-spawned-pane') || shell?.hasAttribute('data-native-generation')
          || currentRows().some((row) => row.id === modelId && row.parent_id !== undefined);
        return { pane: child ? 'subagent' : 'resident', at: conversationChannel(modelId) };
      });
      const uninstallHistoryDiagnostics = installHistoryDiagnostics(
        document, (event) => recording.record(event), diagnosticsActivity.paneNumber, () => performance.now(),
      );
      diagnosticsRouteKey = shownRouteKey();
      diagnosticsInteractions = attachInteractions(root, window, (event) => recording.record(event), DOCUMENT_NUDGES, WINDOW_NUDGES,
        shownScreen(appState.navigation));
      return () => {
        uninstallHistoryDiagnostics();
        diagnosticsActivity?.close();
        diagnosticsInteractions?.close();
        diagnosticsActivity = undefined;
        diagnosticsInteractions = undefined;
        diagnosticsRouteKey = '';
      };
    },
  });

  // Keep rendered-message path results outside the model. The view cannot
  // dispatch while rendering, so it and path effects update this cache.
  // Request identity remains in `appState.pathLinks`.
  const pathMessages = new PathMessageCache();
  const resolveNextPaths = (modelId: string): void => {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(16)));
    if (!pathRequestAllowed(appState.pathLinks, modelId, nonce)) return;
    // The open file's link batches go first: the file is on screen and the
    // chat is behind it. They share the resident's one request.
    const fileBatch = nextFileBatch(appState.pathLinks, modelId);
    if (fileBatch) {
      dispatch({ kind: 'file-path-request', modelId, nonce });
      try {
        if (!conn.sendResolvePaths(modelId, fileBatch.candidates, nonce)) dispatch({ kind: 'path-request-unsent', nonce });
      } catch {
        dispatch({ kind: 'path-request-unsent', nonce });
      }
      return;
    }
    const batch = nextCandidates(pathMessages, modelId);
    if (!batch) return;
    dispatch({ kind: 'path-request', modelId, nonce, candidates: batch.candidates, messages: batch.messages });
    try {
      if (!conn.sendResolvePaths(modelId, batch.candidates, nonce)) dispatch({ kind: 'path-request-unsent', nonce });
    } catch {
      dispatch({ kind: 'path-request-unsent', nonce });
    }
  };
  // Track deploy confirmation per connection through `commitSaw`. No view
  // reads this state, so keep it outside `appState` and reconstruct it from
  // replay after reload instead of persisting it.
  let commitWatch = initialCommitWatch;
  const performCommitStep = (step: CommitStep): void => {
    if (step.kind === 'send-deploy-commit') conn.sendDeployCommit(step.request_id);
    else void moveToCandidate(step.build, { ...candidateEnv, reload: () => reloadAfterSaving(opts.reload) });
  };
  const dictation = new DictationController({ conn });

  // The editor bundle loads once, when a file is first opened, so the app
  // itself stays small. A failed load is tried again at the next draw.
  let editorModule: EditorModule | null = null;
  let editorLoad: Promise<void> | null = null;
  // A name, not a literal: `/editor.js` is a separate bundle on the server,
  // never resolved or inlined at build time.
  const editorUrl = '/editor.js';
  const loadEditor = opts.loadEditor ?? (() => import(/* @vite-ignore */ editorUrl) as Promise<EditorModule>);
  const ensureEditor = (): void => {
    if (editorModule !== null || editorLoad !== null) return;
    editorLoad = loadEditor().then((m) => {
      if (stopped) return;
      editorModule = m;
      rerender();
    }, () => { editorLoad = null; });
  };
  // A kept draft waits here until its file is in the editor whole.
  let pendingRestore: Extract<Effect, { kind: 'restore-editor-text' }> | null = null;
  const applyRestore = (): void => {
    const r = pendingRestore;
    if (!r) return;
    const ed = appState.navigation.editor;
    if (!ed || ed.modelId !== r.modelId || ed.path !== r.path) { pendingRestore = null; return; }
    if (appState.navigation.rendered || !editorCaughtUp(root, ed)) return;
    const handle = editorIn(root, ed.modelId, ed.path);
    if (!handle) return;
    pendingRestore = null;
    handle.restore(r.text);
  };
  let candidatesFor: { text: string; candidates: string[] } | null = null;
  const markdownCandidates = (ed: EditorDoc): string[] => {
    if (!ed.complete || !isMarkdown(ed.path)) return [];
    if (candidatesFor?.text !== ed.loaded) {
      candidatesFor = { text: ed.loaded, candidates: [...new Set(pathCandidates(ed.loaded).map((c) => c.candidate))] };
    }
    return candidatesFor.candidates;
  };
  const prepare = (ed: EditorDoc, text: string, base: string): PreparedSave => prepareSave(text,
    fitsWithWorstCase((p) => conn.writeFits(p),
      { modelId: ed.modelId, path: ed.path, uploadId: '0'.repeat(32), baseSha256: base }));
  /** What the editor holds at the moment of a leave, read once. Undefined
   * when no editor is on screen (the rendered view), so the model treats
   * the leave as one nothing could have been typed in. */
  const editorReport = (): EditedReport | undefined => {
    // Every leave reads the editor here. A recording into it ends first, and
    // its unchecked words are taken out, so they never reach the file.
    dictation.leaveEditor();
    const ed = appState.navigation.editor;
    if (!ed || appState.navigation.rendered) return undefined;
    const handle = editorIn(root, ed.modelId, ed.path);
    if (!handle) return NOT_EDITED;
    const dirty = handle.isDirty();
    const text = handle.text();
    const base = ed.writeBase ?? ed.baseSha256;
    const save = dirty && ed.complete && ed.stuck === undefined && base !== undefined
      && utf8Bytes(text) <= EDIT_MAX_BYTES ? prepare(ed, text, base) : null;
    return { dirty, text, save };
  };
  // Hiding the app or reloading it is a leave that stays on the file: the
  // page may not come back, and edits are held only in memory. The save
  // starts at once, and the editor stays open on the file.
  const saveWaiters: Array<() => void> = [];
  const settleSaveWaiters = (): void => {
    if (appState.navigation.editor?.saving !== undefined) return;
    for (const settle of saveWaiters.splice(0)) settle();
  };
  const saveInPlace = (): Promise<void> => {
    const ed = appState.navigation.editor;
    if (ed && ed.saving === undefined && ed.conflict === undefined) {
      const before = appState.navigation;
      dispatch({ kind: 'ui-leave-editor', to: { kind: 'stay' }, edited: editorReport() });
      if (appState.navigation !== before) rerender();
    }
    if (stopped || appState.navigation.editor?.saving === undefined) return Promise.resolve();
    return new Promise((settle) => { saveWaiters.push(settle); });
  };
  saveBeforeReload = saveInPlace;
  const residentName = (modelId: string): string => {
    const row = currentRows().find((m) => m.id === modelId);
    return row ? residentDisplayName(row) : modelId;
  };
  const editorBack = (ed: EditorDoc): string => originLabel(ed.from.kind === 'app'
    ? appState.navigation.app?.from ?? { kind: 'listing', folder: '' } : ed.from);
  const editorView = (ed: EditorDoc): EditorScreenView => ({
    modelId: ed.modelId, path: ed.path, resident: residentName(ed.modelId), back: editorBack(ed),
    doc: ed, rendered: appState.navigation.rendered, switchable: switchable(ed),
    module: editorModule, links: linkTargets(ed.path, markdownCandidates(ed), ed.resolved),
  });
  /** After each draw: load the bundle, hand a waiting draft over, hash a
   * file that has arrived whole, and ask for its links. */
  const syncEditor = (): void => {
    const ed = appState.navigation.editor;
    if (!ed) { pendingRestore = null; return; }
    ensureEditor();
    applyRestore();
    const before = appState;
    // Hash once the editor holds every byte, so a draft restored by the
    // answer lands in an editor that has the whole file.
    if (ed.complete && ed.stuck === undefined && ed.baseSha256 === undefined
      && (appState.navigation.rendered || editorCaughtUp(root, ed))) {
      dispatch({ kind: 'editor-hashed', modelId: ed.modelId, path: ed.path, sha256: sha256Hex(ed.loaded) });
    }
    const wanted = markdownCandidates(ed).flatMap((c) => linkSpellings(ed.path, c));
    // A `.tex` file's PDF is asked once, at exactly its sibling path.
    const pdf = texPdfSibling(ed.path);
    if (pdf !== null && ed.resolved?.[pdf] === undefined && ed.pdfMissing === undefined) wanted.push(pdf);
    if (wanted.length > 0) {
      dispatch({ kind: 'ui-file-resolve-wanted', modelId: ed.modelId, path: ed.path, candidates: wanted });
    }
    // Sending changes no screen, and a send that fails re-queues its batch,
    // so it must not ask for another draw: that would retry in a loop.
    const changed = appState !== before;
    const shown = appState.navigation;
    resolveNextPaths(ed.modelId);
    // A send that failed draws nothing, except a `.tex` file that was
    // waiting on it for its PDF and is now shown in the editor (once).
    if (changed || appState.navigation !== shown) rerender();
  };

  // Push setup completes locally, without a `ConnEvent`. One setup runs at a
  // time: a live link and a bell tap that both ask while it runs share it, so
  // the browser is asked once. Its answer goes through `pushResult` onto the
  // state current when it answers. Spreading a state captured at the start
  // would overwrite `models` and `notify_state` frames that arrived during
  // worker registration, subscription and the VAPID fetch. Redraw even when a
  // failed retry leaves `push` unchanged.
  let pushSetup: Promise<void> | null = null;
  function setUpPush(): Promise<void> {
    pushSetup ??= perform({ kind: 'subscribe-push' }).then((ok) => {
      pushSetup = null;
      if (stopped) return;
      appState = { ...appState, alerts: pushResult(appState.alerts, ok) };
      rerender();
    });
    return pushSetup;
  }

  // Keep effect execution in the shell and transition decisions in
  // model/app-model.ts. The default `never` assignment makes a missing
  // `Effect` branch fail compilation. A void-returning switch without that
  // check can silently omit a new union member.
  // Overloads expose synchronous nonces for chat, launch and app open,
  // including null when chat cannot send. `send-resume` returns its nonce, or
  // null when nothing left the phone. Other effects return void.
  // Narrow the effect kind before using a nonce. Push subscription has a
  // separate `Promise<boolean>` overload. Its caller awaits the result and
  // applies `pushResult`, rather than allowing subscription code to mutate
  // model state inside its promise.
  function perform(effect: Extract<Effect, { kind: 'subscribe-push' }>): Promise<boolean>;
  function perform(effect: Extract<Effect, { kind: 'send-chat' }>): string | null;
  function perform(effect: Extract<Effect, { kind: 'send-resume' }>): string | null;
  function perform(effect: Extract<Effect, { kind: 'send-launch' }>): string;
  function perform(effect: Extract<Effect, { kind: 'send-open-app' }>): string;
  function perform(effect: Effect): void;
  function perform(effect: Effect): string | null | void | Promise<boolean> {
    switch (effect.kind) {
      case 'subscribe':
        conn.subscribe(effect.channel, effect.mode);
        break;
      case 'report-error':
        // Installed apps may have no accessible console, so `errors.raise` also
        // sets visible `frameError` state. Preserve this console report for
        // developer tools.
        console.error(effect.message);
        break;
      case 'refetch-unjoined': {
        // Ask once for each record this phone could not join. The answer
        // arrives as history and replaces the note (see `repairUnjoined`).
        const channel = conversationChannel(effect.modelId);
        for (const f of cache.frames(channel)) if (isUnjoinedBody(f.body)) conn.refetchRecord(channel, f.seq);
        break;
      }
      case 'send-browse':
        conn.sendBrowse(effect.path);
        break;
      case 'send-finished-list':
        conn.sendFinishedChildrenList(effect.parentId, effect.topId, effect.after);
        break;
      case 'send-finished-ids':
        conn.sendFinishedChildrenIds(effect.topId, effect.ids);
        break;
      case 'send-read':
      case 'send-read-window':
        // Read outcomes use session-named `file-listing`, `file-window` and
        // `read-unanswered` events, so the return nonce is unused. Null can mean
        // queued behind a read of the same file, not failure. That queued read
        // sends automatically and emits `read-queue-released`. A different-file
        // read supersedes the old read because the operator has navigated away.
        conn.sendRead(effect.modelId, effect.path, effect.offset);
        break;
      case 'send-write-part': {
        // A send that throws (offline, or a part over one frame) ends the
        // save as an unanswered part, so the draft is kept.
        const { kind: _k, ...part } = effect;
        try {
          conn.sendWritePart(part);
        } catch {
          dispatch({ kind: 'write-unanswered', modelId: part.modelId, path: part.path, uploadId: part.uploadId, part: part.part });
        }
        break;
      }
      case 'mark-editor-saved': {
        const ed = appState.navigation.editor;
        if (ed && ed.modelId === effect.modelId && ed.path === effect.path) editorSaved(root, ed);
        break;
      }
      case 'restore-editor-text':
        // The editor may not be on screen yet (the switch was just turned
        // off). Keep the text until it is, and holds the whole file.
        pendingRestore = effect;
        applyRestore();
        break;
      case 'send-preview':
        // Preview outcomes use session-named `preview-ready` or
        // `preview-unanswered` events, so the return nonce is unused. Only one
        // preview is pending, and a new preview supersedes it without queueing.
        conn.sendPreview(effect.modelId, effect.path);
        break;
      case 'send-open-app': {
        // Record the nonce here for opens triggered by taps, page visibility
        // and reconnection. Answers match only the newest nonce. Omitting this
        // in any path would leave the screen waiting while ignoring its answer.
        const nonce = conn.sendOpenApp(effect.modelId, effect.path, effect.screen);
        dispatch({ kind: 'app-open-sent', screen: effect.screen, nonce });
        return nonce;
      }
      case 'send-close-app':
        conn.sendCloseApp(effect.modelId, effect.path, effect.screen);
        break;
      case 'save-explorer-location':
        // Persist location without delaying the screen. A failed write only
        // means a later explorer open starts at the session root.
        void saveExplorerLocation(effect.modelId, effect.path);
        break;
      case 'forget-explorer-location':
        void forgetExplorerLocation(effect.modelId);
        break;
      case 'send-chat':
        return conn.sendChat(effect.modelId, effect.text, effect.nativeGeneration);
      case 'send-launch':
        // The send emits pending synchronously before returning its nonce.
        // The model cannot match that first event yet. The `ui-launch` event
        // records the nonce and replays pending with a matching identity.
        return conn.sendLaunch(effect.path, effect.create, effect.harness, effect.name, effect.coordinator, effect.on);
      case 'send-stop':
        conn.sendStop(effect.modelId);
        break;
      case 'send-resume':
        return conn.sendResume(effect.modelId, effect.prompt);
      case 'send-approval':
        // Ignore the return nonce. Approval progress and completion use the
        // synchronous `approval` connection event, as consumed by model/approvals.ts.
        conn.sendApproval(effect.modelId, effect.requestId, effect.decision, effect.targetKind);
        break;
      case 'send-forget':
        // Ignore the return nonce. Removal progress and completion use the
        // synchronous `forget` connection event consumed by model/removal.ts.
        conn.sendForget(effect.modelId);
        break;
      case 'send-forget-many':
        conn.sendForgetMany(effect.modelIds);
        break;
      case 'send-notify':
        // Notify outcomes arrive in `notify_state` frames for `applyNotifyState`,
        // rather than in the send's return value.
        conn.sendNotify(effect.modelId, effect.on);
        break;
      case 'subscribe-push':
        return subscribePush(conn);
      case 'cancel-usage-deadline':
        conn.cancelUsageDeadline();
        break;
      case 'remember-installed':
        saveInstalledSeen(effect.ids);
        break;
      case 'mark-deploy-key-sent':
        void markDeployKey(effect.publicHex, { sent: true }).catch(() => {});
        break;
      case 'forget-deploy-key':
        void forgetDeployKey(effect.publicHex).catch(() => {});
        break;
      // Use the deploy-result duration and test override for green and grey
      // root-result lines as well.
      case 'expire-root-result':
        installedTimers.add(setTimeout(() => {
          settleRoot(rootResultExpired(appState.root, effect.request_id));
          rerender();
        }, opts.installedVisibleMs ?? effect.after_ms));
        break;
      case 'expire-root-card':
        installedTimers.add(setTimeout(() => {
          const t = rootCardExpired(appState.root, effect.request_id);
          if (t.state === appState.root) return;
          appState = { ...appState, root: t.state };
          rerender();
        }, Math.max(0, effect.expires_at - Date.now())));
        break;
      case 'expire-deploy-card': {
        // An overflowing timer delay fires immediately and would remove a live
        // card. Leave expiry of such cards to the updater.
        if (effect.lifetime_ms > MAX_TIMER_MS) break;
        installedTimers.add(setTimeout(() => {
          const d = deployCardExpired(appState.deploy, effect.request_id);
          if (d === appState.deploy) return;
          appState = { ...appState, deploy: d };
          rerender();
        }, Math.max(0, effect.lifetime_ms)));
        break;
      }
      // Remove receipt timers from the set when they fire, or one timer per
      // sent message would accumulate for the lifetime of the app.
      case 'expire-chat-receipt': {
        const timer = setTimeout(() => {
          installedTimers.delete(timer);
          const before = appState.chat;
          dispatch({ kind: 'chat-receipt-overdue', nonce: effect.nonce });
          if (appState.chat !== before) rerender();
        }, effect.after_ms);
        installedTimers.add(timer);
        break;
      }
      // Sending `deploy_enroll` throws if no transport exists. Preserve the
      // saved key on send failure or an unanswered send so it can be resent.
      case 'send-deploy-enroll': {
        let nonce: string;
        try {
          nonce = conn.sendDeployEnroll(effect.publicHex);
        } catch {
          drawIfChanged({ kind: 'enroll-unsent', attempt: effect.attempt });
          break;
        }
        drawIfChanged({ kind: 'enroll-sent', attempt: effect.attempt, nonce });
        break;
      }
      // The model applies it only to the current waiting attempt.
      case 'expire-enroll': {
        const timer = setTimeout(() => {
          installedTimers.delete(timer);
          drawIfChanged({ kind: 'enroll-expired', attempt: effect.attempt });
        }, effect.after_ms);
        installedTimers.add(timer);
        break;
      }
      // The status handler retries those unsent requests on the next live link.
      case 'send-list-devices':
        dispatch({ kind: 'devices-ask-sent', sent: conn.sendListDevices() !== false });
        break;
      case 'send-usage-limits':
        dispatch({ kind: 'limits-ask-sent', sent: conn.sendUsageLimits() !== null });
        break;
      case 'expire-installed':
        installedTimers.add(setTimeout(() => {
          appState = { ...appState, deploy: installedExpired(appState.deploy, effect.request_id) };
          rerender();
        }, opts.installedVisibleMs ?? effect.after_ms));
        break;
      case 'apply-path-results':
      case 'release-path-messages':
        performPathEffect(pathMessages, effect);
        break;
      // The model has already matched these transcript events to the current
      // found-conversation screen.
      case 'found-page':
        found?.page(effect.answer);
        break;
      case 'found-silence':
        found?.silence();
        break;
      default: {
        const _exhaustive: never = effect;
        throw new Error(`unhandled effect: ${JSON.stringify(_exhaustive)}`);
      }
    }
  };

  /** Delays greater than this `setTimeout` bound fire immediately. */
  const MAX_TIMER_MS = 2 ** 31 - 1;
  const installedTimers = new Set<ReturnType<typeof setTimeout>>();
  // Nonces whose line lifetime has started. Each line is timed once from its
  // first visible draw; a later redraw leaves the running timer alone.
  const lineTimers = new Set<string>();
  const startLineTimer = (nonce: string, expire: () => void): void => {
    if (lineTimers.has(nonce)) return;
    lineTimers.add(nonce);
    const timer = setTimeout(() => {
      installedTimers.delete(timer);
      expire();
      rerender();
    }, opts.stopVisibleMs ?? INSTALLED_VISIBLE_MS);
    installedTimers.add(timer);
  };
  // A green Stop line or a busy model-switch line whose lifetime has not started.
  const hasUntimedLine = (): boolean =>
    [...appState.lifecycle.stops.values()].some((s) => s.nonce !== undefined && !lineTimers.has(s.nonce)
      && stopBannerClass(s) === 'is-ok')
    || [...appState.lifecycle.harnessModelSwitches.values()].some((w) => w.nonce !== undefined
      && !lineTimers.has(w.nonce) && w.result === 'busy');
  const startDrawnLineTimers = (session: Pick<Parameters<typeof renderSession>[2], 'stop' | 'harnessModelSwitch'>): void => {
    if (document.visibilityState === 'hidden') return;
    const drawnStop = session.stop;
    if (drawnStop?.nonce !== undefined && stopBannerClass(drawnStop) === 'is-ok'
      && root.querySelector('[data-stop-result]')) {
      const nonce = drawnStop.nonce;
      startLineTimer(nonce, () => { appState = { ...appState, lifecycle: expireStop(appState.lifecycle, nonce) }; });
    }
    const drawnSwitch = session.harnessModelSwitch;
    if (drawnSwitch?.nonce !== undefined && drawnSwitch.result === 'busy'
      && root.querySelector('[data-model-switch-result="busy"]')) {
      const nonce = drawnSwitch.nonce;
      startLineTimer(nonce, () => { appState = { ...appState, lifecycle: expireModelSwitch(appState.lifecycle, nonce) }; });
    }
  };
  // Unawaited startup reads check this flag so results arriving after
  // `stop()` do not redraw a stopped app.
  let stopped = false;
  // Refresh the age label only while Settings is visible.
  let limitsTick: ReturnType<typeof setTimeout> | null = null;
  const armLimitsTick = (ms: number) => {
    if (limitsTick) clearTimeout(limitsTick);
    limitsTick = setTimeout(() => { limitsTick = null; rerender(); }, ms);
  };
  // The session tail redraws every row, focused fields included, when its
  // handlers object changes identity. A field that leaves the document takes
  // the iOS keyboard with it. The session's handlers are rebuilt on each
  // render (to add the last file, or to drop controls a native session does
  // not offer), so reuse the previous object while every entry is the same.
  let lastSessionHandlers: Handlers | null = null;
  const stableSessionHandlers = (next: Handlers): Handlers => {
    const prev = lastSessionHandlers;
    if (prev !== null) {
      const keys = Object.keys(next) as (keyof Handlers)[];
      if (keys.length === Object.keys(prev).length && keys.every((k) => k in prev && prev[k] === next[k])) return prev;
    }
    lastSessionHandlers = next;
    return next;
  };

  // Keep found-conversation pages and refresh timers beside the connection.
  // Pending request identity belongs to `AppState.foundAsk`. Close both
  // when leaving the route so replies from an earlier open of the same row
  // cannot update a later open.
  let found: FoundFollow | null = null;
  const syncFound = (): void => {
    const route = appState.navigation.found;
    if (found && (route === null || found.foundId !== route.foundId)) {
      found.close();
      found = null;
      dispatch({ kind: 'found-closed' });
    }
    if (route !== null && found === null) {
      // Open model state before the constructor sends its first request, or
      // the model drops the request event and rejects its answer.
      dispatch({ kind: 'found-opened', foundId: route.foundId });
      found = new FoundFollow(route.foundId, route.ownerId, {
        ask: (foundId, kind, cursor) => {
          const nonce = conn.askFoundTranscript(foundId, cursor);
          dispatch({ kind: 'found-asked', foundId, cursorKind: kind, nonce });
          return nonce;
        },
        askState: () => appState.foundAsk,
        dispatch: (e) => dispatch(e),
        changed: () => rerender(),
      });
    }
  };

  // The conversation the last draw put on screen, if any.
  let drawnChat: string | null = null;
  let residentHistory: { modelId: string; window: ResidentHistoryWindow } | null = null;
  const rerender = () => {
    if (limitsTick) { clearTimeout(limitsTick); limitsTick = null; }
    syncFound();
    const { activity, link, navigation, trace, chat, lifecycle, approvals, removal, alerts, errors, refusals, deploy, root: rootState, devices, bulkRemoval, limits } = appState;
    applyViewport(document, pageZoomAllowed(navigation));
    const rows = currentRows();
    const { openModel, browsing, files, preview } = navigation;
    // Cancel dictation before navigation hides or replaces its composer.
    // Ordinary redraws of the same conversation preserve the controller
    // and pointer listener.
    const composerModel = openModel !== null && !files && !preview && !navigation.app && !navigation.found
      && !navigation.editor
      && navigation.conversationPane !== 'spawned' ? openModel : null;
    if (residentHistory && residentHistory.modelId !== composerModel) {
      residentHistory.window.close();
      residentHistory = null;
    }
    if (composerModel !== null && residentHistory === null) {
      residentHistory = {
        modelId: composerModel,
        window: new ResidentHistoryWindow(conn, conversationChannel(composerModel), composerModel, () => rerender()),
      };
    }
    // The editor's microphone belongs to the editor on screen. Another file,
    // or the rendered view, has none.
    const shownEditor = navigation.editor;
    const editorShown = shownEditor !== undefined && !navigation.rendered
      && (navigation.app ? shownEditor.from.kind === 'app' : shownEditor.from.kind !== 'app');
    const dictationSurface: DictationSurface | null = composerModel !== null
      ? { kind: 'composer', modelId: composerModel }
      : editorShown
        ? { kind: 'editor', modelId: shownEditor.modelId,
            editor: editorIn(root, shownEditor.modelId, shownEditor.path) }
        : null;
    if (!dictation.belongsTo(dictationSurface)) dictation.cancelForNavigation();
    const homeList: ListView = {
      editing: removal.editing, confirming: removal.confirming, notify: new Set(alerts.notify),
      // A retained pending-removal tree belongs to its root. A sheet for
      // another resident must not display that tree's count.
      finishedRemovalCount: removal.tree.tree?.roots[0] === removal.confirming
        ? removal.tree.finishedCount : undefined,
      canReceiveAlerts: canReceiveAlerts(alerts), forget: removal.forget, frameError: errors.frameError,
      refusals: refusals.refused,
    };
    const deployView: DeployOverlayView | undefined = deploy.card
      ? {
          card: deploy.card,
          ...(visibleResult(deploy) ? { result: visibleResult(deploy)! } : {}),
          verifying: deploy.verifying,
          pinError: deploy.pinError,
          checking: deploy.checking === deploy.card.request_id,
          declining: deploy.declining === deploy.card.request_id,
          approved: deploy.approvedRequest === deploy.card.request_id,
        }
      : undefined;
    const rootName = rootState.card?.model_id !== undefined
      ? rows.find((m) => m.id === rootState.card!.model_id)?.name : undefined;
    const rootView: RootOverlayView | undefined = rootState.card || rootState.result
      ? {
          card: rootState.card,
          ...(rootState.result ? { result: rootState.result } : {}),
          verifying: rootState.verifying,
          pinError: rootState.pinError,
          noKey: rootState.noKey,
          notSent: rootState.notSent,
          inFlight: rootState.inFlight,
          approvalSent: rootState.approvalSent,
          ...(rootName !== undefined ? { sessionName: rootName } : {}),
        }
      : undefined;
    const now = Date.now();
    const conversationLink = { state: link.connState, recording: recorder.on };
    // Draw the file's selected view over its retained origin. The one Back
    // route returns there without requesting the source screen again.
    const ed = navigation.editor;
    const route = screenRoute(navigation);
    const appSource = route.kind === 'app' && route.source;
    if (!appSource && route.kind !== 'editor') clearEditor(root);
    if (route.kind === 'app') {
      renderAppFrame(root, navigation.app!, handlers, location.href,
        appSource && !navigation.rendered ? editorView(ed!) : undefined);
    }
    else if (route.kind === 'editor') {
      renderEditorScreen(root, editorView(ed!), handlers);
    }
    else if (route.kind === 'preview') {
      renderPreview(root, preview!, handlers);
    }
    // Keep the conversation route open beneath its explorer, preserving
    // the trace for return when Files closes.
    else if (route.kind === 'files' && files) {
      // Back from a file the editor would not take says where it goes.
      const ret = files.file ? files.readerReturn?.from : undefined;
      const readerBack = ret === undefined ? undefined : originLabel(ret);
      renderFiles(root, readerBack !== undefined ? { ...files, readerBack } : files, handlers);
    }
    // Keep the owner's Spawned pane open for Back. If the found process
    // leaves the activity map, preserve its displayed transcript and mark
    // the process as exited.
    else if (route.kind === 'found' && navigation.found && found) {
      const row = rows.find((m) => m.id === navigation.found!.foundId);
      if (!row) found.rowGone();
      else found.rowBack();
      found.setDisplay(displayPrefs);
      renderFoundConversation(root, {
        ...found.state, display: displayPrefs, link: conversationLink, ...(row ? { row } : {}),
      }, handlers, found);
    }
    // Settings opens only from the list and other openers clear it. Give
    // conversation routes priority while retaining Settings above the list.
    else if (route.kind === 'settings') {
      renderSettings(root, {
        ...(buildId !== undefined && buildId !== '' ? { buildId: settingsBuildLabel } : {}),
        // Show this page's origin so the displayed host agrees with the
        // connection destination.
        server: window.location.host,
        deployEnroll: {
          hasKey: deploy.hasKey, busy: deploy.enrollBusy, resending: deploy.enrollResend, progress: deploy.enrollProgress,
          error: deploy.enrollError, fingerprint: deploy.fingerprint, stage: deploy.keyStage,
        },
        devices,
        display: displayPrefs, diagnostics: recorder.on,
        ...(limits.view ? { limits: limits.view } : {}),
        now,
      }, handlers);
      // Refresh answered ages at the next minute boundary while Settings is
      // visible. Patch in place so updates cannot disturb a partially typed PIN.
      if (limits.view?.state === 'answered') {
        const age = Math.max(0, now - limits.view.at);
        armLimitsTick(60_000 - (age % 60_000) + 50);
      }
    }
    else if (route.kind === 'browsing' && browsing) {
      // The listing reports only an occupied-session count. Link to an
      // occupying live independent resident only on an exact directory match.
      // If path spellings differ, omit the link rather than open the wrong session.
      const occupant = (browsing.here_sessions ?? 0) > 0
        ? rows.find((m) => m.dir === browsing?.path && m.parent_id === undefined && isLive(m.state))?.id
        : undefined;
      const sameWorkspace = rows.filter((m) => m.parent_id === undefined && m.dir === browsing.path);
      renderBrowser(root, {
        ...browsing,
        ...(appState.launchModels ? { launchModels: appState.launchModels.view } : {}),
        occupied_workspace: sameWorkspace.length > 0 || (browsing.here_sessions ?? 0) > 0,
        resident_names: registeredNames(rows),
        ...(occupant ? { occupant } : {}),
      }, handlers);
    }
    else if (route.kind === 'conversation' && openModel) {
      const channel = conversationChannel(openModel);
      // Read cache frames once and preserve their object identities through
      // the pure session projection.
      const session = projectSession({
        state: appState, modelId: openModel, display: displayPrefs,
        frames: cache.frames(channel), removal: homeList,
      });
      const nativePolicy = session.native?.controls;
      const sessionHandlers = unidentifiedOwnerOf(openModel) !== undefined ? {
        ...handlers,
        onOpenContext: undefined, onOpenModelPicker: undefined, onSetHarnessModel: undefined,
        onCompact: undefined, onOpenFiles: undefined,
      } : nativePolicy ? {
        ...handlers,
        onOpenContext: nativePolicy.contextUsage ? handlers.onOpenContext : undefined,
        onOpenModelPicker: nativePolicy.modelSelection ? handlers.onOpenModelPicker : undefined,
        onSetHarnessModel: nativePolicy.modelSelection ? handlers.onSetHarnessModel : undefined,
        onCompact: nativePolicy.compaction ? handlers.onCompact : undefined,
        onOpenFiles: nativePolicy.fileRoot ? handlers.onOpenFiles : undefined,
      } : handlers;
      const lastFile = navigation.lastFile[openModel];
      renderSession(root, openModel, { ...session, pathMessages, link: conversationLink },
        stableSessionHandlers(lastFile !== undefined ? { ...sessionHandlers, lastFile } : sessionHandlers),
        residentHistory?.window ?? null);
      // A green Stop line and a grey busy line are each timed from their first
      // draw on a visible page.
      startDrawnLineTimers(session);
      resolveNextPaths(openModel);
    } else {
      renderWorkspaces(root, groupWorkspaces(rows), handlers, {
        connState: link.connState, recording: recorder.on && recorder.sending, notice: activity.notice, warnings: activity.warnings, list: homeList, deploy: deployView, root: rootView, now,
        bulkRemoval, allModels: rows, canCommitBulk: link.connState === 'live',
      });
      drawDeployStatus(root, deploy.card ? null : visibleResult(deploy));
      // Start result expiry and persistence only when the installed line is
      // rendered on a visible landing page.
      if (deploy.installedPending !== null && document.visibilityState !== 'hidden'
        && root.querySelector('[data-deploy-result="installed"]')) {
        const t = installedDrawn(appState.deploy);
        appState = { ...appState, deploy: t.state };
        for (const eff of t.effects) perform(eff);
      }
      if (appState.root.timed !== null && !appState.root.timed.started && document.visibilityState !== 'hidden'
        && root.querySelector('[data-root-result]')) {
        const t = rootResultDrawn(appState.root);
        appState = { ...appState, root: t.state };
        for (const eff of t.effects) perform(eff);
      }
    }
    // Every screen is sized and placed by the conversation's viewport lock.
    lockScreen(root);
    // A screen replaced by this draw took its PDF frame off the page
    // without disposing it.
    releaseDetachedPdfFrames();
    syncEditor();
    // Every message still on screen has now been drawn, so an open
    // disclosure whose message has gone is forgotten here. Every view
    // draws under `root`, which is also what a test shell renders into.
    pruneUnfolded(root);
    // A conversation on screen now that was not at the last draw has just
    // been returned to, whichever route led here.
    const arrived = arrivedAtChat(drawnChat, navigation);
    drawnChat = chatOnScreen(navigation);
    for (const eff of arrived) perform(eff);
    diagnosticsActivity?.drawn();
    if (diagnosticsInteractions) {
      const key = shownRouteKey();
      diagnosticsInteractions.drawn(key !== diagnosticsRouteKey, shownScreen(appState.navigation));
      diagnosticsInteractions.cards();
      diagnosticsRouteKey = key;
    }
  };
  // Coalesce frame bursts while keeping interaction, status and action
  // outcome renders synchronous.
  const scheduleRerender = coalesceRerender(rerender);
  // Appending skips a record the cache already holds, so a record fetched
  // again for a note the phone could not join replaces that note here. An
  // answer that is itself still unjoined leaves the note for the next return.
  const repairUnjoined = (frames: readonly Frame[]): void => {
    const repairs = frames.filter((f) => !isUnjoinedBody(f.body)
      && isUnjoinedBody(cache.rangeFromCache(f.channel, f.seq, f.seq)[0]?.body));
    if (repairs.length === 0) return;
    void Promise.all(repairs.map((f) => cache.replace(f.channel, f.seq, f))).then(() => {
      if (!stopped) scheduleRerender();
    });
  };
  // Route cross-slice handlers and connection events through `apply` so
  // their shared rules remain in one place. Reader requests also use this
  // path. Single-slice handlers call their model module directly.
  // Launch clears navigation errors, sends, then dispatches `ui-launch`
  // with the returned nonce. Do not render here: callers render after
  // finishing their own updates.
  const dispatch = (e: AppEvent): void => {
    const { state: next, effects } = apply(appState, e);
    appState = next;
    for (const eff of effects) perform(eff);
    settleSaveWaiters();
  };
  // For shell events outside handlers and connection delivery, render
  // accepted state changes before running effects so enrolment steps appear
  // in transition order.
  const drawIfChanged = (e: AppEvent): void => {
    const { state: next, effects } = apply(appState, e);
    const changed = next !== appState;
    appState = next;
    if (changed) rerender();
    for (const eff of effects) perform(eff);
  };
  // The shell supplies a fresh screen id for every open; reopens retain it.
  const newScreenId = (): string => hex(crypto.getRandomValues(new Uint8Array(16)));

  const handlers = {
    // Opening a session clears the previous route's list-visit
    // removal feedback across model slices.
    onOpenModel: (id: string) => {
      // From a file on screen, opening a session is a leave, so it saves.
      if (appState.navigation.editor && !appState.navigation.app) {
        dispatch({ kind: 'ui-leave-editor', to: { kind: 'resident', modelId: id }, edited: editorReport() });
      } else dispatch({ kind: 'ui-open-session', modelId: id });
      rerender();
    },
    onOpenSpawnedPane: (ownerId: string) => {
      dispatch({ kind: 'ui-open-spawned-pane', ownerId });
      rerender();
    },
    onShowConversationPane: (ownerId: string) => {
      dispatch({ kind: 'ui-show-conversation-pane', ownerId });
      rerender();
    },
    onOpenSpawnedChild: (parentId: string, childId: string) => {
      dispatch({ kind: 'ui-open-spawned-child', parentId, childId });
      rerender();
    },
    onListFinishedChildren: (parentId: string, topId: string, after?: string) => {
      dispatch({ kind: 'ui-list-finished-children', parentId, topId,
        ...(after !== undefined ? { after } : {}) });
      rerender();
    },
    onOpenFoundProcess: (ownerId: string, foundId: string) => {
      dispatch({ kind: 'ui-open-found', ownerId, foundId });
      rerender();
    },
    onBack: () => { dispatch({ kind: 'ui-back' }); rerender(); noteDiagnosticAction(document, 'back', 'leave'); },
    onSend: (modelId: string, text: string, nativeGeneration?: number) => {
      if (residentHistory?.modelId === modelId) residentHistory.window.jumpToNewest();
      const t = sendChat(appState.chat, modelId, text, nativeGeneration);
      appState = { ...appState, chat: t.state };
      // Record the synchronous send nonce before an acknowledgement can
      // arrive. If there is no link, use a locally generated identity to mark
      // the unsent message undelivered because it has no wire nonce.
      for (const eff of t.effects) {
        if (eff.kind === 'send-chat') {
          const nonce = perform(eff);
          if (nonce !== null) {
            const sent = recordSent(appState.chat, eff.modelId, eff.text, nonce);
            appState = { ...appState, chat: sent.state };
            for (const deadline of sent.effects) perform(deadline);
          } else {
            appState = {
              ...appState,
              chat: notSent(appState.chat, eff.modelId, eff.text, hex(crypto.getRandomValues(new Uint8Array(8)))),
            };
          }
        } else {
          perform(eff);
        }
      }
      // Chat sends emit no synchronous pending event, so clearing the previous
      // delivery result needs an explicit render.
      rerender();
    },
    // Update drafts without rendering on each keystroke, which would rebuild
    // the trace during typing. The draft is needed when rebuilding the
    // session shell, and `rerender` reads it then.
    onDraftChanged: (modelId: string, text: string) => {
      appState = { ...appState, chat: draftChanged(appState.chat, modelId, text) };
    },
    onDictationTap: (
      modelId: string,
      target: Parameters<DictationController['tap']>[1],
      event: PointerEvent,
    ) => dictation.tap(modelId, target, event),
    onAskParentRelay: (ownerId: string, childId: string) => {
      const child = currentRows().find((m) => m.id === childId);
      if (!child) return;
      const typed = appState.chat.drafts.get(ownerId);
      const draft = typed ? `${relayDraft(child)}${typed}` : relayDraft(child);
      appState = { ...appState, chat: draftChanged(appState.chat, ownerId, draft) };
      // Open the owner's conversation directly. Back from a grandchild can
      // return to an intermediate child that cannot relay. A fresh owner
      // composer loads the prepared draft.
      dispatch({ kind: 'ui-open-session', modelId: ownerId });
      rerender();
    },
    // Request stop mode here. Connection events supply progress and completion.
    onStop: (modelId: string) => {
      const t = requestStop(appState.lifecycle, modelId);
      appState = { ...appState, lifecycle: t.state };
      for (const eff of t.effects) perform(eff);
      if (t.effects.length > 0) noteDiagnosticAction(document, 'stop');
    },
    onCancelNative: (modelId: string, nativeGeneration: number) => {
      const rows = currentRows();
      const row = rows.find((model) => model.id === modelId);
      if (!row || row.execution_kind !== 'native' || row.native_generation !== nativeGeneration) return;
      const controls = nativeControls(row, descendants(rows, modelId).length > 0);
      const current = appState.lifecycle.nativeCancellations.get(modelId);
      if (controls.cancellation !== 'enabled'
        || (current?.nativeGeneration === nativeGeneration && current.state === 'pending')) return;
      conn.sendCancelNative(modelId, nativeGeneration);
    },
    // Resume emits pending synchronously, then updates that session through
    // later connection events.
    onResume: (modelId: string, prompt?: string) => {
      const t = requestResume(appState.lifecycle, modelId, prompt);
      appState = { ...appState, lifecycle: t.state };
      // True only when the request left the phone, so the composer keeps
      // its words after a send with no link.
      let sent = true;
      for (const eff of t.effects) {
        if (eff.kind === 'send-resume') { if (perform(eff) === null) sent = false; }
        else perform(eff);
      }
      return sent;
    },
    // Leaving removal mode also clears its confirmation and outcome.
    onToggleEdit: () => {
      appState = { ...appState, removal: toggleEdit(appState.removal).state };
      rerender();
    },
    // Opening confirmation can begin tree enumeration, coordinating
    // removal request state, ids and the sheet across three slices.
    onConfirmForget: (modelId: string | null) => {
      dispatch({ kind: 'ui-confirm-forget', modelId });
      rerender();
    },
    // Activity frames decide row removal. Forget events report progress.
    // Query the connection for a single removal's pending identity, while
    // the model guards tree and bulk removals itself.
    onForget: (modelId: string) => {
      dispatch({ kind: 'ui-forget', modelId, forgetPending: conn.hasPendingForget(modelId) });
      rerender();
    },
    onBulkEdit: (scope: BulkRemovalScope) => {
      appState = { ...appState, bulkRemoval: enterBulkSelection(appState.bulkRemoval, scope) };
      rerender();
    },
    onBulkToggle: (modelId: string) => {
      appState = { ...appState, bulkRemoval: toggleBulkSelection(
        appState.bulkRemoval, modelId, currentRows(),
      ) };
      rerender();
    },
    onBulkSelectAll: () => {
      appState = { ...appState, bulkRemoval: selectAllBulkSelection(
        appState.bulkRemoval, currentRows(),
      ) };
      rerender();
    },
    onBulkConfirm: () => {
      const bulk = appState.bulkRemoval;
      // Child-pane eligibility selects only leaves, all with parents, so
      // confirmation needs no tree enumeration.
      if (bulk.scope?.kind === 'children') {
        appState = { ...appState, bulkRemoval: confirmBulkSelection(bulk) };
        rerender();
        return;
      }
      const rows = currentRows();
      const roots = [...bulk.selected].filter((id) =>
        rows.find((row) => row.id === id)?.parent_id === undefined);
      const walked = beginTreeRemoval(bulk, roots, rows);
      appState = { ...appState, bulkRemoval: walked.state };
      for (const effect of walked.effects) perform(effect);
      rerender();
    },
    onBulkCancel: () => {
      appState = { ...appState, bulkRemoval: cancelTreeRemoval(
        cancelBulkConfirmation(appState.bulkRemoval),
      ).state };
      rerender();
    },
    onBulkExit: () => {
      appState = { ...appState, bulkRemoval: leaveBulkSelection(appState.bulkRemoval) };
      rerender();
    },
    onBulkSend: () => {
      let bulk = appState.bulkRemoval;
      if (appState.link.connState !== 'live' || !bulk.active || !bulk.confirming
        || bulk.selected.size === 0 || bulk.request?.state === 'pending') return;
      // Send one confirmed removal in as many signed batches as needed, deepest
      // children first so a parent never precedes children in a later batch.
      // The synchronous pending event records this selection before a later
      // view can change it.
      const rows = currentRows();
      const prepared = bulk.tree && bulk.scope
        ? prepareTreeRemovalSend(bulk, rows,
            (root, all) => isBulkRemovalEligible(root, bulk.scope!, all))
        : { state: bulk, modelIds: deepestFirst([...bulk.selected], rows) };
      if (prepared.state !== bulk) {
        bulk = prepared.state;
        appState = { ...appState, bulkRemoval: bulk };
        rerender();
      }
      const ids = prepared.modelIds;
      if (ids.length === 0) return;
      conn.sendForgetMany(ids);
      // Leave landing selection only after send: its synchronous pending
      // event requires the open confirmation to capture the request. The
      // request remains active so refusal or timeout still reports once on
      // the landing, and activity updates remove rows. Child panes report
      // in place and stay in selection mode.
      if (bulk.scope?.kind !== 'children') {
        appState = { ...appState, bulkRemoval: leaveBulkSelection(appState.bulkRemoval) };
        rerender();
      }
    },
    // Change bell state only on `notify_state`. Enabling notifications also
    // provides a user gesture for a missing device push subscription. Reuse
    // any existing subscription.
    onSetNotify: (modelId: string, on: boolean) => {
      const t = setNotify(appState.alerts, modelId, on);
      appState = { ...appState, alerts: t.state };
      for (const eff of t.effects) {
        if (eff.kind === 'subscribe-push') {
          // The tap is the user gesture iOS needs to grant permission.
          void setUpPush();
        } else {
          perform(eff);
        }
      }
    },
    // Use connection events for approval progress and completion. Do not
    // optimistically finish a request before the control plane settles it.
    onApproval: (modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant') => {
      const t = sendApproval(appState.approvals, modelId, requestId, decision, targetKind);
      appState = { ...appState, approvals: t.state };
      for (const eff of t.effects) perform(eff);
      if (t.effects.length > 0 && decision.decision !== 'decline') {
        noteDiagnosticAction(document, 'approval');
        diagnosticsInteractions?.answered(requestId);
      }
    },
    // Opening the browser clears the launch notice and removal feedback
    // for the previous list visit.
    onOpenBrowser: () => { dispatch({ kind: 'ui-open-browser' }); rerender(); noteDiagnosticAction(document, 'new-resident'); },
    onBrowse: (path: string) => { perform({ kind: 'send-browse', path }); },
    onLaunch: (path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn) => {
      appState = { ...appState, navigation: clearBrowseError(appState.navigation).state };
      // Record the nonce in the send's turn before an acknowledgement can
      // arrive. The send's first synchronous pending event has no matching
      // model identity yet. The `ui-launch` event records it and replays pending
      // through all affected slices as this device's launch.
      const nonce = perform({ kind: 'send-launch', path, create, harness, name, coordinator, ...(on ? { on } : {}) });
      // Name refusal or timeout feedback with the typed name, or predict
      // the server's default when the field is blank.
      const typed = name.trim();
      const goesBy = typed !== '' ? typed : predictLaunchName(path, currentRows()) ?? null;
      dispatch({ kind: 'ui-launch', nonce, name: goesBy });
      rerender();
    },
    // Refresh offers on every row selection so newly pulled or used models
    // are included. With no link, use the unanswered-request outcome.
    onAskLaunchModels: (row: LaunchRow) => {
      dispatch({ kind: 'launch-models-asked', row, nonce: conn.askLaunchModels(row) });
      rerender();
    },
    onCloseBrowser: () => {
      appState = { ...appState, navigation: closeBrowser(appState.navigation).state };
      rerender();
      noteDiagnosticAction(document, 'back', 'leave');
    },
    // Fetch devices and weekly limits each time Settings opens. Neither
    // answer is published or retained as current between visits, so refresh
    // on entry rather than through background requests.
    onOpenSettings: () => {
      dispatch({ kind: 'ui-open-settings' });
      rerender();
    },
    onCheckLimits: () => {
      dispatch({ kind: 'ui-check-limits' });
      rerender();
    },
    // The view trims and validates the device name before this handler.
    // The server validates again and returns a listing or refusal.
    onRenameDevice: (name: string) => {
      if (!conn.sendRenameDevice(name)) return false;
      appState = { ...appState, devices: renameAsked(appState.devices).state };
      rerender();
      return true;
    },
    // Record the returned nonce in the same turn as send so the row becomes
    // pending before another gesture can revoke it again. Waiting for an
    // answer would leave the control enabled for a full round trip.
    onRevoke: (deviceId: string) => {
      const nonce = conn.sendRevoke(deviceId);
      // Leave an unsent revoke idle rather than showing a spinner for an
      // answer that cannot arrive.
      if (nonce === null) { rerender(); return; }
      dispatch({ kind: 'revoke-sent', deviceId, nonce });
      rerender();
    },
    onSetDiagnostics: (on: boolean) => { void recorder.setOn(on); },
    onSetDisplayPref: (key: keyof DisplayPrefs, on: boolean) => {
      displayPrefsChosen = true;
      displayPrefs = { ...displayPrefs, [key]: on };
      // A later `run` in this page must use this choice rather than an
      // older storage answer.
      displayPrefsLastRead = displayPrefs;
      rerender();
      void saveDisplayPrefs(displayPrefs).catch(() => {});
    },
    onCloseSettings: () => {
      dispatch({ kind: 'ui-close-settings' });
      rerender();
      noteDiagnosticAction(document, 'back', 'leave');
    },
    onOpenContext: (modelId: string) => {
      appState = { ...appState, navigation: openCompact(appState.navigation, modelId).state };
      rerender();
    },
    onCloseCompact: () => {
      appState = { ...appState, navigation: closeCompact(appState.navigation).state };
      rerender();
    },
    // Send compaction only after confirmation, separately from opening
    // the sheet. Wiring only the opener would display an inert control.
    onCompact: (modelId: string) => {
      conn.sendCompact(modelId);
      rerender();
    },
    onOpenModelPicker: (modelId: string) => {
      appState = { ...appState, navigation: openModelPicker(appState.navigation, modelId).state };
      rerender();
    },
    onCloseModelPicker: () => {
      appState = { ...appState, navigation: closeModelPicker(appState.navigation).state };
      rerender();
    },
    // Selecting a model sends immediately without confirmation. Close the
    // sheet before send, which applies a synchronous pending event capturing
    // the resident's reported model for later arrow clearing. Read current
    // `appState` after send: assigning a pre-send snapshot would discard
    // that pending state.
    onSetHarnessModel: (modelId: string, harnessModel: string) => {
      appState = { ...appState, navigation: closeModelPicker(appState.navigation).state };
      conn.sendSetHarnessModel(modelId, harnessModel);
      rerender();
    },
    // Wire this optional handler so `renderSession` exposes Files. Unit view
    // tests alone do not detect an omitted application handler. Read the saved
    // explorer location before opening, avoiding a root-folder flash and an
    // unnecessary request. On storage failure open the root instead of leaving
    // the button inert. Only navigation changes, so call its owner directly.
    onOpenFiles: (modelId: string) => {
      const open = (path: string | null) => {
        // Ignore a storage answer after navigation to another session or the
        // list, or Files would open over an unrelated screen.
        if (appState.navigation.openModel !== modelId) return;
        const t = openFiles(appState.navigation, modelId, path ?? '');
        appState = { ...appState, navigation: t.state };
        for (const eff of t.effects) perform(eff);
        rerender();
      };
      void loadExplorerLocation(modelId).then(open, () => open(null));
    },
    // Listing, opening and reading differ by offset semantics, described
    // by `send-read` in model/types.ts. They update only navigation. The
    // control plane determines the returned content.
    onListDir: (modelId: string, path: string) => {
      const t = listDir(appState.navigation, modelId, path);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    onOpenFile: (modelId: string, path: string, from: Origin, size?: number) => {
      dispatch({ kind: 'ui-open-file', modelId, path, from, screen: newScreenId(),
        ...(size !== undefined ? { size } : {}), edited: editorReport() });
      rerender();
    },
    onFileBack: () => {
      // One report, read once, decides both the leave and its recorded name.
      const edited = editorReport();
      const outcome = backOutcome(appState.navigation, fileBackTarget(appState.navigation), edited);
      dispatch({ kind: 'ui-file-back', edited });
      rerender();
      noteDiagnosticAction(document, 'back', outcome);
    },
    onEditorSwitch: (on: boolean) => {
      dispatch(on ? { kind: 'ui-show-rendered', on: true, edited: editorReport() } : { kind: 'ui-show-rendered', on: false });
      rerender();
    },
    onEditorDirty: (dirty: boolean) => {
      const before = appState;
      dispatch({ kind: 'ui-editor-dirty', dirty });
      if (appState !== before) rerender();
    },
    onEditorPath: (path: string) => {
      dispatch({ kind: 'ui-leave-editor', to: { kind: 'path', path, screen: newScreenId() }, edited: editorReport() });
      rerender();
    },
    onEditorRetry: () => {
      dispatch({ kind: 'ui-editor-retry' });
      rerender();
    },
    onEditorConflict: (choice: 'mine' | 'disk' | 'compare') => {
      const ed = appState.navigation.editor;
      const c = ed?.conflict;
      if (!ed || !c) return;
      // "Save my version" saves the same text again, over the version on disk.
      const resend = choice === 'mine' && !c.diskTooLarge && !c.diskUnknown
        ? prepare(ed, c.save.text, c.diskSha256) : undefined;
      dispatch({ kind: 'ui-resolve-conflict', choice, ...(resend ? { resend } : {}) });
      rerender();
    },
    // A rail jump may not adjoin any held window, so clear the span before
    // requesting it. An ordinary read would be discarded by `admit` as
    // nonadjacent, moving the rail ball without changing the text.
    onJumpTo: (modelId: string, path: string, offset: number) => {
      dispatch({ kind: 'read-jump', modelId, path, offset });
      rerender();
    },
    // Scrolling fetches neighbouring or evicted windows into the current
    // span. Use `read-window` to retain that span, unlike `read-jump`, which
    // clears it before accepting a new location.
    onReadWindow: (modelId: string, path: string, offset: number) => {
      dispatch({ kind: 'read-window', modelId, path, offset });
      rerender();
    },
    // Evict reader text only after scrolling is idle. Below the window cap
    // the idle transition changes nothing and requires no redraw.
    onReaderIdle: (
      modelId: string, path: string, keepNear: 'top' | 'bottom',
      heights: readonly WindowHeight[],
    ) => {
      const t = readerIdle(appState.navigation, { modelId, path, keepNear, heights });
      if (t.state === appState.navigation) return;
      appState = { ...appState, navigation: t.state };
      rerender();
    },
    onOpenPath: (modelId: string, path: string) => {
      const t = openPath(appState.navigation, modelId, path, newScreenId());
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    onCloseFiles: () => {
      appState = { ...appState, navigation: closeFiles(appState.navigation).state };
      rerender();
      noteDiagnosticAction(document, 'back', 'leave');
    },
    // Called from the viewer's message, outside any handler that draws.
    onPdfFailed: (token: string) => drawIfChanged({ kind: 'ui-pdf-failed', token }),
    // PIN unwrapping is local asynchronous Argon2id work, not a pure
    // transition. Failed unwrapping sends no frame or `ConnEvent`. Mark
    // verifying before `sendDeployResponse` unwraps, signs and sends, then
    // apply `approved` or `pinFailed` from its return value.
    onDeployApprove: (requestId: string, pin: string) => {
      appState = { ...appState, deploy: approving(appState.deploy) };
      rerender();
      void conn.sendDeployResponse(requestId, pin).then((nonce) => {
        // Argon2id may finish after a newer card arrives. Apply its result only
        // to the original request so it cannot restore verifying or PIN-error
        // state on an unrelated card.
        if (appState.deploy.card?.request_id !== requestId) return;
        if (nonce !== null) diagnosticsInteractions?.answered(requestId);
        appState = { ...appState, deploy: (nonce !== null ? approved : pinFailed)(appState.deploy) };
        rerender();
      });
      noteDiagnosticAction(document, 'deploy-submit');
    },
    // A decline is unsigned and carries no PIN. The card waits for the
    // updater's `withdrawn`; a link that could not send it, like a refusal,
    // resets the slider and leaves the card as it was.
    onDeployDecline: (requestId: string) => {
      if (appState.deploy.card?.request_id !== requestId) return;
      const deploy = deployDeclining(appState.deploy);
      if (deploy === appState.deploy) return;
      appState = { ...appState, deploy };
      rerender();
      void conn.sendDeployDecline(requestId).then((sent) => {
        if (sent || appState.deploy.declining !== requestId) return;
        appState = { ...appState, deploy: deployDeclineFailed(appState.deploy) };
        rerender();
      });
      noteDiagnosticAction(document, 'deploy-decline');
    },
    // Root approval also brackets a slow local unwrap. A wrong PIN sends
    // nothing, so completion must be applied locally.
    onRootApprove: (command: RootCommand, pin: string) => {
      const requestId = command.request_id;
      appState = { ...appState, root: rootApproving(appState.root) };
      rerender();
      void conn.answerRoot(command, 'approve', pin).then((sent) => {
        if (appState.root.card?.request_id !== requestId) return;
        if (sent) diagnosticsInteractions?.answered(requestId);
        // Report a wrong PIN only for unwrap failure. A changed card reports
        // send failure, while a missing key uses the Settings no-key explanation.
        const next = 'nonce' in sent ? rootSent
          : sent.notSent === 'changed' ? rootSendFailed
            : sent.notSent === 'no-key' ? rootNoKey
              : rootPinFailed;
        appState = { ...appState, root: next(appState.root) };
        rerender();
      });
      noteDiagnosticAction(document, 'root-submit');
    },
    onRootResultDismissed: (requestId: string) => {
      settleRoot(rootResultDismissed(appState.root, requestId));
      rerender();
    },
    onRootDecline: (command: RootCommand) => {
      const requestId = command.request_id;
      if (appState.root.inFlight) return;
      appState = { ...appState, root: rootDeclining(appState.root) };
      rerender();
      void conn.sendRootResponse(command, 'decline').then((nonce) => {
        if (nonce !== null || appState.root.card?.request_id !== requestId) return;
        appState = { ...appState, root: rootSendFailed(appState.root) };
        rerender();
      });
    },
    // The view confirms both PIN entries before this handler generates,
    // wraps, saves and sends the deploy key. Keep PIN-entry validation in
    // views/deploy-enroll.ts and crypto/transport work here.
    // The model rejects `ui-deploy-enroll` while an attempt is wrapping or
    // awaiting a fingerprint, independently of DOM disabling. Do not create
    // a second key or supersede the first request. Every progress event names
    // its attempt, and only the current attempt applies.
    onDeployEnroll: (pin: string) => {
      const before = appState.deploy.enrollAttempt;
      dispatch({ kind: 'ui-deploy-enroll' });
      if (appState.deploy.enrollAttempt === before) return;
      const attempt = appState.deploy.enrollAttempt;
      rerender();
      void (async () => {
        // Generation, wrapping and saving must all succeed before a key can
        // be sent. On failure preserve the previous `hasKey` state.
        // Check `stopped` after awaits so a late continuation starts no further
        // save, send or render after shutdown.
        let pair: ReturnType<typeof generateDeployKey>;
        try {
          pair = generateDeployKey();
          // Coalesce progress renders because wrapping can invoke this callback
          // up to 10000 times. The onProgress test in test/app-deploy-enroll.test.ts
          // records that vendored Argon2id yields only microtasks through `nextTick`
          // in argon2.js, preventing `requestAnimationFrame` from running mid-wrap.
          // Callbacks still receive real progress. The final synchronous fraction 1
          // is retained for the direct `enroll-key-saved` render after wrapping.
          const wrapped = await wrapDeployKey(pair.signPriv, pin, (fraction) => {
            if (stopped) return;
            const was = appState;
            dispatch({ kind: 'enroll-progress', attempt, fraction });
            if (appState !== was) scheduleRerender();
          });
          if (stopped) return;
          // Save the public key with the wrapped secret as unsent so a reload
          // can resend the same key at any enrolment step.
          await saveDeployKey({ ...wrapped, public_hex: hex(pair.signPub), sent: false, done: false });
        } catch {
          if (stopped) return;
          drawIfChanged({ kind: 'enroll-key-failed', attempt });
          return;
        }
        if (stopped) return;
        // Saving succeeded independently of send. A later send failure must
        // not report that key creation failed.
        drawIfChanged({
          kind: 'enroll-key-saved', attempt,
          publicHex: hex(pair.signPub), fingerprint: deployFingerprint(pair.signPub),
        });
      })();
    },
    // Resend the stored public key after reload or timeout without
    // generating another key or requesting its PIN.
    onDeployResend: () => {
      const before = appState.deploy.enrollAttempt;
      dispatch({ kind: 'ui-deploy-resend' });
      if (appState.deploy.enrollAttempt !== before) rerender();
    },
    onDeployKeyDone: () => {
      const publicHex = appState.deploy.keyPublicHex;
      appState = { ...appState, deploy: deployKeyDone(appState.deploy) };
      rerender();
      if (publicHex !== null) void markDeployKey(publicHex, { done: true }).catch(() => {});
    },
  };

  const unsubscribeDiagnostics = recorder.subscribe(() => scheduleRerender());
  conn.on((e: ConnEvent) => {
    if (e.kind === 'diagnostics-refused') {
      recorder.refusedOnThisLink();
      return;
    }
    if (e.kind === 'status') {
      if (e.state === 'live') recorder.linkUp();
      else recorder.linkDown();
    }
    // Evaluate deploy confirmation before model transitions, based on this
    // connection's received frames without waiting for screen work.
    if (e.kind === 'status' && e.state === 'live') commitWatch = commitConnected(commitWatch);
    // Push setup sends the subscription over the link, so it runs once the
    // link is live, and again on each later live link until it has taken.
    if (e.kind === 'status' && e.state === 'live' && appState.alerts.push !== 'on') void setUpPush();
    if (e.kind === 'frame') {
      const t = commitSaw(commitWatch, e.frame, buildId);
      commitWatch = t.watch;
      for (const step of t.steps) performCommitStep(step);
    }
    // Direct dictation results belong to the DOM-owning controller. The app
    // model deliberately treats them as no-ops so transcript text never
    // becomes persisted model state outside the ordinary draft callback.
    dictation.accept(e);
    // Unanswered and busy path results change no visible text. A later
    // render can retry, but redrawing here would immediately send another
    // request and create a retry loop.
    if (e.kind === 'resolve-paths-unanswered' || (e.kind === 'resolve-paths' && 'busy' in e.answer)) {
      const shown = appState.navigation;
      dispatch(e);
      // The one exception: a `.tex` file waiting on this answer for its PDF
      // is shown in the editor instead. That happens once per opening, so
      // it cannot become a loop.
      if (appState.navigation !== shown) rerender();
      return;
    }
    // Keep the bounded trace cache outside pure model state. Append history
    // here so the window can see replacements and new cache contents.
    if (e.kind === 'history') {
      for (const f of e.frames) cache.append(f);
      repairUnjoined(e.frames);
    }
    let transition = apply(appState, e);
    if ((e.kind === 'forget' || e.kind === 'forget-many') && e.state === 'acknowledged'
      && appState.navigation.editor !== undefined && transition.state.navigation.editor === undefined) {
      // Capture DOM-held text only when this result closes its editor. Apply
      // again with the report before committing state or running effects.
      transition = apply(appState, e, editorReport());
    }
    const { state: next, effects } = transition;
    // Suppress unchanged listing, reader and found-transcript replies so
    // late answers cannot redraw a closed route or an unrelated session.
    // Name these event families explicitly. Other events, such as an
    // unrecognised launch nonce, still require their established redraw even
    // when `apply` returns the same state reference.
    const quiet = e.kind === 'listing' || e.kind === 'file-listing'
      || e.kind === 'file-window' || e.kind === 'read-unanswered'
      || e.kind === 'found-transcript' || e.kind === 'found-transcript-unanswered';
    const changed = next !== appState;
    appState = next;
    for (const f of effects) perform(f);
    settleSaveWaiters();
    if (e.kind === 'resolve-paths') resolveNextPaths(e.modelId);
    // Coalesce content frames into a paint of the newest state. Do not
    // render heartbeat frames: timer-driven tail rebuilds can destroy input
    // and dismiss the iOS keyboard.
    if (e.kind === 'frame') {
      if (frameAffectsView(e.frame)) scheduleRerender();
    } else if (!quiet || changed) rerender();
  });

  // On returning to a visible page, reopen the current app with its
  // existing screen id: it may have stopped while the phone was hidden.
  // The reply's `started` flag determines whether to reload the frame.
  // Use model effects so nonce recording matches other opens.
  // If the link is still down after visibility returns, let app-model.ts's
  // live-status transition reopen it once the connection can send.
  // The app's listener is added before any recording's own, so the leave
  // takes a recording's unchecked words out before the recording stops.
  const onVisible = (): void => {
    if (document.visibilityState === 'hidden') { void saveInPlace(); return; }
    void recorder.resumed();
    // Back on screen without a live link: connect again now, rather than
    // wait on a socket the phone may have held without an answer.
    if (document.visibilityState === 'visible') conn.retryNow();
    if (document.visibilityState === 'visible' && (appState.deploy.installedPending !== null
      || hasUntimedLine())) rerender();
    if (document.visibilityState !== 'visible' || !appState.navigation.app) return;
    const down = appState.link.connState === 'connecting' || appState.link.connState === 'reconnecting'
      || appState.link.connState === 'unpaired';
    if (down) return;
    const t = reopenApp(appState.navigation);
    appState = { ...appState, navigation: t.state };
    for (const eff of t.effects) perform(eff);
    rerender();
  };
  document.addEventListener('visibilitychange', onVisible);

  const onDiagnosticsPageShow = () => { void recorder.resumed(); };
  window.addEventListener('pageshow', onDiagnosticsPageShow);
  void recorder.boot();
  await conn.resume(state);
  conn.subscribe('control', 'live');
  // Subscribe to deploy state at startup, independently of the current
  // screen, so landing cards are available when rendering. Backlog mode
  // uses `after_seq: 0, tail: 0` and replays `tunneld`'s ring, since the
  // deploy loop does not write to the control plane trace store.
  conn.subscribe('update', 'backlog');
  rerender();

  // Load the wrapped deploy key without delaying first paint or `run`
  // completion. Tests choose their timer mode after that completion.
  // The initial no-key state is temporary and redraws when storage answers.
  // Restore saved enrolment progress: unconfirmed keys are offered for
  // resend, echoed keys retain the fingerprint until setup is completed,
  // and older keys without progress fields are treated as already set up.
  void loadDeployKey().then((wrapped) => {
    // Ignore late storage answers after shutdown because the app's
    // document may already be gone.
    if (stopped) return;
    const stored = wrapped === null ? null : wrapped.public_hex === undefined ? {} : {
      public_hex: wrapped.public_hex, fingerprint: deployFingerprintOfHex(wrapped.public_hex),
      ...(wrapped.sent !== undefined ? { sent: wrapped.sent } : {}),
      ...(wrapped.done !== undefined ? { done: wrapped.done } : {}),
    };
    appState = { ...appState, deploy: deployKeyRestored(appState.deploy, stored) };
    rerender();
  });

  if (firstRead === null) {
    void readDisplayPrefs().then((p) => {
      if (stopped) return;
      displayPrefsLastRead = p;
      if (displayPrefsChosen) return;
      displayPrefs = p;
      rerender();
    });
  }

  return {
    stop: () => {
      stopped = true;
      if (saveBeforeReload === saveInPlace) saveBeforeReload = null;
      for (const settle of saveWaiters.splice(0)) settle();
      for (const t of installedTimers) clearTimeout(t);
      if (limitsTick) { clearTimeout(limitsTick); limitsTick = null; }
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('pageshow', onDiagnosticsPageShow);
      unsubscribeDiagnostics();
      recorder.dispose();
      // Close the refresh timer so it cannot outlive this app.
      found?.close();
      found = null;
      dispatch({ kind: 'found-closed' });
      residentHistory?.window.close();
      residentHistory = null;
      dictation.dispose();
      clearEditor(root);
      conn.dispose();
      viewportLock.close();
    },
  };
}

/** Establish device-level push. Session notify state selects ordinary
 * alerts, but trace-store failure alerts every subscribed device.
 * Return false on failure so the caller can show unavailable capability. */
async function subscribePush(conn: Conn): Promise<boolean> {
  if (!('serviceWorker' in navigator) || !('PushManager' in window)) return false;
  try {
    const reg = await navigator.serviceWorker.register('/sw.js', { type: 'module' });
    const existing = await reg.pushManager.getSubscription();
    const sub = existing ?? await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: await vapidKey() });
    conn.setPushSubscription(JSON.stringify(sub));
    return true;
  } catch {
    return false;
  }
}

async function vapidKey(): Promise<Uint8Array> {
  const b64u = (await (await fetch('/vapid-pub.txt')).text()).trim();
  const b64 = b64u.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((b64u.length + 3) % 4);
  return Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
}

// Expose import-time startup so consumers can await pending DOM and
// IndexedDB work before tearing down their environment.
export const initialStartup = main();
