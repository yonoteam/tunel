import { describe, it, expect } from 'vitest';
import { isLive, offersStop, offersPickUp } from '../src/state.js';

const ALL = ['starting', 'running', 'handing-off', 'reconfiguring', 'handed-off', 'stopped', 'unreachable'];

describe('what a state offers', () => {
  /** A session with no control is a dead end, and a session with both is a
   *  screen that contradicts itself. */
  it('offers exactly one of Stop and Pick up in every state', () => {
    for (const s of ALL) {
      expect(offersStop(s) !== offersPickUp(s), `${s} offers ${offersStop(s)}/${offersPickUp(s)}`).toBe(true);
    }
  });

  /** The state that had no exit at all: Pick up refused it, Remove called it
   *  running, and Stop was never drawn. */
  it('offers a handed-off session somewhere to go', () => {
    expect(offersPickUp('handed-off')).toBe(true);
  });

  /** Death is unproven, so a relaunch could be the second writer — but a kill
   *  can still be attempted, and a confirmed one opens both. */
  it('offers an unreachable session a stop and not a pick up', () => {
    expect(offersStop('unreachable')).toBe(true);
    expect(offersPickUp('unreachable')).toBe(false);
  });

  /** A kill in flight is not down yet. */
  it('groups a handoff in flight with the live sessions', () => {
    expect(isLive('handing-off')).toBe(true);
    expect(isLive('handed-off')).toBe(false);
  });

  it('keeps a reconfiguring resident live, stoppable, and unavailable for pick up', () => {
    expect(isLive('reconfiguring')).toBe(true);
    expect(offersStop('reconfiguring')).toBe(true);
    expect(offersPickUp('reconfiguring')).toBe(false);
  });

  /** A word this app does not know must not silently become a live session
   *  with a Stop the server will refuse. */
  it('treats an unknown state as not live', () => {
    expect(isLive('something-new')).toBe(false);
  });
});
