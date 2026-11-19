/**
 * Settings: the two administrative things that used to sit between the app bar
 * and New session, on a screen of their own.
 *
 * What was there was a twelve-character hash with no label and a button whose
 * text was sometimes an instruction ("Enrol a deploy key") and sometimes a
 * status ("Deploy key enrolled") — one control saying two different kinds of
 * thing depending on state, which is why it read as unclear what it was for.
 * Neither is something anybody acts on while looking at a list of sessions.
 *
 * **A screen and not a sheet**, for two reasons that are not aesthetic. The
 * enrolment panel has two PIN fields and a fingerprint to compare character by
 * character, and a sheet floating over a list that redraws every few seconds is
 * exactly where "a redraw destroyed what I was typing" lives. And a screen
 * gives the panel a full width instead of hanging it off the right-hand corner
 * of a masthead.
 *
 * **The enrolment control's redraw protection moves with it, and that is the
 * load-bearing part of this file.** That control is built once and patched
 * thereafter; anything that rebuilds it wholesale destroys what the operator is
 * typing, dismisses the iOS keyboard, and passes every unit test while doing
 * it. Its guardian used to be `renderModelList`'s keep-set. Here it is
 * `previous`: the shell is carried across a redraw by identity, exactly as the
 * list used to carry it, and only the slots that go stale are refreshed.
 *
 * The deploy *card* deliberately does not move here. It is the one tap in the
 * whole app that installs software as root and it does not go behind a gear;
 * the deploy *key* is a different kind of thing that happens to sit next to it.
 */
import { dismissible, el } from './parts.js';
import { renderDeployEnrollControl, keyStageOf, type DeployEnrollView } from './deploy-enroll.js';
import { slideToConfirm } from './slider.js';
import { ringGlyph } from './gauge.js';
import type { Handlers } from './types.js';
import { DEVICE_NAME_MAX, type DeviceRow, type HarnessLimits } from '../wire.js';
import type { DisplayPrefs } from '../store.js';
import type { LimitsView } from '../model/limits.js';

/** Every device enrolled on this server, and what a slide is currently doing.
 *
 *  The rows are the server's own answer and are drawn as they arrived. Nothing
 *  here recomputes which one is the phone in the operator's hand, whether a
 *  row can be revoked from here, or what to type at the desk when it cannot —
 *  each of those is a statement about that server, decided from the Noise
 *  session and the registry, and this side has nothing to check them against.
 *
 *  `pending` is the device a signed revoke is outstanding for; `lastError` is
 *  the sentence the last refusal or silence left behind. */
export interface DevicesView {
  readonly rows: readonly DeviceRow[];
  readonly pending: string | null;
  readonly lastError: string | null;
  /** What identifies the answer `lastError` is about — the revoke's nonce —
   *  so a line put away stays away until another revoke answers. */
  readonly lastErrorKey?: string | null;
  /** The sentence the server's refusal of this device's last rename is drawn
   *  as, and how many refusals there have been: a new count opens the name
   *  field again with the sentence under it. */
  readonly renameError?: string | null;
  readonly renameRefusals?: number;
}

/** This screen's own handler, optional on the footing `onOpenFiles` is: a
 *  build that has not wired it draws no revoke control at all, rather than one
 *  that is present, slidable and inert. */
export interface SettingsHandlers extends Handlers {
  onRevoke?(deviceId: string): void;
  /** Names the device in hand. Called with the trimmed name, only once it is
   *  neither blank nor longer than `DEVICE_NAME_MAX` characters. Answers
   *  `false` when there was no link to carry it: the field then stays open
   *  with what was typed, and nothing claims the name changed. */
  onRenameDevice?(name: string): boolean | void;
  /** Asks for a display preference to change. A tap only asks: the switch is
   *  put back and drawn from `SettingsView.display` on the next render. */
  onSetDisplayPref?(key: keyof DisplayPrefs, on: boolean): void;
  /** Asks both harnesses again how much of their limits is used — the
   *  "Check again" button. */
  onCheckLimits?(): void;
}

/** One harness's reading, as the server sent it. */
export type HarnessLimitsView = HarnessLimits;

/** What the Weekly limits group draws (`model/limits.ts` owns it). Absent
 *  until a check has been asked for, and the group is then hidden rather than
 *  claiming anything. */
export type { LimitsView };

export interface SettingsView {
  /** How this phone draws a conversation. Kept on the phone; nothing about it
   *  is sent to the server. */
  readonly display: DisplayPrefs;
  /** The finished version and build label for the bundle this phone is running.
   *  The app formats it from the identity the executing bundle carries. */
  readonly buildId?: string;
  /** Where this app is talking to. Read off the page's own origin, so it cannot
   *  disagree with where the frames are going. */
  readonly server: string;
  readonly deployEnroll?: DeployEnrollView;
  /** Absent until a listing has been asked for and has arrived. Absent and
   *  empty are deliberately different: the first has nothing to say yet, the
   *  second would be claiming no phone is enrolled — which is never true of a
   *  server a phone is reading this screen on. */
  readonly devices?: DevicesView;
  /** The Weekly limits group. */
  readonly limits?: LimitsView;
  /** The clock "Checked 3 min ago" is measured against. Defaults to now. */
  readonly now?: number;
}

function group(label: string): HTMLElement {
  const g = el('div', { className: 'setgrp' });
  g.setAttribute('data-settings-group', label.toLowerCase().replace(/\s+/g, '-'));
  const head = el('div', { className: 'eyebrow' }, label);
  head.style.marginBottom = '8px';
  g.appendChild(head);
  return g;
}

const DISPLAY_SWITCHES: readonly { key: keyof DisplayPrefs; label: string; help: string }[] = [
  { key: 'formatMessages', label: 'Format messages',
    help: "Shows tables, lists and headings in the model's messages." },
  { key: 'thinkingAnimation', label: 'Thinking animation',
    help: 'Turning gears above the message box while the model thinks.' },
];

/** One switch with its "?". Built once; the caller patches it. */
function buildSwitchRow(spec: { key: keyof DisplayPrefs; label: string; help: string }): HTMLElement {
  const row = el('div', { className: 'setting-switch' });
  row.setAttribute('data-setting-row', spec.key);
  const words = el('div', { className: 'setting-words' });
  const head = el('div', { className: 'setting-head' });
  head.appendChild(el('span', { className: 'setting-word' }, spec.label));
  const q = el('button', { className: 'setting-help' }, '?');
  q.setAttribute('type', 'button');
  q.setAttribute('data-display-help', spec.key);
  q.setAttribute('aria-label', `About ${spec.label}`);
  q.setAttribute('aria-expanded', 'false');
  head.appendChild(q);
  const line = el('div', { className: 'setting-sub' }, spec.help);
  line.setAttribute('data-display-help-line', spec.key);
  line.hidden = true;
  q.addEventListener('click', () => {
    const open = q.getAttribute('aria-expanded') !== 'true';
    q.setAttribute('aria-expanded', String(open));
    line.hidden = !open;
  });
  words.append(head, line);
  const label = el('label', {});
  const input = el('input') as HTMLInputElement;
  input.type = 'checkbox';
  input.setAttribute('role', 'switch');
  input.setAttribute('data-display-pref', spec.key);
  input.setAttribute('aria-label', spec.label);
  const track = el('span', { className: 'scripts-track' });
  track.setAttribute('aria-hidden', 'true');
  track.appendChild(el('span', { className: 'scripts-knob' }));
  label.append(input, track);
  row.append(words, label);
  return row;
}

function kv(key: string, value: string, mono = false): HTMLElement {
  const row = el('div', { className: 'kv' });
  row.style.cssText = 'display:flex;gap:12px;align-items:baseline;margin-bottom:3px;';
  const k = el('div', {}, key);
  k.style.cssText = 'flex:none;width:66px;font-size:13px;color:var(--muted);';
  const v = el('div', {}, value);
  // A long value wraps rather than running off the side of the phone.
  v.style.cssText = `flex:1;min-width:0;font-size:14.5px;overflow-wrap:anywhere;${
    mono ? 'font-family:var(--mono);font-size:13px;' : ''}`;
  row.append(k, v);
  return row;
}

const MONTHS_LONG = [
  'January', 'February', 'March', 'April', 'May', 'June',
  'July', 'August', 'September', 'October', 'November', 'December',
] as const;

/** The quieter second line: when the device was enrolled, and its
 *  fingerprint. The date is the UTC calendar day, so two phones looking at one
 *  server read the same words, and spelled by hand rather than through `Intl`
 *  for the same reason. */
export function enrolledLine(row: Pick<DeviceRow, 'enrolled_at' | 'fingerprint'>): string {
  const d = new Date(row.enrolled_at);
  const when = Number.isNaN(d.getTime()) ? 'Enrolled'
    : `Enrolled ${d.getUTCDate()} ${MONTHS_LONG[d.getUTCMonth()]} ${d.getUTCFullYear()}`;
  return `${when} · ${row.fingerprint}`;
}

/** When another device last opened a connection, against this phone's own
 *  calendar: "today" and "yesterday" are days on the clock in the operator's
 *  hand. Zero is a record older than the field, which is said as unknown
 *  rather than as a date in 1970. */
export function lastConnected(lastSeenAt: number, now: number): string {
  if (!(lastSeenAt > 0)) return 'Last connection unknown';
  const seen = new Date(lastSeenAt);
  const n = new Date(now);
  const today = new Date(n.getFullYear(), n.getMonth(), n.getDate()).getTime();
  const yesterday = new Date(n.getFullYear(), n.getMonth(), n.getDate() - 1).getTime();
  if (lastSeenAt >= today) return 'Last connected today';
  if (lastSeenAt >= yesterday) return 'Last connected yesterday';
  return `Last connected ${seen.getDate()} ${MONTHS_LONG[seen.getMonth()]}`;
}

/** Why a name cannot be sent, or `null` when it can. Characters are counted
 *  as the server counts them, by code point. */
export function renameProblem(trimmed: string): string | null {
  if (trimmed === '') return 'Enter a name.';
  if ([...trimmed].length > DEVICE_NAME_MAX) return 'Use at most 32 characters.';
  return null;
}

/** What a row carries under its lines. Held as a word so a redraw can tell
 *  "the same thing as last time" from "this row has changed what it is", and
 *  rebuild only in the second case: rebuilding a slider is taking it out from
 *  under a finger that may be halfway along it, and rebuilding the rename
 *  field is taking away what is being typed. */
function tailKind(row: DeviceRow): 'this-one' | 'revoke' | 'none' {
  if (row.this_one) return 'this-one';
  return row.revocable ? 'revoke' : 'none';
}

/** One device's row. Built once per device and patched thereafter — the rule
 *  this whole screen is built on, and the reason the slider and the rename
 *  field survive the redraw every activity map triggers. */
function buildDeviceRow(row: DeviceRow, h: SettingsHandlers): HTMLElement {
  const node = el('div', { className: 'devrow' });
  node.setAttribute('data-device', row.device_id);
  node.style.cssText = 'padding:10px 0;border-top:1px solid var(--line);';
  const name = el('div', { className: 'name' });
  name.style.cssText = 'font-size:15px;font-weight:600;overflow-wrap:anywhere;';
  const last = el('div', { className: 'last-connected' });
  last.setAttribute('data-last-connected', '');
  last.style.cssText = 'font-size:12px;color:var(--muted);';
  const enrolled = el('div', { className: 'enrolled' });
  enrolled.setAttribute('data-enrolled', '');
  // The fingerprint is read character by character, so the line may wrap
  // rather than elide.
  enrolled.style.cssText = 'font-size:12px;color:var(--muted);overflow-wrap:anywhere;';
  const tail = el('div', {});
  tail.setAttribute('data-device-tail', '');
  tail.style.marginTop = '8px';
  node.append(name, last, enrolled, tail);
  fillTail(tail, row, h);
  return node;
}

/** The device in hand: "This device", Rename, and the name field Rename
 *  opens. Rename is drawn as the landing's Edit button is, by the operator's
 *  ruling, and reads Cancel while the field is open. */
function buildRename(row: DeviceRow, h: SettingsHandlers): HTMLElement {
  const wrap = el('div', { className: 'rename' });
  wrap.style.cssText = 'display:flex;flex-direction:column;gap:8px;';
  const top = el('div', {});
  top.style.cssText = 'display:flex;align-items:center;justify-content:space-between;gap:8px;';
  const mark = el('div', { className: 'thisone' }, 'This device');
  mark.setAttribute('data-this-one', '');
  mark.style.cssText = 'font-size:13px;color:var(--muted);';
  const toggle = el('button', { className: 'home-edit-button' }, 'Rename') as HTMLButtonElement;
  toggle.type = 'button';
  toggle.setAttribute('data-rename', '');
  toggle.style.cssText = 'flex:none;min-width:44px;height:44px;padding:0 6px;';
  top.append(mark, toggle);

  const editor = el('div', { className: 'rename-editor' });
  editor.setAttribute('data-rename-editor', '');
  // Laid out by `.rename-editor` in app.css, never inline: an inline
  // `display` outranks `[hidden]`, and the field then sat open under every
  // device-in-hand row before Rename was tapped.
  editor.hidden = true;
  const field = el('div', { className: 'field' });
  const input = el('input') as HTMLInputElement;
  input.type = 'text';
  input.autocomplete = 'off';
  input.setAttribute('aria-label', 'Name');
  input.setAttribute('data-rename-input', '');
  field.appendChild(input);
  const problem = el('div', {});
  problem.setAttribute('data-rename-error', '');
  problem.setAttribute('role', 'status');
  problem.style.cssText = 'font-size:12.5px;color:var(--halt);';
  problem.hidden = true;
  const row2 = el('div', {});
  row2.style.cssText = 'display:flex;justify-content:flex-end;';
  const save = el('button', { className: 'btn btn--sm btn--accent' }, 'Save') as HTMLButtonElement;
  save.type = 'button';
  save.setAttribute('data-rename-save', '');
  row2.appendChild(save);
  editor.append(field, problem, row2);
  wrap.append(top, editor);

  const say = (text: string | null): void => {
    problem.hidden = text === null;
    problem.textContent = text ?? '';
  };
  const open = (on: boolean): void => {
    editor.hidden = !on;
    toggle.textContent = on ? 'Cancel' : 'Rename';
    toggle.setAttribute('aria-expanded', String(on));
    if (!on) say(null);
  };
  toggle.addEventListener('click', () => {
    if (editor.hidden) {
      // Starts from the name as the server last listed it.
      input.value = (wrap.closest('[data-device]')?.querySelector('.name')?.textContent) ?? row.name;
      open(true);
    } else {
      open(false);
    }
  });
  input.addEventListener('input', () => say(null));
  save.addEventListener('click', () => {
    const name = input.value.trim();
    const why = renameProblem(name);
    if (why !== null) { say(why); return; }
    // Nothing sent, nothing claimed: the field stays open with the typed
    // name, so Save works once the link is back.
    if (h.onRenameDevice?.(name) === false) return;
    open(false);
  });
  return wrap;
}

/** Puts what a row carries into its tail.
 *
 *  **The phone in the operator's hand gets no slider at all**: absent, not
 *  disabled, since sliding it would take this device's own access away. It
 *  gets Rename instead, and it is the only row that does: the server names
 *  the device from the session, never from the frame.
 *
 *  A row the server will not revoke from here draws nothing, by the
 *  operator's ruling: every device paired from now on has a tunnel address,
 *  so the desk note the server still sends is not drawn. */
function fillTail(tail: HTMLElement, row: DeviceRow, h: SettingsHandlers): void {
  tail.setAttribute('data-tail-kind', tailKind(row));
  switch (tailKind(row)) {
    case 'this-one':
      tail.replaceChildren(buildRename(row, h));
      return;
    case 'none':
      tail.replaceChildren();
      return;
    default: {
      // Slid rather than tapped, and in the halt tone, for the reason Stop is:
      // it ends another device's access mid-use and cannot be taken back from
      // here. A build with no `onRevoke` wired draws no slider rather than one
      // that does nothing.
      if (!h.onRevoke) { tail.replaceChildren(); return; }
      const revoke = h.onRevoke;
      const slider = slideToConfirm({
        label: 'Slide to remove this device',
        className: 'slider--halt',
        onConfirm: () => revoke(row.device_id),
      });
      slider.setAttribute('data-revoke', row.device_id);
      tail.replaceChildren(slider);
    }
  }
}

/** Pushes a listing's facts onto a row, whether it was just built or is being
 *  carried forward. */
function applyDeviceRow(
  node: HTMLElement, row: DeviceRow, v: DevicesView, now: number, h: SettingsHandlers,
): void {
  (node.querySelector('.name') as HTMLElement).textContent = row.name;
  // The device in hand says so in its tail instead.
  const last = node.querySelector('[data-last-connected]') as HTMLElement;
  last.hidden = row.this_one;
  last.textContent = row.this_one ? '' : lastConnected(row.last_seen_at, now);
  (node.querySelector('[data-enrolled]') as HTMLElement).textContent = enrolledLine(row);
  const tail = node.querySelector('[data-device-tail]') as HTMLElement;
  // Rebuilt only when the row has changed what it *is* — a record that has
  // just acquired a tunnel address, say.
  if (tail.getAttribute('data-tail-kind') !== tailKind(row)) fillTail(tail, row, h);

  if (row.this_one) applyRenameRefusal(tail, v);

  const waiting = v.pending === row.device_id;
  node.setAttribute('data-revoking', String(waiting));
  const slider = tail.querySelector('[data-revoke]') as HTMLElement | null;
  if (slider) {
    // `disabled` does not exist on the element a slide is built from, so
    // unavailability is carried on the attribute the slider itself reads at
    // both the gesture and the keyboard, and on the class that makes it look
    // unavailable.
    slider.setAttribute('aria-disabled', String(waiting));
    slider.classList.toggle('is-disabled', waiting);
  }
}

/** A refusal the server sent for this device's rename opens the field again
 *  with its sentence, once per refusal: a redraw with the same count changes
 *  nothing, so a field the operator has since closed stays closed. */
function applyRenameRefusal(tail: HTMLElement, v: DevicesView): void {
  const count = String(v.renameRefusals ?? 0);
  if (tail.getAttribute('data-rename-refusals') === count) return;
  const first = !tail.hasAttribute('data-rename-refusals');
  tail.setAttribute('data-rename-refusals', count);
  if (first || !v.renameError) return;
  const editor = tail.querySelector('[data-rename-editor]') as HTMLElement | null;
  const toggle = tail.querySelector('[data-rename]') as HTMLButtonElement | null;
  const problem = tail.querySelector('[data-rename-error]') as HTMLElement | null;
  if (!editor || !toggle || !problem) return;
  editor.hidden = false;
  toggle.textContent = 'Cancel';
  toggle.setAttribute('aria-expanded', 'true');
  problem.hidden = false;
  problem.textContent = v.renameError;
}

/** Reconciles the listing into the slot, by device id.
 *
 *  Rows are created, patched and removed; the slot itself is never replaced.
 *  A row that has left the listing is the one node removal this screen makes,
 *  and it is of a row rather than of the slot — which is what keeps every
 *  other row, and any gesture in flight on one, exactly where it was. */
function applyDevices(slot: HTMLElement, v: DevicesView, now: number, h: SettingsHandlers): void {
  const existing = new Map<string, HTMLElement>();
  for (const child of Array.from(slot.children)) {
    const id = child.getAttribute('data-device');
    if (id !== null) existing.set(id, child as HTMLElement);
  }
  const wanted = new Set<string>();
  v.rows.forEach((row, i) => {
    wanted.add(row.device_id);
    const node = existing.get(row.device_id) ?? buildDeviceRow(row, h);
    applyDeviceRow(node, row, v, now, h);
    // Moved only when it is not already where it belongs: re-appending a node
    // that is in the right place still detaches it, and every engine blurs a
    // focused descendant the instant its node leaves the document.
    if (slot.children[i] !== node) slot.insertBefore(node, slot.children[i] ?? null);
  });
  for (const [id, node] of existing) if (!wanted.has(id)) node.remove();
}

/** The two harnesses, in the order their rows are drawn. `key` is the wire's
 *  word for each, and the row's `data-limit`. */
const LIMIT_ROWS: readonly { key: 'claude-code' | 'codex'; name: string; pick: 'claude' | 'codex' }[] = [
  { key: 'claude-code', name: 'Claude Code', pick: 'claude' },
  { key: 'codex', name: 'Codex', pick: 'codex' },
];

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const;
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const;

/** "Wed 21 Oct, 18:59", in the phone's own zone.
 *
 *  Spelled out by hand rather than through `Intl`: the words are the design's
 *  and must be the same on every phone, while a locale's short month or its
 *  clock can differ between two engines reading the same instant. */
function resetsAt(ms: number): string {
  const d = new Date(ms);
  const two = (n: number) => String(n).padStart(2, '0');
  return `Resets ${DAYS[d.getDay()]} ${d.getDate()} ${MONTHS[d.getMonth()]}, ${two(d.getHours())}:${two(d.getMinutes())}`;
}

/** "just now" / "3 min ago" / "2 h ago". A stamp from the server's clock that
 *  reads as later than the phone's is "just now", not a negative interval. */
function checkedAgo(at: number, now: number): string {
  const ms = now - at;
  if (ms < 60_000) return 'just now';
  if (ms < 3_600_000) return `${Math.floor(ms / 60_000)} min ago`;
  return `${Math.floor(ms / 3_600_000)} h ago`;
}

/** One harness's row: the ring, the name, and the lines under it. Built once
 *  and patched by `applyLimitRow`.
 *
 *  **Its height is reserved for an answer** (`.limit-row`'s `min-height`, the
 *  name and two lines). The group is drawn the moment Settings opens and the
 *  answer lands a second or so later; a row that grew then would move the
 *  deploy-key panel below it down the screen under a finger reaching for it,
 *  or under a PIN being typed into it — the rule this screen is built on. */
function buildLimitRow(spec: { key: string; name: string }): HTMLElement {
  const row = el('div', { className: 'limit-row' });
  row.setAttribute('data-limit', spec.key);
  // The ring is a picture of a number, labelled with what it is a number of;
  // it is not a control, so it is not a button.
  const ring = el('span', { className: 'limit-ring' });
  ring.setAttribute('role', 'img');
  row.appendChild(ring);
  const words = el('div', { className: 'setting-words' });
  words.appendChild(el('div', { className: 'setting-word' }, spec.name));
  for (const attr of ['data-limit-resets', 'data-limit-five-hour', 'data-limit-error']) {
    const line = el('div', { className: 'setting-sub' });
    line.setAttribute(attr, '');
    line.hidden = true;
    words.appendChild(line);
  }
  row.appendChild(words);
  return row;
}

/** Writes `text` into a line and shows it, or hides it when there is none. */
function setLine(line: HTMLElement, text: string | null): void {
  line.hidden = text === null;
  if ((line.textContent ?? '') !== (text ?? '')) line.textContent = text ?? '';
}

function applyLimitRow(row: HTMLElement, name: string, h: HarnessLimitsView | null): void {
  const pct = h?.weekly?.pct;
  const ring = row.querySelector('.limit-ring') as HTMLElement;
  const word = pct === undefined ? 'none' : String(pct);
  // Only the glyph is replaced, and only when its number changes; the row and
  // its lines are the same nodes for the life of the screen.
  if (ring.getAttribute('data-limit-pct') !== word || !ring.firstChild) {
    ring.setAttribute('data-limit-pct', word);
    ring.replaceChildren(ringGlyph(pct));
  }
  ring.setAttribute('aria-label', pct === undefined
    ? `${name}: not reported`
    : `${name}: ${pct}% of this week's limit used`);
  setLine(row.querySelector('[data-limit-resets]') as HTMLElement,
    h?.weekly ? resetsAt(h.weekly.resets_at_ms) : null);
  setLine(row.querySelector('[data-limit-five-hour]') as HTMLElement,
    h?.five_hour ? `5-hour window: ${h.five_hour.pct}%` : null);
  // The server's own sentence, drawn as it came: it says what went wrong in
  // words this side could not improve on without guessing.
  setLine(row.querySelector('[data-limit-error]') as HTMLElement, h?.error ?? null);
}

/** Builds the screen's static shell — everything `applySettings` will patch,
 *  and the enrolment control, exactly once. */
function buildShell(h: SettingsHandlers): HTMLElement {
  const shell = el('div', { className: 'settings-screen' });
  shell.setAttribute('data-settings', '');

  const top = el('div', { className: 'session-top' });
  const back = el('button', { className: 'back-btn' }, '‹ Workspaces');
  back.setAttribute('data-settings-back', '');
  back.addEventListener('click', () => h.onCloseSettings?.());
  top.appendChild(back);
  const title = el('h2', {}, 'Settings');
  title.style.fontWeight = '600';
  top.appendChild(title);
  shell.appendChild(top);

  const conversation = group('Conversation');
  for (const spec of DISPLAY_SWITCHES) conversation.appendChild(buildSwitchRow(spec));
  shell.appendChild(conversation);

  // Directly under Conversation, as the operator saw it in the design.
  const limits = group('Weekly limits');
  limits.hidden = true;
  for (const spec of LIMIT_ROWS) limits.appendChild(buildLimitRow(spec));
  // The server's refusal of a check, in the sentence the landing uses for it.
  const refused = el('div', { className: 'setting-sub limits-refused' });
  refused.setAttribute('data-limits-refused', '');
  refused.hidden = true;
  limits.appendChild(refused);
  // How old the numbers are and the way to ask again, one 44px button: the
  // operator chose a "Check again" button over pull-down to refresh. Silence
  // is said on the same line, grey rather than red — nothing failed that the
  // operator did, and asking again is the whole remedy — so it adds no line
  // above the deploy-key panel (see `buildLimitRow`'s reserved height).
  const check = el('button', { className: 'limits-check' }) as HTMLButtonElement;
  check.setAttribute('type', 'button');
  check.setAttribute('data-limits-check', '');
  check.addEventListener('click', () => h.onCheckLimits?.());
  limits.appendChild(check);
  shell.appendChild(limits);

  const app = group('This app');
  app.setAttribute('data-settings-app', '');
  shell.appendChild(app);

  const key = group('Deploy key');
  // The status, said as a sentence — separately from the control that acts on
  // it. One control carrying both jobs is what made the old button read as a
  // label and behave as a button.
  const status = el('div', {});
  status.setAttribute('data-deploy-key-status', '');
  status.style.cssText = 'font-size:15px;margin-bottom:6px;';
  key.appendChild(status);
  const help = el('div', {},
    'A deploy key approves Tunel updates from this device.');
  help.style.cssText = 'font-size:13px;color:var(--muted);line-height:1.45;margin-bottom:14px;';
  key.appendChild(help);
  const slot = el('div', {});
  slot.setAttribute('data-deploy-enroll-slot', '');
  key.appendChild(slot);
  shell.appendChild(key);

  // Last on the screen, and the position is not arbitrary. The listing arrives
  // asynchronously — a frame or two after the screen opens, and again after
  // every revoke — so a group above the enrolment panel would move that panel
  // down the screen while the operator is typing a PIN into it. Growing
  // downwards from the bottom moves nothing that is being used.
  const devices = group('Devices');
  devices.setAttribute('data-settings-devices', '');
  const devHelp = el('div', {}, 'Devices paired with this server.');
  devHelp.style.cssText = 'font-size:13px;color:var(--muted);line-height:1.45;margin-bottom:10px;';
  devices.appendChild(devHelp);
  // What the last revoke came back as, when it was not "it worked". Its own
  // line above the rows rather than inside one: a refusal can name a device
  // whose row the same answer has already taken off the screen.
  //
  // A slot rather than the line itself: the × removes the line it is on, and
  // the slot has to stay for the next answer to land in.
  const devErr = el('div', {});
  devErr.setAttribute('data-devices-error-slot', '');
  devices.appendChild(devErr);
  const devEmpty = el('div', {}, 'Waiting for the list.');
  devEmpty.setAttribute('data-devices-empty', '');
  devEmpty.style.cssText = 'font-size:13px;color:var(--muted);';
  devices.appendChild(devEmpty);
  const devSlot = el('div', {});
  devSlot.setAttribute('data-devices-slot', '');
  devices.appendChild(devSlot);
  shell.appendChild(devices);

  return shell;
}

/** The Weekly limits group, patched in place. While a check is in flight both
 *  rings are dashed and empty — never the last numbers, which would read as
 *  the answer to the check just asked for. */
function applyLimits(shell: HTMLElement, v: SettingsView): void {
  const group = shell.querySelector('[data-settings-group="weekly-limits"]') as HTMLElement;
  const lv = v.limits;
  group.hidden = lv === undefined;
  if (!lv) return;
  for (const spec of LIMIT_ROWS) {
    const row = group.querySelector(`[data-limit="${spec.key}"]`) as HTMLElement;
    applyLimitRow(row, spec.name, lv.state === 'answered' ? lv[spec.pick] : null);
  }
  setLine(group.querySelector('[data-limits-refused]') as HTMLElement,
    lv.state === 'refused' ? lv.sentence : null);
  const check = group.querySelector('[data-limits-check]') as HTMLButtonElement;
  check.disabled = lv.state === 'checking';
  check.setAttribute('data-limits-state', lv.state);
  const parts: [string, string][] = lv.state === 'checking'
    ? [['limits-when', 'Checking…']]
    : lv.state === 'answered'
      ? [['limits-when', `Checked ${checkedAgo(lv.at, v.now ?? Date.now())}`], ['', ' · '], ['limits-again', 'Check again']]
      : lv.state === 'refused'
        ? [['limits-again', 'Check again']]
        : [['limits-when', 'No answer came back.'], ['', ' '], ['limits-again', 'Check again']];
  if (check.textContent !== parts.map(([, t]) => t).join('')) {
    // One line inside the button, not loose pieces: the button is a flex box
    // (so its text centres in the 44px), and a flex box drops the spaces
    // around a bare " · " between two items.
    const line = el('span', {});
    line.append(...parts.map(([cls, t]) => (cls ? el('span', { className: cls }, t) : document.createTextNode(t))));
    check.replaceChildren(line);
  }
}

/** Pushes the per-render facts onto whatever the shell built. The only thing a
 *  reused render touches. */
function applySettings(shell: HTMLElement, v: SettingsView, h: SettingsHandlers): void {
  // The switches are written from the view on every render and re-pointed by
  // assignment: a native checkbox moves the moment it is tapped, so a tap only
  // asks and the box goes back until the app redraws with the stored answer.
  // The rows are never rebuilt, so an open "?" stays open.
  for (const spec of DISPLAY_SWITCHES) {
    const input = shell.querySelector(`[data-display-pref="${spec.key}"]`) as HTMLInputElement;
    const held = v.display[spec.key];
    if (input.checked !== held) input.checked = held;
    input.onchange = () => {
      const asked = input.checked;
      input.checked = held;
      h.onSetDisplayPref?.(spec.key, asked);
    };
  }

  applyLimits(shell, v);

  const app = shell.querySelector('[data-settings-app]') as HTMLElement;
  // Rebuilt: nothing in this group is a control and nothing in it can be in the
  // middle of being typed into.
  const head = app.firstElementChild!;
  app.replaceChildren(head);
  if (v.buildId !== undefined && v.buildId !== '') {
    const row = kv('Build', v.buildId, true);
    row.setAttribute('data-build-id', '');
    app.appendChild(row);
  }
  app.appendChild(kv('Server', v.server, true));
  const why = el('div', {},
    'Version on this phone.');
  why.style.cssText = 'font-size:13px;color:var(--muted);line-height:1.45;margin-top:8px;';
  app.appendChild(why);

  const status = shell.querySelector('[data-deploy-key-status]') as HTMLElement;
  // K8 only once the key is set up (after Done), K7's line only with no key,
  // and nothing at all while a stored key is part way, at the fingerprint
  // step (K4) or not yet on the server (K5): neither sentence is true there.
  const stage = v.deployEnroll === undefined ? 'none' : keyStageOf(v.deployEnroll);
  const has = stage === 'set';
  status.hidden = stage === 'unsent' || stage === 'unconfirmed';
  status.textContent = status.hidden ? ''
    : has ? 'Deploy key set up on this device.' : 'No deploy key on this device.';
  status.setAttribute('data-has-deploy-key', String(has));

  const slot = shell.querySelector('[data-deploy-enroll-slot]') as HTMLElement;
  if (v.deployEnroll) {
    const existing = slot.querySelector('[data-deploy-enroll]') as HTMLElement | null;
    // Read off `renderDeployEnrollControl`'s own answer, by identity, rather
    // than assumed from `existing` being non-null. A second, independently
    // computed "did this reuse" can diverge from what that function actually
    // did, and the failure is silent: a stale node stays in the DOM, still
    // passing a value or focus assertion for the wrong reason, while the fresh
    // one it should have replaced is built and discarded unattached.
    const node = renderDeployEnrollControl(h, v.deployEnroll, existing);
    if (node !== existing) {
      if (existing) existing.replaceWith(node);
      else slot.appendChild(node);
    }
  }

  const devErr = shell.querySelector('[data-devices-error-slot]') as HTMLElement;
  const lastError = v.devices?.lastError ?? null;
  // Kept while it is the same answer: a live region rebuilt is a live region
  // re-announced, and this runs on every activity map.
  const errKey = lastError === null ? null : `revoke:${v.devices?.lastErrorKey ?? lastError}`;
  if (errKey === null) {
    devErr.replaceChildren();
    devErr.removeAttribute('data-error-key');
  } else if (devErr.getAttribute('data-error-key') !== errKey) {
    devErr.replaceChildren();
    devErr.setAttribute('data-error-key', errKey);
    // Red, so it carries the ×. A flex row so the × sits at the line's end.
    const line = el('div', {});
    line.setAttribute('data-devices-error', '');
    line.setAttribute('role', 'status');
    line.style.cssText = 'display:flex;align-items:flex-start;gap:10px;font-size:13px;color:var(--halt);line-height:1.45;margin-bottom:10px;';
    const words = el('div', {}, lastError ?? '');
    words.style.flex = '1';
    line.appendChild(words);
    if (dismissible(line, errKey)) devErr.appendChild(line);
  }
  const devEmpty = shell.querySelector('[data-devices-empty]') as HTMLElement;
  // Absent and empty say different things and are drawn differently: a listing
  // that has not arrived is waiting, and one that arrived with nothing in it is
  // a server with no phones enrolled — which the phone reading this cannot be
  // on, so it is only ever the first.
  devEmpty.hidden = (v.devices?.rows.length ?? 0) > 0;
  if (v.devices) applyDevices(shell.querySelector('[data-devices-slot]') as HTMLElement, v.devices, v.now ?? Date.now(), h);
}

/**
 * Draws the settings screen into `root`.
 *
 * `root.replaceChildren()` is never called on a shell that is being carried
 * forward. Every engine checked — jsdom included — blurs a focused descendant
 * the instant its node leaves the document, even for one synchronous instant,
 * even when the very next line puts the identical node straight back. The
 * enrolment panel's PIN fields are exactly that kind of descendant, and this
 * screen is re-rendered on every activity map that changes, which with one
 * resident working is every few seconds.
 */
export function renderSettings(root: HTMLElement, v: SettingsView, h: SettingsHandlers): void {
  let shell = root.querySelector('[data-settings]') as HTMLElement | null;
  if (!shell) {
    shell = buildShell(h);
    root.replaceChildren(shell);
  } else {
    // Carried forward: remove only what is not it.
    for (const child of Array.from(root.children)) {
      if (child !== shell) child.remove();
    }
  }
  applySettings(shell, v, h);
}
