// @vitest-environment jsdom
import { expect, test } from 'vitest';
import { conversationLinkIndicator, linkIndicator } from '../../src/views/link-indicator.js';

test('the_indicator_patches_in_place_in_each_state', () => {
  const slot = document.createElement('div');
  linkIndicator(slot, 'live', false);
  const link = slot.querySelector<HTMLElement>('[data-link-state]')!;
  expect(link.getAttribute('aria-label')).toBe('Linked');
  const dot = link.firstElementChild;

  linkIndicator(slot, 'live', true);
  expect(slot.firstElementChild).toBe(link);
  expect(link.firstElementChild).toBe(dot);
  expect(link.classList.contains('is-recording')).toBe(true);
  expect(link.getAttribute('aria-label')).toBe('Linked, recording diagnostics');

  linkIndicator(slot, 'reconnecting', true);
  expect(slot.firstElementChild).toBe(link);
  expect(link.textContent).toBe('Reconnecting…');
  expect(link.classList.contains('is-recording')).toBe(false);
  expect(link.hasAttribute('aria-label')).toBe(false);
});

test('a_refused_link_shows_the_plain_linked_dot', () => {
  const slot = document.createElement('div');
  linkIndicator(slot, 'live', true);
  linkIndicator(slot, 'live', false);
  const link = slot.querySelector<HTMLElement>('[data-link-state]')!;
  expect(link.getAttribute('aria-label')).toBe('Linked');
  expect(link.classList.contains('is-recording')).toBe(false);
  expect(link.querySelector('.dot')).not.toBeNull();
});

test('a conversation indicator is visible only during recording, including when reconnecting', () => {
  const slot = document.createElement('span');
  conversationLinkIndicator(slot, { state: 'live', recording: false });
  expect(slot.hidden).toBe(true);
  conversationLinkIndicator(slot, { state: 'live', recording: true });
  expect(slot.hidden).toBe(false);
  expect(slot.firstElementChild?.getAttribute('aria-label')).toBe('Linked, recording diagnostics');
  conversationLinkIndicator(slot, { state: 'reconnecting', recording: true });
  expect(slot.hidden).toBe(false);
  expect(slot.textContent).toBe('Reconnecting…');
  conversationLinkIndicator(slot, { state: 'reconnecting', recording: false });
  expect(slot.hidden).toBe(true);
});
