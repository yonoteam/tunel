import type { ConnEvent } from '../conn.js';
import type { AppState, Effect, Transition } from './types.js';
import { launchOutcome, type LaunchEvent } from './launch-outcome.js';
import { initialLink, status as linkStatus, heartbeatLost, heartbeatOk } from './link.js';
import { initialErrors, raise as raiseError, clear as clearError } from './errors.js';
import { initialActivity, applySnapshot, setNotice, clearNotice } from './activity.js';
import {
  initialNavigation, openSession, back as navBack, openBrowser, listing, browseError, browseNotice,
  openSpawnedPane, openSpawnedChild, showConversationPane, reconcileSpawnedNavigation, openFound,
  fileListing, fileWindow, readUnanswered, filesError, readWindow, readJump, readReleased,
  previewReady, previewUnanswered,
  reopenApp, appReady, appRefused, appBoundaryRefused, appUnanswered, appOpenSent,
  openSettings, closeSettings,
} from './navigation.js';
import { initialTrace, gapSeen, gapClosed, clearGap, noteHarnessModel, foldProjection } from './trace.js';
import { initialChat, ack as ackChat, receiptOverdue } from './chat.js';
import {
  compactEvent, harnessModelEvent, initialLifecycle, stopEvent, resumeEvent, retireSuccessfulResumes,
  nativeCancellationEvent, launchRequested, launchSettled,
} from './lifecycle.js';
import { reportedHarnessModel } from './harness-model.js';
import { directChildren, groupWorkspaces, unidentifiedOwnerOf } from './workspaces.js';
import { initialApprovals, decided as approvalDecided } from './approvals.js';
import {
  initialRemoval, forgetEvent, retireIfGone, onLinkLost, retireFeedback, canRemoveConversation,
  confirm as confirmForget, requestForget,
} from './removal.js';
import { initialAlerts, applyNotifyState } from './alerts.js';
import { initialRefusals, isRefusalFrame, noteRefusal, refusalReason } from './refusals.js';
import {
  initialDeploy, cardReceived, resultReceived, fingerprintReceived, enrollUnanswered, KEY_MISMATCH,
  KEY_NOT_CREATED, ENROLL_FINGERPRINT_TIMEOUT_MS, enrollSubmitted, resendSubmitted, enrollCurrent,
  enrollExpired, enrollProgressed, enrollKeySaved, enrollSent, enrollUnsent, enrollFailed,
} from './deploy.js';
import { initialRoot, rootCardReceived, rootResultReceived, rootNotSent, rootUnanswered } from './root.js';
import {
  initialDevices, devicesListed, revokeAcked, revokeUnanswered, renameRefused, revokeAsked, devicesAskSent,
} from './devices.js';
import { initialLimits, limitsAnswered, limitsRefused, limitsUnanswered, limitsAskSent } from './limits.js';
import {
  initialBulkRemoval, leaveBulkSelection, reconcileBulkSelection,
  beginBulkRequest, settleBulkRequest, isBulkRemovalEligible, removalClosure,
} from './bulk-removal.js';
import {
  advanceTreeRemoval, cancelTreeRemoval, generationStillValid, revalidateTreeRemoval,
  treeRemovalRootsStillEligible, beginTreeRemoval, needsTreeRemoval, prepareTreeRemovalSend,
} from './tree-removal.js';
import {
  generationChanged, initialFinished, linkLost as finishedLinkLost, pageArrived, removed as finishedRemoved,
  retainUncertain, rowsById, rowsUnion, startIds, startWalk, timedOut as finishedTimedOut,
  topLevelGone, topLevelId, type FinishedAsk,
} from './finished.js';
import { launchModelsAsked, launchModelsSettled } from './launch-models.js';
import { initialPathLinks, pathRequested, pathAnswered, pathUnsent } from './path-links.js';
import {
  foundAskOpened, foundAsked, foundHistoryWanted, foundReset, foundAnswered, foundUnanswered,
} from './found-follow.js';
import type { FoundCursorKind } from '../conn.js';
import type { LaunchRow } from '../views/types.js';

/** The handler-originated events, the ones that fan out across slices.
 *  `ConnEvent` alone cannot carry the fan-out table: four of the fan-outs
 *  start in the view, not on the wire. A handler that touches one slice only
 *  (`onBrowse`, `onStop`, `onApproval`, …) still calls its owner directly —
 *  what earns an event here is spanning two slices, so that "every fan-out
 *  is implemented in this module and nowhere else" is true as written rather
 *  than true of the ones somebody remembered to list. */
export type UiEvent =
  | { kind: 'ui-open-session'; modelId: string }
  | { kind: 'ui-open-spawned-pane'; ownerId: string }
  | { kind: 'ui-open-spawned-child'; parentId: string; childId: string }
  | { kind: 'ui-list-finished-children'; parentId: string; topId: string; after?: string }
  | { kind: 'ui-open-found'; ownerId: string; foundId: string }
  | { kind: 'ui-show-conversation-pane'; ownerId: string }
  | { kind: 'ui-open-browser' }
  | { kind: 'ui-back' }
  // The removal sheet opened for a resident, or closed with `null`.
  | { kind: 'ui-confirm-forget'; modelId: string | null }
  // Remove tapped on the sheet. `forgetPending` is the connection's answer to
  // whether a single forget for this resident is still out: that request is
  // not recorded in the model, so the shell asks and passes the answer along.
  | { kind: 'ui-forget'; modelId: string; forgetPending: boolean }
  // `name` is what the launch goes by — typed, or predicted for an empty
  // field — so its refusal can name the resident; `null` where neither is
  // known.
  | { kind: 'ui-launch'; nonce: string; name: string | null }
  // The reader's two asks. Both touch `navigation` alone, so neither is here
  // for the fan-out rule above: they are here as a pair because what separates
  // them is invisible at a call site that has only one of them. A
  // `read-window` continues the span and its answer must abut it; a
  // `read-jump` goes somewhere else in the file and empties the span first, or
  // the answer is discarded as a piece of no span and the rail moves nothing.
  // Written side by side, in one place, that difference is the first thing an
  // implementer reads.
  | { kind: 'read-window'; modelId: string; path: string; offset: number }
  | { kind: 'read-jump'; modelId: string; path: string; offset: number }
  // The found conversation's reader reached the top, or the bottom. The
  // screen sends these only past its own checks (its pages, its timer);
  // what the model decides is whether an ask is out.
  | { kind: 'ui-found-earlier'; foundId: string }
  | { kind: 'ui-found-latest'; foundId: string }
  // Settings opened: the listing and the weekly limits are asked for on the
  // way in, every time, because neither answer is kept anywhere. Closing it
  // forgets whatever the link still owed it.
  | { kind: 'ui-open-settings' }
  | { kind: 'ui-close-settings' }
  // "Check again" on the Weekly limits group.
  | { kind: 'ui-check-limits' }
  // The enrolment ceremony's two starts: a chosen PIN submitted, and the
  // stored key sent again. Each is a new attempt, and each is refused while
  // an attempt is already in flight.
  | { kind: 'ui-deploy-enroll' }
  | { kind: 'ui-deploy-resend' };
/** What the shell reports about a request it performed: the outcome of an
 *  effect that the connection itself does not track, such as a deadline the
 *  app keeps on its own. */
export type RequestEvent =
  // No `chat_ack` arrived for this send within `CHAT_RECEIPT_TIMEOUT_MS`.
  | { kind: 'chat-receipt-overdue'; nonce: string }
  // A harness row was chosen on the launch screen and its model list asked
  // for; `nonce` is `null` when there was no link to ask on.
  | { kind: 'launch-models-asked'; row: LaunchRow; nonce: string | null }
  // A path-link request is about to be sent: the batch the drawn-message
  // cache offered, under a nonce the shell minted.
  | { kind: 'path-request'; modelId: string; nonce: string; candidates: readonly string[];
      messages: ReadonlyMap<number, readonly string[]> }
  // That request never left: no link, or the connection refused it.
  | { kind: 'path-request-unsent'; nonce: string }
  // A found conversation's screen was made, or made afresh for a row that came
  // back: its ask state starts over, so no answer to an earlier open lands.
  | { kind: 'found-opened'; foundId: string }
  // The found conversation's screen was closed.
  | { kind: 'found-closed' }
  // The found screen sent an ask; `nonce` is `null` when nothing went out.
  | { kind: 'found-asked'; foundId: string; cursorKind: FoundCursorKind; nonce: string | null }
  // The enrolment ceremony's steps, each naming the attempt it belongs to.
  // Only the current attempt's, while it is in flight, change anything.
  // The wrap advanced:
  | { kind: 'enroll-progress'; attempt: number; fraction: number }
  // The new key is wrapped and saved; it is sent next.
  | { kind: 'enroll-key-saved'; attempt: number; publicHex: string; fingerprint: string }
  // Generating, wrapping or saving the key failed.
  | { kind: 'enroll-key-failed'; attempt: number }
  // `deploy_enroll` went out under `nonce`.
  | { kind: 'enroll-sent'; attempt: number; nonce: string }
  // It could not go out: the link is down.
  | { kind: 'enroll-unsent'; attempt: number }
  // Nothing echoed it within `ENROLL_FINGERPRINT_TIMEOUT_MS`.
  | { kind: 'enroll-expired'; attempt: number }
  // Whether Settings' listing ask, or its limits check, went out.
  | { kind: 'devices-ask-sent'; sent: boolean }
  | { kind: 'limits-ask-sent'; sent: boolean }
  // A revoke slide's signed frame went out under `nonce`. Recorded in the
  // same tick as the send, so the row is waiting before it can be slid again.
  | { kind: 'revoke-sent'; deviceId: string; nonce: string }
  // An app open went out under `nonce` for the app screen `screen`; its
  // answer is matched against the newest send's nonce alone.
  | { kind: 'app-open-sent'; screen: string; nonce: string };
export type AppEvent = ConnEvent | UiEvent | RequestEvent;

function projectionOwnerIds(trace: AppState['trace']): ReadonlySet<string> {
  return trace.unidentifiedOwners;
}

export const initialState: AppState = {
  link: initialLink,
  errors: initialErrors,
  activity: initialActivity,
  finished: initialFinished,
  navigation: initialNavigation,
  trace: initialTrace,
  chat: initialChat,
  lifecycle: initialLifecycle,
  approvals: initialApprovals,
  removal: initialRemoval,
  alerts: initialAlerts,
  refusals: initialRefusals,
  deploy: initialDeploy,
  root: initialRoot,
  devices: initialDevices,
  bulkRemoval: initialBulkRemoval,
  limits: initialLimits,
  pendingBulkRemovalIds: new Map(),
  pendingHeaderRemovalIds: new Map(),
  launchModels: null,
  pathLinks: initialPathLinks,
  foundAsk: null,
};

/** Whether a signed tree or bulk removal naming `modelId` is still out. The
 *  model records the ids of each such request from its `pending` event until
 *  its answer or deadline, whichever screen is open, so this is what keeps a
 *  reopened sheet or a second tap from signing a second removal for a
 *  resident the first one is very likely removing. */
export function removalPending(s: AppState, modelId: string): boolean {
  for (const ids of s.pendingHeaderRemovalIds.values()) if (ids.includes(modelId)) return true;
  for (const ids of s.pendingBulkRemovalIds.values()) if (ids.includes(modelId)) return true;
  return false;
}

function allRows(s: AppState) {
  return rowsUnion(s.activity.models, s.finished);
}

function askEffects(asks: readonly FinishedAsk[]): Effect[] {
  return asks.map((ask) => ask.kind === 'list'
    ? { kind: 'send-finished-list' as const, parentId: ask.parentId, topId: ask.topId,
        ...(ask.after !== undefined ? { after: ask.after } : {}) }
    : { kind: 'send-finished-ids' as const, topId: ask.topId, ids: ask.ids });
}

function idsAsk(
  finished: AppState['finished'], topId: string, ids: readonly string[],
): Effect[] {
  const needed = ids.filter((id) => ![...finished.requests.values()].some((request) =>
    request.kind === 'ids' && request.topId === topId && request.ids.includes(id)));
  return needed.length === 0 ? [] : [{ kind: 'send-finished-ids', topId, ids: needed }];
}

/** The header sheet after its tree changed. Ending a tree closes only the
 * sheet that tree belongs to; a sheet open for any other resident, or one
 * with no tree at all, is left where it is. */
function sheetAfterTree(
  before: AppState['removal']['tree'], after: AppState['removal']['tree'], confirming: string | null,
): string | null {
  if (after.tree !== undefined || confirming === null) return confirming;
  return before.tree?.roots.includes(confirming) === true ? null : confirming;
}

function knownRemovalTops(s: AppState, ids: readonly string[]): string[] {
  const rows = allRows(s);
  return [...new Set(ids.map((id) => topLevelId(rows, id))
    .filter((id): id is string => id !== undefined))];
}

/** Retains only the open route rows missing from the authoritative map, then
 * asks for them by id. This is the one exception to discarding fetched rows:
 * the retained copies say unknown and exist only to keep Back ancestry. */
function retainOpenRoute(
  s: AppState, finished: AppState['finished'], sourceRows: readonly import('./types.js').ActivityRow[],
): { finished: AppState['finished']; effects: Effect[] } {
  const open = s.navigation.openModel;
  if (open === null) return { finished, effects: [] };
  const mapIds = new Set(s.activity.models.map((row) => row.id));
  // An authoritative forget answer is stronger than the open route's stale
  // copy. The following map snapshot is the expected confirmation of that
  // removal, not uncertainty that should put the row back and refetch it.
  const forgotten = s.removal.forget?.state === 'acknowledged'
    && s.removal.forget.result === 'forgotten' ? s.removal.forget.modelId : undefined;
  const wanted = [...s.navigation.spawnedStack, open]
    .filter((id) => !mapIds.has(id) && id !== forgotten);
  if (wanted.length === 0) return { finished, effects: [] };
  const topId = topLevelId(sourceRows, open)
    ?? finished.topById.get(open)
    ?? s.navigation.spawnedStack[0]
    ?? open;
  const currentTop = new Set(s.activity.models
    .filter((row) => row.parent_id === undefined).map((row) => row.id));
  if (!currentTop.has(topId)) return { finished, effects: [] };
  const retained = retainUncertain(finished, sourceRows, wanted, topId);
  const held = wanted.filter((id) => retained.rows.has(id));
  return {
    finished: retained,
    effects: idsAsk(retained, topId, held),
  };
}

/** The widest fan-out in the app: one launch event reaches `activity` (the
 *  notice), `navigation` and `trace` (the screen it opens and the gap that
 *  belongs to the route being left), and `lifecycle` (the nonce it settles).
 *  Shared by the pending event a send raises synchronously and by every
 *  terminal event that arrives later. */
function applyLaunch(s: AppState, e: LaunchEvent): Transition<AppState> {
  const action = launchOutcome({
    browsing: s.navigation.browsing !== null,
    pendingNonce: s.lifecycle.pendingLaunchNonce,
    pendingName: s.lifecycle.pendingLaunchName,
  }, e);
  const effects: Effect[] = [];
  let n = s;
  if (action.clearsNotice) n = { ...n, activity: clearNotice(n.activity).state };
  // Over the browse screen the progress word replaces the last attempt's line;
  // a success navigates away from that screen, so it needs no clearing.
  if (action.progress !== undefined) {
    n = { ...n, navigation: browseNotice(n.navigation, action.progress).state };
  }
  if (action.notice !== undefined) {
    n = { ...n, activity: setNotice(n.activity, { text: action.notice, key: e.nonce }).state };
  }
  if (action.openModel) {
    // The resident can emit trace frames before its launch acknowledgement
    // reaches this subscriber, so `openSession`'s effect includes the stream
    // from its beginning.
    const t = openSession(n.navigation, action.openModel);
    n = { ...n, navigation: t.state, trace: clearGap(n.trace) };
    effects.push(...t.effects);
  } else if (action.notice !== undefined) {
    // Says the same sentence over the browse screen the launch was asked for
    // from, if it is still open; `browseNotice` is a no-op when it is not.
    n = { ...n, navigation: browseNotice(n.navigation, action.notice).state };
  }
  // A terminal event clears only the current nonce it actually settles.
  if (action.terminal) n = { ...n, lifecycle: launchSettled(n.lifecycle) };
  return { state: n, effects };
}

/** The other rule no single owner can hold: an invalid activity snapshot, an
 *  invalid notify snapshot *or* an unreadable refusal raises the visible
 *  frame-error flag, and a valid one of any of them clears it. The reader has
 *  already parsed the body and knows why it was rejected, so its ready-made
 *  message is recovered from its effects rather than reconstructed — or
 *  re-parsed for — here. */
function snapshotError(
  s: AppState, snap: { ok: boolean; effects: Effect[] }, fallback: string,
): Transition<AppState> {
  const reported = snap.effects.find(
    (eff): eff is Extract<Effect, { kind: 'report-error' }> => eff.kind === 'report-error')?.message;
  const t = snap.ok ? clearError(s.errors) : raiseError(s.errors, reported ?? fallback);
  return { state: { ...s, errors: t.state }, effects: t.effects };
}

/**
 * Routes an event to its owner, and is the only place a cross-slice fan-out
 * lives. Everything else in the model touches one slice; if a rule spans two,
 * it is written here or it is not written at all.
 */
export function apply(s: AppState, e: AppEvent): Transition<AppState> {
  switch (e.kind) {
    case 'chat-receipt-overdue':
      return { state: { ...s, chat: receiptOverdue(s.chat, e.nonce) }, effects: [] };
    case 'status': {
      // A lost live link disarms irreversible controls so reconnecting cannot
      // restore a confirmation without a new user action. `heartbeat-lost`
      // below is the same rule's second trigger — losing either of the two
      // leaves the protection half-applied.
      const link = linkStatus(s.link, e.state);
      const lost = s.link.connState === 'live' && e.state !== 'live' ? onLinkLost(s.removal) : null;
      const connectionLost = s.link.connState === 'live' && e.state !== 'live';
      const beforeRows = allRows(s);
      let finished = connectionLost ? finishedLinkLost(s.finished) : s.finished;
      const retained = connectionLost ? retainOpenRoute(s, finished, beforeRows) : null;
      if (retained) finished = retained.finished;
      // The link coming back reopens an app on screen, keeping its screen:
      // the app may have been stopped while the link was down, and the answer
      // says whether the frame must reload.
      const back = s.link.connState !== 'live' && e.state === 'live' && s.navigation.app
        ? reopenApp(s.navigation) : null;
      const reconnectAsks: Effect[] = [];
      // What Settings could not ask while the link was down, asked now if
      // Settings is still open, and forgotten if it is not.
      let devices = s.devices;
      let limits = s.limits;
      if (e.state === 'live') {
        if (s.navigation.settings) {
          if (s.devices.owed) reconnectAsks.push({ kind: 'send-list-devices' });
          if (s.limits.owed) reconnectAsks.push({ kind: 'send-usage-limits' });
        } else {
          if (s.devices.owed) devices = { ...s.devices, owed: false };
          if (s.limits.owed) limits = { ...s.limits, owed: false };
        }
      }
      if (s.link.connState !== 'live' && e.state === 'live') {
        const byTop = new Map<string, string[]>();
        for (const id of finished.uncertain) {
          const top = finished.topById.get(id) ?? id;
          byTop.set(top, [...(byTop.get(top) ?? []), id]);
        }
        for (const [topId, ids] of byTop) reconnectAsks.push(...idsAsk(finished, topId, ids));
      }
      return {
        state: {
          ...s, link: link.state, removal: lost ? lost.state : s.removal,
          bulkRemoval: connectionLost ? cancelTreeRemoval(s.bulkRemoval).state : s.bulkRemoval,
          navigation: back ? back.state : s.navigation, finished, devices, limits,
        },
        effects: [...link.effects, ...(lost?.effects ?? []), ...(back?.effects ?? []),
          ...reconnectAsks],
      };
    }
    case 'heartbeat-lost': {
      const link = heartbeatLost(s.link);
      const lost = onLinkLost(s.removal);
      const retained = retainOpenRoute(s, finishedLinkLost(s.finished), allRows(s));
      return {
        state: { ...s, link: link.state, removal: lost.state, finished: retained.finished,
          bulkRemoval: cancelTreeRemoval(s.bulkRemoval).state },
        effects: [...link.effects, ...lost.effects],
      };
    }
    case 'heartbeat-ok': {
      const t = heartbeatOk(s.link);
      const byTop = new Map<string, string[]>();
      for (const id of s.finished.uncertain) {
        const top = s.finished.topById.get(id) ?? id;
        byTop.set(top, [...(byTop.get(top) ?? []), id]);
      }
      const asks: Effect[] = [];
      for (const [topId, ids] of byTop) asks.push(...idsAsk(s.finished, topId, ids));
      return { state: { ...s, link: t.state }, effects: [...t.effects, ...asks] };
    }
    case 'frame': {
      const f = e.frame;
      // Live and replayed `chat_ack` frames share one owner, and the harness
      // model is captured on the way past whichever path it arrives on.
      const projection = foldProjection(s.trace, {
        channel: f.channel, revision: f.seq, type: f.type, body: f.body,
      });
      let n: AppState = { ...s, chat: ackChat(s.chat, f), trace: noteHarnessModel(projection, f.channel, f.body) };
      const effects: Effect[] = [];
      if (f.channel === 'control' && f.type === 'models') {
        const beforeRows = allRows(n);
        const snap = applySnapshot(n.activity, f.body);
        n = { ...n, activity: snap.state };
        if (snap.ok) {
          let finished = n.finished;
          const currentTop = new Set(n.activity.models.filter((row) => row.parent_id === undefined)
            .map((row) => row.id));
          const trackedTop = new Set([
            ...finished.generations.keys(),
            ...finished.topById.values(),
            ...[...finished.walks.values()].map((walk) => walk.topId),
            ...[...finished.requests.values()].map((request) => request.topId),
          ]);
          for (const topId of trackedTop) {
            if (!currentTop.has(topId)) finished = topLevelGone(finished, topId);
          }
          const changedTop = new Set<string>();
          for (const row of n.activity.models) {
            if (row.parent_id !== undefined) continue;
            const generation = row.finishedGeneration ?? '';
            const previous = finished.generations.get(row.id);
            finished = generationChanged(finished, row.id, generation);
            if (previous !== undefined && previous !== generation) changedTop.add(row.id);
          }
          for (const topId of changedTop) {
            const generation = finished.generations.get(topId) ?? '';
            const headerTouches = n.removal.tree.tree?.pending.some((entry) => entry.topId === topId)
              || n.removal.tree.tree?.generations.has(topId) === true;
            const landingTouches = n.bulkRemoval.tree?.pending.some((entry) => entry.topId === topId)
              || n.bulkRemoval.tree?.generations.has(topId) === true;
            if (headerTouches) {
              const tree = generationStillValid(n.removal.tree, topId, generation);
              n = { ...n, removal: {
                ...n.removal,
                tree,
                confirming: sheetAfterTree(n.removal.tree, tree, n.removal.confirming),
              } };
            }
            if (landingTouches) n = { ...n,
              bulkRemoval: generationStillValid(n.bulkRemoval, topId, generation) };
          }
          n = { ...n, finished };
          const retained = retainOpenRoute(n, n.finished, beforeRows);
          n = { ...n, finished: retained.finished };
          effects.push(...retained.effects);
          const openTop = n.navigation.openModel === null ? undefined
            : topLevelId(beforeRows, n.navigation.openModel);
          if (n.navigation.conversationPane === 'spawned' && n.navigation.openModel !== null
            && openTop !== undefined && changedTop.has(openTop)) {
            effects.push({ kind: 'send-finished-list', parentId: n.navigation.openModel,
              topId: openTop });
          }
          const rows = allRows(n);
          n = { ...n, navigation: reconcileSpawnedNavigation(
            n.navigation, rows, projectionOwnerIds(n.trace),
          ) };
          n = { ...n, lifecycle: retireSuccessfulResumes(n.lifecycle) };
          n = { ...n, bulkRemoval: reconcileBulkSelection(n.bulkRemoval, rows) };
          const headerTree = revalidateTreeRemoval(
            n.removal.tree, rows, (root, all) => canRemoveConversation(root, all),
          ).state;
          const landingTree = revalidateTreeRemoval(
            n.bulkRemoval, rows,
            (root, all) => n.bulkRemoval.scope !== undefined
              && isBulkRemovalEligible(root, n.bulkRemoval.scope, all),
          ).state;
          n = { ...n,
            removal: { ...n.removal, tree: headerTree,
              confirming: sheetAfterTree(n.removal.tree, headerTree, n.removal.confirming) },
            bulkRemoval: landingTree,
          };
        }
        // Removal feedback bridges the acknowledgement-to-map delay and
        // retires when the authoritative row disappears.
        if (snap.ok) n = { ...n, removal: retireIfGone(n.removal, allRows(n)) };
        const flag = snapshotError(n, snap, 'the session list could not be read');
        n = flag.state; effects.push(...flag.effects);
      }
      // Applied only from this live path: `notify_state` has no usable
      // sequence, so a replayed copy cannot be the latest authoritative set.
      if (f.channel === 'control' && f.type === 'notify_state') {
        const snap = applyNotifyState(n.alerts, f.body);
        n = { ...n, alerts: snap.state };
        const flag = snapshotError(n, snap, "this device's alerts could not be read");
        n = flag.state; effects.push(...flag.effects);
      }
      // A command the server turned away that had no conversation to appear
      // in: a malformed `launch` names no session, and a refusal will not mint
      // a trace channel out of an id a sender chose, so neither has a trace to
      // ride. They travel on `control` and collect at the top of the session
      // list. A refusal that *did* name a session is a record in that
      // session's trace and never reaches here — `isRefusalFrame` matches the
      // channel as well as the kind, so one refusal cannot be shown twice.
      //
      // Live path only, like `notify_state` above and for a related reason:
      // this is a running collection rather than a snapshot, so replaying a
      // stored copy on every reconnect would show the same refusal again as
      // though it had just happened.
      // A refused root answer while a root card is waiting is drawn on that
      // card, as "The root command was not sent." on the device that sent it,
      // and nowhere else: the landing's generic line would be a second message
      // about the same tap. With no card held it is an ordinary homeless
      // refusal.
      const rootCardWaiting = n.root.card !== null && n.root.result === null;
      if (isRefusalFrame(f) && !(rootCardWaiting
        && (f.body as { command?: unknown } | null)?.command === 'root_response')) {
        const noted = noteRefusal(n.refusals, f.body, f.ts);
        n = { ...n, refusals: noted.state };
        const flag = snapshotError(n, noted, 'a refused command could not be read');
        n = flag.state; effects.push(...flag.effects);
        // A refused usage check also ends the Weekly limits group's wait, in
        // the same words the landing uses for the reason.
        const { command, because } = (f.body ?? {}) as { command?: unknown; because?: unknown };
        const sentence = typeof because === 'string' ? refusalReason(because) : undefined;
        if (noted.ok && command === 'usage_limits' && sentence !== undefined) {
          const t = limitsRefused(n.limits, sentence);
          n = { ...n, limits: t.state }; effects.push(...t.effects);
        }
      }
      // The deploy overlay's own two published kinds, on `update` rather than
      // `control`. Applied regardless of which screen navigation is showing —
      // the overlay is drawn only over the session list, but the record of a
      // staged build must not be lost because the operator happened to have a
      // conversation open when it arrived; the state is there, waiting, the
      // next time the list is on screen.
      if (f.channel === 'update' && f.type === 'deploy_card') {
        const snap = cardReceived(n.deploy, f.body);
        n = { ...n, deploy: snap.state };
        effects.push(...snap.effects);
      }
      if (f.channel === 'update' && f.type === 'deploy_result') {
        const snap = resultReceived(n.deploy, f.body);
        n = { ...n, deploy: snap.state };
        effects.push(...snap.effects);
      }
      // The root card's two kinds, on the same channel and under the same
      // rule: held whatever screen is showing, drawn on the landing.
      if (f.channel === 'update' && f.type === 'root_card') {
        const snap = rootCardReceived(n.root, f.body);
        n = { ...n, root: snap.state };
        effects.push(...snap.effects);
      }
      if (f.channel === 'update' && f.type === 'root_result') {
        const snap = rootResultReceived(n.root, f.body);
        n = { ...n, root: snap.state };
        effects.push(...snap.effects);
      }
      return { state: n, effects };
    }
    case 'deploy-fingerprint': {
      const deploy = fingerprintReceived(s.deploy, e.fingerprint, e.nonce);
      const echoed = s.deploy.keyStage !== 'unconfirmed' && deploy.keyStage === 'unconfirmed'
        && deploy.keyPublicHex !== null;
      const mismatched = deploy.enrollError === KEY_MISMATCH && s.deploy.enrollError !== KEY_MISMATCH
        && s.deploy.keyPublicHex !== null;
      return {
        state: { ...s, deploy },
        effects: echoed ? [{ kind: 'mark-deploy-key-sent', publicHex: deploy.keyPublicHex! }]
          : mismatched ? [{ kind: 'forget-deploy-key', publicHex: s.deploy.keyPublicHex! }] : [],
      };
    }
    case 'deploy-enroll-unanswered':
      return { state: { ...s, deploy: enrollUnanswered(s.deploy, e.nonce) }, effects: [] };
    case 'ui-deploy-enroll': {
      const deploy = enrollSubmitted(s.deploy);
      return { state: deploy === s.deploy ? s : { ...s, deploy }, effects: [] };
    }
    case 'ui-deploy-resend': {
      const deploy = resendSubmitted(s.deploy);
      if (deploy === s.deploy) return { state: s, effects: [] };
      return {
        state: { ...s, deploy },
        effects: [{ kind: 'send-deploy-enroll', attempt: deploy.enrollAttempt, publicHex: deploy.keyPublicHex! }],
      };
    }
    case 'enroll-progress':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollProgressed(s.deploy, e.fraction) }, effects: [] };
    case 'enroll-key-saved':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return {
        state: { ...s, deploy: enrollKeySaved(s.deploy, { publicHex: e.publicHex, fingerprint: e.fingerprint }) },
        effects: [{ kind: 'send-deploy-enroll', attempt: e.attempt, publicHex: e.publicHex }],
      };
    case 'enroll-key-failed':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollFailed(s.deploy, KEY_NOT_CREATED) }, effects: [] };
    case 'enroll-sent':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return {
        state: { ...s, deploy: enrollSent(s.deploy, e.nonce) },
        effects: [{ kind: 'expire-enroll', attempt: e.attempt, after_ms: ENROLL_FINGERPRINT_TIMEOUT_MS }],
      };
    case 'enroll-unsent':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollUnsent(s.deploy) }, effects: [] };
    case 'enroll-expired': {
      const deploy = enrollExpired(s.deploy, e.attempt);
      return { state: deploy === s.deploy ? s : { ...s, deploy }, effects: [] };
    }
    case 'root-not-sent':
      return { state: { ...s, root: rootNotSent(s.root, e.requestId, e.nonce) }, effects: [] };
    case 'root-unanswered':
      return { state: { ...s, root: rootUnanswered(s.root, e.requestId) }, effects: [] };
    case 'history': {
      // History is paginated, so `gap-closed` owns the marker. Apply
      // replay-safe chat acknowledgements here, but keep snapshots on the
      // live path only. The frames themselves go to the trace cache, which
      // stays outside the model — `app.ts` appends them.
      let chat = s.chat;
      let trace = s.trace;
      for (const f of e.frames) {
        chat = ackChat(chat, f);
        trace = noteHarnessModel(foldProjection(trace, {
          channel: f.channel, revision: f.seq, type: f.type, body: f.body,
        }), f.channel, f.body);
      }
      return { state: { ...s, chat, trace }, effects: [] };
    }
    case 'gap': {
      const t = gapSeen(s.trace, { channel: e.channel, from: e.from, to: e.to, count: e.count });
      return { state: { ...s, trace: t.state }, effects: t.effects };
    }
    case 'gap-closed':
      return { state: { ...s, trace: gapClosed(s.trace, e.channel) }, effects: [] };
    case 'stop':
      return { state: { ...s, lifecycle: stopEvent(s.lifecycle, e) }, effects: [] };
    case 'resume':
      return { state: { ...s, lifecycle: resumeEvent(s.lifecycle, e) }, effects: [] };
    case 'compact':
      return { state: { ...s, lifecycle: compactEvent(s.lifecycle, e) }, effects: [] };
    case 'harness-model': {
      // Spans two slices, which is what earns an arm here rather than a call
      // from the handler: the outcome belongs to `lifecycle`, but what the
      // resident was reported to be running at the moment of the tap has to be
      // read from the activity row and the trace capture — and read *now*,
      // synchronously with the send, because the arrow's whole rule is that it
      // clears when that value changes. A later read would be reading a value
      // that may already have moved.
      const row = allRows(s).find((m) => m.id === e.modelId);
      const reported = reportedHarnessModel(row, s.trace.harnessModels, e.modelId);
      return {
        state: { ...s, lifecycle: harnessModelEvent(s.lifecycle, e, reported) },
        effects: [],
      };
    }
    case 'native-cancel': {
      const row = allRows(s).find((model) => model.id === e.modelId);
      const generation = row?.execution_kind === 'native' ? row.native_generation : undefined;
      return {
        state: { ...s, lifecycle: nativeCancellationEvent(s.lifecycle, e, generation) },
        effects: [],
      };
    }
    case 'approval':
      return { state: { ...s, approvals: approvalDecided(s.approvals, e) }, effects: [] };
    case 'forget': {
      // A session that is gone leaves nothing behind naming it. This spans two
      // owners — the removal slice's outcome and the explorer's remembered
      // location — which is why it is here and not in `removal.ts`, and it
      // waits for the *acknowledged* removal rather than acting on the ask: a
      // forget refused because the resident is still running has removed
      // nothing, and dropping the location on it would send the operator back
      // to a session's root for no reason.
      const gone = e.state === 'acknowledged' && e.result === 'forgotten';
      // The ask's nonce rides its outcome: a dismissed red line is remembered
      // per ask, so the next refusal for the same session is still shown.
      const removal = forgetEvent(s.removal, e);
      const finished = gone
        ? finishedRemoved(s.finished, [e.modelId], knownRemovalTops(s, [e.modelId]))
        : s.finished;
      return {
        state: { ...s, finished,
          removal: removal.forget ? { ...removal, forget: { ...removal.forget, nonce: e.nonce } } : removal },
        effects: gone ? [{ kind: 'forget-explorer-location', modelId: e.modelId }] : [],
      };
    }
    case 'forget-many': {
      const sameIds = (left: ReadonlySet<string>, right: readonly string[]) =>
        left.size === right.length && right.every((id) => left.has(id));
      const eventIds = e.modelIds ?? (s.removal.tree.confirming
        ? [...s.removal.tree.selected] : [...s.bulkRemoval.selected]);
      const headerPending = e.state === 'pending' && s.removal.tree.confirming
        && sameIds(s.removal.tree.selected, eventIds);
      const landingPending = e.state === 'pending' && !headerPending && s.bulkRemoval.confirming
        && sameIds(s.bulkRemoval.selected, eventIds);
      const headerOutstanding = s.removal.tree.request;
      const landingOutstanding = s.bulkRemoval.request;
      let headerTree = e.state === 'pending'
        ? (headerPending ? beginBulkRequest(s.removal.tree, e.nonce) : s.removal.tree)
        : settleBulkRequest(s.removal.tree, e.nonce, e.state, e.results ?? []);
      const bulkRemoval = e.state === 'pending'
        ? (landingPending ? beginBulkRequest(s.bulkRemoval, e.nonce) : s.bulkRemoval)
        : settleBulkRequest(s.bulkRemoval, e.nonce, e.state, e.results ?? []);
      // The walk is gone once the link drops, but the request it signed keeps
      // its root, so the answer that settles it still reaches the sheet.
      const headerRoot = headerTree.tree?.roots[0] ?? headerOutstanding?.roots?.[0];
      const headerResult = e.state === 'acknowledged' && headerOutstanding?.nonce === e.nonce
        && headerRoot !== undefined
        ? e.results?.find((result) => result.model_id === headerRoot)?.result : undefined;
      if (e.state !== 'pending' && headerOutstanding?.nonce === e.nonce
        && headerResult !== 'forgotten') {
        headerTree = { ...headerTree, confirming: true };
      }
      const headerEvent = headerRoot !== undefined && (headerPending
          || headerOutstanding?.nonce === e.nonce)
        ? { kind: 'forget' as const, modelId: headerRoot, nonce: e.nonce, state: e.state,
            ...(headerResult !== undefined ? { result: headerResult } : {}) }
        : undefined;
      // The request stays correlated whichever sheet is open, but its outcome
      // is shown, and may close a sheet, only while no other resident's
      // confirmation is up.
      const otherSheet = s.removal.confirming !== null && s.removal.confirming !== headerRoot;
      const removal = headerEvent === undefined || otherSheet ? { ...s.removal, tree: headerTree }
        : forgetEvent({ ...s.removal, tree: headerTree }, headerEvent);
      const outstanding = landingOutstanding;
      const activeIds = outstanding?.nonce === e.nonce && outstanding.state === 'pending'
        ? outstanding.modelIds : undefined;
      const capturedIds = s.pendingBulkRemovalIds.get(e.nonce);
      const expected = new Set(activeIds ?? capturedIds ?? []);
      const correlated = expected.size > 0;
      const pendingBulkRemovalIds = new Map(s.pendingBulkRemovalIds);
      if (e.state === 'pending' && bulkRemoval.request?.nonce === e.nonce
        && bulkRemoval.request.state === 'pending') {
        pendingBulkRemovalIds.set(e.nonce, bulkRemoval.request.modelIds);
      } else if (e.state !== 'pending') {
        pendingBulkRemovalIds.delete(e.nonce);
      }
      const pendingHeaderRemovalIds = new Map(s.pendingHeaderRemovalIds);
      if (e.state === 'pending' && headerPending && headerTree.request?.state === 'pending') {
        pendingHeaderRemovalIds.set(e.nonce, headerTree.request.modelIds);
      } else if (e.state !== 'pending') pendingHeaderRemovalIds.delete(e.nonce);
      const headerExpected = new Set(headerOutstanding?.nonce === e.nonce
        ? headerOutstanding.modelIds : s.pendingHeaderRemovalIds.get(e.nonce) ?? []);
      const everyExpected = new Set([...expected, ...headerExpected]);
      const seen = new Set<string>();
      const effects: Effect[] = [];
      if ((correlated || headerExpected.size > 0) && e.state === 'acknowledged') {
        for (const result of e.results ?? []) {
          if (!everyExpected.has(result.model_id) || seen.has(result.model_id)) continue;
          seen.add(result.model_id);
          if (result.result === 'forgotten') {
            effects.push({ kind: 'forget-explorer-location', modelId: result.model_id });
          }
        }
      }
      const forgotten = e.state === 'acknowledged'
        ? (e.results ?? []).filter((result) => everyExpected.has(result.model_id)
          && result.result === 'forgotten').map((result) => result.model_id)
        : [];
      return { state: { ...s, removal, bulkRemoval, pendingBulkRemovalIds, pendingHeaderRemovalIds,
        finished: forgotten.length === 0 ? s.finished
          : finishedRemoved(s.finished, forgotten, knownRemovalTops(s, forgotten)) }, effects };
    }
    case 'file-listing': {
      // Late answers hand the same navigation back by reference — the explorer
      // has been closed, or is open on a different session — and this hands
      // back the whole state the same way, so the shell can tell that nothing
      // changed without a deep comparison. The same shape `listing` uses, and
      // for the same reason.
      const t = fileListing(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'file-window': {
      const t = fileWindow(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-unanswered': {
      const t = readUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-window': {
      const t = readWindow(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-jump': {
      const t = readJump(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // A window that had queued behind another read for the same file is on the
    // wire now. It went out without an effect of its own, and the answer that
    // released it has just cleared the reader's `loading`, so this is what
    // puts the waiting back — otherwise the span is being extended with
    // nothing on screen saying so.
    case 'read-queue-released': {
      const t = readReleased(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // Where the document this device asked for can be fetched. An answer for a
    // preview that is no longer open hands the same navigation back by
    // reference — `file-listing`'s reason, and this hands the whole state back
    // the same way so the shell can tell nothing changed without a deep
    // comparison.
    case 'preview-ready': {
      const t = previewReady(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // Nothing came back. There is no `preview_refused` on the wire, so this one
    // event is the whole of what four distinct server-side failures produce —
    // no preview socket configured, no free worker on the control plane, a path
    // the opener will not serve, a descriptor handoff that failed. It reaches
    // the screen as an outcome and not as a silent return to what was showing
    // before, because a screen with no arm for it waits forever.
    case 'preview-unanswered': {
      const t = previewUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // The four ends of an app open. Each is matched against the screen's
    // newest send, so an answer for an open it has moved past hands the same
    // state back by reference.
    case 'app-ready':
    case 'app-refused':
    case 'app-refused-boundary':
    case 'app-unanswered': {
      const t = e.kind === 'app-ready' ? appReady(s.navigation, e)
        : e.kind === 'app-refused' ? appRefused(s.navigation, e)
          : e.kind === 'app-refused-boundary' ? appBoundaryRefused(s.navigation, e)
            : appUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'listing': {
      // A late listing cannot reopen a browser the user has closed; `listing`
      // hands the same navigation back by reference in that case, and this
      // hands the whole state back the same way, so the shell can tell that
      // nothing changed without a deep comparison.
      const t = listing(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'error': {
      // Connection errors share the visible frame-error channel. A
      // listing-specific one also annotates the open browser and a file
      // answer's annotates the open explorer; other transport errors stay
      // list-level so they are not attributed to a directory.
      const t = raiseError(s.errors, e.message);
      const nav = e.about === 'listing' ? browseError(s.navigation)
        : e.about === 'files' ? filesError(s.navigation)
          : null;
      return {
        state: { ...s, errors: t.state, navigation: nav ? nav.state : s.navigation },
        effects: [...t.effects, ...(nav?.effects ?? [])],
      };
    }
    case 'launch':
      return applyLaunch(s, e);
    case 'ui-launch':
      // The nonce is recorded before the pending event it raises is applied,
      // so the launch this device just asked for is the one that matches.
      return applyLaunch({ ...s, lifecycle: launchRequested(s.lifecycle, e.nonce, e.name) },
        { kind: 'launch', nonce: e.nonce, state: 'pending' });
    case 'ui-open-session': {
      const t = openSession(s.navigation, e.modelId);
      return {
        // The gap belongs to the trace route being left, and removal feedback
        // to the list visit that displayed it.
        state: { ...s, navigation: t.state, trace: clearGap(s.trace), removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects,
      };
    }
    case 'ui-open-spawned-pane': {
      if (s.navigation.openModel !== e.ownerId) return { state: s, effects: [] };
      const rows = allRows(s);
      const owner = rows.find((row) => row.id === e.ownerId);
      const corroboratedIndependent = owner?.execution_kind === 'independent'
        && owner.execution_owner_id === e.ownerId && owner.authority_owner_id === e.ownerId;
      if (!owner || (directChildren(rows, e.ownerId).length === 0
        && (owner.finished_children ?? 0) === 0
        && !projectionOwnerIds(s.trace).has(e.ownerId) && !corroboratedIndependent)) {
        return { state: s, effects: [] };
      }
      // Same resident tree, so its gaps stay: the conversation's tail is still
      // short when the operator returns to it.
      const t = openSpawnedPane(s.navigation, e.ownerId);
      return { state: { ...s, navigation: t.state,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-open-spawned-child': {
      const unidentified = unidentifiedOwnerOf(e.childId) === e.parentId
        && s.trace.unidentifiedOwners.has(e.parentId);
      const rows = allRows(s);
      // A found row is never a child conversation: it opens through
      // `ui-open-found`, onto a screen of its own.
      if (!unidentified && !directChildren(rows, e.parentId)
        .some((row) => row.id === e.childId && row.origin !== 'found')) {
        return { state: s, effects: [] };
      }
      const t = openSpawnedChild(s.navigation, e.parentId, e.childId);
      if (t.state === s.navigation) return { state: s, effects: [] };
      return {
        // Gaps are per channel, so the child's own marker sits beside the
        // parent's, which Back returns to.
        state: { ...s, navigation: t.state, removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects,
      };
    }
    case 'ui-list-finished-children': {
      if (s.navigation.openModel !== e.parentId || s.navigation.conversationPane !== 'spawned') {
        return { state: s, effects: [] };
      }
      const rows = allRows(s);
      const parent = rows.find((row) => row.id === e.parentId);
      const actualTop = topLevelId(rows, e.parentId) ?? s.finished.topById.get(e.parentId);
      const walk = s.finished.walks.get(e.parentId);
      const alreadyPending = [...s.finished.requests.values()].some((request) =>
        request.kind === 'list' && request.parentId === e.parentId);
      const validCursor = e.after === undefined || walk?.next === e.after;
      if (!parent || (parent.finished_children ?? 0) === 0 || actualTop !== e.topId
        || alreadyPending || !validCursor) return { state: s, effects: [] };
      return { state: s, effects: [{ kind: 'send-finished-list', parentId: e.parentId,
        topId: e.topId, ...(e.after !== undefined ? { after: e.after } : {}) }] };
    }
    case 'ui-open-found': {
      // Only a row the activity map still lists, under the owner on screen.
      const listed = directChildren(allRows(s), e.ownerId)
        .some((row) => row.id === e.foundId && row.origin === 'found');
      if (!listed) return { state: s, effects: [] };
      const t = openFound(s.navigation, e.ownerId, e.foundId);
      if (t.state === s.navigation) return { state: s, effects: [] };
      return { state: { ...s, navigation: t.state, bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects };
    }
    // The found conversation's ask state. Its pages belong to the screen that
    // asked for them, which `app.ts` holds: an accepted answer is handed to it
    // as an effect, and one for any other ask changes nothing at all.
    case 'found-opened':
      return { state: { ...s, foundAsk: foundAskOpened(e.foundId) }, effects: [] };
    case 'found-closed':
      return s.foundAsk === null ? { state: s, effects: [] } : { state: { ...s, foundAsk: null }, effects: [] };
    case 'found-asked': {
      if (s.foundAsk === null || s.foundAsk.foundId !== e.foundId) return { state: s, effects: [] };
      const foundAsk = foundAsked(s.foundAsk, e.cursorKind, e.nonce);
      return { state: foundAsk === s.foundAsk ? s : { ...s, foundAsk }, effects: [] };
    }
    case 'ui-found-earlier': {
      if (s.foundAsk === null || s.foundAsk.foundId !== e.foundId || !s.foundAsk.tailLanded) {
        return { state: s, effects: [] };
      }
      const t = foundHistoryWanted(s.foundAsk);
      return {
        state: t.state === s.foundAsk ? s : { ...s, foundAsk: t.state },
        effects: t.sendNow ? [{ kind: 'found-history-wanted', foundId: e.foundId }] : [],
      };
    }
    case 'ui-found-latest':
      if (s.foundAsk === null || s.foundAsk.foundId !== e.foundId || !s.foundAsk.tailLanded) {
        return { state: s, effects: [] };
      }
      return { state: { ...s, foundAsk: foundReset(s.foundAsk) }, effects: [] };
    case 'found-transcript':
    case 'found-transcript-unanswered': {
      const settled = e.kind === 'found-transcript'
        ? foundAnswered(s.foundAsk, e.foundId, e.nonce, e.cursor, e.page.refused !== undefined)
        : foundUnanswered(s.foundAsk, e.foundId, e.nonce);
      if (settled === null) return { state: s, effects: [] };
      const effects: Effect[] = [e.kind === 'found-transcript'
        ? { kind: 'found-page', answer: { foundId: e.foundId, nonce: e.nonce, cursor: e.cursor, page: e.page } }
        : { kind: 'found-silence', foundId: e.foundId }];
      if (settled.historyWanted) effects.push({ kind: 'found-history-wanted', foundId: e.foundId });
      return { state: { ...s, foundAsk: settled.state }, effects };
    }
    // A newer ask always replaces the one before it.
    case 'launch-models-asked':
      return { state: { ...s, launchModels: launchModelsAsked(e.row, e.nonce) }, effects: [] };
    // Only the newest ask's answer, silence or refusal is the list on screen:
    // one for an older ask never overwrites a newer one. A refusal's landing
    // line comes from its `refused` frame, not from here.
    case 'launch-models':
    case 'launch-models-unanswered':
    case 'launch-models-refused': {
      const launchModels = launchModelsSettled(s.launchModels, e);
      return { state: launchModels === s.launchModels ? s : { ...s, launchModels }, effects: [] };
    }
    // The requests are recorded here; what a drawn message has learned is the
    // shell's cache, written by the effects these arms return.
    case 'path-request': {
      const pathLinks = pathRequested(s.pathLinks, e.modelId, e.nonce, e.candidates, e.messages);
      return { state: pathLinks === s.pathLinks ? s : { ...s, pathLinks }, effects: [] };
    }
    case 'resolve-paths':
    case 'resolve-paths-unanswered':
    case 'path-request-unsent': {
      const t = e.kind === 'resolve-paths' ? pathAnswered(s.pathLinks, e.nonce, e.answer)
        : pathUnsent(s.pathLinks, e.nonce);
      return { state: t.state === s.pathLinks ? s : { ...s, pathLinks: t.state }, effects: t.effects };
    }
    case 'finished-children-started': {
      const request = e.request;
      const finished = request.kind === 'list'
        ? startWalk(s.finished, request.parentId, e.nonce, request.after, request.topId)
        : startIds(s.finished, request.topId, request.ids, e.nonce);
      return { state: finished === s.finished ? s : { ...s, finished }, effects: [] };
    }
    case 'finished-children': {
      const request = s.finished.requests.get(e.answer.nonce);
      const answerGeneration = 'rows' in e.answer ? e.answer.finished_generation : undefined;
      const headerGeneration = request?.kind === 'list'
        ? s.removal.tree.tree?.generations.get(request.topId) : undefined;
      const landingGeneration = request?.kind === 'list'
        ? s.bulkRemoval.tree?.generations.get(request.topId) : undefined;
      const headerChanged = answerGeneration !== undefined && headerGeneration !== undefined
        && headerGeneration !== answerGeneration;
      const landingChanged = answerGeneration !== undefined && landingGeneration !== undefined
        && landingGeneration !== answerGeneration;
      const changed = 'rows' in e.answer
        ? pageArrived(s.finished, e.answer.nonce, e.answer)
        : rowsById(s.finished, e.answer.nonce, e.answer);
      if (changed.state === s.finished) return { state: s, effects: askEffects(changed.asks) };
      const withFinished = { ...s, finished: changed.state };
      const rows = allRows(withFinished);
      const headerRootsValid = treeRemovalRootsStillEligible(
        s.removal.tree, rows, (root, all) => canRemoveConversation(root, all),
      );
      const landingRootsValid = treeRemovalRootsStillEligible(
        s.bulkRemoval, rows, (root, all) => s.bulkRemoval.scope !== undefined
          && isBulkRemovalEligible(root, s.bulkRemoval.scope, all),
      );
      const headerAdvanced = headerChanged || !headerRootsValid ? cancelTreeRemoval(s.removal.tree)
        : advanceTreeRemoval(s.removal.tree, changed.state, rows);
      const landingAdvanced = landingChanged || !landingRootsValid ? cancelTreeRemoval(s.bulkRemoval)
        : advanceTreeRemoval(s.bulkRemoval, changed.state, rows);
      const header = revalidateTreeRemoval(
        headerAdvanced.state, rows, (root, all) => canRemoveConversation(root, all),
      );
      const landing = revalidateTreeRemoval(
        landingAdvanced.state, rows,
        (root, all) => s.bulkRemoval.scope !== undefined
          && isBulkRemovalEligible(root, s.bulkRemoval.scope, all),
      );
      const root = header.state.tree?.roots[0];
      return { state: { ...withFinished,
          removal: { ...s.removal, tree: header.state,
            confirming: header.state.tree === undefined
              ? sheetAfterTree(s.removal.tree, header.state, s.removal.confirming)
              : header.state.confirming && root !== undefined
                && (s.removal.confirming === null || s.removal.confirming === root)
                ? root : s.removal.confirming },
          bulkRemoval: landing.state,
        }, effects: [...(headerChanged || landingChanged ? [] : askEffects(changed.asks)),
          ...(header.state.tree ? headerAdvanced.effects : []),
          ...(landing.state.tree ? landingAdvanced.effects : [])] };
    }
    case 'finished-children-unanswered': {
      const request = s.finished.requests.get(e.nonce);
      const finished = finishedTimedOut(s.finished, e.nonce);
      const headerInterrupted = request?.kind === 'list'
        && s.removal.tree.tree?.pending[0]?.parentId === request.parentId;
      const landingInterrupted = request?.kind === 'list'
        && s.bulkRemoval.tree?.pending[0]?.parentId === request.parentId;
      return { state: finished === s.finished && !headerInterrupted && !landingInterrupted ? s : {
        ...s, finished,
        removal: headerInterrupted ? { ...s.removal,
          tree: cancelTreeRemoval(s.removal.tree).state,
          confirming: sheetAfterTree(s.removal.tree, cancelTreeRemoval(s.removal.tree).state,
            s.removal.confirming) } : s.removal,
        bulkRemoval: landingInterrupted ? cancelTreeRemoval(s.bulkRemoval).state : s.bulkRemoval,
      }, effects: [] };
    }
    case 'ui-show-conversation-pane': {
      const t = showConversationPane(s.navigation, e.ownerId);
      return { state: { ...s, navigation: t.state,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-back': {
      // Gaps are kept per channel and belong to the open resident tree: a
      // step within it (child to parent, Spawned to Conversation) keeps them,
      // so "Load earlier" is still offered on return. Gaps are cleared when a
      // session is opened (`ui-open-session`, or a launch that opens one) or
      // back reaches the lists (`ui-back` with no session left open), so
      // a marker is never offered over a trace it is not about.
      const t = navBack(s.navigation);
      return { state: { ...s, navigation: t.state,
        trace: t.state.openModel === null ? clearGap(s.trace) : s.trace,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-confirm-forget': {
      const modelId = e.modelId;
      if (modelId === null) {
        return { state: { ...s, removal: confirmForget(s.removal, null).state }, effects: [] };
      }
      const rows = allRows(s);
      if (!rows.some((row) => row.id === modelId) || !needsTreeRemoval(rows, modelId)) {
        return { state: { ...s, removal: confirmForget(s.removal, modelId).state }, effects: [] };
      }
      // A fresh walk would replace the request still out for this root, so
      // the reopened sheet shows that request as pending instead.
      if (removalPending(s, modelId)) {
        return { state: { ...s, removal: { ...confirmForget(s.removal, modelId).state,
          forget: { modelId, state: 'pending' } } }, effects: [] };
      }
      const prepared = { ...initialBulkRemoval, active: true, scope: { kind: 'all' as const },
        selected: new Set(removalClosure(rows, modelId).map((row) => row.id)) };
      const walked = beginTreeRemoval(prepared, [modelId], rows);
      return { state: { ...s, removal: { ...s.removal, forget: undefined, tree: walked.state,
        confirming: walked.state.confirming ? modelId : null } }, effects: [...walked.effects] };
    }
    case 'ui-forget': {
      const tree = s.removal.tree;
      if (tree.tree?.roots.includes(e.modelId)) {
        if (tree.request?.state === 'pending' || !tree.confirming) return { state: s, effects: [] };
        const prepared = prepareTreeRemovalSend(
          tree, allRows(s), (root, all) => canRemoveConversation(root, all),
        );
        const state = prepared.state === tree ? s
          : { ...s, removal: { ...s.removal, tree: prepared.state, confirming: null } };
        return { state, effects: prepared.modelIds.length > 0
          ? [{ kind: 'send-forget-many', modelIds: prepared.modelIds }] : [] };
      }
      // The sheet can close while a request is still out. Reopening it then
      // shows that request as pending instead of signing a duplicate, which
      // the daemon would answer `not-found` for a resident being removed.
      const alreadyPending = e.forgetPending || removalPending(s, e.modelId);
      const t = requestForget(s.removal, e.modelId, { alreadyPending });
      return { state: { ...s, removal: t.state }, effects: t.effects };
    }
    case 'ui-open-browser': {
      const t = openBrowser(s.navigation);
      return {
        state: {
          ...s, navigation: t.state, activity: clearNotice(s.activity).state, removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval),
        },
        effects: t.effects,
      };
    }
    // Settings, and the two asks it makes on the way in. Opening it twice
    // asks twice: the second visit's answer is the one about now.
    case 'ui-open-settings':
      return {
        state: { ...s, navigation: openSettings(s.navigation).state },
        effects: [{ kind: 'send-list-devices' }, { kind: 'send-usage-limits' }],
      };
    case 'ui-close-settings':
      return {
        state: {
          ...s, navigation: closeSettings(s.navigation).state,
          devices: s.devices.owed ? { ...s.devices, owed: false } : s.devices,
          limits: s.limits.owed ? { ...s.limits, owed: false } : s.limits,
        },
        effects: [],
      };
    case 'ui-check-limits':
      return { state: s, effects: [{ kind: 'send-usage-limits' }] };
    case 'devices-ask-sent': {
      const devices = devicesAskSent(s.devices, e.sent);
      return { state: devices === s.devices ? s : { ...s, devices }, effects: [] };
    }
    case 'limits-ask-sent': {
      const t = limitsAskSent(s.limits, e.sent);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    case 'revoke-sent': {
      const t = revokeAsked(s.devices, e.deviceId, e.nonce);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    case 'app-open-sent':
      return { state: { ...s, navigation: appOpenSent(s.navigation, e.screen, e.nonce) }, effects: [] };
    // The devices events from the wire: the listing that says which phones
    // exist, and the two outcomes of a revoke.
    case 'devices-listed': {
      const t = devicesListed(s.devices, e.devices);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    case 'rename-refused': {
      const t = renameRefused(s.devices, e.reason);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    // A revoke that worked has changed which devices exist, and nothing
    // republishes that listing: it is answered to the one connection that
    // asks and is stored nowhere. Asked for after the pending row is retired,
    // so the answer cannot be mistaken for the outcome of a revoke still in
    // flight.
    case 'revoke-acked': {
      const t = revokeAcked(s.devices, e);
      return {
        state: { ...s, devices: t.state },
        effects: [...t.effects, ...(e.ok ? [{ kind: 'send-list-devices' } as const] : [])],
      };
    }
    case 'revoke-unanswered': {
      const t = revokeUnanswered(s.devices, e.nonce);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    // The Weekly limits answer, and the silence in its place.
    case 'usage-limits': {
      const t = limitsAnswered(s.limits, e.limits);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    case 'usage-limits-unanswered': {
      const t = limitsUnanswered(s.limits);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    // The strictly-correlated transport events exist already; the composer
    // does not give them semantics yet, so they intentionally cannot
    // alter any screen or fall through the exhaustive check.
    case 'dictation-ready':
    case 'dictation-partial':
    case 'dictation-final':
    case 'dictation-failed':
      return { state: s, effects: [] };
    default: {
      // An event with no arm is a compile error, the same way `perform`'s
      // `never` binding makes an effect with no arm one. Unreachable at
      // runtime, so it changes nothing rather than throwing.
      const _exhaustive: never = e;
      return { state: s, effects: [] };
    }
  }
}
