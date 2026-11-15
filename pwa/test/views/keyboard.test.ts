// @vitest-environment jsdom
import { test, expect, vi } from 'vitest';
import { renderSession, type SessionState } from '../../src/views/session.js';
import { renderBrowser } from '../../src/views/browse.js';
import type { Frame } from '../../src/wire.js';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

function trace(seq: number, text: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json', body: { text } };
}

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null, resume: null, chat: null, ...over,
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
  expect(after).toBe(input);                    // the same node, not a replacement
  expect(after.value).toBe('half a thou');
  expect(document.activeElement).toBe(after);   // on iOS, losing this dismisses the keyboard
  expect(root.textContent).toContain('second'); // and the tail still updated
});

// A stop landing under the operator is the one moment the screen changes what
// it offers, and it used to be the one moment the screen was rebuilt: two
// views keyed on two different shell attributes, so the routing between them
// found nothing to reuse. One shell across both modes means the composer is
// never rebuilt at all — the typed text and the focus stay put because the
// input node itself does, not because something remembered to copy them over.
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
  expect(root.querySelector('[data-dir="b"]')).toBeTruthy();  // and the entries still updated
});
