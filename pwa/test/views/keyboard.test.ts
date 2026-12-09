// @vitest-environment jsdom
import { test, expect, vi } from 'vitest';
import { type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';
import { renderBrowser } from '../../src/views/browse.js';
import type { Frame } from '../../src/wire.js';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

function trace(seq: number, text: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json', body: { text } };
}

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], stop: null, resume: null, chat: null, ...over,
});

test('an incoming trace frame does not take the half-typed message with it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')] }), noop);

  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'half a thou';
  input.focus();
  expect(document.activeElement).toBe(input);

  renderSession(root, 'm1', session({ frames: [trace(1, 'first'), trace(2, 'second')] }), noop);

  const after = root.querySelector('[data-chat]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('half a thou');
  expect(document.activeElement).toBe(after);   // Losing focus dismisses the iOS keyboard.
  expect(root.textContent).toContain('second');
});

// Running and stopped views must reuse the same shell. Different shell
// attributes prevent reuse when the session stops or resumes, rebuilding
// the composer and losing focus. Preserve the input node rather than
// copying its value into a replacement.
test('typing survives the flip to a stopped session, keyboard and all', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')] }), noop);

  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'half a thou';
  input.focus();

  renderSession(root, 'm1', session({ mode: 'stopped', frames: [trace(1, 'first')] }), noop);

  const after = root.querySelector('[data-chat]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('half a thou');
  expect(document.activeElement).toBe(after);
});

test('typing survives the flip back to a running session, keyboard and all', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ mode: 'stopped', frames: [trace(1, 'first')] }), noop);

  const input = root.querySelector('[data-chat]') as HTMLInputElement;
  input.value = 'carry on with the resolver';
  input.focus();

  renderSession(root, 'm1', session({ frames: [trace(1, 'first')] }), noop);

  const after = root.querySelector('[data-chat]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('carry on with the resolver');
  expect(document.activeElement).toBe(after);
});

test('a listing frame does not take the half-typed folder name with it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const now = Date.now();
  const view = { path: '/root', parent: null, entries: [{ name: 'a', sessions: 0, modified: now - 60_000 }] };
  renderBrowser(root, view, noop);

  const input = root.querySelector('[data-new-dir]') as HTMLInputElement;
  input.value = 'new_proj';
  input.focus();

  renderBrowser(root, { ...view, entries: [
    { name: 'a', sessions: 0, modified: now - 60_000 },
    { name: 'b', sessions: 0, modified: now },
  ] }, noop);

  const after = root.querySelector('[data-new-dir]') as HTMLInputElement;
  expect(after).toBe(input);
  expect(after.value).toBe('new_proj');
  expect(document.activeElement).toBe(after);
  expect(root.querySelector('[data-dir="b"]')).toBeTruthy();
});
