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
// The statusbanner's per-outcome icons — state is never carried by colour
// alone anywhere else in this app (a filled dot vs. a hollow ring on the
// session list is the same rule), so the four stop outcomes get one too.
const checkIcon = () => pathIcon(['M5 12.5l4.5 4.5L19 7']);
const clockIcon = () => circleIcon('12', '12', '8', ['M12 7.5V12l3 2']);
const warnBannerIcon = () => pathIcon(['M12 4.5l8.5 15h-17z', 'M12 10v4M12 16.6v.1']);

/** What the user is told about a stop, per outcome. The failing outcomes are
 *  spelled out rather than left to a status word: `failed` means the stop
 *  could not be confirmed, and no answer at all means nothing is known — the
 *  two cases where the model may still be running after the button was
 *  pressed, and both say so. */
export function stopStatusText(s: StopStatus): string {
  if (s.state === 'pending') return s.mode === 'interrupt' ? 'Interrupting…' : 'Stopping…';
  if (s.state === 'unacknowledged') return 'No answer — it may still be running. Try again.';
  switch (s.result) {
    case 'stopped': return 'Stopped.';
    case 'interrupted': return 'Interrupted.';
    case 'failed': return 'May still be running. Try Stop again.';
    case 'not-found': return 'Nothing was running to stop.';
    // A word this build does not know confirms nothing, so it carries the
    // same warning as a failure.
    default: return `Failed (${s.result ?? 'unknown'}). May still be running.`;
  }
}

/** Which banner tone a stop outcome reads as. An unacknowledged stop is the
 *  kill switch failing to report, which is exactly as concerning as a
 *  confirmed failure — both get the halt tone rather than a neutral one, and
 *  so does a word this build does not know, which confirms nothing either.
 *  `not-found` is the one informational answer. */
export function stopBannerClass(s: StopStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'stopped' || s.result === 'interrupted') return 'is-ok';
  if (s.result === 'not-found') return 'is-pending';
  return 'is-halt';
}

/** What the user is told about a resume, per outcome, in the same short
 *  register as `stopStatusText`. Every outcome gets its own sentence:
 *  `in-use`, `handing-off` and `unreachable` in particular are different,
 *  actionable facts — something else has the session open, a stop is still in
 *  flight, or it cannot yet be confirmed down — and must not collapse into one
 *  message. */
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

/** A refusal that names something definite the operator still has to wait on
 *  or go act on — a terminal has the session, a stop cannot be confirmed, a
 *  handoff is in flight, or it failed outright — reads the same as a failure:
 *  a halt, not a pending state. Shared between the class and the icon below
 *  so the two can't drift onto different words. */
export function isDefiniteResumeRefusal(s: ResumeStatus): boolean {
  return s.result === 'in-use' || s.result === 'unreachable' || s.result === 'handing-off' || s.result === 'failed' || s.result === 'resource-safety-unavailable' || s.result === 'disk-emergency' || s.result === 'disk-safety-unavailable' || s.result === 'sandbox-unavailable';
}

/** Every answer to a pick-up that `resumeStatusText` has a sentence for. */
const KNOWN_RESUME_RESULTS: ReadonlySet<string> = new Set([
  'resumed', 'not-found', 'already-running', 'starting', 'handing-off', 'in-use', 'no-session',
  'unreachable', 'failed',
  'resource-safety-unavailable',
  'disk-emergency',
  'disk-safety-unavailable',
  'sandbox-unavailable',
]);

/** An answered pick-up whose word this build does not know: drawn as
 *  `Failed (…)`, and read as a failure rather than as something to wait on. */
function isUnknownResumeAnswer(s: ResumeStatus): boolean {
  return s.state === 'acknowledged' && (s.result === undefined || !KNOWN_RESUME_RESULTS.has(s.result));
}

/** Which banner tone a resume outcome reads as. `in-use`, `unreachable`,
 *  `handing-off` and `failed` all read as halts: each is a definitive "no,
 *  and here is why" rather than something still to wait on, even though a
 *  server process is or was involved. `resumed` is the one success. Every
 *  other word — nothing was there to pick up, or it is already up — is
 *  informational. */
export function resumeBannerClass(s: ResumeStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'resumed') return 'is-ok';
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return 'is-halt';
  return 'is-pending';
}

/** Which icon a resume outcome gets, matched one-for-one with the branches
 *  above. */
export function resumeBannerIcon(s: ResumeStatus): SVGElement {
  if (s.state === 'unacknowledged') return crossIcon();
  if (s.result === 'resumed') return checkIcon();
  if (isDefiniteResumeRefusal(s) || isUnknownResumeAnswer(s)) return warnBannerIcon();
  return clockIcon();
}

/** Which icon a stop outcome gets, matched one-for-one with the branches
 *  above — a confirmed stop is a check, a failed or unrecognised one a
 *  warning, a silent server a cross, and a stop still waiting or "nothing to
 *  stop" (informational rather than either good or bad news) a clock. */
export function stopBannerIcon(s: StopStatus): SVGElement {
  if (s.state === 'unacknowledged') return crossIcon();
  if (s.state === 'pending' || s.result === 'not-found') return clockIcon();
  if (s.result === 'stopped' || s.result === 'interrupted') return checkIcon();
  return warnBannerIcon();
}

/** The "stopped here" divider's text, or `null` where there is none.
 *
 *  "Stopped here" is only true with a real timestamp behind it: the last
 *  frame's own ts when there is one, the row's last_activity when the trace
 *  hasn't loaded yet (or never had anything to load), and no divider at all
 *  when neither is known — never `now`, which is the render's own clock and
 *  says nothing true about the model.
 *
 *  Computed as a string rather than left to the build, so the tail's signature
 *  and the row it stands for cannot disagree: the relative time goes stale on
 *  its own, and comparing the rendered words is what notices. */
export function stoppedDivider(state: SessionState, now: number): string | null {
  if (state.mode !== 'stopped') return null;
  const lastFrame = state.frames[state.frames.length - 1];
  const stoppedAt = lastFrame ? lastFrame.ts : state.stoppedAt;
  if (stoppedAt === undefined) return null;
  return `stopped here · ${relativeTime(stoppedAt, now)}`;
}
