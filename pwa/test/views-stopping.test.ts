// @vitest-environment jsdom
import { test, expect, vi, beforeEach } from 'vitest';
import { forgetStatusText, forgetBannerClass } from '../src/views/list.js';
import { type SessionState } from '../src/views/session.js';
import { renderSessionFixture as renderSession } from './helpers/session-fixture.js';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(),
  onResume: vi.fn(), onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(),
  onApproval: vi.fn(), onDraftChanged: vi.fn(),
};

beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

test('a removal refused by an attached process does not tell the operator to stop it', () => {
  // An attached shim can block removal of an already stopped resident.
  // Telling the operator to stop it again would contradict the row and offer
  // an action already completed.
  const f = { modelId: 'm1', state: 'acknowledged' as const, result: 'attached' };
  const text = forgetStatusText(f, 'tunel');
  expect(text).toBe('A process is still attached. Wait for it to stop.');
  expect(text).not.toContain('Stop it first');
  // This response ends the request; no pending outcome will replace it.
  expect(forgetBannerClass(f)).toBe('is-halt');
});

// The header must agree with the list's stopping state. These tests supply
// `stopping` directly, so they isolate rendering but cannot detect a missing
// activity-row projection in the app. A real stop changes both flag and state
// together, which cannot isolate flag precedence. The `stopping-in-the-header`
// story in `walkthrough/stories-stop.test.ts` checks the full path.

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], stop: null,
  resume: null, chat: null, ...over,
});

const headerPill = (root: HTMLElement) =>
  root.querySelector('.state-slot .statepill') as HTMLElement | null;

test('a running session being killed says Stopping… in its own header', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);

  const p = headerPill(root);
  expect(p, 'a kill was in flight and the header drew no pill at all').not.toBeNull();
  // Check visible text as well as `data-state`; a correct attribute can
  // coexist with a stale operator-facing label.
  expect(p!.getAttribute('data-state')).toBe('stopping');
  expect(p!.textContent).toBe('Stopping…');
  // Keep the live dot until termination, matching the list row.
  expect(p!.className).toContain('is-live');
  expect(p!.querySelector('.dot')!.className).not.toContain('is-hollow');
});

test('the header is silent for a running session with no kill in flight', () => {
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running' }), h);
  expect(
    headerPill(root),
    'an ordinary running session grew a pill; the action slot already says it is live',
  ).toBeNull();
});

test('a session with no activity row yet is not drawn as stopping', () => {
  // A missing activity row leaves `stopping` absent. Defaulting to true
  // would label every new resident Stopping until its map arrives.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: undefined }), h);
  expect(headerPill(root)).toBeNull();
});

test('the header pill is drawn from the flag, not from the state word', () => {
  // Real stops change state and flag together. Supply them independently
  // here to prove `stopping` overrides a state that already displays a pill.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'handing-off' }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('handing-off');

  renderSession(root, 'm1', session({ stateWord: 'handing-off', stopping: true }), h);
  expect(headerPill(root)!.getAttribute('data-state')).toBe('stopping');
});

test('the header pill clears when the kill is over', () => {
  // Render twice in the reused shell. Testing only stopping would accept
  // an implementation that appends the pill but never clears it.
  const root = document.createElement('div');
  renderSession(root, 'm1', session({ stateWord: 'running', stopping: true }), h);
  expect(headerPill(root)).not.toBeNull();

  renderSession(root, 'm1', session({ stateWord: 'stopped', stopping: false }), h);
  expect(
    headerPill(root),
    'the header went on saying a kill was in flight after the resident was down',
  ).toBeNull();
});
