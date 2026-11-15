// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { dismissible, stateWord } from '../../src/views/parts.js';

function banner(): HTMLElement {
  const b = document.createElement('div');
  b.className = 'statusbanner';
  document.body.appendChild(b);
  return b;
}

test('a dismissible banner carries one labelled cross button', () => {
  const b = dismissible(banner(), 'present:1')!;
  const buttons = b.querySelectorAll('button[data-dismiss]');
  expect(buttons.length).toBe(1);
  expect(buttons[0]!.getAttribute('aria-label')).toBe('Dismiss');
  expect(buttons[0]!.querySelector('svg.i path')!.getAttribute('d')).toBe('M6 6l12 12M18 6L6 18');
});

test('a tap removes the banner and the same key draws nothing afterwards', () => {
  const b = dismissible(banner(), 'tap:1')!;
  expect(b.isConnected).toBe(true);
  (b.querySelector('[data-dismiss]') as HTMLButtonElement).click();
  expect(b.isConnected).toBe(false);
  expect(dismissible(banner(), 'tap:1')).toBeNull();
});

test('a new message of the same kind draws again', () => {
  const first = dismissible(banner(), 'launch:n1')!;
  (first.querySelector('[data-dismiss]') as HTMLButtonElement).click();
  expect(dismissible(banner(), 'launch:n1')).toBeNull();
  expect(dismissible(banner(), 'launch:n2')).not.toBeNull();
});

test('a banner never dismissed is drawn again under its own key', () => {
  expect(dismissible(banner(), 'kept:1')).not.toBeNull();
  expect(dismissible(banner(), 'kept:1')).not.toBeNull();
});

test('stateWord gives the words the pill uses', () => {
  expect(stateWord('running')).toBe('Running');
  expect(stateWord('handed-off')).toBe('Handed off');
  expect(stateWord('something-new')).toBe('something-new');
});
