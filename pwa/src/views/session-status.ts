import { pathIcon } from './session-parts.js';
import type { StopStatus, ResumeStatus } from './types.js';
import { PICK_UP_SENTENCE, NOT_DELIVERED } from '../model/server-words.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

function circleIcon(cx: string, cy: string, r: string, paths: string[], className = 'i'): SVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const circle = document.createElementNS(SVG_NS, 'circle');
  circle.setAttribute('cx', cx);
  circle.setAttribute('cy', cy);
  circle.setAttribute('r', r);
  svg.appendChild(circle);
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}
// Use distinct outcome icons so status does not depend on colour alone, as
// with the list's filled dots and hollow rings.
const checkIcon = () => pathIcon(['M5 12.5l4.5 4.5L19 7']);
const clockIcon = () => circleIcon('12', '12', '8', ['M12 7.5V12l3 2']);
const warnBannerIcon = () => pathIcon(['M12 4.5l8.5 15h-17z', 'M12 10v4M12 16.6v.1']);

/** A failed or unanswered Stop cannot confirm termination. Both messages must
 * warn that the resident may still be running. */
export function stopStatusText(s: StopStatus): string {
  if (s.state === 'pending') return s.mode === 'interrupt' ? 'Interrupting…' : 'Stopping…';
  if (s.state === 'not-sent') return NOT_DELIVERED;
  if (s.state === 'unacknowledged') return 'No answer. It may still be running. Try again.';
  switch (s.result) {
    case 'stopped': return 'Stopped.';
    case 'interrupted': return 'Interrupted.';
    case 'failed': return 'May still be running. Try Stop again.';
    case 'not-found': return 'Nothing was running to stop.';
    // An unknown result also cannot confirm termination.
    default: return `Failed (${s.result ?? 'unknown'}). May still be running.`;
  }
}

/** An unanswered or unrecognised Stop is as concerning as a confirmed
 * failure. Use the halt tone for all three. */
export function stopBannerClass(s: StopStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged' || s.state === 'not-sent') return 'is-halt';
  if (s.result === 'stopped' || s.result === 'interrupted') return 'is-ok';
  if (s.result === 'not-found') return 'is-pending';
  return 'is-halt';
}

const RESUME_SENTENCE: ReadonlyMap<string, string> = new Map([
  ['resumed', 'Resumed.'],
  ...Object.entries(PICK_UP_SENTENCE),
  ['not-found', 'This resident no longer exists.'],
  ['already-running', 'Already running.'],
  ['starting', 'Already starting.'],
  ['handing-off', 'Not yet handed off. Wait, then try again.'],
  ['in-use', 'Open in a terminal. Close it there, then try again.'],
  ['no-session', 'Nothing to pick up. It never started.'],
  ['unreachable', 'Stop it first, then pick it up.'],
  ['failed', 'Couldn’t pick it up. Try again.'],
]);

/** Resume status text distinguishes actionable refusals: `in-use` requires
 * closing the terminal, `handing-off` requires waiting for handoff, and
 * `unreachable` requires a confirmed stop. */
export function resumeStatusText(s: ResumeStatus): string {
  if (s.state === 'pending') return 'Picking it up…';
  if (s.state === 'not-sent') return NOT_DELIVERED;
  if (s.state === 'unacknowledged') return 'No answer. It may have resumed. Try again.';
  return RESUME_SENTENCE.get(s.result ?? '') ?? `Failed (${s.result ?? 'unknown'}).`;
}

/** The failure tone and icon identify definite resume refusals, including
 * terminal ownership, unconfirmed stop, handoff and safety failures. Share
 * the classification so colour and icon cannot disagree. */
export function isDefiniteResumeRefusal(s: ResumeStatus): boolean {
  return s.result === 'in-use' || s.result === 'unreachable' || s.result === 'handing-off' || s.result === 'failed' || s.result === 'resource-safety-unavailable' || s.result === 'disk-emergency' || s.result === 'disk-safety-unavailable' || s.result === 'sandbox-unavailable';
}

/** An acknowledged result outside this build's vocabulary is displayed as
 * `Failed (…)`, with failure styling rather than pending styling. */
function isUnknownResumeAnswer(s: ResumeStatus): boolean {
  return s.state === 'acknowledged' && (s.result === undefined || !RESUME_SENTENCE.has(s.result));
}

export function resumeBannerClass(s: ResumeStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged' || s.state === 'not-sent') return 'is-halt';
  if (s.result === 'resumed') return 'is-ok';
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return 'is-halt';
  return 'is-pending';
}

export function resumeBannerIcon(s: ResumeStatus): SVGElement {
  if (s.state === 'unacknowledged' || s.state === 'not-sent') return warnBannerIcon();
  if (s.result === 'resumed') return checkIcon();
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return warnBannerIcon();
  return clockIcon();
}

export function stopBannerIcon(s: StopStatus): SVGElement {
  if (s.state === 'unacknowledged' || s.state === 'not-sent') return warnBannerIcon();
  if (s.state === 'pending' || s.result === 'not-found') return clockIcon();
  if (s.result === 'stopped' || s.result === 'interrupted') return checkIcon();
  return warnBannerIcon();
}

