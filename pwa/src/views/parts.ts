/** Shared building blocks for the view modules. Kept in one place so four
 *  views cannot drift into four spellings of the same row. */

import { isLive } from '../state.js';

export function el(tag: string, props: Partial<HTMLElement> = {}, text?: string): HTMLElement {
  const e = document.createElement(tag);
  Object.assign(e, props);
  if (text !== undefined) e.textContent = text;
  return e;
}

/** A command or a code the operator reads off this screen and types somewhere
 *  else: grey, monospaced at the body size, never wrapped, and scrolled
 *  sideways when it is wider than the column, the way a code block reads in a
 *  Markdown document. Wrapping would put a line break inside something that
 *  has to be typed exactly. */
export function codeBox(text: string): HTMLElement {
  const box = el('div', { className: 'codebox' }, text);
  box.setAttribute('data-codebox', '');
  return box;
}

/** The grey line under or beside a resident's name. Each part is one piece
 *  the engine may not break inside, so the line wraps only between parts and
 *  "waiting for you" never leaves "you" alone on a line of its own. The words
 *  read exactly as the parts joined with " · ". */
export function metaLine(parts: readonly string[]): HTMLElement {
  const line = el('div', { className: 'resident-meta' });
  parts.forEach((part, i) => {
    const last = i === parts.length - 1;
    line.appendChild(el('span', { className: 'meta-part' }, last ? part : `${part} \u00b7`));
    if (!last) line.appendChild(document.createTextNode(' '));
  });
  return line;
}

const MINUTE = 60_000, HOUR = 3_600_000, DAY = 86_400_000;

/** How long ago something happened, in the words a person would use.
 *
 *  A timestamp in the future reads as "just now" rather than a negative
 *  interval: the server's clock and the phone's disagree, and the disagreement
 *  is not worth showing.
 */
export function relativeTime(then: number, now: number): string {
  const ms = now - then;
  if (ms < 5_000) return 'just now';
  if (ms < MINUTE) return `${Math.floor(ms / 1000)} seconds ago`;
  if (ms < 2 * MINUTE) return '1 minute ago';
  if (ms < HOUR) return `${Math.floor(ms / MINUTE)} minutes ago`;
  if (ms < 2 * HOUR) return '1 hour ago';
  if (ms < DAY) return `${Math.floor(ms / HOUR)} hours ago`;
  if (ms < 2 * DAY) return 'yesterday';
  return `${Math.floor(ms / DAY)} days ago`;
}

/** A working directory as a phone can read it: the last two components, with a
 *  leading ellipsis when anything was cut.
 *
 *  An absolute path is a single token with no spaces, so there is nothing for
 *  the browser to wrap at and it runs off the edge of the screen. Ellipsising
 *  in CSS is not enough on its own and cannot replace this: overflow is
 *  clipped at the *end*, which is the end that says which folder you are in.
 *  The whole path was never the useful part here — the row on the session list
 *  is where a session is identified, and this line is there to orient someone
 *  already inside it. The CSS rule still exists, for a two-component tail long
 *  enough to overflow by itself. */
export function shortDir(dir: string): string {
  const parts = dir.split('/').filter((p) => p.length > 0);
  if (parts.length <= 2) return dir.length > 1 ? dir.replace(/\/+$/, '') : dir;
  return `…/${parts.slice(-2).join('/')}`;
}

/** The last path segment, so a screen leads with a place the operator
 *  recognises rather than a generated id. Falls back to the model id — the
 *  only handle left — when the server predates the `dir` field or the resident
 *  has none.
 *
 *  Here rather than in `list.ts`, where it began, because the session banner
 *  now names a session the same way its row does and two spellings of "which
 *  folder is this" would drift. The fallback is why this is one rule worth
 *  sharing rather than a `split('/')` at each site: a resident with no
 *  directory would otherwise be given a title with nothing in it. */
export function basename(dir: string | undefined, id: string): string {
  if (!dir) return id;
  const parts = dir.split('/').filter((p) => p.length > 0);
  return parts.at(-1) ?? id;
}

/** The resident's identity in text about actions performed on that resident.
 *
 *  A directory can be shared by several residents, so it is only a legacy
 *  fallback, never the identity when a normalized name is available. */
export function residentDisplayName(row: { id: string; name?: string; dir?: string }): string {
  const name = row.name?.trim();
  return name || basename(row.dir, row.id);
}

/** A message's time of day, local and zero-padded — "09:38", not "3 minutes
 *  ago". A trace is a log scrolled back through: a relative time goes stale as
 *  the read goes on, while a wall-clock time stays true regardless of when it
 *  is looked at. */
export function clockTime(ts: number): string {
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

const LABELS: Record<string, string> = {
  running: 'Running',
  starting: 'Starting',
  'handing-off': 'Handing off',
  reconfiguring: 'Reconfiguring',
  'handed-off': 'Handed off',
  stopped: 'Stopped',
  unreachable: 'Unreachable',
  // Not one of the server's six states, and deliberately spelled like them:
  // a stop in flight is derived on the way to the wire and lives only as long
  // as the process running the kill. See `ModelRow.stopping`.
  stopping: 'Stopping…',
};

/** The word a state is shown as. Unknown words pass through unchanged. */
export function stateWord(word: string): string {
  return LABELS[word] ?? word;
}

/** A state as a pill. The dot is filled for a live state and a hollow ring
 *  otherwise, so the states differ by shape as well as by colour.
 *
 *  `stopping` is a *second* argument rather than a seventh state word,
 *  because it is not one: the row carries it beside its state, the server
 *  derives it per publish, and it can sit over any of the six. It defaults to
 *  false, so a caller that has no row to read — the session header, which is
 *  handed a word and nothing else — is unchanged.
 *
 *  A stopping pill keeps the filled dot. The resident is still up: this side
 *  has been told a kill was ordered, never that it landed, and a hollow ring
 *  would claim the death nothing here can confirm. */
export function statePill(state: string, stopping = false): HTMLElement {
  const live = stopping || isLive(state);
  const word = stopping ? 'stopping' : state;
  const pill = el('span', { className: `statepill${live ? ' is-live' : ''}` });
  pill.setAttribute('data-state', word);
  pill.appendChild(el('span', { className: `dot${live ? '' : ' is-hollow'}` }));
  pill.appendChild(el('span', {}, stateWord(word)));
  return pill;
}

/** Whether `el` sits inside an ancestor (strictly above it, up to and
 *  including `root`) that computes `display:none` — a real browser's
 *  cascade resolving a closed panel's `[hidden]` attribute, which jsdom
 *  never lays out either way so this is always `false` there. Checked from
 *  the element's own *parent* upward: `el`'s own `display:none` is a
 *  different case, left to the zero-height branch in `assertTargets`
 *  unchanged. */
function hasCollapsedAncestor(el: Element, root: HTMLElement): boolean {
  let node: HTMLElement | null = el.parentElement;
  while (node) {
    if (getComputedStyle(node).display === 'none') return true;
    if (node === root) return false;
    node = node.parentElement;
  }
  return false;
}

/** Every visible control under 44 px, described. Empty means all pass.
 *
 *  iOS treats anything smaller as an awkward target. This exists as a function
 *  rather than a note in a review because the rule has been broken by controls
 *  that looked fine — it is checked, per screen, by the Chromium harness in
 *  `pwa/scripts/check-targets.mjs` (`npm run check:targets`), which renders
 *  real layout. The unit test for this function below only exercises it
 *  against a stubbed rect and cannot enforce the rule on its own — jsdom's
 *  layout engine returns 0 for every measurement. */
export function assertTargets(root: HTMLElement, measured = false): string[] {
  const bad: string[] = [];
  const bounds = root.getBoundingClientRect();
  // `summary` is a real tappable control — a tool call's disclosure toggle,
  // the most-tapped control on the trace screen — and was missing from this
  // list entirely, so this gate reported every screen clean while never
  // once measuring it.
  // `[role=button]` is here because the two most consequential controls on the
  // session screen stopped being `<button>`s: a slide-to-confirm is built from
  // a div, and without this line replacing a button with one would silently
  // remove it from the only measurement that has ever caught a mis-sized
  // control.
  // `[data-tap]` is the general form of the same opt-in: the rule for any
  // interactive element that is not a native control and does not carry
  // `role="button"` either. `slideToConfirm`'s knob (`slider.ts`) is what
  // sets it: the track carries `role="button"` for the keyboard path, but a
  // finger presses the knob, not the track, and the two are different sizes
  // — the track passes trivially at 52px while the knob sits at exactly the
  // 44px minimum. Without this, every slider in the app (Send, Stop, and the
  // deploy card) reported the track's height and never measured the control
  // a thumb actually has to hit.
  for (const c of Array.from(root.querySelectorAll('button, input, a[href], summary, [role="button"], [data-tap]'))) {
    const r = (c as HTMLElement).getBoundingClientRect();
    const name = c.className || c.tagName;
    // A control genuinely inside a collapsed ancestor — a closed panel's own
    // `[hidden]` resolving to `display:none`, the shape the deploy-enrolment
    // control's PIN fields and Cancel/Create buttons take while the panel is
    // shut — is not the defect the zero-height check just below exists for.
    // That check is about a control meant to be on screen *right now*
    // collapsing anyway; a control inside something the operator has not
    // opened is not on screen by design, and flagging it would make "hide
    // real controls behind a closed panel" itself a measured failure. Walked
    // from the element's own parent, not from the element itself: an
    // element's *own* `display:none` still reaches the zero-height branch
    // below, unchanged, matching the pinned "collapsed to no height" test.
    if (hasCollapsedAncestor(c, root)) continue;
    // A control with no height at all is not a small target, it is an absent
    // one — a rule that collapses it is the worst version of this defect, not
    // an exempt one. It can only be judged where layout is real: jsdom returns
    // zero for every measurement, so under it this skip is the only thing
    // keeping the check from failing every control on every screen.
    if (r.height === 0) {
      if (measured) bad.push(`${name}: no height at all, so nothing is there to tap`);
      continue;
    }
    if (r.height < 44) bad.push(`${name}@${Math.round(r.height)}`);
    // Off the left edge is the other way a control goes wrong while measuring
    // 44px: a negative margin that assumes a padded parent it does not have
    // puts it half under the bezel. Also only answerable where layout is real.
    if (measured && r.left < bounds.left - 0.5) {
      bad.push(`${name}: starts ${Math.round(bounds.left - r.left)}px past the screen's left edge`);
    }
  }
  return bad;
}

/** Keys dismissed since this page loaded. In memory only: a reload brings a
 *  message back, which is the right answer to "is it still true?". */
const dismissed = new Set<string>();

/** Give a red or yellow message its dismiss control.
 *
 *  Returns null when `key` was already dismissed, so a caller that re-renders
 *  on every event simply draws nothing. The key carries the message's identity
 *  — `kind + ':' + (nonce ?? text)` — so a new message of the same kind is a
 *  different key and appears again. */
export function dismissible(banner: HTMLElement, key: string): HTMLElement | null {
  if (dismissed.has(key)) return null;
  const close = el('button');
  close.setAttribute('type', 'button');
  close.setAttribute('data-dismiss', '');
  close.setAttribute('aria-label', 'Dismiss');
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', 'i');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', 'M6 6l12 12M18 6L6 18');
  svg.appendChild(path);
  close.appendChild(svg);
  close.addEventListener('click', () => {
    dismissed.add(key);
    banner.remove();
  });
  banner.appendChild(close);
  return banner;
}

/** A switch that says what it governs in one word: the app screen's *App*
 *  (`.word-switch` in `app.css`).
 *
 *  A real checkbox with the switch role, so `check:targets` measures it and a
 *  screen reader says "on" and "off". It is laid over the whole label, so the
 *  word and the track are one 44px target; what is drawn is the track and the
 *  knob beside it. `attr` names the checkbox for its caller. The caller owns
 *  `checked` and the handler: the screen draws the state it is in, never
 *  the tap. */
export function wordSwitch(word: string, attr: string): HTMLLabelElement {
  const label = el('label', { className: 'word-switch' }, word) as HTMLLabelElement;
  const input = el('input') as HTMLInputElement;
  input.type = 'checkbox';
  input.setAttribute('role', 'switch');
  input.setAttribute(attr, '');
  const track = el('span', { className: 'scripts-track' });
  track.setAttribute('aria-hidden', 'true');
  track.appendChild(el('span', { className: 'scripts-knob' }));
  label.append(input, track);
  return label;
}
