import { describe, it, expect } from 'vitest';
import { isLive, offersStop, offersPickUp } from '../src/model/state.js';

const ALL = ['starting', 'running', 'handing-off', 'reconfiguring', 'handed-off', 'stopped', 'unreachable'];

describe('what a state offers', () => {
  /** Offer one recovery action: neither control would leave no way forward,
   *  while both would imply contradictory lifecycle states. */
  it('offers exactly one of Stop and Pick up in every state', () => {
    for (const s of ALL) {
      expect(offersStop(s) !== offersPickUp(s), `${s} offers ${offersStop(s)}/${offersPickUp(s)}`).toBe(true);
    }
  });

  /** A handed-off row must remain usable even when removal calls it running
   *  and Stop is absent. Pick up provides the recovery action. */
  it('offers a handed-off session somewhere to go', () => {
    expect(offersPickUp('handed-off')).toBe(true);
  });

  /** An unreachable resident may still run, so relaunch risks a second writer.
   *  Offer Stop until termination is confirmed, then allow pick-up and removal. */
  it('offers an unreachable session a stop and not a pick up', () => {
    expect(offersStop('unreachable')).toBe(true);
    expect(offersPickUp('unreachable')).toBe(false);
  });

  /** A pending kill does not establish process termination. */
  it('groups a handoff in flight with the live sessions', () => {
    expect(isLive('handing-off')).toBe(true);
    expect(isLive('handed-off')).toBe(false);
  });

  it('keeps a reconfiguring resident live, stoppable, and unavailable for pick up', () => {
    expect(isLive('reconfiguring')).toBe(true);
    expect(offersStop('reconfiguring')).toBe(true);
    expect(offersPickUp('reconfiguring')).toBe(false);
  });

  /** Unknown states must not become live by default and offer a Stop the
   *  server would refuse. */
  it('treats an unknown state as not live', () => {
    expect(isLive('something-new')).toBe(false);
  });
});
