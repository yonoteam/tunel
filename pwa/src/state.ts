import { independentDecisionReachable, independentPossiblyAlive } from './model/lifecycle-facts.js';

/** Screens share lifecycle presentation rules so new states cannot be classified
 * differently by different screens. */

/** The predicate treats uncertain death as possibly live. The `handing-off` state has a kill
 * in flight, `reconfiguring` has a durable authority operation in progress,
 * and `unreachable` lacks confirmed death. None permits pick-up. */
export function isLive(state: string): boolean {
  return independentPossiblyAlive(state);
}

/** Offer Stop while a process might exist. If it is already down, Stop
 * settles the record, allowing recovery from `unreachable`. */
export function offersStop(state: string): boolean {
  return isLive(state);
}

/** A `handed-off` label does not prove a terminal is using the transcript.
 * The server measures transcript use when processing pick-up. */
export function offersPickUp(state: string): boolean {
  return !isLive(state);
}

/** Offer decisions only while the requesting harness can receive them.
 * Unlike Stop, which remains useful while death is uncertain, an approval
 * cannot resolve a request the control plane has dropped. Resident exit
 * drops pending requests without resolved records, so cards remaining on
 * `handing-off`, `unreachable`, `handed-off`, or `stopped` sessions must not
 * offer ineffective controls. */
export function canDecide(state: string): boolean {
  return independentDecisionReachable(state);
}
