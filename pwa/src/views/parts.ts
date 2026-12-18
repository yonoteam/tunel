/** The shared view helpers supply presentation rules so views use consistent rows and labels. */

import { isLive } from '../model/state.js';

/** The one word for something being fetched. Inside a panel it is drawn on the left,
 *  and for a whole area it is centred. */
export const LOADING = 'Loading…';
export const NO_DEPLOY_KEY = 'No deploy key on this device.';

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

export function backLabel(text: string): DocumentFragment {
  const frag = document.createDocumentFragment();
  const bracket = backBracket('left');
  bracket.style.marginRight = '7px';
  frag.appendChild(bracket);
  frag.appendChild(document.createTextNode(text));
  return frag;
}

/** The one top bar every screen has: Back, when the screen has one, then the
 * title and the trailing controls. A string title becomes the bar's `h2`; an
 * element is placed as given. Back's handler is its `onclick`, so a screen
 * that rebinds it per redraw assigns `onclick` again. Build it once per shell
 * and keep the node: its identity protects a tap in progress. */
export function topBar(opts: {
  back?: { label: string; marker: string; onClick: () => void };
  title: HTMLElement | string;
  trailing?: readonly Node[];
}): HTMLElement {
  const bar = el('div', { className: 'session-top' });
  bar.setAttribute('data-session-top', '');
  if (opts.back) {
    const back = el('button', { className: 'back-btn' }) as HTMLButtonElement;
    back.type = 'button';
    back.setAttribute(opts.back.marker, '');
    back.replaceChildren(backLabel(opts.back.label));
    back.onclick = opts.back.onClick;
    bar.appendChild(back);
  }
  bar.appendChild(typeof opts.title === 'string' ? el('h2', {}, opts.title) : opts.title);
  bar.append(...(opts.trailing ?? []));
  return bar;
}

export function pinInputEl(): HTMLInputElement {
  const input = el('input') as HTMLInputElement;
  input.type = 'password';
  input.autocomplete = 'off';
  input.setAttribute('inputmode', 'numeric');
  input.setAttribute('pattern', '[0-9]*');
  return input;
}

/** A sheet's backdrop. A click bubbling from inside the sheet must not dismiss it. */
export function sheetWrap(marker: string, onDismiss: () => void): HTMLElement {
  const wrap = el('div', { className: 'sheetwrap' });
  wrap.setAttribute(marker, '');
  wrap.addEventListener('click', (ev) => { if (ev.target === wrap) onDismiss(); });
  return wrap;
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
  'handing-off': 'Handed off',
  reconfiguring: 'Starting',
  'handed-off': 'Handed off',
  stopped: 'Stopped',
  completed: 'Finished',
  failed: 'Failed',
  cancelled: 'Stopped',
  detached: 'Stopped',
  unreachable: 'Lost contact',
  // A native sub-agent still runs while its cancellation is pending, and is
  // starting until the harness reports it running. An unknown state has no
  // word: the status dot carries it.
  cancelling: 'Running',
  discovered: 'Starting',
  // Stopping is a transient overlay, not a lifecycle state. The server derives
  // it while executing the kill. See `ModelRow.stopping`.
  stopping: 'Stopping…',
};

export const LINK_WORDS: Readonly<Record<string, string>> = {
  connecting: 'Reconnecting…',
  reconnecting: 'Reconnecting…',
  unpaired: 'Offline',
};

export function linkWord(connState: string): string {
  return LINK_WORDS[connState] ?? connState;
}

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

export const MIN_TARGET_PX = 44;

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
    // A control taken off the screen on purpose with `hidden` (the approve
    // slider once the PIN box replaces it, Check again while a check runs)
    // is absent, not collapsed. A control collapsed by a style rule alone
    // still fails below.
    if ((c as HTMLElement).hidden) continue;
    // Zero height means no touch target. Enforce this only with real layout,
    // because jsdom reports zero for every control.
    if (r.height === 0) {
      if (measured) bad.push(`${name}: no height at all, so nothing is there to tap`);
      continue;
    }
    if (r.height < MIN_TARGET_PX) bad.push(`${name}@${Math.round(r.height)}`);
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

/** The path icon helper uses the SVG namespace. The HTML `el` helper cannot create rendering SVG nodes. */
export function pathIcon(paths: readonly string[], className = 'i'): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

export type MessageTone = 'halt' | 'pending' | 'ok';

const TONE_PATHS: Record<MessageTone, readonly string[]> = {
  halt: ['M12 4.5l8.5 15h-17z', 'M12 10v4M12 16.6v.1'],
  ok: ['M5 12.5l4.5 4.5L19 7'],
  pending: ['M12 4.2a7.8 7.8 0 100 15.6 7.8 7.8 0 000-15.6z', 'M12 7.5V12l3 2'],
};

/** The one icon of a message: warning for red, check for green, clock for
 *  grey. Every message draws exactly one, at its start. */
export function toneIcon(tone: MessageTone): SVGElement {
  return pathIcon(TONE_PATHS[tone]);
}

/** Put the icon of the banner's own tone first unless it already has one:
 *  every red, green and grey message draws one icon, at its start. */
export function withToneIcon(banner: HTMLElement): HTMLElement {
  if (banner.querySelector(':scope > svg')) return banner;
  const tone: MessageTone = banner.classList.contains('is-halt') ? 'halt'
    : banner.classList.contains('is-ok') ? 'ok' : 'pending';
  banner.prepend(toneIcon(tone));
  return banner;
}

/** A message: `statusbanner`, the tone's icon, the words. Red ones get the
 *  dismissal x from the caller through `dismissible`. */
export function message(tone: MessageTone, content: string | Node, attr?: string): HTMLElement {
  const line = el('div', { className: `statusbanner is-${tone}` });
  if (attr) line.setAttribute(attr, '');
  line.setAttribute('role', 'status');
  line.appendChild(toneIcon(tone));
  const main = el('div', { className: 's-main' });
  main.append(content);
  line.appendChild(main);
  return line;
}

/** The one folder shape: the session header, the browse listing and the file explorer. */
export const FOLDER_D = 'M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z';

/** The triangle of every disclosure. */
export function triIcon(): SVGElement {
  return pathIcon(['M9 5l7 7-7 7'], 'i tri');
}

export interface Unfolding {
  /** The message's identity. Open state is kept per key while the message stays. */
  readonly key: string;
  /** What the operator reads, to the right of the triangle. */
  readonly message: string | Node;
  /** The lead sentence for the resident. Absent only where the detail
   *  explains itself. */
  readonly lead?: string;
  /** The raw detail, verbatim. */
  readonly detail: string;
  /** The detail is the harness's or a record's own text, not the app's
   *  wording. It is drawn as its own node, marked `data-quoted`, so a check
   *  of the app's wording can tell it from the lead. The text reads the same. */
  readonly quoted?: boolean;
}

/** The text behind a disclosure is written for the resident the operator may
 *  paste it to: the lead sentence, a blank line, then the raw detail. */
export function explanationText(lead: string | undefined, detail: string): string {
  return lead === undefined ? detail : `${lead}\n\n${detail}`;
}

/** Someone else's words drawn inline: the harness's or a record's text. */
function quotedText(text: string): HTMLElement {
  const span = el('span', {}, text);
  span.setAttribute('data-quoted', '');
  return span;
}

/** Keys of the disclosures the operator has opened. Views are rebuilt on
 *  every render, so the open state cannot live on the element. A key is
 *  forgotten once no element carries it (`pruneUnfolded`), so the set is
 *  bounded by what is on screen and the same message appearing again later
 *  starts closed. */
const unfolded = new Set<string>();

/** The one disclosure: a triangle left of the message, no word beside it,
 *  and the explanation inside the same element, on the message's own
 *  background. */
export function unfold(u: Unfolding): HTMLDetailsElement {
  const d = document.createElement('details');
  d.className = 'unfold';
  d.setAttribute('data-unfold', u.key);
  const summary = document.createElement('summary');
  const row = el('span', { className: 'unfold-row' });
  row.appendChild(triIcon());
  const msg = el('span', { className: 'unfold-msg' });
  if (typeof u.message === 'string') msg.textContent = u.message;
  else msg.appendChild(u.message);
  row.appendChild(msg);
  summary.appendChild(row);
  d.appendChild(summary);
  const text = el('div', { className: 'unfold-text' });
  if (u.quoted) {
    // One text node for the lead and its blank line, one quoted node for the
    // detail: together the same characters as `explanationText`.
    if (u.lead !== undefined) text.appendChild(document.createTextNode(explanationText(u.lead, '')));
    text.appendChild(quotedText(u.detail));
  } else {
    text.textContent = explanationText(u.lead, u.detail);
  }
  text.setAttribute('data-unfold-text', '');
  d.appendChild(text);
  d.open = unfolded.has(u.key);
  // Read the element's state rather than flipping, so a repeated or
  // synthetic event cannot invert it.
  d.addEventListener('toggle', () => {
    if (d.open) unfolded.add(u.key);
    else unfolded.delete(u.key);
  });
  return d;
}

/** Forget the open state of every disclosure and every ? with nothing under
 *  `root` that carries its key. Run after a completed render, when every
 *  message and every ? still shown has been drawn. */
export function pruneUnfolded(root: ParentNode): void {
  forgetAbsent(root, unfolded, 'data-unfold');
  forgetAbsent(root, helpOpen, 'data-help');
}

function forgetAbsent(root: ParentNode, open: Set<string>, attr: string): void {
  if (open.size === 0) return;
  const shown = new Set<string>();
  for (const n of Array.from(root.querySelectorAll(`[${attr}]`))) {
    shown.add(n.getAttribute(attr) ?? '');
  }
  for (const key of Array.from(open)) if (!shown.has(key)) open.delete(key);
}

/** The ? buttons the operator has opened, by the thing each explains. Sheets
 *  are rebuilt on every render, so, as for `unfolded`, the open state cannot
 *  live on the element. */
const helpOpen = new Set<string>();

export interface Help {
  /** The ring. The caller puts it at the top right corner of the rounded
   *  rectangle it explains. */
  readonly button: HTMLButtonElement;
  /** The explanation, hidden until the ring is tapped. The caller puts it
   *  under the row that holds the ring. */
  readonly text: HTMLElement;
  /** Open or close it from outside, as when the screen it explains changes. */
  set(open: boolean): void;
}

/** The one ?: a 22px ring inside a 44px target, spoken as "About <thing>",
 *  and one style for the text behind it. `about` is the visible name of the
 *  thing it explains, and the key its open state is kept by. */
export function helpButton(o: { about: string; text: string }): Help {
  const button = el('button', { className: 'help-btn' }, '?') as HTMLButtonElement;
  button.type = 'button';
  button.setAttribute('data-help', o.about);
  button.setAttribute('aria-label', `About ${o.about}`);
  const text = el('div', { className: 'help-text' }, o.text);
  text.setAttribute('data-help-text', o.about);
  text.id = `help-${o.about.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`;
  button.setAttribute('aria-controls', text.id);
  const set = (open: boolean): void => {
    if (open) helpOpen.add(o.about);
    else helpOpen.delete(o.about);
    button.setAttribute('aria-expanded', String(open));
    text.hidden = !open;
  };
  set(helpOpen.has(o.about));
  // Read the button's state rather than the set's, which another ? with the
  // same name on a screen being replaced could have changed.
  button.addEventListener('click', () => set(button.getAttribute('aria-expanded') !== 'true'));
  return { button, text, set };
}

/** Put a ? that is shown only sometimes in a slot of its own, and return the
 *  slot: hide the slot, never the ring, so a hidden ring reads as a closed
 *  place (as a closed panel does to `assertTargets`) rather than as a control
 *  with no height. Call after the ring is placed. */
export function helpSlot(help: Help): HTMLElement {
  const slot = el('span', { className: 'help-slot' });
  help.button.replaceWith(slot);
  slot.appendChild(help.button);
  return slot;
}

export function helpRow(main: HTMLElement, help: Help): HTMLElement {
  const row = el('div', { className: 'help-row' });
  main.classList.add('help-row-main');
  row.append(main, help.button);
  return row;
}

/** The session-root mark drawn before a path. It sits outside the input so it
 *  is never sent as path text, and it is absent for an absolute path, which is
 *  not spelled relative to `~`. */
export function pathGlyph(path: string): string {
  return path.startsWith('/') ? '' : path === '' ? '~' : '~/';
}

/** The one path box: the session-root glyph and a single-line input, with
 *  text corrections off because paths are case-sensitive. The caller marks
 *  the input with `marker` and wires its own keys. A read-only box shows a
 *  path that is not a way to navigate: `readonly` keeps the value and raises
 *  no keyboard. */
export function pathField(opts: { value: string; readOnly?: boolean; marker: string }): HTMLElement {
  const field = el('div', { className: 'field pathfield' });
  const glyph = el('span', { className: 'pathglyph' }, pathGlyph(opts.value));
  glyph.setAttribute('aria-hidden', 'true');
  const input = el('input') as HTMLInputElement;
  input.setAttribute(opts.marker, '');
  input.setAttribute('aria-label', 'Path');
  input.setAttribute('autocapitalize', 'off');
  input.setAttribute('autocorrect', 'off');
  input.setAttribute('autocomplete', 'off');
  input.setAttribute('spellcheck', 'false');
  input.value = opts.value;
  input.readOnly = opts.readOnly === true;
  field.append(glyph, input);
  return field;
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

/** What the harness or the computer said in the conversation: one white
 *  rounded bubble reading "<title>: <preview>", with the time at the right
 *  where the record has one. Only a bubble with `detail` is a disclosure: the
 *  ▸ sits left of the title, the detail opens on the bubble's own background,
 *  and the open state is kept by `key` across rebuilds, as `unfold` keeps it. */
export function recordBubble(o: {
  key: string; title: string; preview?: string;
  /** The preview is the harness's or the record's own text (`data-quoted`). */
  previewQuoted?: boolean;
  /** The app's sentence before the detail, kept apart so the detail can be
   *  quoted on its own. */
  lead?: string;
  detail?: string;
  /** The detail is the harness's or the record's own text (`data-quoted`). */
  quoted?: boolean;
  time?: string;
}): HTMLElement {
  const words = document.createDocumentFragment();
  const title = el('span', { className: 'record-title' }, o.title);
  title.setAttribute('data-record-title', '');
  words.appendChild(title);
  if (o.preview !== undefined && o.preview !== '') {
    words.appendChild(document.createTextNode(': '));
    const preview = el('span', { className: 'record-preview' }, o.preview);
    preview.setAttribute('data-record-preview', '');
    if (o.previewQuoted) preview.setAttribute('data-quoted', '');
    words.appendChild(preview);
  }
  if (o.time !== undefined) {
    const time = el('span', { className: 'record-time' }, o.time);
    time.setAttribute('data-record-time', '');
    words.appendChild(time);
  }
  let root: HTMLElement;
  if (o.detail !== undefined) {
    root = unfold({
      key: o.key, message: words, detail: o.detail,
      ...(o.lead !== undefined ? { lead: o.lead } : {}), ...(o.quoted ? { quoted: true } : {}),
    });
  } else {
    // The same row as the disclosure's, without the ▸ and without a target.
    root = el('div');
    const row = el('div', { className: 'record-row' });
    row.appendChild(words);
    root.appendChild(row);
  }
  root.classList.add('record-bubble');
  root.setAttribute('data-record', o.key);
  return root;
}
