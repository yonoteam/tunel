// @vitest-environment jsdom
// Resume acknowledgements and activity snapshots arrive independently. Show success
// even if activity already reports running. Retire that success only on a subsequent
// valid models snapshot.
import { test, expect, vi } from 'vitest';
import { apply, initialState } from '../src/model/app-model.js';
import { type SessionState } from '../src/views/session.js';
import { renderSessionFixture as renderSession } from './helpers/session-fixture.js';

const handlers = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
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
    mode: 'running', stateWord: row.state, frames: [],
    stop: null, resume: s.lifecycle.resumes.get('m1') ?? null, chat: null,
  };
}

const acknowledgedResume = {
  kind: 'resume' as const, modelId: 'm1', nonce: 'n1',
  state: 'acknowledged' as const, result: 'resumed',
};

/** The connection emits pending before answering. The model rejects an answer only if an
 * existing entry holds a different request, and accepts it when no entry exists.
 */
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

const NOT_DELIVERED = 'Not delivered. Try again.';
const notSent = (nonce: string) => ({ kind: 'resume' as const, modelId: 'm1', nonce, state: 'not-sent' as const });

test('a not-sent Pick up replaces an earlier completed result and renders red', () => {
  let s = answeredResume(models('running', 1));
  expect(s.lifecycle.resumes.get('m1')?.state).toBe('acknowledged');
  s = apply(s, notSent('local1')).state;
  expect(s.lifecycle.resumes.get('m1')).toEqual({ state: 'not-sent', result: undefined, nonce: 'local1' });

  const root = document.createElement('div');
  render(root, s);
  const line = root.querySelector('[data-resume-status="not-sent"]');
  expect(line?.textContent).toContain(NOT_DELIVERED);
  expect(line?.classList.contains('is-halt')).toBe(true);
  expect(line?.querySelector('[data-dismiss]')).toBeTruthy();
});

test('a late answer for the earlier request does not replace the not-sent line', () => {
  let s = apply(models('running', 1), { ...acknowledgedResume, state: 'pending', result: undefined }).state;
  s = apply(s, notSent('local1')).state;
  s = apply(s, acknowledgedResume).state;
  expect(s.lifecycle.resumes.get('m1')?.state).toBe('not-sent');
});

test('a second not-sent attempt has its own nonce and dismissal', () => {
  const root = document.createElement('div');
  let s = apply(models('running', 1), notSent('local1')).state;
  render(root, s);
  (root.querySelector('[data-resume-status] [data-dismiss]') as HTMLElement).click();
  expect(root.querySelector('[data-resume-status]')).toBeNull();
  s = apply(s, notSent('local2')).state;
  render(root, s);
  expect(root.querySelector('[data-resume-status="not-sent"]')?.textContent).toContain(NOT_DELIVERED);
});
