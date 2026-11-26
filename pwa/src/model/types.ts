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
import type { PreparedSave } from './editor-save.js';
import type {
  ApprovalDecision, ApprovalStatus, BrowseView, ChatStatus, Harness, LaunchOn, ListView, StopStatus,
  ResumeStatus, ModelRow,
} from '../views/types.js';

/** Activity capabilities are projection metadata, not filesystem or process
 * authority. Controls still require recognized execution and native states. */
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

// Preserve unknown string metadata from newer servers. Enable controls only
// for recognized execution kinds and native states.
export interface ActivityRow extends ModelRow {
  /** Opaque digest of the top-level resident's hideable native tree. */
  readonly finishedGeneration?: string;
  readonly name: string;
  readonly workspace_id: string;
  readonly workspace_label: string;
  readonly parent_id?: string;
  /** The field preserves unknown non-empty origins from newer servers. Known values are
   * `operator`, `tunel-spawned`, `native`, and `found`. A `found` Claude Code
   * process was started through the shell and is read-only. */
  readonly origin: string;
  readonly capabilities: ActivityCapabilities;
  readonly execution_kind: string;
  readonly execution_owner_id?: string;
  readonly authority_owner_id?: string;
  readonly execution_scope: string;
  readonly native_state?: string;
  /** A verified task component is display metadata, never a resident routing id. */
  readonly native_task_label?: string;
  readonly native_generation?: number;
  readonly native_capabilities: NativeCapabilities;
}

/** Mirror `proto::payload::FOUND_TRANSCRIPT_REFUSALS`. Conformance vectors
 * check both vocabularies against the sentences in `FOUND_REFUSAL`. */
export type FoundTranscriptRefusal =
  | 'no_session_id' | 'no_transcript_yet' | 'gone' | 'not_saved' | 'unreadable' | 'busy';
export const FOUND_TRANSCRIPT_REFUSALS: readonly FoundTranscriptRefusal[] = [
  'no_session_id', 'no_transcript_yet', 'gone', 'not_saved', 'unreadable', 'busy',
];

/** The interface matches `proto::payload::FoundTranscript`. The `from` and `end` values are
 * line-start byte offsets for the first served line and the line after the
 * last. Preserve open-string refusals for `found-words.ts` to interpret. */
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
  /** The count includes stopped rows as route targets, including a workspace's sole resident. */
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

/** Readonly fields reject mutation in transitions at compile time. Collection
 * fields elsewhere also require `ReadonlyMap` or `ReadonlySet`: a token scan
 * cannot detect mutations such as `s.chats.set(...)`. */
export interface LinkState {
  readonly connState: string;
}

/** Invalid activity and notification snapshots both raise the visible frame
 * error. Keep it separate so neither state slice writes into the other. */
export interface ErrorsState {
  readonly frameError: boolean;
}

/** The model reuses `views/reader-span.ts` so the model and reader share window rules.
 * Wrap `Span` in `Readonly` to reject field assignment by model transitions
 * without imposing that restriction on other span callers.
 * A whole-file `refused` replaces an empty reader. Edge refusals instead set
 * `deadTop` or `deadBottom` with `refusedTop` or `refusedBottom`, preserving
 * readable text already held.
 * File `loading` means a continuation is pending while the span stays visible.
 * Listing requests use `FilesState.loading` instead. */
export interface FileSpanState extends Readonly<Span> {
  readonly refused?: string;
  readonly loading?: boolean;
  /** The file was opened for editing and its first window said it is larger
   * than `EDIT_MAX_BYTES`, so it is shown here, read-only. */
  readonly tooLargeToEdit?: true;
}

/** Where a file in the editor was opened from. Back returns there. */
export type OpenedFrom =
  | { readonly kind: 'listing'; readonly folder: string }
  | { readonly kind: 'chat' }
  | { readonly kind: 'file'; readonly path: string }
  | { readonly kind: 'app' };

/** Where a leave from the editor goes once the save, if any, has ended.
 * A `file` target may say whether the new file opens on its rendered view. */
export type LeaveTarget =
  | { readonly kind: 'back' }
  | { readonly kind: 'forward' }
  | { readonly kind: 'chat' }
  | { readonly kind: 'resident'; readonly modelId: string }
  | { readonly kind: 'file'; readonly path: string; readonly rendered?: boolean }
  | { readonly kind: 'rendered' }
  /** The app view's Back while its source is in the editor: stop the app. */
  | { readonly kind: 'close-app' }
  /** A path typed into the file screen's path field: the explorer opens it. */
  | { readonly kind: 'path'; readonly path: string }
  /** The app is hidden or about to reload: save, and stay on the file. */
  | { readonly kind: 'stay' };

/** Edits kept in memory for a file that was left without a save.
 * A `whole` draft is the text of a save that did not succeed, against the
 * loaded file whose hash is `baseSha256`. A `partial` draft was made before
 * the file had loaded, or after loading stuck, and is never written as it is:
 * it applies only to a file whose loaded text still starts with `loadedText`. */
export type Draft =
  | { readonly kind: 'whole'; readonly text: string; readonly baseSha256: string; readonly textSha256: string }
  | { readonly kind: 'partial'; readonly text: string; readonly loadedText: string };

/** The one file open in the editor, wherever it is shown. Its text loads
 * window by window from offset 0. A save writes the whole file, so nothing
 * is written until every byte has arrived and been hashed. */
export interface EditorDoc {
  readonly modelId: string;
  readonly path: string;
  readonly from: OpenedFrom;
  /** The file's size in UTF-8 bytes, as the last window reported it. */
  readonly total: number;
  /** Which read from the start this is. A new number means the text is
   * read afresh, and an editor holding the earlier text is replaced. */
  readonly load?: number;
  /** Text received so far, windows joined in order. */
  readonly loaded: string;
  /** UTF-8 bytes of `loaded`: the offset of the next window. */
  readonly bytes: number;
  /** Every byte has arrived. */
  readonly complete: boolean;
  /** A later window was refused. The file is read-only from then on and
   * is never saved, because a save would write a truncated file. */
  readonly stuck?: 'not_text' | 'unreadable';
  /** The last window asked for got no answer. `editorRetry` asks again. */
  readonly unanswered?: true;
  /** The hash of `loaded`, set by `editorHashed` once complete. */
  readonly baseSha256?: string;
  /** The hash the next save names as the file it replaces, when that is
   * not `baseSha256`: a restored draft made against an older version. */
  readonly writeBase?: string;
  /** The screen's copy of the editor's dirty state, throttled. For showing
   * Undo only, never for deciding a leave. */
  readonly dirty?: true;
  /** A save in flight. The editor is read-only while this is set. `base`
   * is the hash the parts name as the file they replace. */
  readonly saving?: {
    readonly save: PreparedSave; readonly next: number; readonly leaveTo: LeaveTarget; readonly base: string;
  };
  /** The file on disk is not the one the save was made against. `diskText`
   * is filled by Compare. `diskTooLarge` means the file grew past the
   * editor's ceiling, and `diskSha256` is then a marker, not its hash. */
  readonly conflict?: {
    readonly diskSha256: string; readonly save: PreparedSave; readonly leaveTo: LeaveTarget;
    /** The hash the refused save named as the file it replaced. */
    readonly base: string;
    readonly diskText?: string; readonly diskTooLarge?: true;
    /** The answer carried no hash of the file on disk. */
    readonly diskUnknown?: true;
    /** Compare is reading the disk version: the text and bytes so far. */
    readonly comparing?: { readonly text: string; readonly bytes: number };
    /** Compare could not read the disk version. */
    readonly compareRefused?: string;
  };
  /** The last save failed, or a failed save's draft was restored. The
   * draft is kept. */
  readonly failed?: true;
  /** A kept draft that no longer fits this file's text and was not
   * restored. It stays in `drafts` and is never written. */
  readonly draftUnmatched?: true;
  /** A kept draft was put into the editor while it was on screen. Only then
   * can a clean leave mean the operator undid it. */
  readonly draftShown?: true;
  /** Resolved path candidates for this file: candidate to root-relative path. */
  readonly resolved?: Readonly<Record<string, string>>;
  /** A `.tex` file whose sibling PDF was asked for and is not there. */
  readonly pdfMissing?: true;
  /** The `.tex` file's App view asked for its PDF: the preview token once
   * it arrives, or that nothing came back. A new view asks afresh. */
  readonly pdf?: PdfAsk;
}

/** One ask for a PDF to draw in the in-app viewer. */
export interface PdfAsk {
  readonly token?: string;
  readonly unanswered?: true;
}

/** Define readonly model state independently from the `renderFiles` view
 * module. The render call checks structural compatibility.
 * Paths are relative to the session root, with `''` a valid root path. Use
 * `loading` to distinguish pending reads from empty directories.
 * A present `file` displays the reader while retaining the underlying listing
 * for Back without another folder fetch. */
export interface FilesState {
  readonly modelId: string;
  readonly path: string;
  readonly entries: readonly FileEntry[];
  readonly file?: FileSpanState;
  readonly truncated?: number;
  readonly error?: string;
  readonly loading?: boolean;
  /** Recheck a resolved link, then its parents if needed. Preserve the initial
   * refusal when a parent folder listing succeeds. */
  readonly pathLink?: { readonly path: string; readonly error?: string };
  /** The reader shows a file the editor would not take. Back from it returns
   * where the file was opened from, with the files below it, and closes the
   * listing when it was made only to hold this reader. */
  readonly readerReturn?: {
    readonly from: OpenedFrom;
    readonly stack: NavigationState['fileStack'];
    readonly createdListing: boolean;
  };
  /** A path typed into a path field, waiting for its answer. A text file
   * the editor takes opens in the editor rather than the reader. */
  readonly typed?: string;
}

/** Preview state is readonly and independent of the view module, with
 * structural compatibility checked at the `renderPreview` call.
 * The listing supplies `path` and `total` for display before an answer. Replies
 * contain neither. The server supplies `token` and content-derived `kind`
 * together. The token authorizes fetching that document.
 * Local size rejection sets `refused` without a send. Remote failures set
 * `unanswered`, since no preview-specific refusal details reach this state. */
export interface PreviewState {
  readonly modelId: string;
  readonly path: string;
  readonly total?: number;
  readonly kind?: string;
  readonly token?: string;
  readonly refused?: string;
  readonly unanswered?: boolean;
}

/** A boundary `refused` record for signed `open_app` supplies this reason.
 * Extract it from `ConnEvent` to avoid importing the forbidden `../trace.js`
 * module into the model. */
export type AppBoundaryReason = Extract<ConnEvent, { kind: 'app-refused-boundary' }>['reason'];

/** Frame the app on its own origin. Preserve `screen` across automatic
 * reopens so late `close_app` requests from older screens cannot stop it.
 * Match replies only to the latest `openNonce`, including automatic sends.
 * Keep `name` and `origin` across reopens to avoid blanking a visible frame.
 * Increment `generation` on `started: true` and reload the frame only then.
 * Keep `refused`, `boundary`, and `unanswered` mutually exclusive and clear
 * them on a new open attempt. They distinguish app refusals, boundary
 * refusals, and missing responses.
 * Retain the `returnTo` screen underneath for Back without a request. The
 * `path` names the tapped page or a folder's `tunel-app.toml`. A present
 * `source` reads that file in the reader over the hidden, still-loaded app,
 * for a file the editor would not take. */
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

/** The app's own file in today's reader, over the hidden app, when the
 * editor would not take it (larger than `EDIT_MAX_BYTES`, or refused in its
 * first window). The app's source is otherwise the editor (`editor` with
 * `from.kind === 'app'`). Keep it separate from `FilesState.file`: writing
 * these windows there would replace the listing Back must restore. */
export interface AppSourceState {
  readonly file?: FileSpanState;
  readonly loading?: boolean;
  readonly error?: string;
}

/** The session list is the base screen when `openModel`, `browsing`, `files`,
 * and `preview` are null. Settings overlays that list. Closing a browser
 * discards its listing so reopening requests current filesystem contents.
 * The explorer overlays `openModel`, retaining the conversation for Back.
 * Discard its listing on close but persist its path outside this state, so
 * reopening reads the same location afresh.
 * Preview overlays the retained explorer listing. Store it beside `files`,
 * not within it, so a late folder response cannot remove an open document. */
export interface NavigationState {
  readonly openModel: string | null;
  /** Route state holds the Conversation/Spawned selection so refreshes
   * cannot change the displayed history through view-local state. */
  readonly conversationPane: 'conversation' | 'spawned';
  /** Immediate parents visited on descent. Conversation Back restores the
   * last parent's Spawned pane. */
  readonly spawnedStack: readonly string[];
  /** Session with an open context sheet. Navigation owns this field so
   * leaving the session also clears its sheet. */
  readonly compactFor: string | null;
  /** Session navigation clears the model sheet so it cannot offer
   * reconfiguration for a resident no longer being viewed. */
  readonly modelPickerFor: string | null;
  /** Settings overlays the session list. */
  readonly settings: boolean;
  readonly browsing: BrowseView | null;
  readonly files: FilesState | null;
  readonly preview: PreviewState | null;
  /** Frame the app over its retained `returnTo` screen. */
  readonly app?: AppScreenState;
  /** The field tracks a closed Source's pending read. Drop its answer, deadline, and
   * queued follow-up instead of replacing the explorer listing with a reader.
   * Clear only on a superseding explorer read or Source reopening, via
   * `withoutOrphan`. Clearing on the first answer would admit a queued read's
   * later response into the listing. */
  readonly orphanRead?: { readonly modelId: string; readonly path: string };
  /** The found Claude Code conversation over its owner's session. Keep only
   * ids here because the unshared pages and follow state belong to the screen. */
  readonly found: { readonly ownerId: string; readonly foundId: string } | null;
  /** The one file open in the editor. The file screen and the app view's
   * source both draw it. It sits over whatever screen it was opened from. */
  readonly editor?: EditorDoc;
  /** Fresh documents made so far, numbering each one's `load`. */
  readonly editorLoads?: number;
  /** The App switch for the open file: its rendered view is shown. */
  readonly rendered: boolean;
  /** Files below the open one, each with where it was opened from. Back
   * from a file opened by a link in another file returns to that file. */
  readonly fileStack: readonly { readonly modelId: string; readonly path: string; readonly from: OpenedFrom }[];
  /** The last file opened for each resident, for the forward bracket. */
  readonly lastFile: Readonly<Record<string, string>>;
  /** Edits kept in memory, keyed by `draftKey(modelId, path)`. */
  readonly drafts: Readonly<Record<string, Draft>>;
}

// Trace metadata lives in this model. Frames remain in the bounded, evicting
// `TraceCache` outside it. Track gaps per channel. Key `harnessModels` by bare
// model id to match render lookups. Readonly collections reject in-place
// mutations in transitions and require new maps for updates.
export interface Gap {
  readonly channel: string;
  readonly from: number;
  readonly to: number;
  readonly count: number;
}

export interface TraceState {
  /** The map tracks gaps independently so a `control` heartbeat sequence jump cannot
   * replace the open trace's missing-history marker. Match `Conn`'s per-channel
   * gap tracking. */
  readonly gaps: ReadonlyMap<string, Gap>;
  readonly harnessModels: ReadonlyMap<string, string>;
  readonly coordinatorMessages: ReadonlyMap<string, CoordinatorProjection>;
  /** Owners with unidentified-channel content other than `tool_progress`
   * heartbeats, for which no child identity could be determined. */
  readonly unidentifiedOwners: ReadonlySet<string>;
  /** Highest revision folded for each channel. For stored trace records,
   * the revision is the trace sequence. */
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

/** Index outstanding sends by nonce because `chat_ack` identifies that nonce.
 * Every matching acknowledgement retires its entry, even for an older send.
 * Index `latestNonce` by model id so older acknowledgements cannot overwrite
 * or clear the newest send's displayed outcome.
 * The `chats` map holds failed or unknown delivery. Successful delivery needs
 * no banner: the conversation displays the resident's reply. See `ChatStatus`.
 * Composer `input` events update per-model `drafts` through `onDraftChanged`.
 * Read drafts only when building a fresh composer, never by reading DOM and
 * writing model state during render. Readonly maps prevent in-place mutation. */
export interface ChatState {
  readonly outstanding: ReadonlyMap<string, { readonly modelId: string; readonly text: string }>;
  readonly latestNonce: ReadonlyMap<string, string>;
  readonly chats: ReadonlyMap<string, ChatStatus>;
  readonly drafts: ReadonlyMap<string, string>;
}

/** Stop supersedes the same model's resume outcome to avoid a stale Resumed
 * banner beside a new Stopped banner. Only `result === 'resumed'` clears a
 * stop outcome: a pending or refused resume has not invalidated it. See
 * `stopEvent` and `resumeEvent` in `model/lifecycle.ts`.
 * Only the exact `pendingLaunchNonce` may settle the latest pending launch.
 * The `launchOutcome` transition in `app-model.ts` reads it through
 * `LaunchContext.pendingNonce`. */
export interface LifecycleState {
  readonly stops: ReadonlyMap<string, StopStatus>;
  readonly resumes: ReadonlyMap<string, ResumeStatus>;
  readonly compacts: ReadonlyMap<string, CompactStatus>;
  readonly harnessModelSwitches: ReadonlyMap<string, HarnessModelSwitch>;
  readonly nativeCancellations: ReadonlyMap<string, NativeCancellationStatus>;
  readonly pendingLaunchNonce: string | null;
  /** Typed or predicted launch name for refusal and deadline feedback. Clear
   * with `pendingLaunchNonce`. */
  readonly pendingLaunchName: string | null;
}

/** Carry the native generation in every cancellation state so an old
 * activation's acknowledgement cannot apply to a new activation. */
export interface NativeCancellationStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  readonly nativeGeneration: number;
  readonly nonce: string;
  readonly result?: string;
}

/** The interface preserves unknown server `result` values so newer outcomes still produce
 * feedback. The `detail` sentence distinguishes harness failures, which may
 * require a restart, from control-plane refusals with different remedies.
 * Retain both `asked`, in the harness's selection vocabulary, and the model
 * id `wasReported` at tap time, absent if none was reported. Clear the switch
 * arrow when the reported id changes from `wasReported`. Comparing against
 * `asked` would fail when the harness accepts aliases but reports full ids. */
export interface HarnessModelSwitch {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  /** Distinguish separate failed switch attempts for message dismissal. */
  readonly nonce?: string;
  readonly asked: string;
  readonly wasReported?: string;
  readonly result?: string;
  readonly detail?: string;
}

/** The interface preserves unknown server `result` values so a newer outcome cannot leave
 * the sheet pending forever. The view uses a fallback for unknown values.
 * Keep the harness's `detail` sentence, such as Claude's compaction refusal,
 * because it can explain more than the result word alone. */
export interface CompactStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
  /** Distinguish separate failed compaction attempts for message dismissal. */
  readonly nonce?: string;
  readonly result?: string;
  readonly detail?: string;
}

/** The model holds decision outcomes outside card DOM, which trace updates rebuild.
 * Key by session and request because several cards can be pending in one
 * session. Readonly maps at both levels reject nested mutation in transitions.
 * See `decided` in `model/approvals.ts`. */
export interface ApprovalsState {
  readonly byModel: ReadonlyMap<string, ReadonlyMap<string, ApprovalStatus>>;
}

/** The model holds removal mode, confirmation, outcome, and request counts together
 * because their transitions depend on each other. Changing edit mode clears
 * confirmation, opening a sheet clears prior feedback, and losing the link
 * disarms controls without clearing the outcome. The `asks` counts let
 * `forgetEvent` distinguish a first `not-found` from a duplicate request for
 * an already removed session. Only the latter closes confirmation as success. */
export interface RemovalState {
  readonly editing: boolean;
  readonly confirming: string | null;
  readonly forget: ListView['forget'];
  readonly asks: ReadonlyMap<string, number>;
  /** Header tree removal has reducer state separate from landing bulk removal. */
  readonly tree: BulkRemovalState;
}

/** Replace `notify` on every valid `notify_state`: each frame contains the
 * complete device subscription set. Merging would retain removed alerts.
 * Readonly sets reject in-place changes by transitions. The `pushed` flag
 * records device-level transport independently from session routing. See
 * `setNotify` and `pushResult` in `model/alerts.ts`. */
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
  readonly root: RootState;
  readonly devices: DevicesState;
  readonly bulkRemoval: BulkRemovalState;
  /** Weekly limits displayed in Settings. */
  readonly limits: LimitsState;
  /** Nonce-to-id snapshots outlive Edit mode so a valid late acknowledgement
   *  can finish cross-slice explorer cleanup after navigation. */
  readonly pendingBulkRemovalIds: ReadonlyMap<string, readonly string[]>;
  /** Header tree request correlation is independent of landing selection. */
  readonly pendingHeaderRemovalIds: ReadonlyMap<string, readonly string[]>;
  /** The newest launch-model request and its displayed outcome. Null until
   * the operator selects a harness row. */
  readonly launchModels: LaunchModelsAsk | null;
  /** The field holds request state. The shell's `PathMessageCache` holds resolved
   * message candidates and is updated through effects. */
  readonly pathLinks: PathLinksState;
  /** The open found conversation's pending request and deferred history request.
   * Null without an open found conversation. The shell's `FoundFollow` holds
   * pages and the refresh timer. */
  readonly foundAsk: FoundAskState | null;
}

/** Require exhaustive effect dispatch with a `default` assignment to
 * `never` in `perform`. TypeScript permits missing cases in a void-returning
 * switch without that check, silently discarding newly added effects. */
export type Effect =
  // Prevent a usage deadline from overwriting an explicit refusal.
  | { kind: 'cancel-usage-deadline' }
  // Persist ids after first display so replay cannot redisplay installed results.
  | { kind: 'remember-installed'; ids: readonly string[] }
  // Persist the echoed key's progress so reload resumes fingerprint setup
  // instead of offering to send it again.
  | { kind: 'mark-deploy-key-sent'; publicHex: string }
  // Remove only the key the server rejected as different. Reload must
  // agree with setup feedback without deleting a replacement key.
  | { kind: 'forget-deploy-key'; publicHex: string }
  | { kind: 'expire-installed'; request_id: string; after_ms: number }
  // Start result expiry after visible display, not on receipt.
  | { kind: 'expire-root-result'; request_id: string; after_ms: number }
  // Deploy expiry uses a lifetime measured from receipt on this device.
  // Root expiry uses `expires_at` in wall-clock milliseconds. An answer
  // supersedes either timer, and approved root commands cannot expire locally.
  | { kind: 'expire-deploy-card'; request_id: string; lifetime_ms: number }
  | { kind: 'expire-root-card'; request_id: string; expires_at: number }
  // Send the public key and report `enroll-sent` or `enroll-unsent` for
  // the same enrolment attempt.
  | { kind: 'send-deploy-enroll'; attempt: number; publicHex: string }
  // Report `enroll-expired` if no echo arrives within `after_ms`. Register
  // the timer with app timers so stopping the app cancels it.
  | { kind: 'expire-enroll'; attempt: number; after_ms: number }
  // Report `devices-ask-sent` and `limits-ask-sent` so the model can retry
  // unsent Settings requests on reconnect.
  | { kind: 'send-list-devices' }
  | { kind: 'send-usage-limits' }
  // Report `chat-receipt-overdue` after the receipt deadline. Mark delivery
  // unknown without resending.
  | { kind: 'expire-chat-receipt'; nonce: string; after_ms: number }
  // Update the shell's message cache, marking candidates checked and
  // retaining resolved paths. A null result means no path resolved.
  | { kind: 'apply-path-results'; modelId: string; messages: ReadonlyMap<number, readonly string[]>;
      results: ReadonlyMap<string, string | null> }
  // After an undecided request, retry its messages only on their next render.
  | { kind: 'release-path-messages'; modelId: string; seqs: readonly number[] }
  // Fold the page into the screen according to the request's cursor kind.
  | { kind: 'found-page'; answer: FoundAnswer }
  | { kind: 'found-silence'; foundId: string }
  // Request history when the reader reaches the top with no request
  // pending, or when a queued history request is released.
  | { kind: 'found-history-wanted'; foundId: string }
  | { kind: 'subscribe'; channel: string; mode: 'live' | 'from-zero' }
  | { kind: 'report-error'; message: string }
  // Use the `send-` prefix consistently for outbound request effects.
  | { kind: 'send-browse'; path: string }
  | { kind: 'send-finished-list'; parentId: string; topId: string; after?: string }
  | { kind: 'send-finished-ids'; topId: string; ids: readonly string[] }
  // An absent offset lets the server resolve either a directory or file.
  // A present offset requests a file window. Do not default absence to zero,
  // which explicitly requests the file's first window. `Conn.sendRead`
  // serializes the offset only when supplied.
  | { kind: 'send-read'; modelId: string; path: string; offset?: number }
  // Continuations of an open file require an offset and return only file
  // windows. General `send-read` can instead return a directory listing.
  // Keep this effect's name distinct from the `read-window` event so tests
  // can distinguish an emitted effect from an unchanged input event.
  | { kind: 'send-read-window'; modelId: string; path: string; offset: number }
  // One part of an editor save, signed. The shell reports a send that throws
  // as `write-unanswered` for that part, so the save ends.
  | { kind: 'send-write-part'; modelId: string; path: string; uploadId: string; part: number; parts: number;
      baseSha256: string; text: string }
  // Put a kept draft's text into the open editor as one undoable edit.
  | { kind: 'restore-editor-text'; modelId: string; path: string; text: string }
  // A save that stayed on the file landed: the open editor's text is the
  // saved text, so it becomes the editor's baseline and the file is clean.
  | { kind: 'mark-editor-saved'; modelId: string; path: string }
  // Sign preview requests: the response is an HTTP capability URL usable
  // without a Noise session, unlike ordinary reads. The connection returns
  // a nonce, but model transitions consume the resulting events instead.
  | { kind: 'send-preview'; modelId: string; path: string }
  // Sign the open for this `screen`. The shell reports the nonce as
  // `app-open-sent` after every send, including page return and reconnect.
  // Only an answer to the newest nonce can update the screen.
  | { kind: 'send-open-app'; modelId: string; path: string; screen: string }
  // Close is unsigned and produces no response. It cancels pending opens
  // for this screen and stops its app.
  | { kind: 'send-close-app'; modelId: string; path: string; screen: string }
  // Persist locations on successful answers, never on taps, so reopening
  // cannot restore a refused path instead of the last readable location.
  | { kind: 'save-explorer-location'; modelId: string; path: string }
  // Remove persisted explorer references when their session is removed.
  | { kind: 'forget-explorer-location'; modelId: string }
  // Emit `reserve-cache` before `expand-gap`. Pagination fetches oldest-first,
  // so front eviction can discard fetched pages as subsequent pages arrive.
  // Reserve once per expansion, not once per page. See `expandGap` in `model/trace.ts`.
  | { kind: 'reserve-cache'; channel: string; count: number }
  | { kind: 'expand-gap'; channel: string; limit?: number }
  // Return the synchronously minted nonce to the caller for chat correlation.
  // See `perform`'s overload in `app.ts`.
  | { kind: 'send-chat'; modelId: string; text: string; nativeGeneration?: number }
  // Stop and resume mint nonces, but callers consume their `ConnEvent`
  // outcomes rather than return values. Their effects return void.
  | { kind: 'send-stop'; modelId: string }
  | { kind: 'send-resume'; modelId: string; prompt?: string }
  // Approval outcomes use events, so callers do not need the minted nonce.
  // See `send` in `model/approvals.ts`.
  | { kind: 'send-approval'; modelId: string; requestId: string; decision: ApprovalDecision; targetKind?: 'write_grant' }
  // Forget outcomes use events, so callers do not need the minted nonce.
  // See `requestForget` in `model/removal.ts`.
  | { kind: 'send-forget'; modelId: string }
  | { kind: 'send-forget-many'; modelIds: readonly string[] }
  // Notification routing arrives in `notify_state`, with no synchronous
  // correlation return. See `setNotify` in `model/alerts.ts`.
  | { kind: 'send-notify'; modelId: string; on: boolean }
  // Push registration returns a promise without a corresponding wire frame.
  // The composition point awaits `perform` and applies `pushResult` rather
  // than allowing effect execution to assign `pushed` directly.
  | { kind: 'subscribe-push' }
  // Return the launch nonce synchronously so the shell records it before
  // any acknowledgement can match. Pass the harness explicitly: defaulting
  // during sending could start a different harness from the one selected.
  | { kind: 'send-launch'; path: string; create: boolean; harness: Harness; name: string; coordinator: boolean;
      on?: LaunchOn };

export type Transition<S> = { state: S; effects: Effect[] };
