// @vitest-environment jsdom
// Running and stopped sessions share one shell. Different shell keys
// would rebuild the screen on stop or resume and lose the composer.
// Check shell identity as well as each mode's behavior.
import { readFileSync } from 'node:fs';
import { test, expect, vi, beforeEach } from 'vitest';
import { sendIcon, COMPOSER_MAX_ROWS,
  type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';
import { ResidentHistoryWindow } from '../../src/views/session-tail.js';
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
import {
  GRANT_OUTCOME_PREVIEW, GRANT_PHASE_PREVIEW, GRANT_REASON_SENTENCE, RECORD_TITLE, SPAWN_OUTCOME_PREVIEW,
  SUB_AGENT_TITLE, UNKNOWN_RECORD_LABEL, WRITE_ACCESS_TITLE,
} from '../../src/model/trace-words.js';
import { clockTime } from '../../src/views/parts.js';

const titleOf = (row: Element | null) => row?.querySelector('[data-record-title]')?.textContent;
const previewOf = (row: Element | null) => row?.querySelector('[data-record-preview]')?.textContent;
const timeOf = (row: Element | null) => row?.querySelector('[data-record-time]')?.textContent;
import { slide, tapKnob } from '../gesture.js';
import { initialLifecycle, stopEvent, resumeEvent } from '../../src/model/lifecycle.js';
import type { ConnEvent } from '../../src/connection/conn.js';

// Send and Stop require a slide. Read `aria-disabled` because the sliders
// are not native buttons with a `disabled` property.
const unavailable = (c: Element | null): boolean => c?.getAttribute('aria-disabled') === 'true';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(() => true),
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
  mode: 'running', stateWord: 'running', frames: [], stop: null, resume: null, chat: null, ...over,
});
const stopped = (over: Partial<SessionState> = {}): SessionState =>
  ({ ...running(over), mode: 'stopped', stateWord: over.stateWord ?? 'stopped' });

// Operator bubbles require `tunel_origin: 'operator'`, the marker
// written by `deliver_chat`. Include it in user fixtures to avoid
// rendering operator messages as harness context.
const text = (t: string, role = 'assistant') => ({
  type: role,
  ...(role === 'user' ? { tunel_origin: 'operator' } : {}),
  message: { content: [{ type: 'text', text: t }] },
});
const bash = { type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Bash', input: { command: 'cargo test' } }] } };

test('the flip from running to stopped keeps the shell and what is in it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('hello'))] }), h);

  const shellBefore = root.firstElementChild;
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'half a thought';

  renderSession(root, 'm1', stopped(), h);

  // Check identity because a visually equal replacement is the failure.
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
    spawnedPane: { children: [child], unidentified: true },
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
    children: [], unidentified: false,
  } });
  renderSession(root, owner.id, state, h);
  const spawned = root.querySelector('[data-session-pane="spawned"]') as HTMLButtonElement | null;
  expect(spawned).not.toBeNull();
  expect(spawned?.textContent).toBe('Spawned');
  spawned?.click();
  expect(h.onOpenSpawnedPane).toHaveBeenCalledWith(owner.id);
  renderSession(root, owner.id, { ...state, pane: 'spawned' }, h);
  expect(root.querySelector('[data-spawned-pane]')?.hasAttribute('hidden')).toBe(false);
  expect(root.querySelector('[data-spawned-pane]')?.textContent).toContain('No sub-agents.');
});

test('Spawned Edit shares the stable top-right action cluster immediately before Files', () => {
  const root = document.createElement('div');
  const state = running({
    spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false },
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
  // Mutation: put back the inline size on Edit; the style check fails.
  expect(edit.className).toBe('btn--text');
  expect(files.classList.contains('icon-btn')).toBe(true);
  expect(files.classList.contains('files-btn')).toBe(true);
  for (const b of [edit, files, root.querySelector('[data-context-gauge]'), root.querySelector('[data-model-picker]')]) {
    expect(b?.getAttribute('style'), b?.outerHTML.slice(0, 60)).toBeNull();
  }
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

test('the_back_and_forward_brackets_are_the_same_size', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), { ...h, lastFile: 'notes/plan.md', onOpenFile: vi.fn() } as never);
  const left = root.querySelector('[data-back] svg') as SVGElement;
  const right = root.querySelector('[data-open-last-file] svg') as SVGElement;
  for (const svg of [left, right]) {
    expect(svg.getAttribute('width')).toBe('10');
    expect(svg.getAttribute('height')).toBe('20');
    expect(svg.getAttribute('viewBox')).toBe('0 0 10 20');
    expect(svg.getAttribute('stroke-width')).toBe('1.42');
    expect(svg.getAttribute('aria-hidden')).toBe('true');
  }
  expect(left.querySelector('path')?.getAttribute('d')).toBe('M9 1L1 10l8 9');
  expect(right.querySelector('path')?.getAttribute('d')).toBe('M1 1l8 9-8 9');
  expect((left as unknown as HTMLElement).style.marginRight).toBe('7px');
});

// Mutation: pass a listing origin for the forward bracket.
test('the_forward_bracket_appears_after_a_file_is_opened', () => {
  const root = document.createElement('div');
  const onOpenFile = vi.fn();
  renderSession(root, 'm1', running(), h as never);
  expect(root.querySelector('[data-open-last-file]')).toBeNull();
  renderSession(root, 'm1', running(), { ...h, lastFile: 'notes/plan.md' } as never);
  expect(root.querySelector('[data-open-last-file]')).toBeNull();
  renderSession(root, 'm1', running(), { ...h, lastFile: 'notes/plan.md', onOpenFile } as never);
  const fwd = root.querySelector('[data-open-last-file]') as HTMLButtonElement;
  expect(fwd.getAttribute('aria-label')).toBe('Open plan.md again');
  expect(fwd.previousElementSibling).toBe(root.querySelector('[data-open-files]'));
  fwd.click();
  expect(onOpenFile).toHaveBeenCalledWith('m1', 'notes/plan.md', { kind: 'chat' });
  // Mutation: retain the old path when the new last file has the same basename.
  renderSession(root, 'm1', running(), { ...h, lastFile: 'other/plan.md', onOpenFile } as never);
  (root.querySelector('[data-open-last-file]') as HTMLButtonElement).click();
  expect(onOpenFile).toHaveBeenLastCalledWith('m1', 'other/plan.md', { kind: 'chat' });
  renderSession(root, 'm1', running(), { ...h, lastFile: 'a/b.txt', onOpenFile } as never);
  expect(root.querySelector('[data-open-last-file]')?.getAttribute('aria-label')).toBe('Open b.txt again');
  renderSession(root, 'm1', running(), h as never);
  expect(root.querySelector('[data-open-last-file]')).toBeNull();
});

test('Back names the actual child-pane destination instead of the root workspace history', () => {
  const root = document.createElement('div');
  renderSession(root, 'child-1', running({ backTarget: 'spawned' }) as never, h);
  expect(root.querySelector('[data-back]')?.textContent).toBe('Spawned');
  expect(root.querySelector('[data-back] [data-back-bracket="left"]')).not.toBeNull();
  renderSession(root, 'child-1', running({ backTarget: 'conversation' }) as never, h);
  expect(root.querySelector('[data-back]')?.textContent).toBe('Chat');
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
  // Use the child-side envelope without `resolved_to`. That field
  // identifies an owner-side resolution marker.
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

test('Sub-agent source unverified stays labelled in the owner conversation after child attribution', () => {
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
  expect(source?.textContent).toContain('Sub-agent source unverified');
  expect(source?.querySelector('[data-native-source-diagnostic]')?.textContent)
    .toContain('not yet verified');
  expect((source as HTMLDetailsElement | null)?.open).toBe(false);
  expect(source?.querySelector('[data-unfold-text]')?.textContent).toContain('AskUserQuestion');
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
    spawnedPane: { children: [], unidentified: false },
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
    .toBe('Read-only. Message the parent instead.');
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).placeholder).toBe('Read-only');
  expect(root.querySelector('[data-pick-up]')).toBeNull();
  expect(root.querySelector('[data-cancel-native]')).toBeNull();
  expect(root.querySelector('[data-native-owner-stop]')).toBeNull();
  expect(root.querySelector('[data-native-owner-stop-limitation]')?.textContent)
    .toBe('Stop is not available here.');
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
      .toBe('Read-only. Message the parent instead.');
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
  const cancel = root.querySelector('[data-cancel-native]') as HTMLElement | null;
  // A sub-agent is never cancelled by a stray touch: a tap does nothing, a
  // slide on the red track cancels it.
  expect(cancel?.classList.contains('slider--halt')).toBe(true);
  tapKnob(cancel!);
  expect(h.onCancelNative).not.toHaveBeenCalled();
  slide(cancel!);
  expect(h.onCancelNative).toHaveBeenCalledWith('native-1', 9);
  const stop = root.querySelector('[data-native-owner-stop]') as HTMLElement | null;
  expect(stop?.textContent).toContain('Stop Coordinator and its sub-agents');
  expect(cancel?.textContent).toBe('Cancel');
  expect(cancel?.getAttribute('aria-label')).toBe('Cancel native-1');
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
  expect(stop?.textContent).toContain('Stop Spawned independent owner and its sub-agents');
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
    .toBe('Compacting is not available here.');

  const withOwnerFiles = {
    ...withContextAndModel,
    controls: { ...withContextAndModel.controls, fileRoot: true },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native: withOwnerFiles, row }) as never, h);
  expect(root.querySelector('.files-btn')).not.toBeNull();
  expect(root.querySelector('[data-native-scope-copy]')?.textContent)
    .toBe('Files belong to the parent.');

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

  expect(root.querySelector('[data-state="reconfiguring"]')?.textContent).toContain('Starting');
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

  expect(root.querySelector('[data-state="reconfiguring"]')?.textContent).toContain('Starting');
  expect(root.querySelector('[data-stop]')).not.toBeNull();
  expect(root.querySelector('[data-pick-up]')).toBeNull();
  expect(root.querySelector('[data-resume]')).toBeNull();
  expect(root.querySelector('[data-session-remove]')).toBeNull();
  expect(previewOf(root.querySelector('[data-grant-phase="awaiting-registration"]')))
    .toBe(GRANT_PHASE_PREVIEW['awaiting-registration']);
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

  const cancel = root.querySelector('[data-cancel-native]') as HTMLElement | null;
  expect(cancel?.getAttribute('aria-disabled')).toBe('true');
  slide(cancel!);
  expect(h.onCancelNative).not.toHaveBeenCalled();
  expect(root.querySelector('[data-native-cancel-status]')?.textContent)
    .toBe('Cancelling…');
  const stop = root.querySelector('[data-native-owner-stop]') as HTMLElement | null;
  expect(stop?.textContent).toBe('Stop Coordinator');
  expect(root.querySelector('[data-native-stop-scope]')?.textContent)
    .toBe('May keep running.');
  expect((root.querySelector('[data-native-scope-copy]') as HTMLElement | null)?.hidden).toBe(true);
  slide(stop!);
  expect(h.onStop).toHaveBeenCalledWith('owner-1');
});

// Keep folder and model context in the header rather than repeating
// per-turn initialization records in the conversation.
test('shows the folder and the model in the header, not in the conversation', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ dir: '/home/op/work', harnessModel: 'claude-opus-5' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('op/work');
  expect(header?.textContent).toContain('claude-opus-5');
});

// Long absolute paths can overflow and hide the model name. Preserve
// the informative final components on the line and the full path in a title.
test('the header names the end of a long path, not the whole of it', () => {
  const root = document.createElement('div');
  const dir = '/home/op/Programs/my_projects/tunel';
  renderSession(root, 'm1', running({ dir, harnessModel: 'claude-opus-5' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('…/my_projects/tunel');
  expect(header?.textContent).not.toContain('/home/op/Programs');
  expect(header?.getAttribute('title')).toBe(dir);
});

// The folder is available before the harness reports a model.
// Do not delay the folder while waiting for model context.
test('the header names the folder before the model is known', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ dir: '/home/op/work' }), h);
  const header = root.querySelector('[data-session-context]');
  expect(header?.textContent).toContain('op/work');
});

// Patch the existing context node when model information arrives.
// Reusing the shell must continue to preserve typed text and iOS focus.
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

// Keep Back and id in the non-scrolling `.session-column` bar so
// Back remains reachable through a long conversation. jsdom checks
// structure only. The device keyboard story measures the geometry.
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
  expect(back.textContent).toBe('Spawned');

  renderSession(root, 'm1', running({ backTarget: 'workspaces' } as SessionState), h);
  expect(root.querySelector('[data-back]')).toBe(back);
  expect(back.textContent).toBe('Workspaces');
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
  // The landing's Edit shape in red: the shared text button, sized by its
  // class rather than an inline style.
  expect(remove?.classList.contains('btn--text')).toBe(true);
  expect(remove?.classList.contains('is-halt')).toBe(true);
  expect(remove?.getAttribute('style')).toBeNull();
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
  expect(root.querySelector('[data-confirm-forget] h3')?.textContent).toBe('alpha');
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
    spawnedPane: { children: [independent, native, nested], unidentified: false },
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
    spawnedPane: { children: [independent, native, nested], unidentified: false },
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
    spawnedPane: { children: [child], unidentified: false },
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
  expect(root.querySelector('[data-confirm-forget] h3')?.textContent).toBe('Release reviewer');

  renderSession(root, 'm1', stopped({
    canRemove: true,
    removal: { ...removal, forget: { modelId: 'm1', state: 'acknowledged', result: 'forgotten' } },
    row: resident,
  }), h);
  expect(root.querySelector('[data-session-forget]')?.textContent)
    .toBe('Removed Release reviewer. Its folder is untouched.');
});

// Scope refusal dismissal to its removal request as on the landing.
// Pending removal must have no dismiss control.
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

// The `handing-off` and `unreachable` states require Stop. The server
// refuses Pick up for both. Supply contradictory stopped mode to prove
// the action reads `stateWord`, whose distinctions the mode loses.
// Use separate cases so one failure cannot skip the other state.
test.each(['handing-off', 'unreachable'] as const)(
  'a %s session offers Stop, not the Pick up the server would refuse',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), mode: 'stopped', stateWord }, h);
    expect(root.querySelector('[data-stop]')).toBeTruthy();
    expect(root.querySelector('[data-pick-up]')).toBeNull();
  },
);

// A completed handoff permits evidence-checked Pick up and offers no Stop.
// Supply contradictory running mode to prove the action reads `stateWord`,
// then invoke Pick up to verify routing. Pick up is a plain button.
// Stop requires a slide gesture through jsdom's document fallback.
test('a handed-off session offers Pick up, not Stop, and tapping it resumes', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', { ...running(), mode: 'running', stateWord: 'handed-off' }, h);
  expect(root.querySelector('[data-stop]')).toBeNull();
  const pickUp = root.querySelector('[data-pick-up]') as HTMLButtonElement;
  expect(pickUp).toBeTruthy();
  pickUp.click();
  expect(h.onResume).toHaveBeenCalledWith('m1', undefined);
});

// The stopped helper forces mode but must retain an explicit `stateWord`.
// Otherwise a handed-off fixture would silently render as stopped.
test('stopped() honours an explicit stateWord override', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stateWord: 'handed-off' }), h);
  expect(root.querySelector('[data-pick-up]')).toBeTruthy();
  const pill = root.querySelector('.state-slot [data-state]');
  expect(pill?.getAttribute('data-state')).toBe('handed-off');
});

// Both starting and running offer Stop. Preserve the action node
// through that transition so an in-progress gesture remains attached.
test('the action slot keeps its own node across a state word that still offers the same control', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', { ...running(), stateWord: 'starting' }, h);
  const before = root.querySelector('.action-slot')!.firstElementChild;
  expect(before).toBeTruthy();

  renderSession(root, 'm1', { ...running(), stateWord: 'running' }, h);
  expect(root.querySelector('.action-slot')!.firstElementChild).toBe(before);
});

// Stop and Pick up already distinguish plain running and stopped modes.
// Avoid repeating their state in a pill.
test.each(['running', 'stopped'] as const)(
  'the state pill stays silent for a plain %s session',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), stateWord }, h);
    expect(root.querySelector('.state-slot')!.firstElementChild).toBeNull();
  },
);

// The pill distinguishes starting, handing-off, handed-off and unreachable,
// which Stop versus Pick up cannot distinguish. Test each independently
// so failure on one does not skip the rest.
test.each(['starting', 'handing-off', 'handed-off', 'unreachable'] as const)(
  'the state pill names a %s session in its own word',
  (stateWord) => {
    const root = document.createElement('div');
    renderSession(root, 'm1', { ...running(), stateWord }, h);
    const pill = root.querySelector('.state-slot [data-state]');
    expect(pill?.getAttribute('data-state')).toBe(stateWord);
  },
);

// Resolve the Send handler at gesture time because the composer persists
// across mode changes. A draft typed before Stop becomes the resume prompt.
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
  expect(root.querySelector('[data-send]')).toBe(send);
  input.value = 'carry on with the resolver';
  input.dispatchEvent(new Event('input'));
  slide(send);
  expect(h.onResume).toHaveBeenCalledWith('m1', 'carry on with the resolver');
  expect(h.onSend).toHaveBeenCalledTimes(1);
});

// Keep the slider labeled Send in either mode. The separate Pick up
// button already names the stopped mode's action.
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
  expect(pickUp).toBeTruthy();          // The Pick up button names the mode-specific action.
  renderSession(root, 'm1', running(), h);
  expect(send.querySelector('.slider-label')?.textContent).toBe('Send');
});

// Update settled trace styling in both directions on the reused node.
// Keep the composer prompt stable because its text is a message whether
// sent live or passed as a resume prompt.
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

// Unrelated trace updates must not replace the halt control during
// a gesture. Rebuild the action bar only when its action changes.
test('an incoming frame does not rebuild the halt control under the thumb', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, text('one'))] }), h);
  const stopBtn = root.querySelector('[data-stop]');
  renderSession(root, 'm1', running({ frames: [frame(1, text('one')), frame(2, text('two'))] }), h);
  expect(root.querySelector('[data-stop]')).toBe(stopBtn);
});

test('there is exactly one halt control, and it is Stop', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  expect(root.querySelector('[data-interrupt]')).toBeNull();
  const stop = root.querySelector('[data-stop]') as HTMLElement;
  expect(stop).toBeTruthy();
  expect(stop.textContent).toContain('Stop');
  // A stationary tap must not stop work accidentally. Require a slide.
  tapKnob(stop);
  expect(h.onStop).not.toHaveBeenCalled();
  stop.click();
  expect(h.onStop).not.toHaveBeenCalled();
  slide(stop);
  expect(h.onStop).toHaveBeenCalledWith('m1');
});

// Sending stdin cannot be undone. A tap near the composer must not
// submit a partial message accidentally.
// A tap-only 48px Send disc can intercept a thumb reaching for the text box.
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
  expect(input.value).toBe('half a thou');

  slide(send);
  expect(h.onSend).toHaveBeenCalledWith('m1', 'half a thou');
});

// Show Send as disabled from first paint when no message exists,
// instead of offering an action that silently does nothing.
test('Send starts disabled with nothing typed, and an empty message does not fire onSend', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  expect(unavailable(send)).toBe(true);

  // Use the input event for typing and clearing, as a real field does.
  input.value = 'a start';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(false);
  input.value = '';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(true);

  // Attempt a full slide. A tap-only check would also pass a slider
  // that still sends empty messages after a completed gesture.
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

// Report every composer value change to the app, including programmatic
// clears and restores. Reporting keystrokes alone would leave its draft
// stale until the next shell build exposes the mismatch.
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
  // Clear the model draft too or the sent text would reappear when
  // the session shell is rebuilt.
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

// Without a link, Send marks delivery failed and redraws before
// `onSend` returns. Preserve the restored field and draft through
// that reentrant redraw, as for a later undelivered acknowledgement.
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

// Initialize a new shell from that session's draft rather than text
// in the previously mounted textarea.
test('a freshly built composer starts from the draft it is given', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ draft: 'half a thou' }), h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('half a thou');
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
  expect(after).toBe(input);
  expect(after.value).toBe('half-typed message');
  expect(document.activeElement).toBe(after);   // Losing focus dismisses the iOS keyboard.
  expect(root.textContent).toContain('step 2');
});

// Use a wrapping textarea so text beyond the phone width stays visible.
// Start at one row to avoid occupying unnecessary space.
test('the composer is a field that can hold more than one line', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const field = root.querySelector('[data-chat]') as HTMLElement;
  expect(field.tagName).toBe('TEXTAREA');
  expect(field.getAttribute('autocomplete')).toBe('off');
  expect(field.getAttribute('aria-label')).toBe('Message');
  expect((field as HTMLTextAreaElement).rows).toBe(1);
});

// Limit growth to `COMPOSER_MAX_ROWS`, then scroll internally
// to keep the composer from occupying the screen.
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

// The chat composer showed only two lines. It must grow to four, then scroll internally.
// jsdom
// checks explicit newlines. The device story for a four-line message box
// measures wrapping.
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

  const pending = withStop({ state: 'pending', mode: 'stop' });
  expect(pending.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('pending');
  expect(pending.textContent?.toLowerCase()).toContain('stopping');

  // A confirmed stop means the control plane checked that the resident exited.
  const done = withStop({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
  expect(done.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('acknowledged');
  expect(done.textContent?.toLowerCase()).toContain('stopped');

  // A failed kill is unconfirmed, so the model may still be running.
  const failed = withStop({ state: 'acknowledged', mode: 'stop', result: 'failed' });
  expect(failed.textContent?.toLowerCase()).toContain('may still be running');
  expect(failed.querySelector('[data-stop-status]')?.getAttribute('data-stop-result')).toBe('failed');

  const missing = withStop({ state: 'acknowledged', mode: 'stop', result: 'not-found' });
  expect(missing.textContent?.toLowerCase()).toContain('nothing');
  expect(missing.querySelector('[data-stop-status]')?.getAttribute('data-stop-result')).toBe('not-found');

  // An unanswered Stop cannot confirm exit. Show that uncertainty
  // instead of leaving pending status indefinitely.
  const silent = withStop({ state: 'unacknowledged', mode: 'stop' });
  expect(silent.querySelector('[data-stop-status]')?.getAttribute('data-stop-status')).toBe('unacknowledged');
  expect(silent.textContent?.toLowerCase()).toContain('no answer. it may still be running');

  expect(withStop(null).querySelector('[data-stop-status]')).toBeNull();
});

// Distinguish stop outcomes by icons as well as color, for readers
// who cannot distinguish the colors and for monochrome screenshots.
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
  // Failure and no answer share the warning icon: a message has one icon by tone.
  expect(new Set(marks).size).toBe(3);
  expect(marks[1]).toBe(marks[2]);
});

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
  // Assigning `.value` does not emit the input event a keystroke emits.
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

// Pending Pick up must show immediate feedback rather than appearing
// inert until the eventual result.
test('picking it up shows "picking it up" immediately, before any answer', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'pending' } }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.textContent).toContain('Picking it up');
});

// Give each resume outcome its own actionable explanation, especially
// handing-off, in-use and unreachable.
test('each resume outcome is spelled out, not collapsed into one message', () => {
  const outcomes: Record<string, string> = {
    resumed: 'Resumed.',
    'not-found': 'This resident no longer exists.',
    'already-running': 'Already running.',
    starting: 'Already starting.',
    'handing-off': 'Not yet handed off. Wait, then try again.',
    'in-use': 'Open in a terminal. Close it there, then try again.',
    'no-session': 'Nothing to pick up. It never started.',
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
  // No answer and failure share the warning icon.
  expect(icons.size).toBe(3);
});

test('a successful resume is confirmed on the screen that asked for it', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result: 'resumed' } }), h);
  const banner = root.querySelector('[data-resume-status]') as HTMLElement;
  expect(banner.getAttribute('data-resume-result')).toBe('resumed');
  expect(banner.textContent).toContain('Resumed');
});

test('a successful resume stays visible while activity still says starting', () => {
  const root = document.createElement('div');
  // Starting uses running shell mode without confirming the harness
  // is already running.
  renderSession(root, 'm1', running({
    stateWord: 'starting',
    resume: { state: 'acknowledged', result: 'resumed' },
  }), h);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();
});

// Activity and acknowledgement arrive independently. A running row may
// predate the receipt. Only a later valid models snapshot retires it
// in the model, so render the receipt while supplied in either mode.
test('a successful resume stays shown when the current row already says running', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ resume: { state: 'acknowledged', result: 'resumed' } }), h);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();
});

// The model owns receipt retirement on a valid snapshot. Draw a held
// acknowledgement even when the row now says unreachable.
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

// Retiring successful resume status must not hide pending, unanswered
// or refused requests the operator still needs to wait on or address.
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

// Disable both resume paths while pending to avoid minting duplicate
// nonces and sending duplicate signed requests.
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

  // Type a draft to isolate pending resume as the reason Send is disabled,
  // then complete a slide to exercise the actual submit path.
  input.value = 'and again';
  input.dispatchEvent(new Event('input'));
  expect(unavailable(send)).toBe(true);
  slide(send);
  expect(h.onResume).not.toHaveBeenCalled();

  renderSession(root, 'm1', stopped({ resume: { state: 'acknowledged', result: 'failed' } }), h);
  expect((root.querySelector('[data-pick-up]') as HTMLButtonElement).disabled).toBe(false);
});

// Clear submitted resume text so the composer cannot imply it remains unsent.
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

// After clearing a resume prompt, run `growToFit` as Send does.
// Otherwise the empty composer stays expanded until the next keystroke.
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

// Restore the draft supplied by `app.ts` when a new session shell opens.
test('an initial draft appears in a freshly built composer', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ draft: 'half a thou' }), h);
  expect((root.querySelector('[data-chat]') as HTMLInputElement).value).toBe('half a thou');
});

// A message sent before the resident shim connects is refused after
// the composer clears. Restore the editable draft, not only the failed
// bubble, so the operator can retry or revise the words.
test('an undelivered send restores the text to the composer, not just the failed-delivery bubble', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  expect(input.value).toBe(''); // Start from the cleared post-send field.

  renderSession(root, 'm1', running({ chat: { text: 'are you there?', reason: 'resident m1 is not connected', nonce: 'n1' } }), h);
  expect(input.value).toBe('are you there?');
  expect(root.querySelector('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
});

// Restore a failed draft once per failure. Repeated redraws must not
// refill a field the operator has since cleared or begun replacing.
test('a restored draft is not refilled after the operator empties it again', () => {
  const root = document.createElement('div');
  const chat = { text: 'are you there?', reason: 'resident m1 is not connected', nonce: 'n1' };
  renderSession(root, 'm1', running({ chat }), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  expect(input.value).toBe('are you there?');

  input.value = '';
  input.dispatchEvent(new Event('input'));
  renderSession(root, 'm1', running({ chat }), h); // Simulate an unrelated redraw with the same failure.
  expect(input.value).toBe('');
});

// A late refusal for an older message must not overwrite a new draft.
test('a restored draft never overwrites text the operator is already typing', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running(), h);
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  input.value = 'something else entirely';
  input.dispatchEvent(new Event('input'));

  renderSession(root, 'm1', running({ chat: { text: 'are you there?', reason: 'not connected', nonce: 'n1' } }), h);
  expect(input.value).toBe('something else entirely');
});

test('a rerender does not yank the scroll position away from settled history', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, { type: 'result', subtype: 'success', result: `step ${n}` });
  renderSession(root, 'm1', stopped({ frames: [f(1), f(2)] }), h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  tail.scrollTop = 100; // Keep 500px from the bottom, beyond the 8px following threshold.

  renderSession(root, 'm1', stopped({ frames: [f(1), f(2), f(3)] }), h);
  expect(tail.scrollTop).toBe(100);
});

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
  // Use structural styling to distinguish roles as well as color.
  expect(user.className).not.toBe(model.className);
});

// Construct the timestamp from local components so `clockTime()`
// has the same expected output in every runner time zone.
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
  expect(titleOf(d)).toBe('Bash');
  expect(previewOf(d)).toBe('cargo test');
  expect(d.querySelector('[data-unfold-text]')!.textContent).toContain('cargo test');
});

// Approval must display the requested command, not only a tool name.
// The card behavior is tested in `test/views/approval.test.ts`. These
// session tests check routing, whether the resident can receive a decision,
// and whether another trace record has already resolved the request.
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
  // Check the visible summary. A command found only in the hidden raw
  // JSON would pass a whole-card text check without informing the operator.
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
  expect(row.textContent).toContain('Answered.');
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

// The `drop_pending_approvals` operation removes dead residents' requests
// without resolution records. Hide controls for requests that no longer
// exist even though their stored cards remain unresolved.
test('a card whose session is no longer running offers nothing to tap', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ frames: [frame(1, approvalRequest)] }), h);
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-decline]')).toBeNull();
  expect(root.querySelector('[data-approval-closed]')).toBeTruthy();
});

// Resolution follows the card in the trace, so drawing the request
// requires information from later records too.
test('an outcome further down the trace retires the card that asked', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, approvalRequest), frame(2, approvalResolved)] }), h);
  expect(root.querySelector('[data-approval="req-1"]')).toBeTruthy();
  expect(root.querySelector('[data-approve]')).toBeNull();
  expect(root.querySelector('[data-approval="req-1"] [data-approval-closed]')).toBeTruthy();
  expect(root.querySelector('[data-approval-resolved="req-1"]')).toBeNull();
});

// Both a dropped rule and a plain Allow record `suggestion_applied: false`.
// Consult the request to distinguish them. Rendering through `renderSession`
// checks that the request's offer reaches the outcome row.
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
    .toBe('Rule not saved.');
});

// Both real phone permission requests observed had no offers, and plain
// Allow also records false. Do not imply a failed rule save when
// no rule was offered.
test('an allow on a card that offered no rule says nothing about rules', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1',
    running({ frames: [frame(1, approvalRequest), frame(2, allowedNoRule)] }), h);
  // Nothing to add to the card's closed line, so no footnote at all.
  expect(root.querySelector('[data-approval-resolved="req-1"]')).toBeNull();
  expect(root.querySelector('[data-suggestion-applied]')).toBeNull();
});

// An arriving resolution must update the earlier card as well as add
// its own row. Ordinary suffix appending would leave controls active
// for a request the harness already resolved.
test('an outcome arriving retires the card above it, which was already drawn', () => {
  const root = document.createElement('div');
  const asked = frame(1, approvalRequest);
  renderSession(root, 'm1', running({ frames: [asked] }), h);
  expect(root.querySelector('[data-approve]')).toBeTruthy();

  renderSession(root, 'm1', running({ frames: [asked, frame(2, approvalResolved)] }), h);

  expect(root.querySelector('[data-approval="req-1"] [data-approval-closed]')).toBeTruthy();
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
  // An undelivered decision is retryable because the harness did not receive it.
  expect((root.querySelector('[data-approve]') as HTMLButtonElement).disabled).toBe(false);
});

// A full tail rebuild discards DOM-only selections. Open a gap to
// exercise restoration: ordinary records append without replacing the card.
// Share frame objects because `TraceCache` cannot supply a new object
// for a stored sequence. Otherwise the test would rebuild through
// a trigger production does not produce.
test('a multi-select choice survives the tail being drawn in full under it', () => {
  const root = document.createElement('div');
  const frames = [frame(1, questionRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-option="Spaces"]') as HTMLButtonElement).click();

  renderSession(root, 'm1', running({ frames }), h);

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

// Restore from `data-option-key`, including question position, because
// labels may repeat across questions. Open a gap to exercise rebuilding
// rather than appending beside the unchanged card.
test('a rescued choice comes back under the question it was made under', () => {
  const root = document.createElement('div');
  const frames = [frame(1, twoQuestionRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-option-key="1:Yes"]') as HTMLButtonElement).click();

  renderSession(root, 'm1', running({ frames }), h);

  expect(root.querySelector('[data-option-key="1:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(root.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('false');
  (root.querySelector('[data-answer]') as HTMLButtonElement).click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-2q', { decision: 'answer', reply: 'Yes' });
});

// Rebuilding between pointerdown and click loses a single-select answer
// without a confirm step to retry. On a phone an activity map four seconds
// after card arrival caused that loss. jsdom cannot hold a captured gesture
// through redraw, so check button identity. Supply fresh arrays over
// unchanged frame objects, matching the cache's immutable ring slices.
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
// Activity updates folder and `last_activity`, neither of which changes
// the trace rows in this running-session fixture.
const mapped = (over: Partial<SessionState> = {}): SessionState =>
  running({ frames: cardFrames.slice(), dir: '/home/op/work', ...over });

test('an activity map leaves the option button it lands on the same node, still answerable', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]') as HTMLButtonElement;

  // Update activity-derived state while leaving trace inputs unchanged.
  renderSession(root, 'm1', mapped({ dir: '/home/op/other' }), h);

  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

// Check added rows as well as retained identity so a view that never
// updates cannot pass. Appending should change row count without
// rebuilding an earlier approval card.
test('a record arriving on the trace adds its row and leaves the rows above it standing', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]') as HTMLButtonElement;
  const rowsBefore = root.querySelectorAll('[data-tail] > [data-key]').length;

  renderSession(root, 'm1', mapped({ frames: [...cardFrames, frame(2, text('still going'))] }), h);

  expect(root.textContent).toContain('still going');
  expect(root.querySelectorAll('[data-tail] > [data-key]').length).toBe(rowsBefore + 1);

  // Verify identity and handler behavior: replacing a single-select button
  // during a tap loses the answer without a confirmation step to retry.
  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

// A full ring evicts from the front while appending, so count alone
// cannot identify retained frames. Update the two ends while preserving
// the middle rows the operator may be reading.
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
  // Check both node identity and its handler so an inert surviving card
  // cannot pass.
  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
  before.click();
  expect(h.onApproval).toHaveBeenCalledWith('m1', 'req-1q', { decision: 'answer', reply: 'Spaces' });
});

test('a middle backfill appears in order without replacing an open card', () => {
  const root = document.createElement('div');
  const oldest = frame(1, text('the oldest thing here'));
  const card = frame(3, singleQuestionRequest);
  renderSession(root, 'm1', mapped({ frames: [oldest, card] }), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({
    frames: [oldest, frame(2, text('a record from the gap')), card],
  }), h);

  expect(Array.from(root.querySelectorAll('[data-history-row]')).map((row) => row.getAttribute('data-history-row')))
    .toEqual(['1:0', '2:0', '3:0']);
  expect(root.querySelector('[data-option="Spaces"]')).toBe(before);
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

test('a message coming back undelivered rebuilds the tail', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', mapped(), h);
  const before = root.querySelector('[data-option="Spaces"]');

  renderSession(root, 'm1', mapped({ chat: { text: 'ship it', reason: 'not connected', nonce: 'n1' } }), h);

  expect(root.querySelector('[data-option="Spaces"]')).not.toBe(before);
  expect(root.querySelector('[data-chat-status="undelivered"]')!.textContent).toContain('ship it');
});

// Pass the full `unreachable` word to approval cards. Requests remain
// pending, but a decision without a connected shim would resolve without
// reaching the harness. A running boolean loses that distinction.
test('an unreachable session offers no decision and does not claim the question is gone', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({
    stateWord: 'unreachable', frames: [frame(1, approvalRequest)],
  }), h);
  expect(root.querySelector('[data-approve]')).toBeNull();
  const said = root.querySelector('[data-approval-closed]')!.textContent!;
  expect(said).toBe('Lost contact. Stop it to cancel this question.');
  expect(said).not.toMatch(/ended/i);
});

// A state change arriving with a record must close earlier controls too.
// Use `unreachable`, a state word whose change alone triggers rebuilding.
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
    .toBe('Lost contact. Stop it to cancel this question.');
});

// A decision acknowledgement and a trace record can arrive together.
// Update the earlier card's banner rather than only appending the record.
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

// Preserve both open and closed card states on a full rebuild or folded
// cards reopen by default. Use a gap trigger: an append would not
// replace the node and cannot test restoration.
test('a folded card stays folded when the tail is drawn in full under it', () => {
  const root = document.createElement('div');
  const frames = [frame(1, approvalRequest)];
  renderSession(root, 'm1', running({ frames }), h);
  const card = root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement;
  expect(card.open).toBe(true);
  card.open = false;

  renderSession(root, 'm1', running({ frames }), h);

  expect((root.querySelector('[data-approval="req-1"]') as HTMLDetailsElement).open).toBe(false);
});

// Share immutable frame objects as `TraceCache.append` does for existing
// sequences. An ordinary append must preserve the folded card by retaining
// its node, without needing to restore disclosure state.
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

// Retain tool disclosures during live appends so they stay readable.
// Share cached frame objects to exercise that append path rather than
// force a rebuild with replacements the cache would not produce.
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

// Test modes independently so the first failure cannot skip the
// other mode as it would inside a single test loop.
test.each(['running', 'stopped'] as const)(
  'an expanded tool disclosure survives the tail being drawn in full, in %s mode',
  (mode) => {
    const root = document.createElement('div');
    const frames = [toolFrame(1, 'Bash')];
    renderSession(root, 'm1', { ...running(), mode, frames }, h);
    (root.querySelector('[data-tool="Bash"]') as HTMLDetailsElement).open = true;

    // Open a gap to force a full rebuild. Appending a record leaves the
    // disclosure untouched and cannot check restoration.
    renderSession(root, 'm1', { ...running(), mode, frames }, h);
    expect((root.querySelector('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);
  },
);

test('a gap marker appearing does not move which disclosure is open', () => {
  const root = document.createElement('div');
  const frames = [toolFrame(1, 'Bash'), toolFrame(2, 'Read')];
  renderSession(root, 'm1', running({ frames }), h);
  (root.querySelector('[data-tool="Read"]') as HTMLDetailsElement).open = true;

  // Prepending a gap shifts every positional index. Restore disclosure
  // state by record key to avoid opening the wrong row.
  renderSession(root, 'm1', running({ frames }), h);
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
  // Keep the omission note at its record's position to locate missing content.
  expect(note.getAttribute('data-omitted-bytes')).toBe('204830');
  expect(titleOf(note)).toBe(RECORD_TITLE);
  // The line names no byte count; the count stays on the row for inspection.
  expect(previewOf(note)).toBe('Too large to show.');
  expect(titleOf(first)).not.toBe(RECORD_TITLE);
  expect(titleOf(last)).not.toBe(RECORD_TITLE);
});

test('a withheld record with no text of its own still says what happened', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { omitted_bytes: 99000 })] }), h);
  const line = root.querySelector('[data-omitted-bytes]') as HTMLElement;
  expect(previewOf(line)).toBe('Too large to show.');
  expect(line.getAttribute('data-omitted-bytes')).toBe('99000');
});

test('the session offers a way back to the list', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames: [frame(1, { type: 'result', subtype: 'success', result: 'step 1' })] }), h);
  const back = root.querySelector('[data-back]') as HTMLElement;
  expect(back).toBeTruthy();
  back.click();
  expect(h.onBack).toHaveBeenCalled();
});

// Back belongs to the reused shell and must remain available
// through trace updates and stops.
test('the way back survives a rerender and a mode flip', () => {
  const root = document.createElement('div');
  const f = (n: number): Frame => frame(n, { type: 'result', subtype: 'success', result: `step ${n}` });
  renderSession(root, 'm1', running({ frames: [f(1)] }), h);
  renderSession(root, 'm1', running({ frames: [f(1), f(2)] }), h);
  expect(root.querySelector('[data-back]')).toBeTruthy();
  renderSession(root, 'm1', stopped({ frames: [f(1), f(2)] }), h);
  expect(root.querySelector('[data-back]')).toBeTruthy();
});

// Interpret the icon's absolute move followed by relative lines.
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

// Check the plane's apex and opposite notch geometry. Merely finding
// an icon would not prove that it points in the sending direction.
test('the send icon points the way the message goes', () => {
  const d = sendIcon().querySelector('path')!.getAttribute('d')!;
  const points = vertices(d);
  const meanX = points.reduce((sum, p) => sum + p.x, 0) / points.length;
  const apex = points.reduce((far, p) => (Math.abs(p.x - meanX) > Math.abs(far.x - meanX) ? p : far));

  expect(apex.x).toBeGreaterThan(meanX);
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
  // Use plain display to compare exact line breaks. Formatted display
  // separates paragraphs and is covered in `trace.test.ts`.
  renderSession(root, 'm1', running({
    frames: [frame(1, text('one\n\ntwo'))], display: { formatMessages: false, thinkingAnimation: true },
  }), h);
  expect((root.querySelector('.tbubble') as HTMLElement).textContent).toBe('one\n\ntwo');
});

// Render the results of `model/lifecycle.ts` stop and resume events
// through the full view. Pure transition tests in `test/model/lifecycle.test.ts`
// do not use jsdom and cannot verify the displayed banners.
function stopClearingEvent(nonce: string, result: string): Extract<ConnEvent, { kind: 'stop' }> {
  return { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result };
}
// Apply the pending stop before its answer. The model rejects only
// a different pending nonce. An answer with no entry still applies.
function stoppedClearing(s: typeof initialLifecycle, nonce: string): typeof initialLifecycle {
  s = stopEvent(s, { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'pending' });
  return stopEvent(s, stopClearingEvent(nonce, 'stopped'));
}
function resumeClearingEvent(nonce: string, state: 'pending' | 'acknowledged' | 'unacknowledged', result?: string): Extract<ConnEvent, { kind: 'resume' }> {
  return { kind: 'resume', modelId: 'm1', nonce, state, result };
}

// Concurrent Stop and Pick up clear each other's entries. An answer that
// finds no entry must still apply. Otherwise a `resumed` answer arriving
// after the Stop answer leaves a stopped banner on a running session.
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

// A later stop cycle must replace the earlier successful resume banner.
test('stop -> resume -> stop again: the stopped view shows only the current stop banner', () => {
  let s = stoppedClearing(initialLifecycle, 'n1');
  // Supply the successful receipt held after the first resume.
  const resumes = new Map(s.resumes);
  resumes.set('m1', { state: 'acknowledged', result: 'resumed' });
  s = { ...s, resumes };

  s = stoppedClearing(s, 'n2');

  const root = document.createElement('div');
  renderSession(root, 'm1', stopped({ stop: s.stops.get('m1') ?? null, resume: s.resumes.get('m1') ?? null }), h);

  const stopBanner = root.querySelector('[data-stop-status]') as HTMLElement;
  expect(stopBanner.textContent).toContain('Stopped');
  expect(root.querySelector('[data-resume-status]')).toBeNull();
});

// After successful Pick up, remove the stop banner so it cannot
// claim the resumed resident is stopped.
test('stop -> resume: a session running again shows no stop banner', () => {
  let s = stoppedClearing(initialLifecycle, 'n1');
  s = resumeEvent(s, resumeClearingEvent('n2', 'pending'));
  s = resumeEvent(s, resumeClearingEvent('n2', 'acknowledged', 'resumed'));

  const root = document.createElement('div');
  renderSession(root, 'm1', running({ stop: s.stops.get('m1') ?? null, resume: s.resumes.get('m1') ?? null }), h);

  expect(root.querySelector('[data-stop-status]')).toBeNull();
  expect(root.textContent).not.toContain('Stopped.');
});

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
    spawnedPane: { children: [], unidentified: false,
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
    spawnedPane: { children: [], unidentified: false,
      finished: { total: 3, failed: 0, topId: 'owner-1', phase: 'idle', rows: [] } },
  }), h);
  expect(root.querySelector('[data-finished-children]')?.textContent).toContain('3 finished');
  expect(root.querySelector('[data-finished-children]')?.textContent).not.toContain('failed');
});

test('no_count_row_when_nothing_is_finished', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: false,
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
    spawnedPane: { children: [live], unidentified: false,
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
    spawnedPane: { children: [], unidentified: false,
      finished: { total: 3, failed: 1, topId: 'owner-1', phase: 'walking', rows: [first], next: '1:first' } },
  }), h);
  const end = root.querySelector('[data-finished-children]') as HTMLElement;
  expect(end.textContent).toContain('Showing 1. Tap for more.');
  (end.querySelector('button') as HTMLButtonElement).click();
  expect(h.onListFinishedChildren).toHaveBeenCalledWith('owner-1', 'owner-1', '1:first');
});

// Recent spawned agents must appear first so they are quick to identify.
test('the Spawned list draws immediate children newest first whatever order they arrived in', () => {
  const root = document.createElement('div');
  const children = [
    spawnedChild('older', { name: 'Older', last_activity: 100 }),
    spawnedChild('newest', { name: 'Newest', last_activity: 300 }),
    spawnedChild('middle', { name: 'Middle', last_activity: 200 }),
  ];
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false },
  }), h);
  const drawn = Array.from(root.querySelectorAll('[data-spawned-child]')).map((node) => node.getAttribute('data-spawned-child'));
  expect(drawn).toEqual(['newest', 'middle', 'older']);
});

// Returning from Spawned sometimes moved the conversation to the top, hiding the
// latest messages that should be shown on return.
test('returning to Conversation from Spawned lands on the latest messages, not the top', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, text(`message ${n}`));
  const state = running({
    frames: [f(1), f(2), f(3)], spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false },
  });
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  // Simulate an engine losing scroll position when the tail is hidden
  // after the reader has scrolled back.
  tail.scrollTop = 100;
  renderSession(root, 'owner-1', { ...state, pane: 'spawned' }, h);
  tail.scrollTop = 0;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  expect(tail.hidden).toBe(false);
  expect(tail.scrollTop).toBe(600);

  // An ordinary conversation refresh must preserve the scrollback position.
  tail.scrollTop = 100;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation', frames: [f(1), f(2), f(3), f(4)] }, h);
  expect(tail.scrollTop).toBe(100);
});

test('a conversation first drawn behind the Spawned pane opens at the bottom when Conversation is chosen', () => {
  const root = document.createElement('div');
  const f = (n: number) => frame(n, text(`message ${n}`));
  const state = running({
    frames: [f(1), f(2)], spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false },
  });
  // Returning from a child rebuilds the parent shell with Spawned selected.
  renderSession(root, 'owner-1', { ...state, pane: 'spawned' }, h);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  Object.defineProperty(tail, 'scrollHeight', { value: 900, configurable: true });
  Object.defineProperty(tail, 'clientHeight', { value: 300, configurable: true });
  tail.scrollTop = 0;
  renderSession(root, 'owner-1', { ...state, pane: 'conversation' }, h);
  expect(tail.scrollTop).toBe(600);
});

// Several unattributed native activity sections appeared expanded at the bottom of
// the Spawned list without explaining their purpose.
test('the Spawned pane shows no unidentified row when nothing is unidentified', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1')], unidentified: false },
  }), h);
  const pane = root.querySelector('[data-spawned-pane]')!;
  expect(pane.querySelector('[data-spawned-unidentified]')).toBeNull();
  expect(pane.textContent).not.toMatch(/unidentified|unattributed|unmatched/i);
});

test('the unidentified row is one ordinary row below the children, read-only and greyed', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('c1', { name: 'Review' })], unidentified: true },
  }), h);
  const pane = root.querySelector('[data-spawned-pane]')!;
  const rows = [...pane.querySelectorAll('[data-spawned-child]')];
  expect(rows.map((row) => row.getAttribute('data-spawned-child'))).toEqual(['c1', 'unidentified:owner-1']);
  const row = pane.querySelector('[data-spawned-unidentified]')!;
  expect(row.getAttribute('aria-label')).toBe('Unidentified sub-agent');
  expect(row.querySelector('[data-status-dot]')?.getAttribute('data-status-dot')).toBe('unknown');
  expect(row.textContent).toContain('Read-only');
  expect(pane.querySelector('details')).toBeNull();
});

// Two conversation buttons were both labelled Spawned: one opened the list of all
// sub-agents, the other the child that counted from 1 to 10 in one response.
test('a typed link to one child is named for that child and a generic event says it opens the list', () => {
  const root = document.createElement('div');
  const delegation = (itemId: string, childIds: string[]) => ({
    type: 'tunel', subtype: 'native_delegation', item_id: itemId, thread_ids: [], child_ids: childIds, raw: {},
  });
  renderSession(root, 'owner-1', running({
    frames: [frame(1, delegation('d-1', ['child-1'])), frame(2, delegation('d-2', []))],
    allModels: [spawnedChild('child-1', { name: 'Counter' })],
    spawnedPaneAvailable: true,
    spawnedPane: { children: [spawnedChild('child-1', { name: 'Counter' })], unidentified: false },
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

// Sub-agent messages appeared repeatedly in the main conversation and must be excluded.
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
  const foreign: Frame = { ...frame(2, receipt), channel: 'trace/child-1' };
  renderSession(root, 'm1', running({ frames: [frame(1, text('parent words')), foreign] }), h);
  const tail = root.querySelector('.trace-tail')!;
  expect(tail.textContent).toContain('parent words');
  expect(tail.textContent).not.toContain('child words');
  // The native child's pane must still draw the receipt from its own channel.
  const child = document.createElement('div');
  renderSession(child, 'child-1', running({ frames: [foreign], native: {
    nativeGeneration: 1, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  } }), h);
  expect(child.querySelector('.trace-tail')?.textContent).toContain('child words');
});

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
      expect(disclosure.querySelector('summary')?.textContent).toBe('Sub-agent notice');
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
      expect(disclosure.querySelector('summary')?.textContent).toBe('Sub-agent notice');
      expect(disclosure.querySelector('[data-unfold-text]')?.textContent)
        .toContain(JSON.stringify(evidence[index]!.body, null, 2));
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

test('a Codex answer moderation withheld draws one bubble and none of its words', () => {
  for (const [mode, display, preview] of [
    ['hide', { version: 1, mode: 'hide', replacement: { kind: 'wellbeingPromptHelpline' } }, 'Replaced by a helpline notice.'],
    ['block', { version: 1, mode: 'block', reason: { kind: 'cyber', trustedAccess: null } }, 'Blocked by moderation.'],
  ] as const) {
    const root = document.createElement('div');
    const frames = [frame(1, { item: {
      type: 'agentMessage', id: 'i1', text: 'SECRET', moderation: { moderated: true, display },
    } })];
    renderSession(root, 'm1', running({ harness: 'codex', frames }), h);
    const rows = root.querySelectorAll('.trace-tail [data-line]');
    expect(rows, mode).toHaveLength(1);
    const row = rows[0]!;
    expect(row.classList.contains('record-bubble'), mode).toBe(true);
    expect(titleOf(row), mode).toBe('Answer withheld');
    expect(previewOf(row), mode).toBe(preview);
    // A disclosure's root is itself the `details`, so check the row too.
    expect(row.matches('details, [data-unfold]'), mode).toBe(false);
    expect(row.querySelector('details, [data-unfold]'), mode).toBeNull();
    expect(root.innerHTML, mode).not.toContain('SECRET');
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
    spawnedPane: { children: models, unidentified: false } };
  // Reuse frame objects as the cache does because the tail compares identity.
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
  // Coalesce only consecutive links. Parent text separates runs.
  expect(links).toHaveLength(2);
  const first = links[0]!.closest('[data-native-delegation]')!;
  expect(first.getAttribute('data-delegation-count')).toBe('3');
  expect(first.getAttribute('data-delegation-status')).toBe('completed');
  expect(first.textContent).toContain('completed');
  expect(first.textContent).not.toContain('running');
  expect(links[0]!.textContent).toBe('Open Counter');
  links[0]!.click();
  expect(h.onOpenSpawnedChild).toHaveBeenCalledWith('owner-1', 'child-1');
  // Generic list links are separate actions and must not coalesce.
  expect(tail.querySelectorAll('[data-native-spawned-link]:not([data-open-spawned-child])')).toHaveLength(2);
  expect(tail.querySelectorAll('[data-native-delegation]')).toHaveLength(4);

  // A generic link separates the next child-specific run.
  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(0, 9) }), h);
  expect(tail.querySelectorAll('[data-open-spawned-child="child-1"]')).toHaveLength(3);
  // A live receipt must coalesce through splicing without a full rebuild.
  renderSession(root, 'owner-1', running({ ...base, frames: all }), h);
  const after = Array.from(tail.querySelectorAll('[data-open-spawned-child="child-1"]')) as HTMLButtonElement[];
  expect(after).toHaveLength(3);
  const last = after[2]!.closest('[data-native-delegation]')!;
  expect(last.getAttribute('data-delegation-count')).toBe('2');
  expect(last.getAttribute('data-delegation-status')).toBe('failed');
});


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

  // Hide child detail in parent and foreign-channel views.
  // Owner-side resolution markers must never draw conversation rows.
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
    spawnedPane: { children: models, unidentified: false } };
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

  // On front eviction, trim the coalesced row to match a fresh draw
  // without replacing unrelated rows.
  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(1) }), h);
  expect(tail.querySelector('[data-role="assistant"]')).toBe(words);
  expect(tail.querySelector('[data-delegation-child="child-1"]')?.getAttribute('data-delegation-count')).toBe('2');
  const fresh = document.createElement('div');
  renderSession(fresh, 'owner-1', running({ ...base, frames: all.slice(1) }), h);
  expect(tail.innerHTML).toBe(fresh.querySelector('.trace-tail')!.innerHTML);

  renderSession(root, 'owner-1', running({ ...base, frames: all.slice(3) }), h);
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
  expect(tail.textContent).toContain('child collaboration words');
  expect(tail.querySelector('[data-native-activity="early"]')).not.toBeNull();
});

// Place a small status circle to the left of each spawned child, green for active
// and red for inactive, so active agents can be identified.
test('native task labels lead, nicknames disambiguate duplicates, and actions keep stable IDs', () => {
  const root = document.createElement('div');
  const children = ['Hume', 'Newton'].map((name, i) => spawnedChild(`native-${i}`, {
    name, execution_kind: 'native', native_task_label: 'astra_pwa_correction',
  }));
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false },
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
    spawnedPane: { children, unidentified: false },
    allModels: children,
    bulkRemoval: enterBulkSelection({ active: false, selected: new Set(), confirming: false, outcomes: new Map() },
      { kind: 'children', parentId: 'owner-1' }),
  }), h);
  for (const child of children) {
    expect(root.querySelector(`[data-bulk-select="${child.id}"]`)?.getAttribute('aria-label'))
      .toBe(`astra_pwa_correction (${child.name})`);
  }
});

// Place a status dot before each spawned name and expose equivalent
// words to screen readers without adding visible status text.
test('every Spawned row starts with a three-state status dot that is spoken, not written', () => {
  const root = document.createElement('div');
  const children = [
    spawnedChild('live', { name: 'Live', state: 'running', last_activity: 3 }),
    spawnedChild('done', { name: 'Done', state: 'stopped', last_activity: 2 }),
    spawnedChild('lost', { name: 'Lost', state: 'unreachable', last_activity: 1 }),
    spawnedChild('native-done', { name: 'Native done', state: 'running', last_activity: 0,
      origin: 'native', execution_kind: 'native', native_state: 'detached' }),
    spawnedChild('native-ok', { name: 'Native ok', state: 'running', last_activity: 0,
      origin: 'native', execution_kind: 'native', native_state: 'completed' }),
    spawnedChild('native-bad', { name: 'Native bad', state: 'running', last_activity: 0,
      origin: 'native', execution_kind: 'native', native_state: 'failed' }),
  ];
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children, unidentified: false },
  }), h);
  const expected: Record<string, [string, string]> = {
    live: ['active', 'Active'], done: ['finished', 'Stopped'],
    lost: ['unknown', 'Status unknown'], 'native-done': ['finished', 'Stopped'],
    'native-ok': ['finished', 'Finished'], 'native-bad': ['failed', 'Failed'],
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
    const visible = Array.from(item.querySelectorAll(':scope *:not(.vh):not(.hint)'))
      .filter((node) => node.children.length === 0).map((node) => node.textContent ?? '');
    expect(visible.join(' ')).not.toMatch(/Active|Finished|Failed|Stopped|Status unknown/);
  }
  expect(root.querySelectorAll('[data-spawned-child] [data-status-dot]')).toHaveLength(6);
});

/** A read-only sub-agent whose parent can relay a message for it. */
const relayState = () => {
  const base = nativeChildState({ frames: [] });
  return { ...base, row: spawnedChild('child-1'),
    native: { ...base.native!, owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' } } };
};

test('the read-only line\'s relay action is "Message the parent instead."', () => {
  const root = document.createElement('div');
  renderSession(root, 'child-1', relayState() as never, { ...h, onAskParentRelay: vi.fn() } as never);
  const line = root.querySelector('[data-native-read-only]');
  expect(line?.textContent).toBe('Read-only. Message the parent instead.');
  const button = line?.querySelector('[data-ask-parent-relay]');
  expect(button?.tagName).toBe('BUTTON');
  expect(button?.classList.contains('relay-link')).toBe(true);
  expect(button?.textContent).toBe('Message the parent instead.');
  expect(button?.getAttribute('aria-label')).toBe('Message Coordinator instead');
  // One action, inside the line: no separate control remains.
  expect(root.querySelectorAll('[data-ask-parent-relay]')).toHaveLength(1);
  expect(root.textContent).not.toContain('Ask the parent to relay');
});

test('tapping the relay action asks the parent to relay, as before', () => {
  const root = document.createElement('div');
  const onAskParentRelay = vi.fn();
  renderSession(root, 'child-1', relayState() as never, { ...h, onAskParentRelay } as never);
  const button = root.querySelector('[data-ask-parent-relay]') as HTMLButtonElement | null;
  if (button === null) return expect.fail('no relay action');
  button.click();
  expect(onAskParentRelay).toHaveBeenCalledTimes(1);
  expect(onAskParentRelay).toHaveBeenCalledWith('owner-1', 'child-1');
  // Preserve the action's node during redraw so a tap cannot lose its target.
  renderSession(root, 'child-1', relayState() as never, { ...h, onAskParentRelay } as never);
  expect(root.querySelector('[data-ask-parent-relay]')).toBe(button);
});

test('with no relay available the read-only line is plain text', () => {
  const root = document.createElement('div');
  const { onAskParentRelay: _none, ...noRelay } = h as Record<string, unknown>;
  renderSession(root, 'child-1', relayState() as never, noRelay as never);
  const line = root.querySelector('[data-native-read-only]');
  expect(line?.textContent).toBe('Read-only. Message the parent instead.');
  expect(line?.querySelector('button')).toBeNull();
  expect(root.querySelector('[data-ask-parent-relay]')).toBeNull();
});

// Red and yellow outcomes use the common 44px dismiss control.
// Key by request nonce so dismissal lasts for that event and a later
// failed Stop, Pick up or Send still appears.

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
  expect(banner.textContent).toContain('It may still be running');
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
  expect(row.querySelector('.chat-fail')?.textContent).toBe('Not delivered. The resident is not connected. Try again.');
  const close = row.querySelector('.chat-fail [data-dismiss]') as HTMLButtonElement;
  close.click();
  // Remove the failed bubble with its status or it would imply delivery.
  expect(root.querySelector('[data-chat-status="undelivered"]')).toBeNull();
  expect(root.textContent).not.toContain('are you there?');

  // Preserve dismissal across redraws without hiding a new failure.
  renderSession(root, 'm1', running({ chat }), h);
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
  expect(root.querySelector('[data-native-cancel-status]')?.textContent).toBe('No answer. It may still be running.');
  // It is the red message: one icon at the start, one dismissal at the end.
  const line = root.querySelector('[data-native-cancel-status]') as HTMLElement;
  expect(line.classList.contains('is-halt')).toBe(true);
  expect(line.querySelectorAll('svg.i').length).toBe(2);
  expect(line.firstElementChild!.tagName.toLowerCase()).toBe('svg');
  expect(line.lastElementChild!.hasAttribute('data-dismiss')).toBe(true);
});

// Unknown stop outcomes do not confirm exit. Show the possible running
// state as a dismissible failure. Unknown pick-up outcomes also require
// failure styling rather than pending status.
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

test('the spawned pane opens the unidentified transcript through its roster row', () => {
  const root = document.createElement('div');
  renderSession(root, 'owner-1', running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: [], unidentified: true },
  }) as never, h);
  expect(root.querySelector('[data-spawned-unidentified] [data-open-spawned-child]')).not.toBeNull();
});

test('returning from Spawned resets history before drawing and pins after showing the controls', () => {
  const root = document.createElement('div');
  const modelId = 'owner-1';
  const history = new ResidentHistoryWindow({
    historyBounds: () => undefined,
    readHistoryPage: vi.fn(),
  }, 'trace/owner-1', modelId, vi.fn());
  const order: string[] = [];
  vi.spyOn(history, 'jumpToNewest').mockImplementation(() => { order.push('reset'); });
  vi.spyOn(history, 'render').mockImplementation(() => { order.push('draw'); });
  const controlHidden = () => ['.composer', '.action-slot', '.stop-slot']
    .map((selector) => root.querySelector<HTMLElement>(selector)?.hidden);
  vi.spyOn(history, 'pinNewest').mockImplementation(() => {
    expect(controlHidden()).toEqual([false, false, false]);
    order.push('pin');
  });

  renderSession(root, modelId, running({ pane: 'spawned', spawnedPaneAvailable: true }), h, history);
  expect(controlHidden()).toEqual([true, true, true]);
  expect(order).toEqual([]);

  renderSession(root, modelId, running({ pane: 'conversation', spawnedPaneAvailable: true }), h, history);
  expect(order).toEqual(['reset', 'draw', 'pin']);
});

// Replace content-free thinking messages with two rotating, meshed gears just above
// the composer's right side.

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

// List found sessions under the resident that owns them.
// Found sessions belong under their owner and are read-only.
test('a found row under its resident shows the label, its name and the hint, and no selection control in edit mode', () => {
  const root = document.createElement('div');
  const found = foundRow();
  const rows = [found, stoppedChild];
  const pane = (bulkRemoval?: ReturnType<typeof enterBulkSelection>) => running({
    pane: 'spawned', spawnedPaneAvailable: true,
    spawnedPane: { children: rows, unidentified: false },
    allModels: rows, ...(bulkRemoval ? { bulkRemoval } : {}),
  });
  const onOpenFoundProcess = vi.fn();
  renderSession(root, 'owner-1', pane(), { ...h, onOpenFoundProcess });
  const item = root.querySelector(`[data-spawned-child="${found.id}"]`) as HTMLElement;
  const open = item.querySelector('[data-open-found]') as HTMLButtonElement;
  expect(open.querySelector('.spawned-task-label')?.textContent).toBe(FOUND_LABEL);
  expect(open.querySelector('.spawned-nickname')?.textContent).toBe('experiments');
  expect(item.querySelector('.hint')?.textContent).toBe(FOUND_HINT);
  // A found process is not a native task. Do not attach native stop-scope wording.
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
    spawnedPane: { children: [found], unidentified: false },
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
  // A stale found row may remain after its owner stops. It must neither
  // block owner removal nor be included in the removal request.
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

// Raw detail in the conversation sits behind one closed ▸ on the row's own
// line, written for the resident: a lead, a blank line, then the detail.

const drawnTail = (frames: Frame[], over: Partial<SessionState> = {}): HTMLElement => {
  const root = document.createElement('div');
  renderSession(root, 'm1', running({ frames, ...over }), h);
  return root.querySelector('.trace-tail') as HTMLElement;
};

test('a failure row shows its line with a closed ▸, and the raw detail only when opened', () => {
  const error = 'thread/start timed out after 30s; the app-server never answered';
  const tail = drawnTail([frame(1, { type: 'tunel', subtype: 'harness_request_failed', error })]);
  const unfolded = tail.querySelector('details[data-failure]') as HTMLDetailsElement | null;
  if (unfolded === null) return expect.fail('no disclosure on the failure row');
  expect(unfolded.open).toBe(false);
  // "Request refused." only restates the title, so the bubble is the title alone.
  expect(titleOf(unfolded)).toBe('Request refused');
  expect(previewOf(unfolded)).toBeUndefined();
  expect(tail.querySelector('[data-failure-reason]')).toBeNull();
  expect(unfolded.querySelector('summary')?.textContent).not.toContain(error);
  expect(unfolded.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`The harness refused a request with this error.\n\n${error}`);
});

test('a failure without detail draws its line with no ▸', () => {
  const tail = drawnTail([frame(1, { type: 'tunel', subtype: 'harness_failed' })]);
  const row = tail.querySelector('[data-failure]') as HTMLElement;
  expect(row.tagName).not.toBe('DETAILS');
  expect(row.querySelector('details, .tri')).toBeNull();
  expect(previewOf(row)).toBe('Couldn’t start. Try again.');
});

test('an unknown record is an Unknown record ▸ with its JSON inside', () => {
  const record = { type: 'something_new', payload: { a: 1 } };
  const tail = drawnTail([frame(1, record)]);
  const raw = tail.querySelector('[data-raw]') as HTMLDetailsElement;
  expect(raw.tagName).toBe('DETAILS');
  expect(raw.open).toBe(false);
  expect(titleOf(raw)).toBe(UNKNOWN_RECORD_LABEL);
  // The record's type tells one unknown record from another before opening.
  expect(previewOf(raw)).toBe('something_new');
  expect(raw.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`This record has no wording in this app.\n\n${JSON.stringify(record, null, 2)}`);
});

test('a sub-agent notice keeps its method behind the ▸', () => {
  const receipt = childReceipt(1, 'thread/goal/updated', { threadId: 'child', goal: { status: 'blocked' } });
  const root = document.createElement('div');
  renderSession(root, 'm1', nativeChildState({ frames: [receipt] }), h);
  const raw = root.querySelector('.trace-tail [data-raw]') as HTMLDetailsElement;
  expect(raw.querySelector('summary')?.textContent).toBe('Sub-agent notice');
  expect(raw.querySelector('[data-unfold-text]')?.textContent).toBe(
    `A sub-agent sent a notice this app does not show.\n\nmethod: thread/goal/updated\n${JSON.stringify(receipt.body, null, 2)}`,
  );
});

test('a spawn outcome is a Sub-agent bubble, with its record behind the ▸', () => {
  for (const result of ['launched', 'failed', 'refused', 'cancelled'] as const) {
    const body = {
      type: 'tunel', subtype: 'spawn_outcome', event_id: 'e1', operation_id: 'op1', result,
      ...(result === 'launched' ? { child_id: 'child-1' } : { reason: 'spawn budget exhausted' }),
    };
    const root = document.createElement('div');
    renderSession(root, 'm1', running({ frames: [frame(1, body)] }), { ...h, onOpenSpawnedChild: vi.fn() } as never);
    const row = root.querySelector(`[data-spawn-outcome="${result}"]`) as HTMLElement;
    const details = row.querySelector('[data-spawn-envelope-details]') as HTMLDetailsElement;
    expect(details.classList.contains('unfold')).toBe(true);
    expect(details.open).toBe(false);
    expect(titleOf(details)).toBe(SUB_AGENT_TITLE);
    expect(previewOf(details)).toBe(SPAWN_OUTCOME_PREVIEW[result]);
    const record = JSON.stringify(body, null, 2);
    expect(details.querySelector('[data-unfold-text]')?.textContent).toBe(result === 'launched'
      ? `A sub-agent launch ended with this record.\n\n${record}`
      : `A sub-agent launch ended with this record.\n\nspawn budget exhausted\n\n${record}`);
    expect(details.querySelector('summary')?.textContent).not.toContain('spawn budget');
    if (result === 'launched') {
      expect(details.nextElementSibling?.getAttribute('data-open-spawned-child')).toBe('child-1');
    }
  }
});

const grantFrame = (n: number, body: Record<string, unknown>): Frame =>
  frame(n, { type: 'tunel', operation_id: 'op-1', ...body }, new Date(2026, 10, 26, 9, 7).getTime());

test.each([
  ...Object.entries(GRANT_PHASE_PREVIEW).map(([word, preview]) => ['phase', word, preview] as const),
  ...Object.entries(GRANT_OUTCOME_PREVIEW).map(([word, preview]) => ['outcome', word, preview] as const),
])('a write access bubble reads Write access: <preview> with its time (%s %s)', (kind, word, preview) => {
  const body = kind === 'phase'
    ? { subtype: 'write-grant-phase', phase: word }
    : { subtype: 'write-grant-outcome', outcome: word, ...(word === 'effective' ? { generation: 'g4', revision: 'r5' } : {}) };
  const tail = drawnTail([grantFrame(1, body)]);
  const row = tail.querySelector(kind === 'phase' ? `[data-grant-phase="${word}"]` : `[data-grant-outcome="${word}"]`) as HTMLElement;
  expect(titleOf(row)).toBe(WRITE_ACCESS_TITLE);
  expect(previewOf(row)).toBe(preview);
  expect(timeOf(row)).toBe('09:07');
  const details = row as HTMLDetailsElement;
  expect(details.tagName).toBe('DETAILS');
  expect(details.open).toBe(false);
  expect(details.querySelector('[data-unfold-text]')?.textContent?.startsWith('This is the write access record.\n\n'))
    .toBe(true);
});

test('a write access reason with a sentence follows the preview, and one without is behind the ▸', () => {
  const tail = drawnTail([
    grantFrame(1, { subtype: 'write-grant-phase', phase: 'rolling-back', reason: 'harness-configuration-changed' }),
    grantFrame(2, { subtype: 'write-grant-phase', phase: 'failed', reason: 'the previous authority could not be restored' }),
  ]);
  const [mapped, unmapped] = Array.from(tail.querySelectorAll('[data-grant-phase]')) as [HTMLElement, HTMLElement];
  expect(mapped.hasAttribute('data-grant-reason')).toBe(true);
  expect(previewOf(mapped))
    .toBe(`${GRANT_PHASE_PREVIEW['rolling-back']} ${GRANT_REASON_SENTENCE['harness-configuration-changed']}`);
  expect(unmapped.hasAttribute('data-grant-reason')).toBe(false);
  expect(previewOf(unmapped)).toBe(GRANT_PHASE_PREVIEW.failed);
  expect(unmapped.querySelector('[data-unfold-text]')?.textContent?.endsWith('\n\nthe previous authority could not be restored'))
    .toBe(true);
});

test('an expired write access row draws no server reason anywhere, even when opened', () => {
  const reason = 'no approval arrived before the request expired';
  // Its own frame number: an opened disclosure is remembered by key for the
  // rest of this file, since no app render prunes it here.
  const tail = drawnTail([grantFrame(41, { subtype: 'write-grant-outcome', outcome: 'expired', reason })]);
  const row = tail.querySelector('[data-grant-outcome="expired"]') as HTMLElement;
  const details = row as HTMLDetailsElement;
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
  expect(row.textContent).not.toContain(reason);
  expect(row.hasAttribute('data-grant-reason')).toBe(false);
  expect(details.querySelector('[data-unfold-text]')?.textContent).not.toContain('"reason"');
});

test('a stop bubble with an unmapped reason keeps it behind its ▸', () => {
  const reason = 'this resident was launched but never connected, and its process is gone';
  const at = new Date(2026, 10, 26, 9, 7).getTime();
  const tail = drawnTail([frame(1, { type: 'tunel', subtype: 'stopped', state_since: at, reason })]);
  const details = tail.querySelector('details[data-lifecycle="stopped"]') as HTMLDetailsElement | null;
  if (details === null) return expect.fail('no disclosure on the bubble');
  expect(details.open).toBe(false);
  expect(timeOf(details)).toBe(clockTime(at));
  expect(details.querySelector('summary')?.textContent).not.toContain(reason);
  expect(details.hasAttribute('data-lifecycle-reason')).toBe(false);
  expect(details.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`Tunel gave this reason for the change.\n\n${reason}`);
});

test('a native sub-agent\'s screen uses the operator\'s words', () => {
  const root = document.createElement('div');
  const native = {
    nativeGeneration: 4, executionScope: 'owner-unit', cooperativeCancelMeasured: true,
    controls: { directInput: false, cancellation: 'enabled', retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: true },
    cancellation: { state: 'acknowledged', nativeGeneration: 4, nonce: 'c1', result: 'interrupted' },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'remote' },
  } as NonNullable<SessionState['native']>;
  renderSession(root, 'native-1', running({ native }) as never, h);
  expect((root.querySelector('[data-chat]') as HTMLTextAreaElement).placeholder).toBe('Read-only');
  expect(root.querySelector('[data-cancel-native]')?.textContent).toBe('Cancel');
  expect(root.querySelector('[data-cancel-native]')?.getAttribute('aria-label')).toBe('Cancel native-1');
  expect(root.querySelector('[data-native-cancel-status]')?.textContent).toBe('Cancel sent. May still be running.');
  expect(root.querySelector('[data-native-scope-copy]')?.textContent).toBe('Files belong to the parent.');
  expect(root.querySelector('[data-native-owner-stop]')?.textContent).toContain('Stop Coordinator');
  expect(root.querySelector('[data-native-stop-scope]')?.textContent).toBe('May keep running.');
  expect(root.textContent).not.toMatch(/native work|measured|execution unit|Hard Stop/);
});

test('an imported row says · terminal', () => {
  const tail = drawnTail([frame(1, {
    type: 'imported', source: 'terminal', role: 'assistant', at: 0,
    message: { role: 'assistant', content: [{ type: 'text', text: 'said at a keyboard' }] },
  })]);
  expect(tail.querySelector('[data-imported] .tlabel')?.textContent).toMatch(/^Model · \d\d:\d\d · terminal$/);
});
