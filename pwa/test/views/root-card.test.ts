// @vitest-environment jsdom
//
// The root card's node discipline: the same card keeps its node (and with it
// a half-typed PIN), and any change of command or folder under the same
// request builds a fresh, disarmed node, so a control armed against one
// command can never approve another.
import { test, expect } from 'vitest';
import { renderRootCard, renderRootResult } from '../../src/views/root-card.js';
import type { RootCard, RootCommand } from '../../src/model/root.js';
import type { Handlers } from '../../src/views/types.js';

const CARD: RootCard = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: '/', requested_at: 1, expires_at: 2 };

function handlers(approved: RootCommand[]): Handlers {
  return { onRootApprove: (c: RootCommand) => { approved.push(c); } } as unknown as Handlers;
}

// Mutation: key the card by request id alone — the swapped card reuses the
// armed node and its approve hands over the snapshot of the first command.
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

  // What each node approves is the command it shows.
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

// Property: putting a red root line away with its × tells the shell which
// request it was, so the line is remembered and not drawn again on a reload.
// A grey running line has no × at all.
// Mutation: drop the listener `renderRootResult` adds to the × — the handler
// is never called.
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
