import { independentDecisionReachable, independentPossiblyAlive } from './model/lifecycle-facts.js';

/** What a session's state means for the screen. One module, because three files
 *  each carried their own copy of "running or starting" and a new state would
 *  have had to be remembered in all of them. */

/** States in which the resident is not known to be down. `handing-off` is a
 *  kill in flight, `reconfiguring` has a durable authority operation in
 *  progress, and `unreachable` is a resident whose death could not be
 *  confirmed — none is a session to offer a pick-up on. */
export function isLive(state: string): boolean {
  return independentPossiblyAlive(state);
}

/** Stop is offered wherever a kill has something to act on. A stop on a state
 *  that turns out to be already down finds nothing and settles the record,
 *  which is the exit from `unreachable`. */
export function offersStop(state: string): boolean {
  return isLive(state);
}

/** Pick up is offered on the two resting states. `handed-off` is one of them:
 *  the state is a label, and whether a terminal holds the transcript is
 *  something only the server can measure. */
export function offersPickUp(state: string): boolean {
  return !isLive(state);
}

/** The two states in which an answer to an approval request can still reach
 *  the harness that asked.
 *
 *  Narrower than `isLive` on purpose, and this is the difference: a stop is
 *  worth attempting wherever a kill might have something to act on, but a
 *  decision is only worth *offering* where something is still waiting for it.
 *  A resident that ends while it is blocked has its pending requests dropped
 *  with no resolved record written for them, so a card on a `handing-off`,
 *  `unreachable`, `handed-off` or `stopped` session is answering a request the
 *  control plane no longer holds — a control that is present, wired and
 *  inert. */
export function canDecide(state: string): boolean {
  return independentDecisionReachable(state);
}
