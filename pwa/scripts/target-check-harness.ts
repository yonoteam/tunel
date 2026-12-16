// Bundle as an IIFE into an isolated HTML page through check-targets.mjs.
// Measure real views and styles at phone width in headless Chromium:
// jsdom returns zero geometry and cannot validate the 44px layout rule.
import { renderSettings, type DevicesView, type SettingsHandlers } from '../src/views/settings.js';
import { renderPairing, type PairingDeps } from '../src/views/pairing.js';
import { renderForgetConfirmation } from '../src/views/list.js';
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
import { type SessionState } from '../src/views/session.js';
import { attachViewportLock, lockScreen } from '../src/views/viewport-lock.js';
import { renderSessionFixture as renderSession } from '../test/helpers/session-fixture.js';
import { paintHistoryStatus } from '../src/views/history-window.js';
import { GRANT_PHASE_PREVIEW } from '../src/model/trace-words.js';
import { renderFiles, type FilesHandlers, type FilesView } from '../src/views/files.js';
import { renderPreview, type PreviewHandlers, type PreviewView } from '../src/views/preview.js';
import { renderAppFrame, type AppFrameHandlers } from '../src/views/app-frame.js';
import {
  clearEditor, renderEditorScreen, type EditorModule, type EditorScreenHandlers, type EditorScreenView,
} from '../src/views/editor-screen.js';
import { mountEditor, langFor } from '../src/editor/editor.js';
import type { EditorDoc } from '../src/model/types.js';

const editorModule: EditorModule = { mountEditor, langFor };
import type { AppScreenState } from '../src/model/types.js';
import { renderFoundConversation, type FoundConversationState } from '../src/views/found-conversation.js';
import { assertTargets, stateWord } from '../src/views/parts.js';
import type { DeployEnrollView } from '../src/views/deploy-enroll.js';
import type { ModelRow, Handlers, BrowseView, ListView } from '../src/views/types.js';
import type { ActivityRow, NativeCapabilities } from '../src/model/types.js';
import type { Frame } from '../src/wire.js';

const NOW = 1_700_000_000_000;

const noop: Handlers = {
  onOpenModel: () => {}, onBack: () => {}, onSend: () => {}, onStop: () => {},
  onSetNotify: () => {},
  onOpenBrowser: () => {}, onBrowse: () => {}, onLaunch: () => {}, onCloseBrowser: () => {},
  onOpenSettings: () => {}, 
  // Provide optional Files support so `renderSession` draws its button
  // and the gate measures it. Missing handlers silently exclude controls
  // from the 44px check.
  onOpenFiles: () => {},
  // Provide every optional handler that enables a session control. Missing
  // context or model-picker handlers suppress those targets while the gate
  // still passes. Add new optional control handlers here as they are added
  // to `renderSession`.
  onCompact: () => {},
  onOpenContext: () => {},
  onCloseCompact: () => {},
  onOpenModelPicker: () => {},
  onCloseModelPicker: () => {},
  onSetHarnessModel: () => {},
  onOpenSpawnedPane: () => {}, onShowConversationPane: () => {},
  onOpenSpawnedChild: () => {}, onCancelNative: () => {}, onAskParentRelay: () => {},
  // Enable the found-row opener so its target is measured, along with
  // the found screen's earlier/latest controls.
  onOpenFoundProcess: () => {},
  // Enable file opening and Back, including reply path links, for the 44px check.
  onOpenFile: () => {}, onFileBack: () => {},
  // Enable the Ollama choice and each launch row's model wheel.
  onAskLaunchModels: () => {},
  onResume: () => true,
  onToggleEdit: () => {}, onConfirmForget: () => {}, onForget: () => {}, onApproval: () => {},
  onBulkEdit: () => {}, onBulkToggle: () => {}, onBulkSelectAll: () => {},
  onBulkConfirm: () => {}, onBulkCancel: () => {}, onBulkExit: () => {}, onBulkSend: () => {},
  onDraftChanged: () => {}, onDeployApprove: () => {}, onDeployEnroll: () => {},
  onRootApprove: () => {}, onRootDecline: () => {}, onRootResultDismissed: () => {},
  // Wire Send again and Done as in the app, even though both render
  // without these handlers.
  onDeployResend: () => {}, onDeployKeyDone: () => {},
};

/** Enable revoke controls in Settings. Without the optional handler,
 * `renderSettings` omits the slider and the gate passes without measuring
 * its knob, whose 44px diameter is exactly the minimum. */
const settingsNoop: SettingsHandlers = {
  ...noop, onRevoke: () => {}, onSetDisplayPref: () => {}, onCheckLimits: () => {}, onRenameDevice: () => {},
};

/** Cover this device, a revocable peer and a desk-only peer. Include a
 * revocable row so the gate has a revoke target to measure. The current
 * device has no revoke control, and the desk-only row cannot be revoked here. */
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

/** Supply the explorer-specific handlers required by `renderFiles`.
 * A generic session stub would omit explorer and reader controls. */
const filesNoop: FilesHandlers = {
  onListDir: () => {}, onOpenFile: () => {}, onFileBack: () => {}, onJumpTo: () => {},
  onReadWindow: () => {}, onReaderIdle: () => {},
  onOpenPath: () => {}, onCloseFiles: () => {},
};

/** Supply preview-specific handlers rather than `FilesHandlers`, so its
 * controls are rendered and measured. */
const previewNoop: PreviewHandlers = {
  onFileBack: () => {}, onPdfFailed: () => {},
};

/** Check the path line stays inside the screen under a long path: it shows
 * the `~/` and a path, and no size. Ellipsis clips overflow without
 * widening the line, so the box is checked against the screen's edge. */
function previewPathOnScreen(root: HTMLElement): string[] {
  const failures: string[] = [];
  if (root.querySelector('[data-preview-size]')) failures.push('the path line carries a size');
  const shown = root.querySelector('[data-preview-path]') as HTMLInputElement | null;
  if (!shown || shown.value === '') failures.push('the path line shows no path');
  const field = shown?.closest('.field') ?? null;
  const bounds = root.getBoundingClientRect();
  if (field && field.getBoundingClientRect().right > bounds.right + 0.5) {
    failures.push('the path line runs past the right edge');
  }
  return failures;
}

/** Check bar placement in both app and source modes. A 44px switch can
 * pass target-size checks while wrapping below the title, moving beside
 * Back, or remaining in a hidden column. */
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
  modelId: 'tunel-2f3a', from: { kind: 'listing', folder: 'drafts/design/state-of-play' },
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

const appView = (over: Partial<AppScreenState> = {}): AppScreenState => ({
  modelId: 'tunel-2f3a', path: 'drafts/exercises/runtime_monitoring.html', screen: 'ab'.repeat(16),
  openNonce: 'n1', generation: 0, from: { kind: 'listing', folder: 'drafts/exercises' }, ...over,
});

/** The app stub supplies `AppFrameHandlers` for Back, source toggling and
 * reader requests.
 * Omitting these app-specific handlers would leave controls unmeasured. */
const editorNoop: EditorScreenHandlers = {
  onFileBack: () => {}, onEditorSwitch: () => {}, onEditorDirty: () => {}, onEditorPath: () => {},
  onOpenFile: () => {}, onEditorRetry: () => {}, onEditorConflict: () => {}, onPdfFailed: () => {},
};

const appNoop: AppFrameHandlers = {
  onJumpTo: () => {}, onReadWindow: () => {}, onReaderIdle: () => {},
  ...editorNoop,
};

const EDITOR_TEXT = `# Weekly review tool

Rough skeleton. Build on this, do not rewrite it. The grouping is in \`src/main.rs\`.

## Open questions

1. Where does the paragraph live: a file, or the page?
2. Should it read the trace store directly?
`;

/** A file in the editor, loaded whole, with the real editor module. */
const editorDoc = (over: Partial<EditorDoc> = {}): EditorDoc => ({
  modelId: 'tunel-2f3a', path: 'notes/ideas.md', from: { kind: 'listing', folder: 'notes' },
  total: EDITOR_TEXT.length, loaded: EDITOR_TEXT, bytes: EDITOR_TEXT.length, complete: true,
  baseSha256: 'a'.repeat(64), ...over,
});
const editorScreenView = (over: Partial<EditorScreenView> = {}): EditorScreenView => ({
  modelId: 'tunel-2f3a', path: 'notes/ideas.md', resident: 'weekly', back: 'Files',
  doc: editorDoc(), rendered: false, switchable: true, module: editorModule, ...over,
});
const conflictOf = (over: Partial<NonNullable<EditorDoc['conflict']>> = {}): NonNullable<EditorDoc['conflict']> => ({
  diskSha256: 'b'.repeat(64), base: 'a'.repeat(64), leaveTo: { kind: 'back' },
  save: { text: `${EDITOR_TEXT}3. A third question.\n`, textSha256: 'c'.repeat(64), uploadId: 'd'.repeat(32), parts: [''] },
  ...over,
});

function rightOfBar(root: HTMLElement, want: 'switch' | 'both' | 'none'): string[] {
  const label = (root.querySelector('[data-file-switch]')?.closest('label') ?? null) as HTMLElement | null;
  const undo = root.querySelector('[data-file-undo]') as HTMLElement | null;
  const shown = (e: HTMLElement | null) => e !== null && e.getBoundingClientRect().height > 0;
  const have = shown(label) ? (shown(undo) ? 'both' : 'switch') : shown(undo) ? 'undo' : 'none';
  const failures = have === want ? [] : [`the bar's right end shows ${have}, want ${want}`];
  const bar = root.querySelector('[data-session-top]') as HTMLElement;
  const at = want === 'none' ? null : label;
  if (want === 'both' && label && undo && undo.getBoundingClientRect().right > label.getBoundingClientRect().left) {
    failures.push('Undo must fit to the left of App');
  }
  if (at && bar) {
    const b = bar.getBoundingClientRect();
    const r = at.getBoundingClientRect();
    if (b.right - r.right > 24) failures.push(`it ends ${Math.round(b.right - r.right)}px short of the bar's right edge`);
    if (r.top < b.top - 0.5 || r.bottom > b.bottom + 0.5) failures.push('it is not on the bar\'s own line');
  }
  return failures;
}

function micCentred(root: HTMLElement): string[] {
  const bar = root.querySelector('[data-edit-bar]') as HTMLElement | null;
  if (!bar) return ['no bottom bar'];
  const controls = bar.querySelectorAll('button, input, [role="button"]');
  const mic = bar.querySelector('[data-dictate]') as HTMLElement | null;
  if (controls.length !== 1 || !mic) return [`the bottom bar holds ${controls.length} controls`];
  const b = bar.getBoundingClientRect();
  const m = mic.getBoundingClientRect();
  const failures: string[] = [];
  if (Math.abs((m.left + m.right) / 2 - (b.left + b.right) / 2) > 1) failures.push('the microphone is not centred');
  if (Math.round(m.height) !== 52) failures.push(`the microphone is ${Math.round(m.height)}px, not 52px`);
  if (Math.round(b.height) !== 52 + 20 + 1) failures.push(`the bar is ${Math.round(b.height)}px high, not 73px`);
  return failures;
}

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

// Use the shortest tool summary so wrapping cannot conceal a missing
// minimum height. The longer command fixture wraps to two lines and
// passes 44px even without a summary height rule or target-selector entry.
const shortToolFrame: Frame = {
  v: 1, channel: 'trace/tunel-2f3a', seq: 1, ts: NOW, type: 'trace', content_type: 'application/json',
  body: { type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Ls', input: null }] } },
};

// Fill the conversation pane and use a six-line draft to reproduce
// layout pressure that could move Back off screen. The fixed session
// column must keep overflow inside the trace rather than the document.
const longConversationFrames: Frame[] = Array.from({ length: 40 }, (_, i) => ({
  v: 1, channel: 'trace/tunel-2f3a', seq: i + 1, ts: NOW - (40 - i) * 60_000, type: 'trace', content_type: 'application/json',
  body: {
    type: i % 2 === 0 ? 'user' : 'assistant',
    ...(i % 2 === 0 ? { tunel_origin: 'operator' } : {}),
    message: { content: [{ type: 'text', text: `message number ${i + 1} in a long back-and-forth conversation` }] },
  },
}));

/** The helper supplies trace records for measuring approval controls at
 * phone width, including decisions, harness suggestions and wrapping answer options. */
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
    consequence: 'The resident unit will stop and restart with this exact path writable. Interrupted work must be reevaluated.',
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
      // Both harnesses can offer options plus free text. Include its field
      // and Send control so phone-width measurements cover them too.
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

/** Repeat labels across two questions so choices require both question
 * position and label identity. Measure four option buttons and Send at
 * phone width with the questions kept visually separate. */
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

/** The unbroken tokens expose summary, input and suggestion-button
 * overflow. Short commands cannot exercise these failures. Long URLs,
 * paths and base64 values can push the summary or input past the screen
 * and make a suggestion button wider than its wrapping row. */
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
  // Suggestions use rule text as labels, so long rules stress button width.
  suggestions: [{ type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: `curl -sSL https://artifacts.internal.invalid/builds/${LONG_TOKEN}:*` }] }],
});

/** Cover phrases, paths and artifact ids: spaces and slashes offer natural
 * break points, while an id needs explicit wrapping. Option buttons are
 * flex items at `flex:1 1 40%`, whose default min-content size can exceed
 * the screen even while they pass the 44px height check. */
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

/** Cover Codex `requestUserInput` without options so the text field and
 * Send are measured rather than omitted by choice-only fixtures. A long
 * question also tests whether its width pushes the field outside the card. */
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

/** The card supplies a platform-styled password field for measurement against 44px
 * and verification that its explanatory line has readable height in a real browser. */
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
/** Draw the live landing from plain resident rows: one workspace per folder. */
function renderLanding(
  r: HTMLElement, models: readonly ModelRow[], connState: string, h: Handlers,
  notice?: string, _buildId?: string, now: number = NOW,
  list?: ListView, deploy?: DeployOverlayView, rootCommand?: RootOverlayView,
): void {
  const rows = models.map((m) => {
    const folder = (m.dir ?? m.id).split('/').filter(Boolean).at(-1)!;
    return { ...activityRow(m.id, folder, folder, m.state), ...m, name: folder, workspace_label: folder } as ActivityRow;
  });
  renderWorkspaces(r, rows, h, { connState, notice, now, list, deploy, root: rootCommand });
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
    // Harness-generated input is folded as context. Measure that disclosure.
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
// Exercise landing Edit with both a removable finished subtree and
// a stopped root blocked by a live native descendant.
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
// A relatively long coordinator name wrapped onto new lines when a selection
// checkbox was added. Reproduce that layout with mixed sub-agents and
// same-folder residents so the gate checks that names fit beside checkboxes.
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
// Include Codex beside Claude in existing list, confirmation and
// lifecycle scenarios rather than a separate scenario, so the Codex badge
// is measured wherever those rows appear.
const stoppedRow: ModelRow = {
  id: 'dotfiles-b70a', state: 'stopped', last_activity: NOW - 7_200_000,
  dir: '/home/op/dotfiles', created_at: NOW - 9_000_000,
  harness: 'codex',
};
// State pills distinguish lifecycle states that share action controls.
// Starting and running offer Stop, as do handing-off and unreachable.
// Handed-off and stopped offer Pick up but describe different states.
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

// Stress card width with an unbroken SHA-256 and a multiline claimed
// summary. Include several targets so layout is measured beyond a
// single-row target list.
const deployCard: DeployCardView = {
  request_id: 'req-9f2a1c3e',
  bundle_sha256: 'a1b2c3d4e5f60718293a4b5c6d7e8f90112233445566778899aabbccddeeff',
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

/** Dispatch a synthetic slider gesture in Chromium, which provides
 * `PointerEvent` and pointer capture. Synthetic ids lack real platform
 * pointers, so capture throws and the slider uses its document fallback
 * just as in jsdom. Real pointer capture is tested by the device layer. */
function armDeploySlider(root: HTMLElement, selector = '[data-deploy-slide]'): void {
  const track = root.querySelector(selector) as HTMLElement | null;
  const knob = track?.querySelector('[data-slider-knob]') as HTMLElement | null;
  if (!track || !knob) throw new Error('no deploy slider on this screen');
  const trackRect = track.getBoundingClientRect();
  const knobRect = knob.getBoundingClientRect();
  const startX = knobRect.left + knobRect.width / 2;
  const endX = trackRect.right; // Pass `SLIDE_THRESHOLD`.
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
// Cover an occupied folder: the launch form for another resident in that
// workspace is drawn and no warning is.
const occupiedView: BrowseView = {
  path: '/home/op/Programs/my_projects/tunel', parent: '/home/op/Programs/my_projects',
  root: '/home/op', entries, here_sessions: 1, occupied_workspace: true,
  resident_names: ['Existing'], occupant: 'tunel-2f3a',
};
const noRootView: BrowseView = { path: '/home/op', parent: null, entries };

/** Start with an idle running session so scenarios specify only the
 * state they exercise. A stopped-mode scenario must also set `stateWord`:
 * its default remains running and controls follow lifecycle state. */
const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], stop: null, resume: null, chat: null, ...over,
});

/** The line count measures text line boxes rather than element height.
 * A neighbouring 44px control can make a row tall without wrapping the name. */
function textLines(node: Element | null): number {
  if (!node) return 0;
  const range = document.createRange();
  range.selectNodeContents(node);
  const tops = new Set(Array.from(range.getClientRects())
    .filter((r) => r.width > 0 && r.height > 0).map((r) => Math.round(r.top)));
  range.detach();
  return tops.size;
}

/** The current resident's name sometimes wrapped vertically, with grey metadata
 * on a separate line and the final word of waiting for you alone on a line.
 * Check the name's line count and text centre against the metadata. Keep
 * the name on one line and each metadata part unbroken. In Edit, metadata
 * belongs below the name rather than beside it. */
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
    // Measure the name text, not its 44px target box. The adjacent metadata
    // can span two lines.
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
/** The check allows long single-word names to wrap within their own box, without
 * overlapping metadata or overflowing the phone. Keep metadata within
 * its own box in both ordinary and edit layouts. */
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
// A reason this build has no sentence for keeps the row's meta line as the
// disclosure's message; one card holds it beside an ordinary row, another
// holds it alone.
const oddReasonRows = [
  activityRow('odd-1', 'Reporter', 'my_projects', 'stopped', {
    reason: 'a reason a later server sends that this build has no sentence for', capabilities: { coordinator: true },
  }),
  activityRow('fine-2', 'SMT', 'my_projects', 'running'),
  activityRow('odd-3', 'Solo', 'solo', 'stopped', { reason: 'another reason this build does not know' }),
];

/** A tap at the centre and near the top and bottom edges of each element
 * lands on the element itself, not on a disclosure's enlarged target drawn
 * over it. A point off screen counts as a failure, so the check cannot pass
 * by measuring nothing. */
function notCoveredByDisclosure(root: HTMLElement, selectors: readonly string[]): string[] {
  const failures: string[] = [];
  for (const selector of selectors) {
    const target = root.querySelector<HTMLElement>(selector);
    if (!target) { failures.push(`${selector} is not drawn`); continue; }
    const r = target.getBoundingClientRect();
    for (const y of [r.top + 2, r.top + r.height / 2, r.bottom - 2]) {
      const hit = document.elementFromPoint(r.left + r.width / 2, y);
      if (!hit) failures.push(`${selector} at y=${Math.round(y)} is off screen`);
      else if (!target.contains(hit) && hit.closest('details.unfold')) failures.push(`a tap on ${selector} at y=${Math.round(y)} lands on a disclosure`);
    }
  }
  return failures;
}

/** A tap on the disclosure's triangle reaches the disclosure, not the card
 * behind it. */
function disclosureTakesItsTap(root: HTMLElement, ids: readonly string[]): string[] {
  const failures: string[] = [];
  for (const id of ids) {
    const summary = root.querySelector<HTMLElement>(`[data-resident-reason="${id}"] summary`);
    const tri = summary?.querySelector('.tri');
    if (!summary || !tri) { failures.push(`${id} draws no disclosure`); continue; }
    const r = tri.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    if (!hit) failures.push(`${id}'s triangle is off screen`);
    else if (!summary.contains(hit)) failures.push(`a tap on ${id}'s triangle lands on ${hit.tagName.toLowerCase()}.${hit.getAttribute('class') ?? ''}`);
  }
  return failures;
}

/** The triangle sits beside the words it opens: the gap from its right edge
 * to the first word is the row's own small gap, not the width of the row. */
function triangleBesideWords(root: HTMLElement, ids: readonly string[]): string[] {
  const failures: string[] = [];
  for (const id of ids) {
    const tri = root.querySelector(`[data-resident-reason="${id}"] summary .tri`);
    const first = root.querySelector(`[data-resident-reason="${id}"] summary .meta-part`);
    if (!tri || !first) { failures.push(`${id} draws no triangle or words`); continue; }
    const range = document.createRange();
    range.selectNodeContents(first);
    const words = range.getClientRects()[0];
    const gap = words ? words.left - tri.getBoundingClientRect().right : Infinity;
    if (!(gap >= 0 && gap <= 12)) failures.push(`${id}'s triangle is ${Math.round(gap)}px from its words`);
  }
  return failures;
}

const petunioEditing = enterBulkSelection({
  active: false, selected: new Set(), confirming: false, outcomes: new Map(),
}, { kind: 'all' });

function rowsOf(nodes: Iterable<Element>): number {
  return new Set(Array.from(nodes)
    .filter((n) => getComputedStyle(n).display !== 'none' && n.getBoundingClientRect().width > 0)
    .map((n) => Math.round(n.getBoundingClientRect().top))).size;
}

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

/** The check measures the transparent native input as the 44px target while allowing
 * the visible mark to be at most 24px. */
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
  /** Add browser-layout checks beyond target sizing, returning a description
   * for each failure as `assertTargets` does. */
  inspect?: (root: HTMLElement) => string[];
}

/** Check the computed cascade places focus on the rounded field and
 * clears the bare input's one-line outline. jsdom cannot measure that
 * layout and cascade result. */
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

/** Check the right edge as well as target height. An extra trailing
 * control can overflow the phone while retaining a legal 44px target. */
function rowsFitTheWidth(root: HTMLElement): string[] {
  const bounds = root.getBoundingClientRect();
  const failures: string[] = [];
  for (const c of Array.from(root.querySelectorAll('.workspace-resident button'))) {
    const r = (c as HTMLElement).getBoundingClientRect();
    if (r.right > bounds.right + 0.5) {
      const name = c.getAttribute('class') ?? c.tagName;
      failures.push(`${name}: ends ${Math.round(r.right - bounds.right)}px past the screen's right edge`);
    }
  }
  return failures;
}

/** Compare card and content bounds with the screen. Using the card as
 * the bound would miss content fitting an already oversized card. */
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

/** Check label content, not only button bounds. A `min-width:0` button
 * can fit on screen while its label overflows and remains unreadable.
 * Compare scroll size with client size to detect that case. */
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

/** The pairing stub leaves promises pending so the first screen remains available
 * for layout measurement. */
const pairingAtRest: PairingDeps = {
  fetchServerKey: () => new Promise(() => {}),
  pairByCode: () => new Promise(() => {}),
  pairByPaste: () => new Promise(() => {}),
  onPaired: async () => {},
  newCode: () => '482913',
  // Select the Home Screen code-pairing route explicitly in this
  // non-standalone headless page.
  standalone: () => true,
};

/** Compare boxes with their column's content width to enforce the
 * operator's full-width rule. Merely fitting on screen would allow
 * a panel narrower than its button. */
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

function deployKeyBoxes(root: HTMLElement) {
  const q = (sel: string) => root.querySelector(sel) as HTMLElement | null;
  return {
    group: q('[data-settings-group="deploy-key"]'),
    toggle: q('[data-deploy-enroll-toggle]'),
    panel: q('[data-deploy-enroll-panel]'),
  };
}

/** Enforce full-column pairing boxes within side margins. The computer
 * text's separate scenario also requires at least three lines. */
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
  { name: 'list: populated', render: (r) => renderLanding(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW) },
  // This gate measures only listed screens. Include Settings explicitly
  // to cover controls absent from the list screen.
  {
    name: 'settings: at rest',
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
    }, noop),
  },
  {
    // Measure the revoke knob rather than relying on its wider track to
    // pass 44px. Include long device names and fingerprint text to exercise
    // Settings width as well.
    name: 'settings: the devices list',
    render: (r) => renderSettings(r, {
      display: { formatMessages: true, thinkingAnimation: true },
      buildId: 'tunel-shell-675d3c69fd10', server: '10.7.0.1:8443',
      deployEnroll: { hasKey: true, busy: false, progress: null, error: null, fingerprint: null },
      devices: devicesView,
    }, settingsNoop),
    // Require the revoke knob to exist. A generic target scan passes when
    // no controls render, which would conceal a removed slider.
    inspect: (root) => {
      const failures: string[] = [];
      const knob = root.querySelector('[data-revoke="bb"] [data-slider-knob]') as HTMLElement | null;
      if (!knob) return ['the revoke slider drew no knob, so nothing here was measured'];
      const r = knob.getBoundingClientRect();
      if (r.height < 44 || r.width < 44) failures.push(`revoke knob is ${Math.round(r.width)}x${Math.round(r.height)}`);
      const rename = root.querySelector('[data-device="aa"] [data-rename]') as HTMLElement | null;
      if (!rename) failures.push('the device in hand drew no Rename');
      if (root.querySelectorAll('[data-rename]').length !== 1) failures.push('Rename is on more than one row');
      // Author display rules can defeat `[hidden]`. Keep the editor closed
      // until Rename is tapped.
      const editor = root.querySelector('[data-rename-editor]') as HTMLElement | null;
      if (editor && editor.getBoundingClientRect().height > 0) failures.push('the rename field is open before Rename is tapped');
      // Every screen-wide slider sits the shared slider edge in from both
      // screen edges (the Send slider's), past the group's own padding.
      const slider = root.querySelector('[data-revoke="bb"]') as HTMLElement | null;
      const edge = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--slider-edge'));
      if (slider && Number.isFinite(edge)) {
        const s = slider.getBoundingClientRect();
        // Measure against the scrolling body's client box: desktop Chromium
        // draws a classic scrollbar inside it, a phone an overlay one.
        const body = slider.closest('.screen-body') as HTMLElement;
        const left = body.getBoundingClientRect().left + body.clientLeft;
        const right = left + body.clientWidth;
        for (const [side, gap] of [['left', s.left - left], ['right', right - s.right]] as const) {
          if (Math.abs(gap - edge) > 0.5) failures.push(`the revoke slider is ${gap.toFixed(1)}px from the ${side} edge, not ${edge}px`);
        }
      } else failures.push('the revoke slider or the slider edge is missing');
      if ((root.textContent ?? '').includes('tunneld revoke')) failures.push('the desk note is drawn');
      return [...failures, ...pastTheRightEdge(root, root.querySelector('[data-settings-devices]') as HTMLElement, '*')];
    },
  },
  {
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
      // A too-long name puts the ? beside the field, so the field and its
      // ring share the column's width.
      if (!editor.querySelector('.help-slot:not([hidden]) [data-help]')) failures.push('no ? beside the too-long name');
      failures.push(...fullColumnWidth(root.querySelector('[data-device="aa"] [data-device-tail]'),
        [['the name field and its ?', editor.querySelector('.help-row')]]));
      return [...failures, ...pastTheRightEdge(root, editor, '.field, .btn, .help-btn, [data-rename-error]'), ...labelsAreWhollyDrawn(editor)];
    },
  },
  // Cover each weekly-limit button state and require the button to exist,
  // so removing it cannot pass with no target measured.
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
    ['refused', { state: 'refused', sentence: 'Check limits was refused. It was signed too long ago. Send it again.' }],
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
      // While a check runs, Check again is taken away and the line keeps its
      // 44px height so the panel below does not move.
      const line = root.querySelector('[data-limits-line]') as HTMLElement | null;
      const lineHeight = line?.getBoundingClientRect().height ?? 0;
      const failures = lineHeight >= 44 ? [] : [`the limits line is ${Math.round(lineHeight)}px tall`];
      if (b.hidden) return failures;
      const rect = b.getBoundingClientRect();
      return rect.height >= 44 ? failures : [...failures, `Check again is ${Math.round(rect.width)}x${Math.round(rect.height)}`];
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
  {
    name: 'list: with the way into settings',
    render: (r) => renderLanding(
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
    // Distinguish selected-root count from total removed records. Reporter
    // with three sub-agents plus archivist means two residents and five
    // records. Confirmation must ask only about the two selected residents,
    // with Cancel and one commit control.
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
      if (prose.length !== 0) failures.push(`the confirmation reads ${JSON.stringify(prose)}; the red button alone says what happens`);
      if (!confirmation?.querySelector('[data-bulk-cancel]')) failures.push('confirmation has no Cancel control');
      if (confirmation?.querySelector('[data-bulk-confirm-send]')?.textContent !== 'Remove 2 residents') failures.push('confirmation has no single commit control naming the count');
      return [...failures, ...pastTheRightEdge(root, root, 'button')];
    },
  },
  {
    name: 'Spawned pane: mixed independent/native selection and disabled descendant',
    render: (r) => renderSession(r, 'owner-1', session({
      pane: 'spawned', spawnedPaneAvailable: true,
      spawnedPane: { children: spawnedRows.slice(0, 3), unidentified: false },
      allModels: spawnedRows, bulkRemoval: spawnedSelection, bulkConnected: true,
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelectorAll('[data-bulk-select]:checked').length !== 2) failures.push('independent and native leaves were not selected together');
      if (!root.querySelector('[data-bulk-select="spawned-independent"]')) failures.push('independent leaf control is absent');
      if (!root.querySelector('[data-bulk-select="spawned-native"]')) failures.push('native leaf control is absent');
      if (!(root.querySelector('[data-bulk-select="spawned-parent"]') as HTMLInputElement | null)?.disabled) failures.push('parent with descendant is not disabled');
      // Each spawned row leads with a small status dot: green for active,
      // red for inactive, and neutral when status is unknown.
      // Keep Active, Inactive and Status unknown accessible without displaying
      // those words beside the dots.
      const rows = Array.from(root.querySelectorAll('[data-spawned-child]'));
      if (rows.some((row) => !row.firstElementChild?.hasAttribute('data-status-dot'))) failures.push('a Spawned row does not lead with its status dot');
      if (/\b(Active|Inactive|Status unknown)\b/.test(Array.from(root.querySelectorAll('[data-spawned-child] *:not(.vh)'))
        .filter((node) => node.children.length === 0).map((node) => node.textContent).join(' '))) failures.push('a status word is visible beside a dot');
      return [...failures, ...pastTheRightEdge(root, root, 'button'), ...pastTheRightEdge(root, root, 'input')];
    },
  },
  {
    // All stopped residents must be removable when their descendants permit it.
    // Stopped roots select their removable subtree without listing it on the
    // landing. Show descendant count in root metadata and a visible reason
    // when live descendants block removal. Inspect children in the Spawned pane.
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
      if (!root.querySelector('[data-resident-meta="tree-root"]')?.textContent?.endsWith(' · Removes 3 sub-agents too')) failures.push('the root does not say how many sub-agents go with it');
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
    name: 'workspaces: a row with an unknown reason keeps its name and disclosure inside the screen',
    render: (r) => renderWorkspaces(r, groupWorkspaces(oddReasonRows), noop, { connState: 'live', allModels: oddReasonRows }),
    inspect: (root) => [
      ...notCoveredByDisclosure(root, ['[data-resident-open="odd-1"]', '[data-resident-open="odd-3"]', '[data-resident-open="fine-2"]']),
      ...disclosureTakesItsTap(root, ['odd-1', 'odd-3']),
      ...triangleBesideWords(root, ['odd-1', 'odd-3']),
      ...pastTheRightEdge(root, root, '[data-resident-reason], [data-resident-open]'),
    ],
  },
  {
    name: 'workspaces: in Edit, a row with an unknown reason leaves its name and box to their own taps',
    render: (r) => renderWorkspaces(r, groupWorkspaces(oddReasonRows), noop, {
      connState: 'live', allModels: oddReasonRows, bulkRemoval: petunioEditing,
    }),
    inspect: (root) => [
      ...notCoveredByDisclosure(root, [
        '[data-resident-open="odd-1"]', '[data-bulk-select="odd-1"]',
        '[data-resident-open="odd-3"]', '[data-bulk-select="odd-3"]',
      ]),
      ...disclosureTakesItsTap(root, ['odd-1', 'odd-3']),
      ...triangleBesideWords(root, ['odd-1', 'odd-3']),
      ...pastTheRightEdge(root, root, '[data-resident-reason], [data-resident-open]'),
    ],
  },
  {
    // Reproduce the operator's name and toolbar wrapping complaints.
    // Measure reporter's text separately from its row and count distinct
    // button tops to detect a stacked toolbar.
    name: 'workspaces: landing Edit keeps "reporter" on one line and the toolbar on one row',
    render: (r) => renderWorkspaces(r, groupWorkspaces(reporterRows), noop, {
      connState: 'live', allModels: reporterRows, bulkRemoval: reporterSelection,
    }),
    inspect: (root) => {
      const failures: string[] = [];
      const name = root.querySelector('[data-resident-open="reporter-1a2b"]');
      const meta = root.querySelector('[data-resident-meta="reporter-1a2b"]')?.textContent ?? '';
      if (!meta.startsWith('Claude · Coordinator · Stopped')) failures.push(`reporter's meta reads "${meta}"`);
      const lines = textLines(name);
      if (lines !== 1) failures.push(`"reporter" takes ${lines} lines`);
      const toolbarRows = rowsOf(root.querySelectorAll('[data-home-bulk] .bulk-removal-toolbar button'));
      if (toolbarRows !== 1) failures.push(`the toolbar's buttons take ${toolbarRows} rows`);
      // Require both toolbar actions: one remaining button would also
      // appear to fit on one row.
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
      if (!text.startsWith('1 not removed. ')) failures.push('mixed result does not count the refusal');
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
  { name: 'list: empty', render: (r) => renderLanding(r, [], 'live', noop, undefined, undefined, NOW) },
  { name: 'list: link-lost', render: (r) => renderLanding(r, [runningRow], 'kill switch may be down', noop, undefined, undefined, NOW) },
  {
    name: 'list: bells on and off, beside the blocked-alert line',
    render: (r) => renderLanding(r, [runningRow, stoppedRow], 'live', noop, undefined, undefined, NOW,
      // Include the blocked-alert line because it shares the rows' gutter.
      { editing: false, confirming: null, notify: new Set([runningRow.id]), canReceiveAlerts: false }),
    inspect: rowsFitTheWidth,
  },
  {
    // Measure both confirmation buttons with refusal text. Their sizing
    // matters because removal cannot be undone after confirmation.
    name: 'list: confirming a removal, refused',
    render: (r) => {
      r.replaceChildren(renderForgetConfirmation(stoppedRow, noop,
        { modelId: stoppedRow.id, state: 'acknowledged', result: 'running' }));
    },
  },
  {
    name: 'list: a resident in each of the six states',
    render: (r) => renderLanding(
      r,
      [startingRow, runningRow, handingOffRow, handedOffRow, stoppedRow, unreachableRow],
      'live', noop, undefined, undefined, NOW,
    ),
    inspect: (root) => {
      const failures: string[] = [];
      for (const row of [startingRow, runningRow, handingOffRow, handedOffRow, stoppedRow, unreachableRow]) {
        const meta = root.querySelector(`[data-resident-meta="${row.id}"]`);
        if (!meta) { failures.push(`${row.id}: no resident entry with a meta line`); continue; }
        if (!(meta.textContent ?? '').includes(stateWord(row.state))) {
          failures.push(`${row.id}: the meta line does not carry the "${row.state}" state word`);
        }
      }
      return failures;
    },
  },
  {
    // Arm the slider, then type a PIN so the knob, enabled field and
    // enabled submit are measured during approval as well as at rest.
    // The knob opts into target checks through `[data-tap]` in slider.ts.
    name: 'list: deploy card, armed for a PIN',
    render: (r) => {
      const deploy: DeployOverlayView = { card: deployCard };
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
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
        ...pastTheRightEdge(root, card, '.deploycard-claimed-summary, .unfold-text, .btn'),
        ...labelsAreWhollyDrawn(card),
      ];
    },
  },
  {
    // Stress the armed root card beneath a deploy card with an unbroken
    // argument, a quoted bidi override and spaces in the working directory.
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
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy, rootView);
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
    name: 'list: root card, settled as refused',
    render: (r) => {
      const rootView: RootOverlayView = {
        card: null,
        result: { request_id: 'rr-target', outcome: 'refused', message: "Not run: this device's deploy key is not trusted." },
      };
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, undefined, rootView);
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
    // A settled card replaces approval controls with an outcome subtree.
    // Measure that layout independently of the armed card.
    name: 'list: deploy card, settled',
    render: (r) => {
      const deploy: DeployOverlayView = {
        card: deployCard,
        result: { request_id: deployCard.request_id, serial: deployCard.serial, outcome: 'installed', message: '' },
      };
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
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
        ...pastTheRightEdge(root, card, '.deploycard-claimed-summary, .unfold-text, .statusbanner'),
      ];
    },
  },
  {
    // Open the facts with watchdog support and a failed-rollback
    // warning to exercise the longest card layout.
    name: 'list: deploy card, details open, after a failed rollback',
    render: (r) => {
      const deploy: DeployOverlayView = { card: { ...deployCard, watchdog: true, previous_rollback_failed: true } };
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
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
        ...pastTheRightEdge(root, card, '.deploycard-claimed-summary, .unfold-text, .deploycard-fine, .statusbanner, .btn'),
        ...labelsAreWhollyDrawn(card),
      ];
    },
  },
  ...(['awaiting_commit', 'rolled_back', 'rollback_failed'] as const).map((outcome) => ({
    // Measure each outcome's distinct banner wrapping, including a
    // standing rollback warning where applicable.
    name: `list: deploy card, ${outcome}`,
    render: (r: HTMLElement) => {
      const deploy: DeployOverlayView = {
        card: { ...deployCard, watchdog: true },
        result: {
          request_id: deployCard.request_id, serial: deployCard.serial, outcome,
          // A rollback's updater message sits behind the line's ▸.
          message: outcome === 'awaiting_commit' ? '' : 'restore copy unreadable after the watchdog window closed',
          ...(outcome === 'rolled_back' ? { reason: 'no_device_reached', outstanding_rollback_failure: true } : {}),
        },
      };
      renderLanding(r, [runningRow], 'live', noop, undefined, undefined, NOW, undefined, deploy);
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
    // Keep an untouched no-key panel out of layout despite author CSS
    // overriding the browser's hidden rule. Measure the full-column command
    // box under the enrolment button too.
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
    // Measure the partially entered PIN form against the operator's
    // full-column width rule for panel, fields and button.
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
        ...pastTheRightEdge(root, panel, '.field, .btn'),
        ...labelsAreWhollyDrawn(panel),
      ];
    },
  },
  {
    // Keep the fingerprint code box readable for comparison at the computer.
    // Clipping this identifier can affect key trust, beyond cosmetic layout.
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
    // For an unsent key, enforce the operator's requirement that the
    // panel below the button has the same width as the button.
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
  { name: 'browse: loaded', render: (r) => renderBrowser(r, loadedView, noop) },
  { name: 'browse: loading', render: (r) => renderBrowser(r, loadingView, noop) },
  {
    name: 'browse: here_sessions>0',
    render: (r) => renderBrowser(r, occupiedView, noop),
    // The picker draws no warning about an occupied folder, and the launch
    // form is all that follows the listing.
    inspect: (root) => [
      ...(root.querySelector('[data-occupied-warning]') ? ['an occupied folder draws a warning'] : []),
      ...(root.querySelector('[data-launch-here]') ? [] : ['the launch action is missing']),
    ],
  },
  { name: 'browse: no root', render: (r) => renderBrowser(r, noRootView, noop) },
  {
    name: 'browse: launch options',
    render: (r) => {
      renderBrowser(r, loadedView, noop);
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
    name: 'browse: launch wheel (Ollama)',
    render: (r) => {
      renderBrowser(r, loadedView, noop);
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
      } }, noop);
    },
    inspect: (root) => (root.querySelectorAll('[data-wheel-row]').length === 5
      ? [] : ['the Ollama wheel is missing rows']),
  },
  {
    name: 'browse: launch wheel (Claude Code)',
    render: (r) => {
      renderBrowser(r, loadedView, noop);
      const row = r.querySelector('[data-harness="claude-code"]') as HTMLInputElement;
      row.checked = true;
      row.dispatchEvent(new Event('change'));
      renderBrowser(r, { ...loadedView, launchModels: {
        row: { harness: 'claude-code' }, state: 'models', recent: [], default: 'opus',
        models: ['fable', 'haiku', 'opus', 'sonnet'].map((id) => ({ id, label: id })),
      } }, noop);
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
      renderBrowser(r, loadedView, noop);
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
      }, noop);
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
      // Keep harness and coordinator native inputs at 44px despite smaller
      // visible rings and checkbox marks.
      return [...failures, ...smallChoices(root, '.launch-radio', 'i', 2),
        ...smallChoices(root, '.launch-coordinator .bulk-row-select', '.bulk-row-box', 1)];
    },
  },
  {
    name: 'session: running, with a trace',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: detailFrames }), noop),
    inspect: composerFocusRing,
  },
  {
    name: 'session: independent spawned child keeps ordinary controls and its own trace',
    render: (r) => renderSession(r, 'child-ind-1', session({
      row: activityRow('child-ind-1', 'Independent review', 'native-workspace', 'running', {
        parent_id: 'owner-1', origin: 'tunel-spawned',
      }),
      frames: [detailFrames[0]!], draft: 'child-only draft',
    }), noop),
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
    }), noop),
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
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-cancel-native="native-cancellable"]')) failures.push('measured native cancellation is absent');
      if (!(root.querySelector('[data-native-owner-stop]')?.textContent ?? '').includes('Stop Coordinator and its sub-agents')) {
        failures.push('owner-unit Stop does not name the owner and its sub-agents');
      }
      if (root.querySelector('[data-pick-up]')) failures.push('native row offers independent Pick up');
      return failures;
    },
  },
  {
    name: 'session: a found Claude Code row under its resident',
    render: (r) => renderSession(r, 'owner-1', session({
      pane: 'spawned', backTarget: 'conversation', spawnedPaneAvailable: true,
      spawnedPane: { children: [foundRow], unidentified: false },
      allModels: [foundRow],
    }), noop),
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
      spawnedPane: { children: [nativeRow('native-child')], unidentified: true },
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      if (!root.querySelector('[data-spawned-unidentified] [data-open-spawned-child]')) failures.push('the unidentified row has no control to open it');
      if (root.querySelector('[data-back]')?.textContent !== 'Chat') failures.push('Back does not return from Spawned to Conversation');
      if (!root.querySelector('[data-session-pane="conversation"]')) failures.push('Conversation pane switch is absent');
      if (!root.querySelector('[data-edit-residents]')) failures.push('Spawned pane has no Edit control');
      return failures;
    },
  },
  { name: 'session: a bare tool disclosure summary', render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [shortToolFrame] }), noop) },
  {
    // On device, tool summaries were tappable hairlines with invisible
    // text. Measure the summary and its text rather than only the outer
    // details element.
    name: 'session: a tool disclosure summary lays out its contents',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: detailFrames }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      // Require actual summary height: on device a declared 44px minimum
      // did not prevent the invisible hairline layout.
      const row = root.querySelector('details.record-bubble[data-tool]');
      const summary = row?.querySelector('summary');
      const h = summary?.getBoundingClientRect().height ?? 0;
      if (h < 44) failures.push(`tool row summary is ${h}px, under the 44px minimum`);
      const text = (summary?.textContent ?? '').trim();
      if (text.length === 0) failures.push('tool row summary renders no text');
      return failures;
    },
  },
  {
    // Slider tracks are divs included through `[role=button]`, but track
    // width alone does not prove usable knobs. Measure each 44px knob too.
    name: 'session: the slide-to-confirm controls, with nothing typed',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [] }), noop),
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
        // Require travel room and vertical containment. A percentage-based
        // transform previously left the knob without usable travel.
        const t = control.getBoundingClientRect();
        if (t.width - k.width < 60) {
          failures.push(`${sel}: only ${Math.round(t.width - k.width)}px of travel, too little to slide`);
        }
        if (k.top < t.top - 0.5 || k.bottom > t.bottom + 0.5) {
          failures.push(`${sel}: the knob sits outside its own track`);
        }
      }
      // Keep both confirmation gestures below the message box to reduce
      // accidental activation while reaching for it.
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
      mode: 'stopped', stateWord: 'stopped', frames: [shortToolFrame],
    }), noop),
  },
  {
    name: 'session: directly removable stopped resident header action',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', canRemove: true, row: stoppedRow,
      removal: { editing: false, confirming: null, notify: new Set() } satisfies ListView,
    }), noop),
    inspect: (root) => {
      const action = root.querySelector('[data-session-remove]') as HTMLButtonElement | null;
      if (!action) return ['eligible stopped session has no conversation-header removal action'];
      return action.getAttribute('aria-label') === 'Remove dotfiles'
        ? [] : ['conversation-header removal action is not accessibly named'];
    },
  },
  {
    name: 'session: history retry status and a stop outcome',
    render: (r) => {
      renderSession(r, 'tunel-2f3a', session({
        frames: detailFrames, stop: { state: 'acknowledged', mode: 'stop', result: 'failed' },
      }), noop);
      paintHistoryStatus(r.querySelector<HTMLElement>('[data-tail]')!,
        'Earlier messages could not be loaded. Trying again shortly.');
    },
    inspect: (root) => {
      const status = root.querySelector<HTMLElement>('[data-history-status]');
      if (!status || status.getAttribute('role') !== 'status') return ['history status is missing or unnamed'];
      return [...pastTheRightEdge(root, root, '[data-history-status]'), ...dismissControlsFit(root, 1)];
    },
  },
  {
    name: 'session: coordinator-origin bubble and accessible sender',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: [coordinatorFrame, operatorFrame],
    }), noop),
    inspect: coordinatorAppearance,
  },
  {
    name: 'session: full typed write-grant card',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [writeGrantCard] }), noop),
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
    // A ▸ inside the open write-grant card keeps its own state: the card's
    // open triangle rule must not reach it. The heading's ▸ is opened, the
    // unknown result's ▸ stays closed. Transitions are finished first, so
    // the computed transform is the resting one.
    name: 'session: write-grant card, its heading ▸ open and an unknown result ▸ closed',
    render: (r) => {
      renderSession(r, 'tunel-2f3a', session({
        frames: [writeGrantCard],
        approvals: new Map([['grant-r1', { requestId: 'grant-r1', nonce: 'n1', state: 'acknowledged', result: 'surprise' }]]),
      }), noop);
      const facts = r.querySelector('[data-approval="grant-r1"] [data-write-grant-facts]') as HTMLDetailsElement | null;
      if (facts) facts.open = true;
    },
    inspect: (root) => {
      const card = root.querySelector('[data-approval="grant-r1"]') as HTMLDetailsElement | null;
      if (!card) return ['no typed write-grant approval card'];
      const angle = (tri: Element | null): number | null => {
        if (!tri) return null;
        for (const a of tri.getAnimations()) a.finish();
        const t = getComputedStyle(tri).transform;
        if (t === 'none') return 0;
        const m = /^matrix\(([^,]+),\s*([^,]+)/.exec(t);
        return m ? Math.round(Math.atan2(Number(m[2]), Number(m[1])) * 180 / Math.PI) : null;
      };
      const failures: string[] = [];
      const own = angle(card.querySelector(':scope > summary .tri'));
      const opened = angle(card.querySelector('[data-write-grant-facts] > summary .tri'));
      const closed = angle(card.querySelector('[data-approval-status] details.unfold > summary .tri'));
      if (own !== 90) failures.push(`the open card's own triangle is at ${own}°, not 90°`);
      if (opened !== 90) failures.push(`the opened heading ▸ is at ${opened}°, not 90°`);
      if (closed !== 0) failures.push(`the closed result ▸ inside the open card is at ${closed}°, not 0°`);
      return failures;
    },
  },
  {
    name: 'session: disconnected reconfiguration still shows durable authority status',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [awaitingGrant],
    }), noop),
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
    name: 'session: awaiting registration says write access is unknown',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [awaitingGrant],
    }), noop),
    inspect: (root) => root.querySelector('[data-grant-phase="awaiting-registration"] [data-record-preview]')?.textContent
      === GRANT_PHASE_PREVIEW['awaiting-registration'] ? [] : ['unknown write access wording is absent'],
  },
  {
    name: 'session: rollback and failure retain their non-success truth',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      mode: 'running', stateWord: 'reconfiguring', frames: [rollbackGrant, failedGrant],
    }), noop),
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
    }), noop),
  },
  {
    name: 'session: stopped, a resume pending and the buttons disabled',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: detailFrames, resume: { state: 'pending' },
    }), noop),
  },
  {
    // Handed-off and stopped share stopped mode and Pick up. Require a
    // state pill to distinguish their different lifecycle meanings.
    name: 'session: handed off, offers Pick up',
    render: (r) => renderSession(r, 'tunel-hoff2', session({
      mode: 'stopped', stateWord: 'handed-off', frames: detailFrames,
    }), noop),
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
    // While handing-off termination is in progress, retain running-mode
    // trace and composer plus Stop. The `isLive` predicate includes this state.
    name: 'session: handing off, still offers Stop',
    render: (r) => renderSession(r, 'tunel-hoff1', session({
      mode: 'running', stateWord: 'handing-off', frames: detailFrames,
    }), noop),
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
    // Unreachable means termination is unconfirmed, not settled history.
    // Keep its separate mode and Stop control so the operator can establish
    // termination before picking up.
    name: 'session: unreachable, still offers Stop',
    render: (r) => renderSession(r, 'tunel-unrch1', session({
      mode: 'unreachable', stateWord: 'unreachable', frames: detailFrames,
    }), noop),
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
    name: 'session: an approval card waiting on a decision',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [...detailFrames, permissionCard] }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r1"]');
      if (!card) return ['no approval card on a session with a pending request'];
      for (const sel of ['[data-approve]', '[data-decline]', '[data-suggest="0"]']) {
        if (!card.querySelector(sel)) failures.push(`${sel}: not on the card at all`);
      }
      // Require readable command input before granting authority. Showing
      // only the tool name would hide the operation being approved.
      const pre = card.querySelector('pre');
      const h = pre?.getBoundingClientRect().height ?? 0;
      if (h === 0) failures.push('the card shows the tool input nowhere with any height');
      if (!(pre?.textContent ?? '').includes('cargo test')) failures.push('the card does not show the command it would run');
      return failures;
    },
  },
  {
    name: 'session: an approval card asking a multi-select question',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [questionCard] }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r2"]');
      if (!card) return ['no approval card on a session with a pending question'];
      if (card.querySelectorAll('[data-option]').length !== 4) failures.push('not every option is on the card');
      if (!card.querySelector('[data-answer]')) failures.push('a multi-select question has no Send');
      // Require wrapping to keep every option and Send reachable on the phone.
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
    // Keep the model-authored plan as text on this authority-granting
    // card. Verify it renders and wraps within the screen rather than
    // scrolling sideways.
    name: 'session: an approval card carrying a plan',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [planCard] }), noop),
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
    // Repeat Yes/No across two questions and keep their four buttons
    // visibly separate so one question's choice cannot imply the other's.
    name: 'session: an approval card asking two questions at once',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [twoQuestionCard] }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      const card = root.querySelector('[data-approval="r4"]');
      if (!card) return ['no approval card on a session with a pending question'];
      if (card.querySelectorAll('[data-option-key]').length !== 4) {
        failures.push('not every option is on the card under its own question');
      }
      // Address repeated labels by question as well as word, or a choice
      // can apply to a question the operator did not answer.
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
    // Exercise unbroken tool input in the summary, full input and derived
    // suggestion button. Shorter fixtures do not test these width failures.
    name: 'session: an approval card carrying a long tool input',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [longInputCard] }), noop),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r5"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending request'];
      const failures = pastTheRightEdge(root, card, '.toolrow, pre, .btn, .approval-when');
      // Wrap the full input rather than hiding the end of an authorised
      // command or URL in horizontal scrolling.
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
    // Unbroken option labels can preserve a 44px height while their
    // min-content width exceeds the phone. Measure the right edge in
    // addition to `assertTargets`' height and left-edge checks.
    name: 'session: an approval card whose option labels run long',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [longOptionCard] }), noop),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r6"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending question'];
      const failures = pastTheRightEdge(root, card, '.toolrow, .approval-ask, .btn');
      if (card.querySelectorAll('[data-option]').length !== 4) failures.push('not every option is on the card');
      return [...failures, ...labelsAreWhollyDrawn(card)];
    },
  },
  {
    // Include free-text input and Send when a question has no options.
    // Option-only scenarios would never measure these controls.
    name: 'session: an approval card asking a question with no options',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [openQuestionCard] }), noop),
    inspect: (root) => {
      const card = root.querySelector('[data-approval="r7"]') as HTMLElement | null;
      if (!card) return ['no approval card on a session with a pending question'];
      const failures = pastTheRightEdge(root, card, '.toolrow, .approval-ask, .field, .btn');
      const input = card.querySelector('[data-answer-text="0"]') as HTMLInputElement | null;
      if (!input) failures.push('a question with no options offers nothing to type an answer into');
      if (!card.querySelector('[data-answer]')) failures.push('a typed answer has no Send');
      if (input) {
        // Inspect the computed size rather than the source rule because
        // later cascade rules can override the 16px input minimum.
        const size = parseFloat(getComputedStyle(input).fontSize);
        if (size < 16) failures.push(`the answer field's text computes to ${size}px, under the 16px .field input sets`);
        // Check for an unusably narrow input too. Right-edge checks cannot
        // detect a field that fits by collapsing.
        if (input.getBoundingClientRect().width < 100) {
          failures.push(`the answer field is only ${Math.round(input.getBoundingClientRect().width)}px wide`);
        }
      }
      return failures;
    },
  },
  {
    // Measure the password input and its explanatory line, which
    // ordinary question fixtures omit.
    name: 'session: an approval card asking for an answer it will not echo',
    render: (r) => renderSession(r, 'tunel-2f3a', session({ frames: [secretQuestionCard] }), noop),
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
    // Require the unreachable-session explanation to remain readable
    // within its card. The request remains unresolved until Stop, so the
    // reason decisions are unavailable must not overflow.
    name: 'session: an approval card on a session that cannot be reached',
    render: (r) => renderSession(r, 'tunel-unrch1', session({
      mode: 'unreachable', stateWord: 'unreachable', frames: [permissionCard],
    }), noop),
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
    // A stopped resident no longer has the control plane's pending
    // request, even if its stored approval has no outcome. Do not offer
    // controls for that unanswered historical card.
    name: 'session: an approval card on a session that has stopped',
    render: (r) => renderSession(r, 'dotfiles-b70a', session({
      mode: 'stopped', stateWord: 'stopped', frames: [permissionCard],
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      if (root.querySelector('[data-approve]')) failures.push('a stopped session offers Allow on a card nothing can answer');
      if (root.querySelector('[data-suggest]')) failures.push('a stopped session offers a permission rule on a card nothing can answer');
      if (!root.querySelector('[data-approval-closed]')) failures.push('nothing says why the card cannot be answered');
      return failures;
    },
  },
  {
    // Keep Back visible with an overflowing conversation and full draft.
    // An in-flow session previously scrolled it off screen. The fixed
    // `.session-column` must confine overflow to the trace pane. This needs
    // real geometry rather than jsdom's zero measurements.
    name: 'session: the way back stays on screen when the trace outgrows the viewport',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      frames: longConversationFrames,
      draft: 'one\ntwo\nthree\nfour\nfive\nsix',
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      const back = root.querySelector('[data-back]') as HTMLElement | null;
      if (!back) return ['no back button on the session screen'];
      const before = back.getBoundingClientRect();
      if (before.height < 44 || before.width < 44) {
        failures.push(`back button is ${Math.round(before.width)}x${Math.round(before.height)}, under the 44px minimum`);
      }
      // Require actual pane overflow so a short fixture cannot pass without
      // exercising the navigation failure.
      const tail = root.querySelector('[data-tail]') as HTMLElement | null;
      if (!tail || tail.scrollHeight <= tail.clientHeight + 1) {
        failures.push('the long conversation did not overflow the trace pane, so nothing here is proven');
      }
      // Confine overflow to the pane. A document taller than the viewport
      // can scroll Back off screen.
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
    // Use a long unbroken folder component to expose context-line overflow
    // that jsdom's zero measurements cannot detect.
    name: 'session: a long working directory in the header',
    render: (r) => renderSession(r, 'tunel-2f3a', session({
      dir: '/home/op/Programs/my_projects/tunel/notes/evidence/averylongsinglewordfoldernamewithnobreakopportunities',
      harnessModel: 'claude-opus-5',
    }), noop),
    inspect: (root) => {
      const failures: string[] = [];
      const ctx = root.querySelector('[data-session-context]') as HTMLElement | null;
      if (!ctx) return ['no folder-and-model line on the session screen'];
      const bounds = root.getBoundingClientRect();
      const r = ctx.getBoundingClientRect();
      if (r.right > bounds.right + 0.5) {
        failures.push(`the folder line ends ${Math.round(r.right - bounds.right)}px past the screen's right edge`);
      }
      // Check text overflow independently of box width, as for card labels.
      // A fitting box can still leave the path's end unreadable.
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
    render: (r) => renderFiles(r, filesView({ error: 'That folder is outside this resident.' }), filesNoop, NOW),
  },
  {
    name: 'files: reading a file, with the rail',
    render: (r) => renderFiles(r, filesView({
      // Use more than one window's byte capacity so the rail renders and
      // its ball's target is actually measured.
      file: {
        path: 'crates/tunel-cp/src/browse.rs', total: 412_000,
        windows: [{ offset: 98_304, length: 24_576, text: READER_TEXT, first_line: 36 }],
        prefix: [], deadTop: false, deadBottom: false,
      },
    }), filesNoop, NOW),
  },
  // Include preview states explicitly: this gate measures only listed
  // screens, while the device story visits only some preview states.
  {
    // A PDF in the in-app viewer under a long path: Back is the
    // screen's one control, and the path stays on the screen.
    name: 'preview: a PDF in the in-app viewer, under a long path',
    render: (r) => renderPreview(r, previewView({
      path: 'drafts/evidence/2026-08-21-phone-approved-deploy-on-device/report.pdf',
      kind: 'pdf',
      total: 1_887_437,
    }), previewNoop),
    inspect: previewPathOnScreen,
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
  // App folders, manifests and pages use the whole row as the open
  // target, rather than adding a separate control.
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
  // Omit a live app iframe to avoid network requests during geometry
  // checks. Measure the shared Back/App bar in every screen state instead.
  {
    name: 'app: starting, under the back bar, the App switch on at its right',
    render: (r) => renderAppFrame(r, appView(), appNoop, 'https://10.7.0.1:8443/'),
    inspect: (r) => switchAtTheRight(r, true),
  },
  // With App off, retain the hidden app shell while measuring the
  // source reader under the shared bar.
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
      source: { error: 'Couldn’t open. Try again.' },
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
    name: 'file: a Markdown file in the editor, the App switch at the right, the microphone centred below',
    render: (r) => renderEditorScreen(r, editorScreenView(), editorNoop),
    inspect: (r) => [...rightOfBar(r, 'switch'), ...micCentred(r)],
  },
  {
    name: 'file: edited Markdown, Undo to the left of App',
    render: (r) => renderEditorScreen(r, editorScreenView({ doc: editorDoc({ dirty: true }) }), editorNoop),
    inspect: (r) => rightOfBar(r, 'both'),
  },
  {
    name: 'file: code, no switch',
    render: (r) => renderEditorScreen(r, editorScreenView({
      path: 'src/main.rs', switchable: false,
      doc: editorDoc({ path: 'src/main.rs', loaded: READER_TEXT, total: READER_TEXT.length, bytes: READER_TEXT.length }),
    }), editorNoop),
    inspect: (r) => [...rightOfBar(r, 'none'), ...micCentred(r)],
  },
  {
    name: 'file: the rendered Markdown, with a resolved link, no bottom bar',
    render: (r) => renderEditorScreen(r, editorScreenView({
      rendered: true, links: new Map([['src/main.rs', 'src/main.rs']]),
    }), editorNoop),
    inspect: (r) => [
      ...rightOfBar(r, 'switch'),
      ...((r.querySelector('[data-edit-bar]') as HTMLElement).getBoundingClientRect().height > 0 ? ['the rendered view has a bottom bar'] : []),
    ],
  },
  {
    name: 'file: a save that failed, and a window that got no answer',
    render: (r) => renderEditorScreen(r, editorScreenView({ doc: editorDoc({ failed: true, unanswered: true }) }), editorNoop),
  },
  {
    name: 'file: the conflict sheet',
    render: (r) => renderEditorScreen(r, editorScreenView({ doc: editorDoc({ conflict: conflictOf() }) }), editorNoop),
  },
  {
    name: 'file: the compare sheet',
    render: (r) => renderEditorScreen(r, editorScreenView({
      doc: editorDoc({ conflict: conflictOf({ diskText: EDITOR_TEXT.replace('directly', 'on its own') }) }),
    }), editorNoop),
  },
  {
    name: 'app: the App switch off, the page in the editor',
    render: (r) => renderAppFrame(r, appView({ name: 'runtime monitoring' }), appNoop, 'https://10.7.0.1:8443/',
      editorScreenView({
        path: 'drafts/exercises/runtime_monitoring.html', switchable: false, back: 'Back',
        doc: editorDoc({ path: 'drafts/exercises/runtime_monitoring.html', from: { kind: 'app' } }),
      })),
    inspect: (r) => switchAtTheRight(r, false),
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
    // The bundled headless shell ignores `--force-dark-mode` for CSS media
    // queries. Activate the actual stylesheet rule in this isolated page's
    // CSSOM instead of copying declarations into test-only CSS.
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
    const phone = document.createElement('div');
    // Use a 390px phone containing block independently of Chromium's
    // launch size, since wrapping depends on the containing block.
    phone.style.width = '390px';
    phone.style.boxSizing = 'border-box';
    // A transform makes this wrapper the containing block for fixed
    // descendants. Otherwise `.session-column` escapes to Chromium's
    // window width and measurements no longer represent a phone. On the
    // phone the viewport itself supplies this containing width. It sits
    // outside the screen's root, which the viewport lock writes.
    phone.style.transform = 'translateZ(0)';
    const wrap = document.createElement('div');
    phone.appendChild(wrap);
    document.body.appendChild(phone);
    // Report exceptions per scenario so one throw cannot discard all
    // results and leave the runner without a failing screen's identity.
    try {
      s.render(wrap);
      // The shell locks each screen's root after it is drawn; so does this page.
      lockScreen(wrap);
      results.push({ name: s.name, failures: [...assertTargets(wrap, true), ...(s.inspect?.(wrap) ?? [])] });
    } catch (err) {
      results.push({ name: s.name, failures: [`threw: ${(err as Error).message}`] });
    }
    // A mounted editor keeps listeners and frames on the document. Destroy
    // it with its screen.
    clearEditor(wrap);
    phone.remove();
  }
  return results;
}

// The app attaches its viewport lock once at boot; so does this page, so each
// screen here is sized as the app sizes it.
attachViewportLock(window);
(window as unknown as { __TARGET_CHECK__: () => ScenarioResult[] }).__TARGET_CHECK__ = run;
