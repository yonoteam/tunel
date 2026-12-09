// @vitest-environment jsdom
// Preserve the PIN for an unchanged card, but rebuild and disarm when
// its command or directory changes, even under the same request id.
// Approval armed for one command must not apply to another.
import { test, expect } from 'vitest';
import { renderRootCard, renderRootResult } from '../../src/views/root-card.js';
import type { RootCard, RootCommand } from '../../src/model/root.js';
import type { Handlers } from '../../src/views/types.js';

const CARD: RootCard = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: '/', requested_at: 1, expires_at: 2 };

function handlers(approved: RootCommand[]): Handlers {
  return { onRootApprove: (c: RootCommand) => { approved.push(c); } } as unknown as Handlers;
}

// Mutation: key only by request id, reusing the armed node and its
// captured command after the displayed command changes.
test('a changed command under the same request rebuilds the card and disarms it', () => {
  const approved: RootCommand[] = [];
  const h = handlers(approved);
  const first = renderRootCard(CARD, { card: CARD }, h, null);
  expect(renderRootCard(CARD, { card: CARD }, h, first)).toBe(first);
  first.querySelector('[data-root-approve-section]')!.setAttribute('data-armed', 'true');

  const swapped: RootCard = { ...CARD, argv: ['sh', '-c', 'touch /root/UNAPPROVED'] };
  const second = renderRootCard(swapped, { card: swapped }, h, first);
  expect(second).not.toBe(first);
  expect(second.querySelector('[data-root-approve-section]')!.getAttribute('data-armed')).toBeNull();
  expect((second.querySelector('[data-root-pin]') as HTMLInputElement).disabled).toBe(true);
  expect(renderRootCard({ ...CARD, cwd: '/root' }, { card: CARD }, h, first)).not.toBe(first);

  // Each node must submit the command it displays.
  for (const [node, card] of [[first, CARD], [second, swapped]] as const) {
    const section = node.querySelector('[data-root-approve-section]')!;
    section.setAttribute('data-armed', 'true');
    const pin = node.querySelector('[data-root-pin]') as HTMLInputElement;
    pin.disabled = false;
    pin.value = '1';
    pin.dispatchEvent(new Event('input'));
    (node.querySelector('[data-root-submit]') as HTMLButtonElement).click();
    expect(approved.at(-1)).toEqual({ request_id: card.request_id, argv: card.argv, cwd: card.cwd });
  }
  expect(Object.isFrozen(approved[0])).toBe(true);
});

// Report the dismissed request so the shell can persist dismissal
// across reloads. Running results must have no dismiss control.
// Mutation: omit the dismiss listener in `renderRootResult`.
// The handler receives no request id, failing the dismissed-array assertion.
test('the × on a red root line reports which request was put away', () => {
  const dismissed: string[] = [];
  const h = { onRootResultDismissed: (id: string) => { dismissed.push(id); } } as unknown as Handlers;
  const line = renderRootResult({ request_id: 'rr-red', outcome: 'refused', message: 'Not run: x.' }, h)!;
  document.body.appendChild(line);
  (line.querySelector('[data-dismiss]') as HTMLButtonElement).click();
  expect(dismissed).toEqual(['rr-red']);
  const running = renderRootResult({ request_id: 'rr-run', outcome: 'running', message: '' }, h)!;
  expect(running.textContent).toBe('Running as root…');
  expect(running.querySelector('[data-dismiss]')).toBeNull();
});

// Mutation: drop `setSlideAvailable(slider, …)` in `refreshControls`.
test('while a decline is on its way the approve slider does not move either', () => {
  const h = { onRootApprove: () => {}, onRootDecline: () => {} } as unknown as Handlers;
  const card = renderRootCard(CARD, { card: CARD, inFlight: true }, h, null);
  const approve = card.querySelector('[data-root-slide]')!;
  const decline = card.querySelector('[data-root-decline]')!;
  expect(approve.getAttribute('aria-disabled')).toBe('true');
  expect(decline.getAttribute('aria-disabled')).toBe('true');
  const idle = renderRootCard({ ...CARD, request_id: 'rr-2' }, { card: { ...CARD, request_id: 'rr-2' } }, h, null);
  expect(idle.querySelector('[data-root-slide]')!.getAttribute('aria-disabled')).toBe('false');
});

// Mutation: always draw the decline slider.
test('the decline slider is drawn only when it can act', () => {
  const without = renderRootCard(CARD, { card: CARD }, handlers([]), null);
  expect(without.querySelector('[data-root-decline]')).toBeNull();
  const withIt = renderRootCard(CARD, { card: CARD }, { onRootApprove: () => {}, onRootDecline: () => {} } as unknown as Handlers, null);
  expect(withIt.querySelector('[data-root-decline]')).not.toBeNull();
});
