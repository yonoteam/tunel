/** The shared view helpers supply presentation rules so views use consistent rows and labels. */

import { isLive } from '../state.js';

export function el(tag: string, props: Partial<HTMLElement> = {}, text?: string): HTMLElement {
  const e = document.createElement(tag);
  Object.assign(e, props);
  if (text !== undefined) e.textContent = text;
  return e;
}

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The one drawn bracket for Back (left) and forward (right). Same size and
 *  stroke for both, so the pair always reads as a pair. Decorative: the
 *  button's name is its label text. */
export function backBracket(dir: 'left' | 'right'): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 10 20');
  svg.setAttribute('width', '10');
  svg.setAttribute('height', '20');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.42');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('data-back-bracket', dir);
  svg.style.flex = 'none';
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', dir === 'left' ? 'M9 1L1 10l8 9' : 'M1 1l8 9-8 9');
  svg.appendChild(path);
  return svg;
}

/** A left bracket, a 7px gap and the label text. */
export function backLabel(text: string): DocumentFragment {
  const frag = document.createDocumentFragment();
  const bracket = backBracket('left');
  bracket.style.marginRight = '7px';
  frag.appendChild(bracket);
  frag.appendChild(document.createTextNode(text));
  return frag;
}

/** Commands and codes must be transcribed exactly. Use body-size monospace,
 *  horizontal scrolling and no wrapping to avoid apparent line breaks. */
export function codeBox(text: string): HTMLElement {
  const box = el('div', { className: 'codebox' }, text);
  box.setAttribute('data-codebox', '');
  return box;
}

/** Wrap only between metadata parts so phrases such as "waiting for you"
 *  stay together. Separate parts with a middle dot and space. */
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

/** Relative time displays future timestamps as "just now" to tolerate phone/server clock skew. */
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

/** The short directory label preserves the directory's last two components to orient the reader inside
 *  a session. Long unbroken paths overflow, and CSS end ellipsis alone would
 *  hide the folder name. Keep CSS clipping for tails that still overflow. */
export function shortDir(dir: string): string {
  const parts = dir.split('/').filter((p) => p.length > 0);
  if (parts.length <= 2) return dir.length > 1 ? dir.replace(/\/+$/, '') : dir;
  return `…/${parts.slice(-2).join('/')}`;
}

/** The basename helper shares folder naming between session rows and banners. Fall back to the
 *  resident id when no directory is available, including with older servers,
 *  so titles are never empty. */
export function basename(dir: string | undefined, id: string): string {
  if (!dir) return id;
  const parts = dir.split('/').filter((p) => p.length > 0);
  return parts.at(-1) ?? id;
}

/** The display-name helper prefers the normalized resident name: several residents can share a directory.
 *  Use the folder only as a legacy fallback. */
export function residentDisplayName(row: { id: string; name?: string; dir?: string }): string {
  const name = row.name?.trim();
  return name || basename(row.dir, row.id);
}

/** The transcript clock label uses local wall-clock time for transcript entries so labels remain accurate
 *  while the operator reads older messages. Relative labels would become stale. */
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
  // Stopping is a transient overlay, not a lifecycle state. The server derives
  // it while executing the kill. See `ModelRow.stopping`.
  stopping: 'Stopping…',
};

/** The state label preserves unknown state words for forward compatibility. */
export function stateWord(word: string): string {
  return LABELS[word] ?? word;
}

/** The state pill uses dot shape as well as color to distinguish live states. Stopping is a
 *  separate overlay that can accompany any lifecycle state. Default it to
 *  false for callers without row data. Keep its dot filled: a kill request
 *  does not confirm that the resident has stopped. */
export function statePill(state: string, stopping = false): HTMLElement {
  const live = stopping || isLive(state);
  const word = stopping ? 'stopping' : state;
  const pill = el('span', { className: `statepill${live ? ' is-live' : ''}` });
  pill.setAttribute('data-state', word);
  pill.appendChild(el('span', { className: `dot${live ? '' : ' is-hollow'}` }));
  pill.appendChild(el('span', {}, stateWord(word)));
  return pill;
}

/** The ancestor check excludes controls inside collapsed panels, including ancestors hidden through
 *  CSS. Start at the parent: a control's own `display:none` must still reach
 *  the zero-height check in `assertTargets`. */
function hasCollapsedAncestor(el: Element, root: HTMLElement): boolean {
  let node: HTMLElement | null = el.parentElement;
  while (node) {
    if (getComputedStyle(node).display === 'none') return true;
    if (node === root) return false;
    node = node.parentElement;
  }
  return false;
}

/** The target assertion requires 44px-high touch targets for iOS. The real Chromium layout in
 *  `pwa/scripts/check-targets.mjs` measures each screen. Unit tests with stubbed
 *  rectangles cannot establish target sizes because jsdom returns zero geometry. */
export function assertTargets(root: HTMLElement, measured = false): string[] {
  const bad: string[] = [];
  const bounds = root.getBoundingClientRect();
  // Include disclosure summaries and non-native buttons so changing element
  // types cannot silently exempt controls. The `data-tap` opt-in also measures
  // slider knobs separately from their larger keyboard-accessible tracks:
  // the track's passing size does not establish that the touch target passes.
  // The 2026-08-20 measurements found 52px tracks and 44px knobs. Measuring
  // tracks alone missed the actual Send, Stop and deploy touch targets.
  // Omitting `summary` likewise leaves tool-call disclosure toggles unmeasured.
  for (const c of Array.from(root.querySelectorAll('button, input, a[href], summary, [role="button"], [data-tap]'))) {
    const r = (c as HTMLElement).getBoundingClientRect();
    const name = c.className || c.tagName;
    // Closed panels intentionally hide controls, such as enrolment PIN fields.
    // Exempt their descendants, but let a control's own zero height fail.
    if (hasCollapsedAncestor(c, root)) continue;
    // Zero height means no touch target. Enforce this only with real layout,
    // because jsdom reports zero for every control.
    if (r.height === 0) {
      if (measured) bad.push(`${name}: no height at all, so nothing is there to tap`);
      continue;
    }
    if (r.height < 44) bad.push(`${name}@${Math.round(r.height)}`);
    // A negative margin can move a correctly sized target beyond the left edge.
    // Check position as well as height when real layout is available.
    if (measured && r.left < bounds.left - 0.5) {
      bad.push(`${name}: starts ${Math.round(bounds.left - r.left)}px past the screen's left edge`);
    }
  }
  return bad;
}

/** The dismissal set keeps dismissals in memory so reloads show messages for reassessment. */
const dismissed = new Set<string>();

/** Return null for a dismissed key so redraws keep the message hidden. Callers
 *  must key distinct events separately to allow later messages of the same kind. */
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

/** A native checkbox with switch semantics participates in target checks and
 *  exposes on/off state to assistive technology. Overlay it on the whole label
 *  so word and track share one 44px target. The caller supplies the marker
 *  attribute, checked state and handler. Derive checked state from navigation
 *  rather than accepting the native toggle before the screen changes. */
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
