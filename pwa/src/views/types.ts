import type { BulkRemovalScope } from '../model/bulk-removal.js';
import type { DictationTarget } from '../dictation.js';
import type { RootCommand } from '../model/root.js';
import type { LaunchModelEntry } from '../wire.js';

/** Which harness a resident runs. The wire words, exactly: the control plane
 *  serializes these strings and a launch signs one of them.
 *
 *  Two values and no third for "unknown" — every resident has a harness. On
 *  the wire a Claude row carries no `harness` key at all (the server skips
 *  serializing its default), so an absent field is read as `'claude-code'`
 *  where it is parsed, never carried through the app as an absence. */
export type Harness = 'claude-code' | 'codex';

/** Who serves a resident's model when it is not the harness's own vendor. The
 *  wire word, exactly. One value: Ollama on this computer, for Codex only. */
export type Provider = 'ollama';

/** One row of the launch picker's harness group: the harness, and for the
 *  Ollama row the provider that serves its model. */
export interface LaunchRow {
  harness: Harness;
  provider?: Provider;
}

/** What a launch carries beyond the harness: the model centred on the wheel
 *  at the tap, and for the Ollama row its provider. Both travel inside the
 *  signed launch payload. */
export interface LaunchOn {
  provider?: Provider;
  harnessModel: string;
}

/** One harness row's models for the launch wheel, as the app last heard them.
 *  `asking` until an answer, a refusal or the deadline; `unreachable` covers
 *  both the list's source not answering and no answer arriving at all;
 *  `refused` carries the reason's sentence, the one the landing uses. */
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

export interface ModelRow {
  id: string; state: string; last_activity: number;
  /** Hideable direct children, including the failed subset. Old rows mean zero. */
  finished_children?: number;
  failed_children?: number;
  /** The normalized resident identity. Optional for activity rows produced by
   *  servers predating named residents; actions use the directory/id fallback
   *  in `residentDisplayName` only for those legacy rows. */
  name?: string;
  /** Why the row is in the state it shows, where the state alone does not say
   *  — a resident whose harness could not be run, say. Absent on almost every
   *  row: it explains one the user is already looking at, it is not an alert. */
  reason?: string;
  /** The directory the resident works in, so a row can lead with a place the
   *  operator recognises rather than a generated id. Optional: a server that
   *  predates the field simply does not send it. */
  dir?: string;
  /** When the resident was registered, ms since the epoch. */
  created_at?: number;
  /** How many requests this resident is currently blocked on, asking the
   *  operator for a decision — the count, not the requests themselves; the
   *  card belongs in the trace. Absent rather than sent as zero, the
   *  overwhelmingly common case: a server that predates the field simply
   *  does not send it, and a row with nothing pending looks exactly like one
   *  from a server that has never heard of an approval. */
  pending_approvals?: number;
  /** Which harness this resident is. Required here, and never optional: every
   *  resident is one harness or the other, and a row that could say neither
   *  would put an "unknown" badge on the commonest session there is. The wire
   *  omits the field for the default, and `parseModelRow` settles that — the
   *  view is handed a decided value. */
  harness: Harness;
  /** How full this resident's context is, as a whole percentage.
   *
   *  Absent means the resident has not reported, which is a different fact from
   *  nought and is drawn differently — a dash, never an empty ring. It can
   *  exceed 100: the harness documents its own figure as "0-100+". */
  context_pct?: number;
  /** Tokens in use, for the sentence that names them. The percentage alone
   *  cannot say "about 124,000 of 200,000".
   *
   *  **Present with `context_window` absent is a state, not an accident.** It
   *  means a harness reported what it had used without saying how large its
   *  window is, so there is no percentage to compute — and the gauge shows a
   *  dash for a *different reason* than a session whose shim never reported.
   *  The two get different sentences, and explaining one with the other is a
   *  confident wrong answer. All four absent is "nobody reported"; this one
   *  alone is "somebody did, and could not say against what". */
  context_used?: number;
  /** The window those tokens are measured against. */
  context_window?: number;
  /** Where the harness compacts itself, where it says so at all. Absent on
   *  every Codex row — that harness reports how full it is and not what it does
   *  about it — so the sheet omits its line rather than inventing a number. */
  context_threshold_pct?: number;
  /** The AI model this resident reported running, in the harness's own words.
   *
   *  **Not `id`, which is the resident.** In this app `model_id` and the
   *  activity map's `models` mean residents; this is the model behind one.
   *
   *  Absent means *not reported*, which is a different fact from any value: it
   *  is what a shim older than this field looks like, and the sheet says so in
   *  a sentence rather than leaving a blank where a name goes.
   *
   *  This row is the single source for both the banner's title and the pending
   *  arrow. `TraceState.harnessModels` — captured off a Claude `init` record —
   *  is a fallback for exactly one case, a resident whose shim predates this
   *  field, and nothing else: the two have different latencies, so reading the
   *  title from one and the arrow from the other puts an arrow-cleared-but-old-
   *  model frame on the operator's screen. */
  harness_model?: string;
  /** Who serves this resident's model, where it is not the harness's own
   *  vendor. Absent for every resident that is not on Ollama. */
  provider?: Provider;
  /** Which models this resident's harness offers, in its own vocabulary, so
   *  the sheet draws a button per entry.
   *
   *  Sent rather than derived. `harness_model` cannot answer it — one harness
   *  is offered aliases (`opus`) and reports full ids (`claude-opus-5`), so a
   *  list computed from the current value would be a guess drawn as a
   *  confident claim about what the operator is paying for.
   *
   *  Absent means *not reported* here too, and the sheet offers nothing rather
   *  than guessing: a resident that named no list can be sent no model, and
   *  the control plane refuses one anyway. */
  harness_models?: readonly string[];
  /** Whether a stop for this resident is in flight right now.
   *
   *  **Derived for display; not a seventh state word.** The server's six
   *  states are what its record on disk says, and a kill that has been
   *  ordered and not yet confirmed is a fact about the process running it. A
   *  row carrying this is drawn as `Stopping…` and stays in the live group: it
   *  is not stopped yet, and filing it under `Stopped` while the kill is still
   *  running would say the one thing nobody can back up.
   *
   *  Absent on a server that predates the field, which reads as `false` — the
   *  behaviour every build before this one had. */
  stopping?: boolean;
  /** What is holding the stop up, in the server's own sentence, where it has
   *  positively observed something.
   *
   *  Absent is the ordinary case and says nothing at all: almost every stop is
   *  over in well under a second, and a line under every one of them is a line
   *  nobody reads. Shown verbatim rather than mapped to a word chosen here —
   *  the server is the only side that saw the unit. */
  stopping_note?: string;
}

/** What became of a stop the user asked for, as the detail view shows it. */
export interface StopStatus {
  state: 'pending' | 'acknowledged' | 'unacknowledged';
  mode: 'interrupt' | 'stop';
  result?: string;
  /** The stop's own nonce: which stop this is. A dismissed banner stays
   *  dismissed for that stop and comes back for the next one. Always set by
   *  `stopEvent`; optional only so a status built by hand for a screen
   *  rendered in isolation need not invent one. */
  nonce?: string;
}

/** What became of a resume the user asked for, as the stopped-session view
 *  shows it. There is only one kind of resume — no `mode` field, unlike a
 *  stop's — so the result vocabulary itself (`resumed`, `not-found`,
 *  `starting`, `already-running`, `handing-off`, `unreachable`, `no-session`,
 *  `in-use`, `failed`) carries the whole outcome. */
export interface ResumeStatus {
  state: 'pending' | 'acknowledged' | 'unacknowledged';
  result?: string;
  /** The pick-up's own nonce, for the reason `StopStatus.nonce` is carried,
   *  and optional on the same terms. */
  nonce?: string;
}

/** What became of the most recent chat sent on a session, as the session view
 *  shows it. Unlike a stop or a resume, there is no `pending` state to show
 *  while it is in flight, so the first thing this ever carries is the control
 *  plane's own answer, arriving as a `chat_ack`. Only the failing outcome is
 *  held here: a delivered chat is confirmed the way it always was, by the
 *  resident's own reply landing in the trace, so there is nothing for this to
 *  add once `delivered` comes back true. `text` is the device's own record of
 *  what it sent — the ack itself does not carry it — kept so the message that
 *  never arrived can still be shown, rather than leaving the mark to explain a
 *  bubble that is not there. */
export interface ChatStatus {
  text: string;
  reason: string;
  /** The ack's own nonce, carried through so the session view can tell one
   *  failure from the next: it must give the operator's words back into the
   *  composer exactly once per failure, not on every render this status
   *  happens to still be sitting in state — the second time, the field is
   *  empty because the operator emptied it on purpose. */
  nonce: string;
  /** No receipt came within the device's deadline, so whether the message
   *  arrived is not known. Drawn as `Delivery unknown: "<words>"` and never as not
   *  delivered; `reason` is empty. A receipt that arrives later replaces it. */
  unknown?: true;
}

/** What the operator decided about one request a resident is blocked on.
 *
 *  `reply` is meaningful only on an `answer` and `suggestion` only on an
 *  `allow`; the control plane ignores each on the other decisions. The word
 *  itself is the vocabulary that server knows — anything else comes back as
 *  `invalid` with the request still pending.
 *
 *  `suggestion` is the harness's own "don't ask again" offer, carried back
 *  exactly as it arrived. The control plane forwards only an offer equal to
 *  one the request actually made, so an object rebuilt on this side is
 *  dropped and the allow goes through carrying no rule at all. */
export interface ApprovalDecision {
  decision: 'allow' | 'decline' | 'answer';
  reply?: string;
  /** What the operator wrote about a whole multi-question card, in its own
   *  field rather than inside `reply`.
   *
   *  `reply` is one joined string, and the harness adapters take it apart at
   *  `", "` to work out which tapped label answered which question. A note
   *  carried in there is cut at its commas, and any fragment equal to an
   *  option's label is filed as a choice the operator never made — which is
   *  why a multi-question card offered no way to type at all until this field
   *  existed.
   *
   *  Absent when nothing was written. A note may travel with no answer beside
   *  it: a card whose every question offers options had no way to say "none of
   *  these" without tapping something the operator did not mean. What the
   *  control plane still refuses is an answer carrying neither words nor a
   *  note, which is a malfunction rather than a decision. */
  note?: string;
  suggestion?: unknown;
}

/** What became of a decision this device sent, as the card shows it.
 *
 *  `result` is the control plane's own word — `resolved`, `stale`,
 *  `undelivered`, `busy`, `invalid` — passed through rather than narrowed,
 *  since an outcome this client does not recognise is still an outcome the
 *  operator should see. `unacknowledged` is its own state and not a failing
 *  result: a payload signed for some other action is answered with nothing at
 *  all, so silence is a real outcome of tapping one of these buttons. */
export interface ApprovalStatus {
  requestId: string;
  /** The nonce the decision was signed under, so a second attempt at the same
   *  request is a different message to dismiss than the first. */
  nonce?: string;
  state: 'pending' | 'acknowledged' | 'unacknowledged';
  result?: 'resolved' | 'stale' | 'undelivered' | 'busy' | 'invalid' | string;
}

/** What the session list is doing beyond showing rows: whether the removal
 *  affordance is armed, which row is asking to be confirmed, and what became
 *  of the last removal asked for.
 *
 *  Held by the app rather than the DOM, for the same reason a draft is: the
 *  list is rebuilt from scratch on every activity map, and a mode that lived
 *  in the markup would be switched off by the next frame from the server. */
export interface ListView {
  editing: boolean;
  /** The model id whose confirmation sheet is open, if any. */
  confirming: string | null;
  /** Hidden finished descendants proven by the complete removal walk. */
  finishedRemovalCount?: number;
  /** Model ids this device has notifications on for, as the server last said
   *  them. Not a guess the app maintains: the set is stored per device and
   *  echoed back on every change, so two phones on the same session each show
   *  their own answer and neither shows one the server did not agree to. */
  notify: Set<string>;
  /** Whether this browser has a push subscription for an alert to arrive over.
   *
   *  A bell reports what the *server* will route, which is the only thing it
   *  can honestly report — and is no use at all if nothing on this device can
   *  receive what is routed. `false` is a failure this app watched happen: the
   *  browser refused a subscription, or has no push at all. `true` means one
   *  was obtained and handed to the link; it is not an acknowledgement from the
   *  server, so it is never shown as a reassurance, only used to stay quiet.
   *  Absent where the app has not tried yet. */
  canReceiveAlerts?: boolean;
  /** What became of the last forget asked for. `result` is the control
   *  plane's own word — `forgotten`, `not-found`, `running`, `starting`,
   *  `handing-off`, `attached`, `in-use`, `maybe-in-use`, `unreachable`,
   *  `failed`, `busy` — passed
   *  through rather than narrowed, so an outcome this client does not
   *  recognise is still an outcome the user is shown. */
  forget?: {
    modelId: string;
    state: 'pending' | 'acknowledged' | 'unacknowledged';
    result?: string;
    /** Whether this device had already asked for this session to be removed
     *  before the ask this outcome answers. It changes what one word means:
     *  a `not-found` on a first ask is "there was never anything here", while
     *  on a second it is "it is already gone" — the earlier ask took, and the
     *  daemon is refusing the duplicate rather than the removal. */
    repeat?: boolean;
    /** The ask's nonce, where the app carries it: what the dismiss control
     *  keys this line by, so a later outcome with the same words is still a
     *  new line. Absent, the outcome's own fields stand in for it. */
    nonce?: string;
  };
  /** Whether the most recent control-channel frame this screen depends on
   *  (the activity map, or this device's own notify state) arrived in a
   *  shape the app does not know, and was ignored rather than partly
   *  applied. Not the parser's own reason — the operator has nothing to act
   *  on from a field name — only that something was skipped and the list on
   *  screen may be a moment stale. Retires the moment a later frame of that
   *  kind parses cleanly, the same as `forget` above retires once its own
   *  outcome is superseded. */
  frameError?: boolean;
  /** Commands the server turned away that had no conversation to appear in —
   *  a malformed `launch` names no session, and a refusal will not mint a
   *  trace channel out of an id a sender chose. A refusal that *did* name a
   *  session is a record in that session's trace and is drawn there; these
   *  have nowhere else, so they collect here, at the top of the screen the
   *  operator lands on.
   *
   *  Two machine words and a time, never a sentence. The record deliberately
   *  carries no prose — the words a person reads are composed on this side,
   *  because a closed protocol word rendered as prose reads as a fragment of
   *  source code. It also deliberately does not say which device sent the
   *  refused command: a mark says what happened, not who did it.
   *
   *  Newest first. */
  refusals?: readonly { command: string; because: string; at: number }[];
}

export interface Handlers {
  onOpenModel(id: string): void;
  /** Opens a folder of a resident's, or a page, as an app on a fresh app
   *  screen. Optional on the footing `onOpenFiles` is, so the many callers
   *  that draw no explorer need not stub it; the explorer itself takes it
   *  through `FilesHandlers`, where it is required, and `check:targets`
   *  stubs it here too. */
  onOpenApp?(modelId: string, path: string): void;
  /** A path in a resident's reply was tapped: a page or an app manifest opens
   *  as the app (`opensAsApp`), anything else opens that resident's explorer
   *  on it. Optional on the same footing; without it a reply draws plain code. */
  onOpenPathLink?(modelId: string, path: string): void;
  /** Back from the app screen: leaves it and stops its app. Optional for the
   *  same reason; `renderAppFrame` requires it. */
  onCloseApp?(): void;
  /** The App switch turned off: the tapped file's text in the reader, over
   *  the app, which is kept. Optional for the same reason; `renderAppFrame`
   *  requires it. */
  onOpenAppSource?(): void;
  /** The App switch turned on again: the app, as it was left. Optional for
   *  the same reason. */
  onCloseAppSource?(): void;
  /** Opens one explicitly attributed immediate child from a parent's
   *  conversation outcome link. The app validates the current parent_id
   *  before changing route. */
  onOpenSpawnedChild?(parentId: string, childId: string): void;
  onListFinishedChildren?(parentId: string, topId: string, after?: string): void;
  onOpenSpawnedPane?(ownerId: string): void;
  onShowConversationPane?(ownerId: string): void;
  /** Return to a sub-agent's parent with a message to it already typed,
   *  addressed to that sub-agent, for the operator to finish and send. */
  onAskParentRelay?(ownerId: string, childId: string): void;
  /** Opens the read-only conversation of a Claude Code process found running
   *  inside `ownerId`. */
  onOpenFoundProcess?(ownerId: string, foundId: string): void;
  /** The found conversation's reader reached its top: fetch what came before. */
  onFoundEarlier?(foundId: string): void;
  /** The found conversation's reader reached its bottom. */
  onFoundLatest?(foundId: string): void;
  onCancelNative?(modelId: string, nativeGeneration: number): void;
  onBack(): void;
  /** Native sends include the generation rendered by the stable composer at
   *  tap time; independent chat leaves it absent for wire compatibility. */
  onSend(modelId: string, text: string, nativeGeneration?: number): void;
  // What the composer is holding right now, reported by the composer itself on
  // every `input` event — a keystroke, and equally the field being emptied or
  // refilled by the screen, both of which dispatch one.
  //
  // It exists because the alternative was render *scraping* it: the render
  // path read the live textarea and wrote the draft map before drawing. That
  // is a DOM read and a state write inside rendering, and what it recorded was
  // only ever as fresh as the last redraw. Required rather than optional so a
  // view that builds a composer and forgets to report it is a compile error: a
  // draft silently never recorded looks exactly like a draft correctly
  // discarded, and the difference is only visible on a phone.
  //
  // `renderSession` still writes a draft mid-render, through
  // `restoreUndeliveredDraft` (`session-shell.ts`) firing this same handler —
  // narrower than the old scrape (once per failure nonce, not every render)
  // but the same class of thing. That stays safe only because every
  // assignment to `appState` in `app.ts` reads the *live* binding at the
  // moment of assignment rather than a snapshot taken before `rerender()`
  // runs — a property of all fifteen-odd assignment sites there, not of this
  // handler. An implementation written as `const next = f(appState);
  // rerender(); appState = next;` would silently drop whatever this handler
  // wrote during that `rerender()`. So: an implementation of this handler
  // must not call `rerender()` — doing so would re-enter `renderSession` with
  // the screen it is still building only half refreshed.
  onDraftChanged(modelId: string, text: string): void;
  /** Begins press-and-hold dictation from the composer's original pointer
   * gesture. Optional for isolated view callers; the application supplies it. */
  onDictationPointerDown?(modelId: string, target: DictationTarget, event: PointerEvent): void;
  // Both stop modes take the identical kill path — freeze the cgroup,
  // SIGKILL, confirm the unit is gone — and differ only in what happens
  // afterwards. The app no longer offers that difference as a button: a
  // relaunch is a separate, operator-timed action, so this only ever means
  // stop-and-stand-down.
  onStop(modelId: string): void;
  // A stopped resident is not a dead end: the operator picks the moment it
  // comes back, optionally with a message that becomes the first thing the
  // resumed session sees. `prompt` is absent when Pick up is pressed with
  // nothing typed — resuming bare is a first-class case, not an error.
  onResume(modelId: string, prompt?: string): void;
  // Asks for the records the marker is holding back. `limit` is how many of
  // them one tap means — the newest that many, next to what is on screen —
  // and its absence means all of them, however many that is. The distinction
  // is the whole of the marker's two choices: without it a tap meaning "a bit
  // more" walks an entire conversation through the tunnel.
  onExpandGap(channel: string, limit?: number): void;
  // Arms and disarms the list's removal affordance. A mode rather than a
  // per-row swipe: the one destructive action in the app is not something a
  // thumb should be able to reach by accident while scrolling.
  onToggleEdit(): void;
  // Opens the confirmation for a session, or closes whatever is open when
  // passed null. Removing is the only thing in the app that cannot be undone,
  // so the tap that asks for it and the tap that commits it are separate.
  onConfirmForget(modelId: string | null): void;
  // Commits it: the session leaves the registry and its trace is deleted. The
  // directory it worked in is not touched — that is the whole distinction the
  // confirmation exists to make.
  onForget(modelId: string): void;
  /** Surface-scoped multi-selection; only the landing and the Spawned pane
   *  that own such a surface render these controls. */
  onBulkEdit?(scope: BulkRemovalScope): void;
  onBulkToggle?(modelId: string): void;
  onBulkSelectAll?(): void;
  onBulkConfirm?(): void;
  onBulkCancel?(): void;
  onBulkExit?(): void;
  onBulkSend?(): void;
  // Turns this device's alerts for one session on or off. Per session and per
  // device, and off until it is asked for: a phone that is told about
  // everything is a phone that is told about nothing. Nothing here touches the
  // device's push subscription, which is what the browser delivers over — this
  // only says which sessions are allowed to use it.
  onSetNotify(modelId: string, on: boolean): void;
  // Answers one request a resident is blocked on, from its card in the trace.
  // Signed, like a stop and a launch: it decides whether a tool call runs, so
  // the request it answers and the decision itself sit inside the signature.
  // Every tap is one whole decision — there is no draft state to commit, and
  // a card offers this only while the session can still receive it.
  onApproval(modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant'): void;
  /** Opens the file explorer for one session — the folder button in the top
   *  right of an open conversation. The explorer is rooted at that resident's
   *  own working directory and nothing above it, so which session was asked
   *  for is the whole of what this carries: the same path is not necessarily
   *  readable from another conversation.
   *
   *  Optional, unlike every handler above it, and the session header draws no
   *  button at all where it is absent. The alternative shapes are both worse:
   *  required would mean the header could be wired to something no caller has
   *  yet, and a button drawn against an absent handler would be present,
   *  tappable and inert — the defect this codebase has paid for more than
   *  once. A build that has not wired this simply has no way in, which is
   *  visible in one glance rather than on the second tap.
   *
   *  A caller that does wire it therefore gets the button; a caller that
   *  forgets is caught by the walkthrough and the device layer, which open
   *  the explorer from a real conversation. */
  /** Opens the settings screen from the session list. Optional on the same
   *  footing `onOpenFiles` is: a build that has not wired it draws no gear,
   *  rather than one that does nothing. */
  onOpenSettings?(): void;
  onCloseSettings?(): void;
  onOpenFiles?(modelId: string): void;
  /** Opens the context sheet over a conversation. Optional on the same footing
   *  `onOpenFiles` is: a build that has not wired it draws no gauge at all,
   *  rather than one that does nothing. */
  onOpenContext?(modelId: string): void;
  /** Asks the resident to compact. Separate from opening the sheet, because
   *  the sheet is the confirmation and this is the act. */
  onCompact?(modelId: string): void;
  onCloseCompact?(): void;
  /** Opens the model sheet over a conversation — the banner's own title is
   *  what opens it. Optional on the same footing `onOpenFiles` is: a build
   *  that has not wired it draws the title as the heading it has always been,
   *  rather than as a control that does nothing. */
  onOpenModelPicker?(modelId: string): void;
  onCloseModelPicker?(): void;
  /** Asks this resident's harness to run a different model, named in the
   *  harness's own vocabulary and **never translated on the way**: one harness
   *  offers aliases and reports full ids, so a value mapped between the two
   *  would be a guess signed as a decision.
   *
   *  Separate from opening the sheet for `onCompact`'s reason — the sheet is
   *  where the choice is made and this is the act — and the tap that picks is
   *  the tap that asks, as the harness chooser's tap is the tap that launches.
   *  There is no confirm step. */
  onSetHarnessModel?(modelId: string, harnessModel: string): void;
  onOpenBrowser(): void;
  onBrowse(path: string): void;
  /** Asks for a resident in `path`, creating the directory when `create`.
   *
   *  `harness` is chosen on this screen and travels all the way into the
   *  signed launch payload — the control plane reads it from inside the
   *  signature, so the choice made here is the choice that is authorized.
   *  There is no default at this seam on purpose: a caller that does not say
   *  which harness it means fails to compile rather than quietly starting the
   *  other one. */
  onLaunch(path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn): void;
  /** Asks which models a harness row offers, for the launch wheel. Called
   *  each time a row is chosen. Optional so a screen built without it draws
   *  no Ollama row and no wheel. */
  onAskLaunchModels?(row: LaunchRow): void;
  onCloseBrowser(): void;
  /** Approves a staged build: the operator slid the deploy card's control and
   *  typed the PIN that unwraps their deploy key. `pin` is passed through
   *  exactly as typed — digits only by product decision, but this handler
   *  does not itself enforce that; the field in `views/deploy.ts` already
   *  strips anything else as it is typed.
   *
   *  Optional on the same footing `onOpenFiles` is: the deploy overlay is a
   *  brand-new slot in `renderModelList` that only some callers wire, and a
   *  required field here would make every other caller of `Handlers` — this
   *  interface has exactly one today, but the point holds — provide a
   *  handler for a card it may never draw. `renderDeployCard`
   *  (`views/deploy.ts`) reads this optionally for the same reason
   *  `onOpenFiles`'s own callers do: a caller that never wires it simply has
   *  no way to approve a card, which is visible at a glance rather than on
   *  the tap that goes nowhere. */
  onDeployApprove?(requestId: string, pin: string): void;
  /** Approves the root card on screen with the deploy PIN, which signs the
   *  command and folder the card shows, as the frozen snapshot the card was
   *  drawn from. Optional on `onDeployApprove`'s
   *  footing. */
  onRootApprove?(command: RootCommand, pin: string): void;
  /** Declines the root card on screen. Needs no PIN. */
  onRootDecline?(command: RootCommand): void;
  /** The operator put a root result line away with its ×. Remembered on this
   *  device, so the line does not come back when it is replayed. */
  onRootResultDismissed?(requestId: string): void;
  /** Registers this device's deploy-signing key with the updater — the
   *  ceremony that has to happen before any `onDeployApprove` tap can produce
   *  a signature the updater will trust. `pin` is the PIN the operator just
   *  chose (and, in `views/deploy-enroll.ts`, typed a second time to guard
   *  against a typo that would wrap a key nobody can ever unwrap again): it
   *  is what the fresh key gets wrapped under, passed through exactly as
   *  typed the same way `onDeployApprove`'s own `pin` is. The key itself is
   *  generated wherever this is called from, not passed in — this handler
   *  carries the PIN chosen for it and does the rest: generate, wrap, save,
   *  send.
   *
   *  Optional on `onDeployApprove`'s own footing: the header control that
   *  wires this is a brand-new slot in `renderModelList`
   *  (`views/deploy-enroll.ts`) that only some callers pass a view for, and a
   *  caller that never wires it simply has no way to start an enrolment —
   *  visible at a glance rather than on a tap that goes nowhere. */
  onDeployEnroll?(pin: string): void;
  /** Sends the deploy key this device already holds once more, for a key the
   *  server has not echoed. Nothing is created and no PIN is asked for. */
  onDeployResend?(): void;
  /** The operator has typed the fingerprint at the computer and tapped Done. */
  onDeployKeyDone?(): void;
}

/** A directory the browser is showing, as the server described it. */
export interface BrowseView {
  readonly path: string;
  /** `null` at the root. The server decides this; the view never computes it. */
  readonly parent: string | null;
  /** The directory the breadcrumb trail starts from. Absent until the server
   *  has said where the root turned out to be — the crumb for it then reads
   *  `/` rather than `~`, since there is nothing yet to call home. */
  readonly root?: string;
  readonly entries: ReadonlyArray<{ readonly name: string; readonly sessions: number; readonly modified: number }>;
  /** How many residents are already working in the directory being shown —
   *  not one of `entries`, which describes its children. Absent while the
   *  server has not said; `app.ts` sets it from the listing frame. */
  readonly here_sessions?: number;
  /** Display-only client projection of any extant top-level resident in this
   *  canonical workspace. It is a warning hint, never an authority check. */
  readonly occupied_workspace?: boolean;
  /** Current names from the activity snapshot. The server still revalidates
   *  uniqueness when it receives a signed launch. */
  readonly resident_names?: readonly string[];
  /** The resident that holds the directory being shown, when the app can name
   *  it — matched by directory against the session list rather than sent by
   *  the server, so a path the two spell differently simply leaves it absent
   *  and the folder is still stated as occupied. It is what makes the way
   *  onward a session the user can open rather than a launch that is certain
   *  to be refused. */
  readonly occupant?: string;
  /** Why a listing could not be served. */
  readonly error?: string;
  /** What became of the last launch asked for from here. */
  readonly notice?: string;
  /** The models of the harness row last asked about. Absent until a row has
   *  been chosen. */
  readonly launchModels?: LaunchModelsView;
}
export type { SessionState, SessionMode } from './session-parts.js';
