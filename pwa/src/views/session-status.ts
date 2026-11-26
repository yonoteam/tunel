import { relativeTime } from './parts.js';
import { pathIcon, crossIcon, type SessionState } from './session-parts.js';
import type { StopStatus, ResumeStatus } from './types.js';
import { DISK_RESIDENT_EMERGENCY_SENTENCE, DISK_RESIDENT_UNAVAILABLE_SENTENCE, SANDBOX_UNAVAILABLE_SENTENCE } from '../model/refusals.js';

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
  if (s.state === 'unacknowledged') return 'No answer — it may still be running. Try again.';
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
 * failure. Use the halt tone for all three. Treat `not-found` as
 * informational. */
export function stopBannerClass(s: StopStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'stopped' || s.result === 'interrupted') return 'is-ok';
  if (s.result === 'not-found') return 'is-pending';
  return 'is-halt';
}

/** Resume status text distinguishes actionable refusals: `in-use` requires
 * closing the terminal, `handing-off` requires waiting for handoff, and
 * `unreachable` requires a confirmed stop. */
export function resumeStatusText(s: ResumeStatus): string {
  if (s.state === 'pending') return 'Picking it up…';
  if (s.state === 'unacknowledged') return 'No answer — it may have resumed. Try again.';
  switch (s.result) {
    case 'resumed': return 'Resumed.';
    case 'resource-safety-unavailable': return 'Tunel could not establish the shared resident safety boundary. No resident was started.';
    case 'disk-emergency': return DISK_RESIDENT_EMERGENCY_SENTENCE;
    case 'disk-safety-unavailable': return DISK_RESIDENT_UNAVAILABLE_SENTENCE;
    case 'sandbox-unavailable': return SANDBOX_UNAVAILABLE_SENTENCE;
    case 'not-found': return 'This session no longer exists.';
    case 'already-running': return 'Already running.';
    case 'starting': return 'Already starting.';
    case 'handing-off': return 'Handing off to a terminal. Wait, then try again.';
    case 'in-use': return 'Open in a terminal. Close it there, then try again.';
    case 'no-session': return 'Nothing to pick up — it never started.';
    case 'unreachable': return 'Stop it first, then pick it up.';
    case 'failed': return 'Couldn’t pick it up. Try again.';
    default: return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** The failure tone and icon identify definite resume refusals, including
 * terminal ownership, unconfirmed stop, handoff and safety failures. Share
 * the classification so colour and icon cannot disagree. */
export function isDefiniteResumeRefusal(s: ResumeStatus): boolean {
  return s.result === 'in-use' || s.result === 'unreachable' || s.result === 'handing-off' || s.result === 'failed' || s.result === 'resource-safety-unavailable' || s.result === 'disk-emergency' || s.result === 'disk-safety-unavailable' || s.result === 'sandbox-unavailable';
}

/** Keep aligned with the result cases in `resumeStatusText`. */
const KNOWN_RESUME_RESULTS: ReadonlySet<string> = new Set([
  'resumed', 'not-found', 'already-running', 'starting', 'handing-off', 'in-use', 'no-session',
  'unreachable', 'failed',
  'resource-safety-unavailable',
  'disk-emergency',
  'disk-safety-unavailable',
  'sandbox-unavailable',
]);

/** An acknowledged result outside this build's vocabulary is displayed as
 * `Failed (…)`, with failure styling rather than pending styling. */
function isUnknownResumeAnswer(s: ResumeStatus): boolean {
  return s.state === 'acknowledged' && (s.result === undefined || !KNOWN_RESUME_RESULTS.has(s.result));
}

/** Definite refusals and unknown answers use halt styling. Only `resumed`
 * is a success. Other known results are informational. */
export function resumeBannerClass(s: ResumeStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'resumed') return 'is-ok';
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return 'is-halt';
  return 'is-pending';
}

export function resumeBannerIcon(s: ResumeStatus): SVGElement {
  if (s.state === 'unacknowledged') return crossIcon();
  if (s.result === 'resumed') return checkIcon();
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return warnBannerIcon();
  return clockIcon();
}

/** The Stop banner uses a clock for pending or informational results, a check
 * for confirmed termination or interruption, a cross for no answer, and a
 * warning otherwise. */
export function stopBannerIcon(s: StopStatus): SVGElement {
  if (s.state === 'unacknowledged') return crossIcon();
  if (s.state === 'pending' || s.result === 'not-found') return clockIcon();
  if (s.result === 'stopped' || s.result === 'interrupted') return checkIcon();
  return warnBannerIcon();
}

/** The stopped divider uses the last frame timestamp, falling back to the
 * row's last activity.
 * Omit the divider if neither is known. The render clock is not evidence of
 * when the resident stopped.
 *
 * Compute the rendered text before building the tail so its signature
 * detects relative-time changes and cannot disagree with the displayed
 * divider. */
export function stoppedDivider(state: SessionState, now: number): string | null {
  if (state.mode !== 'stopped') return null;
  const lastFrame = state.frames[state.frames.length - 1];
  const stoppedAt = lastFrame ? lastFrame.ts : state.stoppedAt;
  if (stoppedAt === undefined) return null;
  return `stopped here · ${relativeTime(stoppedAt, now)}`;
}
