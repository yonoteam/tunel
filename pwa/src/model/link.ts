import type { Transition } from './types.js';
import type { LinkState } from './types.js';

export const initialLink: LinkState = { connState: 'connecting' };

export function status(s: LinkState, state: string): Transition<LinkState> {
  return { state: { connState: state }, effects: [] };
}

export function heartbeatLost(_s: LinkState): Transition<LinkState> {
  return { state: { connState: 'kill switch may be down' }, effects: [] };
}

export function heartbeatOk(_s: LinkState): Transition<LinkState> {
  return { state: { connState: 'live' }, effects: [] };
}
