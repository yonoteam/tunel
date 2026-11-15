import type { ConnEvent } from '../conn.js';
import type { ActivityState } from './activity.js';
import type { FinishedState } from './finished.js';

export interface DiskWarning {
  readonly kind: 'disk';
  readonly path: string;
  readonly available_bytes: number;
  readonly total_bytes: number;
  readonly level: 'warning' | 'emergency';
}
import type { AppRefusal, RefusalsState } from './refusals.js';
import type { DeployState } from './deploy.js';
import type { RootState } from './root.js';
import type { DevicesState } from './devices.js';
import type { LimitsState } from './limits.js';
import type { BulkRemovalState } from './bulk-removal.js';
import type { LaunchModelsAsk } from './launch-models.js';
import type { PathLinksState } from './path-links.js';
import type { FoundAnswer, FoundAskState } from './found-follow.js';
import type { FileEntry } from '../frame-body.js';
import type { Span } from '../views/reader-span.js';
import type {
  ApprovalDecision, ApprovalStatus, BrowseView, ChatStatus, Harness, LaunchOn, ListView, StopStatus,
  ResumeStatus, ModelRow,
} from '../views/types.js';

/** The additive activity metadata used by the workspace model. These are
 *  display/projection fields, not filesystem or process authority. Unknown
 *  strings are retained across server/app skew; policy only enables controls
 *  for the exact execution/native words it understands. */
export interface ActivityCapabilities {
  readonly coordinator: boolean;
}

export interface NativeCapabilities {
  readonly direct_input: boolean;
  readonly cooperative_cancel: boolean;
  readonly context_usage: boolean;
  readonly model_selection: boolean;
  readonly compaction: boolean;
  readonly file_root: boolean;
}

export interface ActivityRow extends ModelRow {
  /** Opaque digest of the top-level resident's hideable native tree. */
  readonly finishedGeneration?: string;
  readonly name: string;
  readonly workspace_id: string;
  readonly workspace_label: string;
  readonly parent_id?: string;
  /** `operator`, `tunel-spawned`, `native` or `found`; an unknown non-empty
   *  word from a newer server is kept. `found` is a Claude Code process a
   *  resident started with a shell command: read-only, never a control. */
  readonly origin: string;
  readonly capabilities: ActivityCapabilities;
  readonly execution_kind: string;
  readonly execution_owner_id?: string;
  readonly authority_owner_id?: string;
  readonly execution_scope: string;
  readonly native_state?: string;
  /** Verified task component, display only; never a resident routing ID. */
  readonly native_task_label?: string;
  readonly native_generation?: number;
  readonly native_capabilities: NativeCapabilities;
}

/** The words a `found_transcript` answer may be refused with, mirroring
 *  `proto::payload::FOUND_TRANSCRIPT_REFUSALS`. The conformance vectors hold
 *  the two lists, and `FOUND_REFUSAL`'s sentences, to each other. */
export type FoundTranscriptRefusal =
  | 'no_session_id' | 'no_transcript_yet' | 'gone' | 'not_saved' | 'unreadable' | 'busy';
export const FOUND_TRANSCRIPT_REFUSALS: readonly FoundTranscriptRefusal[] = [
  'no_session_id', 'no_transcript_yet', 'gone', 'not_saved', 'unreadable', 'busy',
];

/** One page of a found conversation, as `proto::payload::FoundTranscript`.
 *  `from` and `end` are line-start byte offsets: the first line served and
 *  the line after the last. `refused` is an open string on the wire, as a file
 *  window's is; which words have a sentence is decided in `found-words.ts`. */
export interface FoundTranscript {
  readonly model_id: string;
  readonly records: readonly unknown[];
  readonly from: number;
  readonly end: number;
  readonly size: number;
  readonly too_large?: number;
  readonly refused?: string;
  readonly nonce?: string;
}

export interface WorkspaceGroup {
  readonly id: string;
  readonly label: string;
  /** Top-level residents only, in activity-map order. */
  readonly residents: readonly ActivityRow[];
  readonly counts: { readonly residents: number; readonly spawned: number; readonly stopped: number };
  /** Includes stopped rows: a workspace with one stopped resident still has
   *  one route target, not an empty workspace. */
  readonly totalTopLevel: number;
}

export type WorkspaceRoute =
  | { readonly kind: 'direct'; readonly modelId: string }
  | { readonly kind: 'inline'; readonly modelIds: readonly string[] };

export type NativeCancellation = 'enabled' | 'pending' | 'disabled';

export interface NativeControls {
  readonly directInput: boolean;
  readonly cancellation: NativeCancellation;
  readonly retire: boolean;
  readonly contextUsage: boolean;
  readonly modelSelection: boolean;
  readonly compaction: boolean;
  readonly fileRoot: boolean;
}

/** Every field readonly, so a transition that mutates its argument fails to
 *  compile. This is the only mechanism that decides the rule the architecture
 *  rests on; a token scan cannot see `s.chats.set(...)`. */
export interface LinkState {
  readonly connState: string;
}

/** The visible frame-error flag. Kept separate from `activity`: an invalid
 *  activity *or* notify snapshot raises it, so it cannot be a field owned by
 *  either slice alone without one owner reaching into the other's state. */
export interface ErrorsState {
  readonly frameError: boolean;
}

/** The contiguous run of one file the explorer holds, as the reader grows it.
 *
 *  `Span` itself is `views/reader-span.ts`, imported rather than restated: the
 *  reader and the model apply the same rules to the same run of windows, and a
 *  second declaration of the shape is a second thing to keep in step. Wrapped
 *  in `Readonly` because every field of this tree is readonly — a transition
 *  that mutates its argument has to fail to compile — and the span module,
 *  which is also called from the view, does not impose that on its own callers.
 *
 *  `refused` is a fact about the whole file, set instead of any text: the
 *  server would not read it at all. A refusal at the *edge* of a span that
 *  already has text is a different thing and is recorded inside the span, as
 *  `deadTop`/`deadBottom` plus the word in `refusedTop`/`refusedBottom`,
 *  because the text on screen is still worth reading.
 *
 *  `loading` is another window asked for while the span stays on screen, as
 *  opposed to `FilesState.loading`, which is the listing waiting. They are
 *  separate because the reader keeps showing what it has while the next window
 *  is in flight, and the listing has nothing to keep. */
export interface FileSpanState extends Readonly<Span> {
  readonly refused?: string;
  readonly loading?: boolean;
}

/** The file explorer for one session: where it is standing and what it has.
 *
 *  Structurally what `renderFiles` takes, and deliberately not that type: the
 *  model tree may not import a view module, and this state has to be readonly
 *  in a way a view's argument does not. The compiler checks the two agree at
 *  the one call site that renders it.
 *
 *  `path` is relative to the session root and `''` is the root itself, so the
 *  empty string is a legitimate value here rather than a missing one — which
 *  is why `loading` exists rather than being inferred from an empty listing.
 *
 *  `file` present turns the screen into the reader. The listing's own fields
 *  are kept underneath it, so coming back out of a file does not re-fetch the
 *  folder it was in. */
export interface FilesState {
  readonly modelId: string;
  readonly path: string;
  readonly entries: readonly FileEntry[];
  readonly file?: FileSpanState;
  readonly truncated?: number;
  readonly error?: string;
  readonly loading?: boolean;
  /** A tapped, previously resolved file being rechecked, then its parents.
   *  Keep the original refusal visible when a parent listing succeeds. */
  readonly pathLink?: { readonly path: string; readonly error?: string };
}

/** One file of a resident's, shown as the document it is rather than as its
 *  bytes.
 *
 *  Structurally what `renderPreview` takes, and deliberately not that type,
 *  for `FilesState`'s reason: the model tree may not import a view module, and
 *  this state has to be readonly in a way a view's argument does not. The
 *  compiler checks the two agree at the one call site that renders it.
 *
 *  `path` and `total` are this end's, taken from the listing row that was
 *  tapped — the answer carries neither, and the screen says which file is
 *  being opened before anything has come back. `token` and `kind` are the
 *  server's, and both arrive together or not at all: a token names a
 *  capability to fetch one document and `kind` is the server's own word for
 *  what that document turned out to be, never a guess made from the name.
 *
 *  `refused` and `unanswered` are separate outcomes and not one field with two
 *  spellings. A refusal is a decision this device took knowing the size, with
 *  nothing sent; `unanswered` is a silence, and it is the whole of what four
 *  distinct server-side failures produce, because there is no refusal shape
 *  for a preview on the wire. */
export interface PreviewState {
  readonly modelId: string;
  readonly path: string;
  readonly total?: number;
  readonly kind?: string;
  readonly token?: string;
  readonly refused?: string;
  readonly unanswered?: boolean;
}

/** Why a signed `open_app` was turned away at the boundary, before anything
 *  could answer it: the reason word of a `refused` record naming `open_app`.
 *  Reached through the event that carries it, because this tree may not
 *  import `../trace.js`, where the vocabulary lives. */
export type AppBoundaryReason = Extract<ConnEvent, { kind: 'app-refused-boundary' }>['reason'];

/** One folder of a resident's, opened as an app and framed on its own origin.
 *
 *  `screen` is this screen's id, made once when the operator opens the app
 *  and kept by every automatic reopen of it, so a late `close_app` from an
 *  older screen cannot stop a newer one. `openNonce` is the nonce of the most
 *  recent `open_app` sent for it, automatic ones included: an answer naming
 *  any other nonce is about an open this screen has moved past, and is
 *  ignored.
 *
 *  `name` and `origin` arrive with the first `app_ready` and are kept across
 *  reopens, so a return to the page does not blank a frame that was showing.
 *  `generation` moves on every answer that says the process was started
 *  afresh (`started: true`); the frame reloads exactly when it moves.
 *
 *  `refused`, `boundary` and `unanswered` are the three ways an open can end
 *  without an answer to frame: the app's own refusal, the boundary's, and
 *  silence. At most one is set, and a new send clears all three.
 *
 *  `returnTo` is the screen Back lands on. The app screen sits over it, which
 *  stays loaded underneath, so going back is a return and not a request.
 *
 *  `path` is the row that was tapped — a page, or a folder's
 *  `tunel-app.toml` — and `source`, while set, is that file read in the
 *  reader over the app, which stays loaded (and hidden) underneath. */
export interface AppScreenState {
  readonly modelId: string;
  readonly path: string;
  readonly screen: string;
  readonly openNonce: string;
  readonly name?: string;
  readonly origin?: string;
  readonly refused?: { readonly reason: AppRefusal; readonly detail?: string };
  readonly boundary?: AppBoundaryReason;
  readonly unanswered?: true;
  readonly generation: number;
  readonly returnTo: 'files' | 'preview';
  readonly source?: AppSourceState;
}

/** The tapped file's text, read in the reader over the app screen.
 *
 *  The same three fields the explorer keeps for its reader, under the same
 *  names, because the same transitions move both: `file` is the span once the
 *  first window has come back, `loading` that a read is out, `error` the
 *  sentence for a read that produced nothing. It lives here rather than in
 *  `FilesState.file` because the listing underneath is where Back from the app
 *  lands, and a Source window written into it would turn that listing into the
 *  reader. */
export interface AppSourceState {
  readonly file?: FileSpanState;
  readonly loading?: boolean;
  readonly error?: string;
}

/** Which screen is open: a preview (`preview`), a session's files (`files`), a
 *  session (`openModel`), the folder browser (`browsing`), or none of them
 *  (the session list). The browse screen carries its own `BrowseView | null`
 *  rather than a plain flag because a closed browser must forget its listing —
 *  reopening always starts from a fresh request, never a stale directory.
 *
 *  `files` is the same shape for a different reason: it is opened from inside
 *  a conversation and sits *over* it, so `openModel` stays set underneath and
 *  closing the explorer is a return rather than a navigation. What a closed
 *  explorer must not keep is the directory, for the browser's reason — a
 *  filesystem seen an hour ago is a picture, not a listing — and where it was
 *  is remembered outside this state, in the store, precisely so that reopening
 *  can ask again from the same place instead of drawing a stale one.
 *
 *  `preview` sits over `files` the same way and for the same reason: it is
 *  opened from a row in the listing, and the way back out of it is that
 *  listing, still loaded. It is a sibling of `files` rather than a field
 *  inside it so that an answer landing for the folder underneath — a listing
 *  the operator asked for just before tapping a row — cannot take the document
 *  they are reading off the screen. */
export interface NavigationState {
  readonly openModel: string | null;
  /** The open resident has two separate panes; this is route state rather
   *  than view-local DOM state so a refresh cannot manufacture a different
   *  conversation history. */
  readonly conversationPane: 'conversation' | 'spawned';
  /** Immediate parents visited while descending through spawned residents.
   *  The last id is the parent pane restored by Conversation Back. */
  readonly spawnedStack: readonly string[];
  /** Which session has its context sheet open over it, if any.
   *
   *  Here rather than in the lifecycle slice because it is about what is on
   *  screen, which is what this slice owns — and because it must be cleared by
   *  leaving the session, which is a navigation event. */
  readonly compactFor: string | null;
  /** Which session has its model sheet open over it, if any.
   *
   *  Here for `compactFor`'s reasons: it is about what is on screen, and it
   *  must be cleared by leaving the session, which is a navigation event. A
   *  sheet restored over a different conversation would be offering to
   *  reconfigure a resident the operator is no longer looking at. */
  readonly modelPickerFor: string | null;
  /** Whether the settings screen is open over the list. */
  readonly settings: boolean;
  readonly browsing: BrowseView | null;
  readonly files: FilesState | null;
  readonly preview: PreviewState | null;
  /** A folder or a page opened as an app, framed over the screen it was
   *  opened from (`returnTo`). Absent when no app is shown. */
  readonly app?: AppScreenState;
  /** The file a closed Source last asked for, while that read may still be
   *  out. Its answer, its silence or its queued follow-up arrives with no
   *  Source left to take it, and must not land in the explorer — where a
   *  window would turn the listing into the reader for the page. Cleared only
   *  by a new ask from the explorer, which supersedes it on the wire, or by
   *  reopening Source (see `withoutOrphan`). The answer that settles it does
   *  not clear it, or a queued follow-up read would leak into the listing. */
  readonly orphanRead?: { readonly modelId: string; readonly path: string };
  /** The found Claude Code conversation open over its owner's session, if
   *  any. Only the two ids: what the screen holds while it follows the
   *  conversation lives with the screen, since none of it is shared. */
  readonly found: { readonly ownerId: string; readonly foundId: string } | null;
}

/** What is known about the trace stream, as opposed to the frames
 *  themselves — those stay in `TraceCache`, a bounded ring with its own
 *  eviction that lives outside this slice entirely.
 *
 *  `gap` is the one tracked marker: at most one channel's gap at a time,
 *  matching the app's one-open-session-at-a-time shape. `harnessModels` is
 *  keyed by bare model id (not `trace/`-prefixed channel) because it is read
 *  back that way at render time. A `ReadonlyMap` rather than a plain object
 *  so the immutability rule this whole tree rests on — a transition that
 *  mutates its argument fails to compile — extends to it: `ReadonlyMap` has
 *  no `.set`, so a transition can only produce a new map, never mutate the
 *  one it was handed. */
export interface Gap {
  readonly channel: string;
  readonly from: number;
  readonly to: number;
  readonly count: number;
}

export interface TraceState {
  /** One gap per channel, keyed by channel.
   *
   *  A single slot shared by every channel is what let a `control` gap — the
   *  ordinary consequence of a heartbeat whose sequence jumped — displace the
   *  `trace/<model>` gap an operator was reading, taking the marker offering
   *  hundreds of missing records off the screen with it. `Conn` has always
   *  kept its own gaps per channel; this is the model catching up, and it
   *  makes that whole class unrepresentable rather than filtered. */
  readonly gaps: ReadonlyMap<string, Gap>;
  readonly harnessModels: ReadonlyMap<string, string>;
  readonly coordinatorMessages: ReadonlyMap<string, CoordinatorProjection>;
  /** Owners whose unidentified channel holds anything: records from their
   *  harness that no sub-agent could be keyed for. */
  readonly unidentifiedOwners: ReadonlySet<string>;
  /** Highest trace sequence folded for each channel. */
  readonly projectionRevisions: ReadonlyMap<string, number>;
}

export interface CoordinatorOrigin {
  readonly coordinatorId: string;
  readonly coordinatorName: string;
}

export interface CoordinatorProjection {
  readonly messageId: string;
  readonly projectionId: string;
  readonly participantId: string;
  readonly exchangeId: string;
  readonly senderId: string;
  readonly senderName: string;
  readonly recipientId: string;
  readonly recipientName: string;
  readonly direction: string;
  readonly timestampMs: number;
  readonly text: string;
  readonly stage: string;
  readonly coordinatorOrigin?: CoordinatorOrigin;
}

/** Outstanding chat sends and their nonce correlation, plus the failed
 *  delivery each model's session view shows.
 *
 *  `outstanding` and `latestNonce` are keyed differently on purpose:
 *  `outstanding` is nonce -> {modelId, text}, because a `chat_ack` only ever
 *  names a nonce, and every ack that correlates retires its entry here
 *  regardless of whether it is the newest for its model. `latestNonce` is
 *  modelId -> nonce, because only the newest send for a model may still
 *  change what the session view shows — an older send's own ack must not
 *  overwrite or clear a newer one's outcome.
 *
 *  `chats` mirrors `app.ts`'s field name and holds only a *failed* delivery:
 *  a delivered chat is confirmed the way it always was, by the resident's own
 *  reply landing in the trace, so there is nothing for this to add once
 *  `delivered` comes back true. See `ChatStatus`.
 *
 *  `drafts` is what is half typed on each session's composer, keyed by model
 *  id. It was the last piece of app state left outside an owner, and
 *  deliberately so: render used to *scrape* it out of the live textarea and
 *  write it, which is a DOM read and a state write inside the render path, and
 *  putting that in a slice while it still happened would have made one
 *  direction of flow a fiction. The composer now reports its own value on
 *  every `input` event (`onDraftChanged`), so this is written where every
 *  other slice is — from an event — and read back only where a composer is
 *  built fresh. A `ReadonlyMap` for the same reason as the three above: a
 *  transition can only produce a new map, never mutate the one it was
 *  handed. */
export interface ChatState {
  readonly outstanding: ReadonlyMap<string, { readonly modelId: string; readonly text: string }>;
  readonly latestNonce: ReadonlyMap<string, string>;
  readonly chats: ReadonlyMap<string, ChatStatus>;
  readonly drafts: ReadonlyMap<string, string>;
}

/** What became of the most recent stop and resume this device asked for, per
 *  model, plus the nonce of a launch still awaiting its outcome.
 *
 *  `stops` and `resumes` are keyed by model id, mirroring `app.ts`'s own
 *  `stops`/`resumes` maps before this owner existed. The supersession rules
 *  between them are the point of this slice, not an incidental detail: a stop
 *  always clears any resume outcome recorded for the same model (a stale
 *  "Resumed" must not sit beside a fresh "Stopped" banner), and only a
 *  *successful* resume (`result === 'resumed'`) clears the stop — a pending
 *  or refused resume has not changed what the last stop said, so that banner
 *  must stay. See `stopEvent` and `resumeEvent` in `model/lifecycle.ts`.
 *
 *  `pendingLaunchNonce` is the nonce of the launch this device most recently
 *  asked for, if its outcome has not yet arrived — only an event naming that
 *  exact nonce may settle it (see `launchOutcome` in `app-model.ts`,
 *  which reads it back as `LaunchContext.pendingNonce`). */
export interface LifecycleState {
  readonly stops: ReadonlyMap<string, StopStatus>;
  readonly resumes: ReadonlyMap<string, ResumeStatus>;
  readonly compacts: ReadonlyMap<string, CompactStatus>;
  readonly harnessModelSwitches: ReadonlyMap<string, HarnessModelSwitch>;
  readonly nativeCancellations: ReadonlyMap<string, NativeCancellationStatus>;
  readonly pendingLaunchNonce: string | null;
  /** The name that launch goes by — typed, or predicted for an empty field —
   *  so its refusal or silence can name the resident. Cleared with the nonce. */
  readonly pendingLaunchName: string | null;
}

/** The last cooperative-cancellation request for a native id. Generation is
 *  carried with every state so a screen never applies an old activation's
 *  acknowledgement to a newer one. */
export interface NativeCancellationStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  readonly nativeGeneration: number;
  readonly nonce: string;
  readonly result?: string;
}

/** What became of a model switch the operator asked for.
 *
 *  `result` is the server's own word and deliberately not narrowed, for
 *  `CompactStatus`'s reason: a server newer than this app can answer with a
 *  word this build has never heard of, and a screen that refused to draw an
 *  unknown outcome would leave the operator with nothing said at all.
 *
 *  `detail` is a sentence from whoever knew the reason — the harness's own
 *  prose on a failure, the control plane's on a refusal, where the two
 *  refusals are different facts because one is answered by restarting the
 *  session and the other is not.
 *
 *  The two remembered strings are what make the arrow honest, and neither is
 *  derivable from the other. `asked` is what was picked, in the harness's own
 *  vocabulary. `wasReported` is what the resident said it was running **at the
 *  moment of the tap** — absent where it had reported nothing — and the arrow
 *  clears when the reported string differs from it. An equality check against
 *  `asked` instead would never fire on the harness that is offered aliases and
 *  reports full ids, which is the rule an implementer writes first. */
export interface HarnessModelSwitch {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  /** The nonce the switch was signed under: what makes a second failed tap a
   *  different message to put away than the first. */
  readonly nonce?: string;
  readonly asked: string;
  readonly wasReported?: string;
  readonly result?: string;
  readonly detail?: string;
}

/** What became of a compact the operator asked for, as the sheet shows it.
 *
 *  `result` is the server's own word and is deliberately not narrowed to a
 *  union here: a server newer than this app can answer with a word this build
 *  has never heard of, and a screen that refused to draw an unknown outcome
 *  would leave the operator with a sheet that never closes. The view decides
 *  what it can say about each word it knows and falls back for the rest.
 *
 *  `detail` is the harness's own sentence where there was one — Claude answers
 *  a refused compaction with prose, and that says more than any word this app
 *  would put in its place. */
export interface CompactStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  /** The nonce the compact was signed under, for the same reason as a
   *  switch's. */
  readonly nonce?: string;
  readonly result?: string;
  readonly detail?: string;
}

/** What became of each approval decision, per session and then per request.
 *  Kept here rather than on the card because a record arriving on the trace
 *  rebuilds the tail, so anything held in that DOM is gone with it.
 *
 *  The inner map is per-request because one session can have several cards
 *  waiting at once and each one's outcome belongs to its own card; both
 *  levels are `ReadonlyMap` so a transition can only rebuild them, never
 *  mutate one in place — `s.byModel.get(id)?.set(...)` does not compile.
 *  See `decided` in `model/approvals.ts`. */
export interface ApprovalsState {
  readonly byModel: ReadonlyMap<string, ReadonlyMap<string, ApprovalStatus>>;
}

/** The one irreversible action in the app, and its guard.
 *
 *  `editing` arms the mode; `confirming` is which session's sheet is open,
 *  if any; `forget` is the outcome the sheet is showing, in the exact shape
 *  the list needs (see `ListView['forget']`). `asks` counts how many times
 *  this device has asked to remove each model — not display state, but what
 *  `forgetEvent` (`model/removal.ts`) needs to tell a first `not-found`
 *  ("there was never anything here") from a repeat ("it is already gone").
 *
 *  Kept together rather than split, unlike most owners: every rule here is a
 *  relationship between at least two of these four fields — arming clears
 *  the sheet, opening a sheet drops the last outcome, a lost link disarms
 *  without touching the outcome, and a repeated refusal closes what a first
 *  one leaves open. */
export interface RemovalState {
  readonly editing: boolean;
  readonly confirming: string | null;
  readonly forget: ListView['forget'];
  readonly asks: ReadonlyMap<string, number>;
  /** Independent bulk reducer for a header tree removal. */
  readonly tree: BulkRemovalState;
}

/** This device's own alerts: which sessions it is opted into, and whether
 *  its device-level push subscription is established.
 *
 *  `notify` is the whole set the server most recently sent, replaced
 *  wholesale on every valid `notify_state` — never merged, because the frame
 *  *is* the whole set this device is opted into, so a session dropped from it
 *  has to disappear from the bells. It is a `ReadonlySet` for the same reason
 *  every other slice here is readonly: a transition can only produce a new
 *  set, never mutate the one it was handed.
 *
 *  `pushed` is whether the device-level push transport is established,
 *  independent of which sessions are routed over it — see `setNotify` and
 *  `pushResult` in `model/alerts.ts`. */
export interface AlertsState {
  readonly notify: ReadonlySet<string>;
  readonly pushed: boolean;
}

export interface AppState {
  readonly link: LinkState;
  readonly errors: ErrorsState;
  readonly activity: ActivityState;
  readonly finished: FinishedState;
  readonly navigation: NavigationState;
  readonly trace: TraceState;
  readonly chat: ChatState;
  readonly lifecycle: LifecycleState;
  readonly approvals: ApprovalsState;
  readonly removal: RemovalState;
  readonly alerts: AlertsState;
  readonly refusals: RefusalsState;
  readonly deploy: DeployState;
  /** A command a resident asked to run as root, and what became of it. */
  readonly root: RootState;
  readonly devices: DevicesState;
  readonly bulkRemoval: BulkRemovalState;
  /** The Weekly limits group on Settings. */
  readonly limits: LimitsState;
  /** Nonce-to-id snapshots outlive Edit mode so a valid late acknowledgement
   *  can finish cross-slice explorer cleanup after navigation. */
  readonly pendingBulkRemovalIds: ReadonlyMap<string, readonly string[]>;
  /** Header tree request correlation is independent of landing selection. */
  readonly pendingHeaderRemovalIds: ReadonlyMap<string, readonly string[]>;
  /** The launch wheel's model list: the newest ask and what it shows. `null`
   *  until a harness row is chosen. */
  readonly launchModels: LaunchModelsAsk | null;
  /** The path-link requests in flight. What each drawn message has learned is
   *  the shell's `PathMessageCache`, written by the effects below. */
  readonly pathLinks: PathLinksState;
  /** The ask state of the found conversation on screen: which ask is out and
   *  what it waits for. `null` while none is open. Its pages and refresh
   *  timer are the shell's `FoundFollow`. */
  readonly foundAsk: FoundAskState | null;
  // Further slices are added by the task that creates each owner.
}

/** What a transition asks the shell to do. Closed, so a `default` arm in
 *  `perform`'s switch that assigns the unhandled value to a `never` binding
 *  makes a member missing its own case a compile error. A `switch` with no
 *  `default` over a union does *not* get that for free inside a
 *  `void`-returning function — TypeScript does not require the switch to be
 *  exhaustive there, so an added member with no arm would otherwise compile
 *  clean and silently drop that effect at runtime. */
export type Effect =
  // A usage check the server refused: stop the connection's deadline for it.
  | { kind: 'cancel-usage-deadline' }
  // An installed deploy result was drawn for the first time: keep these ids
  // on the device, and put the line away after `after_ms`.
  | { kind: 'remember-installed'; ids: readonly string[] }
  // The server echoed this device's own deploy key: mark the stored key sent,
  // so a reload shows the fingerprint step again rather than offering to send.
  | { kind: 'mark-deploy-key-sent'; publicHex: string }
  // The server recorded a different key than this one (K6): remove the
  // stored key, so a reload agrees with the screen that says to set it up
  // again. Only the key named, never a newer one that replaced it.
  | { kind: 'forget-deploy-key'; publicHex: string }
  | { kind: 'expire-installed'; request_id: string; after_ms: number }
  // A green or grey root result line was drawn: put it away after `after_ms`.
  | { kind: 'expire-root-result'; request_id: string; after_ms: number }
  // A root card is on screen: at its `expires_at` (wall clock, ms) it reads
  // as expired unless an answer has replaced it by then.
  // A deploy card arrived: after its lifetime, counted from now on this phone's
  // own clock, it leaves unless something was done with it.
  | { kind: 'expire-deploy-card'; request_id: string; lifetime_ms: number }
  | { kind: 'expire-root-card'; request_id: string; expires_at: number }
  // An enrolment attempt has a key to send: its public half goes out as
  // `deploy_enroll`, and the shell reports `enroll-sent` or `enroll-unsent`.
  | { kind: 'send-deploy-enroll'; attempt: number; publicHex: string }
  // An enrolment attempt's key is on the wire: after `after_ms` with no echo,
  // the shell reports `enroll-expired` for that attempt. Timed with the app's
  // other timers, so stopping the app cancels it.
  | { kind: 'expire-enroll'; attempt: number; after_ms: number }
  // Settings' two asks. The shell reports whether each went out
  // (`devices-ask-sent`, `limits-ask-sent`); one that did not is owed.
  | { kind: 'send-list-devices' }
  | { kind: 'send-usage-limits' }
  // A chat went out: after `after_ms` with no receipt, its delivery is
  // unknown (`chat-receipt-overdue`). Nothing is sent again.
  | { kind: 'expire-chat-receipt'; nonce: string; after_ms: number }
  // A path-link request was answered: mark each of its messages' candidates
  // checked in the shell's drawn-message cache, and keep those that resolved
  // (`results` maps a candidate to its path, or `null` for none).
  | { kind: 'apply-path-results'; modelId: string; messages: ReadonlyMap<number, readonly string[]>;
      results: ReadonlyMap<string, string | null> }
  // A path-link request ended undecided: its messages are asked about again
  // only when they are next drawn.
  | { kind: 'release-path-messages'; modelId: string; seqs: readonly number[] }
  // The found conversation's own ask was answered: hand the page to the
  // screen, which folds it in by the cursor kind of that ask.
  | { kind: 'found-page'; answer: FoundAnswer }
  // The found conversation's own ask went unanswered.
  | { kind: 'found-silence'; foundId: string }
  // A history ask is to be sent now: the reader reached the top with nothing
  // out, or a history ask was waiting for the one that just ended.
  | { kind: 'found-history-wanted'; foundId: string }
  | { kind: 'subscribe'; channel: string; mode: 'live' | 'from-zero' }
  | { kind: 'report-error'; message: string }
  // Every effect that puts something on the wire shares the `send-` prefix,
  // so this is `send-browse` rather than a lone `browse` an implementer
  // would have to remember is the exception.
  | { kind: 'send-browse'; path: string }
  | { kind: 'send-finished-list'; parentId: string; topId: string; after?: string }
  | { kind: 'send-finished-ids'; topId: string; ids: readonly string[] }
  // One ask, into which the explorer's three questions collapse. `offset`
  // absent means "read whatever this path names" and the control plane
  // resolves it; present means "a window of a file, starting here", and `0`
  // is the top of the file rather than the absence of an answer. The two are
  // therefore different values and not one defaulted field — see `sendRead`
  // in `conn.ts`, which puts the field on the wire only when it is given.
  | { kind: 'send-read'; modelId: string; path: string; offset?: number }
  // The reader's own ask, for another window of the file it already has on
  // screen. Separate from `send-read` because the two carry different
  // guarantees and not because of what they put on the wire: `send-read`'s
  // answer is whatever the path turns out to name — a listing or a window —
  // while this one names a byte offset inside a file already open and can
  // only come back as a window of it. `offset` is required here for that
  // reason, where `send-read`'s is optional.
  //
  // Named apart from the `read-window` *event* that produces it, and not
  // merely by the prefix convention: an event and an effect that share a kind
  // and a shape cannot be told apart by a test asserting on either, which
  // makes an assertion that the event was passed through unable to fail.
  | { kind: 'send-read-window'; modelId: string; path: string; offset: number }
  // Where a file can be fetched as its own HTTP response, so it can be framed
  // as the document it is. Signed, unlike either read above: a read's answer
  // comes back inside this device's Noise session, while a preview's answer is
  // a URL that anyone holding it can fetch with no session at all. `conn`
  // mints and returns a nonce as `sendStop` does, and nothing here needs it —
  // the two outcomes arrive as their own events.
  | { kind: 'send-preview'; modelId: string; path: string }
  // Open a folder as an app, for the app screen named `screen`. Signed;
  // `conn.sendOpenApp` mints the nonce and returns it, and the shell reports
  // it as `app-open-sent` whichever path performed the effect — a
  // tap, a return to the page, or a reconnect — because the answer is matched
  // against the nonce of the newest send and nothing else.
  | { kind: 'send-open-app'; modelId: string; path: string; screen: string }
  // Leave the app screen: cancels its pending open and stops its app.
  // Unsigned; nothing comes back.
  | { kind: 'send-close-app'; modelId: string; path: string; screen: string }
  // Where the explorer got to, written for next time. Asked for on the
  // *answer* rather than on the tap: a path that was refused is not a place
  // the operator was, and reopening onto one would greet them with the same
  // refusal and no way back to where they actually were.
  | { kind: 'save-explorer-location'; modelId: string; path: string }
  // The last thing naming a session that has been forgotten. A removal that
  // leaves it behind is a removal that did not finish.
  | { kind: 'forget-explorer-location'; modelId: string }
  // Reserving room and asking the connection to walk the gap are separate
  // effects, in a fixed order, because the order is the point: the cache
  // evicts from the front and the walk fetches oldest-first, so reserving
  // after asking means the walk delivers nothing. See `expandGap` in
  // `model/trace.ts`.
  | { kind: 'reserve-cache'; channel: string; count: number }
  | { kind: 'expand-gap'; channel: string; limit?: number }
  // `Conn.sendChat` mints the nonce and returns it synchronously, so this is
  // the one effect `perform` hands anything back for — see `perform`'s
  // overloaded type in `app.ts`.
  | { kind: 'send-chat'; modelId: string; text: string; nativeGeneration?: number }
  // `conn.sendStop`/`conn.sendResume` each mint and return a nonce the same
  // way `sendChat` does, but neither effect's caller needs it today — the
  // stop and resume bookkeeping this app shows comes back through `ConnEvent`
  // (`stop`/`resume`), not from the nonce itself — so, unlike `send-chat`,
  // these are not part of `perform`'s overload and simply return `void`.
  | { kind: 'send-stop'; modelId: string }
  | { kind: 'send-resume'; modelId: string; prompt?: string }
  // `conn.sendApproval` mints a nonce the same way `sendStop`/`sendResume` do,
  // and this app has no use for it today — see `send` in `model/approvals.ts`.
  | { kind: 'send-approval'; modelId: string; requestId: string; decision: ApprovalDecision; targetKind?: 'write_grant' }
  // `conn.sendForget` mints a nonce the same way `sendStop`/`sendResume`/
  // `sendApproval` do, and this app has no use for it today — see
  // `requestForget` in `model/removal.ts`.
  | { kind: 'send-forget'; modelId: string }
  | { kind: 'send-forget-many'; modelIds: readonly string[] }
  // `conn.sendNotify` returns nothing to correlate — the routing outcome
  // arrives back as a `notify_state` frame, not through this call. See
  // `setNotify` in `model/alerts.ts`.
  | { kind: 'send-notify'; modelId: string; on: boolean }
  // The one effect here whose outcome is asynchronous. Establishing
  // the device-level push transport is a promise, not a synchronous send like
  // every other `send-*` effect, so its result cannot arrive through a
  // `ConnEvent` the way the others above do — there is no frame for it. The
  // rule this file holds to is that an effect never writes state itself; here
  // that means `perform` awaits the promise and the composition point applies
  // its outcome through `pushResult` (`model/alerts.ts`), rather than the
  // effect's own execution assigning `pushed` the way `app.ts` used to inside
  // a bare `.then()`.
  | { kind: 'subscribe-push' }
  // `conn.sendLaunch` mints the nonce and returns it synchronously, exactly
  // as `sendChat` does, and the composition point needs it in the same turn:
  // the pending nonce has to be recorded before any acknowledgement can
  // match it. So this is the second member of `perform`'s `string` overload.
  // `harness` is carried here rather than defaulted at the send: the effect is
  // the whole of what the shell is asked to do, and a launch that does not say
  // which harness it means is a launch that starts whichever one this layer
  // happened to assume.
  | { kind: 'send-launch'; path: string; create: boolean; harness: Harness; name: string; coordinator: boolean;
      on?: LaunchOn };

export type Transition<S> = { state: S; effects: Effect[] };
