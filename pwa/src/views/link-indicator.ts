import { el, linkWord } from './parts.js';

export interface ConversationLink {
  state: string;
  recording: boolean;
}

export function linkIndicator(slot: HTMLElement, connState: string | undefined, recording: boolean): void {
  let link = slot.querySelector<HTMLElement>(':scope > [data-link-state]');
  if (!link) {
    link = el('span', { className: 'workspaces-link' });
    link.setAttribute('data-link-state', '');
    slot.appendChild(link);
  }
  const linked = connState === undefined || connState === 'live';
  link.classList.toggle('is-linked', linked);
  link.classList.toggle('is-lost', !linked);
  link.classList.toggle('is-recording', linked && recording);
  if (linked) {
    link.setAttribute('role', 'img');
    link.setAttribute('aria-label', recording ? 'Linked, recording diagnostics' : 'Linked');
    if (!link.firstElementChild) link.replaceChildren(el('span', { className: 'dot' }));
  } else {
    link.removeAttribute('role');
    link.removeAttribute('aria-label');
    const words = linkWord(connState);
    if (link.textContent !== words) link.textContent = words;
  }
}

export function conversationLinkIndicator(slot: HTMLElement, state: ConversationLink | undefined): void {
  slot.hidden = state?.recording !== true;
  if (!slot.hidden) linkIndicator(slot, state?.state, true);
}
