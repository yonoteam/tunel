// Bundled as an IIFE by check-targets.mjs and inlined into a throwaway HTML
// page — not run under vitest/jsdom, because jsdom's layout engine returns
// zero for every getBoundingClientRect() and cannot fail this check no matter
// what the CSS says. This exercises the real views against the real
// stylesheet in a real (headless) browser, at the phone width the 44px rule
// is about.
import { renderSettings, type DevicesView, type SettingsHandlers } from '../src/views/settings.js';
import { renderPairing, type PairingDeps } from '../src/views/pairing.js';
import { renderModelList } from '../src/views/list.js';
import { renderWorkspaces } from '../src/views/workspaces.js';
import { groupWorkspaces } from '../src/model/workspaces.js';
import {
  enterBulkSelection, selectAllBulkSelection, confirmBulkSelection,
  beginBulkRequest, settleBulkRequest, toggleBulkSelection, leaveBulkSelection,
  type BulkRemovalScope,
} from '../src/model/bulk-removal.js';
import type { DeployCardView, DeployOverlayView } from '../src/views/deploy.js';
import type { RootOverlayView } from '../src/views/root-card.js';
import { renderBrowser } from '../src/views/browse.js';
import { renderSession, type SessionState } from '../src/views/session.js';
import { renderFiles, type FilesHandlers, type FilesView } from '../src/views/files.js';
import { renderPreview, type PreviewHandlers, type PreviewView } from '../src/views/preview.js';
import { renderAppFrame, type AppFrameHandlers } from '../src/views/app-frame.js';
import type { AppScreenState } from '../src/model/types.js';
import { renderFoundConversation, type FoundConversationState } from '../src/views/found-conversation.js';
import { assertTargets } from '../src/views/parts.js';
import type { DeployEnrollView } from '../src/views/deploy-enroll.js';
import type { ModelRow, Handlers, BrowseView, ListView } from '../src/views/types.js';
import type { ActivityRow, NativeCapabilities } from '../src/model/types.js';
import type { Frame } from '../src/wire.js';

const NOW = 1_700_000_000_000;

const noop: Handlers = {
  onOpenModel: () => {}, onBack: () => {}, onSend: () => {}, onStop: () => {},
  onExpandGap: () => {}, onSetNotify: () => {},
  onOpenBrowser: () => {}, onBrowse: () => {}, onLaunch: () => {}, onCloseBrowser: () => {},
  onOpenSettings: () => {}, 
  // Present so the folder button in a session header is actually rendered here
  // and therefore actually measured. `onOpenFiles` is optional on `Handlers`,
  // and `renderSession` draws no button when it is absent — so a stub without
  // it silently exempts that control from the 44px rule this gate exists to
  // enforce, which is the same silent-exemption shape `assertTargets` already
  // warns about for non-native controls.
  onOpenFiles: () => {},
  // The same reasoning, for the other two optional handlers a session header
  // reads. `renderSession` draws no context ring without `onOpenContext` and no
  // model picker without `onOpenModelPicker`, so a stub missing either exempts
  // that control from the 44px rule while the gate still reports a pass — the
  // failure this file's own comment above describes, which happened twice more
  // after it was written. Every optional handler `renderSession` gates a
  // control on belongs here; if you add one there, add it here.
  onCompact: () => {},
  onOpenContext: () => {},
  onCloseCompact: () => {},
  onOpenModelPicker: () => {},
  onCloseModelPicker: () => {},
  onSetHarnessModel: () => {},
  onOpenSpawnedPane: () => {}, onShowConversationPane: () => {},
  onOpenSpawnedChild: () => {}, onCancelNative: () => {}, onAskParentRelay: () => {},
  // A found row's open control is drawn only with this handler, so without it
  // the row would be measured nowhere; the other two are the found screen's.
  onOpenFoundProcess: () => {}, onFoundEarlier: () => {}, onFoundLatest: () => {},
  // The app screen's way in, its back bar, and its App switch.
  // Optional on `Handlers`, so a stub without them would exempt them from the
  // 44px rule.
  onOpenApp: () => {}, onCloseApp: () => {}, onOpenAppSource: () => {}, onCloseAppSource: () => {},
  // A path in a reply is a button only with this; the reply above carries one.
  onOpenPathLink: () => {},
  // The launch picker draws its Ollama row and every row's model wheel only
  // with this.
  onAskLaunchModels: () => {},
  onResume: () => {},
  onToggleEdit: () => {}, onConfirmForget: () => {}, onForget: () => {}, onApproval: () => {},
  onBulkEdit: () => {}, onBulkToggle: () => {}, onBulkSelectAll: () => {},
  onBulkConfirm: () => {}, onBulkCancel: () => {}, onBulkExit: () => {}, onBulkSend: () => {},
  onDraftChanged: () => {}, onDeployApprove: () => {}, onDeployEnroll: () => {},
  // The root card's Decline and PIN submit are wired only with these.
  onRootApprove: () => {}, onRootDecline: () => {}, onRootResultDismissed: () => {},
  // K5's Send again and K4's Done are drawn without them all the same, but
  // wired here so what is measured is what the app draws.
  onDeployResend: () => {}, onDeployKeyDone: () => {},
};

/** The settings screen's own optional handler, on `onOpenFiles`'s footing and
 *  for exactly the reason the comment above `onCompact` gives: `renderSettings`
 *  draws no revoke control where `onRevoke` is absent, so a stub without it
 *  exempts that slider's knob — a 44px disc, the minimum rather than
 *  comfortably over it — from the rule this gate exists to enforce, while the
 *  gate still reports a pass. */
const settingsNoop: SettingsHandlers = {
  ...noop, onRevoke: () => {}, onSetDisplayPref: () => {}, onCheckLimits: () => {}, onRenameDevice: () => {},
};

/** A listing with one of each kind of row: the phone in the operator's hand,
 *  which is offered no control at all; one that can be revoked from here; and
 *  one that cannot, which carries the desk instruction instead. The middle one
 *  is the only row with a target to measure, and it is why this fixture exists.
 */
const devicesView: DevicesView = {
  rows: [
    {
      device_id: 'aa', name: 'iPhone', fingerprint: 'aaaabbbbccccdddd',
      enrolled_at: NOW - 86_400_000 * 30, this_one: true, revocable: false, note: null, last_seen_at: 0,
    },
    {
      device_id: 'bb', name: 'Spare phone', fingerprint: '1111222233334444',
      enrolled_at: NOW - 86_400_000 * 3, this_one: false, revocable: true, note: null,
      last_seen_at: NOW - 86_400_000 * 40,
    },
    {
      device_id: 'cc', name: 'August phone', fingerprint: '9999888877776666',
      enrolled_at: NOW - 86_400_000 * 60, this_one: false, revocable: false,
      note: 'remove at the desk: tunneld revoke 9999888877776666', last_seen_at: 0,
    },
  ],
  pending: null,
  lastError: null,
};

/** The explorer's own handler surface. `renderFiles` does not take `Handlers`,
 *  so a stub for one renders none of the other — which is why this gate saw
 *  neither the explorer nor the reader until they were added here. */
const filesNoop: FilesHandlers = {
  onListDir: () => {}, onReadFile: () => {}, onJumpTo: () => {},
  onReadWindow: () => {}, onReaderIdle: () => {},
  onOpenPath: () => {}, onCloseFiles: () => {}, onPreview: () => {},
  // A page row and a manifest row open the app when tapped.
  onOpenApp: () => {},
};

/** The preview screen's own handler, for `filesNoop`'s reason: it does not
 *  take `FilesHandlers` either, and a screen rendered with the wrong stub
 *  draws none of the controls this gate exists to measure. */
const previewNoop: PreviewHandlers = {
  onClosePreview: () => {},
};

/** The file's size has to be **on the screen**, not merely in the document.
 *
 *  This is the check the gate could not make for itself: an ellipsis produces
 *  no overflow, so a size clipped off the end of the path line measures as a
 *  screen that fits. Measured here rather than reasoned about, at the 390px
 *  the rest of this file is about, and on the box rather than on the string —
 *  the number can be lost by shrinking as well as by clipping.
 *
 *  The crowded case is the path line by itself: a path long enough to elide,
 *  with the size holding the end of it. Source sits in the nav row above and
 *  shares no width with either. */
function previewSizeOnScreen(root: HTMLElement): string[] {
  const size = root.querySelector('[data-preview-size]') as HTMLElement | null;
  if (!size) return ['the path line carries no size element at all'];
  const r = size.getBoundingClientRect();
  const bounds = root.getBoundingClientRect();
  const failures: string[] = [];
  if (r.width === 0) failures.push('the size has been shrunk to nothing');
  if (r.right > bounds.right + 0.5) {
    failures.push(`the size runs ${Math.round(r.right - bounds.right)}px past the right edge`);
  }
  const shown = root.querySelector('[data-preview-pathtext]') as HTMLElement | null;
  if (!shown || shown.textContent === '') failures.push('the path line shows no path');
  return failures;
}

/** The App switch sits at the right end of the app's bar, on the bar's own
 *  line, and Back at the left — with the switch on over the app and off over
 *  the source alike, since the one bar moves with what is shown. A 44px box
 *  that wrapped under the title, or slid to the left of it, passes every size
 *  check; so does a bar left behind in the hidden column. */
function switchAtTheRight(root: HTMLElement, on: boolean): string[] {
  const bars = root.querySelectorAll('[data-app-bar]');
  const sw = root.querySelectorAll('[data-app-switch]');
  const backs = root.querySelectorAll('[data-app-back]');
  if (bars.length !== 1 || sw.length !== 1 || backs.length !== 1) {
    return [`want one bar, one switch, one Back; have ${bars.length}, ${sw.length}, ${backs.length}`];
  }
  const bar = bars[0] as HTMLElement;
  const input = sw[0] as HTMLInputElement;
  const back = backs[0] as HTMLElement;
  const failures: string[] = [];
  if (input.checked !== on) failures.push(`the switch reads ${input.checked ? 'on' : 'off'}, the screen is ${on ? 'the app' : 'the source'}`);
  const b = bar.getBoundingClientRect();
  if (b.height === 0) return [...failures, 'the bar is not on screen'];
  const s = (input.closest('label') ?? input).getBoundingClientRect();
  const k = back.getBoundingClientRect();
  if (b.right - s.right > 24) failures.push(`the switch ends ${Math.round(b.right - s.right)}px short of the bar's right edge`);
  if (s.left <= k.right) failures.push('the switch is not to the right of Back');
  if (s.top < b.top - 0.5 || s.bottom > b.bottom + 0.5) failures.push('the switch is not on the bar\'s own line');
  return failures;
}

const previewView = (over: Partial<PreviewView> = {}): PreviewView => ({
  modelId: 'tunel-2f3a',
  path: 'drafts/design/state-of-play/state-of-play.pdf',
  total: 58 * 1024, kind: 'pdf', token: 'a'.repeat(32), ...over,
});

const FILE_ENTRIES = [
  { name: 'crates', kind: 'dir', size: 0, modified: NOW - 7_200_000 },
  { name: 'pwa', kind: 'dir', size: 0, modified: NOW - 1_200_000 },
  { name: 'CHANGELOG', kind: 'file', size: 18_432, modified: NOW - 172_800_000 },
  { name: 'a-name-long-enough-to-need-the-whole-row-and-then-some.rs', kind: 'file', size: 41_231, modified: NOW - 518_400_000 },
];

const filesView = (over: Partial<FilesView> = {}): FilesView => ({
  modelId: 'tunel-2f3a', path: 'crates/tunel-cp/src', entries: FILE_ENTRIES, ...over,
});

/** An app screen, before its answer: the back bar and the pending line. */
const appView = (over: Partial<AppScreenState> = {}): AppScreenState => ({
  modelId: 'tunel-2f3a', path: 'drafts/exercises/runtime_monitoring.html', screen: 'ab'.repeat(16),
  openNonce: 'n1', generation: 0, returnTo: 'files', ...over,
});

/** The app screen's handlers: Back, the App switch off and on, and the
 *  reader's own asks while the source is shown — `renderAppFrame` takes these, not
 *  `Handlers`, so a stub missing one draws a screen the gate never measured. */
const appNoop: AppFrameHandlers = {
  onCloseApp: () => {}, onOpenAppSource: () => {}, onCloseAppSource: () => {},
  onJumpTo: () => {}, onReadWindow: () => {}, onReaderIdle: () => {},
};

const LONG_LINE = 'pub fn resolve_within(root: &Path, requested: &str) -> anyhow::Result<PathBuf> {';
const READER_TEXT = Array.from({ length: 14 }, (_, i) => (i % 3 === 0 ? LONG_LINE : `    let x${i} = ${i};`)).join('\n');


const detailFrames: Frame[] = [
  {
    v: 1, channel: 'trace/tunel-2f3a', seq: 1, ts: NOW - 180_000, type: 'trace', content_type: 'application/json',
    body: { type: 'user', message: { content: [{ type: 'text', text: 'check whether the browse root is still confined' }] } },
  },
  {
    v: 1, channel: 'trace/tunel-2f3a', seq: 2, ts: NOW - 120_000, type: 'trace', content_type: 'application/json',
    body: {
      type: 'assistant',
      message: { content: [{ type: 'tool_use', name: 'Bash', input: { command: 'cargo test -p tunel-cp --test browse' } }] },
    },
  },
  {
    v: 1, channel: 'trace/tunel-2f3a', seq: 3, ts: NOW - 60_000, type: 'trace', content_type: 'application/json',
    body: { type: 'assistant', message: { content: [{ type: 'text', text: 'containment holds in `crates/tunel-cp/src/browse.rs`' }] } },
  },
];

// A tool call whose summary is the bare tool name — the shortest possible
// disclosure line, and the one this gate must actually measure: the frame
// above wraps to two lines on its own from the command text's own length,
// which makes its summary tall enough to clear 44px whether or not the
// disclosure has a min-height at all. Without a short-summary scenario like
// this one, "add `summary` to assertTargets and give it min-height" could
// both be reverted and this gate would still say 11/11 — decorative for
// exactly the control it was added to measure.
const shortToolFrame: Frame = {
  v: 1, channel: 'trace/tunel-2f3a', seq: 1, ts: NOW, type: 'trace', content_type: 'application/json',
  body: { type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Ls', input: null }] } },
};

// Long enough, together with a full six-line draft below, to push the
// document past a phone's viewport height — the trace tail itself never
// does that on its own; it is bounded (`max-height: 55vh`, `overflow-y:
// auto`) and scrolls inside itself regardless of how many rows it holds.
// It is the composer, the sliders and the status slots stacked beneath the
// tail that make the *page* taller than the screen, which is what actually
// carries the back button off with it.
const longConversationFrames: Frame[] = Array.from({ length: 40 }, (_, i) => ({
  v: 1, channel: 'trace/tunel-2f3a', seq: i + 1, ts: NOW - (40 - i) * 60_000, type: 'trace', content_type: 'application/json',
  body: {
    type: i % 2 === 0 ? 'user' : 'assistant',
    ...(i % 2 === 0 ? { tunel_origin: 'operator' } : {}),
    message: { content: [{ type: 'text', text: `message number ${i + 1} in a long back-and-forth conversation` }] },
  },
}));

/** The three approval cards, as the trace store hands them over. This is the
 *  one row on the session screen that is a control rather than a record, and
 *  it carries more controls than anything else in the app: two decisions, one
 *  button per harness suggestion, and one per answer option. Nothing else here
 *  measures a wrapping row of buttons at phone width. */
const approvalFrame = (seq: number, record: unknown): Frame => ({
  v: 1, channel: 'trace/tunel-2f3a', seq, ts: NOW - 30_000, type: 'trace',
  content_type: 'application/json', body: record,
});

const permissionCard = approvalFrame(4, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
  display_name: 'Bash', description: 'Run a command in the working directory', reason: 'rule',
  card: { card: 'permission', input: { command: 'cargo test --workspace' } },
  suggestions: [{ type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'cargo test:*' }] }],
});

const writeGrantCard = approvalFrame(9, {
  type: 'tunel', subtype: 'approval_request', request_id: 'grant-r1', tool_name: 'request_access',
  display_name: 'Write access request', description: 'Update the shared project fixtures.',
  reason: 'resident-requested-access',
  card: {
    card: 'write_grant', operation_id: 'grant-op-1', owner_id: 'resident-1',
    owner_generation: 'generation-3', reason: 'Update the shared project fixtures.',
    requested_root: '/home/op/Programs/my_projects/tunel/fixtures',
    effective_revision: 'effective-r4', desired_revision: 'desired-r5',
    approved_readonly_pins: ['/home/op/.ssh', '/home/op/.config/secrets'],
    permanent_exclusions: ['/var/lib/tunel', '/run/tunel/adapter.sock'],
    warnings: [
      { warning: 'sensitive-pins', details: ['/home/op/.ssh', '/home/op/.config/secrets'] },
      { warning: 'other-workspace', details: { resident_id: 'other', root: '/work/other' } },
      { warning: 'home-or-root' }, { warning: 'permanent-exclusions' }, { warning: 'general-expansion' },
    ],
    harness: 'claude-code', resumable_session: 'session-7',
    owner_scope: 'independent-resident unit',
    consequence: 'The resident unit will stop and restart with this exact path writable; interrupted work must be reevaluated.',
  },
  suggestions: [],
});

const coordinatorFrame: Frame = {
  v: 1, channel: 'trace/tunel-2f3a', seq: 10, ts: NOW - 30_000,
  type: 'trace', content_type: 'application/json',
  body: {
    type: 'tunel', subtype: 'coordinator_message',
    message_id: 'message-1', projection_id: 'projection-1', participant_id: 'tunel-2f3a',
    exchange_id: 'exchange-1', sender_id: 'coordinator-1', sender_name: 'Ada',
    recipient_id: 'tunel-2f3a', recipient_name: 'Release lead',
    direction: 'coordinator-to-resident', timestamp_ms: NOW - 30_000,
    text: 'Review the release notes and report the risky changes.', stage: 'transport-accepted',
    coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  },
};
const operatorFrame: Frame = {
  v: 1, channel: 'trace/tunel-2f3a', seq: 11, ts: NOW - 20_000,
  type: 'trace', content_type: 'application/json',
  body: {
    type: 'user', tunel_origin: 'operator',
    message: { role: 'user', content: [{ type: 'text', text: 'Please check the handoff.' }] },
  },
};

const awaitingGrant = approvalFrame(11, {
  type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1', phase: 'awaiting-registration',
});
const rollbackGrant = approvalFrame(12, {
  type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1',
  phase: 'rolling-back', reason: 'harness-configuration-changed',
});
const failedGrant = approvalFrame(13, {
  type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1',
  phase: 'failed', reason: 'harness-configuration-changed',
});

const questionCard = approvalFrame(5, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r2', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Rollout', question: 'Which of these should the deploy touch?', multi_select: true,
      // The shape both harnesses actually send: options, and permission to say
      // something else. The field and its Send are drawn beside the options, so
      // this screen is what measures them against a phone's width.
      is_other: true,
      options: [
        { label: 'Binaries', description: 'tunneld and tunel-cp' },
        { label: 'App bundle', description: 'the PWA' },
        { label: 'Config keys', description: '' },
        { label: 'Nothing yet', description: 'hold the deploy' },
      ],
    }],
  },
  suggestions: [],
});

/** Two questions on one card, each offering the same words. The card keys a
 *  choice on the question's position as well as the label — nothing here is
 *  unique on its own — and this is the screen where that has to lay out: eight
 *  option buttons and a Send at phone width. */
const twoQuestionCard = approvalFrame(7, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r4', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [
      {
        header: 'Binaries', question: 'Ship tunneld and tunel-cp?',
        options: [{ label: 'Yes' }, { label: 'No' }],
      },
      {
        header: 'App bundle', question: 'Ship the app?',
        options: [{ label: 'Yes' }, { label: 'No' }],
      },
    ],
  },
  suggestions: [],
});

const planCard = approvalFrame(6, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r3', tool_name: 'ExitPlanMode',
  display_name: 'Plan',
  card: {
    card: 'plan',
    plan: '1. Close the containment gap in browse.rs\n2. Add the reproduction to the harness\n3. Re-run the root smoke test',
  },
  suggestions: [],
});

/** The case the 44px/right-edge rules exist for, and the one every fixture
 *  above dodges: text with nothing in it to break a line on.
 *
 *  A resident does not ask permission in short strings — a signed artifact
 *  URL, a deep path, a base64 payload. The summary line, the `<pre>` and the
 *  suggestion button each fail differently on it: the first two by pushing the
 *  row past the bezel, the third by growing a button wider than the screen it
 *  wraps inside. `cargo test --workspace` cannot show any of that. */
const LONG_TOKEN = 'a0f3c9d2b7'.repeat(24);
const LONG_COMMAND =
  `curl -sSL https://artifacts.internal.invalid/builds/${LONG_TOKEN}/tunel-cp.tar.zst`
  + ' | tar --zstd -xf - -C /home/op/Programs/my_projects/tunel/tmp/staging';
const LONG_PATH =
  `/home/op/Programs/my_projects/tunel/${'a-rather-long-directory-name/'.repeat(7)}crates/tunel-cp/src/daemon.rs`;

const longInputCard = approvalFrame(8, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r5', tool_name: 'Bash',
  display_name: 'Bash', description: 'Run a command in the working directory', reason: 'rule',
  card: { card: 'permission', input: { command: LONG_COMMAND, file_path: LONG_PATH } },
  // The harness builds this label out of the rule content, so a long rule is a
  // long button — the widest control the card can be asked to draw.
  suggestions: [{ type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: `curl -sSL https://artifacts.internal.invalid/builds/${LONG_TOKEN}:*` }] }],
});

/** Options whose labels run past the screen. Three kinds, because they break
 *  differently and only the last one is hard: a long phrase wraps at its
 *  spaces; a long path wraps too, since a browser takes a break opportunity
 *  after `/` (which is why a path fixture alone would pass while proving
 *  nothing); an artifact id has neither, and nothing but an explicit rule will
 *  break it.
 *
 *  An option is a `<button>` inside a wrapping flex row at `flex:1 1 40%`, and
 *  a flex item does not shrink below its own min-content width unless
 *  something says it may — which is exactly how a control ends up a legal 44px
 *  tall with its right half under the bezel. */
const longOptionCard = approvalFrame(9, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r6', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Deploy target',
      question: 'Which of these should the update-deploy script overwrite on the live server?',
      multi_select: true,
      options: [
        {
          label: 'Replace the release binaries and restart both units in one go',
          description: 'tunneld (system) and tunel-cp (user), stopping every resident that is running right now',
        },
        { label: LONG_PATH, description: 'the one file this rule would cover' },
        { label: `Only the build tagged ${LONG_TOKEN}`, description: '' },
        { label: 'Nothing yet', description: '' },
      ],
    }],
  },
  suggestions: [],
});

/** A question the harness offered no options for — a Codex `requestUserInput`
 *  asking for words rather than a choice. Every other question fixture in this
 *  file carries options, so without this screen the text field and the Send
 *  beside it are drawn here exactly never, and this gate reports every screen
 *  clean while measuring neither.
 *
 *  The question is long on purpose: it is the only thing above the field, and
 *  a label that pushes the card wider takes the field with it. */
const openQuestionCard = approvalFrame(10, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r7', tool_name: 'requestUserInput',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Release',
      question: 'Which branch should this go out on, and is there anything the release note should say?',
      options: [],
    }],
  },
  suggestions: [],
});

/** The same card with the field that does not echo, and the line under it.
 *  Two things only a real browser answers: whether a `type="password"` field
 *  still measures as a 44px target once the platform has styled it, and
 *  whether the sentence beneath it is drawn at a height anyone can read. */
const secretQuestionCard = approvalFrame(11, {
  type: 'tunel', subtype: 'approval_request', request_id: 'r8', tool_name: 'requestUserInput',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Credentials', question: 'Paste the deploy token for the staging registry',
      is_secret: true, options: [],
    }],
  },
  suggestions: [],
});

const runningRow: ModelRow = {
  id: 'tunel-2f3a', state: 'running', last_activity: NOW - 8_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 3_600_000,
  harness: 'claude-code',
};
const noNative: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};
function activityRow(id: string, name: string, workspaceId: string, state = 'running', fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, name, workspace_id: workspaceId, workspace_label: workspaceId,
    dir: `/home/op/Programs/${workspaceId}`, state, last_activity: NOW,
    harness: 'claude-code', origin: 'operator', capabilities: { coordinator: false },
    execution_kind: 'independent', execution_owner_id: id, authority_owner_id: id,
    execution_scope: 'unknown', native_capabilities: noNative, ...fields,
  };
}
const allNative: NativeCapabilities = {
  direct_input: true, cooperative_cancel: true, context_usage: true,
  model_selection: true, compaction: true, file_root: true,
};
function nativeRow(id: string, parentId = 'owner-1', fields: Partial<ActivityRow> = {}): ActivityRow {
  return activityRow(id, 'Review agent', 'native-workspace', 'running', {
    origin: 'native', parent_id: parentId, execution_kind: 'native',
    execution_owner_id: 'owner-1', authority_owner_id: 'owner-1',
    execution_scope: 'owner-unit', native_state: 'running', native_generation: 3,
    native_capabilities: allNative,
    ...fields,
  });
}
const foundRow = nativeRow('found/owner-1/4242-987654321', 'owner-1', {
  name: 'experiments', origin: 'found', execution_scope: 'unknown', native_generation: undefined,
  native_capabilities: {
    direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false,
  },
});
const foundPage = {
  model_id: foundRow.id, from: 0, end: 900, size: 900,
  records: [
    { type: 'user', timestamp: '2026-10-27T10:00:00.000Z', typed: true, message: { content: [{ type: 'text', text: 'Change the retry limit to five.' }] } },
    // What the harness fed itself: folded as context, its disclosure measured.
    { type: 'user', timestamp: '2026-10-27T10:00:02.000Z', typed: false, message: { content: [{ type: 'text', text: '<task-notification>A background task finished.</task-notification>' }] } },
    { type: 'assistant', timestamp: '2026-10-27T10:00:04.000Z', message: { content: [{ type: 'text', text: 'Reading the config before changing it.' }] } },
    { type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Bash', input: { command: 'cat config.toml' } }] } },
  ],
};
const foundState = (over: Partial<FoundConversationState> = {}): FoundConversationState => ({
  foundId: foundRow.id, ownerId: 'owner-1', row: foundRow, pages: [], unanswered: false,
  followEnd: 900, live: true, tooLarge: 0, ...over,
});
const directWorkspace = groupWorkspaces([activityRow('solo-id', 'Solo resident', 'solo-workspace')])[0]!;
const twoWorkspace = groupWorkspaces([
  activityRow('first-id', 'First resident', 'two-workspace'),
  activityRow('second-id', 'Second resident', 'two-workspace', 'stopped', { harness: 'codex' }),
])[0]!;
const manyRows = [
  activityRow('one-id', 'One resident', 'many-workspace'),
  activityRow('two-id', 'Two resident', 'many-workspace'),
  activityRow('three-id', 'Three resident', 'many-workspace', 'stopped'),
  activityRow('child-id', 'Child excluded', 'many-workspace', 'running', {
    parent_id: 'one-id', origin: 'native', execution_kind: 'native',
  }),
];
const manyWorkspace = groupWorkspaces(manyRows)[0]!;
const cleanupRows = [
  activityRow('cleanup-a', 'Stopped resident A', 'cleanup-workspace', 'stopped'),
  activityRow('cleanup-b', 'Stopped resident B', 'cleanup-workspace', 'stopped'),
  activityRow('cleanup-live', 'Running resident', 'cleanup-workspace', 'running'),
];
const cleanupWorkspace = groupWorkspaces(cleanupRows)[0]!;
const inlineCleanupRows = cleanupRows.slice(0, 2);
const inlineCleanupWorkspace = groupWorkspaces(inlineCleanupRows)[0]!;
const cleanupScope: BulkRemovalScope = { kind: 'all' };
const selectAllFor = (scope: BulkRemovalScope, all: readonly ActivityRow[]) =>
  selectAllBulkSelection(enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, scope), all);
const spawnedRows = [
  activityRow('spawned-independent', 'Stopped independent child', 'native-workspace', 'stopped', {
    parent_id: 'owner-1', origin: 'tunel-spawned',
  }),
  nativeRow('spawned-native', 'owner-1', {
    name: 'Finished native task', state: 'completed', native_state: 'completed',
  }),
  activityRow('spawned-parent', 'Parent with a descendant', 'native-workspace', 'stopped', {
    parent_id: 'owner-1', origin: 'tunel-spawned',
  }),
  activityRow('spawned-grandchild', 'Nested child', 'native-workspace', 'stopped', {
    parent_id: 'spawned-parent', origin: 'tunel-spawned',
  }),
];
// A stopped root over a finished subtree, beside a stopped root held back by
// a live native task, for the landing's nested Edit screen.
const treeRows = [
  activityRow('tree-root', 'Stopped root', 'tree-workspace', 'stopped'),
  activityRow('tree-kid', 'Stopped child', 'tree-workspace', 'stopped', { parent_id: 'tree-root', origin: 'tunel-spawned' }),
  activityRow('tree-grandkid', 'Stopped grandchild with a deliberately long resident label', 'tree-workspace', 'stopped', {
    parent_id: 'tree-kid', origin: 'tunel-spawned',
  }),
  nativeRow('tree-task', 'tree-root', {
    name: 'Detached native task', workspace_id: 'tree-workspace', workspace_label: 'tree-workspace',
    execution_owner_id: 'tree-root', authority_owner_id: 'tree-root', native_state: 'detached',
  }),
  activityRow('tree-blocked', 'Root with a live task', 'other-workspace', 'stopped'),
  nativeRow('tree-live', 'tree-blocked', {
    name: 'Still running task', workspace_id: 'other-workspace', workspace_label: 'other-workspace',
    execution_owner_id: 'tree-blocked', authority_owner_id: 'tree-blocked', native_state: 'running',
  }),
];
// The landing the operator described: a stopped coordinator called
// "reporter" with sub-agents of both kinds, beside residents in the same
// folder. Operator, verbatim: "if the name of the agent is relatively large,
// e.g “reporter” the box to be ticked makes the name go to new lines and it
// looks ugly." Mirrors the round's approved scene, so this gate measures the
// rows that picture was drawn from.
const reporterRows = [
  activityRow('tunel-771588d811', 'tunel', 'tunel'),
  activityRow('reporter-1a2b', 'reporter', 'my_projects', 'stopped', { capabilities: { coordinator: true } }),
  nativeRow('n-explore', 'reporter-1a2b', {
    name: 'explore-auth', workspace_id: 'my_projects', workspace_label: 'my_projects',
    execution_owner_id: 'reporter-1a2b', authority_owner_id: 'reporter-1a2b', native_state: 'completed',
  }),
  nativeRow('n-review', 'reporter-1a2b', {
    name: 'review-diff', workspace_id: 'my_projects', workspace_label: 'my_projects',
    execution_owner_id: 'reporter-1a2b', authority_owner_id: 'reporter-1a2b', native_state: 'completed',
  }),
  activityRow('writer-9f0e', 'writer', 'my_projects', 'stopped', { parent_id: 'reporter-1a2b', origin: 'tunel-spawned' }),
  activityRow('archivist-77aa', 'archivist', 'my_projects', 'stopped', { harness: 'codex' }),
  activityRow('planner-3c4d', 'planner', 'my_projects', 'running'),
  activityRow('builder-5e6f', 'builder', 'my_projects', 'stopped'),
];
const reporterSelection = (() => {
  let state = enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, { kind: 'all' });
  state = toggleBulkSelection(state, 'reporter-1a2b', reporterRows);
  return toggleBulkSelection(state, 'archivist-77aa', reporterRows);
})();
const spawnedScope: BulkRemovalScope = { kind: 'children', parentId: 'owner-1' };
const spawnedSelection = selectAllFor(spawnedScope, spawnedRows);
// The one Codex row in this file, and deliberately not a seventh scenario: it
// rides the rows every list screen already draws, so the badge is measured
// beside a Claude one on the populated list, inside the confirmation sheet,
// and in the six-state screen. All-Claude fixtures drew the Codex badge in a
// real browser exactly never.
const stoppedRow: ModelRow = {
  id: 'dotfiles-b70a', state: 'stopped', last_activity: NOW - 7_200_000,
  dir: '/home/op/dotfiles', created_at: NOW - 9_000_000,
  harness: 'codex',
};
// The four states the action slot's Stop/Pick-up split cannot tell apart on
// its own, and the reason the list row and the session header both carry a
// state pill beyond that split. `starting` and `running` share a control
// (Stop) and a `stopped` reading; `handing-off` and `unreachable` also share
// Stop but are neither `running` nor `stopped`; `handed-off` shares Pick-up
// with `stopped` but is not the same fact.
const startingRow: ModelRow = {
  id: 'tunel-start1', state: 'starting', last_activity: NOW - 4_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 4_000,
  harness: 'claude-code',
};
const handingOffRow: ModelRow = {
  id: 'tunel-hoff1', state: 'handing-off', last_activity: NOW - 5_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 200_000,
  harness: 'claude-code',
};
const handedOffRow: ModelRow = {
  id: 'tunel-hoff2', state: 'handed-off', last_activity: NOW - 400_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 500_000,
  harness: 'claude-code',
};
const unreachableRow: ModelRow = {
  id: 'tunel-unrch1', state: 'unreachable', last_activity: NOW - 90_000,
  dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 600_000,
  harness: 'claude-code',
};

// The deploy card's fixture, sized to stress the two things a fixed-size box
// cannot grow to fit: a full SHA-256 (64 hex characters, no natural break
// point) and a claimed summary long enough to wrap several lines. A second
// target (`pwa`) is included so the target list is not measured with only
// one row ever on screen.
const deployCard: DeployCardView = {
  request_id: 'req-9f2a1c3e',
  bundle_sha256: 'a1b2c3d4e5f60718293a4b5c6d7e8f90112233445566778899aabbccddeeff',
  short_hash: 'a1b2c3d',
  serial: 14,
  targets: [
    { name: 'tunneld', bytes: 5_612_032 },
    { name: 'tunel-cp', bytes: 4_881_920 },
    { name: 'pwa', bytes: 212_480 },
  ],
  staged_at: NOW - 90_000,
  expires_at: NOW + 14 * 60_000 + 12_000,
  provenance: 'tunel-resident@tunel unit, launched from the phone',
  claimed_commit: 'a1b2c3d fix: h2 0.4.16, closing an advisory in the vendored crate',
  claimed_summary:
    'Bumps the vendored h2 crate to close a denial-of-service advisory affecting HTTP/2 servers; '
    + 'no protocol or API surface changed.',
};

/** Drives the real slide gesture in the real browser this harness runs in —
 *  unlike the jsdom-based unit tests, headless Chromium does implement
 *  `PointerEvent` and (a version of) pointer capture, so this is closer to
 *  the genuine gesture than `test/gesture.ts`'s jsdom stand-in is. A
 *  synthetic pointer id has no real platform pointer behind it, though, so
 *  `knob.setPointerCapture` still throws here exactly as it does under
 *  jsdom, and the control falls through to the same document-fallback path
 *  either way — which is the only path this harness, or the unit tests, can
 *  exercise. Real capture is the device layer's job. */
function armDeploySlider(root: HTMLElement, selector = '[data-deploy-slide]'): void {
  const track = root.querySelector(selector) as HTMLElement | null;
  const knob = track?.querySelector('[data-slider-knob]') as HTMLElement | null;
  if (!track || !knob) throw new Error('no deploy slider on this screen');
  const trackRect = track.getBoundingClientRect();
  const knobRect = knob.getBoundingClientRect();
  const startX = knobRect.left + knobRect.width / 2;
  const endX = trackRect.right; // well past SLIDE_THRESHOLD
  const base = { bubbles: true, pointerId: 1 } as const;
  knob.dispatchEvent(new PointerEvent('pointerdown', { ...base, clientX: startX }));
  knob.dispatchEvent(new PointerEvent('pointermove', { ...base, clientX: endX }));
  knob.dispatchEvent(new PointerEvent('pointerup', { ...base, clientX: endX }));
}

const entries = [
  { name: 'tunel', sessions: 1, modified: NOW - 240_000 },
  { name: 'archive', sessions: 0, modified: NOW - 180 * 86_400_000 },
];

const loadedView: BrowseView = {
  path: '/home/op/Programs/my_projects', parent: '/home/op/Programs', root: '/home/op', entries,
  resident_names: [], occupied_workspace: false,
};
const loadingView: BrowseView = { path: '', parent: null, entries: [] };
// The folder the operator most often reaches for: one that already has a
// resident in it. There is no launch control here at all — the daemon refuses
// a second resident on the same predicate that produces this count — so the
// only control on the screen below the crumbs is the way to the session that
// holds it, and it is the one this scenario measures.
const occupiedView: BrowseView = {
  path: '/home/op/Programs/my_projects/tunel', parent: '/home/op/Programs/my_projects',
  root: '/home/op', entries, here_sessions: 1, occupied_workspace: true,
  resident_names: ['Existing'], occupant: 'tunel-2f3a',
};
const noRootView: BrowseView = { path: '/home/op', parent: null, entries };

/** A session screen with nothing going on, so each scenario below names only
 *  the one thing it is here to measure. `stateWord` defaults to match `mode`
 *  the way `mode` itself did before this field existed — a scenario that
 *  sets `mode: 'stopped'` and forgets `stateWord` would otherwise draw
 *  whatever `offersPickUp(undefined)` happens to return, not the control the
 *  scenario's name says it measures. */
const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null, resume: null, chat: null, ...over,
});

/** How many lines a piece of text occupies: the distinct tops of the line
 *  boxes its text was laid out in, read off a Range over the element alone,
 *  so a row that is tall for another reason (a 44px box beside it) does not
 *  count as a wrapped name. */
function textLines(node: Element | null): number {
  if (!node) return 0;
  const range = document.createRange();
  range.selectNodeContents(node);
  const tops = new Set(Array.from(range.getClientRects())
    .filter((r) => r.width > 0 && r.height > 0).map((r) => Math.round(r.top)));
  range.detach();
  return tops.size;
}

/** Operator, verbatim: "sometimes, the name of Petunio (current resident)
 *  distortionates to read vertically. That shouldn't happen." and "Why doesn't
 *  the grey text stay at the same level as 'Petunio'. Also, the orphan 'you'
 *  looks ugly all alone." Three numbers off the engine: the name's line count,
 *  the name's vertical centre against the grey line's, and the lines each part
 *  of the grey line is drawn on. In edit mode the grey line sits under the name
 *  instead, so the name must end where the grey line begins. */
function nameLevelWithMeta(root: HTMLElement, id: string, editing: boolean): string[] {
  const name = root.querySelector<HTMLElement>(`[data-resident-open="${id}"]`);
  const meta = name?.parentElement?.querySelector<HTMLElement>('.resident-meta') ?? null;
  if (!name || !meta) return [`no name or grey line for ${id}`];
  const failures: string[] = [];
  const lines = textLines(name);
  if (lines !== 1) failures.push(`"${name.textContent}" takes ${lines} lines at ${Math.round(name.getBoundingClientRect().width)}px wide`);
  const n = name.getBoundingClientRect();
  const m = meta.getBoundingClientRect();
  if (editing) {
    if (n.bottom > m.top + 0.5) failures.push(`edit mode: the name ends at ${Math.round(n.bottom)} but the grey line starts at ${Math.round(m.top)}`);
    if (n.height >= 30) failures.push(`edit mode: the name's box is ${Math.round(n.height)}px tall`);
    const firstPart = meta.querySelector('.meta-part')?.getBoundingClientRect();
    if (firstPart && Math.abs(firstPart.left - n.left) > 1) failures.push(`edit mode: the name starts at ${Math.round(n.left)} and the grey line at ${Math.round(firstPart.left)}`);
  } else {
    // The name is centred in its own 44px box while the grey line may be two
    // lines tall, so the centre is read off the first line of text.
    const range = document.createRange();
    range.selectNodeContents(name);
    const nameBox = range.getBoundingClientRect();
    range.detach();
    const nameMid = (nameBox.top + nameBox.bottom) / 2;
    const metaMid = (m.top + m.bottom) / 2;
    if (Math.abs(nameMid - metaMid) > 4) failures.push(`the name's centre is ${Math.round(nameMid)} and the grey line's ${Math.round(metaMid)}`);
  }
  for (const part of Array.from(meta.querySelectorAll('.meta-part'))) {
    const l = textLines(part);
    if (l !== 1) failures.push(`"${part.textContent}" is split over ${l} lines`);
  }
  if (meta.querySelectorAll('.meta-part').length === 0) failures.push('the grey line has no parts');
  return [...failures, ...pastTheRightEdge(root, root, 'button')];
}
/** A long single-word name beside the same grey line. The name may break
 *  inside the word, but its text must stay inside its own box and the screen,
 *  clear of the grey line, and no part of the grey line may leave its box. */
function longNameFits(root: HTMLElement, id: string, editing: boolean): string[] {
  const name = root.querySelector<HTMLElement>(`[data-resident-open="${id}"]`);
  const meta = name?.parentElement?.querySelector<HTMLElement>('.resident-meta') ?? null;
  if (!name || !meta) return [`no name or grey line for ${id}`];
  const failures: string[] = [];
  const range = document.createRange();
  range.selectNodeContents(name);
  const text = range.getBoundingClientRect();
  range.detach();
  const box = name.getBoundingClientRect();
  const screen = root.getBoundingClientRect();
  const m = meta.getBoundingClientRect();
  if (text.right > box.right + 0.5) failures.push(`the name's text ends at ${Math.round(text.right)}, ${Math.round(text.right - box.right)}px past its box`);
  if (text.right > screen.right + 0.5) failures.push(`the name's text ends ${Math.round(text.right - screen.right)}px past the screen`);
  if (!editing && text.right > m.left + 0.5 && text.bottom > m.top && text.top < m.bottom) failures.push(`the name's text (right ${Math.round(text.right)}) overlaps the grey line (left ${Math.round(m.left)})`);
  if (editing && text.bottom > m.top + 0.5) failures.push(`the name's text ends at ${Math.round(text.bottom)} but the grey line starts at ${Math.round(m.top)}`);
  for (const part of Array.from(meta.querySelectorAll('.meta-part'))) {
    const r = part.getBoundingClientRect();
    if (r.right > m.right + 0.5 || r.left < m.left - 0.5) failures.push(`"${part.textContent}" leaves the grey line's box`);
  }
  if (root.scrollWidth > root.clientWidth) failures.push(`the screen scrolls sideways (${root.scrollWidth} > ${root.clientWidth})`);
  return failures;
}
const longNameRows = [
  activityRow('long-1', 'reporteragentintegrationtestxyz', 'my_projects', 'running', { pending_approvals: 1, capabilities: { coordinator: true } }),
  activityRow('smt-2', 'SMT', 'my_projects', 'stopped'),
];
const petunioRows = [
  activityRow('petunio-1', 'Petunio', 'my_projects', 'running', { pending_approvals: 1, capabilities: { coordinator: true } }),
  activityRow('smt-2', 'SMT', 'my_projects', 'stopped'),
];
const petunioEditing = enterBulkSelection({
  active: false, selected: new Set(), confirming: false, outcomes: new Map(),
}, { kind: 'all' });

/** How many rows a set of controls is laid out in: their distinct tops. A
 *  control the stylesheet hides is not on the screen, so it holds no row. */
function rowsOf(nodes: Iterable<Element>): number {
  return new Set(Array.from(nodes)
    .filter((n) => getComputedStyle(n).display !== 'none' && n.getBoundingClientRect().width > 0)
    .map((n) => Math.round(n.getBoundingClientRect().top))).size;
}

/** Every dismiss control on the screen: at least `min` of them, each a 44px
 *  square, inside the line it closes and at that line's right end. */
function dismissControlsFit(root: HTMLElement, min: number): string[] {
  const failures: string[] = [];
  const controls = Array.from(root.querySelectorAll<HTMLElement>('[data-dismiss]'));
  if (controls.length < min) failures.push(`${controls.length} dismiss controls drawn, expected at least ${min}`);
  for (const close of controls) {
    const r = close.getBoundingClientRect();
    const line = close.parentElement!.getBoundingClientRect();
    if (r.width < 44 || r.height < 44) failures.push(`a dismiss control is ${Math.round(r.width)}x${Math.round(r.height)}`);
    if (r.right > line.right + 8.5 || r.left < line.left) failures.push('a dismiss control sits outside the line it closes');
    if (line.right - r.right > 8.5) failures.push('a dismiss control is not at the end of its line');
  }
  return failures;
}

/** A small drawn choice over a native input that keeps the whole 44px: the
 *  input (transparent, laid over the drawing) is the target, the drawing at
 *  most 24px. */
function smallChoices(root: HTMLElement, wrapper: string, drawn: string, min: number): string[] {
  const failures: string[] = [];
  const wrappers = Array.from(root.querySelectorAll<HTMLElement>(wrapper));
  if (wrappers.length < min) failures.push(`${wrappers.length} of ${wrapper} drawn, expected at least ${min}`);
  for (const w of wrappers) {
    const input = w.querySelector('input')!.getBoundingClientRect();
    const mark = w.querySelector(drawn)!.getBoundingClientRect();
    if (input.width < 44 || input.height < 44) failures.push(`${wrapper} input is ${Math.round(input.width)}x${Math.round(input.height)}`);
    if (mark.width > 24 || mark.height > 24) failures.push(`${wrapper} draws a ${Math.round(mark.width)}x${Math.round(mark.height)} mark`);
  }
  return failures;
}

interface Scenario {
  name: string;
  render: (root: HTMLElement) => void;
  /** Anything else about this screen that only a real browser can answer.
   *  Returns a description per failure, like `assertTargets`. */
  inspect?: (root: HTMLElement) => string[];
}

/** Where the composer's focus ring is drawn, which is a question about the
 *  cascade and therefore has no answer in jsdom. The global `:focus-visible`
 *  rule draws on whatever holds focus — the bare input, a rectangle the height
 *  of one line of text sitting inside a 22px-radius field — so the ring has to
 *  be cleared there and drawn on the field around it. */
function composerFocusRing(root: HTMLElement): string[] {
  const input = root.querySelector('[data-chat]') as HTMLInputElement | null;
  if (!input) return ['no composer input to focus'];
  const field = input.closest('.field') as HTMLElement | null;
  if (!field) return ['the composer input is not inside a .field'];
  input.focus();
  const failures: string[] = [];
  if (getComputedStyle(input).outlineStyle !== 'none') {
    failures.push(
      `the focused composer input draws its own outline (${getComputedStyle(input).outlineStyle}), ` +
      'which is a rectangle inside the rounded field',
    );
  }
  if (getComputedStyle(field).outlineStyle === 'none') {
    failures.push('the composer field shows no focus ring of its own while it holds focus');
  }
  input.blur();
  return failures;
}

/** Whether anything on a row is pushed off the right-hand edge.
 *
 *  `assertTargets` measures heights and the left edge; a trailing edge that
 *  has gained a control fails the other way — the row's contents overflow the
 *  screen and the last of them sits half under the bezel, at a perfectly legal
 *  44px. Only answerable where layout is real. */
function rowsFitTheWidth(root: HTMLElement): string[] {
  const bounds = root.getBoundingClientRect();
  const failures: string[] = [];
  for (const c of Array.from(root.querySelectorAll('.row button, .row .chev'))) {
    const r = (c as HTMLElement).getBoundingClientRect();
    if (r.right > bounds.right + 0.5) {
      const name = c.getAttribute('class') ?? c.tagName;
      failures.push(`${name}: ends ${Math.round(r.right - bounds.right)}px past the screen's right edge`);
    }
  }
  return failures;
}

/** Whether anything inside one card is pushed off the screen's right-hand
 *  edge, and whether the card itself is.
 *
 *  Measured against the screen rather than against the card, because a card
 *  that has itself overflowed would otherwise judge its contents against its
 *  own widened box and find them all comfortably inside it. */
function pastTheRightEdge(root: HTMLElement, card: HTMLElement, selector: string): string[] {
  const bounds = root.getBoundingClientRect();
  const failures: string[] = [];
  const over = (e: Element, what: string): void => {
    const r = (e as HTMLElement).getBoundingClientRect();
    if (r.right > bounds.right + 0.5) {
      failures.push(`${what}: ends ${Math.round(r.right - bounds.right)}px past the screen's right edge`);
    }
  };
  over(card, 'the card itself');
  for (const e of Array.from(card.querySelectorAll(selector))) {
    over(e, (e.textContent ?? e.tagName).trim().slice(0, 40) || e.tagName);
  }
  return failures;
}

/** Whether every button on a card draws the whole of its own label.
 *
 *  The right-edge check above is not enough on its own, and this is not a
 *  belt-and-braces addition: `min-width:0` narrows a button's *box* to the
 *  screen while leaving the label spilling out of it, so the box measures as
 *  fitting and the words — which are the entire meaning of the tap — are
 *  unreadable. Comparing scroll size against client size asks the other
 *  question: whether the content fits the box it was given. */
function labelsAreWhollyDrawn(card: HTMLElement): string[] {
  const failures: string[] = [];
  for (const b of Array.from(card.querySelectorAll('.btn'))) {
    const e = b as HTMLElement;
    if (e.scrollWidth > e.clientWidth + 1 || e.scrollHeight > e.clientHeight + 1) {
      failures.push(`"${(e.textContent ?? '').trim().slice(0, 28)}…": the button does not draw the whole of its own label`);
    }
  }
  return failures;
}

function rgb(value: string): [number, number, number] | undefined {
  const match = value.match(/\d+(?:\.\d+)?/g);
  if (!match || match.length < 3) return undefined;
  return [Number(match[0]), Number(match[1]), Number(match[2])];
}

function relativeLuminance(color: [number, number, number]): number {
  const channels = color.map((value) => value / 255).map((value) =>
    value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4);
  return 0.2126 * channels[0]! + 0.7152 * channels[1]! + 0.0722 * channels[2]!;
}

function coordinatorAppearance(root: HTMLElement): string[] {
  const failures: string[] = [];
  const expected = (window as typeof window & { __TARGET_EXPECTED_SCHEME__?: 'light' | 'dark' })
    .__TARGET_EXPECTED_SCHEME__;
  const ground = getComputedStyle(document.documentElement).getPropertyValue('--ground').trim().toLowerCase();
  const expectedGround = expected === 'dark' ? '#0a1211' : '#e7eae5';
  if (ground !== expectedGround) {
    failures.push(`the stylesheet did not activate ${expected ?? 'expected'} color tokens (ground=${ground})`);
  }
  const bubble = root.querySelector('.is-coordinator .tbubble') as HTMLElement | null;
  if (!bubble) return [...failures, 'the typed coordinator input has no bubble'];
  const operatorBubble = root.querySelector('.is-user .tbubble') as HTMLElement | null;
  if (!operatorBubble) return [...failures, 'the operator message has no comparison bubble'];
  const style = getComputedStyle(bubble);
  const operatorStyle = getComputedStyle(operatorBubble);
  const foreground = rgb(style.color);
  const background = rgb(style.backgroundColor);
  const operatorBackground = rgb(operatorStyle.backgroundColor);
  if (!foreground || !background || !operatorBackground) {
    return [...failures, 'the coordinator and operator bubbles have no measurable rendered colors'];
  }
  if (style.backgroundColor === operatorStyle.backgroundColor) {
    failures.push('the coordinator bubble renders the same background as the operator teal bubble');
  }
  if (!(background[2] > background[0] && background[0] > background[1])) {
    failures.push(`the coordinator bubble is not rendered purple (${style.backgroundColor})`);
  }
  if (!(operatorBackground[1] > operatorBackground[2] && operatorBackground[2] > operatorBackground[0])) {
    failures.push(`the operator bubble is not rendered teal (${operatorStyle.backgroundColor})`);
  }
  const ordered = [relativeLuminance(foreground), relativeLuminance(background)].sort((x, y) => y - x);
  const a = ordered[0]!;
  const b = ordered[1]!;
  if ((a + 0.05) / (b + 0.05) < 4.5) failures.push('coordinator bubble text contrast is below 4.5:1');
  if (style.backgroundColor === getComputedStyle(document.body).backgroundColor) {
    failures.push('the coordinator bubble is indistinguishable from the conversation ground');
  }
  const row = root.querySelector('[data-coordinator-message]');
  if (!row?.getAttribute('aria-label')?.includes('Ada')) failures.push('the coordinator sender is not accessible by name');
  if (row?.textContent?.includes('Coordinator')) failures.push('the bubble repeats a coordinator badge or label');
  return failures;
}

/** Pairing stubs that never answer, so a screen stays as first drawn. */
const pairingAtRest: PairingDeps = {
  fetchServerKey: () => new Promise(() => {}),
  pairByCode: () => new Promise(() => {}),
  pairByPaste: () => new Promise(() => {}),
  onPaired: async () => {},
  newCode: () => '482913',
  // The code screen runs only in the app opened from the Home Screen; this
  // headless page is neither, so it says which screen it means.
  standalone: () => true,
};

/** The operator's rule for every white box in a column: it is the column's
 *  width. Measured as the computed width of each box against the content
 *  width of the box that holds it, so a panel narrower than the button above
 *  it fails here rather than reading as "fits on the screen". */
function fullColumnWidth(column: HTMLElement | null, boxes: readonly (readonly [string, HTMLElement | null])[]): string[] {
  if (!column) return ['the column was not drawn'];
  const cs = getComputedStyle(column);
  const inner = column.getBoundingClientRect().width
    - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight)
    - parseFloat(cs.borderLeftWidth) - parseFloat(cs.borderRightWidth);
  const failures: string[] = [];
  for (const [what, box] of boxes) {
    if (!box) { failures.push(`${what} was not drawn`); continue; }
    const w = parseFloat(getComputedStyle(box).width);
    if (Math.abs(w - inner) > 0.5) failures.push(`${what} is ${w.toFixed(1)}px wide in a ${inner.toFixed(1)}px column`);
  }
  return failures;
}

/** The deploy-key group and its parts, for `fullColumnWidth`. */
function deployKeyBoxes(root: HTMLElement) {
  const q = (sel: string) => root.querySelector(sel) as HTMLElement | null;
  return {
    group: q('[data-settings-group="deploy-key"]'),
    toggle: q('[data-deploy-enroll-toggle]'),
    panel: q('[data-deploy-enroll-panel]'),
  };
}

/** The operator's layout rules for the pairing screens: every box the
 *  column's width inside a margin on each side, and the computer's text at
 *  least three lines tall. */
function pairingLayout(root: HTMLElement, selectors: string[]): string[] {
  const failures: string[] = [];
  const col = root.getBoundingClientRect();
  const boxes = selectors.map((sel) => [sel, root.querySelector(sel) as HTMLElement | null] as const);
  for (const [sel, node] of boxes) {
    if (!node) { failures.push(`${sel} was not drawn`); continue; }
    const r = node.getBoundingClientRect();
    const left = r.left - col.left; const right = col.right - r.right;
    if (left < 8 || right < 8) failures.push(`${sel} has no margin (left ${left}px, right ${right}px)`);
    if (r.width < col.width - 48) failures.push(`${sel} is ${r.width}px wide in a ${col.width}px column`);
  }
  return failures;
}

const scenarios: Scenario[] = [
  {
    name: 'pairing: the code screen',
    render: (r) => { renderPairing(r, pairingAtRest); },
    inspect: (root) => {
      const failures = pairingLayout(root, ['[data-pair-code]', '[data-pair-fallback]']);
      if (root.querySelector('[data-pair-code]')?.textContent !== '482 913') failures.push('the code is not drawn as 482 913');
      return failures;
    },
  },
  {
    name: 'pairing: a Safari tab (P0)',
    render: (r) => { renderPairing(r, { ...pairingAtRest, standalone: () => false }); },
    inspect: (root) => {
      const failures = pairingLayout(root, ['[data-pair-fallback]']);
      if (!root.querySelector('[data-pairing="home"]')) failures.push('P0 was not drawn');
      return failures;
    },
  },
  {
    name: 'pairing: the paste screen',
    render: (r) => {
      renderPairing(r, pairingAtRest);
      (r.querySelector('[data-pair-fallback]') as HTMLButtonElement).click();
    },
    inspect: (root) => {
      const failures = pairingLayout(root, ['[data-pair-name]', '[data-pair-text]', '[data-pair-submit]']);
      const name = root.querySelector('[data-pair-name]') as HTMLElement | null;
      const text = root.querySelector('[data-pair-text]') as HTMLTextAreaElement | null;
      if (!name || !text) return failures;
      if (name.getBoundingClientRect().bottom > text.getBoundingClientRect().top) failures.push('the name field is not above the computer text');
      const line = parseFloat(getComputedStyle(text).lineHeight);
      const tall = text.getBoundingClientRect().height;
      if (!(tall >= 3 * line)) failures.push(`the computer text is ${tall}px tall, under three ${line}px lines`);
      const font = parseFloat(getComputedStyle(text).fontSize);
      if (font < 16) failures.push(`the computer text is ${font}px, under the 16px that keeps iOS from zooming`);
      return failures;
    },
  },
  { name: 'list: populated', render: (r) => renderModelList(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW) },
  // The settings screen's own controls are measured nowhere else: this gate
  // renders one screen at a time from this list, so a screen nobody adds here
  // is a screen whose touch targets are checked in no browser at all.
  {
    name: 'settings: at rest',
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
    }, noop),
  },
  {
    // The devices list, with the one control it can carry. The slider's knob
    // is the target here — the track passes trivially at its own width — and
    // the desk note beside it is the longest string on this screen, so this is
    // also where a device name and a fingerprint would first run off the side
    // of the phone.
    name: 'settings: the devices list',
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
      devices: devicesView,
    }, settingsNoop),
    // `assertTargets` measures whatever it finds and passes a screen that
    // draws nothing — so the control this scenario exists for is asserted
    // present here rather than assumed. A revoke slider that stopped being
    // drawn at all would otherwise leave this line reading `ok`.
    inspect: (root) => {
      const failures: string[] = [];
      const knob = root.querySelector('[data-revoke="bb"] [data-slider-knob]') as HTMLElement | null;
      if (!knob) return ['the revoke slider drew no knob, so nothing here was measured'];
      const r = knob.getBoundingClientRect();
      if (r.height < 44 || r.width < 44) failures.push(`revoke knob is ${Math.round(r.width)}x${Math.round(r.height)}`);
      // Rename, drawn as the landing's Edit button, on the device in hand only.
      const rename = root.querySelector('[data-device="aa"] [data-rename]') as HTMLElement | null;
      if (!rename) failures.push('the device in hand drew no Rename');
      if (root.querySelectorAll('[data-rename]').length !== 1) failures.push('Rename is on more than one row');
      // Closed until Rename is tapped: an author `display` outranks `[hidden]`.
      const editor = root.querySelector('[data-rename-editor]') as HTMLElement | null;
      if (editor && editor.getBoundingClientRect().height > 0) failures.push('the rename field is open before Rename is tapped');
      // The slider is the column's width, as every box in a column is.
      failures.push(...fullColumnWidth(root.querySelector('[data-device="bb"] [data-device-tail]'),
        [['the revoke slider', root.querySelector('[data-revoke="bb"]')]]));
      if ((root.textContent ?? '').includes('tunneld revoke')) failures.push('the desk note is drawn');
      return [...failures, ...pastTheRightEdge(root, root.querySelector('[data-settings-devices]') as HTMLElement, '*')];
    },
  },
  {
    // Rename open on the device in hand: the name field is the column's width,
    // Save is a real target, and the error line under it fits.
    name: 'settings: renaming this device',
    render: (r) => {
      renderSettings(r, {
        display: { formatMessages: true, thinkingAnimation: true },
        buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
        deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
        devices: devicesView,
      }, settingsNoop);
      (r.querySelector('[data-rename]') as HTMLButtonElement).click();
      const input = r.querySelector('[data-rename-input]') as HTMLInputElement;
      input.value = 'y'.repeat(40);
      (r.querySelector('[data-rename-save]') as HTMLButtonElement).click();
    },
    inspect: (root) => {
      const editor = root.querySelector('[data-rename-editor]') as HTMLElement | null;
      if (!editor || editor.hidden) return ['the rename field did not open'];
      const failures: string[] = [];
      if ((root.querySelector('[data-rename-error]') as HTMLElement).hidden) failures.push('the D5 line did not show');
      failures.push(...fullColumnWidth(root.querySelector('[data-device="aa"] [data-device-tail]'),
        [['the name field', editor.querySelector('.field')]]));
      return [...failures, ...pastTheRightEdge(root, editor, '.field, .btn, [data-rename-error]'), ...labelsAreWhollyDrawn(editor)];
    },
  },
  // The Weekly limits group, in each of the states its one button can be in.
  // The button is the group's only control and the inspect asserts it was
  // drawn, so a group that stopped drawing it fails here rather than passing
  // with nothing measured.
  ...([
    ['answered', {
      state: 'answered', at: Date.now() - 3 * 60_000,
      claude: {
        weekly: { pct: 86, resets_at_ms: Date.now() + 86_400_000 },
        five_hour: { pct: 60, resets_at_ms: Date.now() + 3_600_000 },
        checked_at_ms: Date.now() - 3 * 60_000,
      },
      codex: {
        error: "Codex doesn't report a weekly limit for this account.",
        checked_at_ms: Date.now() - 3 * 60_000,
      },
    }],
    ['checking', { state: 'checking' }],
    ['unanswered', { state: 'unanswered' }],
    ['refused', { state: 'refused', sentence: 'it was signed too long ago — send it again' }],
  ] as const).map(([word, limits]): Scenario => ({
    name: `settings: weekly limits, ${word}`,
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
      limits,
    }, settingsNoop),
    inspect: (root) => {
      const b = root.querySelector('[data-limits-check]') as HTMLElement | null;
      if (!b) return ['the Weekly limits group drew no Check again button, so nothing here was measured'];
      const rect = b.getBoundingClientRect();
      return rect.height >= 44 ? [] : [`Check again is ${Math.round(rect.width)}x${Math.round(rect.height)}`];
    },
  })),
  {
    name: 'settings: a revoke waiting on its answer',
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
      devices: {
        ...devicesView,
        pending: 'bb',
        lastError: 'The server could not reach the helper that removes tunnel peers. Nothing was taken away.',
      },
    }, settingsNoop),
  },
  // The gear itself lives on the list, so it is measured there rather than here.
  {
    name: 'list: with the way into settings',
    render: (r) => renderModelList(
      r, [runningRow], 'live', { ...noop, onOpenSettings: () => {} } as never,
      undefined, undefined, NOW,
    ),
  },
  {
    name: 'workspaces: direct-one route',
    render: (r) => renderWorkspaces(r, [directWorkspace], noop, { connState: 'live' }),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-workspace-direct="solo-workspace"]')) failures.push('the one-resident workspace has no direct conversation control');
      if (root.querySelector('[data-workspace] [data-edit-residents]')) failures.push('a workspace card carries its own Edit; the landing has one in the top-right action area');
      if (root.querySelectorAll('[data-edit-residents]').length !== 1) failures.push('the landing does not offer exactly one Edit');
      return failures;
    },
  },
  {
    name: 'workspaces: inline-two route',
    render: (r) => renderWorkspaces(r, [twoWorkspace], noop, { connState: 'live' }),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelectorAll('[data-resident-open]').length !== 2) failures.push('the two-resident workspace does not offer both residents inline');
      if (!root.querySelector('.workspaces-top-actions [data-edit-residents]')) failures.push('the landing has no Edit control in its top-right action area');
      if (root.querySelector('[data-workspace] [data-edit-residents]')) failures.push('inline-two repeats Edit inside the card');
      return failures;
    },
  },
  {
    name: 'workspaces: landing Edit and stopped selection',
    render: (r) => renderWorkspaces(r, [inlineCleanupWorkspace], noop, {
      connState: 'live', allModels: inlineCleanupRows,
      bulkRemoval: selectAllFor({ kind: 'all' }, inlineCleanupRows),
    }),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelectorAll('[data-bulk-select]:checked').length !== 2) {
        failures.push('both stopped inline rows are not selected');
      }
      if (!root.querySelector('[data-select-all]')) failures.push('inline selection has no Select all control');
      if (!root.querySelector('.workspaces-top-actions [data-bulk-done]')) failures.push('Done is not in the top-right action area');
      if (root.querySelectorAll('[data-bulk-done]').length !== 1) failures.push('Done is drawn more than once');
      return [...failures, ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    name: 'workspaces: three-plus listed inline',
    render: (r) => renderWorkspaces(r, [manyWorkspace], noop, { connState: 'live' }),
    inspect: (root) => !root.querySelector('[data-open-workspace]')
      && root.querySelectorAll('[data-resident]').length === 3
      && !root.textContent?.includes('Child excluded')
      ? [] : ['the three-plus workspace does not list exactly its three top-level residents on the landing'],
  },
  {
    name: 'workspaces: three-plus selection keeps a disabled row visible',
    render: (r) => renderWorkspaces(r, [cleanupWorkspace], noop, {
      connState: 'live', allModels: cleanupRows,
      bulkRemoval: selectAllFor(cleanupScope, cleanupRows),
    }),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelectorAll('[data-resident]').length !== 3) failures.push('the landing does not keep all three rows visible');
      if (root.querySelectorAll('[data-bulk-select]:checked').length !== 2) failures.push('only eligible stopped rows should be selected');
      if (!(root.querySelector('[data-bulk-select="cleanup-live"]') as HTMLInputElement | null)?.disabled) failures.push('running row is not disabled');
      if (!root.querySelector('[data-resident="cleanup-live"]')) failures.push('ineligible running row was hidden');
      return [...failures, ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    // The question and nothing else: "Remove N residents?", N counting the
    // residents ticked, over Cancel and one commit. Rendered where the two
    // counts differ — reporter ticked with its three sub-agents, archivist
    // alone: two residents, five records — so a count of records fails here.
    name: 'bulk removal: the confirmation asks only the question',
    render: (r) => renderWorkspaces(r, groupWorkspaces(reporterRows), noop, {
      connState: 'live', allModels: reporterRows,
      bulkRemoval: confirmBulkSelection(reporterSelection),
    }),
    inspect: (root) => {
      const confirmation = root.querySelector('[data-bulk-confirmation]');
      const failures: string[] = [];
      if (!confirmation) failures.push('plural confirmation is absent');
      const prose = Array.from(confirmation?.querySelectorAll('p') ?? []).map((p) => p.textContent);
      if (prose.length !== 1 || prose[0] !== 'Remove 2 residents?') failures.push(`the confirmation reads ${JSON.stringify(prose)}, not only "Remove 2 residents?"`);
      if (!confirmation?.querySelector('[data-bulk-cancel]')) failures.push('confirmation has no Cancel control');
      if (confirmation?.querySelector('[data-bulk-confirm-send]')?.textContent !== 'Remove 2 residents') failures.push('confirmation has no single commit control naming the count');
      return [...failures, ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    name: 'Spawned pane: mixed independent/native selection and disabled descendant',
    render: (r) => renderSession(r, 'owner-1', session({
      pane: 'spawned', spawnedPaneAvailable: true,
      spawnedPane: { children: spawnedRows.slice(0, 3), unidentified: false, gap: null },
      allModels: spawnedRows, bulkRemoval: spawnedSelection, bulkConnected: true,
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelectorAll('[data-bulk-select]:checked').length !== 2) failures.push('independent and native leaves were not selected together');
      if (!root.querySelector('[data-bulk-select="spawned-independent"]')) failures.push('independent leaf control is absent');
      if (!root.querySelector('[data-bulk-select="spawned-native"]')) failures.push('native leaf control is absent');
      if (!(root.querySelector('[data-bulk-select="spawned-parent"]') as HTMLInputElement | null)?.disabled) failures.push('parent with descendant is not disabled');
      // Operator: "Small green or red circle to the left to indicate which
      // spawned agents are active?" Every row leads with one, and the three
      // words a reader hears are not on the screen.
      const rows = Array.from(root.querySelectorAll('[data-spawned-child]'));
      if (rows.some((row) => !row.firstElementChild?.hasAttribute('data-status-dot'))) failures.push('a Spawned row does not lead with its status dot');
      if (/\b(Active|Inactive|Status unknown)\b/.test(Array.from(root.querySelectorAll('[data-spawned-child] *:not(.vh)'))
        .filter((node) => node.children.length === 0).map((node) => node.textContent).join(' '))) failures.push('a status word is visible beside a dot');
      return [...failures, ...pastTheRightEdge(root, root, 'button'), ...pastTheRightEdge(root, root, 'input')];
    },
  },
  {
    // Operator: "We should be able to remove all stopped residents." A
    // stopped root ticks with its whole subtree, but the landing does not list
    // that subtree ("for that we have the spawn tab"): the root's meta says
    // how many go with it, and a root held back says why in visible words.
    name: 'workspaces: landing Edit counts the sub-agents that go, and a blocked root says why',
    render: (r) => renderWorkspaces(r, groupWorkspaces(treeRows), noop, {
      connState: 'live', allModels: treeRows,
      bulkRemoval: selectAllFor({ kind: 'all' }, treeRows),
    }),
    inspect: (root) => {
      const failures: string[] = [];
      const boxes = Array.from(root.querySelectorAll<HTMLInputElement>('[data-bulk-select]'));
      if (boxes.some((box) => box.type !== 'checkbox')) failures.push('a selection control is not a real checkbox');
      if (boxes.some((box) => box.hasAttribute('role') || box.hasAttribute('aria-checked'))) failures.push('a checkbox carries a forged role or aria-checked');
      if (!root.querySelector<HTMLInputElement>('[data-bulk-select="tree-root"]')?.checked) failures.push('the stopped root is not checked');
      if (root.querySelector('[data-resident-tree], [data-resident-child]')) failures.push('the landing lists a subtree');
      for (const id of ['tree-kid', 'tree-grandkid', 'tree-task', 'tree-live']) {
        if (root.querySelector(`[data-resident="${id}"], [data-bulk-select="${id}"]`)) failures.push(`sub-agent ${id} is drawn on the landing`);
      }
      if (!root.querySelector('[data-resident-meta="tree-root"]')?.textContent?.endsWith(' · removes 3 sub‑agents too')) failures.push('the root does not say how many sub-agents go with it');
      if (root.querySelector('[data-forget-many]')?.textContent !== 'Remove (1)') failures.push('Remove does not count the one ticked resident');
      const blocked = root.querySelector<HTMLInputElement>('[data-bulk-select="tree-blocked"]');
      if (!blocked?.disabled) failures.push('a root with a live descendant is not disabled');
      const reason = blocked?.getAttribute('aria-describedby');
      const line = reason ? root.querySelector<HTMLElement>(`#${reason}`) : null;
      if (!line?.textContent?.startsWith('Can’t remove:') || !line.textContent.includes('still active')) failures.push('the blocked root carries no "Can’t remove: …" reason');
      if (!line || line.classList.contains('vh') || line.getBoundingClientRect().height === 0) failures.push('the blocked root\'s reason is not visible');
      if (/\b(Select|Selected)\b(?! all)/.test(root.querySelector('.workspace-list')?.textContent ?? '')) failures.push('a selection control still carries words');
      return [...failures, ...pastTheRightEdge(root, root, 'button'), ...pastTheRightEdge(root, root, 'input')];
    },
  },
  {
    name: 'workspaces: a long unbroken name stays inside its box beside the grey line',
    render: (r) => renderWorkspaces(r, groupWorkspaces(longNameRows), noop, { connState: 'live', allModels: longNameRows }),
    inspect: (root) => longNameFits(root, 'long-1', false),
  },
  {
    name: 'workspaces: a long unbroken name in Edit stays inside the screen',
    render: (r) => renderWorkspaces(r, groupWorkspaces(longNameRows), noop, { connState: 'live', allModels: longNameRows, bulkRemoval: petunioEditing }),
    inspect: (root) => longNameFits(root, 'long-1', true),
  },
  {
    name: 'workspaces: a coordinator waiting for you keeps its name level with its grey line',
    render: (r) => renderWorkspaces(r, groupWorkspaces(petunioRows), noop, { connState: 'live', allModels: petunioRows }),
    inspect: (root) => nameLevelWithMeta(root, 'petunio-1', false),
  },
  {
    name: 'workspaces: the same row in Edit keeps its name over its grey line',
    render: (r) => renderWorkspaces(r, groupWorkspaces(petunioRows), noop, { connState: 'live', allModels: petunioRows, bulkRemoval: petunioEditing }),
    inspect: (root) => nameLevelWithMeta(root, 'petunio-1', true),
  },
  {
    // The operator's two complaints about this screen, measured on the row
    // and the toolbar they were about: "the box to be ticked makes the name go
    // to new lines", and the toolbar's boxes "forcing a “new line” and
    // stacking them". The name is measured alone; the toolbar by the distinct
    // tops of the buttons it draws.
    name: 'workspaces: landing Edit keeps "reporter" on one line and the toolbar on one row',
    render: (r) => renderWorkspaces(r, groupWorkspaces(reporterRows), noop, {
      connState: 'live', allModels: reporterRows, bulkRemoval: reporterSelection,
    }),
    inspect: (root) => {
      const failures: string[] = [];
      const name = root.querySelector('[data-resident-open="reporter-1a2b"]');
      const meta = root.querySelector('[data-resident-meta="reporter-1a2b"]')?.textContent ?? '';
      if (!meta.startsWith('Claude Code · Coordinator · Stopped')) failures.push(`reporter's meta reads "${meta}"`);
      const lines = textLines(name);
      if (lines !== 1) failures.push(`"reporter" takes ${lines} lines`);
      const toolbarRows = rowsOf(root.querySelectorAll('[data-home-bulk] .bulk-removal-toolbar button'));
      if (toolbarRows !== 1) failures.push(`the toolbar's buttons take ${toolbarRows} rows`);
      // One row of one button is no toolbar: both actions are drawn.
      for (const sel of ['[data-select-all]', '[data-forget-many]']) {
        if (rowsOf(root.querySelectorAll(`[data-home-bulk] ${sel}`)) !== 1) failures.push(`${sel} is not drawn in the toolbar`);
      }
      const pillRows = rowsOf(root.querySelectorAll('[data-workspace="my_projects"] [data-indicator]'));
      if (pillRows !== 1) failures.push(`the count pills take ${pillRows} rows`);
      if (root.querySelector('[data-forget-many]')?.textContent !== 'Remove (2)') failures.push('Remove does not count the two ticked residents');
      return [...failures, ...smallChoices(root, '.bulk-row-select', '.bulk-row-box', 2), ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    // Every red line the landing can carry at once, each with its dismiss
    // control: a launch that did not start, a removal the server refused
    // after the selection closed, alerts that cannot arrive, and updates the
    // app could not read.
    name: 'workspaces: red lines on the landing, each with a 44px dismiss',
    render: (r) => {
      const refused = settleBulkRequest(
        beginBulkRequest(confirmBulkSelection(reporterSelection), 'dismiss-target'),
        'dismiss-target', 'acknowledged', [
          { model_id: 'reporter-1a2b', result: 'forgotten' }, { model_id: 'archivist-77aa', result: 'in-use' },
        ]);
      renderWorkspaces(r, groupWorkspaces(reporterRows), noop, {
        connState: 'live', allModels: reporterRows,
        notice: { text: 'reporter not started: folder missing', key: 'dismiss-launch' },
        bulkRemoval: leaveBulkSelection(refused),
        list: {
          editing: false, confirming: null, notify: new Set(['tunel-771588d811']),
          canReceiveAlerts: false, frameError: true,
        } as ListView,
      });
    },
    inspect: (root) => {
      const failures: string[] = [];
      for (const marker of ['data-launch-notice', 'data-bulk-outcome', 'data-alerts-blocked', 'data-frame-error']) {
        if (!root.querySelector(`[${marker}] [data-dismiss]`)) failures.push(`the [${marker}] line has no dismiss control`);
      }
      return [...failures, ...dismissControlsFit(root, 4), ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    name: 'bulk removal: pending acknowledgement',
    render: (r) => renderWorkspaces(r, [cleanupWorkspace], noop, {
      connState: 'live', allModels: cleanupRows,
      bulkRemoval: beginBulkRequest(confirmBulkSelection(selectAllFor(cleanupScope, cleanupRows)), 'pending-target'),
    }),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-bulk-status]')?.textContent?.includes('Removing')) failures.push('pending state is not visible');
      if (!(root.querySelector('[data-forget-many]') as HTMLButtonElement | null)?.disabled) failures.push('a second request is enabled while pending');
      return [...failures, ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    name: 'bulk removal: partial success and refusal',
    render: (r) => {
      const pending = beginBulkRequest(confirmBulkSelection(selectAllFor(cleanupScope, cleanupRows)), 'partial-target');
      const partial = settleBulkRequest(pending, 'partial-target', 'acknowledged', [
        { model_id: 'cleanup-a', result: 'forgotten' }, { model_id: 'cleanup-b', result: 'in-use' },
      ]);
      renderWorkspaces(r, [cleanupWorkspace], noop, {
        connState: 'live', allModels: cleanupRows, bulkRemoval: partial,
      });
    },
    inspect: (root) => {
      const text = root.querySelector('[data-bulk-status]')?.textContent ?? '';
      const failures: string[] = [];
      if (!text.startsWith('1 not removed: ')) failures.push('mixed result does not count the refusal');
      if (!text.includes('open in a terminal')) failures.push('refusal reason is absent');
      if (!root.querySelector('[data-bulk-select="cleanup-b"]:checked')) failures.push('refused still-eligible row is no longer selected');
      if (!(root.querySelector('[data-bulk-select="cleanup-a"]') as HTMLInputElement | null)?.disabled) failures.push('authoritatively removed row remains locally selectable');
      return failures;
    },
  },
  {
    name: 'bulk removal: unacknowledged timeout stays unknown',
    render: (r) => {
      const pending = beginBulkRequest(confirmBulkSelection(selectAllFor(cleanupScope, cleanupRows)), 'unknown-target');
      const unknown = settleBulkRequest(pending, 'unknown-target', 'unacknowledged');
      renderWorkspaces(r, [cleanupWorkspace], noop, {
        connState: 'live', allModels: cleanupRows, bulkRemoval: unknown,
      });
    },
    inspect: (root) => {
      const text = root.querySelector('[data-bulk-status]')?.textContent ?? '';
      const failures: string[] = [];
      if (!text.includes('No answer')) failures.push('timeout is not honestly shown as unknown');
      if (!text.includes('Check the list')) failures.push('unknown outcome lacks a safe next step');
      if (root.querySelector('[data-bulk-select]:checked') === null) failures.push('unknown rows were not retained selected');
      return failures;
    },
  },
  {
    name: 'workspaces: Settings control',
    render: (r) => renderWorkspaces(r, [directWorkspace], noop, { connState: 'live' }),
    inspect: (root) => root.querySelector('[data-open-settings]') ? [] : ['workspace landing has no Settings control'],
  },
  { name: 'list: empty', render: (r) => renderModelList(r, [], 'live', noop, undefined, undefined, NOW) },
  { name: 'list: link-lost', render: (r) => renderModelList(r, [runningRow], 'kill switch may be down', noop, undefined, undefined, NOW) },
  {
    name: 'list: editing',
    render: (r) => renderModelList(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW,
      { editing: true, confirming: null, notify: new Set() }),
  },
  {
    // The bell in both of its states, and the width question it raises: on a
    // row in edit mode the trailing edge carries the bell *and* a Remove, and
    // "Stop first" is the widest that Remove ever gets. A running row is what
    // produces it, so this scenario has one with its bell on.
    name: 'list: bells on and off, beside a refused Remove',
    render: (r) => renderModelList(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW,
      // With the line that says a lit bell cannot reach this device, since it
      // is drawn above these rows and shares their gutter.
      { editing: true, confirming: null, notify: new Set([runningRow.id]), canReceiveAlerts: false }),
    inspect: rowsFitTheWidth,
  },
  {
    // Both of the sheet's buttons and the refusal it can be carrying, measured
    // together: the sheet is the one screen in the app where a mis-sized
    // control sits under a tap that cannot be taken back.
    name: 'list: confirming a removal, refused',
    render: (r) => renderModelList(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW, {
      editing: true, confirming: stoppedRow.id, notify: new Set(),
      forget: { modelId: stoppedRow.id, state: 'acknowledged', result: 'running' },
    }),
  },
  {
    // Every state a row can carry, in one screen, so the pill's six labels
    // (`parts.ts`) and the running/stopped grouping (`isLive`, which counts
    // `handing-off` and `unreachable` as running) are both measured together
    // rather than one state at a time.
    name: 'list: a row in each of the six states',
    render: (r) => renderModelList(
      r,
      [startingRow, runningRow, handingOffRow, handedOffRow, stoppedRow, unreachableRow],
      'live', noop, undefined, undefined, NOW,
    ),
    inspect: (root) => {
      const failures: string[] = [];
      const expect: [ModelRow, string][] = [
        [startingRow, 'starting'], [runningRow, 'running'], [handingOffRow, 'handing-off'],
        [handedOffRow, 'handed-off'], [stoppedRow, 'stopped'], [unreachableRow, 'unreachable'],
      ];
      for (const [row, state] of expect) {
        const pill = root.querySelector(`[data-model="${row.id}"] .statepill`);
        if (!pill || pill.getAttribute('data-state') !== state) {
          failures.push(`${row.id}: expected a "${state}" pill, found ${pill?.getAttribute('data-state') ?? 'none'}`);
        }
      }
      return failures;
    },
  },
  {
    // The armed-PIN state: a real slide (see `armDeploySlider`) followed by
    // digits typed into the field, so the knob (now `[data-tap]`, see
    // `slider.ts`), the enabled PIN input, and the enabled submit button are
    // all measured in the state a phone actually shows mid-approval, not
    // only at rest.
    name: 'list: deploy card, armed for a PIN',
    render: (r) => {
      const deploy: DeployOverlayView = { card: deployCard };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
      armDeploySlider(r);
      const pin = r.querySelector('[data-deploy-pin]') as HTMLInputElement | null;
      if (!pin) throw new Error('the PIN field did not survive rendering');
      pin.value = '1357';
      pin.dispatchEvent(new Event('input', { bubbles: true }));
    },
    inspect: (root) => {
      const card = root.querySelector('[data-deploy-request]') as HTMLElement | null;
      if (!card) return ['no deploy card on the list'];
      const failures: string[] = [];
      const submit = card.querySelector('[data-deploy-submit]') as HTMLButtonElement | null;
      if (!submit || submit.disabled) failures.push('the submit control is still disabled after a full slide and a typed PIN');
      const pin = card.querySelector('[data-deploy-pin]') as HTMLInputElement | null;
      if (!pin || pin.disabled) failures.push('the PIN field is still disabled after a full slide');
      return [
        ...failures,
        ...pastTheRightEdge(root, card, '.deploycard-hash-full, .deploycard-commit, .deploycard-claimed-summary, .deploycard-target, .btn'),
        ...labelsAreWhollyDrawn(card),
      ];
    },
  },
  {
    // The root card, armed for a PIN, under a deploy card, with the longest
    // command shape it meets: one unbroken argument, a quoted one with an
    // escaped bidi override, and a folder with a space. Decline, the knob,
    // the PIN field and the submit are all measured in the armed state.
    name: 'list: root card, armed for a PIN, under a deploy card',
    render: (r) => {
      const deploy: DeployOverlayView = { card: deployCard };
      const rootView: RootOverlayView = {
        card: {
          request_id: 'rr-target', model_id: 'm1',
          argv: ['/usr/bin/apt-get', 'install', '-y', 'a-very-long-package-name-without-any-break-in-it-at-all-0123456789', 'sh', '-c', 'echo a\u202eb'],
          cwd: '/home/op/Programs/my_projects/a folder with spaces/and-a-long-tail',
          requested_at: NOW, expires_at: NOW + 900_000,
        },
        sessionName: 'tunel',
      };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy, rootView);
      armDeploySlider(r, '[data-root-slide]');
      const pin = r.querySelector('[data-root-pin]') as HTMLInputElement | null;
      if (!pin) throw new Error('the root PIN field did not survive rendering');
      pin.value = '1357';
      pin.dispatchEvent(new Event('input', { bubbles: true }));
    },
    inspect: (root) => {
      const card = root.querySelector('[data-root-card]') as HTMLElement | null;
      if (!card) return ['no root card on the list'];
      const failures: string[] = [];
      const submit = card.querySelector('[data-root-submit]') as HTMLButtonElement | null;
      if (!submit || submit.disabled) failures.push('the root submit is still disabled after a full slide and a typed PIN');
      if (!card.querySelector('[data-root-decline]')) failures.push('no Decline on the root card');
      return [
        ...failures,
        ...pastTheRightEdge(root, card, '.rootcard-title, .rootcard-command, .rootcard-cwd, .btn'),
        ...labelsAreWhollyDrawn(card),
      ];
    },
  },
  {
    // A root result replaces the card: one line and its ×.
    name: 'list: root card, settled as refused',
    render: (r) => {
      const rootView: RootOverlayView = {
        card: null,
        result: { request_id: 'rr-target', outcome: 'refused', message: "Not run: this device's deploy key is not trusted." },
      };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, undefined, rootView);
    },
    inspect: (root) => {
      const line = root.querySelector('[data-root-result="refused"]') as HTMLElement | null;
      if (!line) return ['no root result line on the list'];
      return [
        ...(line.querySelector('[data-dismiss]') ? [] : ['the root result line has no ×']),
        ...pastTheRightEdge(root, line, '.s-main'),
      ];
    },
  },
  {
    // The settled state: the slide-then-PIN control is gone entirely and
    // replaced by an outcome banner — a different subtree, so it needs its
    // own pass rather than being inferred safe from the armed scenario above.
    name: 'list: deploy card, settled',
    render: (r) => {
      const deploy: DeployOverlayView = {
        card: deployCard,
        result: { request_id: deployCard.request_id, serial: deployCard.serial, outcome: 'installed', message: '' },
      };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
    },
    inspect: (root) => {
      const card = root.querySelector('[data-deploy-request]') as HTMLElement | null;
      if (!card) return ['no deploy card on the list'];
      const failures: string[] = [];
      if (card.querySelector('[data-deploy-approve-section]')) {
        failures.push('the approve control is still present on a settled card');
      }
      if (!card.querySelector('[data-deploy-result="installed"]')) failures.push('no settled-outcome banner on a settled card');
      return [
        ...failures,
        ...pastTheRightEdge(root, card, '.deploycard-hash-full, .deploycard-commit, .deploycard-claimed-summary, .statusbanner'),
      ];
    },
  },
  {
    // The card with the audit facts opened, led by an earlier failed rollback
    // and drawn for an updater that arms the watchdog: the longest the card gets.
    name: 'list: deploy card, details open, after a failed rollback',
    render: (r) => {
      const deploy: DeployOverlayView = { card: { ...deployCard, watchdog: true, previous_rollback_failed: true } };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
      (r.querySelector('[data-deploy-details]') as HTMLDetailsElement).open = true;
    },
    inspect: (root) => {
      const card = root.querySelector('[data-deploy-request]') as HTMLElement | null;
      if (!card) return ['no deploy card on the list'];
      const failures: string[] = [];
      if (!card.querySelector('[data-deploy-rollback-warning]')) failures.push('no failed-rollback warning on the card');
      if (card.querySelector('[data-deploy-rollback-warning] [data-dismiss]')) failures.push('the failed-rollback warning can be put away');
      if (card.querySelector('[data-deploy-rollback-warning]')?.textContent !== 'The last rollback failed.') {
        failures.push('the card does not lead with "The last rollback failed."');
      }
      const slide = card.querySelector('[data-deploy-slide]')?.textContent ?? '';
      if (!slide.includes('Slide to approve') || slide.includes('Install over')) {
        failures.push('the slide does not carry the ordinary label');
      }
      return [
        ...failures,
        ...pastTheRightEdge(root, card, '.deploycard-hash-full, .deploycard-commit, .deploycard-claimed-summary, .deploycard-target, .deploycard-provenance, .deploycard-fine, .statusbanner, .btn'),
        ...labelsAreWhollyDrawn(card),
      ];
    },
  },
  ...(['awaiting_commit', 'rolled_back', 'rollback_failed'] as const).map((outcome) => ({
    // Each new settled state, with the standing warning where one rides along,
    // because a banner that wraps differently is a different subtree to measure.
    name: `list: deploy card, ${outcome}`,
    render: (r: HTMLElement) => {
      const deploy: DeployOverlayView = {
        card: { ...deployCard, watchdog: true },
        result: {
          request_id: deployCard.request_id, serial: deployCard.serial, outcome, message: '',
          ...(outcome === 'rolled_back' ? { reason: 'no_device_reached', outstanding_rollback_failure: true } : {}),
        },
      };
      renderModelList(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
    },
    inspect: (root: HTMLElement) => {
      const card = root.querySelector('[data-deploy-request]') as HTMLElement | null;
      if (!card) return ['no deploy card on the list'];
      const failures: string[] = [];
      if (card.querySelector('[data-deploy-approve-section]')) failures.push('the approve control is still present');
      if (!card.querySelector(`[data-deploy-result="${outcome}"]`)) failures.push(`no ${outcome} banner`);
      if (outcome === 'rolled_back' && !card.querySelector('[data-deploy-rollback-warning]')) failures.push('no standing warning');
      return [...failures, ...pastTheRightEdge(root, card, '.deploycard-claimed-summary, .statusbanner')];
    },
  })),
  {
    // K7 at rest, never tapped: no panel takes space while closed (a CSS rule
    // can outrank the UA's `[hidden]`, and once did), and the command under
    // the button is a code box the column's width.
    name: 'settings: deploy key, none (K7)',
    render: (r) => {
      const deployEnroll: DeployEnrollView = { hasKey: false, busy: false, progress: null, error: null, fingerprint: null, stage: 'none' };
      renderSettings(r, { display: { formatMessages: true, thinkingAnimation: true }, buildId: 'build-9f2a1c', server: '10.7.0.1:8443', deployEnroll }, settingsNoop);
    },
    inspect: (root) => {
      const failures: string[] = [];
      const { group, toggle, panel } = deployKeyBoxes(root);
      if (!panel) return ['the enrolment control did not render at all'];
      const style = getComputedStyle(panel);
      if (style.display !== 'none') failures.push(`panel: hidden=${panel.hidden} but computed display is "${style.display}"`);
      if (panel.getBoundingClientRect().height > 0) failures.push('panel takes up space while closed');
      const box = root.querySelector('[data-deploy-enroll-hint] .codebox') as HTMLElement | null;
      if (box && getComputedStyle(box).whiteSpace !== 'pre') failures.push('the command wraps');
      if (box && parseFloat(getComputedStyle(box).fontSize) !== parseFloat(getComputedStyle(document.body).fontSize)) {
        failures.push('the code box is not at the body size');
      }
      return [...failures, ...fullColumnWidth(group, [['the button', toggle], ['the command', box]])];
    },
  },
  {
    // K1, the PIN form, mid-entry. Panel, fields and button all the column's
    // width (the operator's rule 7).
    name: 'settings: deploy key, choosing a PIN (K1)',
    render: (r) => {
      const deployEnroll: DeployEnrollView = { hasKey: true, busy: false, progress: null, error: null, fingerprint: null, stage: 'set' };
      renderSettings(r, { display: { formatMessages: true, thinkingAnimation: true }, buildId: 'build-9f2a1c', server: '10.7.0.1:8443', deployEnroll }, settingsNoop);
      (r.querySelector('[data-deploy-enroll-toggle]') as HTMLButtonElement).click();
      const pin1 = r.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
      pin1.value = '1234';
      pin1.dispatchEvent(new Event('input', { bubbles: true }));
    },
    inspect: (root) => {
      const { group, toggle, panel } = deployKeyBoxes(root);
      if (!panel || panel.hidden) return ['the PIN form did not open'];
      const fields = Array.from(panel.querySelectorAll('.field')) as HTMLElement[];
      return [
        ...fullColumnWidth(group, [['the button', toggle], ['the panel', panel]]),
        ...fullColumnWidth(panel, fields.map((f, i) => [`PIN field ${i + 1}`, f] as const)),
        ...pastTheRightEdge(root, panel, '.field, .btn, .deployenroll-intro'),
        ...labelsAreWhollyDrawn(panel),
      ];
    },
  },
  {
    // K4: the fingerprint to type at the computer, in a code box. The one
    // string here a clipped box would make a security failure rather than a
    // cosmetic one.
    name: 'settings: deploy key, fingerprint to type (K4)',
    render: (r) => {
      const deployEnroll: DeployEnrollView = {
        hasKey: true, busy: false, progress: null, error: null, fingerprint: 'a1b2c3d4', stage: 'unconfirmed',
      };
      renderSettings(r, { display: { formatMessages: true, thinkingAnimation: true }, buildId: 'build-9f2a1c', server: '10.7.0.1:8443', deployEnroll }, settingsNoop);
    },
    inspect: (root) => {
      const { group, toggle, panel } = deployKeyBoxes(root);
      const fpValue = root.querySelector('[data-deploy-enroll-fp-value]') as HTMLElement | null;
      if (!panel || panel.hidden || !fpValue) return ['the fingerprint was not shown'];
      if ((fpValue.textContent ?? '') !== 'a1b2c3d4') return ['the fingerprint value is not shown legibly'];
      return [
        ...fullColumnWidth(group, [['the button', toggle], ['the panel', panel]]),
        ...fullColumnWidth(panel, [['the code box', fpValue], ['Done', root.querySelector('[data-deploy-enroll-done]')]]),
        ...pastTheRightEdge(root, panel, '.codebox, .btn'),
        ...labelsAreWhollyDrawn(panel),
      ];
    },
  },
  {
    // K5: a key the server has not echoed. The operator's rule 7 was written
    // about exactly this screen: the box below the button the same width as
    // the button.
    name: 'settings: deploy key, not on the server yet (K5)',
    render: (r) => {
      const deployEnroll: DeployEnrollView = { hasKey: true, busy: false, progress: null, error: null, fingerprint: null, stage: 'unsent' };
      renderSettings(r, { display: { formatMessages: true, thinkingAnimation: true }, buildId: 'build-9f2a1c', server: '10.7.0.1:8443', deployEnroll }, settingsNoop);
    },
    inspect: (root) => {
      const { group, toggle, panel } = deployKeyBoxes(root);
      const resend = root.querySelector('[data-deploy-enroll-resend]') as HTMLElement | null;
      if (!panel || panel.hidden || !resend) return ['K5 was not shown'];
      return [
        ...fullColumnWidth(group, [['the button', toggle], ['the panel', panel]]),
        ...fullColumnWidth(panel, [['Send again', resend]]),
        ...labelsAreWhollyDrawn(panel),
      ];
    },
  },
  { name: 'browse: loaded', render: (r) => renderBrowser(r, loadedView, noop, NOW) },
  { name: 'browse: loading', render: (r) => renderBrowser(r, loadingView, noop, NOW) },
  {
    name: 'browse: here_sessions>0',
    render: (r) => renderBrowser(r, occupiedView, noop, NOW),
    inspect: (root) => {
      const banner = root.querySelector('[data-occupied-warning]') as HTMLElement | null;
      const act = root.querySelector('[data-open-occupant]') as HTMLElement | null;
      const main = banner?.querySelector('.b-main') as HTMLElement | null;
      if (!banner || !act || !main) return ['the occupied banner is missing a part'];
      const b = banner.getBoundingClientRect();
      const a = act.getBoundingClientRect();
      const m = main.getBoundingClientRect();
      const failures: string[] = [];
      // The banner sits above the listing, so its height is taken straight out
      // of what the operator can see. It measured 536px when the action was a
      // full-width button: as a flex sibling it claimed the row and wrapped the
      // sentence into a narrow column. Two lines and a control is the shape.
      if (b.height > 120) {
        failures.push(`the occupied banner is ${Math.round(b.height)}px tall, pushing the listing off the screen`);
      }
      // The other half of the same failure, and the one that explains it: the
      // text must keep most of the width rather than being squeezed by its
      // neighbour.
      if (m.width < b.width * 0.55) {
        failures.push(`the banner's text has only ${Math.round((m.width / b.width) * 100)}% of the width`);
      }
      if (a.height < 44) failures.push(`the banner action is ${Math.round(a.height)}px tall`);
      return failures;
    },
  },
  { name: 'browse: no root', render: (r) => renderBrowser(r, noRootView, noop, NOW) },
  {
    // Every launch choice and the final action now live in the same form. This
    // screen measures the actual pre-launch composition, not a modal state.
    name: 'browse: launch options',
    render: (r) => {
      renderBrowser(r, loadedView, noop, NOW);
      const residentName = r.querySelector('[data-resident-name]') as HTMLInputElement;
      residentName.value = 'Review';
      residentName.dispatchEvent(new Event('input'));
    },
    inspect: (root) => {
      const composition = root.querySelector('[data-launch-options]');
      if (!composition) return ['the launch options group is missing'];
      const missing = ['claude-code', 'codex']
        .filter((hn) => !composition.querySelector(`[data-harness="${hn}"]`));
      if (!composition.querySelector('[data-provider="ollama"]')) missing.push('the Ollama row');
      if (!root.querySelector('[data-launch-here]')) missing.push('final Launch here action');
      return missing.length ? [`the launch form is missing ${missing.join(' or ')}`] : [];
    },
  },
  {
    // The Ollama row chosen and its wheel drawn, with names as long as the
    // ones Ollama really lists and both tags, so each wheel row is measured.
    name: 'browse: launch wheel (Ollama)',
    render: (r) => {
      renderBrowser(r, loadedView, noop, NOW);
      const row = r.querySelector('[data-provider="ollama"]') as HTMLInputElement;
      row.checked = true;
      row.dispatchEvent(new Event('change'));
      renderBrowser(r, { ...loadedView, launchModels: {
        row: { harness: 'codex', provider: 'ollama' }, state: 'models', recent: ['qwen3:0.6b'],
        models: [
          { id: 'gemma4:31b-cloud', label: 'gemma4:31b', place: 'cloud' },
          { id: 'qwen3:0.6b', label: 'qwen3:0.6b', place: 'local' },
          { id: 'nemotron-3-ultra:cloud', label: 'nemotron-3-ultra', place: 'cloud' },
          { id: 'deepseek-v4-pro:0813', label: 'deepseek-v4-pro:0813', place: 'cloud' },
          { id: 'a-very-long-community-model-name:70b-instruct-q4_K_M',
            label: 'a-very-long-community-model-name:70b-instruct-q4_K_M', place: 'local' },
        ],
      } }, noop, NOW);
    },
    inspect: (root) => (root.querySelectorAll('[data-wheel-row]').length === 5
      ? [] : ['the Ollama wheel is missing rows']),
  },
  {
    // The Claude Code row chosen and its wheel drawn on the harness default.
    name: 'browse: launch wheel (Claude Code)',
    render: (r) => {
      renderBrowser(r, loadedView, noop, NOW);
      const row = r.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
      row.checked = true;
      row.dispatchEvent(new Event('change'));
      renderBrowser(r, { ...loadedView, launchModels: {
        row: { harness: 'claude-code' }, state: 'models', recent: [], default: 'opus',
        models: ['fable', 'haiku', 'opus', 'sonnet'].map((id) => ({ id, label: id })),
      } }, noop, NOW);
    },
    inspect: (root) => {
      const rows = root.querySelectorAll('[data-wheel-row]').length;
      const centred = root.querySelector('[data-centred]')?.getAttribute('data-wheel-row');
      return rows === 4 && centred === 'opus' ? [] : [`the Claude Code wheel drew ${rows} rows centred on ${centred}`];
    },
  },
  {
    name: 'browse: creating a folder',
    render: (r) => {
      renderBrowser(r, loadedView, noop, NOW);
      const residentName = r.querySelector('[data-resident-name]') as HTMLInputElement;
      residentName.value = 'Review';
      residentName.dispatchEvent(new Event('input'));
      const field = r.querySelector('[data-new-dir]') as HTMLInputElement;
      field.value = 'a-new-project-with-a-long-enough-name-to-wrap';
      field.dispatchEvent(new Event('input'));
    },
    inspect: (root) => (root.querySelector('[data-new-dir]') && root.querySelector('[data-create-launch]')
      ? [] : ['folder input or final Create & launch action is missing']),
  },
  {
    name: 'browse: named launch beside another resident',
    render: (r) => {
      renderBrowser(r, {
        ...occupiedView, here_sessions: 1, occupied_workspace: true,
        resident_names: ['Existing'], entries: [],
      }, noop, NOW);
      const residentName = r.querySelector('[data-resident-name]') as HTMLInputElement;
      residentName.value = 'Review';
      residentName.dispatchEvent(new Event('input'));
      const harness = r.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
      harness.checked = true;
      harness.dispatchEvent(new Event('change'));
    },
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-resident-name]')) failures.push('resident-name field is missing');
      if (!root.querySelector('[data-coordinator]')) failures.push('coordinator choice is missing');
      if (root.querySelector('[data-overwrite-acceptance]')) failures.push('a shared-workspace consent tick is drawn');
      if (root.querySelector('[data-can-spawn]')) failures.push('phone launch unexpectedly offers can_spawn');
      // The two harness rings and the coordinator box are drawn small over
      // native inputs that keep the whole 44px.
      return [...failures, ...smallChoices(root, '.launch-radio', 'i', 2),
        ...smallChoices(root, '.launch-coordinator .bulk-row-select', '.bulk-row-box', 1)];
    },
  },
  {
    name: 'session: running, with a trace',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: detailFrames }), noop, NOW),
    inspect: composerFocusRing,
  },
  {
    name: 'session: independent spawned child keeps ordinary controls and its own trace',
    render: (r) => renderSession(r, 'child-ind-1', session({
      row: activityRow('child-ind-1', 'Independent review', 'native-workspace', 'running', {
        parent_id: 'owner-1', origin: 'tunel-spawned',
      }),
      frames: [detailFrames[0]!], draft: 'child-only draft',
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-chat]')) failures.push('independent child has no composer');
      if (!root.querySelector('[data-send]')) failures.push('independent child has no Send control');
      if (!root.querySelector('[data-stop]')) failures.push('independent child has no hard Stop');
      if (!root.querySelector('[data-context-gauge]')) failures.push('independent child has no context gauge');
      if (!root.querySelector('[data-open-files]')) failures.push('independent child has no file viewer entry');
      if ((root.querySelector('[data-chat]') as HTMLTextAreaElement | null)?.value !== 'child-only draft') {
        failures.push('independent child draft is not retained in its own composer');
      }
      return failures;
    },
  },
  {
    name: 'session: read-only native child',
    render: (r) => renderSession(r, 'native-readonly', session({
      row: nativeRow('native-readonly'),
      stateWord: 'running',
      native: {
        nativeState: 'running', nativeGeneration: 3, executionScope: 'unknown',
        cooperativeCancelMeasured: false,
        controls: { directInput: false, cancellation: 'disabled', retire: false,
          contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
        owner: null,
      },
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!(root.querySelector('[data-chat]') as HTMLTextAreaElement | null)?.disabled) failures.push('native composer is not disabled');
      if (!root.querySelector('[data-native-read-only]')) failures.push('read-only explanation is missing');
      if (root.querySelector('[data-pick-up]')) failures.push('native row offers independent Pick up');
      if (root.querySelector('[data-cancel-native]')) failures.push('unmeasured native cancel is offered');
      if (!root.querySelector('[data-native-owner-stop-limitation]')) failures.push('owner limitation is missing');
      return failures;
    },
  },
  {
    name: 'session: cancellable native child and owner-scoped Stop',
    render: (r) => renderSession(r, 'native-cancellable', session({
      row: nativeRow('native-cancellable'),
      native: {
        nativeState: 'running', nativeGeneration: 3, executionScope: 'owner-unit',
        cooperativeCancelMeasured: true,
        controls: { directInput: true, cancellation: 'enabled', retire: false,
          contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
        owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' },
      },
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-cancel-native="native-cancellable"]')) failures.push('measured native cancellation is absent');
      if (!(root.querySelector('[data-native-owner-stop]')?.textContent ?? '').includes('Stop Coordinator and its native agents.')) {
        failures.push('owner-unit Stop does not name the owner and native agents');
      }
      if (root.querySelector('[data-pick-up]')) failures.push('native row offers independent Pick up');
      return failures;
    },
  },
  {
    name: 'session: a found Claude Code row under its resident',
    render: (r) => renderSession(r, 'owner-1', session({
      pane: 'spawned', backTarget: 'conversation', spawnedPaneAvailable: true,
      spawnedPane: { children: [foundRow], unidentified: false, gap: null },
      allModels: [foundRow],
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector(`[data-open-found="${foundRow.id}"]`)) failures.push('the found row has no control to open it');
      if (root.querySelector(`[data-bulk-select="${foundRow.id}"]`)) failures.push('the found row carries a selection control');
      return failures;
    },
  },
  {
    name: 'found: a page of the conversation',
    render: (r) => renderFoundConversation(r, foundState({ pages: [foundPage] }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-found-tail] [data-role="assistant"]')) failures.push('the page drew no message');
      if (!root.querySelector('[data-found-tail] [data-tool="Bash"]')) failures.push('the page drew no tool call');
      if (!root.querySelector('[data-found-tail] .is-found-prompt[data-role="user"]')) failures.push('the typed prompt is not drawn as a prompt');
      if (!root.querySelector('[data-found-tail] [data-tool="context"]')) failures.push('the task notification is not folded as context');
      if (root.querySelector('[data-chat], [data-stop]')) failures.push('the found screen carries a control');
      return failures;
    },
  },
  {
    name: 'found: a refusal',
    render: (r) => renderFoundConversation(r, foundState({ refused: 'unreadable', refusalKey: 'n1' }), noop),
    inspect: (root) => root.querySelector('[data-found-refusal] [data-dismiss]')
      ? [] : ['the refusal has no dismiss control'],
  },
  {
    name: 'session: the unidentified sub-agent row and return navigation',
    render: (r) => renderSession(r, 'owner-1', session({
      pane: 'spawned', backTarget: 'conversation', spawnedPaneAvailable: true,
      spawnedPane: { children: [nativeRow('native-child')], unidentified: true, gap: null },
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-spawned-unidentified] [data-open-spawned-child]')) failures.push('the unidentified row has no control to open it');
      if (root.querySelector('[data-back]')?.textContent !== '‹ Conversation') failures.push('Back does not return from Spawned to Conversation');
      if (!root.querySelector('[data-session-pane="conversation"]')) failures.push('Conversation pane switch is absent');
      if (!root.querySelector('[data-edit-residents]')) failures.push('Spawned pane has no Edit control');
      return failures;
    },
  },
  { name: 'session: a bare tool disclosure summary', render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [shortToolFrame] }), noop, NOW) },
  {
    // On the device every tool row rendered as a blank hairline: present,
    // tappable, but its summary carried no visible text and no height. This
    // scenario measures the summary itself, not just the row's outer
    // `details`, because that is the element whose contents went missing.
    name: 'session: a tool disclosure summary lays out its contents',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: detailFrames }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      // A tool disclosure is a control: it is the only way to read what a resident
      // actually did. Measured, because its summary carries min-height:44px and on
      // the device that rule was not taking effect at all — the row rendered as a
      // hairline with its text invisible.
      const row = root.querySelector('details.tool');
      const summary = row?.querySelector('summary');
      const h = summary?.getBoundingClientRect().height ?? 0;
      if (h < 44) failures.push(`tool row summary is ${h}px, under the 44px minimum`);
      const text = (summary?.textContent ?? '').trim();
      if (text.length === 0) failures.push('tool row summary renders no text');
      return failures;
    },
  },
  {
    // The two slide-to-confirm controls, measured for real. They are divs
    // rather than buttons, so `assertTargets` only reaches them through its
    // `[role=button]` clause — and the knob inside each is the 44px disc the
    // thumb actually lands on, which nothing else in this suite measures.
    name: 'session: the slide-to-confirm controls, with nothing typed',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [] }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      for (const sel of ['[data-send]', '[data-stop]']) {
        const control = root.querySelector(sel) as HTMLElement | null;
        if (!control) { failures.push(`${sel}: not on the screen at all`); continue; }
        const knob = control.querySelector('[data-slider-knob]') as HTMLElement | null;
        if (!knob) { failures.push(`${sel}: no knob to slide`); continue; }
        const k = knob.getBoundingClientRect();
        if (k.height < 44 || k.width < 44) {
          failures.push(`${sel} knob is ${Math.round(k.width)}x${Math.round(k.height)}, under 44px`);
        }
        // The knob has to fit inside its track with room to travel, or the
        // gesture has nowhere to go — the failure mode a percentage-based
        // transform produced, only from the other direction.
        const t = control.getBoundingClientRect();
        if (t.width - k.width < 60) {
          failures.push(`${sel}: only ${Math.round(t.width - k.width)}px of travel, too little to slide`);
        }
        if (k.top < t.top - 0.5 || k.bottom > t.bottom + 0.5) {
          failures.push(`${sel}: the knob sits outside its own track`);
        }
      }
      // Both of them below the box, which is the whole point of the move.
      const field = root.querySelector('[data-chat]');
      const send = root.querySelector('[data-send]');
      const stop = root.querySelector('[data-stop]');
      if (field && send && !(field.compareDocumentPosition(send) & Node.DOCUMENT_POSITION_FOLLOWING)) {
        failures.push('Send is not below the message box');
      }
      if (field && stop && !(field.compareDocumentPosition(stop) & Node.DOCUMENT_POSITION_FOLLOWING)) {
        failures.push('Stop is not below the message box');
      }
      return failures;
    },
  },
  {
    name: 'session: a stopped session, slid controls and a trace to read',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: [shortToolFrame], stoppedAt: stoppedRow.last_activity,
    }), noop, NOW),
  },
  {
    name: 'session: directly removable stopped resident header action',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', canRemove: true, row: stoppedRow,
      removal: { editing: false, confirming: null, notify: new Set() } satisfies ListView,
    }), noop, NOW),
    inspect: (root) => {
      const action = root.querySelector('[data-session-remove]') as HTMLButtonElement | null;
      if (!action) return ['eligible stopped session has no conversation-header removal action'];
      return action.getAttribute('aria-label') === 'Remove dotfiles'
        ? [] : ['conversation-header removal action is not accessibly named'];
    },
  },
  {
    name: 'session: gap marker and a stop outcome',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: detailFrames, gap: { count: 18 }, stop: { state: 'acknowledged', mode: 'stop', result: 'failed' },
    }), noop, NOW),
    inspect: (root) => {
      const marker = root.querySelector('.gapmark') as HTMLElement | null;
      if (!marker) return ['no gap marker on a session holding records back'];
      // Below a page there is one thing to do and one control to do it with.
      if (marker.querySelectorAll('button').length !== 1) {
        return ['a gap smaller than one page draws more than one control'];
      }
      // The failed stop is a red line, and closes with the same 44px ×.
      return [...pastTheRightEdge(root, marker, 'button'), ...dismissControlsFit(root, 1)];
    },
  },
  {
    // The two-choice marker: two pill buttons and two rules on one row at
    // 390px, which is the shape that has put a control under the bezel
    // before. The counts are the widest they realistically get — a
    // four-figure conversation — so this measures the labels at full length
    // rather than at "18".
    name: 'session: a gap offering both a page and the whole conversation',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: detailFrames, gap: { count: 1180 },
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const marker = root.querySelector('.gapmark') as HTMLElement | null;
      if (!marker) return ['no gap marker on a session holding records back'];
      const some = marker.querySelector('[data-expand-some]') as HTMLElement | null;
      const all = marker.querySelector('[data-expand-all]') as HTMLElement | null;
      if (!some) failures.push('no control for another page of records');
      if (!all) failures.push('no control for the whole conversation');
      if (!some || !all) return failures;
      // Side by side, not stacked one behind the other: two controls sharing a
      // row must each be reachable, and a wrap that hides one is invisible to
      // a height check.
      if (some.getBoundingClientRect().right > all.getBoundingClientRect().left + 0.5) {
        failures.push('the two choices overlap');
      }
      // A label cut off by its own box is a tap whose meaning cannot be read,
      // and the box still measures as fitting.
      for (const b of [some, all]) {
        if (b.scrollWidth > b.clientWidth + 1) {
          failures.push(`"${b.textContent}" is cut off by ${Math.round(b.scrollWidth - b.clientWidth)}px`);
        }
      }
      return [...failures, ...pastTheRightEdge(root, marker, 'button')];
    },
  },
  {
    name: 'session: coordinator-origin bubble and accessible sender',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: [coordinatorFrame, operatorFrame],
    }), noop, NOW),
    inspect: coordinatorAppearance,
  },
  {
    name: 'session: full typed write-grant card',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [writeGrantCard] }), noop, NOW),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="grant-r1"]') as HTMLElement | null;
      if (!card) return ['no typed write-grant approval card'];
      const failures = pastTheRightEdge(root, card,
        '.toolrow, .writegrant-details, .writegrant-value, .writegrant-details li, .btn');
      if (!card.querySelector('[data-write-grant-root]')) failures.push('the exact requested root is not visible');
      if (!card.querySelector('[data-write-grant-exclusions]')) failures.push('permanent exclusions are not visible');
      if (card.querySelectorAll('[data-write-grant-warning]').length !== 5) {
        failures.push('not every typed write-grant warning is visible');
      }
      return [...failures, ...labelsAreWhollyDrawn(card)];
    },
  },
  {
    name: 'session: disconnected reconfiguration still shows durable authority status',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [awaitingGrant],
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-grant-phase="awaiting-registration"]')) failures.push('durable grant phase is hidden');
      if (!root.querySelector('[data-stop]')) failures.push('hard Stop is absent during reconfiguration');
      if (root.querySelector('[data-pick-up], [data-resume], [data-session-remove]')) {
        failures.push('pick-up, resume, or removal is offered during reconfiguration');
      }
      return failures;
    },
  },
  {
    name: 'session: awaiting registration says authority outcome unknown',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [awaitingGrant],
    }), noop, NOW),
    inspect: (root) => root.querySelector('[data-grant-phase-copy]')?.textContent
      ?.includes('authority outcome unknown') ? [] : ['unknown-authority wording is absent'],
  },
  {
    name: 'session: rollback and failure retain their non-success truth',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [rollbackGrant, failedGrant],
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-grant-phase="rolling-back"]')) failures.push('rollback phase is absent');
      if (!root.querySelector('[data-grant-phase="failed"]')) failures.push('failure phase is absent');
      if (!root.querySelector('[data-grant-reason]')) failures.push('typed failure reason is absent');
      if (!root.querySelector('[data-stop]')) failures.push('hard Stop is absent during rollback/failure');
      return failures;
    },
  },
  {
    name: 'session: stopped, with a trace to return to',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: detailFrames,
      stop: { state: 'acknowledged', mode: 'stop', result: 'stopped' },
      stoppedAt: stoppedRow.last_activity,
    }), noop, NOW),
  },
  {
    name: 'session: stopped, a resume pending and the buttons disabled',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: detailFrames, resume: { state: 'pending' },
      stoppedAt: stoppedRow.last_activity,
    }), noop, NOW),
  },
  {
    // `handed-off` shares its mode ('stopped') with `stopped` itself — the
    // action slot alone cannot tell them apart, which is what the header pill
    // is for. Offers Pick up, the same as a plain `stopped` session.
    name: 'session: handed off, offers Pick up',
    render: (r) => renderSession(r, 'tunel-hoff2', session({
      mode: 'stopped', stateWord: 'handed-off', frames: detailFrames, stoppedAt: handedOffRow.last_activity,
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-pick-up]')) failures.push('no Pick up control on a handed-off session');
      if (root.querySelector('[data-stop]')) failures.push('a Stop slider is on a handed-off session, which has nothing left to stop');
      const pill = root.querySelector('.state-slot .statepill');
      if (pill?.getAttribute('data-state') !== 'handed-off') {
        failures.push(`state pill reads "${pill?.getAttribute('data-state') ?? 'none'}", not handed-off`);
      }
      return failures;
    },
  },
  {
    // `handing-off` renders in `mode: 'running'` — the kill is still in
    // flight, so the composer and trace stay live — but `isLive` counts it as
    // live, so the action slot still offers Stop rather than Pick up.
    name: 'session: handing off, still offers Stop',
    render: (r) => renderSession(r, 'tunel-hoff1', session({
      mode: 'running', stateWord: 'handing-off', frames: detailFrames,
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-stop]')) failures.push('no Stop control on a handing-off session');
      if (root.querySelector('[data-pick-up]')) failures.push('a Pick-up button is on a handing-off session, whose kill is still in flight');
      const pill = root.querySelector('.state-slot .statepill');
      if (pill?.getAttribute('data-state') !== 'handing-off') {
        failures.push(`state pill reads "${pill?.getAttribute('data-state') ?? 'none'}", not handing-off`);
      }
      return failures;
    },
  },
  {
    // `unreachable` gets its own `mode`, distinct from both `running` and
    // `stopped`: the resident's death is unproven, so it is not settled
    // history the way `stopped` and `handed-off` are, and Stop stays offered
    // because a stop on it is what settles the record.
    name: 'session: unreachable, still offers Stop',
    render: (r) => renderSession(r, 'tunel-unrch1', session({
      mode: 'unreachable', stateWord: 'unreachable', frames: detailFrames,
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-stop]')) failures.push('no Stop control on an unreachable session');
      if (root.querySelector('[data-pick-up]')) failures.push('a Pick-up button is on an unreachable session, whose death is unproven');
      const pill = root.querySelector('.state-slot .statepill');
      if (pill?.getAttribute('data-state') !== 'unreachable') {
        failures.push(`state pill reads "${pill?.getAttribute('data-state') ?? 'none'}", not unreachable`);
      }
      return failures;
    },
  },
  {
    // Every control the permission card offers, at phone width: two decisions
    // and one button per offer the harness made, in a row that wraps.
    name: 'session: an approval card waiting on a decision',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [...detailFrames, permissionCard] }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r1"]');
      if (!card) return ['no approval card on a session with a pending request'];
      for (const sel of ['[data-approve]', '[data-decline]', '[data-suggest="0"]']) {
        if (!card.querySelector(sel)) failures.push(`${sel}: not on the card at all`);
      }
      // The input the operator is being asked about has to be legible, not
      // merely present: a card that shows a tool name and hides the command
      // is asking someone to grant authority over something they cannot read.
      const pre = card.querySelector('pre');
      const h = pre?.getBoundingClientRect().height ?? 0;
      if (h === 0) failures.push('the card shows the tool input nowhere with any height');
      if (!(pre?.textContent ?? '').includes('cargo test')) failures.push('the card does not show the command it would run');
      return failures;
    },
  },
  {
    // Four options and a Send, each carrying a description under its label —
    // the tallest, most crowded control group in the app.
    name: 'session: an approval card asking a multi-select question',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [questionCard] }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r2"]');
      if (!card) return ['no approval card on a session with a pending question'];
      if (card.querySelectorAll('[data-option]').length !== 4) failures.push('not every option is on the card');
      if (!card.querySelector('[data-answer]')) failures.push('a multi-select question has no Send');
      // Wrapping is what keeps four options on a phone; anything past the
      // right edge is a control nobody can tap.
      const bounds = root.getBoundingClientRect();
      for (const o of Array.from(card.querySelectorAll('[data-option], [data-answer]'))) {
        const rect = (o as HTMLElement).getBoundingClientRect();
        if (rect.right > bounds.right + 0.5) {
          failures.push(`${o.getAttribute('data-option') ?? 'Send'}: ends ${Math.round(rect.right - bounds.right)}px past the right edge`);
        }
      }
      return failures;
    },
  },
  {
    // A plan is model-authored text on a screen that grants authority, so it
    // is shown as text. This measures that it is shown at all — and, since
    // this renders in a real browser, that the `<pre>` wraps rather than
    // running off the side.
    name: 'session: an approval card carrying a plan',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [planCard] }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const pre = root.querySelector('[data-approval-plan]') as HTMLElement | null;
      if (!pre) return ['the plan is nowhere on the card'];
      const bounds = root.getBoundingClientRect();
      if (pre.getBoundingClientRect().right > bounds.right + 0.5) failures.push('the plan runs off the right edge');
      if (pre.scrollWidth > pre.clientWidth + 1) failures.push('the plan scrolls sideways rather than wrapping');
      return failures;
    },
  },
  {
    // Two questions offering the same words: eight buttons and a Send, and the
    // one screen where a choice under one question must be visibly separate
    // from the same word under the other.
    name: 'session: an approval card asking two questions at once',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [twoQuestionCard] }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r4"]');
      if (!card) return ['no approval card on a session with a pending question'];
      if (card.querySelectorAll('[data-option-key]').length !== 4) {
        failures.push('not every option is on the card under its own question');
      }
      // The same word under two questions must be two controls, or the choice
      // is being made for a question nobody answered.
      const first = card.querySelector('[data-option-key="0:Yes"]') as HTMLElement | null;
      const second = card.querySelector('[data-option-key="1:Yes"]') as HTMLElement | null;
      if (!first || !second) return [...failures, 'the two Yes options are not separately addressable'];
      if (Math.abs(first.getBoundingClientRect().top - second.getBoundingClientRect().top) < 1) {
        failures.push('the two questions render on the same line, so nothing separates them');
      }
      return failures;
    },
  },
  {
    // A tool input with nothing to break a line on. Three separate places can
    // carry it off the screen — the summary line, the `<pre>` under it, and a
    // suggestion button built from the same string — and every fixture above
    // uses text short enough that none of them is exercised.
    name: 'session: an approval card carrying a long tool input',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [longInputCard] }), noop, NOW),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r5"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending request'];
      const failures = pastTheRightEdge(root, card, '.toolrow, pre, .btn, .approval-when');
      // A `<pre>` that scrolls sideways hides the tail of the command the
      // operator is being asked to authorise — the interesting end of a URL is
      // the end of it.
      for (const pre of Array.from(card.querySelectorAll('pre'))) {
        const p = pre as HTMLElement;
        if (p.scrollWidth > p.clientWidth + 1) {
          failures.push(`the tool input scrolls ${Math.round(p.scrollWidth - p.clientWidth)}px sideways rather than wrapping`);
        }
      }
      if (!(card.querySelector('pre')?.textContent ?? '').includes('tunel-cp.tar.zst')) {
        failures.push('the card does not show the whole command it would run');
      }
      return [...failures, ...labelsAreWhollyDrawn(card)];
    },
  },
  {
    // Long option labels. An option is a flex item at `flex:1 1 40%`, and a
    // flex item does not shrink below its own min-content width on its own —
    // an unbreakable label is how a control ends up a legal 44px tall with its
    // right half under the bezel, which is the one failure `assertTargets`
    // (heights and the left edge) cannot see.
    name: 'session: an approval card whose option labels run long',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [longOptionCard] }), noop, NOW),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r6"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending question'];
      const failures = pastTheRightEdge(root, card, '.toolrow, .approval-ask, .btn');
      if (card.querySelectorAll('[data-option]').length !== 4) failures.push('not every option is on the card');
      return [...failures, ...labelsAreWhollyDrawn(card)];
    },
  },
  {
    // A question with nothing to tap. The controls here are an `<input>` and a
    // Send, and every other question fixture in this file offers options — so
    // before this screen existed the gate drew neither of them on any screen
    // and went green having measured nothing about either.
    name: 'session: an approval card asking a question with no options',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [openQuestionCard] }), noop, NOW),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r7"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending question'];
      const failures = pastTheRightEdge(root, card, '.toolrow, .approval-ask, .field, .btn');
      const input = card.querySelector('[data-answer-text="0"]') as HTMLInputElement | null;
      if (!input) failures.push('a question with no options offers nothing to type an answer into');
      if (!card.querySelector('[data-answer]')) failures.push('a typed answer has no Send');
      if (input) {
        // The same size `.field input` sets for the composer, and measured
        // here rather than read off the stylesheet: a rule further down the
        // cascade can win, and the computed value is the only answer.
        const size = parseFloat(getComputedStyle(input).fontSize);
        if (size < 16) failures.push(`the answer field's text computes to ${size}px, under the 16px .field input sets`);
        // A flex child with no `min-width:0` collapses to nothing rather than
        // overflowing, which `pastTheRightEdge` cannot see at all.
        if (input.getBoundingClientRect().width < 100) {
          failures.push(`the answer field is only ${Math.round(input.getBoundingClientRect().width)}px wide`);
        }
      }
      return failures;
    },
  },
  {
    // The field that does not echo, and the one line under it. Both are drawn
    // nowhere else in this file.
    name: 'session: an approval card asking for an answer it will not echo',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [secretQuestionCard] }), noop, NOW),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r8"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending question'];
      const failures = pastTheRightEdge(root, card, '.toolrow, .approval-ask, .field, .approval-secret, .btn');
      const input = card.querySelector('[data-answer-text="0"]') as HTMLInputElement | null;
      if (!input) return [...failures, 'a secret question offers nothing to type an answer into'];
      if (input.type !== 'password') failures.push(`the answer field echoes what is typed (type=${input.type})`);
      const note = card.querySelector('[data-answer-secret]') as HTMLElement | null;
      if (!note) return [...failures, 'nothing under the field says what is and is not kept'];
      if (note.getBoundingClientRect().height === 0) {
        failures.push('the line under the field has no height, so nothing is there to read');
      }
      return failures;
    },
  },
  {
    // The longest sentence any card carries, and the one that has to be read
    // rather than skimmed: the request is still open, and only a stop settles
    // it. Measured because a block that overflows its card is a sentence
    // nobody finishes.
    name: 'session: an approval card on a session that cannot be reached',
    render: (r) => renderSession(r, 'tunel-unrch1', session({
      mode: 'unreachable', stateWord: 'unreachable', frames: [permissionCard],
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelector('[data-approve]')) failures.push('an unreachable session offers a decision that cannot reach the resident');
      const said = root.querySelector('[data-approval-closed]') as HTMLElement | null;
      if (!said) return [...failures, 'nothing says why the card cannot be answered'];
      const card = root.querySelector('[data-approval="r1"]')!.getBoundingClientRect();
      const rect = said.getBoundingClientRect();
      if (rect.height === 0) failures.push('the sentence has no height, so nothing is there to read');
      if (rect.right > card.right + 0.5) failures.push('the sentence runs past the edge of its own card');
      return failures;
    },
  },
  {
    // A resident that ends while it is waiting takes its questions with it and
    // no outcome is recorded for them, so this card stays pending forever.
    // Live controls on it would be wired to a request the control plane has
    // already forgotten.
    name: 'session: an approval card on a session that has stopped',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: [permissionCard], stoppedAt: stoppedRow.last_activity,
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelector('[data-approve]')) failures.push('a stopped session offers Allow on a card nothing can answer');
      if (root.querySelector('[data-suggest]')) failures.push('a stopped session offers a permission rule on a card nothing can answer');
      if (!root.querySelector('[data-approval-closed]')) failures.push('nothing says why the card cannot be answered');
      return failures;
    },
  },
  {
    // The back button used to be a plain in-flow child of the shell, so a
    // long enough conversation pushed the *document* past the viewport and
    // carried the button off the top of the screen with it. The session
    // screen is now a fixed column that never scrolls the document
    // (`.session-column`, app.css): a long conversation has to land in the
    // trace pane's own scroller. This scenario keeps guarding the property
    // the stickiness was for — with a conversation that outgrows a phone,
    // the way out is still on screen — under the new mechanism. Only a real
    // browser can tell: jsdom returns zero for every measurement.
    name: 'session: the way back stays on screen when the trace outgrows the viewport',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: longConversationFrames,
      draft: 'one\ntwo\nthree\nfour\nfive\nsix',
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const back = root.querySelector('[data-back]') as HTMLElement | null;
      if (!back) return ['no back button on the session screen'];
      const before = back.getBoundingClientRect();
      if (before.height < 44 || before.width < 44) {
        failures.push(`back button is ${Math.round(before.width)}x${Math.round(before.height)}, under the 44px minimum`);
      }
      // The conversation has to have genuinely outgrown the pane for this
      // scenario to mean anything — a short trace would pass everything
      // below while proving nothing.
      const tail = root.querySelector('[data-tail]') as HTMLElement | null;
      if (!tail || tail.scrollHeight <= tail.clientHeight + 1) {
        failures.push('the long conversation did not overflow the trace pane, so nothing here is proven');
      }
      // And it must have gone *into the pane*, not into the page: a document
      // taller than the viewport is one that scrolls, and the way out leaves
      // the top of the screen with it.
      if (document.documentElement.scrollHeight > window.innerHeight) {
        failures.push(
          `the conversation pushed the document to ${document.documentElement.scrollHeight}px against a ` +
          `${window.innerHeight}px viewport — the page scrolls, and the way out is carried off with it`,
        );
      }
      if (before.top < 0 || before.bottom > window.innerHeight) {
        failures.push(
          `back button sits at ${Math.round(before.top)}..${Math.round(before.bottom)}px — outside the ` +
          `viewport (0..${window.innerHeight})`,
        );
      }
      return failures;
    },
  },
  {
    // An absolute path is one token with no spaces, so there is nothing for
    // the browser to wrap it at: it runs straight off the edge and most of
    // what the line says cannot be read. Only a real browser can answer this —
    // jsdom measures every box as zero — and it is the same class as the tool
    // rows that shipped as blank strips.
    name: 'session: a long working directory in the header',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      dir: '/home/op/Programs/my_projects/tunel/notes/evidence/averylongsinglewordfoldernamewithnobreakopportunities',
      harnessModel: 'claude-opus-5',
    }), noop, NOW),
    inspect: (root) => {
      const failures: string[] = [];
      const ctx = root.querySelector('[data-session-context]') as HTMLElement | null;
      if (!ctx) return ['no folder-and-model line on the session screen'];
      const bounds = root.getBoundingClientRect();
      const r = ctx.getBoundingClientRect();
      if (r.right > bounds.right + 0.5) {
        failures.push(`the folder line ends ${Math.round(r.right - bounds.right)}px past the screen's right edge`);
      }
      // The box can fit the screen while the text spills out of the box, which
      // is the same distinction the card labels are measured on: a line the
      // reader cannot finish is the defect, not a wide element.
      if (ctx.scrollWidth > ctx.clientWidth + 1) {
        failures.push(
          `the folder line draws ${Math.round(ctx.scrollWidth - ctx.clientWidth)}px more text than its box shows`,
        );
      }
      return failures;
    },
  },
  {
    name: 'files: a directory listing inside a conversation',
    render: (r) => renderFiles(r, filesView(), filesNoop, NOW),
  },
  {
    name: 'files: a listing the server had to cap',
    render: (r) => renderFiles(r, filesView({ truncated: 400 }), filesNoop, NOW),
  },
  {
    name: 'files: a path the server refused',
    render: (r) => renderFiles(r, filesView({ error: 'that path is outside this session' }), filesNoop, NOW),
  },
  {
    name: 'files: reading a file, with the rail',
    render: (r) => renderFiles(r, filesView({
      // A file large enough to have a rail at all: the ball appears above one
      // window's worth of bytes, and this scenario is the only place the 44px
      // rule is measured on it.
      file: {
        path: 'crates/tunel-cp/src/browse.rs', total: 412_000,
        windows: [{ offset: 98_304, length: 24_576, text: READER_TEXT, first_line: 36 }],
        prefix: [], deadTop: false, deadBottom: false,
      },
    }), filesNoop, NOW),
  },
  // The preview's screens. `check:targets` renders one at a time and
  // measures only what it is told to open, so a screen absent from this list
  // is a screen where the 44px rule is enforced nowhere: the device story
  // visits some of them, and nothing else measures geometry at all.
  {
    // What a PDF reaches only when it could not be handed to the engine's own
    // viewer: one control, the way back alone in the bar, and no prose, over
    // a path long enough to need cutting. It is the only geometry measurement
    // of that control anywhere — the device story hands off successfully and
    // never draws it — so this scenario is load-bearing despite measuring in
    // Chromium.
    name: 'preview: a PDF that could not be handed off, one control',
    render: (r) => renderPreview(r, previewView({
      path: 'drafts/evidence/2026-08-21-phone-approved-deploy-on-device/report.pdf',
      kind: 'pdf',
      total: 1_887_437,
    }), previewNoop),
    inspect: previewSizeOnScreen,
  },
  {
    name: 'preview: a file too large to show',
    render: (r) => renderPreview(r, previewView({
      path: 'drafts/evidence/capture.pdf', kind: undefined, token: undefined,
      total: 40 * 1024 * 1024, refused: 'too_large',
    }), previewNoop),
  },
  {
    name: 'preview: nothing came back',
    render: (r) => renderPreview(r, previewView({
      kind: undefined, token: undefined, unanswered: true,
    }), previewNoop),
  },
  // A folder that is an app and a page: no control of their own, each row
  // tapped whole opens the app.
  {
    name: 'files: a folder that is an app, and a page row',
    render: (r) => renderFiles(r, filesView({
      path: 'Programs/yearly',
      entries: [
        { name: 'app', kind: 'dir', size: 0, modified: NOW - 7_200_000 },
        { name: 'tunel-app.toml', kind: 'file', size: 214, modified: NOW - 7_200_000 },
        { name: 'a-page-with-a-name-long-enough-to-crowd-the-row.html', kind: 'file', size: 9_120, modified: NOW - 600_000 },
      ],
    }), filesNoop, NOW),
  },
  // The app screen. The frame itself is not rendered here: its `src` would
  // reach for a network address in the middle of a geometry check, and the
  // bar above it — Back at the left, the App switch at the right — is the
  // same bar in every state.
  {
    name: 'app: starting, under the back bar, the App switch on at its right',
    render: (r) => renderAppFrame(r, appView(), appNoop, 'https://10.7.0.1:8443/'),
    inspect: (r) => switchAtTheRight(r, true),
  },
  // The switch off: the reader under the same bar, the app's shell hidden
  // rather than removed.
  {
    name: 'app: the App switch off, the page read in the reader',
    render: (r) => renderAppFrame(r, appView({
      name: 'runtime monitoring',
      source: {
        file: {
          modelId: 'tunel-2f3a', path: 'drafts/exercises/runtime_monitoring.html',
          total: READER_TEXT.length,
          windows: [{ offset: 0, length: READER_TEXT.length, text: READER_TEXT, first_line: 1 }],
          prefix: [], deadTop: false, deadBottom: false,
        },
      },
    }), appNoop, 'https://10.7.0.1:8443/'),
    inspect: (r) => switchAtTheRight(r, false),
  },
  {
    name: 'app: a source that nothing came back for, with its dismiss',
    render: (r) => renderAppFrame(r, appView({
      source: { error: 'Nothing came back from that read. Ask for it again.' },
    }), appNoop, 'https://10.7.0.1:8443/'),
    inspect: (r) => switchAtTheRight(r, false),
  },
  {
    name: 'app: refused, with the longest sentence and its dismiss',
    render: (r) => renderAppFrame(r, appView({
      name: 'yearly', refused: { reason: 'listens-beyond-loopback' },
    }), appNoop, 'https://10.7.0.1:8443/'),
  },
  {
    name: 'files: a file that is not text',
    render: (r) => renderFiles(r, filesView({
      file: {
        path: 'pwa/public/icon-512.png', total: 24_576,
        windows: [], prefix: [], deadTop: false, deadBottom: false, refused: 'not_text',
      },
    }), filesNoop, NOW),
  },

];

interface ScenarioResult { name: string; failures: string[] }

function run(): ScenarioResult[] {
  const results: ScenarioResult[] = [];
  const expected = (window as typeof window & { __TARGET_EXPECTED_SCHEME__?: 'light' | 'dark' })
    .__TARGET_EXPECTED_SCHEME__;
  if (expected === 'dark') {
    // The bundled headless shell ignores --force-dark-mode for the CSS media
    // feature. Enable the exact dark-color-scheme rule in this isolated page's
    // CSSOM rather than copying its declarations into test-only CSS.
    let activated = false;
    for (const sheet of Array.from(document.styleSheets)) {
      for (const rule of Array.from(sheet.cssRules)) {
        if (rule.type !== CSSRule.MEDIA_RULE) continue;
        const mediaRule = rule as CSSMediaRule;
        if (!mediaRule.media.mediaText.includes('prefers-color-scheme')) continue;
        mediaRule.media.mediaText = 'all';
        activated = true;
        break;
      }
      if (activated) break;
    }
    if (!activated) return [{ name: 'dark color scheme activation', failures: ['no dark color-scheme rule in stylesheet'] }];
  }
  for (const s of scenarios) {
    const wrap = document.createElement('div');
    // The iPhone viewport width the 44px rule is measured against —
    // independent of whatever window size headless Chromium happens to
    // launch with, since px-based CSS wrapping depends on the containing
    // block, not the viewport.
    wrap.style.width = '390px';
    wrap.style.boxSizing = 'border-box';
    // A transform makes this wrapper the containing block for `position:fixed`
    // descendants — CSS's own rule, not a trick. The session screen is a fixed
    // column sized against the viewport (`.session-column`, app.css); without
    // this it escapes the 390px box, lays out at headless Chromium's own
    // window width, and every measurement below is of a screen no phone
    // shows. On a phone the viewport *is* the 390px box, so containing it
    // here is what makes the geometry match.
    wrap.style.transform = 'translateZ(0)';
    document.body.appendChild(wrap);
    // Per scenario, because a throw anywhere in here otherwise takes the whole
    // page's results with it and the runner can only report that something,
    // somewhere, went wrong.
    try {
      s.render(wrap);
      results.push({ name: s.name, failures: [...assertTargets(wrap, true), ...(s.inspect?.(wrap) ?? [])] });
    } catch (err) {
      results.push({ name: s.name, failures: [`threw: ${(err as Error).message}`] });
    }
    wrap.remove();
  }
  return results;
}

(window as unknown as { __TARGET_CHECK__: () => ScenarioResult[] }).__TARGET_CHECK__ = run;
