import type { Origin } from '../model/types.js';
import type { BulkRemovalScope } from '../model/bulk-removal.js';
import type { DictationTarget } from '../dictation.js';
import type { RootCommand } from '../model/root.js';
import type { LaunchModelEntry } from '../wire.js';

/** Harness values are the exact serialized and signed strings. The wire omits
 * Claude's default value, so parsing supplies `claude-code` instead of
 * carrying absence or an unknown variant into the app. */
export type Harness = 'claude-code' | 'codex';

/** The wire provider identifies a model service outside the harness vendor.
 * Only local Ollama for Codex is supported. */
export type Provider = 'ollama';

/** The Ollama launch row pairs Codex with its provider. */
export interface LaunchRow {
  harness: Harness;
  provider?: Provider;
}

/** The centred wheel model and optional provider are included in the signed
 * launch payload. */
export interface LaunchOn {
  provider?: Provider;
  harnessModel: string;
}

/** Remain `asking` until an answer, refusal or deadline. Use `unreachable`
 * for either an unavailable list source or no response. Refusals carry the
 * same sentence used on the landing. */
export type LaunchModelsView = { readonly row: LaunchRow } & (
  | { readonly state: 'asking' }
  | { readonly state: 'unreachable' }
  | { readonly state: 'refused'; readonly sentence: string }
  | {
      readonly state: 'models';
      readonly models: readonly LaunchModelEntry[];
      readonly recent: readonly string[];
      readonly default?: string;
    });

/** One model a resident offers: `id` is what a switch sends, `label` the
 * harness's name for it, `resolved` the model id it runs when the harness
 * says. */
export interface HarnessModelEntry {
  readonly id: string;
  readonly label: string;
  readonly resolved?: string;
}

export interface ModelRow {
  readonly id: string; readonly state: string; readonly last_activity: number;
  /** Hideable immediate children, including the failed subset. Missing counts
   * on older rows mean zero. */
  readonly finished_children?: number;
  readonly failed_children?: number;
  /** Older servers can omit the normalized name. Only those rows use the
   * directory/id fallback in `residentDisplayName` for action labels. */
  readonly name?: string;
  /** Optional state explanation, such as failure to run the harness. This
   * explains the displayed row rather than creating a separate alert. */
  readonly reason?: string;
  /** The working directory provides a recognizable label instead of a generated
   * id. Older servers may omit it. */
  readonly dir?: string;
  /** Registration time in milliseconds since the epoch. */
  readonly created_at?: number;
  /** The count covers blocked approval requests, whose cards remain in the trace.
   * Absent means zero, including on servers that predate approval counts. */
  readonly pending_approvals?: number;
  /** Parsing supplies the default harness when the wire omits it. Require the
   * normalized value here so ordinary Claude rows do not acquire an unknown
   * badge. */
  readonly harness: Harness;
  /** Whole-percent context usage. Absent means unreported, displayed as a
   * dash instead of an empty ring. Values can exceed 100, as documented by
   * the harness. */
  readonly context_pct?: number;
  /** Tokens used can be reported without `context_window`. Preserve that
   * state: a dash then means usage was reported without a window size, not
   * that the shim reported nothing. The sheet gives those cases different
   * explanations. */
  readonly context_used?: number;
  /** Context window size in tokens. */
  readonly context_window?: number;
  /** The harness's reported automatic-compaction threshold. Codex does not
   * report one, so omit the sheet line instead of deriving a threshold. */
  readonly context_threshold_pct?: number;
  /** The reported AI model, distinct from resident `id` and the resident
   * identifiers called `model_id` elsewhere. Absent means unreported,
   * including for older shims, and the sheet explains the absence.
   *
   * Use this row for both header model and pending arrow. The trace-derived
   * `TraceState.harnessModels` is only a fallback for older shims. Mixing
   * sources with different latencies can clear the arrow while still showing
   * the old model. */
  readonly harness_model?: string;
  /** Absent for residents served by their harness vendor. Ollama supplies the
   * only supported non-default provider. */
  readonly provider?: Provider;
  /** The model offers are the harness's strings, unchanged. Do not derive them
   * from the current model: offers can be aliases such as `opus` while
   * reports contain full ids such as `claude-opus-5`. Absent means
   * unreported. Offer no selection in that case, consistent with
   * control-plane refusal of an unlisted model. */
  readonly harness_models?: readonly string[];
  /** The same offered models as `harness_models`, in the same order, each with
   * the harness's own name for it. `id` is what a switch sends. Absent for a
   * resident that reported no names, such as one started before they existed;
   * show `harness_models` then. */
  readonly harness_model_entries?: readonly HarnessModelEntry[];
  /** A display flag for a requested but unconfirmed kill, separate from the
   * persisted lifecycle state. Show `Stopping…` and retain the live grouping
   * until termination is confirmed. Missing on older servers means false. */
  readonly stopping?: boolean;
  /** Display the server's observed stop delay verbatim: only that side has
   * unit observations. Absence adds no line, avoiding redundant notes on
   * routine stops, which normally finish in well under a second. */
  readonly stopping_note?: string;
}

export interface StopStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged' | 'not-sent';
  readonly mode: 'interrupt' | 'stop';
  readonly result?: string;
  /** Key dismissal by this Stop's nonce so a later Stop is shown again. The
   * `stopEvent` function always supplies it. Optional only for isolated view
   * callers. */
  readonly nonce?: string;
}

/** Resume has no mode field. Its result string carries the outcome, including
 * success, lifecycle refusals and safety failures. */
export interface ResumeStatus {
  readonly state: 'pending' | 'acknowledged' | 'unacknowledged' | 'not-sent';
  readonly result?: string;
  /** Key dismissal per resume attempt, as for `StopStatus.nonce`. Optional
   * for isolated view callers. */
  readonly nonce?: string;
}

/** Chat status shows only the latest undelivered or unknown-delivery chat,
 * without a pending indicator. A `chat_ack` supplies a refusal, or the receipt
 * deadline supplies unknown delivery. Successful delivery clears this status
 * and the conversation displays the resident's echo or reply. Retain the
 * sent text locally because acknowledgements do not contain it. */
export interface ChatStatus {
  readonly text: string;
  readonly reason: string;
  /** Identify the send so undelivered text is restored exactly once. Repeated
   * renders must not refill a field that the operator deliberately emptied. */
  readonly nonce: string;
  /** No receipt arrived before the device deadline. Show unknown delivery,
   * never assert non-delivery. The reason is empty. A late receipt replaces
   * this status. */
  readonly unknown?: true;
}

/** The control plane reads `reply` only for `answer` and `suggestion` only
 * for `allow`. Invalid decision words leave the request pending.
 *
 * Return a harness's offered rule unchanged. The control plane forwards it
 * only if it equals an actual offer. A changed offer is dropped while the
 * allow proceeds without a rule. */
export interface ApprovalDecision {
  decision: 'allow' | 'decline' | 'answer';
  reply?: string;
  /** A multi-question card's note is separate from `reply`. Adapters split
   * the joined reply on `", "` to assign option labels to questions. A note
   * embedded there would be split at commas and could become an unintended
   * choice.
   *
   * Omit empty notes. A note alone can answer a card with options, allowing
   * instructions without selecting an unwanted option. The control plane
   * rejects an answer with neither reply text nor a note. */
  note?: string;
  suggestion?: unknown;
}

/** Approval status preserves unfamiliar result strings so the operator can
 * still inspect them.
 * Unacknowledged is a distinct state: a payload signed for
 * another action receives no answer, so a button tap can end without a
 * result. */
export interface ApprovalStatus {
  requestId: string;
  /** Distinguish attempts at the same request so dismissing one does not hide
   * another. */
  nonce?: string;
  state: 'pending' | 'acknowledged' | 'unacknowledged';
  result?: 'resolved' | 'stale' | 'undelivered' | 'busy' | 'invalid' | string;
}

/** App state holds list editing, confirmation and removal outcome. The DOM
 * is rebuilt on activity updates and cannot retain an editing mode itself. */
export interface ListView {
  readonly editing: boolean;
  /** Resident id with an open confirmation, or null. */
  readonly confirming: string | null;
  /** Hidden finished descendants established by a complete removal traversal. */
  readonly finishedRemovalCount?: number;
  /** The notification set is server-confirmed and per-device, echoed after every
   * change. Phones viewing the same resident retain independent preferences. */
  readonly notify: ReadonlySet<string>;
  /** The browser's push-subscription capability is separate from the server's
   * per-session routing preference. False means subscription failed or push
   * is unavailable. True means a subscription was obtained and handed to the
   * link, not acknowledged by the server: suppress the warning without
   * claiming successful delivery. Absent means no attempt yet. */
  readonly canReceiveAlerts?: boolean;
  /** Removal status preserves the control plane's result, including unfamiliar
   * strings, for display. Known results include `forgotten`, `not-found`,
   * `running`, `starting`, `handing-off`, `attached`, `in-use`,
   * `maybe-in-use`, `unreachable`, `failed` and `busy`. */
  readonly forget?: {
    readonly modelId: string;
    readonly state: 'pending' | 'acknowledged' | 'unacknowledged';
    readonly result?: string;
    /** A repeated removal changes the interpretation of `not-found` from no
     * matching session to already absent after an earlier attempt. It does
     * not establish which attempt removed the record. */
    readonly repeat?: boolean;
    /** Key dismissal by nonce so identical outcomes from separate attempts
     * remain distinct. Isolated callers can fall back to the outcome fields. */
    readonly nonce?: string;
  };
  /** The latest activity or notification snapshot had an unknown shape and
   * was ignored in full, so the view may be stale. Expose that fact without
   * parser field names. Clear it when a later frame of the same kind parses. */
  readonly frameError?: boolean;
  /** Collect refused commands with no session trace, such as malformed
   * launches, on the landing. A supplied id does not create a trace channel.
   * Session-specific refusals remain in that session's trace.
   *
   * Store protocol command/reason strings and time, newest first. Compose
   * readable sentences on this client. Omit sender identity: these records
   * report the refused operation without attributing it to a device. */
  readonly refusals?: readonly { readonly command: string; readonly because: string; readonly at: number }[];
}

export interface Handlers {
  onOpenModel(id: string): void;
  /** Open any file: a reply link, a row, a link in rendered Markdown, the forward
   * bracket. Without this handler, path links stay plain code. `size` is a
   * listing row's; without it a PDF is read before it opens. */
  onOpenFile?(modelId: string, path: string, from: Origin, size?: number): void;
  onFileBack?(): void;
  /** Open an attributed immediate child only after validating its current
   * `parent_id` against the requested parent. */
  onOpenSpawnedChild?(parentId: string, childId: string): void;
  onListFinishedChildren?(parentId: string, topId: string, after?: string): void;
  onOpenSpawnedPane?(ownerId: string): void;
  onShowConversationPane?(ownerId: string): void;
  /** Open the parent's composer with a relay draft addressed to the child.
   * The operator edits and sends it. */
  onAskParentRelay?(ownerId: string, childId: string): void;
  /** Open the read-only conversation of a Claude Code process discovered
   * inside `ownerId`. */
  onOpenFoundProcess?(ownerId: string, foundId: string): void;
  onCancelNative?(modelId: string, nativeGeneration: number): void;
  onBack(): void;
  /** Native sends include the generation rendered by the stable composer at
   * confirmation. Independent sends omit it for wire compatibility. */
  onSend(modelId: string, text: string, nativeGeneration?: number): void;
  // Report the composer value on every `input`, including programmatic clear
  // and restore events. Required so a view that builds a composer without
  // draft reporting fails to compile. An unrecorded draft looks like one
  // discarded deliberately, with the difference visible only on the phone.
  // Do not rely on render-time DOM reads, which capture only the last
  // redraw's value.
  //
  // During `renderSession`, `restoreUndeliveredDraft` can invoke this
  // handler once per failed-send nonce. Every assignment to `appState` in
  // `app.ts` must read the live binding at assignment time. Computing a next
  // state before `rerender()` and assigning it afterward would overwrite
  // this draft update. This handler must not call `rerender()`, which would
  // re-enter a partially refreshed session.
  onDraftChanged(modelId: string, text: string): void;
  /** A tap on a microphone: the composer's or the editor's. The first tap
   * starts dictation inside the tap's own gesture and the next one stops it.
   * Optional for isolated views, supplied by the application. */
  onDictationTap?(modelId: string, target: DictationTarget, event: PointerEvent): void;
  // Stop uses the kill path: freeze the cgroup, send SIGKILL and confirm the
  // unit is gone. The protocol's interrupt mode has the same kill path but
  // relaunches afterward. This UI requests Stop only, leaving relaunch
  // timing to a separate operator action.
  onStop(modelId: string): void;
  // Resume at the operator's chosen time. An optional prompt becomes initial
  // input to the resumed session. Pick up with no text passes no prompt and
  // is valid.
  // True when the Pick up left the phone; the composer is cleared only then.
  onResume(modelId: string, prompt?: string): boolean;
  // Use an explicit edit mode instead of per-row destructive swipes,
  // avoiding accidental removal while scrolling.
  onToggleEdit(): void;
  // Open a removal confirmation, or close it for null. Separate requesting
  // confirmation from deleting the record and trace, which cannot be undone.
  onConfirmForget(modelId: string | null): void;
  // Delete the registry record and trace while preserving the working
  // directory. The confirmation must distinguish those effects.
  onForget(modelId: string): void;
  /** Only the landing and Spawned pane render their respective
   * multi-selection controls. */
  onBulkEdit?(scope: BulkRemovalScope): void;
  onBulkToggle?(modelId: string): void;
  onBulkSelectAll?(): void;
  onBulkConfirm?(): void;
  onBulkCancel?(): void;
  onBulkExit?(): void;
  onBulkSend?(): void;
  // Change notification routing per session and device, off until requested.
  // Keep it separate from the browser's push subscription: this selects
  // which sessions may use that subscription, avoiding alerts for every
  // session.
  onSetNotify(modelId: string, on: boolean): void;
  // Sign a complete decision and its request identity because it authorizes
  // a blocked operation. Submit the decision on the card's action only while
  // the session can still receive it.
  onApproval(modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant'): void;
  /** Omit the Settings gear when no handler is supplied instead of rendering
   * an inert control. */
  onOpenSettings?(): void;
  onCloseSettings?(): void;
  // Root the explorer at this resident's working directory, with no access
  // above it. Identical relative paths can resolve differently across sessions.
  // Omit the header button when no handler is supplied so it cannot be inert.
  // Walkthrough and device checks exercise the wired route from a conversation.
  onOpenFiles?(modelId: string): void;
  /** Path of the last file opened from the open resident. The forward
   * bracket shows only while this is set and `onOpenFile` exists. */
  lastFile?: string;
  /** Omit the context gauge when no handler is supplied instead of rendering
   * an inert control. */
  onOpenContext?(modelId: string): void;
  /** Request compaction only after opening its confirmation sheet. */
  onCompact?(modelId: string): void;
  onCloseCompact?(): void;
  /** The session title opens the model sheet. Without a handler, retain
   * a plain heading rather than an inert control. */
  onOpenModelPicker?(modelId: string): void;
  onCloseModelPicker?(): void;
  /** Send the offered model string unchanged. Offers can be aliases while
   * reported model names are full ids, so translating would sign a guessed
   * choice. Selection submits immediately from the sheet, without another
   * confirmation step. */
  onSetHarnessModel?(modelId: string, harnessModel: string): void;
  onOpenBrowser(): void;
  onBrowse(path: string): void;
  /** The signed launch payload includes the chosen harness. Require it
   * at this interface so an omitted choice fails compilation rather than
   * starting another harness. Create the directory when requested. */
  onLaunch(path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn): void;
  /** Request offers whenever a harness row is chosen. Without this handler,
   * render neither the Ollama row nor the model wheel. */
  onAskLaunchModels?(row: LaunchRow): void;
  onCloseBrowser(): void;
  /** Approve the staged request after a slide and deploy-key PIN entry. Pass
   * the PIN unchanged. The deploy field strips non-digits as typed, but this
   * handler does not enforce that restriction.
   *
   * Optional for callers that never render deploy controls. A card without
   * this handler provides no approval path instead of an inert action. */
  onDeployApprove?(requestId: string, pin: string): void;
  onDeployDecline?(requestId: string): void;
  /** Approve the frozen command and directory snapshot displayed by the root
   * card using the deploy PIN. Optional for callers without root controls. */
  onRootApprove?(command: RootCommand, pin: string): void;
  onRootDecline?(command: RootCommand): void;
  /** Persist dismissal on this device so replay cannot restore the root
   * result line. */
  onRootResultDismissed?(requestId: string): void;
  /** Generate, wrap, save and register this device's deploy-signing key
   * before the updater can accept its approval signatures. The handler
   * receives the chosen PIN unchanged, not a key. The enrolment view
   * requires typing the PIN twice to avoid wrapping a key with an unintended
   * PIN.
   *
   * Optional for callers without enrolment controls. Without it, expose no
   * action to start enrolment. */
  onDeployEnroll?(pin: string): void;
  /** Resend the existing deploy key when the server has not echoed it. Create
   * no key and request no PIN. */
  onDeployResend?(): void;
  /** Confirm that the operator entered the fingerprint at the computer and
   * tapped Done. */
  onDeployKeyDone?(): void;
}

export interface BrowseView {
  readonly path: string;
  /** The server supplies null at the root. Never derive the parent in the
   * view. */
  readonly parent: string | null;
  /** Breadcrumbs use the server's resolved root. Until supplied, label it
   * `/` rather than assuming `~`. */
  readonly root?: string;
  readonly entries: ReadonlyArray<{ readonly name: string; readonly sessions: number; readonly modified: number }>;
  /** The count covers residents in the displayed directory, separate from child
   * entries. Absent until the listing frame supplies it. */
  readonly here_sessions?: number;
  /** Client projection of an existing top-level resident in the canonical
   * workspace. This is a display warning, not an authorization check. */
  readonly occupied_workspace?: boolean;
  /** Current activity-snapshot names. The server revalidates uniqueness on
   * receipt of the signed launch. */
  readonly resident_names?: readonly string[];
  /** The occupant is matched by directory against the session list so the warning
   * can offer its conversation. Differently spelled paths leave it absent
   * while the occupancy warning remains. The control plane permits another
   * resident in the same folder, so the warning leaves launch available. */
  readonly occupant?: string;
  readonly error?: string;
  readonly errorDetail?: string;
  /** Outcome text for the latest launch from this directory. */
  readonly notice?: string;
  /** Whether the notice reports progress (neutral) or a refusal (the red message). Absent keeps today's look. */
  readonly noticeTone?: 'progress' | 'refusal';
  /** The server's words behind the notice's disclosure, when its line could
   *  not carry them. */
  readonly noticeDetail?: string;
  /** Absent until a harness row has been selected and its offers requested. */
  readonly launchModels?: LaunchModelsView;
}
export type { SessionState, SessionMode } from './session-parts.js';
