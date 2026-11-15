// @vitest-environment jsdom
// Resume acknowledgements are events, while activity is an independent
// snapshot stream. Pin their two possible orders at the reducer/render seam:
// the ack must be visible even if activity already says Running, and a later
// valid models snapshot is the only event that retires that success.
import { test, expect, vi } from 'vitest';
import { apply, initialState } from '../src/model/app-model.js';
import { renderSession, type SessionState } from '../src/views/session.js';

const handlers = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

function models(state: 'starting' | 'running', seq: number) {
  return apply(initialState, {
    kind: 'frame',
    frame: {
      channel: 'control', type: 'models', seq, ts: seq,
      body: { models: [{
        id: 'm1', state, last_activity: seq, name: 'Build',
        workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
        capabilities: { coordinator: false, can_spawn: false },
        execution_kind: 'independent', execution_scope: 'owner-unit',
      }] },
    },
  } as never).state;
}

function sessionState(s: typeof initialState): SessionState {
  const row = s.activity.models.find((model) => model.id === 'm1');
  if (!row) throw new Error('the valid activity snapshot did not retain m1');
  return {
    mode: 'running', stateWord: row.state, frames: [], gap: null,
    stop: null, resume: s.lifecycle.resumes.get('m1') ?? null, chat: null,
  };
}

const acknowledgedResume = {
  kind: 'resume' as const, modelId: 'm1', nonce: 'n1',
  state: 'acknowledged' as const, result: 'resumed',
};

/** The connection emits `pending` when it sends a resume, and the answer
 *  is refused only when the model's entry holds a different ask; an answer
 *  that finds no entry applies. */
function answeredResume(s: typeof initialState): typeof initialState {
  s = apply(s, { ...acknowledgedResume, state: 'pending', result: undefined }).state;
  return apply(s, acknowledgedResume).state;
}

function render(root: HTMLElement, s: typeof initialState): void {
  renderSession(root, 'm1', sessionState(s), handlers);
}

test('Starting then resume ack is visible until the next valid models snapshot', () => {
  const root = document.createElement('div');
  let s = models('starting', 1);
  s = answeredResume(s);

  render(root, s);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();

  s = apply(s, {
    kind: 'frame',
    frame: {
      channel: 'control', type: 'models', seq: 2, ts: 2,
      body: { models: [{
        id: 'm1', state: 'running', last_activity: 2, name: 'Build',
        workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
        capabilities: { coordinator: false, can_spawn: false },
        execution_kind: 'independent', execution_scope: 'owner-unit',
      }] },
    },
  } as never).state;

  render(root, s);
  expect(s.lifecycle.resumes.has('m1')).toBe(false);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeNull();
});

test('Running snapshot then resume ack is visible until another valid models snapshot', () => {
  const root = document.createElement('div');
  let s = models('running', 1);
  s = answeredResume(s);

  render(root, s);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeTruthy();

  s = apply(s, {
    kind: 'frame',
    frame: {
      channel: 'control', type: 'models', seq: 2, ts: 2,
      body: { models: [{
        id: 'm1', state: 'running', last_activity: 2, name: 'Build',
        workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
        capabilities: { coordinator: false, can_spawn: false },
        execution_kind: 'independent', execution_scope: 'owner-unit',
      }] },
    },
  } as never).state;

  render(root, s);
  expect(s.lifecycle.resumes.has('m1')).toBe(false);
  expect(root.querySelector('[data-resume-result="resumed"]')).toBeNull();
});

test('only valid models snapshots retire successful resume feedback', () => {
  let s = answeredResume(models('running', 1));
  // A malformed snapshot is not a new authoritative view of activity.
  s = apply(s, {
    kind: 'frame', frame: { channel: 'control', type: 'models', seq: 2, body: { models: 'not-a-list' } },
  } as never).state;
  expect(s.lifecycle.resumes.get('m1')).toEqual({ state: 'acknowledged', result: 'resumed', nonce: 'n1' });

  s = apply(s, { ...acknowledgedResume, state: 'pending', result: undefined }).state;
  s = apply(s, {
    kind: 'frame', frame: { channel: 'control', type: 'models', seq: 3, body: { models: [] } },
  } as never).state;
  expect(s.lifecycle.resumes.get('m1')).toEqual({ state: 'pending', result: undefined, nonce: 'n1' });

  s = apply(s, { ...acknowledgedResume, state: 'acknowledged', result: 'failed' }).state;
  s = apply(s, {
    kind: 'frame', frame: { channel: 'control', type: 'models', seq: 4, body: { models: [] } },
  } as never).state;
  expect(s.lifecycle.resumes.get('m1')).toEqual({ state: 'acknowledged', result: 'failed', nonce: 'n1' });
});
