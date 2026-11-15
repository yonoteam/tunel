// @vitest-environment jsdom
//
// The one session screen. It was two — a live chat and a stopped session —
// keyed on two different shell attributes, so the routing between them found
// nothing it recognised and rebuilt the screen from scratch at exactly the
// moment a stop or a resume landed. The first three tests here are about that
// shell; the rest are what the two screens each guaranteed, which the merge
// has to keep guaranteeing.
import { readFileSync } from 'node:fs';
import { test, expect, vi, beforeEach } from 'vitest';
import {
  renderSession, sendIcon, COMPOSER_MAX_ROWS,
  type SessionState,
} from '../../src/views/session.js';
import type { ListView, ModelRow, StopStatus, ResumeStatus } from '../../src/views/types.js';
import type { Frame } from '../../src/wire.js';
import type { ActivityRow } from '../../src/model/types.js';
import { nativeControls, groupWorkspaces } from '../../src/model/workspaces.js';
import {
  enterBulkSelection, selectAllBulkSelection, toggleBulkSelection, removalClosure, closureBlocker,
  isBulkRemovalEligible,
} from '../../src/model/bulk-removal.js';
import { predictLaunchName } from '../../src/model/default-name.js';
import { FOUND_HINT, FOUND_LABEL } from '../../src/model/found-words.js';
import { slide, tapKnob } from '../gesture.js';
import { initialLifecycle, stopEvent, resumeEvent } from '../../src/model/lifecycle.js';
import type { ConnEvent } from '../../src/conn.js';

/** Send and Stop are slid, not tapped — so a test that wants one to fire has
 *  to perform the gesture, and `unavailable()` reads the attribute that
 *  carries their state now that neither is a `<button>` with a `disabled`
 *  property to set. */
const unavailable = (c: Element | null): boolean => c?.getAttribute('aria-disabled') === 'true';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
  onOpenSpawnedChild: vi.fn(), onOpenSpawnedPane: vi.fn(), onShowConversationPane: vi.fn(),
  onListFinishedChildren: vi.fn(),
  onBulkEdit: vi.fn(), onBulkToggle: vi.fn(), onBulkSelectAll: vi.fn(),
  onBulkConfirm: vi.fn(), onBulkCancel: vi.fn(), onBulkExit: vi.fn(), onBulkSend: vi.fn(),
  onCancelNative: vi.fn(),
  onOpenContext: vi.fn(), onCloseCompact: vi.fn(), onCompact: vi.fn(),
  onOpenModelPicker: vi.fn(), onSetHarnessModel: vi.fn(), onOpenFiles: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

const frame = (n: number, body: unknown, ts = n): Frame => ({
  v: 1, channel: 'trace/m1', seq: n, ts, type: 'trace',
  content_type: 'application/json', body,
});

const running = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null, resume: null, chat: null, ...over,
});
const stopped = (over: Partial<SessionState> = {}): SessionState =>
  ({ ...running(over), mode: 'stopped', stateWord: over.stateWord ?? 'stopped' });

// A 'user'-typed record renders as the operator's own bubble only carrying
// the marker `deliver_chat` writes — see trace.ts's `'user'` arm — so this
// fixture, which stands for something the operator actually sent, carries it
// too whenever it builds a user-role record.
const text = (t: string, role = 'assistant') => ({
  type: role,
  ...(role === 'user' ? { tunel_origin: 'operator' } : {}),
  message: { content: [{ type: 'text', text: t }] },
});
const bash = { type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Bash', input: { command: 'cargo test' } }] } };

// ---------- the shell ----------

test('the flip from running to stopped keeps the shell and what is in it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('hello'))] }), h);

  const shellBefore = root.firstElementChild;
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'half a thought';

  renderSession(root, 'm1', stopped({ stoppedAt: 1_700_000_000_000 }), h);

  // The same DOM node, not a rebuilt one: identity is the assertion, because
  // an equal-looking replacement is exactly the defect.
  expect(root.firstElementChild).toBe(shellBefore);
  expect((root.querySelector('[data-chat]') as HTMLInputElement).value).toBe('half a thought');
  expect(root.firstElementChild?.getAttribute('data-mode')).toBe('stopped');
});

test('Conversation and Spawned panes keep the keyed conversation tail separate and open only a listed child', () => {
  const root = document.createElement('div');
  const parentFrame = frame(1, text('parent synthesis'));
  const child: ActivityRow = {
    id: 'child-1', name: 'Review', state: 'running', last_activity: 1, harness: 'codex',
    workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
    capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: 'child-1', authority_owner_id: 'child-1', execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [child], unidentified: true, gap: null },
    frames: [parentFrame],
  }) as never, h);

  const tail = root.querySelector('.trace-tail');
  const pane = root.querySelector('[data-spawned-pane]');
  expect(pane?.querySelector('h3')?.textContent).toBe('Spawned');
  expect(tail?.hasAttribute('hidden')).toBe(true);
  expect(pane?.textContent).toContain('Unidentified sub-agent');
  expect(pane?.textContent).toContain('Review');
  expect(pane?.textContent).not.toContain('parent synthesis');
  (pane?.querySelector('[data-spawned-unidentified] [data-open-spawned-child]') as HTMLButtonElement).click();
  expect(h.onOpenSpawnedChild).toHaveBeenCalledWith('owner-1', 'unidentified:owner-1');

  const childButton = pane?.querySelector('[data-open-spawned-child="child-1"]') as HTMLButtonElement | null;
  childButton?.click();
  expect(h.onOpenSpawnedChild).toHaveBeenCalledWith('owner-1', 'child-1');
  const conversation = root.querySelector('[data-session-pane="conversation"]') as HTMLButtonElement | null;
  conversation?.click();
  expect(h.onShowConversationPane).toHaveBeenCalledWith('owner-1');
});

test('a corroborated independent owner has a Spawned tab before any evidence is loaded', () => {
  const root = document.createElement('div');
  const owner: ActivityRow = {
    id: 'owner-1', name: 'Independent owner', state: 'running', last_activity: 1,
    harness: 'claude-code', origin: 'operator', execution_kind: 'independent',
    execution_owner_id: 'owner-1', authority_owner_id: 'owner-1', execution_scope: 'owner-unit',
    workspace_id: 'ws', workspace_label: 'repo', capabilities: { coordinator: false },
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  const state = running({ spawnedPaneAvailable: true, spawnedPane: {
    children: [], unidentified: false, gap: null,
  } });
  renderSession(root, owner.id, state, h);
  const spawned = root.querySelector('[data-session-pane="spawned"]') as HTMLButtonElement | null;
  expect(spawned).not.toBeNull();
  expect(spawned?.textContent).toBe('Spawned');
  spawned?.click();
  expect(h.onOpenSpawnedPane).toHaveBeenCalledWith(owner.id);
  renderSession(root, owner.id, { ...state, pane: 'spawned' }, h);
  expect(root.querySelector('[data-spawned-pane]')?.hasAttribute('hidden')).toBe(false);
  expect(root.querySelector('[data-spawned-pane]')?.textContent).toContain('No spawned residents.');
});

test('Spawned Edit shares the stable top-right action cluster immediately before Files', () => {
  const root = document.createElement('div');
  const state = running({
    spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null },
  });
  renderSession(root, 'owner-1', state, h);

  let edit = root.querySelector('[data-spawned-edit]') as HTMLButtonElement | null;
  let files = root.querySelector('[data-open-files]') as HTMLButtonElement;
  const actions = root.querySelector('[data-session-trailing-actions]') as HTMLElement;
  expect(actions).not.toBeNull();
  expect(edit).toBeNull();
  expect(files.parentElement).toBe(actions);

  renderSession(root, 'owner-1', { ...state, pane: 'spawned' }, h);
  edit = root.querySelector('[data-spawned-edit]') as HTMLButtonElement;
  files = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(edit.closest('[data-session-top]')).not.toBeNull();
  expect(edit.hidden).toBe(false);
  expect(edit.textContent).toBe('Edit');
  expect(edit.nextElementSibling).toBe(files);
  edit.click();
  expect(h.onBulkEdit).toHaveBeenCalledWith({ kind: 'children', parentId: 'owner-1' });

  renderSession(root, 'owner-1', {
    ...state, pane: 'spawned', bulkRemoval: {
      active: true, scope: { kind: 'children', parentId: 'owner-1' },
      selected: new Set(), confirming: false, outcomes: new Map(),
    },
  }, h);
  edit = root.querySelector('[data-spawned-edit]') as HTMLButtonElement;
  files = root.querySelector('[data-open-files]') as HTMLButtonElement;
  expect(edit.textContent).toBe('Done');
  expect(edit.nextElementSibling).toBe(files);
  expect(root.querySelector('[data-spawned-pane] [data-bulk-done]')).toBeNull();
});

test('Back names the actual child-pane destination instead of the root workspace history', () => {
  const root = document.createElement('div');
  renderSession(root, 'child-1', running({ backTarget: 'spawned' }) as never, h);
  expect(root.querySelector('[data-back]')?.textContent).toBe('‹ Spawned');
  renderSession(root, 'child-1', running({ backTarget: 'conversation' }) as never, h);
  expect(root.querySelector('[data-back]')?.textContent).toBe('‹ Conversation');
});

test('owner and fallback resolution markers stay out of conversation rows', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [
    { ...frame(1, { event_id: 'native-event', raw: { text: 'fallback' }, folds_fallback: true }), type: 'native_unattributed' },
    { ...frame(2, { event_id: 'native-event', resolved_to: 'child-1', folds_fallback: true }), type: 'native_resolution' },
    { ...frame(3, { event_id: 'native-event', resolved_to: 'child-1', folds_fallback: true }),
      channel: 'native-unattributed/m1', type: 'native_resolution' },
    frame(4, text('parent synthesis')),
  ] }), h);

  expect(root.querySelector('[data-raw]')).toBeNull();
  expect(root.querySelector('[data-result]')).toBeNull();
  expect(root.querySelector('.trace-tail')?.textContent).toContain('parent synthesis');
  expect(root.querySelector('.trace-tail')?.textContent).not.toContain('native-event');
});

test('child-side native resolutions render the raw assistant and tool record exactly once', () => {
  const root = document.createElement('div');
  // The control plane's own child-side envelope: no `resolved_to` — that
  // field belongs to the owner-side marker, which is a different record.
  const resolution = (seq: number, raw: unknown): Frame => ({
    ...frame(seq, { event_id: `resolved-${seq}`, folds_fallback: false, raw, diagnostic: null }),
    channel: 'trace/child-1', type: 'native_resolution',
  });
  renderSession(root, 'child-1', nativeChildState({ harness: 'claude-code', frames: [
    resolution(1, text('resolved child assistant')),
    resolution(2, bash),
  ] }), h);

  const tail = root.querySelector('.trace-tail') as HTMLElement;
  expect(tail.textContent).toContain('resolved child assistant');
  expect(tail.querySelectorAll('[data-role="assistant"]')).toHaveLength(1);
  expect(tail.querySelectorAll('[data-tool="Bash"]')).toHaveLength(1);
  expect(tail.textContent).toContain('cargo test');
});

test('Native source unverified stays labelled in the owner conversation after child attribution', () => {
  const ownerRoot = document.createElement('div');
  const sourceRaw = {
    type: 'assistant', message: { content: [{ type: 'tool_use', name: 'AskUserQuestion', input: { question: 'Proceed?' } }] },
  };
  const ownerSource: Frame = {
    ...frame(1, { event_id: 'request-1', diagnostic: 'The native source is not yet verified.', raw: sourceRaw }),
    channel: 'trace/owner-1', type: 'native_source_unverified',
  };
  const ownerReference: Frame = {
    ...frame(2, { event_id: 'request-1', resolved_to: 'child-1', folds_fallback: false }),
    channel: 'trace/owner-1', type: 'native_resolution',
  };
  renderSession(ownerRoot, 'owner-1', running({ frames: [ownerSource, ownerReference] }), h);
  const source = ownerRoot.querySelector('[data-native-source-unverified]') as HTMLElement | null;
  expect(source).not.toBeNull();
  expect(source?.textContent).toContain('Native source unverified');
  expect(source?.querySelector('[data-native-source-diagnostic]')?.textContent)
    .toContain('not yet verified');
  expect((source?.querySelector('details') as HTMLDetailsElement | null)?.open).toBe(false);
  expect(source?.querySelector('pre')?.textContent).toContain('AskUserQuestion');
  expect(ownerRoot.querySelectorAll('[data-native-source-unverified]')).toHaveLength(1);
  expect(ownerRoot.querySelectorAll('[data-raw]')).toHaveLength(0);

  const childRoot = document.createElement('div');
  const childReference: Frame = {
    ...frame(1, { event_id: 'request-1', resolved_to: 'child-1', folds_fallback: false, raw: null }),
    channel: 'trace/child-1', type: 'native_resolution',
  };
  renderSession(childRoot, 'child-1', running({ frames: [childReference] }), h);
  expect(childRoot.querySelector('[data-native-source-unverified]')).toBeNull();
  expect(childRoot.querySelector('[data-raw]')).toBeNull();
  expect(childRoot.querySelectorAll('[data-line]')).toHaveLength(0);
});

test('Spawned pane hides conversation-only controls and restores the same composer', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 3, executionScope: 'owner-unit', cooperativeCancelMeasured: true,
    controls: { directInput: false, cancellation: 'enabled', retire: false,
      contextUsage: true, modelSelection: false, compaction: false, fileRoot: true },
    owner: { id: 'm1', name: 'Coordinator', scope: 'owner-unit' },
  } as NonNullable<SessionState['native']>;
  const removal: ListView = {
    editing: false, confirming: null, notify: new Set(),
    forget: { modelId: 'm1', state: 'unacknowledged' },
  };
  const state = running({
    pane: 'conversation', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null },
    native, stateWord: 'reconfiguring', stop: { state: 'pending', mode: 'stop' },
    resume: { state: 'pending' }, removal, draft: 'keep this draft',
    canRemove: true,
    row: { id: 'm1', name: 'Coordinator', state: 'running', last_activity: 1, harness: 'claude-code' },
    frames: [frame(1, text('conversation only'))],
  });
  renderSession(root, 'm1', state, h);
  const shell = root.firstElementChild;
  const composer = root.querySelector('.composer');
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'keep this draft';

  renderSession(root, 'm1', { ...state, pane: 'spawned' }, h);
  expect(root.firstElementChild).toBe(shell);
  expect(root.querySelector('[data-back]')).not.toBeNull();
  expect(root.querySelector('[data-session-pane-switch]')?.hasAttribute('hidden')).toBe(false);
  expect(root.querySelector('[data-spawned-pane]')?.hasAttribute('hidden')).toBe(false);
  for (const selector of [
    '[data-context-slot]', '[data-session-remove]', '[data-session-remove-slot]', '[data-session-context]',
    '[data-native-scope-copy]', '.state-slot', '.resume-slot', '.trace-tail',
    '[data-native-read-only-slot]', '.composer', '.action-slot', '.stop-slot',
  ]) {
    expect(root.querySelector(selector)?.hasAttribute('hidden'), selector).toBe(true);
  }
  expect(root.querySelector('.composer')).toBe(composer);

  const conversation = root.querySelector('[data-session-pane="conversation"]') as HTMLButtonElement;
  conversation.click();
  expect(h.onShowConversationPane).toHaveBeenCalledWith('m1');
  renderSession(root, 'm1', { ...state, pane: 'conversation' }, h);
  expect(root.firstElementChild).toBe(shell);
  expect(root.querySelector('.composer')).toBe(composer);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('keep this draft');
  expect(root.querySelector('.trace-tail')?.hasAttribute('hidden')).toBe(false);
  expect(root.querySelector('.composer')?.hasAttribute('hidden')).toBe(false);
});

test('native read-only view disables input, never offers Pick up, and does not guess an owner Stop', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 8, executionScope: 'unknown', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native, stateWord: 'completed' }) as never, h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).disabled).toBe(true);
  expect(root.querySelector('[data-native-read-only]')?.textContent)
    .toContain('No measured direct-input route');
  expect(root.querySelector('[data-pick-up]')).toBeNull();
  expect(root.querySelector('[data-cancel-native]')).toBeNull();
  expect(root.querySelector('[data-native-owner-stop]')).toBeNull();
  expect(root.querySelector('[data-native-owner-stop-limitation]')?.textContent)
    .toContain('owner could not be verified');
});

test.each(['discovered', 'completed', 'cancelled', 'failed'] as const)(
  'native %s projection disables Send and explains read-only conversation',
  (nativeState) => {
    const row: ActivityRow = {
      id: 'native-1', name: 'Review', state: nativeState, last_activity: 1, harness: 'claude-code',
      workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner', origin: 'native',
      capabilities: { coordinator: false }, execution_kind: 'native', execution_owner_id: 'owner',
      authority_owner_id: 'owner', execution_scope: 'owner-unit', native_state: nativeState,
      native_generation: 7,
      native_capabilities: {
        direct_input: true, cooperative_cancel: true, context_usage: true,
        model_selection: true, compaction: true, file_root: true,
      },
    };
    const controls = nativeControls(row, false);
    const native = {
      nativeState, nativeGeneration: 7, executionScope: 'owner-unit',
      cooperativeCancelMeasured: true, controls, owner: { id: 'owner', name: 'Coordinator', scope: 'owner-unit' },
    } as NonNullable<SessionState['native']>;
    const root = document.createElement('div');

    renderSession(root, 'native-1', running({ native }) as never, h);

    expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).disabled).toBe(true);
    expect(root.querySelector('[data-send]')?.getAttribute('aria-disabled')).toBe('true');
    expect(root.querySelector('[data-native-read-only]')?.textContent)
      .toContain('No measured direct-input route');
  },
);

test('native direct-input and cancellation use the child generation while hard Stop targets its trusted owner', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 9, executionScope: 'owner-unit', cooperativeCancelMeasured: true,
    controls: { directInput: true, cancellation: 'enabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native }) as never, h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).disabled).toBe(false);
  const cancel = root.querySelector('[data-cancel-native]') as HTMLButtonElement | null;
  cancel?.click();
  expect(h.onCancelNative).toHaveBeenCalledWith('native-1', 9);
  const stop = root.querySelector('[data-native-owner-stop]') as HTMLElement | null;
  expect(stop?.textContent).toContain('Stop Coordinator and its native agents.');
  slide(stop!);
  expect(h.onStop).toHaveBeenCalledWith('owner-1');
});

test('a stable native composer submits the generation most recently rendered at tap time', () => {
  const root = document.createElement('div');
  const nativeAt = (nativeGeneration: number) => ({
    nativeGeneration, nativeState: 'running', executionScope: 'owner-unit',
    cooperativeCancelMeasured: false,
    controls: { directInput: true, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  }) as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native: nativeAt(7) }), h);
  const shell = root.firstElementChild;
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  input.value = 'message for current activation';
  input.dispatchEvent(new Event('input'));

  renderSession(root, 'native-1', running({ native: nativeAt(8) }), h);
  expect(root.firstElementChild).toBe(shell);
  expect(root.querySelector('[data-chat]')).toBe(input);
  slide(send);

  expect(h.onSend).toHaveBeenCalledWith('native-1', 'message for current activation', 8);
});

test('a native grandchild hard Stop targets the corroborated nested independent owner', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 12, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: { id: 'spawned-owner', name: 'Spawned independent owner', scope: 'owner-unit' },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-grandchild', running({ native }) as never, h);
  const stop = root.querySelector('[data-native-owner-stop]') as HTMLElement | null;
  expect(stop?.getAttribute('data-stop-owner-id')).toBe('spawned-owner');
  expect(stop?.textContent).toContain('Stop Spawned independent owner and its native agents.');
  slide(stop!);
  expect(h.onStop).toHaveBeenCalledWith('spawned-owner');
});

test('native context, model, compact, and file controls obey only the measured capability projection', () => {
  const root = document.createElement('div');
  const base = {
    nativeGeneration: 11, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: true, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' },
  } as NonNullable<SessionState['native']>;
  const row: ModelRow = {
    id: 'native-1', state: 'running', last_activity: 1, harness: 'claude-code',
    context_pct: 62, harness_model: 'model-a', harness_models: ['model-a', 'model-b'],
  };
  renderSession(root, 'native-1', running({ native: base, row, compactOpen: true }) as never, h);
  expect(root.querySelector('[data-context-gauge]')).toBeNull();
  expect(root.querySelector('[data-model-picker]')).toBeNull();
  expect(root.querySelector('.files-btn')).toBeNull();
  expect(root.querySelector('[data-compact-wrap]')).toBeNull();

  const withContextAndModel = {
    ...base,
    controls: { ...base.controls, contextUsage: true, modelSelection: true },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native: withContextAndModel, row, compactOpen: true }) as never, h);
  expect(root.querySelector('[data-context-gauge]')).not.toBeNull();
  expect(root.querySelector('[data-model-picker]')).not.toBeNull();
  expect(root.querySelector('.files-btn')).toBeNull();
  expect(root.querySelector('[data-compact-yes]')).toBeNull();
  expect(root.querySelector('[data-compaction-unavailable]')?.textContent)
    .toContain('no measured compaction action');

  const withOwnerFiles = {
    ...withContextAndModel,
    controls: { ...withContextAndModel.controls, fileRoot: true },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native: withOwnerFiles, row }) as never, h);
  expect(root.querySelector('.files-btn')).not.toBeNull();
  expect(root.querySelector('[data-native-scope-copy]')?.textContent)
    .toContain('root belongs to the owning execution unit');

  const withCompaction = {
    ...withOwnerFiles,
    controls: { ...withOwnerFiles.controls, compaction: true },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native: withCompaction, row, compactOpen: true }) as never, h);
  expect(root.querySelector('[data-compact-yes]')).not.toBeNull();
  (root.querySelector('[data-compact-yes]') as HTMLButtonElement).click();
  expect(h.onCompact).toHaveBeenCalledWith('native-1');
});

test('native reconfiguration stays a named non-action state with no guessed input or cancellation', () => {
  const root = document.createElement('div');
  const native = {
    nativeState: 'reconfiguring', nativeGeneration: 13, executionScope: 'unknown',
    cooperativeCancelMeasured: true,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native, stateWord: 'reconfiguring' }) as never, h);

  expect(root.querySelector('[data-state="reconfiguring"]')?.textContent).toContain('Reconfiguring');
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).disabled).toBe(true);
  expect(root.querySelector('[data-cancel-native]')).toBeNull();
  expect(root.querySelector('[data-pick-up]')).toBeNull();
});

test('write-grant reconfiguration keeps the hard Stop and withholds resume and forget', () => {
  const root = document.createElement('div');
  renderSession(root, 'resident-1', running({
    stateWord: 'reconfiguring',
    frames: [frame(1, { type: 'tunel', subtype: 'write-grant-phase',
      operation_id: 'grant-op-1', phase: 'awaiting-registration' })],
  }), h);

  expect(root.querySelector('[data-state="reconfiguring"]')?.textContent).toContain('Reconfiguring');
  expect(root.querySelector('[data-stop]')).not.toBeNull();
  expect(root.querySelector('[data-pick-up]')).toBeNull();
  expect(root.querySelector('[data-resume]')).toBeNull();
  expect(root.querySelector('[data-session-remove]')).toBeNull();
  expect(root.querySelector('[data-grant-phase="awaiting-registration"]')?.textContent)
    .toContain('authority outcome unknown');
});

test('the keyed session consumes the folded coordinator delivery stage without regressing to transport acceptance', () => {
  const root = document.createElement('div');
  const message = {
    type: 'tunel', subtype: 'coordinator_message', message_id: 'message-1',
    projection_id: 'projection-1', participant_id: 'resident-1', exchange_id: 'exchange-1',
    sender_id: 'coordinator-1', sender_name: 'Ada', recipient_id: 'resident-1', recipient_name: 'Reviewer',
    direction: 'coordinator-to-resident', timestamp_ms: 1_700_000_000_000,
    text: 'Review the change.', stage: 'transport-accepted',
    coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  };
  renderSession(root, 'resident-1', running({
    frames: [frame(1, message)],
    coordinatorMessages: new Map([['message-1', {
      messageId: 'message-1', projectionId: 'projection-1', participantId: 'resident-1',
      exchangeId: 'exchange-1', senderId: 'coordinator-1', senderName: 'Ada',
      recipientId: 'resident-1', recipientName: 'Reviewer', direction: 'coordinator-to-resident',
      timestampMs: 1_700_000_000_000, text: 'Review the change.', stage: 'harness-accepted',
      coordinatorOrigin: { coordinatorId: 'coordinator-1', coordinatorName: 'Ada' },
    }]]) as never,
  }) as never, h);

  const row = root.querySelector('[data-coordinator-message="message-1"]') as HTMLElement | null;
  expect(row?.getAttribute('data-coordinator-stage')).toBe('harness-accepted');
  expect(row?.querySelector('.coordinator-delivery')?.textContent).toBe('Received');
});

test('a message to a harness that never confirms reading it is labelled Delivered', () => {
  const root = document.createElement('div');
  const message = {
    type: 'tunel', subtype: 'coordinator_message', message_id: 'message-2',
    projection_id: 'projection-2', participant_id: 'coordinator-1', exchange_id: 'exchange-2',
    sender_id: 'coordinator-1', sender_name: 'Ada', recipient_id: 'resident-1', recipient_name: 'Reviewer',
    direction: 'coordinator-to-resident', timestamp_ms: 1_700_000_000_000,
    text: 'Review the change.', stage: 'delivered',
    coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  };
  renderSession(root, 'resident-1', running({ frames: [frame(1, message)] }) as never, h);

  const row = root.querySelector('[data-coordinator-message="message-2"]') as HTMLElement | null;
  expect(row?.getAttribute('data-coordinator-stage')).toBe('delivered');
  expect(row?.querySelector('.coordinator-delivery')?.textContent).toBe('Delivered');
});

test('remote native owner Stop stays separate from pending cancellation and makes no local-resource claim', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 12, executionScope: 'remote', cooperativeCancelMeasured: true,
    cancellation: { state: 'pending', nativeGeneration: 12, nonce: 'n1' },
    controls: { directInput: true, cancellation: 'pending', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'remote' },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native }) as never, h);

  const cancel = root.querySelector('[data-cancel-native]') as HTMLButtonElement | null;
  expect(cancel?.disabled).toBe(true);
  expect(root.querySelector('[data-native-cancel-status]')?.textContent)
    .toBe('Cancelling…');
  const stop = root.querySelector('[data-native-owner-stop]') as HTMLElement | null;
  expect(stop?.textContent).toBe('Stop Coordinator');
  expect(root.querySelector('[data-native-stop-scope]')?.textContent)
    .toContain('may continue remotely');
  expect((root.querySelector('[data-native-scope-copy]') as HTMLElement | null)?.hidden).toBe(true);
  slide(stop!);
  expect(h.onStop).toHaveBeenCalledWith('owner-1');
});

// The header is where the folder and the model live now — the harness's own
// per-turn init record used to put them in the conversation instead, which
// is why it repeated on every message.
test('shows the folder and the model in the header, not in the conversation', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ dir: '/home/op/work', harnessModel: 'claude-opus-5' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('op/work');
  expect(header?.textContent).toContain('claude-opus-5');
});

// An absolute path is one unbreakable token and ran straight off the side of
// the screen, taking the model name with it. The end of the path is what
// orients someone already inside the session, so the end is what is kept; the
// whole of it stays reachable, but not on the line.
test('the header names the end of a long path, not the whole of it', () => {
  const root = document.createElement('div');
  const dir = '/home/op/Programs/my_projects/tunel';
  renderSession(root, 'm1', running({ dir, harnessModel: 'claude-opus-5' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('…/my_projects/tunel');
  expect(header?.textContent).not.toContain('/home/op/Programs');
  expect(header?.getAttribute('title')).toBe(dir);
});

// The model is not known until the harness has answered a first message —
// the header must still show the folder rather than waiting on both.
test('the header names the folder before the model is known', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ dir: '/home/op/work' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('op/work');
});

// A refreshed slot, not a rebuilt one: `renderSession` reuses its shell so
// that typing (and, on iOS, the keyboard) survives a re-render, and the same
// has to hold for the node the model name lands in once the harness answers
// after the shell already exists.
test('the header node is refreshed in place, not rebuilt, when the model becomes known', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ dir: '/home/op/work' }), h);
  const before = root.querySelector('[data-session-context]');
  expect(before?.textContent).not.toContain('claude-opus-5');

  renderSession(root, 'm1', running({ dir: '/home/op/work', harnessModel: 'claude-opus-5' }), h);
  const after = root.querySelector('[data-session-context]');
  expect(after).toBe(before);
  expect(after?.textContent).toContain('claude-opus-5');
});

// The back button and the id live in a bar of their own at the top of a
// column that never scrolls (`.session-column` in app.css), so the way out is
// on screen from anywhere in a long conversation. jsdom cannot measure that —
// the device layer's keyboard story is what pins the geometry.
test('the way out sits in its own bar at the top of the shell', () => {
  const root = document.createElement('div');
  renderSession(root, 'tunel-f0dc', running(), h);
  const bar = root.querySelector('[data-session-top]');
  expect(bar).not.toBeNull();
  expect(bar?.querySelector('[data-back]')).not.toBeNull();
  expect(bar?.querySelector('h2')?.textContent).toBe('tunel-f0dc');
});

test('session Back follows route context and refreshes on the stable shell', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ backTarget: 'spawned' } as SessionState), h);
  const back = root.querySelector('[data-back]') as HTMLButtonElement;
  expect(back.textContent).toBe('‹ Spawned');

  renderSession(root, 'm1', running({ backTarget: 'workspaces' } as SessionState), h);
  expect(root.querySelector('[data-back]')).toBe(back);
  expect(back.textContent).toBe('‹ Workspaces');
});

test('a directly removable session uses the accessible header action and existing forget confirmation', () => {
  const root = document.createElement('div');
  const removal: ListView = { editing: false, confirming: null, notify: new Set() };
  renderSession(root, 'm1', stopped({
    dir: '/home/op/alpha', canRemove: true, removal,
    row: { id: 'm1', state: 'stopped', last_activity: 0, harness: 'claude-code', dir: '/home/op/alpha' },
  }), h);

  const remove = root.querySelector('[data-session-remove]') as HTMLButtonElement | null;
  expect(remove?.textContent).toBe('Remove');
  expect(remove?.getAttribute('aria-label')).toBe('Remove alpha');
  expect(remove?.style.minHeight).toBe('44px');
  remove?.click();
  expect(h.onConfirmForget).toHaveBeenCalledWith('m1');

  const pending: ListView = {
    ...removal,
    confirming: 'm1',
    forget: { modelId: 'm1', state: 'pending' },
  };
  renderSession(root, 'm1', stopped({
    dir: '/home/op/alpha', canRemove: true, removal: pending,
    row: { id: 'm1', state: 'stopped', last_activity: 0, harness: 'claude-code', dir: '/home/op/alpha' },
  }), h);
  expect(root.querySelector('[data-confirm-forget]')?.textContent)
    .toContain('This session leaves the list and its transcript is deleted.');
  expect(root.querySelector('[data-confirm-forget]')?.textContent)
    .toContain('The files are untouched');
  expect((root.querySelector('[data-confirm-yes]') as HTMLButtonElement).disabled).toBe(true);
});

test('opening an eligible child retains individual removal and targets the child id, never its owner', () => {
  const root = document.createElement('div');
  const child: ActivityRow = {
    id: 'child-1', name: 'Review', state: 'stopped', last_activity: 0, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
    capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: 'child-1', authority_owner_id: 'child-1', execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  renderSession(root, child.id, stopped({
    canRemove: true, row: child,
    removal: { editing: false, confirming: null, notify: new Set() },
  }) as never, h);
  (root.querySelector('[data-session-remove]') as HTMLButtonElement).click();
  expect(h.onConfirmForget).toHaveBeenCalledExactlyOnceWith('child-1');
  expect(h.onConfirmForget).not.toHaveBeenCalledWith('owner-1');
});

test('Spawned pane scopes bulk selection to immediate eligible children and keeps descendant rows visible but disabled', () => {
  const root = document.createElement('div');
  const independent: ActivityRow = {
    id: 'independent', name: 'Stopped child', state: 'stopped', last_activity: 0, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_owner_id: 'independent',
    authority_owner_id: 'independent', execution_scope: 'owner-unit', native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  const native: ActivityRow = { ...independent, id: 'native', name: 'Finished native',
    state: 'completed', native_state: 'completed', execution_kind: 'native', origin: 'native',
    execution_owner_id: 'owner-1' };
  const nested: ActivityRow = { ...independent, id: 'nested', name: 'Has descendant' };
  const grandchild: ActivityRow = { ...independent, id: 'grandchild', parent_id: nested.id };
  const rows = [independent, native, nested, grandchild];
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [independent, native, nested], unidentified: false, gap: null },
    allModels: rows,
  }) as never, h);
  const edit = root.querySelector('[data-edit-residents]') as HTMLButtonElement;
  expect(edit?.textContent).toBe('Edit');
  edit.click();
  expect(h.onBulkEdit).toHaveBeenCalledWith({ kind: 'children', parentId: 'owner-1' });

  const bulk = selectAllBulkSelection(enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, { kind: 'children', parentId: 'owner-1' }), rows);
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [independent, native, nested], unidentified: false, gap: null },
    allModels: rows, bulkRemoval: bulk,
  }) as never, h);
  expect([...bulk.selected]).toEqual(['independent', 'native']);
  expect((root.querySelector('[data-bulk-select="independent"]') as HTMLInputElement).checked).toBe(true);
  expect((root.querySelector('[data-bulk-select="native"]') as HTMLInputElement).checked).toBe(true);
  expect((root.querySelector('[data-bulk-select="nested"]') as HTMLInputElement)?.disabled).toBe(true);
  expect(root.querySelector('[data-spawned-child="nested"]')).not.toBeNull();
  (root.querySelector('[data-select-all]') as HTMLButtonElement).click();
  expect(h.onBulkSelectAll).toHaveBeenCalled();
});

test('Spawned selection rerender restores focus to the same child checkbox', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const child = {
    id: 'child-focus', name: 'Child focus', state: 'stopped', last_activity: 0, harness: 'claude-code',
    workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
    capabilities: { coordinator: false }, execution_kind: 'independent', execution_owner_id: 'child-focus',
    authority_owner_id: 'child-focus', execution_scope: 'owner-unit', native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  } as ActivityRow;
  const scope = { kind: 'children' as const, parentId: 'owner-1' };
  const active = {
    ...enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() }, scope),
    selected: new Set([child.id]),
  };
  const render = (bulkRemoval: typeof active) => renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [child], unidentified: false, gap: null },
    allModels: [child], bulkRemoval,
  }) as never, h);

  render(active);
  const selected = root.querySelector('[data-bulk-select="child-focus"]') as HTMLInputElement;
  selected.focus();
  expect(document.activeElement).toBe(selected);

  render({ ...active, selected: new Set<string>() });
  expect(document.activeElement).toBe(root.querySelector('[data-bulk-select="child-focus"]'));
});

test('direct conversation removal names the selected resident when folders are shared', () => {
  const root = document.createElement('div');
  const resident = {
    id: 'm1', name: 'Release reviewer', state: 'stopped', last_activity: 0,
    harness: 'claude-code', dir: '/home/op/shared',
  } as ModelRow;
  const removal: ListView = { editing: false, confirming: null, notify: new Set() };
  renderSession(root, 'm1', stopped({
    canRemove: true, removal, row: resident,
  }), h);
  const action = root.querySelector('[data-session-remove]') as HTMLButtonElement;
  expect(action.getAttribute('aria-label')).toBe('Remove Release reviewer');
  expect(action.title).toBe('Remove Release reviewer');

  renderSession(root, 'm1', stopped({
    canRemove: true, removal: { ...removal, confirming: 'm1' }, row: resident,
  }), h);
  expect(root.querySelector('[data-confirm-forget] h3')?.textContent).toBe('Remove Release reviewer?');

  renderSession(root, 'm1', stopped({
    canRemove: true,
    removal: { ...removal, forget: { modelId: 'm1', state: 'acknowledged', result: 'forgotten' } },
    row: resident,
  }), h);
  expect(root.querySelector('[data-session-forget]')?.textContent)
    .toBe('Removed Release reviewer. Its folder is untouched.');
});

// The red refusal on the stopped session's own screen takes the same × as the
// landing's, keyed by its ask; the grey "Removing…" before it takes none.
test('a refused removal on the session screen can be dismissed, and its pending line cannot', () => {
  const root = document.createElement('div');
  const resident = {
    id: 'm1', name: 'Dismiss me', state: 'stopped', last_activity: 0,
    harness: 'claude-code', dir: '/home/op/dismiss',
  } as ModelRow;
  const removal: ListView = { editing: false, confirming: null, notify: new Set() };
  const at = (forget: NonNullable<ListView['forget']>) => renderSession(root, 'm1', stopped({
    canRemove: true, removal: { ...removal, forget }, row: resident,
  }), h);
  at({ modelId: 'm1', state: 'pending', nonce: 'sf-1' });
  expect(root.querySelector('[data-session-forget]')?.textContent).toBe('Removing…');
  expect(root.querySelector('[data-session-forget] [data-dismiss]')).toBeNull();
  at({ modelId: 'm1', state: 'acknowledged', result: 'in-use', nonce: 'sf-1' });
  const close = root.querySelector('[data-session-forget] [data-dismiss]') as HTMLButtonElement;
  expect(close).not.toBeNull();
  close.click();
  expect(root.querySelector('[data-session-forget]')).toBeNull();
  at({ modelId: 'm1', state: 'acknowledged', result: 'in-use', nonce: 'sf-1' });
  expect(root.querySelector('[data-session-forget]')).toBeNull();
  at({ modelId: 'm1', state: 'acknowledged', result: 'in-use', nonce: 'sf-2' });
  expect(root.querySelector('[data-session-forget]')).not.toBeNull();
});

test('a session header does not draw removal or a stale confirmation without normalized eligibility', () => {
  const root = document.createElement('div');
  const removal: ListView = { editing: false, confirming: 'm1', notify: new Set() };
  renderSession(root, 'm1', running({
    dir: '/home/op/alpha', removal,
    row: { id: 'm1', state: 'running', last_activity: 0, harness: 'claude-code', dir: '/home/op/alpha' },
  }), h);
  expect(root.querySelector('[data-session-remove]')).toBeNull();
  expect(root.querySelector('[data-confirm-forget]')).toBeNull();
});

test('a successful single forget outcome is visible while its activity row is still present', () => {
  const root = document.createElement('div');
  const removal: ListView = {
    editing: false, confirming: null, notify: new Set(),
    forget: { modelId: 'm1', state: 'acknowledged', result: 'forgotten' },
  };
  renderSession(root, 'm1', stopped({
    dir: '/home/op/alpha', canRemove: true, removal,
    row: { id: 'm1', state: 'stopped', last_activity: 0, harness: 'claude-code', dir: '/home/op/alpha' },
  }), h);
  expect(root.querySelector('[data-forget-result="forgotten"]')?.textContent).toContain('Removed ');
});

test('a different model does get a fresh shell', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const shellBefore = root.firstElementChild;
  renderSession(root, 'm2', running(), h);
  expect(root.firstElementChild).not.toBe(shellBefore);
  expect(root.firstElementChild?.getAttribute('data-session')).toBe('m2');
});

test('stopped mode offers Pick up and running mode offers Stop', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  expect(root.querySelector('[data-stop]')).toBeTruthy();
  expect(root.querySelector('[data-pick-up]')).toBeNull();

  renderSession(root, 'm1', stopped(), h);
  expect(root.querySelector('[data-stop]')).toBeNull();
  const pickUp = root.querySelector('[data-pick-up]') as HTMLButtonElement;
  expect(pickUp).toBeTruthy();
  pickUp.click();
  expect(h.onResume).toHaveBeenCalledWith('m1', undefined);
});

// `handing-off` and `unreachable` are new words the app previously had no
// name for at all; before this, anything outside {running, starting} fell
// into the same bucket as `stopped` and was offered Pick up — a control the
// server refuses for both, and neither state ever got a Stop to fall back
// on. `mode` is deliberately set to the wrong answer here (`stopped`, which
// alone would draw Pick up) so this only passes if the action slot is really
// reading `stateWord` rather than the three-way mode that collapses these
// states together. Two cases in one test, deliberately: a loop over one
// `test()` throws on the first failure and would hide whichever of the two
// broke.
test.each(['handing-off', 'unreachable'] as const)(
  'a %s session offers Stop, not the Pick up the server would refuse',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), mode: 'stopped', stateWord }, h);
    expect(root.querySelector('[data-stop]')).toBeTruthy();
    expect(root.querySelector('[data-pick-up]')).toBeNull();
  },
);

// The state that had no exit at all: the server accepts a pick-up on a
// completed handoff (it asks for evidence rather than refusing), so this is
// the one row that must show Pick up and never Stop. `mode` is set to
// `running` here, the wrong answer on its own, for the same reason as above.
// Tapped and asserted, not just found: this is the row that most needs the
// exit proven to work, not merely present. Stop's own slide-to-confirm
// cannot be tapped this way — jsdom has no pointer capture — but Pick up is
// a plain button and can be.
test('a handed-off session offers Pick up, not Stop, and tapping it resumes', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', { ...running(), mode: 'running', stateWord: 'handed-off' }, h);
  expect(root.querySelector('[data-stop]')).toBeNull();
  const pickUp = root.querySelector('[data-pick-up]') as HTMLButtonElement;
  expect(pickUp).toBeTruthy();
  pickUp.click();
  expect(h.onResume).toHaveBeenCalledWith('m1', undefined);
});

// `stopped()` forces `mode` regardless of what `over` says — that is its
// whole point, a shorthand for "the stopped screen" — but `stateWord` must
// still take an explicit override, or a future `stopped({ stateWord:
// 'handed-off' })` would silently draw a plain `stopped` pill and be none
// the wiser.
test('stopped() honours an explicit stateWord override', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stateWord: 'handed-off' }), h);
  expect(root.querySelector('[data-pick-up]')).toBeTruthy();
  const pill = root.querySelector('.state-slot [data-state]');
  expect(pill?.getAttribute('data-state')).toBe('handed-off');
});

// `starting` and `running` both offer Stop, so a transition between them must
// not touch the action slot at all — the same guarantee the shell-identity
// test above proves for the whole screen, here for the control under the
// operator's thumb specifically.
test('the action slot keeps its own node across a state word that still offers the same control', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', { ...running(), stateWord: 'starting' }, h);
  const before = root.querySelector('.action-slot')!.firstElementChild;
  expect(before).toBeTruthy();

  renderSession(root, 'm1', { ...running(), stateWord: 'running' }, h);
  expect(root.querySelector('.action-slot')!.firstElementChild).toBe(before);
});

// The action slot already tells live from down; `running` and `stopped` read
// correctly from it alone and need no second label repeating the same fact.
test.each(['running', 'stopped'] as const)(
  'the state pill stays silent for a plain %s session',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), stateWord }, h);
    expect(root.querySelector('.state-slot')!.firstElementChild).toBeNull();
  },
);

// The four words the action slot's live/down split cannot tell apart on its
// own — this is the pill's whole reason to exist, and each one gets its own
// case rather than a loop so a failure on one cannot hide a failure on
// another.
test.each(['starting', 'handing-off', 'handed-off', 'unreachable'] as const)(
  'the state pill names a %s session in its own word',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), stateWord }, h);
    const pill = root.querySelector('.state-slot [data-state]');
    expect(pill?.getAttribute('data-state')).toBe(stateWord);
  },
);

// The composer is the node the flip must not rebuild, so which handler Send
// calls cannot be captured when it is built — it is read at the tap. The
// half-typed message the operator had when the stop landed becomes the prompt
// the session is picked up with.
test('Send follows the mode: chat while running, a resume prompt once stopped', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const send = root.querySelector('[data-send]') as HTMLElement;

  input.value = 'are you there';
  input.dispatchEvent(new Event('input'));
  slide(send);
  expect(h.onSend).toHaveBeenCalledWith('m1', 'are you there');

  renderSession(root, 'm1', stopped(), h);
  expect(root.querySelector('[data-send]')).toBe(send);      // the same control
  input.value = 'carry on with the resolver';
  input.dispatchEvent(new Event('input'));
  slide(send);
  expect(h.onResume).toHaveBeenCalledWith('m1', 'carry on with the resolver');
  expect(h.onSend).toHaveBeenCalledTimes(1);                 // and not a chat
});

// The control's underlying action does change with the mode (see "Send
// follows the mode" above), but its name does not: a stopped session already
// carries a Pick up button directly below the slider, naming that mode's
// action. Renaming the slider too would say the same thing twice, and the
// slider's own job — send this text — has not changed.
test('the slider keeps saying Send whether or not the session is stopped', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const send = root.querySelector('[data-send]') as HTMLElement;
  expect(send.querySelector('.slider-label')?.textContent).toBe('Send');
  expect(send.getAttribute('aria-label')).toContain('Send');

  renderSession(root, 'm1', stopped(), h);
  expect(send.querySelector('.slider-label')?.textContent).toBe('Send');
  expect(send.getAttribute('aria-label')).toContain('Send');
  const pickUp = root.querySelector('[data-pick-up]');
  expect(pickUp).toBeTruthy();          // the mode's action is named there instead

  // And back, confirming this was never mode-conditional in either direction.
  renderSession(root, 'm1', running(), h);
  expect(send.querySelector('.slider-label')?.textContent).toBe('Send');
});

// The trace says whether it is still moving — that lives on a node that
// outlives the flip, so it has to be re-set rather than rebuilt, and set back
// again on the way to running, which a one-way toggle would leave stuck. The
// composer prompt is not part of that flip: it names typing here, which is
// always a message, whether it is read live or picked up by the Pick up
// button below.
test('the mode changes the trace emphasis but not the composer prompt, both ways', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('hello'))] }), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  expect(input.placeholder.toLowerCase()).toContain('message the model');
  expect(tail.className).not.toContain('trace-tail--settled');

  renderSession(root, 'm1', stopped({ frames: [frame(1, text('hello'))] }), h);
  expect(input.placeholder.toLowerCase()).toContain('message the model');
  expect(tail.className).toContain('trace-tail--settled');

  renderSession(root, 'm1', running({ frames: [frame(1, text('hello'))] }), h);
  expect(input.placeholder.toLowerCase()).toContain('message the model');
  expect(tail.className).not.toContain('trace-tail--settled');
});

// A re-render for an incoming frame must leave the halt control the thumb is
// over exactly where it is; only a real mode change rebuilds that bar.
test('an incoming frame does not rebuild the halt control under the thumb', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('one'))] }), h);
  const stopBtn = root.querySelector('[data-stop]');
  renderSession(root, 'm1', running({ frames: [frame(1, text('one')), frame(2, text('two'))] }), h);
  expect(root.querySelector('[data-stop]')).toBe(stopBtn);
});

// ---------- a running session ----------

test('there is exactly one halt control, and it is Stop', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  expect(root.querySelector('[data-interrupt]')).toBeNull();
  const stop = root.querySelector('[data-stop]') as HTMLElement;
  expect(stop).toBeTruthy();
  expect(stop.textContent).toContain('Stop');
  // A brush of the screen must not end a resident's work: the same control
  // refuses a tap and obeys a slide.
  tapKnob(stop);
  expect(h.onStop).not.toHaveBeenCalled();
  stop.click();
  expect(h.onStop).not.toHaveBeenCalled();
  slide(stop);
  expect(h.onStop).toHaveBeenCalledWith('m1');
});

// The same guarantee for the other unretractable one. A half-typed line in a
// working resident's stdin cannot be taken back either, and Send used to be a
// 48px disc a thumb reaching for the text box could catch on its way past.
test('Send refuses a tap and obeys a slide', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  input.value = 'half a thou';
  input.dispatchEvent(new Event('input'));

  tapKnob(send);
  expect(h.onSend).not.toHaveBeenCalled();
  send.click();
  expect(h.onSend).not.toHaveBeenCalled();
  expect(input.value).toBe('half a thou');   // and the message is still there

  slide(send);
  expect(h.onSend).toHaveBeenCalledWith('m1', 'half a thou');
});

// The 4th instance of this project's signature defect: a control that
// silently does nothing observable. Send must show, from the very first
// paint, that there is nothing to send yet.
test('Send starts disabled with nothing typed, and an empty message does not fire onSend', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  expect(unavailable(send)).toBe(true);

  // Typing enables it and clearing disables it again, via the same 'input'
  // event a real keystroke fires either way.
  input.value = 'a start';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(false);
  input.value = '';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(true);

  // The full gesture, not a tap: a control that refused the tap regardless
  // would pass a weaker version of this while still sending an empty message
  // to anyone who actually slid it.
  slide(send);
  expect(h.onSend).not.toHaveBeenCalled();
  expect(unavailable(send)).toBe(true);
});

test('Send fires onSend with the typed message and clears the field', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  input.value = 'check the resolver';
  input.dispatchEvent(new Event('input'));
  slide(send);
  expect(h.onSend).toHaveBeenCalledWith('m1', 'check the resolver');
  expect(input.value).toBe('');
});

// What replaced render scraping the draft out of this node. The composer is
// the only thing that knows what is in it between renders, so it is the
// composer that says — and it has to say it on every way the value can change,
// not only on a keystroke, or the app's copy silently stops matching the
// screen and the divergence is invisible until a shell is next built.
test('the composer reports what is typed into it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'half a thou';
  input.dispatchEvent(new Event('input'));
  expect(h.onDraftChanged).toHaveBeenCalledWith('m1', 'half a thou');
});

test('the composer reports itself empty once Send has taken the message', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'check the resolver';
  input.dispatchEvent(new Event('input'));
  slide(root.querySelector('[data-send]') as HTMLElement);
  // Not merely "the field is empty": the text has to stop being a draft in the
  // app's own state too, or it comes back into the field the next time this
  // session's shell is built.
  expect(h.onDraftChanged).toHaveBeenLastCalledWith('m1', '');
});

test('the composer reports itself empty once Pick up has taken the message', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'carry on with the resolver';
  input.dispatchEvent(new Event('input'));
  (root.querySelector('[data-pick-up]') as HTMLElement).click();
  expect(h.onResume).toHaveBeenCalledWith('m1', 'carry on with the resolver');
  expect(h.onDraftChanged).toHaveBeenLastCalledWith('m1', '');
});

test('words given back after a failed delivery are reported as the draft they now are', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  renderSession(root, 'm1', running({
    chat: { text: 'are you there?', reason: 'not connected', nonce: 'n1' },
  }), h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('are you there?');
  expect(h.onDraftChanged).toHaveBeenLastCalledWith('m1', 'are you there?');
});

// A send with no link is marked undelivered inside the Send gesture itself:
// the app redraws before `onSend` returns, not later as an ack would. The
// words must still end in the field and in the draft, exactly as they do when
// an undelivered ack lands after the field was emptied.
test('a send marked undelivered before onSend returns leaves the words in the field and the draft', () => {
  const root = document.createElement('div');
  const markedAtOnce = {
    ...h,
    onSend: vi.fn((modelId: string, text: string) => {
      renderSession(root, modelId, running({ chat: { text, reason: 'try again.', nonce: 'unsent-1' } }), markedAtOnce);
    }),
  };
  renderSession(root, 'm1', running(), markedAtOnce);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'are you there?';
  input.dispatchEvent(new Event('input'));
  slide(root.querySelector('[data-send]') as HTMLElement);
  expect(markedAtOnce.onSend).toHaveBeenCalledWith('m1', 'are you there?');
  expect(input.value).toBe('are you there?');
  expect(h.onDraftChanged).toHaveBeenLastCalledWith('m1', 'are you there?');
});

// The whole point of the slice: a composer built fresh — which is what opening
// a session does — starts from what *that* session was holding, handed to it,
// rather than from whatever textarea happened to still be mounted.
test('a freshly built composer starts from the draft it is given', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ draft: 'half a thou' }), h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('half a thou');
  // And a different session's shell starts from its own, not from this one's.
  renderSession(root, 'm2', running(), h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('');
});

test('re-rendering for a new frame preserves the chat input element and its value', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const f = (n: number): Frame => frame(n, { type: 'result', subtype: 'success', result: `step ${n}` });
  renderSession(root, 'm1', running({ frames: [f(1)] }), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'half-typed message';
  input.focus();
  renderSession(root, 'm1', running({ frames: [f(1), f(2)] }), h);
  const after = root.querySelector('[data-chat]') as HTMLInputElement;
  expect(after).toBe(input);                    // the same node, not a replacement
  expect(after.value).toBe('half-typed message');
  expect(document.activeElement).toBe(after);   // on iOS, losing this dismisses the keyboard
  expect(root.textContent).toContain('step 2'); // and the tail still updated
});

// ---------- a composer that can hold more than one line ----------

// The composer used to be an <input>: single-line by definition, scrolling
// sideways rather than wrapping. Anything past the phone's width was typed
// blind. A <textarea> wraps, and starts at the same one-line height an
// <input> had so it does not claim screen it does not need yet.
test('the composer is a field that can hold more than one line', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const field = root.querySelector('[data-chat]') as HTMLElement;
  expect(field.tagName).toBe('TEXTAREA');
  expect((field as HTMLTextAreaElement).rows).toBe(1);
});

// It grows with what is typed, and stops at COMPOSER_MAX_ROWS rather than
// swallowing the whole screen — past that it scrolls within itself instead.
test('the composer grows with the text and then stops', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const field = root.querySelector('[data-chat]') as HTMLTextAreaElement;

  field.value = 'one\ntwo\nthree';
  field.dispatchEvent(new Event('input'));
  expect(field.rows).toBe(3);

  field.value = Array.from({ length: 20 }, (_, i) => `line ${i}`).join('\n');
  field.dispatchEvent(new Event('input'));
  expect(field.rows).toBe(COMPOSER_MAX_ROWS);
});

// Operator, verbatim: "the text box to chat with the agents only shows two
// lines, we have to expand it to 4" — and, choosing: "Grows to 4, then
// scrolls". The quantity is visible text lines. jsdom measures nothing, so
// this pins the typed-newline half; the wrapped half is the device story
// 'the message box grows to four lines'.
test('six typed lines show four lines of the message box, and the rest scrolls', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const field = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  field.value = Array.from({ length: 6 }, (_, i) => `line ${i + 1}`).join('\n');
  field.dispatchEvent(new Event('input'));
  expect(field.rows).toBe(4);
});

test('a stop in flight is visible, and so is each way it can end', () => {
  const withStop = (stop: StopStatus | null) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', running({ stop }), h);
    return root;
  };

  // Pending: the user pressed Stop and the server has not answered yet.
  const pending = withStop({ state: 'pending', mode: 'stop' });
  expect(pending.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('pending');
  expect(pending.textContent?.toLowerCase()).toContain('stopping');

  // Confirmed: the control plane checked the resident is gone before saying so.
  const done = withStop({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
  expect(done.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('acknowledged');
  expect(done.textContent?.toLowerCase()).toContain('stopped');

  // Failed: the kill could not be confirmed, so the model may still be running.
  const failed = withStop({ state: 'acknowledged', mode: 'stop', result: 'failed' });
  expect(failed.textContent?.toLowerCase()).toContain('may still be running');
  expect(failed.querySelector('[data-stop-status]')?.getAttribute('data-stop-result')).toBe('failed');

  // Not found: there was nothing there to stop.
  const missing = withStop({ state: 'acknowledged', mode: 'stop', result: 'not-found' });
  expect(missing.textContent?.toLowerCase()).toContain('nothing');
  expect(missing.querySelector('[data-stop-status]')?.getAttribute('data-stop-result')).toBe('not-found');

  // Never acknowledged: the absence of an ack is the kill switch being down,
  // and it must read as that rather than as a spinner that never ends.
  const silent = withStop({ state: 'unacknowledged', mode: 'stop' });
  expect(silent.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('unacknowledged');
  expect(silent.textContent?.toLowerCase()).toContain('no answer — it may still be running');

  // With no stop in play the screen says nothing about one.
  expect(withStop(null).querySelector('[data-stop-status]')).toBeNull();
});

// State is never carried by colour alone anywhere else in this app (the
// session list's filled dot vs. hollow ring is the same rule) — a failed
// stop and a confirmed one must differ by more than the CSS class a
// colour-blind reader, or a screenshot in black and white, cannot see.
test('different stop outcomes render different icons, not merely different text', () => {
  const icon = (stop: StopStatus) => {
    const r = document.createElement('div');
    renderSession(r, 'm1', running({ stop }), h);
    return (r.querySelector('.statusbanner svg') as SVGElement).innerHTML;
  };
  const marks = [
    icon({ state: 'acknowledged', mode: 'stop', result: 'stopped' }),
    icon({ state: 'acknowledged', mode: 'stop', result: 'failed' }),
    icon({ state: 'unacknowledged', mode: 'stop' }),
    icon({ state: 'pending', mode: 'stop' }),
  ];
  expect(new Set(marks).size).toBe(4); // four outcomes, four distinct marks
});

// ---------- a stopped session ----------

test('it says plainly that nothing is running', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stop: { state: 'acknowledged', mode: 'stop', result: 'stopped' } }), h);
  const banner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(banner.textContent).toContain('Stopped');
});

test('the composer stays live, and sending picks the session back up', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  expect(input.disabled).toBe(false);
  expect(input.placeholder.toLowerCase()).toContain('message the model');
  input.value = 'carry on with the resolver';
  // A real keystroke fires 'input'; a plain assignment from a test does not.
  input.dispatchEvent(new Event('input'));
  slide(root.querySelector('[data-send]') as HTMLElement);
  expect(h.onResume).toHaveBeenCalledWith('m1', 'carry on with the resolver');
});

test('Send starts disabled with nothing typed, and an empty message does not fire a resume', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  expect(unavailable(send)).toBe(true);

  input.value = 'a start';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(false);
  input.value = '';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(true);

  slide(send);
  expect(h.onResume).not.toHaveBeenCalled();
  expect(unavailable(send)).toBe(true);
});

// The most repeated defect in this codebase: a control that silently does
// nothing observable. Pick up must say something the moment it is tapped,
// not just once an eventual success arrives.
test('picking it up shows "picking it up" immediately, before any answer', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'pending' } }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.textContent).toContain('Picking it up');
});

// Every outcome the control plane can send must read as its own sentence,
// not a generic status word — handing-off, in-use and unreachable in
// particular are different, actionable facts.
test('each resume outcome is spelled out, not collapsed into one message', () => {
  const outcomes: Record<string, string> = {
    resumed: 'Resumed.',
    'not-found': 'This session no longer exists.',
    'already-running': 'Already running.',
    starting: 'Already starting.',
    'handing-off': 'Handing off to a terminal. Wait, then try again.',
    'in-use': 'Open in a terminal. Close it there, then try again.',
    'no-session': 'Nothing to pick up — it never started.',
    unreachable: 'Stop it first, then pick it up.',
    failed: 'Couldn’t pick it up. Try again.',
  };
  for (const [result, snippet] of Object.entries(outcomes)) {
    const root = document.createElement('div');
    renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result } }), h);
    const banner = root.querySelector('[data-resume-status]') as HTMLElement;
    expect(banner.getAttribute('data-resume-result')).toBe(result);
    expect(banner.textContent).toContain(snippet);
  }
});

test('the resume banner carries a distinct icon per outcome, not colour alone', () => {
  const icons = new Set<string>();
  const cases: ResumeStatus[] = [
    { state: 'pending' },
    { state: 'unacknowledged' },
    { state: 'acknowledged', result: 'resumed' },
    { state: 'acknowledged', result: 'failed' },
  ];
  for (const resume of cases) {
    const root = document.createElement('div');
    renderSession(root, 'm1', stopped({ resume }), h);
    const banner = root.querySelector('[data-resume-status]') as HTMLElement;
    icons.add(banner.querySelector('svg')!.innerHTML);
  }
  expect(icons.size).toBe(4);
});

// "Resumed" arrives while the screen is still the stopped one — that is where
// the operator is looking, and it used to vanish with the screen that asked
// for it.
test('a successful resume is confirmed on the screen that asked for it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result: 'resumed' } }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.getAttribute('data-resume-result')).toBe('resumed');
  expect(banner.textContent).toContain('Resumed');
});

test('a successful resume stays visible while activity still says starting', () => {
  const root = document.createElement('div');
  // The app maps `starting` to the interactive running shell mode, but the
  // server's state word has not yet confirmed that the harness is running.
  renderSession(root, 'm1', running({
    stateWord: 'starting',
    resume: { state: 'acknowledged', result: 'resumed' },
  }), h);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();
});

// The view receives an ack event and activity independently, so a current
// Running row may predate the ack. The model retires the receipt only when a
// later valid models snapshot arrives; the view faithfully draws what it is
// handed in either state.
test('a successful resume stays shown when the current row already says running', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ resume: { state: 'acknowledged', result: 'resumed' } }), h);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();
});

// The renderer does not infer receipt retirement from a state word. If an
// acknowledged result is still held by the app model, draw it even while the
// row is unreachable; the next valid snapshot owns retirement.
test('a held successful resume status is rendered in unreachable mode', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result: 'resumed' } }), h);
  expect(root.querySelector('[data-resume-status]')).toBeTruthy();

  renderSession(root, 'm1', {
    ...running(), mode: 'unreachable', stateWord: 'unreachable',
    resume: { state: 'acknowledged', result: 'resumed' },
  }, h);
  expect(root.querySelector('[data-resume-status]')).toBeTruthy();
});

// Retiring the successful case must not retire the ones the operator still has
// to wait on or act on — a resume in flight, one the server never answered,
// and every refusal — whichever mode the screen happens to be in.
test('a resume still in flight or refused is shown in either mode', () => {
  const unfinished: ResumeStatus[] = [
    { state: 'pending' },
    { state: 'unacknowledged' },
    { state: 'acknowledged', result: 'failed' },
    { state: 'acknowledged', result: 'handing-off' },
    { state: 'acknowledged', result: 'in-use' },
    { state: 'acknowledged', result: 'unreachable' },
    { state: 'acknowledged', result: 'no-session' },
    { state: 'acknowledged', result: 'not-found' },
    { state: 'acknowledged', result: 'already-running' },
    { state: 'acknowledged', result: 'starting' },
  ];
  for (const resume of unfinished) {
    for (const state of [running({ resume }), stopped({ resume })]) {
      const root = document.createElement('div');
      renderSession(root, 'm1', state, h);
      const banner = root.querySelector('[data-resume-status]');
      expect(banner, `${state.mode}: ${resume.state}/${resume.result ?? '-'}`).toBeTruthy();
    }
  }
});

// A double-tap must not mint two nonces and send two signed frames: both
// ways of asking for a resume are disabled while one is in flight.
test('Pick up and Send are disabled while a resume is pending', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'pending' } }), h);
  const pickUp = root.querySelector('[data-pick-up]') as HTMLButtonElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  expect(pickUp.disabled).toBe(true);
  expect(unavailable(send)).toBe(true);

  pickUp.click();
  expect(h.onResume).not.toHaveBeenCalled();

  // With something typed, Send would otherwise be available — the resume in
  // flight is the reason it is not, and a full gesture is what proves the
  // refusal reaches the path that fires.
  input.value = 'and again';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(true);
  slide(send);
  expect(h.onResume).not.toHaveBeenCalled();

  // Settled: re-enabled.
  renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result: 'failed' } }), h);
  expect((root.querySelector('[data-pick-up]') as HTMLButtonElement).disabled).toBe(false);
});

// Pick up must clear the field the same way Send already does — text just
// handed to onResume must not linger as if it were never sent.
test('Pick up clears the composer after it fires', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'carry on';
  input.dispatchEvent(new Event('input'));
  (root.querySelector('[data-pick-up]') as HTMLElement).click();
  expect(h.onResume).toHaveBeenCalledWith('m1', 'carry on');
  expect(input.value).toBe('');
});

// Send already collapses a grown box back to one row when it clears the
// field (session.ts's send handler calls growToFit after clearing); Pick up
// clears the same field the same way, so it must do the same collapse — a
// box left tall and empty until the next keystroke is the regression this
// guards against.
test('Pick up collapses a grown composer back to one row, the same way Send does', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'one\ntwo\nthree';
  input.dispatchEvent(new Event('input'));
  expect(input.rows).toBe(3);

  (root.querySelector('[data-pick-up]') as HTMLElement).click();
  expect(h.onResume).toHaveBeenCalledWith('m1', 'one\ntwo\nthree');
  expect(input.value).toBe('');
  expect(input.rows).toBe(1);
});

// A draft handed in at the moment app.ts opens this model — read off whatever
// composer was on screen a moment ago — must appear in the freshly built one.
test('an initial draft appears in a freshly built composer', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ draft: 'half a thou' }), h);
  expect((root.querySelector('[data-chat]') as HTMLInputElement).value).toBe('half a thou');
});

// The defect the operator's phone would actually hit: launch a session, type
// straight away, and a chat sent before the resident's shim has dialled back
// in comes back refused. Before this, the composer had already cleared the
// text at the moment of sending — so the refusal took the operator's words
// with it, and the only surviving copy sat in the undelivered bubble, not
// somewhere they could act on it.
test('an undelivered send restores the text to the composer, not just the failed-delivery bubble', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  expect(input.value).toBe(''); // the ordinary post-send state this bug starts from

  renderSession(root, 'm1', running({ chat: { text: 'are you there?', reason: 'resident m1 is not connected', nonce: 'n1' } }), h);
  expect(input.value).toBe('are you there?');
  // Restored the same way a keystroke would leave it: available to send again.
  expect(root.querySelector('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
});

// Restored once, not on every render this same failure is still sitting in
// state: a field the operator has since emptied on purpose — to type nothing,
// or something else — must not be refilled behind their thumb by a status
// that has not actually changed.
test('a restored draft is not refilled after the operator empties it again', () => {
  const root = document.createElement('div');
  const chat = { text: 'are you there?', reason: 'resident m1 is not connected', nonce: 'n1' };
  renderSession(root, 'm1', running({ chat }), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  expect(input.value).toBe('are you there?');

  input.value = '';
  input.dispatchEvent(new Event('input'));
  renderSession(root, 'm1', running({ chat }), h); // same failure, another render
  expect(input.value).toBe('');
});

// A draft already in progress for a different message must not be clobbered
// by an older refusal's text landing after the operator has moved on.
test('a restored draft never overwrites text the operator is already typing', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'something else entirely';
  input.dispatchEvent(new Event('input'));

  renderSession(root, 'm1', running({ chat: { text: 'are you there?', reason: 'not connected', nonce: 'n1' } }), h);
  expect(input.value).toBe('something else entirely');
});

// The bug: a freshly opened stopped model has no cached frames yet (its
// subscription's history has not arrived), and "stopped here · just now"
// fabricated a timestamp from the render's own clock rather than saying
// anything true about the model. last_activity — the row's own field,
// already known to app.ts — is the truthful fallback.
test('"stopped here" uses the row\'s own time, not a fabricated "now", when there is no trace yet', () => {
  const NOW = 1_700_000_000_000;
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stoppedAt: NOW - 5 * 60_000 }), h, NOW);
  const divider = root.querySelector('.gapmark .eyebrow') as HTMLElement;
  expect(divider.textContent).toContain('stopped here');
  expect(divider.textContent).toContain('5 minutes ago');
  expect(divider.textContent).not.toContain('just now');
});

// With no trace and no last_activity at all, there is nothing true to say
// about when — so nothing is said, rather than falling back to "just now".
test('there is no "stopped here" divider at all when neither a trace nor a row time is known', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped(), h);
  expect((root.querySelector('.trace-tail') as HTMLElement).querySelector('.eyebrow')).toBeNull();
});

// A running session is not settled history, whatever the row last said.
test('a running session shows no "stopped here" divider', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ stoppedAt: 1_700_000_000_000 }), h, 1_700_000_000_000);
  expect((root.querySelector('.trace-tail') as HTMLElement).querySelector('.eyebrow')).toBeNull();
});

test('a rerender does not yank the scroll position away from settled history', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, { type: 'result', subtype: 'success', result: `step ${n}` });
  renderSession(root, 'm1', stopped({ frames: [f(1), f(2)] }), h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  tail.scrollTop = 100; // scrolled well away from the bottom (900-100-300=500 > 8)

  renderSession(root, 'm1', stopped({ frames: [f(1), f(2), f(3)] }), h);
  expect(tail.scrollTop).toBe(100);
});

// ---------- the trace, in either mode ----------

test('a user message and a model message are distinguishable', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [
    frame(1, text('check the resolver', 'user')),
    frame(2, text('reading it now')),
  ] }), h);
  const user = root.querySelector('[data-role="user"]') as HTMLElement;
  const model = root.querySelector('[data-role="assistant"]') as HTMLElement;
  expect(user).toBeTruthy();
  expect(model).toBeTruthy();
  // Distinguished by structure, not only by a colour a screenshot would show.
  expect(user.className).not.toBe(model.className);
});

// The timestamp is built from local wall-clock components rather than an
// epoch constant, so the round trip through clockTime() is exact regardless
// of which zone the runner is in.
test('a message row shows its time of day', () => {
  const root = document.createElement('div');
  const ts = new Date(2026, 0, 1, 9, 38).getTime();
  renderSession(root, 'm1', running({ frames: [frame(1, text('reading it now'), ts)] }), h);
  const label = root.querySelector('[data-role="assistant"] .tlabel') as HTMLElement;
  expect(label.textContent).toBe('Model · 09:38');
});

test('a tool use renders as a summary line whose detail is behind a disclosure', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, bash)] }), h);
  const d = root.querySelector('details[data-tool="Bash"]') as HTMLDetailsElement;
  expect(d).toBeTruthy();
  expect(d.open).toBe(false);
  expect(d.querySelector('summary')!.textContent).toBe('Bash: cargo test');
  expect(d.querySelector('pre')!.textContent).toContain('cargo test');
});

// What has to survive any change to the card: an operator deciding whether
// to grant authority must be able to read what is actually being asked, not
// just that something is pending. A row that shows only the tool name and
// hides the command is the same failure a blank tool call once was.
//
// The card's own behaviour is tested in test/views/approval.test.ts, against
// the function that builds it. What is tested here is everything the trace
// around it decides: whose session it is on, whether that session can still
// receive an answer, and whether the trace already carries an outcome for it.
const approvalRequest = {
  type: 'tunel', subtype: 'approval_request', request_id: 'req-1', tool_name: 'Bash',
  display_name: 'Bash', description: 'Say hi', reason: 'rule',
  card: { card: 'permission', input: { command: 'echo hi' } }, suggestions: [],
};

test('a pending approval request shows the tool and what it would run', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, approvalRequest)] }), h);
  const d = root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement;
  expect(d).toBeTruthy();
  // The visible summary line, not the disclosure's hidden detail — a
  // fixture whose only string field happened to leak through the raw JSON
  // dump would pass this test for the wrong reason.
  const summary = d.querySelector('summary')!.textContent!;
  expect(summary).toContain('Bash');
  expect(summary).toContain('echo hi');
});

test('a resolved approval shows the outcome and the reply it carried', () => {
  const root = document.createElement('div');
  const resolved = { type: 'tunel', subtype: 'approval_resolved', request_id: 'req-1', outcome: 'answered', reply: 'Spaces' };
  renderSession(root, 'm1', running({ frames: [frame(1, resolved)] }), h);
  const row = root.querySelector('[data-approval-resolved="req-1"]') as HTMLElement;
  expect(row).toBeTruthy();
  expect(row.textContent).toContain('answered');
  expect(row.textContent).toContain('Spaces');
});

const approvalResolved = {
  type: 'tunel', subtype: 'approval_resolved', request_id: 'req-1', outcome: 'allowed',
};

const questionRequest = {
  type: 'tunel', subtype: 'approval_request', request_id: 'req-q', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Formatting', question: 'Tabs or spaces?', multi_select: true,
      options: [{ label: 'Tabs' }, { label: 'Spaces' }],
    }],
  },
  suggestions: [],
};

test('a card in the trace answers for the session it is drawn on', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, approvalRequest)] }), h);
  (root.querySelector('[data-approve]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1', { decision: 'allow' });
});

// `drop_pending_approvals` removes a dead resident's requests without writing
// an outcome for them, so this card stays pending on the phone forever. Live
// controls on it would be wired to a request the control plane has already
// forgotten.
test('a card whose session is no longer running offers nothing to tap', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ frames: [frame(1, approvalRequest)] }), h);
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-decline]')).toBeNull();
  expect(root.querySelector('[data-approval-closed]')).toBeTruthy();
});

// The outcome record arrives *after* the card in the same trace, so the row
// cannot be drawn from its own item alone.
test('an outcome further down the trace retires the card that asked', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, approvalRequest), frame(2, approvalResolved)] }), h);
  expect(root.querySelector('[data-approval="req-1"]')).toBeTruthy();
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-approval-resolved="req-1"]')).toBeTruthy();
});

// Whether a rule was on offer is a fact about the *card*, not about the
// outcome: `suggestion_applied: false` is the same bytes for an allow whose
// rule the server dropped and for a plain Allow on a card that never offered
// one. So the tail has to read the request to know, and these two go through
// `renderSession` rather than the row builder for exactly that reason — the
// wiring between them is the thing that can be inert.
const offeringRequest = {
  ...approvalRequest,
  suggestions: [{ type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] }],
};
const allowedNoRule = {
  type: 'tunel', subtype: 'approval_resolved', request_id: 'req-1', outcome: 'allowed',
  suggestion_applied: false,
};

test('an allow that dropped the rule the card offered says so in the trace', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1',
    running({ frames: [frame(1, offeringRequest), frame(2, allowedNoRule)] }), h);
  const row = root.querySelector('[data-approval-resolved="req-1"]') as HTMLElement;
  expect(row.querySelector('[data-suggestion-applied]')?.textContent)
    .toBe('the rule was not saved');
});

// The common case, and the reason the card has to be consulted: both permission
// requests this project has seen from a real harness on a phone carried no
// offers, and a plain Allow on one of those records the same `false`. A line
// here would be on nearly every allowed card, naming a rule nobody asked for.
test('an allow on a card that offered no rule says nothing about rules', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1',
    running({ frames: [frame(1, approvalRequest), frame(2, allowedNoRule)] }), h);
  const row = root.querySelector('[data-approval-resolved="req-1"]') as HTMLElement;
  expect(row.querySelector('[data-suggestion-applied]')).toBeNull();
  expect(row.textContent).not.toMatch(/rule/i);
});

// The same thing, arriving rather than already there — the only way it ever
// actually happens, and the one record that changes a row further up the tail
// instead of only adding one at the bottom. A record arriving normally appends
// its own row and leaves everything above it standing, which for this record
// would leave the card that asked still offering buttons for a request the
// harness has already resolved.
test('an outcome arriving retires the card above it, which was already drawn', () => {
  const root = document.createElement('div');
  const asked = frame(1, approvalRequest);
  renderSession(root, 'm1', running({ frames: [asked] }), h);
  expect(root.querySelector('[data-approve]')).toBeTruthy();

  renderSession(root, 'm1', running({ frames: [asked, frame(2, approvalResolved)] }), h);

  expect(root.querySelector('[data-approval-resolved="req-1"]')).toBeTruthy();
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-decline]')).toBeNull();
});

test('what the server said about a decision shows on the card it answered', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({
    frames: [frame(1, approvalRequest)],
    approvals: new Map([['req-1', { requestId: 'req-1', state: 'acknowledged' as const, result: 'undelivered' }]]),
  }), h);
  const banner = root.querySelector('[data-approval="req-1"] [data-approval-status]') as HTMLElement;
  expect(banner.getAttribute('data-approval-result')).toBe('undelivered');
  // Still answerable: undelivered means the harness did not take it, not that
  // there is nothing left to take it.
  expect((root.querySelector('[data-approve]') as HTMLButtonElement).disabled).toBe(false);
});

// A choice held only on the DOM node it was made on is destroyed whenever the
// tail is drawn in full — the same class of defect as a redraw eating what the
// user is typing. Choosing several options takes several taps over several
// seconds, which is plenty of time for one of those redraws.
//
// Triggered with a gap opening, which is one. A record arriving is *not*: it
// appends its row and leaves this card's node alone, so it cannot reach the
// rescue this test is about — and asserting through it would be asserting
// nothing, since an untouched button keeps its own `aria-pressed` whether the
// rescue works or not. The frames array is shared for the same reason: a fresh
// `Frame` object for a sequence already drawn is something `TraceCache` cannot
// hand the view, and reaching a redraw that way would be reaching it through a
// trigger production does not have.
test('a multi-select choice survives the tail being drawn in full under it', () => {
  const root = document.createElement('div');
  const frames = [frame(1, questionRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-option="Spaces"]') as HTMLButtonElement).click();

  renderSession(root, 'm1', running({ frames, gap: { count: 18 } }), h);

  expect(root.querySelector('[data-option="Spaces"]')!.getAttribute('aria-pressed')).toBe('true');
  (root.querySelector('[data-answer]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-q', { decision: 'answer', reply: 'Spaces' });
});

const twoQuestionRequest = {
  type: 'tunel', subtype: 'approval_request', request_id: 'req-2q', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [
      { header: 'Deploy', question: 'Ship the binaries?', options: [{ label: 'Yes' }, { label: 'No' }] },
      { header: 'App', question: 'Ship the app bundle?', options: [{ label: 'Yes' }, { label: 'No' }] },
    ],
  },
  suggestions: [],
};

// The rescue reads `data-option-key`, not the visible label. Two questions on
// one card can offer the same words, and a choice put back under the wrong
// question is an answer the operator never gave. Reached through a gap
// opening, for the reasons on the test above.
test('a rescued choice comes back under the question it was made under', () => {
  const root = document.createElement('div');
  const frames = [frame(1, twoQuestionRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-option-key="1:Yes"]') as HTMLButtonElement).click();

  renderSession(root, 'm1', running({ frames, gap: { count: 18 } }), h);

  expect(root.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(root.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  (root.querySelector('[data-answer]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-2q', { decision: 'answer', reply: 'Yes' });
});

// ---------- the tail is drawn only when what it draws has moved ----------
//
// A single question taking a single answer submits on the tap itself: there is
// no select-then-confirm step, so a rebuild landing between the finger going
// down and the click firing takes the button out from under it and the answer
// is lost with no feedback at all. That happened on a phone, to an activity
// map that arrived four seconds after the card.
//
// jsdom has no pointer capture, so no test here can hold a gesture open across
// a render. Node identity is the honest proxy: the button the finger is on has
// to still be the same object. Every one of these renders passes a *fresh
// array over the same frame objects*, which is what the app does — the trace
// cache hands out `.slice()` of a ring whose frames it never mutates.
const singleQuestionRequest = {
  type: 'tunel', subtype: 'approval_request', request_id: 'req-1q', tool_name: 'AskUserQuestion',
  display_name: 'Question',
  card: {
    card: 'question',
    questions: [{
      header: 'Formatting', question: 'Tabs or spaces?',
      options: [{ label: 'Tabs' }, { label: 'Spaces' }],
    }],
  },
  suggestions: [],
};
const cardFrames: Frame[] = [frame(1, singleQuestionRequest)];
/** The row the activity map moves, and nothing the trace draws: the folder and
 *  the resident's last_activity. */
const mapped = (over: Partial<SessionState> = {}): SessionState =>
  running({ frames: cardFrames.slice(), dir: '/home/op/work', stoppedAt: 1_000, ...over });

test('an activity map leaves the option button it lands on the same node, still answerable', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]') as HTMLButtonElement;

  // What a `models` frame changes on this screen: the state pill and the
  // action bar read it, the trace does not.
  renderSession(root, 'm1', mapped({ stoppedAt: 4_000 }), h);

  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

// The other half, and the one that stops the first from being satisfied by a
// tail that never redraws at all: everything the tail does draw still has to
// put a new row on the screen.
//
// This used to assert the opposite of the identity check below — that the
// option button was a *different* node afterwards — because a record arriving
// rebuilt every row, and the replacement was the only observable proof that
// the tail had redrawn at all. A record now appends its own row and leaves the
// rest alone, so the row count is what says the redraw happened, and node
// identity says the cost of it did not fall on rows nobody changed.
test('a record arriving on the trace adds its row and leaves the rows above it standing', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]') as HTMLButtonElement;
  const rowsBefore = root.querySelectorAll('[data-tail] > [data-key]').length;

  renderSession(root, 'm1', mapped({ frames: [...cardFrames, frame(2, text('still going'))] }), h);

  expect(root.textContent).toContain('still going');
  expect(root.querySelectorAll('[data-tail] > [data-key]').length).toBe(rowsBefore + 1);

  // Not merely still present: still the same node, and still wired. A card
  // rebuilt underneath a finger already down on it takes the tap with it, and
  // a single-select question submits on that tap with no confirm step to
  // retry from.
  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

// The trace cache is a ring with a capacity, and a full one evicts from the
// front as it appends to the back — so the count can stay put while every row
// under it moves. That is not a rare shape: it is what every arriving record
// looks like once a live session has filled the ring, which is any
// conversation long enough to be worth scrolling back through.
//
// This used to assert that the surviving card was a *different* node
// afterwards, pinning a full rebuild as the answer to an eviction. Paying the
// whole conversation once per record was the defect, not the mechanism: the
// row that fell off the front and the row that arrived at the back are the two
// that moved, and the rows between them are the ones the reader is looking at.
test('a frame evicted from the front costs the two ends and leaves the rest standing', () => {
  const root = document.createElement('div');
  const oldest = frame(1, text('the oldest thing here'));
  const card = frame(2, singleQuestionRequest);
  renderSession(root, 'm1', mapped({ frames: [oldest, card] }), h);
  const before = root.querySelector('[data-option="Spaces"]') as HTMLButtonElement;
  expect(root.textContent).toContain('the oldest thing here');

  renderSession(root, 'm1', mapped({ frames: [card, frame(3, text('the newest thing here'))] }), h);

  expect(root.textContent).not.toContain('the oldest thing here');
  expect(root.textContent).toContain('the newest thing here');
  // Both ends moved and the middle did not — asserted through node identity
  // and then through the handler, because a card can survive as a node and
  // still have been rebuilt into something inert.
  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

// The other end of the same question. Backfill splices a record into the
// *middle*, so the frames that survive no longer sit in the order they were
// drawn — and a splice of the two ends would leave the trace reading out of
// order with nothing on screen saying so. This is the case the full rebuild is
// kept for.
test('a record backfilled into the middle draws the tail in full', () => {
  const root = document.createElement('div');
  const oldest = frame(1, text('the oldest thing here'));
  const card = frame(3, singleQuestionRequest);
  renderSession(root, 'm1', mapped({ frames: [oldest, card] }), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({
    frames: [oldest, frame(2, text('a record from the gap')), card],
  }), h);

  expect(root.textContent).toContain('a record from the gap');
  expect(root.querySelector('[data-option="Spaces"]')).not.toBe(before);
});

test("the server's answer about a decision rebuilds the card it answered", () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({
    approvals: new Map([['req-1q', { requestId: 'req-1q', state: 'acknowledged' as const, result: 'undelivered' }]]),
  }), h);

  expect(root.querySelector('[data-option="Spaces"]')).not.toBe(before);
  const banner = root.querySelector('[data-approval="req-1q"] [data-approval-status]') as HTMLElement;
  expect(banner.getAttribute('data-approval-result')).toBe('undelivered');
});

test('the session state word rebuilds the tail, so a card stops offering what cannot reach', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  expect(root.querySelector('[data-option="Spaces"]')).toBeTruthy();

  renderSession(root, 'm1', mapped({ mode: 'unreachable', stateWord: 'unreachable' }), h);

  expect(root.querySelector('[data-option="Spaces"]')).toBeNull();
  expect(root.querySelector('[data-approval-closed]')).toBeTruthy();
});

test('a gap opening rebuilds the tail', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({ gap: { count: 3 } }), h);

  expect(root.querySelector('[data-option="Spaces"]')).not.toBe(before);
  expect(root.querySelector('.gapmark button')!.textContent).toBe('Show 3 earlier');
});

test('a message coming back undelivered rebuilds the tail', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({ chat: { text: 'ship it', reason: 'not connected', nonce: 'n1' } }), h);

  expect(root.querySelector('[data-option="Spaces"]')).not.toBe(before);
  expect(root.querySelector('[data-chat-status="undelivered"]')!.textContent).toContain('ship it');
});

// The one row in the tail that goes stale on its own, with nothing arriving to
// say so: "stopped here · 8 minutes ago" is written from the render's clock.
test('the stopped divider is redrawn as its relative time moves on', () => {
  const root = document.createElement('div');
  const t0 = 1_700_000_000_000;
  const settled = (): SessionState => stopped({ frames: [], stoppedAt: t0 });
  renderSession(root, 'm1', settled(), h, t0 + 1_000);
  expect(root.querySelector('.trace-tail .eyebrow')!.textContent).toBe('stopped here · just now');

  renderSession(root, 'm1', settled(), h, t0 + 90_000);

  expect(root.querySelector('.trace-tail .eyebrow')!.textContent).toBe('stopped here · 1 minute ago');
});

// `unreachable` is the state where answering is not merely useless but
// actively wrong — the request is still pending and a decision sent into a
// missing shim is recorded as resolved without reaching the harness. The
// session screen has to pass the word through for the card to say so; a
// boolean cannot carry the difference.
test('an unreachable session offers no decision and does not claim the question is gone', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({
    stateWord: 'unreachable', frames: [frame(1, approvalRequest)],
  }), h);
  expect(root.querySelector('[data-approve]')).toBeNull();
  const said = root.querySelector('[data-approval-closed]')!.textContent!;
  expect(said).toBe('Session unreachable. Stop it to cancel this question.');
  expect(said).not.toMatch(/ended/i);
});

// The same transition as it actually happens: the shim goes while the trace is
// still moving, so the word changes on the render that also delivers a record.
// A record arriving normally appends its own row and leaves everything above it
// standing, and every card above reads this word — so a card would go on
// offering a decision that is now recorded as resolved without reaching the
// harness. `unreachable` rather than `stopped` deliberately: `stopped` also
// draws the "stopped here" divider, so it would be caught by the divider
// changing whether or not the word itself was ever looked at.
test('a session going unreachable under a new record retires the card above it', () => {
  const root = document.createElement('div');
  const asked = frame(1, approvalRequest);
  renderSession(root, 'm1', running({ frames: [asked] }), h);
  expect(root.querySelector('[data-approve]')).toBeTruthy();

  renderSession(root, 'm1', running({
    stateWord: 'unreachable', frames: [asked, frame(2, text('last thing it said'))],
  }), h);

  expect(root.textContent).toContain('last thing it said');
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-approval-closed]')!.textContent)
    .toBe('Session unreachable. Stop it to cancel this question.');
});

// The server's answer about a decision this device sent lands as a banner on
// the card, which is a row further up than whatever record arrives with it —
// and the resident answering is exactly what produces both at once.
test('the server\'s word on a decision reaches the card even as a record arrives', () => {
  const root = document.createElement('div');
  const asked = frame(1, approvalRequest);
  renderSession(root, 'm1', running({ frames: [asked] }), h);
  expect(root.querySelector('[data-approval="req-1"] [data-approval-status]')).toBeNull();

  renderSession(root, 'm1', running({
    frames: [asked, frame(2, text('carrying on'))],
    approvals: new Map([['req-1', { requestId: 'req-1', state: 'acknowledged' as const, result: 'undelivered' }]]),
  }), h);

  expect(root.textContent).toContain('carrying on');
  expect(root.querySelector('[data-approval="req-1"] [data-approval-status]')).toBeTruthy();
});

// The divider closes the tail and carries a relative clock, so it re-words
// itself as time passes — under a record arriving in the same render, it has
// to be redrawn rather than left saying what it said a minute ago.
test('the stopped-here divider is redrawn when a record arrives beside it', () => {
  const root = document.createElement('div');
  const held = [frame(1, text('first'), 1_000)];
  renderSession(root, 'm1', stopped({ frames: held, stoppedAt: 1_000 }), h, 91_000);
  expect(root.querySelector('.gapmark .eyebrow')!.textContent).toContain('1 minute ago');

  renderSession(root, 'm1', stopped({ frames: [...held, frame(2, text('one last line'), 1_000)] }), h, 5_401_000);

  expect(root.textContent).toContain('one last line');
  expect(root.querySelector('.gapmark .eyebrow')!.textContent).toContain('1 hour ago');
});

// A card opens expanded, so carrying only the open state across a full draw
// would spring a card the reader folded back open. Reached through a gap
// opening: a record arriving appends and leaves this node alone, so it cannot
// reach the carry at all.
test('a folded card stays folded when the tail is drawn in full under it', () => {
  const root = document.createElement('div');
  const frames = [frame(1, approvalRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  const card = root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement;
  expect(card.open).toBe(true);
  card.open = false;

  renderSession(root, 'm1', running({ frames, gap: { count: 18 } }), h);

  expect((root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement).open).toBe(false);
});

// The other half, and the one a live session actually runs: the record simply
// arrives. The frames array is shared, because that is what the cache hands the
// view — `TraceCache.append` returns early on a sequence it already holds, so
// the frame already drawn is the same object next time. The card is then never
// touched, and a fold is kept by nothing having happened to it rather than by
// being carried.
test('a folded card stays folded when the next record arrives', () => {
  const root = document.createElement('div');
  const frames = [frame(1, approvalRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  const card = root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement;
  card.open = false;

  renderSession(root, 'm1', running({ frames: [...frames, frame(2, text('still going'))] }), h);

  expect(root.textContent).toContain('still going');
  expect(root.querySelector('[data-approval="req-1"]')).toBe(card);
  expect(card.open).toBe(false);
});

// On a live session, records arrive continuously — without this, a tool
// disclosure could never be held open long enough to read. It used to be that
// every incoming record rebuilt the tail and the open state had to be carried;
// now the record appends and the node is left alone. Shared frames, so this is
// the path a live session takes rather than a redraw reached through a frame
// object the cache cannot produce.
test('an expanded tool disclosure survives a new record arriving', () => {
  const root = document.createElement('div');
  const frames = [frame(1, bash)];
  renderSession(root, 'm1', running({ frames }), h);
  const disclosure = root.querySelector('details[data-tool]') as HTMLDetailsElement;
  disclosure.open = true;

  renderSession(root, 'm1', running({ frames: [...frames, frame(2, text('still going'))] }), h);

  expect(root.textContent).toContain('still going');
  expect(root.querySelector('details[data-tool]')).toBe(disclosure);
  expect(disclosure.open).toBe(true);
});

const toolFrame = (n: number, name: string): Frame =>
  frame(n, { type: 'assistant', message: { content: [{ type: 'tool_use', name, input: { command: 'ls' } }] } });

// Two independent cases, not a loop over one `test()`: a loop throws on the
// first failing iteration, so a `running` failure would silently skip
// `stopped` in that run — the same defect this codebase's own comments warn
// about for a shared mock across loop iterations, just for control flow
// instead of mock state.
test.each(['running', 'stopped'] as const)(
  'an expanded tool disclosure survives the tail being drawn in full, in %s mode',
  (mode) => {
    const root = document.createElement('div');
    const frames = [toolFrame(1, 'Bash')];
    renderSession(root, 'm1', { ...running(), mode, frames }, h);
    (root.querySelector('[data-tool="Bash"]') as HTMLDetailsElement).open = true;

    // A gap opening, which redraws every row in either mode — not a record
    // arriving, which appends and would leave the disclosure untouched, and so
    // would assert nothing about the carry this test is named for.
    renderSession(root, 'm1', { ...running(), mode, frames, gap: { count: 18 } }, h);
    expect((root.querySelector('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);
  },
);

test('a gap marker appearing does not move which disclosure is open', () => {
  const root = document.createElement('div');
  const frames = [toolFrame(1, 'Bash'), toolFrame(2, 'Read')];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-tool="Read"]') as HTMLDetailsElement).open = true;

  // The marker is prepended to the tail, so every positional index shifts by
  // one — which is exactly how the wrong row used to be restored.
  renderSession(root, 'm1', running({ frames, gap: { count: 18 } }), h);
  expect((root.querySelector('[data-tool="Read"]') as HTMLDetailsElement).open).toBe(true);
  expect((root.querySelector('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(false);
});

test('an assistant message renders as a text row, not as JSON', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('on it'))] }), h);
  const row = root.querySelector('[data-role="assistant"]') as HTMLElement;
  expect(row.textContent).toContain('on it');
  expect(root.textContent).not.toContain('"type"');
});

test('a result record renders as a result row', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { type: 'result', subtype: 'success', result: 'finished' })] }), h);
  expect((root.querySelector('[data-result]') as HTMLElement).textContent).toContain('finished');
});

test('an unrecognised record renders as a visible raw row', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { type: 'brand_new_kind', n: 1 })] }), h);
  const rawRow = root.querySelector('[data-raw]') as HTMLElement;
  expect(rawRow).toBeTruthy();
  expect(rawRow.textContent).toContain('brand_new_kind');
});

test('a record too large to send renders as a marked note at its own position', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [
    frame(1, { type: 'result', subtype: 'success', result: 'step 1' }),
    frame(2, {
      text: 'this record is 204830 bytes, too large to send to the phone in one piece; it is unchanged in the trace on the server',
      omitted_bytes: 204830,
    }),
    frame(3, { type: 'result', subtype: 'success', result: 'step 3' }),
  ] }), h);

  const lines = [...root.querySelectorAll('[data-line]')] as HTMLElement[];
  expect(lines.length).toBe(3);
  const [first, note, last] = lines as [HTMLElement, HTMLElement, HTMLElement];
  // In position: the user can see *where* the trace is incomplete.
  expect(note.getAttribute('data-omitted-bytes')).toBe('204830');
  expect(note.className).toContain('is-note');
  expect(note.textContent).toContain('too large to send');
  expect(note.textContent).toContain('204830');
  // Its neighbours are ordinary trace lines, not notes.
  expect(first.className).not.toContain('is-note');
  expect(last.className).not.toContain('is-note');
});

test('a withheld record with no text of its own still says what happened', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { omitted_bytes: 99000 })] }), h);
  const line = root.querySelector('.tline.is-note') as HTMLElement;
  expect(line.textContent).toContain('99000');
  // Not the raw JSON of a shape the view did not understand.
  expect(line.textContent).not.toContain('{');
});

// The events a gap names belong to whichever trace is open, live or settled —
// carrying the marker on only one of them made them unreachable the instant a
// stop landed.
test('the gap marker is a real control that asks for the missing events, in either mode', () => {
  for (const state of [running({ gap: { count: 18 } }), stopped({ gap: { count: 18 } })]) {
    const root = document.createElement('div');
    renderSession(root, 'm1', state, h);
    const marker = root.querySelector('.gapmark button') as HTMLElement;
    expect(marker.textContent).toContain('18');
    expect(root.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('18');
    // Cleared per mode rather than once per test. Sharing one mock across
    // both iterations means a stopped-mode marker wired to nothing at all
    // still passes on the running iteration's call — present, wired, and
    // inert, which is the failure this codebase keeps meeting.
    h.onExpandGap.mockClear();
    marker.click();
    expect(h.onExpandGap).toHaveBeenCalledTimes(1);
    expect(h.onExpandGap).toHaveBeenCalledWith('trace/m1');
  }
});

// One control could only ever mean one of the two things a reader wants. A
// tap meaning "a bit more" must not pull a thousand records through the
// tunnel, and someone who does want the whole conversation must not have to
// tap ten times for it.
test('a long gap offers a page and the whole of it, each asking for what it says', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ gap: { count: 1180 } }), h);

  const some = root.querySelector('[data-expand-some]') as HTMLElement;
  const all = root.querySelector('[data-expand-all]') as HTMLElement;
  expect(some).toBeTruthy();
  expect(all).toBeTruthy();
  // Both counts are real: how many one tap brings, and how many there are.
  expect(some.textContent).toContain('100');
  expect(all.textContent).toContain('1180');
  expect(root.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('1180');

  h.onExpandGap.mockClear();
  some.click();
  expect(h.onExpandGap).toHaveBeenCalledTimes(1);
  expect(h.onExpandGap).toHaveBeenCalledWith('trace/m1', 100);

  h.onExpandGap.mockClear();
  all.click();
  expect(h.onExpandGap).toHaveBeenCalledTimes(1);
  // No limit at all, rather than a large one: the connection walks the span
  // to its end.
  expect(h.onExpandGap).toHaveBeenCalledWith('trace/m1');
});

// A choice between "100 more" and "all 40" is not a choice. Below a page there
// is one thing to do, and the marker says it once.
test('a gap smaller than one page offers a single control that loads all of it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ gap: { count: 40 } }), h);

  expect(root.querySelectorAll('.gapmark button').length).toBe(1);
  expect(root.querySelector('[data-expand-some]')).toBeNull();
  const all = root.querySelector('[data-expand-all]') as HTMLElement;
  expect(all.textContent).toContain('40');
  expect(root.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('40');
  h.onExpandGap.mockClear();
  all.click();
  expect(h.onExpandGap).toHaveBeenCalledWith('trace/m1');
});

// ---------- the way back ----------

test('the session offers a way back to the list', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { type: 'result', subtype: 'success', result: 'step 1' })] }), h);
  const back = root.querySelector('[data-back]') as HTMLElement;
  expect(back).toBeTruthy();
  back.click();
  expect(h.onBack).toHaveBeenCalled();
});

// The back control lives in the reused shell, so neither a new frame nor a
// stop landing may drop it.
test('the way back survives a rerender and a mode flip', () => {
  const root = document.createElement('div');
  const f = (n: number): Frame => frame(n, { type: 'result', subtype: 'success', result: `step ${n}` });
  renderSession(root, 'm1', running({ frames: [f(1)] }), h);
  renderSession(root, 'm1', running({ frames: [f(1), f(2)] }), h);
  expect(root.querySelector('[data-back]')).toBeTruthy();
  renderSession(root, 'm1', stopped({ frames: [f(1), f(2)] }), h);
  expect(root.querySelector('[data-back]')).toBeTruthy();
});

/** The vertices of a path built from an absolute move and relative lines,
 *  which is the shape every icon in this app is drawn as. */
function vertices(d: string): { x: number; y: number }[] {
  const nums = (d.match(/-?\d+(?:\.\d+)?/g) ?? []).map(Number);
  let x = nums[0] ?? 0;
  let y = nums[1] ?? 0;
  const points = [{ x, y }];
  for (let i = 2; i + 1 < nums.length; i += 2) {
    x += nums[i] ?? 0;
    y += nums[i + 1] ?? 0;
    points.push({ x, y });
  }
  return points;
}

// Which way it points is the entire content of this glyph, and it is the one
// thing "the button renders a send icon" cannot check. The shape is a plane
// with a single apex and a notch opposite it: read the apex off the geometry
// and require it to be on the side the message travels towards.
test('the send icon points the way the message goes', () => {
  const d = sendIcon().querySelector('path')!.getAttribute('d')!;
  const points = vertices(d);
  const meanX = points.reduce((sum, p) => sum + p.x, 0) / points.length;
  const apex = points.reduce((far, p) => (Math.abs(p.x - meanX) > Math.abs(far.x - meanX) ? p : far));

  expect(apex.x).toBeGreaterThan(meanX);
  // And level with the middle of the box: an apex that is highest or lowest
  // rather than furthest along is some other shape entirely.
  expect(apex.y).toBe(12);
});

it('a message keeps its line breaks', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const rule = css.slice(css.indexOf('.tbubble{'), css.indexOf('.tline.is-user{'));
  expect(rule).toContain('white-space:pre-wrap');
});

it('the text of a multi-line message reaches the DOM whole', () => {
  const NOW = 1_700_000_000_000;
  const root = document.createElement('div');
  // Plain, so the words are compared as they arrived: a formatted bubble draws
  // the two paragraphs as two elements and is pinned in trace.test.ts.
  renderSession(root, 'm1', running({
    frames: [frame(1, text('one\n\ntwo'))], display: { formatMessages: false, thinkingAnimation: true },
  }), h, NOW);
  expect((root.querySelector('.tbubble') as HTMLElement).textContent).toBe('one\n\ntwo');
});

// ---------- the stop/resume supersession rules land in `model/lifecycle.ts` ----------
//
// These two rules were `resume-clearing.ts`'s whole reason to exist,
// mutating the two Maps `app.ts` held for stop/resume bookkeeping in place;
// `model/lifecycle.ts`'s `stopEvent`/`resumeEvent` are the pure, immutable
// replacement, and most of its own tests (`test/model/lifecycle.test.ts`)
// assert the map transitions directly with no DOM at all. These two are
// moved here rather than there because they render the full stack — the
// events applied, then the resulting state drawn — and that needs jsdom,
// which a model test deliberately does not carry.
function stopClearingEvent(nonce: string, result: string): Extract<ConnEvent, { kind: 'stop' }> {
  return { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result };
}
/** A stop answered as the connection delivers one: `pending` when it is sent,
 *  then the answer, refused only when the model's entry holds a different
 *  ask; an answer that finds no entry applies. */
function stoppedClearing(s: typeof initialLifecycle, nonce: string): typeof initialLifecycle {
  s = stopEvent(s, { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'pending' });
  return stopEvent(s, stopClearingEvent(nonce, 'stopped'));
}
function resumeClearingEvent(nonce: string, state: 'pending' | 'acknowledged' | 'unacknowledged', result?: string): Extract<ConnEvent, { kind: 'resume' }> {
  return { kind: 'resume', modelId: 'm1', nonce, state, result };
}

// A stop and a Pick up out at once, answered in each order. The two asks clear
// each other's entries, so the answer of the one cleared first finds no entry
// of its own. It must still apply, or a `resumed` that lands after the stop's
// answer leaves "Stopped." on a session that is running again.
function stopAsk(nonce: string, state: 'pending' | 'acknowledged'): Extract<ConnEvent, { kind: 'stop' }> {
  return { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state, ...(state === 'acknowledged' ? { result: 'stopped' } : {}) };
}
function drawn(s: typeof initialLifecycle, mode: 'running' | 'stopped'): HTMLElement {
  const root = document.createElement('div');
  const view = { stop: s.stops.get('m1') ?? null, resume: s.resumes.get('m1') ?? null };
  renderSession(root, 'm1', mode === 'running' ? running(view) : stopped(view), h);
  return root;
}

test('stop asked, Pick up asked, stop answered, then resumed: the running session shows Resumed and no stop banner', () => {
  let s = stopEvent(initialLifecycle, stopAsk('s1', 'pending'));
  s = resumeEvent(s, resumeClearingEvent('r1', 'pending'));
  s = stopEvent(s, stopAsk('s1', 'acknowledged'));
  s = resumeEvent(s, resumeClearingEvent('r1', 'acknowledged', 'resumed'));

  const root = drawn(s, 'running');
  expect(root.querySelector('[data-stop-status]')).toBeNull();
  expect(root.querySelector('[data-resume-result="resumed"]')).not.toBeNull();
});

test('Pick up asked, stop asked, resumed, then stop answered: the stopped session shows Stopped and no resume banner', () => {
  let s = resumeEvent(initialLifecycle, resumeClearingEvent('r1', 'pending'));
  s = stopEvent(s, stopAsk('s1', 'pending'));
  s = resumeEvent(s, resumeClearingEvent('r1', 'acknowledged', 'resumed'));
  s = stopEvent(s, stopAsk('s1', 'acknowledged'));

  const root = drawn(s, 'stopped');
  expect((root.querySelector('[data-stop-status]') as HTMLElement | null)?.textContent).toContain('Stopped');
  expect(root.querySelector('[data-resume-status]')).toBeNull();
});

test('Pick up asked, stop asked, stop answered, then resumed: the running session shows Resumed and no stop banner', () => {
  let s = resumeEvent(initialLifecycle, resumeClearingEvent('r1', 'pending'));
  s = stopEvent(s, stopAsk('s1', 'pending'));
  s = stopEvent(s, stopAsk('s1', 'acknowledged'));
  s = resumeEvent(s, resumeClearingEvent('r1', 'acknowledged', 'resumed'));

  const root = drawn(s, 'running');
  expect(root.querySelector('[data-stop-status]')).toBeNull();
  expect(root.querySelector('[data-resume-result="resumed"]')).not.toBeNull();
});

// The full cycle, rendered: stop, pick it up (resumed), stop again — the
// stopped view for this later, independent cycle must show only the current
// stop banner, not a stale resume banner left over from the earlier one.
test('stop -> resume -> stop again: the stopped view shows only the current stop banner', () => {
  // Cycle 1: stopped.
  let s = stoppedClearing(initialLifecycle, 'n1');
  // Picked up, and it succeeded — this is what `resumes` holds afterwards.
  const resumes = new Map(s.resumes);
  resumes.set('m1', { state: 'acknowledged', result: 'resumed' });
  s = { ...s, resumes };

  // Cycle 2: the model runs a while, and is stopped again, independently.
  s = stoppedClearing(s, 'n2');

  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stop: s.stops.get('m1') ?? null, resume: s.resumes.get('m1') ?? null }), h);

  const stopBanner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(stopBanner.textContent).toContain('Stopped');
  expect(root.querySelector('[data-resume-status]')).toBeNull();
});

// The full cycle, rendered: stop, then a successful Pick up — the running
// session the mode flips back to must show no stop banner at all, not the
// stale "Stopped" sentence about a resident that is running again.
test('stop -> resume: a session running again shows no stop banner', () => {
  let s = stoppedClearing(initialLifecycle, 'n1');
  s = resumeEvent(s, resumeClearingEvent('n2', 'pending'));
  s = resumeEvent(s, resumeClearingEvent('n2', 'acknowledged', 'resumed'));

  const root = document.createElement('div');
  renderSession(root, 'm1', running({ stop: s.stops.get('m1') ?? null, resume: s.resumes.get('m1') ?? null }), h);

  expect(root.querySelector('[data-stop-status]')).toBeNull();
  expect(root.textContent).not.toContain('Stopped.');
});

// ---------- the Spawned pane, corrected from a phone ----------

const spawnedChild = (id: string, over: Partial<ActivityRow> = {}): ActivityRow => ({
  id, name: id, state: 'running', last_activity: 1, harness: 'codex',
  workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
  capabilities: { coordinator: false }, execution_kind: 'independent',
  execution_owner_id: id, authority_owner_id: id, execution_scope: 'owner-unit',
  native_capabilities: {
    direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false,
  },
  ...over,
});

test('the_count_row_reads_finished_and_failed', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null,
      finished: { total: 158, failed: 6, topId: 'owner-1', phase: 'idle', rows: [] } },
  }), h);
  const row = root.querySelector('[data-finished-children]');
  expect(row?.textContent).toContain('158 finished, 6 failed');
  expect(row?.textContent).toContain('Tap to list them.');
});

test('with_no_failures_it_reads_finished_only', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null,
      finished: { total: 3, failed: 0, topId: 'owner-1', phase: 'idle', rows: [] } },
  }), h);
  expect(root.querySelector('[data-finished-children]')?.textContent).toContain('3 finished');
  expect(root.querySelector('[data-finished-children]')?.textContent).not.toContain('failed');
});

test('no_count_row_when_nothing_is_finished', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null,
      finished: { total: 0, failed: 0, topId: 'owner-1', phase: 'idle', rows: [] } },
  }), h);
  expect(root.querySelector('[data-finished-children]')).toBeNull();
});

test('tapping_lists_the_first_page_below_the_live_children', () => {
  const root = document.createElement('div');
  const live = spawnedChild('live', { native_state: 'running', execution_kind: 'native' });
  const done = spawnedChild('done', { native_state: 'completed', execution_kind: 'native' });
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [live], unidentified: false, gap: null,
      finished: { total: 1, failed: 0, topId: 'owner-1', phase: 'complete', rows: [done] } },
  }), h);
  const order = [...root.querySelectorAll('[data-spawned-child]')].map((row) => row.getAttribute('data-spawned-child'));
  expect(order).toEqual(['live', 'done']);
  (root.querySelector('[data-finished-children] button') as HTMLButtonElement).click();
  expect(h.onListFinishedChildren).toHaveBeenCalledWith('owner-1', 'owner-1', undefined);
});

test('the_end_row_offers_more_while_more_remain', () => {
  const root = document.createElement('div');
  const first = spawnedChild('first', { native_state: 'completed', execution_kind: 'native' });
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false, gap: null,
      finished: { total: 3, failed: 1, topId: 'owner-1', phase: 'walking', rows: [first], next: '1:first' } },
  }), h);
  const end = root.querySelector('[data-finished-children]') as HTMLElement;
  expect(end.textContent).toContain('Showing 1. Tap for more.');
  (end.querySelector('button') as HTMLButtonElement).click();
  expect(h.onListFinishedChildren).toHaveBeenCalledWith('owner-1', 'owner-1', '1:first');
});

// Operator, verbatim: "The spawned agents should be ordered by recency because
// to identify them quickly."
test('the Spawned list draws immediate children newest first whatever order they arrived in', () => {
  const root = document.createElement('div');
  const children = [
    spawnedChild('older', { name: 'Older', last_activity: 100 }),
    spawnedChild('newest', { name: 'Newest', last_activity: 300 }),
    spawnedChild('middle', { name: 'Middle', last_activity: 200 }),
  ];
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false, gap: null },
  }), h);
  const drawn = Array.from(root.querySelectorAll('[data-spawned-child]')).map((node) => node.getAttribute('data-spawned-child'));
  expect(drawn).toEqual(['newest', 'middle', 'older']);
});

// Operator, verbatim: "when tapping spawned and going back to 'Conversation',
// sometimes I was moved to the top of the conversation, but I care more about
// the latest messages". The quantity is the tail's scroll offset on the return.
test('returning to Conversation from Spawned lands on the latest messages, not the top', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, text(`message ${n}`));
  const state = running({
    frames: [f(1), f(2), f(3)], spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false, gap: null },
  });
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  // The reader had scrolled back; the pane switch then hides the tail, which
  // is where a real engine forgets the offset.
  tail.scrollTop = 100;
  renderSession(root, 'owner-1', { ...state, pane: 'spawned' }, h);
  tail.scrollTop = 0;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  expect(tail.hidden).toBe(false);
  expect(tail.scrollTop).toBe(900);

  // An ordinary refresh while reading still keeps the reader's place.
  tail.scrollTop = 100;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation', frames: [f(1), f(2), f(3), f(4)] }, h);
  expect(tail.scrollTop).toBe(100);
});

test('a conversation first drawn behind the Spawned pane opens at the bottom when Conversation is chosen', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, text(`message ${n}`));
  const state = running({
    frames: [f(1), f(2)], spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false, gap: null },
  });
  // Back from a child rebuilds the parent's shell with Spawned selected.
  renderSession(root, 'owner-1', { ...state, pane: 'spawned' }, h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  tail.scrollTop = 0;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  expect(tail.scrollTop).toBe(900);
});

// Operator, verbatim: "at the bottom of the spawned agents there are several
// 'unattributed native activity' that is just bizarre to see there. What is its
// purpose? Why have it unfolded there?"
test('the Spawned pane shows no unidentified row when nothing is unidentified', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false, gap: null },
  }), h);
  const pane = root.querySelector('[data-spawned-pane]')!;
  expect(pane.querySelector('[data-spawned-unidentified]')).toBeNull();
  expect(pane.textContent).not.toMatch(/unidentified|unattributed|unmatched/i);
});

test('the unidentified row is one ordinary row below the children, read-only and greyed', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1', { name: 'Review' })], unidentified: true, gap: null },
  }), h);
  const pane = root.querySelector('[data-spawned-pane]')!;
  const rows = [...pane.querySelectorAll('[data-spawned-child]')];
  expect(rows.map((row) => row.getAttribute('data-spawned-child'))).toEqual(['c1', 'unidentified:owner-1']);
  const row = pane.querySelector('[data-spawned-unidentified]')!;
  expect(row.getAttribute('aria-label')).toBe('Unidentified sub-agent');
  expect(row.querySelector('[data-status-dot]')?.getAttribute('data-status-dot')).toBe('unknown');
  expect(row.textContent).toContain('read-only');
  expect(pane.querySelector('details')).toBeNull();
});

// Operator, verbatim: "in the conversation there were 2 'Spawned' buttons.
// Tapping one of the 'Spawned' that appears in the conversation, sends me to
// the 'Spawned' view with the list of all sub-agents while the other one sends
// me to the one that counted from 1 to 10 in one go"
test('a typed link to one child is named for that child and a generic event says it opens the list', () => {
  const root = document.createElement('div');
  const delegation = (itemId: string, childIds: string[]) => ({
    type: 'tunel', subtype: 'native_delegation', item_id: itemId, thread_ids: [], child_ids: childIds, raw: {},
  });
  renderSession(root, 'owner-1', running({
    frames: [frame(1, delegation('d-1', ['child-1'])), frame(2, delegation('d-2', []))],
    allModels: [spawnedChild('child-1', { name: 'Counter' })],
    spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('child-1', { name: 'Counter' })], unidentified: false, gap: null },
  }), h);
  const links = Array.from(root.querySelectorAll('.trace-tail [data-native-spawned-link]')) as HTMLButtonElement[];
  expect(links).toHaveLength(2);
  expect(links.map((link) => link.textContent)).toEqual(['Open Counter', 'Open Spawned list']);
  expect(links.filter((link) => link.textContent === 'Spawned')).toHaveLength(0);
  expect(links[0]!.getAttribute('aria-label')).toBe('Open Counter');
  links[0]!.click();
  expect(h.onOpenSpawnedChild).toHaveBeenCalledWith('owner-1', 'child-1');
  links[1]!.click();
  expect(h.onOpenSpawnedPane).toHaveBeenCalledWith('owner-1');
});

test('a spawn outcome link is named for the child it opens', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    frames: [frame(1, {
      type: 'tunel', subtype: 'spawn_outcome', event_id: 'e1', operation_id: 'op1', result: 'launched', child_id: 'child-1',
    })],
    allModels: [spawnedChild('child-1', { name: 'Delegated' })],
  }), h);
  const link = root.querySelector('.trace-tail [data-open-spawned-child="child-1"]') as HTMLButtonElement;
  expect(link.textContent).toBe('Open Delegated');
  expect(link.getAttribute('aria-label')).toBe('Open Delegated');
});

// Operator, verbatim: "the sub-agent messages still flood the main
// conversation. They shouldn't." Whatever the cache holds, a record from
// another resident's channel is never drawn into this conversation.
test('a child transcript receipt carried on another channel is never drawn as this conversation\'s bubble', () => {
  const root = document.createElement('div');
  const receipt = {
    event_id: 'receipt-1',
    raw: { method: 'native/claude-history', params: {
      sessionId: 'owner-session', agentId: 'agent-1',
      item: {
        type: 'assistant', uuid: 'u-1', sessionId: 'owner-session', agentId: 'agent-1', isSidechain: true,
        message: { role: 'assistant', content: [{ type: 'text', text: 'child words' }] },
      },
    } },
  };
  const foreign: Frame = { ...frame(5, receipt), channel: 'trace/child-1' };
  renderSession(root, 'm1', running({ frames: [frame(1, text('parent words')), foreign] }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.textContent).toContain('parent words');
  expect(tail.textContent).not.toContain('child words');
  // The same receipt on its own channel, in the native child's own pane, is
  // the child's conversation, drawn.
  const child = document.createElement('div');
  renderSession(child, 'child-1', running({ frames: [foreign], native: {
    nativeGeneration: 1, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  } }), h);
  expect(child.querySelector('.trace-tail')?.textContent).toContain('child words');
});

// ---------- the Spawned pane and the conversation, after cross-review ----------

const childReceipt = (seq: number, method: string, params: Record<string, unknown>, channel = 'trace/m1'): Frame => ({
  ...frame(seq, { event_id: `receipt-${seq}`, raw: { method, params }, folds_fallback: false, diagnostic: null }),
  channel,
});
const collaborationReceipt = (seq: number, text: string, channel?: string) => childReceipt(seq, 'native/collaboration', {
  threadId: 'child', turnId: 'owner-turn', originThreadId: 'owner',
  item: { type: 'agent_message', id: `amsg-${seq}`, author: '/root/count_to_ten', recipient: '/root',
    content: [{ type: 'input_text', text }] },
}, channel);
const detailReceipt = (seq: number, channel?: string) => childReceipt(seq, 'native/delegation-detail', {
  threadId: 'child', turnId: 'owner-turn', originThreadId: 'session',
  item: { id: `call-${seq}`, type: 'collabAgentToolCall', receiverThreadIds: ['child'],
    prompt: 'detail prompt words', result: 'detail result words' },
}, channel);
const nativeChildState = (over: Partial<SessionState> = {}): SessionState => running({
  harness: 'codex',
  native: {
    nativeGeneration: 1, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  },
  ...over,
});

test('preserved child notification evidence stays closed and fenced to the exact native pane', () => {
  const records = [
    childReceipt(1, 'thread/goal/updated', { threadId: 'child', goal: { status: 'blocked', objective: 'child-only goal evidence' } }),
    childReceipt(2, 'thread/tokenUsage/updated', { threadId: 'child', tokenUsage: { modelContextWindow: 128000 } }),
    childReceipt(3, 'turn/completed', { threadId: 'child', turn: { status: 'failed', error: { message: 'child-only turn failure' } } }),
    childReceipt(4, 'mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status: 'failed', error: 'child-only MCP failure', failureReason: null }),
  ];
  for (const type of ['trace', 'native_resolution']) {
    const frames = records.map(record => ({ ...record, type }));
    const root = document.createElement('div');
    renderSession(root, 'm1', nativeChildState({ frames }), h);
    const disclosures = root.querySelectorAll<HTMLDetailsElement>('.trace-tail details[data-raw]');
    expect(disclosures, type).toHaveLength(4);
    for (const disclosure of disclosures) {
      expect(disclosure.open).toBe(false);
      expect(disclosure.querySelector('summary')?.textContent).toContain('Child notification');
    }
    for (const state of [
      running({ harness: 'codex', frames }),
      running({ harness: 'codex', frames: frames.map(record => ({ ...record, channel: 'trace/other' })) }),
      nativeChildState({ frames: frames.map(record => ({ ...record, channel: 'trace/other' })) }),
    ]) {
      const other = document.createElement('div');
      renderSession(other, 'm1', state, h);
      expect(other.querySelectorAll('.trace-tail [data-line]'), type).toHaveLength(0);
      expect(other.textContent).not.toContain('child-only');
    }
  }
});

test('child lifecycle failures and start details stay closed in the exact pane while simple shells fold', () => {
  const evidence = [
    childReceipt(1, 'thread/status/changed', { threadId: 'child', status: { type: 'systemError' } }),
    childReceipt(2, 'turn/started', { threadId: 'child', turn: { id: 't', items: [{ type: 'agentMessage', text: 'child-only turn detail' }] } }),
    childReceipt(3, 'thread/started', { thread: { id: 'child', preview: 'child-only thread detail' } }),
    childReceipt(4, 'thread/status/changed', { threadId: 'child', status: { type: 'idle', detail: 'child-only unknown detail' } }),
  ];
  const harmless = [
    childReceipt(5, 'thread/status/changed', { threadId: 'child', status: { type: 'idle' } }),
    childReceipt(6, 'turn/started', { threadId: 'child', turn: { id: 't' } }),
    childReceipt(7, 'thread/started', { thread: { id: 'child' } }),
  ];
  for (const type of ['trace', 'native_resolution']) {
    const frames = [...evidence, ...harmless].map(record => ({ ...record, type }));
    const root = document.createElement('div');
    renderSession(root, 'm1', nativeChildState({ frames }), h);
    const disclosures = root.querySelectorAll<HTMLDetailsElement>('.trace-tail details[data-raw]');
    expect(disclosures, type).toHaveLength(4);
    expect(root.querySelectorAll('.trace-tail [data-line]'), type).toHaveLength(4);
    disclosures.forEach((disclosure, index) => {
      expect(disclosure.open).toBe(false);
      expect(disclosure.querySelector('summary')?.textContent).toContain('Child notification');
      expect(disclosure.querySelector('pre')?.textContent).toBe(JSON.stringify(evidence[index]!.body));
    });
    for (const state of [
      running({ harness: 'codex', frames }),
      nativeChildState({ frames: frames.map(record => ({ ...record, channel: 'trace/other' })) }),
    ]) {
      const other = document.createElement('div');
      renderSession(other, 'm1', state, h);
      expect(other.querySelectorAll('.trace-tail [data-line]'), type).toHaveLength(0);
      expect(other.textContent).not.toContain('child-only');
      expect(other.textContent).not.toContain('systemError');
    }
  }
});

test('child receipts never render in a parent conversation, whatever channel the frame names', () => {
  const root = document.createElement('div');
  const frames = [
    frame(1, text('parent words')),
    collaborationReceipt(2, 'child collaboration words'),
    detailReceipt(3),
    childReceipt(4, 'thread/goal/cleared', { threadId: 'child' }),
    childReceipt(5, 'item/completed', { threadId: 'child', item: { id: 'i', type: 'agentMessage', text: 'child item words' } }),
    collaborationReceipt(6, 'foreign channel words', 'trace/child-1'),
  ];
  renderSession(root, 'm1', running({ harness: 'codex', frames }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.textContent).toContain('parent words');
  for (const words of ['child collaboration words', 'detail prompt words', 'child item words', 'foreign channel words', 'thread/goal/cleared']) {
    expect(tail.textContent, words).not.toContain(words);
  }
  expect(tail.querySelector('[data-raw]')).toBeNull();
  expect(tail.querySelectorAll('[data-line]')).toHaveLength(1);
});

test('the same receipts draw as authored text, an activity row and nothing else in the child pane', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', nativeChildState({ frames: [
    collaborationReceipt(1, 'child collaboration words'),
    detailReceipt(2),
    childReceipt(3, 'thread/goal/cleared', { threadId: 'child' }),
    childReceipt(4, 'thread/status/changed', { threadId: 'child', status: { type: 'idle' } }),
    childReceipt(5, 'item/completed', { threadId: 'child', item: { id: 'i', type: 'agentMessage', text: 'child item words' } }),
  ] }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.querySelector('[data-role="assistant"] .tbubble')?.textContent).toBe('child collaboration words');
  expect(tail.querySelector('[data-native-activity="call-2"]')).not.toBeNull();
  expect(tail.querySelector('[data-native-activity] button')).toBeNull();
  expect(tail.textContent).toContain('child item words');
  expect(tail.querySelector('[data-raw]')).toBeNull();
  expect(tail.textContent).not.toContain('thread/goal/cleared');
  expect(tail.textContent).not.toContain('thread/status/changed');
  expect(tail.querySelectorAll('[data-line]')).toHaveLength(3);
});

const delegationFrame = (seq: number, childIds: string[], status: string, kind = 'subAgentActivity') => frame(seq, {
  type: 'tunel', subtype: 'native_delegation', item_id: `d-${seq}`, thread_ids: ['t-child'], child_ids: childIds,
  raw: { threadId: 'session', turnId: 'turn', item: { id: `d-${seq}`, type: kind, kind: 'interacted', status, agentPath: '/root/count_to_ten' } },
});

test('consecutive delegation links to one child fold into one Open action carrying the newest status', () => {
  const root = document.createElement('div');
  const models = [spawnedChild('child-1', { name: 'Counter' })];
  const base = { allModels: models, spawnedPaneAvailable: true,
    spawnedPane: { children: models, unidentified: false, gap: null } };
  // Built once: the tail tells a record by its object identity, so the same
  // frames are handed back on every render, as the cache does.
  const all = [
    delegationFrame(1, ['child-1'], 'started'),
    delegationFrame(2, ['child-1'], 'running'),
    delegationFrame(3, ['child-1'], 'completed'),
    frame(4, text('parent words')),
    delegationFrame(5, ['child-1'], 'started'),
    delegationFrame(6, [], 'started'),
    delegationFrame(7, [], 'started'),
    delegationFrame(8, [], 'started'),
    delegationFrame(9, ['child-1'], 'completed'),
    delegationFrame(10, ['child-1'], 'failed'),
  ];
  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(0, 7) }), h);
  const tail = root.querySelector('.trace-tail')!;
  const links = Array.from(tail.querySelectorAll('[data-open-spawned-child="child-1"]')) as HTMLButtonElement[];
  // Three in a row become one; the one after the parent's words stays separate.
  expect(links).toHaveLength(2);
  const first = links[0]!.closest('[data-native-delegation]')!;
  expect(first.getAttribute('data-delegation-count')).toBe('3');
  expect(first.getAttribute('data-delegation-status')).toBe('completed');
  expect(first.textContent).toContain('completed');
  expect(first.textContent).not.toContain('running');
  expect(links[0]!.textContent).toBe('Open Counter');
  links[0]!.click();
  expect(h.onOpenSpawnedChild).toHaveBeenCalledWith('owner-1', 'child-1');
  // Generic list links keep their own semantics and are not folded.
  expect(tail.querySelectorAll('[data-native-spawned-link]:not([data-open-spawned-child])')).toHaveLength(2);
  expect(tail.querySelectorAll('[data-native-delegation]')).toHaveLength(4);

  // Frame 9 follows the generic links, so it is a new run of its own.
  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(0, 9) }), h);
  expect(tail.querySelectorAll('[data-open-spawned-child="child-1"]')).toHaveLength(3);
  // A further receipt arriving live folds into the row already on screen,
  // through the splice path and not a rebuild.
  renderSession(root, 'owner-1', running({ ...base, frames: all }), h);
  const after = Array.from(tail.querySelectorAll('[data-open-spawned-child="child-1"]')) as HTMLButtonElement[];
  expect(after).toHaveLength(3);
  const last = after[2]!.closest('[data-native-delegation]')!;
  expect(last.getAttribute('data-delegation-count')).toBe('2');
  expect(last.getAttribute('data-delegation-status')).toBe('failed');
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');
});


// ---------- after Astra's final review ----------

const foldedDetail = (seq: number, channel = 'trace/child-1', over: Record<string, unknown> = {}): Frame => ({
  ...frame(seq, {
    event_id: `delegation-detail:early:${seq}`, folds_fallback: true, diagnostic: null,
    raw: { method: 'native/delegation-detail', params: {
      threadId: 'child', originThreadId: 'session', turnId: 'turn',
      item: { id: 'early', type: 'collabAgentToolCall', receiverThreadIds: ['child'],
        prompt: 'early child-only prompt', result: 'early child-only result' },
    } },
    ...over,
  }),
  channel, type: 'native_resolution',
});

test('a child-channel native_resolution in the exact CP envelope draws its folded detail as an activity row', () => {
  const root = document.createElement('div');
  renderSession(root, 'child-1', nativeChildState({ frames: [foldedDetail(1)] }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.querySelector('[data-native-activity="early"]')).not.toBeNull();
  expect(tail.textContent).toContain('early child-only result');
  expect(tail.querySelector('[data-raw]')).toBeNull();
  expect(tail.querySelector('[data-native-activity] button')).toBeNull();

  // The same fold is hidden in a parent (non-native) conversation, on a
  // foreign channel, and an owner-side marker never draws anywhere.
  for (const [name, state, frames] of [
    ['parent', running({ frames: [{ ...foldedDetail(1), channel: 'trace/m1' }] }), 'm1'],
    ['foreign channel', nativeChildState({ frames: [foldedDetail(1, 'trace/other')] }), 'child-1'],
    ['owner marker', running({ frames: [{ ...frame(1, { event_id: 'e', resolved_to: 'child-1', folds_fallback: true }), type: 'native_resolution' }] }), 'm1'],
    ['owner marker in native pane', nativeChildState({ frames: [{ ...frame(1, { event_id: 'e', resolved_to: 'child-1', folds_fallback: true }), channel: 'trace/child-1', type: 'native_resolution' }] }), 'child-1'],
  ] as const) {
    const other = document.createElement('div');
    renderSession(other, frames as string, state as SessionState, h);
    expect(other.querySelectorAll('.trace-tail [data-line]'), name).toHaveLength(0);
  }
});

test('a coalesced delegation row keeps the count a fresh draw would give as the cache slides', () => {
  const models = [spawnedChild('child-1', { name: 'Counter' })];
  const base = { allModels: models, spawnedPaneAvailable: true,
    spawnedPane: { children: models, unidentified: false, gap: null } };
  const all = [
    delegationFrame(1, ['child-1'], 'started'),
    delegationFrame(2, ['child-1'], 'running'),
    delegationFrame(3, ['child-1'], 'completed'),
    frame(4, text('parent words')),
    delegationFrame(5, [], 'started'),
  ];
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({ ...base, frames: all }), h);
  const tail = root.querySelector('.trace-tail')!;
  const words = tail.querySelector('[data-role="assistant"]')!;
  expect(tail.querySelector('[data-delegation-child="child-1"]')?.getAttribute('data-delegation-count')).toBe('3');

  // The ring evicts the oldest record: the row on screen is trimmed, nothing
  // else is touched, and the result is what a fresh draw of the same frames
  // gives.
  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(1) }), h);
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(tail.querySelector('[data-role="assistant"]')).toBe(words);
  expect(tail.querySelector('[data-delegation-child="child-1"]')?.getAttribute('data-delegation-count')).toBe('2');
  const fresh = document.createElement('div');
  renderSession(fresh, 'owner-1', running({ ...base, frames: all.slice(1) }), h);
  expect(tail.innerHTML).toBe(fresh.querySelector('.trace-tail')!.innerHTML);

  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(3) }), h);
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(tail.querySelector('[data-delegation-child="child-1"]')).toBeNull();
  expect(tail.querySelector('[data-role="assistant"]')).toBe(words);
  const fresh2 = document.createElement('div');
  renderSession(fresh2, 'owner-1', running({ ...base, frames: all.slice(3) }), h);
  expect(tail.innerHTML).toBe(fresh2.querySelector('.trace-tail')!.innerHTML);
});

test('receipts that arrived before the row said native are drawn once the classification lands', () => {
  const root = document.createElement('div');
  const frames = [collaborationReceipt(1, 'child collaboration words'), foldedDetail(2, 'trace/m1')];
  renderSession(root, 'm1', running({ harness: 'codex', frames }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.querySelectorAll('[data-line]')).toHaveLength(0);
  renderSession(root, 'm1', nativeChildState({ frames }), h);
  expect(tail.getAttribute('data-tail-rebuild')).toBe('native-child');
  expect(tail.textContent).toContain('child collaboration words');
  expect(tail.querySelector('[data-native-activity="early"]')).not.toBeNull();
});

// Operator, verbatim: "Can we add an indicator to the spawned sub-agents?
// (Small green or red circle to the left) to indicate which spawned agents
// are active?" The dot comes before the name, says nothing visible, and
// tells a reader who cannot see it the same thing in words.
test('native task labels lead, nicknames disambiguate duplicates, and actions keep stable IDs', () => {
  const root = document.createElement('div');
  const children = ['Hume', 'Newton'].map((name, i) => spawnedChild(`native-${i}`, {
    name, execution_kind: 'native', native_task_label: 'astra_pwa_correction',
  }));
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false, gap: null },
  }), h);
  for (const child of children) {
    const row = root.querySelector(`[data-spawned-child="${child.id}"]`)!;
    const open = row.querySelector('button')!;
    expect(open.querySelector('.spawned-task-label')?.textContent).toBe('astra_pwa_correction');
    expect(open.querySelector('.spawned-nickname')?.textContent).toBe(child.name);
    expect(open.getAttribute('aria-label')).toBe(`Open astra_pwa_correction (${child.name})`);
    expect(row.getAttribute('aria-label')).toContain(`astra_pwa_correction (${child.name})`);
    open.click();
    expect(h.onOpenSpawnedChild).toHaveBeenLastCalledWith('owner-1', child.id);
  }
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false, gap: null },
    allModels: children,
    bulkRemoval: enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
      { kind: 'children', parentId: 'owner-1' }),
  }), h);
  for (const child of children) {
    expect(root.querySelector(`[data-bulk-select="${child.id}"]`)?.getAttribute('aria-label'))
      .toBe(`astra_pwa_correction (${child.name})`);
  }
});

test('every Spawned row starts with a three-state status dot that is spoken, not written', () => {
  const root = document.createElement('div');
  const children = [
    spawnedChild('live', { name: 'Live', state: 'running', last_activity: 3 }),
    spawnedChild('done', { name: 'Done', state: 'stopped', last_activity: 2 }),
    spawnedChild('lost', { name: 'Lost', state: 'unreachable', last_activity: 1 }),
    spawnedChild('native-done', { name: 'Native done', state: 'running', last_activity: 0,
      origin: 'native', execution_kind: 'native', native_state: 'detached' }),
  ];
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false, gap: null },
  }), h);
  const expected: Record<string, [string, string]> = {
    live: ['active', 'Active'], done: ['inactive', 'Inactive'],
    lost: ['unknown', 'Status unknown'], 'native-done': ['inactive', 'Inactive'],
  };
  for (const [id, [status, phrase]] of Object.entries(expected)) {
    const item = root.querySelector(`[data-spawned-child="${id}"]`) as HTMLElement;
    const dot = item.firstElementChild as HTMLElement;
    expect(dot.getAttribute('data-status-dot'), `${id} leads with its dot`).toBe(status);
    expect(dot.classList.contains(`is-${status}`)).toBe(true);
    const spoken = dot.querySelector('.vh');
    expect(spoken?.textContent).toBe(phrase);
    expect(dot.textContent).toBe(phrase);
    expect(item.getAttribute('aria-label')).toBe(`${expected[id]![1]}: ${children.find((c) => c.id === id)!.name}`);
    // The visible row text never carries the word; the phrase is the
    // visually-hidden span and nothing else.
    const visible = Array.from(item.querySelectorAll(':scope *:not(.vh)'))
      .filter((node) => node.children.length === 0).map((node) => node.textContent ?? '');
    expect(visible.join(' ')).not.toMatch(/Active|Inactive|Status unknown/);
  }
  expect(root.querySelectorAll('[data-spawned-child] [data-status-dot]')).toHaveLength(4);
});

test('a read-only sub-agent offers to ask its parent to relay, and says whom it asks', () => {
  const root = document.createElement('div');
  const onAskParentRelay = vi.fn();
  const state = () => {
    const base = nativeChildState({ frames: [] });
    return { ...base, row: spawnedChild('child-1'),
      native: { ...base.native!, owner: { id: 'owner-1', name: 'Parent', scope: 'owner-unit' } } };
  };
  renderSession(root, 'child-1', state() as never, { ...h, onAskParentRelay } as never);
  const button = root.querySelector('[data-ask-parent-relay]') as HTMLButtonElement | null;
  if (button === null) return expect.fail('no relay control');
  expect(button.textContent).toBe('Ask the parent to relay');
  button.click();
  expect(onAskParentRelay).toHaveBeenCalledWith('owner-1', 'child-1');
  expect(button.getAttribute('aria-label')).toBe('Ask Parent to relay a message');
  // Patched, never rebuilt: the same node survives a refresh under the thumb.
  renderSession(root, 'child-1', state() as never, { ...h, onAskParentRelay } as never);
  expect(root.querySelector('[data-ask-parent-relay]')).toBe(button);
});

test('the unidentified view loads earlier records from its own channel', () => {
  const root = document.createElement('div');
  const onExpandGap = vi.fn();
  renderSession(root, 'unidentified:owner-1', running({ gap: { count: 40 }, frames: [] }) as never, { ...h, onExpandGap } as never);
  const load = root.querySelector('[data-tail] button') as HTMLButtonElement | null;
  if (load === null) return expect.fail('no gap control');
  load.click();
  expect(onExpandGap.mock.calls[0]?.[0]).toBe('native-unattributed/owner-1');
});

// ---------- putting a red line away ----------
//
// Every red or yellow message on this screen carries the same 44px ×. A tap
// hides that message for that event only: the key is the request's nonce, so
// the next stop, pick-up or send that fails shows its line again.

test('a failed stop can be dismissed, stays dismissed for that stop, and the next one shows', () => {
  const root = document.createElement('div');
  const failed = (nonce: string): StopStatus => ({ state: 'acknowledged', mode: 'stop', result: 'failed', nonce });
  renderSession(root, 'm1', running({ stop: failed('dismiss-stop-1') }), h);
  const banner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(banner.querySelector('.s-main')?.textContent).toBe('May still be running. Try Stop again.');
  (banner.querySelector('[data-dismiss]') as HTMLButtonElement).click();
  expect(root.querySelector('[data-stop-status]')).toBeNull();

  renderSession(root, 'm1', running({ stop: failed('dismiss-stop-1') }), h);
  expect(root.querySelector('[data-stop-status]')).toBeNull();

  renderSession(root, 'm1', running({ stop: failed('dismiss-stop-2') }), h);
  expect(root.querySelector('[data-stop-status] [data-dismiss]')).not.toBeNull();
});

test('a stop nobody answered is dismissible and still says the session may be running', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ stop: { state: 'unacknowledged', mode: 'stop', nonce: 'dismiss-stop-3' } }), h);
  const banner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(banner.textContent).toContain('it may still be running');
  expect(banner.querySelector('[data-dismiss]')).not.toBeNull();
});

test('a green or grey stop line offers no dismiss control', () => {
  for (const stop of [
    { state: 'acknowledged', mode: 'stop', result: 'stopped', nonce: 'dismiss-stop-4' },
    { state: 'pending', mode: 'stop', nonce: 'dismiss-stop-5' },
  ] as StopStatus[]) {
    const root = document.createElement('div');
    renderSession(root, 'm1', running({ stop }), h);
    expect(root.querySelector('[data-stop-status]')).not.toBeNull();
    expect(root.querySelector('[data-dismiss]')).toBeNull();
  }
});

test('a refused pick-up can be dismissed for that pick-up', () => {
  const root = document.createElement('div');
  const refused: ResumeStatus = { state: 'acknowledged', result: 'unreachable', nonce: 'dismiss-resume-1' };
  renderSession(root, 'm1', stopped({ resume: refused }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.querySelector('.s-main')?.textContent).toBe('Stop it first, then pick it up.');
  (banner.querySelector('[data-dismiss]') as HTMLButtonElement).click();
  renderSession(root, 'm1', stopped({ resume: refused }), h);
  expect(root.querySelector('[data-resume-status]')).toBeNull();
});

test('an undelivered message is dismissed whole, from the × in its red line', () => {
  const root = document.createElement('div');
  const chat = { text: 'are you there?', reason: 'session not connected. Try again.', nonce: 'dismiss-chat-1' };
  renderSession(root, 'm1', running({ chat }), h);
  const row = root.querySelector('[data-chat-status="undelivered"]') as HTMLElement;
  expect(row.querySelector('.chat-fail')?.textContent).toBe('Not delivered — session not connected. Try again.');
  const close = row.querySelector('.chat-fail [data-dismiss]') as HTMLButtonElement;
  close.click();
  // The bubble goes with its mark: left alone it would read as delivered.
  expect(root.querySelector('[data-chat-status="undelivered"]')).toBeNull();
  expect(root.textContent).not.toContain('are you there?');

  // Any later redraw of the same failure keeps it away; a new failure shows.
  renderSession(root, 'm1', running({ chat, gap: { count: 2 } }), h);
  expect(root.querySelector('[data-chat-status="undelivered"]')).toBeNull();
  renderSession(root, 'm1', running({ chat: { ...chat, nonce: 'dismiss-chat-2' } }), h);
  expect(root.querySelector('[data-chat-status="undelivered"] [data-dismiss]')).not.toBeNull();
});

test('a native cancel nobody answered says it may still be running', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 3, executionScope: 'owner-unit', cooperativeCancelMeasured: true,
    cancellation: { state: 'unacknowledged', nativeGeneration: 3, nonce: 'c1' },
    controls: { directInput: true, cancellation: 'enabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native }) as never, h);
  expect(root.querySelector('[data-native-cancel-status]')?.textContent).toBe('No answer — may still be running.');
});

// A word this build does not know is not a confirmed stop, so the line says
// the session may still be running, in red, with the ×. A pick-up's unknown
// word is red too: it is a failure, not something to wait on.
test('a stop answered with an unknown word is red, dismissible, and says it may still be running', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({
    stop: { state: 'acknowledged', mode: 'stop', result: 'something-new', nonce: 'unknown-stop-1' },
  }), h);
  const banner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(banner.querySelector('.s-main')?.textContent).toBe('Failed (something-new). May still be running.');
  expect(banner.className).toContain('is-halt');
  expect(banner.querySelector('[data-dismiss]')).not.toBeNull();
});

test('a pick-up answered with an unknown word is red and dismissible', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({
    resume: { state: 'acknowledged', result: 'something-new', nonce: 'unknown-resume-1' },
  }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.querySelector('.s-main')?.textContent).toBe('Failed (something-new).');
  expect(banner.className).toContain('is-halt');
  expect(banner.querySelector('[data-dismiss]')).not.toBeNull();
});

test('the spawned pane offers its missing records in the same words as the conversation', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: true, gap: { count: 7 } },
  }) as never, h);
  expect(root.querySelector('[data-expand-native-gap]')?.textContent).toBe('Show 7 earlier');
});

// ---------- the thinking gears ----------
//
// Operator, verbatim: "change those messages to a little animation of two
// engines rotating in just above the text-box on the right." On the look:
// "Approve, mesh the gears".

const thinkingTokens = { type: 'system', subtype: 'thinking_tokens', estimated_tokens: 50, estimated_tokens_delta: 50 };
const gears = (root: HTMLElement) => root.querySelector('.composer [data-thinking]') as HTMLElement | null;

it('while the model thinks the gears show above the message box, and the box is not rebuilt', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('hi', 'user'))] }), h);
  const box = root.querySelector('.composer');
  expect(gears(root)?.hidden).toBe(true);
  renderSession(root, 'm1', running({ frames: [frame(1, text('hi', 'user')), frame(2, thinkingTokens)] }), h);
  expect(gears(root)?.hidden).toBe(false);
  expect(gears(root)?.getAttribute('role')).toBe('status');
  expect(gears(root)?.getAttribute('aria-label')).toBe('Thinking');
  expect(gears(root)?.querySelectorAll('svg')).toHaveLength(2);
  expect(root.querySelector('.composer')).toBe(box);
  renderSession(root, 'm1', running({ frames: [frame(1, text('hi', 'user')), frame(2, thinkingTokens), frame(3, text('done'))] }), h);
  expect(gears(root)?.hidden).toBe(true);
  expect(root.querySelector('.composer')).toBe(box);
});

it('with Thinking animation off the gears stay hidden and no strip is kept', () => {
  const root = document.createElement('div');
  const display = { formatMessages: true, thinkingAnimation: false };
  renderSession(root, 'm1', running({ frames: [frame(1, thinkingTokens)], display }), h);
  expect(gears(root)?.hidden).toBe(true);
  expect(root.querySelector('.session-column')?.hasAttribute('data-thinking-strip')).toBe(false);
  renderSession(root, 'm1', running({ frames: [frame(1, thinkingTokens)] }), h);
  expect(root.querySelector('.session-column')?.hasAttribute('data-thinking-strip')).toBe(true);
});

it('a stopped session shows no gears whatever its last record', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ frames: [frame(1, thinkingTokens)] }), h);
  expect(gears(root)?.hidden).toBe(true);
});

// ---------- a Claude Code found running inside a resident ----------

const foundRow = (over: Partial<ActivityRow> = {}): ActivityRow => ({
  id: 'found/owner-1/4242-987654321', name: 'experiments', state: 'running', last_activity: 5,
  harness: 'claude-code', workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1',
  origin: 'found', capabilities: { coordinator: false }, execution_kind: 'native',
  native_state: 'running', execution_scope: 'unknown',
  native_capabilities: {
    direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false,
  },
  ...over,
});
const stoppedChild: ActivityRow = {
  id: 'child-1', name: 'Review', state: 'stopped', last_activity: 1, harness: 'claude-code',
  workspace_id: 'ws', workspace_label: 'repo', parent_id: 'owner-1', origin: 'tunel-spawned',
  capabilities: { coordinator: false }, execution_kind: 'independent',
  execution_owner_id: 'child-1', authority_owner_id: 'child-1', execution_scope: 'owner-unit',
  native_capabilities: {
    direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false,
  },
};

// Operator, 2026-10-27: found sessions show "under their resident",
// read-only. Quantity: the words on the row, the control it opens with, and
// the selection boxes present while the pane is in edit mode.
test('a found row under its resident shows the label, its name and the hint, and no selection control in edit mode', () => {
  const root = document.createElement('div');
  const found = foundRow();
  const rows = [found, stoppedChild];
  const pane = (bulkRemoval?: ReturnType<typeof enterBulkSelection>) => running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: rows, unidentified: false, gap: null },
    allModels: rows, ...(bulkRemoval ? { bulkRemoval } : {}),
  });
  const onOpenFoundProcess = vi.fn();
  renderSession(root, 'owner-1', pane(), { ...h, onOpenFoundProcess });
  const item = root.querySelector(`[data-spawned-child="${found.id}"]`) as HTMLElement;
  const open = item.querySelector('[data-open-found]') as HTMLButtonElement;
  expect(open.querySelector('.spawned-task-label')?.textContent).toBe(FOUND_LABEL);
  expect(open.querySelector('.spawned-nickname')?.textContent).toBe('experiments');
  expect(item.querySelector('.hint')?.textContent).toBe(FOUND_HINT);
  // No sentence about its stop scope or its kind: it is not a native task.
  expect(item.textContent).not.toContain('Native task');
  expect(item.textContent).not.toContain('stop');
  open.click();
  expect(onOpenFoundProcess).toHaveBeenCalledExactlyOnceWith('owner-1', found.id);
  expect(h.onOpenSpawnedChild).not.toHaveBeenCalled();

  const bulk = selectAllBulkSelection(enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, { kind: 'children', parentId: 'owner-1' }), rows);
  renderSession(root, 'owner-1', pane(bulk), { ...h, onOpenFoundProcess });
  expect(root.querySelector(`[data-bulk-select="${found.id}"]`)).toBeNull();
  expect(root.querySelector('[data-bulk-select="child-1"]')).not.toBeNull();
  expect([...bulk.selected]).toEqual(['child-1']);
});

test('a found row whose folder could not be read carries no nickname', () => {
  const root = document.createElement('div');
  const found = foundRow({ name: 'found/owner-1/4242-987654321' });
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [found], unidentified: false, gap: null },
  }), h);
  const open = root.querySelector('[data-open-found]') as HTMLButtonElement;
  expect(open.textContent).toBe(FOUND_LABEL);
});

test('a found row does not take a launch name', () => {
  const rows = [foundRow({ name: 'experiments' })];
  expect(predictLaunchName('/home/op/experiments', rows)).toBe('experiments');
  const resident = { ...stoppedChild, id: 'r1', name: 'experiments', parent_id: undefined, origin: 'operator' };
  expect(predictLaunchName('/home/op/experiments', [...rows, resident])).toBe('experiments 2');
});

test('a bulk removal never names a found row', () => {
  const owner: ActivityRow = {
    ...stoppedChild, id: 'owner-1', name: 'Owner', parent_id: undefined, origin: 'operator',
    execution_owner_id: 'owner-1', authority_owner_id: 'owner-1',
  };
  // A stopped owner whose found row has not yet left the map: the found row
  // neither blocks the owner nor rides along in its removal.
  const rows = [owner, stoppedChild, foundRow()];
  expect(removalClosure(rows, 'owner-1').map((r) => r.id)).toEqual(['owner-1', 'child-1']);
  expect(closureBlocker(rows, owner)).toBeUndefined();
  const landing = selectAllBulkSelection(enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, { kind: 'all' }), rows);
  expect([...landing.selected]).toEqual(['owner-1', 'child-1']);
  const toggled = toggleBulkSelection(enterBulkSelection({
    active: false, selected: new Set(), confirming: false, outcomes: new Map(),
  }, { kind: 'all' }), 'owner-1', rows);
  expect([...toggled.selected]).toEqual(['owner-1', 'child-1']);
  expect(isBulkRemovalEligible(foundRow({ native_state: 'completed' }), { kind: 'children', parentId: 'owner-1' }, rows))
    .toBe(false);
});

test('a found row is counted with what its owner\'s Spawned pane lists', () => {
  const owner: ActivityRow = {
    ...stoppedChild, id: 'owner-1', name: 'Owner', state: 'running', parent_id: undefined, origin: 'operator',
  };
  const [workspace] = groupWorkspaces([owner, foundRow()]);
  expect(workspace!.counts.spawned).toBe(1);
  expect(workspace!.residents.map((r) => r.id)).toEqual(['owner-1']);
});
