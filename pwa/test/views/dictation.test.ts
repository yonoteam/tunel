// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';

const state: SessionState = {
  mode: 'running', stateWord: 'running', frames: [], stop: null, resume: null, chat: null,
};

function handlers() {
  return {
    onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
    onSetNotify: vi.fn(), onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(),
    onCloseBrowser: vi.fn(), onResume: vi.fn(), onToggleEdit: vi.fn(), onConfirmForget: vi.fn(),
    onForget: vi.fn(), onApproval: vi.fn(), onDraftChanged: vi.fn(), onDictationTap: vi.fn(),
  };
}

test('the action row is Send then a persistent accessible 52px microphone control', () => {
  const root = document.createElement('div'); document.body.append(root);
  const h = handlers();
  renderSession(root, 'resident-a', state, h);
  const actions = root.querySelector('[data-composer-actions]')!;
  expect(Array.from(actions.children).map((node) => {
    const element = node as HTMLElement;
    return element.hasAttribute('data-send') ? 'send'
      : element.hasAttribute('data-dictate') ? 'dictate' : 'status';
  })).toEqual(['send', 'dictate', 'status']);
  const dictate = root.querySelector('[data-dictate]') as HTMLButtonElement;
  expect(dictate.tagName).toBe('BUTTON');
  expect(dictate.type).toBe('button');
  expect(dictate.getAttribute('aria-label')).toBe('Dictate');
  expect(dictate.title).toBe('Dictate');
  // `.dictate-button` sizes it; the device layer measures the 52px.
  expect(dictate.classList.contains('dictate-button')).toBe(true);
  expect(dictate.getAttribute('style')).toBeNull();
  const status = root.querySelector('[data-dictation-status]')!;
  expect(status.getAttribute('role')).toBe('status');
  expect(status.getAttribute('aria-live')).toBe('polite');
  expect(status.getAttribute('aria-atomic')).toBe('true');

  renderSession(root, 'resident-a', { ...state, frames: [] }, h);
  expect(root.querySelector('[data-dictate]')).toBe(dictate);
});

test('empty and visible dictation status stay inside the action-row height', () => {
  const root = document.createElement('div'); document.body.append(root);
  const h = handlers();
  renderSession(root, 'resident-a', state, h);
  const actions = root.querySelector('[data-composer-actions]')!;
  const status = root.querySelector('[data-dictation-status]') as HTMLElement;
  expect(status.parentElement).toBe(actions);
  status.textContent = 'Final check timed out. Edit the draft if needed.';
  expect(status.textContent).toContain('Edit the draft');

  const css = readFileSync('./public/app.css', 'utf8');
  const base = css.match(/\.dictation-status\s*\{([^}]*)\}/s)?.[1] ?? '';
  const visible = css.match(/\.dictation-status:not\(:empty\)\s*\{([^}]*)\}/s)?.[1] ?? '';
  expect(css).toMatch(/\.composer-actions\s*\{[^}]*position:relative/s);
  expect(base).toMatch(/position:absolute.*width:0.*height:0.*padding:0.*pointer-events:none/s);
  expect(base).not.toMatch(/background:|box-shadow:|min-height:/);
  expect(visible).toMatch(/width:auto.*height:auto.*background:.*box-shadow:/s);
  expect(css).not.toMatch(/\.dictation-status[^{]*\{[^}]*(?:display:none|visibility:hidden)/s);
  expect(css).toMatch(/\.composer-actions:has\(\.dictation-status:not\(:empty\)\)[^{]*\.slider--send[^{]*\.slider-label\s*\{[^}]*transform:/s);
});

test('a tap is bound once on pointerdown and forwards the stable composer target', () => {
  const root = document.createElement('div'); document.body.append(root);
  const h = handlers();
  renderSession(root, 'resident-a', state, h);
  renderSession(root, 'resident-a', state, h);
  const dictate = root.querySelector('[data-dictate]') as HTMLButtonElement;
  dictate.dispatchEvent(new Event('pointerdown', { bubbles: true, cancelable: true }));
  dictate.dispatchEvent(new Event('pointerup', { bubbles: true, cancelable: true }));
  expect(h.onDictationTap).toHaveBeenCalledTimes(1);
  expect(h.onDictationTap.mock.calls[0]?.[0]).toBe('resident-a');
  expect(h.onDictationTap.mock.calls[0]?.[1]).toMatchObject({
    kind: 'composer', shell: root.querySelector('[data-session="resident-a"]'),
    input: root.querySelector('[data-chat]'), button: dictate,
    status: root.querySelector('[data-dictation-status]'),
  });
});

test('Send rechecks dictation state after a slider was armed', () => {
  const root = document.createElement('div'); document.body.append(root);
  const h = handlers();
  renderSession(root, 'resident-a', state, h);
  const shell = root.querySelector('[data-session="resident-a"]') as HTMLElement;
  const input = root.querySelector('[data-chat]') as HTMLTextAreaElement;
  const send = root.querySelector('[data-send]') as HTMLElement;
  input.value = 'do not send while dictating';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  shell.setAttribute('data-dictation-state', 'recording');
  send.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  expect(h.onSend).not.toHaveBeenCalled();
});

test('the progress ring is recording-only and reduced motion removes only its pulse', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  expect(css).toMatch(/\.dictate-button\[data-recording\]::before\s*\{[^}]*conic-gradient/s);
  expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*\{\s*\.dictate-button\[data-recording\]::after,\.dictate-button\[data-dictation-busy\]::after\s*\{animation:none;/s);
  expect(css).not.toMatch(/@media \(prefers-reduced-motion: reduce\)[^{]*\{[^}]*\.dictate-button\[data-recording\]::before/s);
});

test('recording fills the button and pulses a ring, and busy pulses it more slowly', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  const recording = css.match(/\.dictate-button\[data-recording\]\s*\{([^}]*)\}/s)?.[1] ?? '';
  expect(recording).toMatch(/background:var\(--accent\)/);
  expect(recording).toMatch(/color:var\(--accent-ink\)/);
  const ring = css.match(/\.dictate-button\[data-recording\]::after,\.dictate-button\[data-dictation-busy\]::after\s*\{([^}]*)\}/s)?.[1] ?? '';
  expect(ring).toMatch(/inset:-6px/);
  expect(ring).toMatch(/animation:dictation-pulse 1\.3s/);
  expect(css).toMatch(/\.dictate-button\[data-dictation-busy\]::after\s*\{animation-duration:2\.6s;?\}/);
});
