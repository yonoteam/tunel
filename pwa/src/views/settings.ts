/** Administrative settings occupy a full-width screen. Deploy-key enrolment
 * requires two PIN fields and a character-by-character fingerprint
 * comparison, which must remain usable while activity updates arrive.
 *
 * Reuse the shell and patch slots: replacing enrolment controls loses typed
 * text and dismisses the iOS keyboard, even when unit checks pass. Preserve
 * the node returned by `renderDeployEnrollControl` by identity.
 *
 * Keep the deploy approval card on the landing. Installing software as root
 * must remain directly visible rather than behind Settings. */
import { backLabel, dismissible, el } from './parts.js';
import { renderDeployEnrollControl, keyStageOf, type DeployEnrollView } from './deploy-enroll.js';
import { slideToConfirm } from './slider.js';
import { ringGlyph } from './gauge.js';
import type { Handlers } from './types.js';
import { DEVICE_NAME_MAX, type DeviceRow, type HarnessLimits } from '../wire.js';
import type { DisplayPrefs } from '../store.js';
import type { LimitsView } from '../model/limits.js';

/** The server's device rows retain their received order. Current-device
 * identity, revocability and desk instructions come from its Noise session
 * and registry, not client inference. Track one pending signed revoke and the
 * last refusal or unanswered-request sentence. */
export interface DevicesView {
  readonly rows: readonly DeviceRow[];
  readonly pending: string | null;
  readonly lastError: string | null;
  /** Key the error by revoke nonce so dismissal lasts only for that attempt. */
  readonly lastErrorKey?: string | null;
  /** A new refusal count reopens the rename field with `renameError`.
   * Repeated renders of that count must not reopen it again. */
  readonly renameError?: string | null;
  readonly renameRefusals?: number;
}

/** Omit revoke controls when `onRevoke` is absent instead of rendering
 * sliders with no effect. */
export interface SettingsHandlers extends Handlers {
  onRevoke?(deviceId: string): void;
  /** Rename the current device using a trimmed, nonblank name bounded by
   * `DEVICE_NAME_MAX` code points. Returning `false` means no link: keep the
   * typed name and editor open without claiming success. */
  onRenameDevice?(name: string): boolean | void;
  /** Request a preference change. Restore the switch from the view until the
   * next render supplies the stored value. */
  onSetDisplayPref?(key: keyof DisplayPrefs, on: boolean): void;
  /** Recheck usage for both harnesses. */
  onCheckLimits?(): void;
}

export type HarnessLimitsView = HarnessLimits;

/** The model owns limits state. Hide the group until a check has been
 * requested. */
export type { LimitsView };

export interface SettingsView {
  /** Persist display preferences on this phone without sending them to the
   * server. */
  readonly display: DisplayPrefs;
  /** Version and build label formatted from the executing bundle's identity. */
  readonly buildId?: string;
  /** The endpoint is the page origin so it matches the frame
   * connection. */
  readonly server: string;
  readonly deployEnroll?: DeployEnrollView;
  /** Absent until a requested listing arrives. Do not treat absence as an
   * empty list: that would claim no device is enrolled even while this phone
   * is connected. */
  readonly devices?: DevicesView;
  readonly limits?: LimitsView;
  /** Reference clock for relative check age. Defaults to the current time. */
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

/** Build once and patch to retain switch and expanded-help state. */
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
  // Allow long values to wrap within the phone width.
  v.style.cssText = `flex:1;min-width:0;font-size:14.5px;overflow-wrap:anywhere;${
    mono ? 'font-family:var(--mono);font-size:13px;' : ''}`;
  row.append(k, v);
  return row;
}

const MONTHS_LONG = [
  'January', 'February', 'March', 'April', 'May', 'June',
  'July', 'August', 'September', 'October', 'November', 'December',
] as const;

/** The enrolment line uses the UTC calendar date and fixed month names so
 * devices display the same enrolment date and wording without
 * locale-dependent `Intl` output. */
export function enrolledLine(row: Pick<DeviceRow, 'enrolled_at' | 'fingerprint'>): string {
  const d = new Date(row.enrolled_at);
  const when = Number.isNaN(d.getTime()) ? 'Enrolled'
    : `Enrolled ${d.getUTCDate()} ${MONTHS_LONG[d.getUTCMonth()]} ${d.getUTCFullYear()}`;
  return `${when} · ${row.fingerprint}`;
}

/** The connection time uses the phone's local calendar for today and yesterday.
 * Treat zero as an older record with unknown connection time rather than a
 * date in 1970. */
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

/** Rename validation counts Unicode code points as the server does, rather
 * than UTF-16 units. */
export function renameProblem(trimmed: string): string | null {
  if (trimmed === '') return 'Enter a name.';
  if ([...trimmed].length > DEVICE_NAME_MAX) return 'Use at most 32 characters.';
  return null;
}

/** Rebuild only when the required controls change. Replacing an unchanged
 * slider interrupts a drag, and replacing a rename field loses typed text. */
function tailKind(row: DeviceRow): 'this-one' | 'revoke' | 'none' {
  if (row.this_one) return 'this-one';
  return row.revocable ? 'revoke' : 'none';
}

/** Build each device row once and patch it across activity updates so its
 * slider gesture and rename text are preserved. */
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
  // Wrap the fingerprint instead of truncating characters needed for
  // comparison.
  enrolled.style.cssText = 'font-size:12px;color:var(--muted);overflow-wrap:anywhere;';
  const tail = el('div', {});
  tail.setAttribute('data-device-tail', '');
  tail.style.marginTop = '8px';
  node.append(name, last, enrolled, tail);
  fillTail(tail, row, h);
  return node;
}

/** Rename reuses the landing's Edit styling. The same button becomes
 * Cancel while the editor is open. */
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
  // Keep layout in `.rename-editor` in `app.css`: inline `display` overrides
  // `[hidden]` and would expose the editor before Rename is tapped.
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
      // Use the latest listed name, which can change after this listener is
      // built.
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
    // Without a link, preserve the name for retry when Save can send it.
    if (h.onRenameDevice?.(name) === false) return;
    open(false);
  });
  return wrap;
}

/** Device controls never offer self-revocation, which would remove this
 * device's access. Only the current device gets Rename. The server derives
 * its identity from the session, not the command frame.
 *
 * Show no controls or desk note for non-revocable rows. Newly paired devices
 * receive tunnel addresses, so omit that legacy instruction. */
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
      // Require a slide in the halt tone because revocation ends access
      // during use and cannot be reversed here. Omit the slider if no
      // handler is supplied.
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

function applyDeviceRow(
  node: HTMLElement, row: DeviceRow, v: DevicesView, now: number, h: SettingsHandlers,
): void {
  (node.querySelector('.name') as HTMLElement).textContent = row.name;
  // The current device is labelled in its action area instead.
  const last = node.querySelector('[data-last-connected]') as HTMLElement;
  last.hidden = row.this_one;
  last.textContent = row.this_one ? '' : lastConnected(row.last_seen_at, now);
  (node.querySelector('[data-enrolled]') as HTMLElement).textContent = enrolledLine(row);
  const tail = node.querySelector('[data-device-tail]') as HTMLElement;
  // Rebuild only when controls change, such as after a tunnel address makes
  // a row revocable.
  if (tail.getAttribute('data-tail-kind') !== tailKind(row)) fillTail(tail, row, h);

  if (row.this_one) applyRenameRefusal(tail, v);

  const waiting = v.pending === row.device_id;
  node.setAttribute('data-revoking', String(waiting));
  const slider = tail.querySelector('[data-revoke]') as HTMLElement | null;
  if (slider) {
    // The slider is not a native button. Publish availability on
    // `aria-disabled`, which both gesture and keyboard paths read, and on
    // its visual disabled class.
    slider.setAttribute('aria-disabled', String(waiting));
    slider.classList.toggle('is-disabled', waiting);
  }
}

/** Reopen once per new rename refusal, preserving a later deliberate close
 * across renders of the same refusal. Do not reopen on the initial snapshot. */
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

/** Reconcile by device id without replacing the slot or unrelated rows.
 * Retaining row nodes preserves active gestures and field state. */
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
    // Move only out-of-order nodes. Detaching and reinserting even the same
    // node blurs a focused descendant in the checked engines.
    if (slot.children[i] !== node) slot.insertBefore(node, slot.children[i] ?? null);
  });
  for (const [id, node] of existing) if (!wanted.has(id)) node.remove();
}

/** Each wire harness key is the row's `data-limit` value. */
const LIMIT_ROWS: readonly { key: 'claude-code' | 'codex'; name: string; pick: 'claude' | 'codex' }[] = [
  { key: 'claude-code', name: 'Claude Code', pick: 'claude' },
  { key: 'codex', name: 'Codex', pick: 'codex' },
];

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const;
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const;

/** The reset time uses the phone's local timezone but fixed day/month names
 * and clock format.
 * `Intl` output varies by locale and engine. */
function resetsAt(ms: number): string {
  const d = new Date(ms);
  const two = (n: number) => String(n).padStart(2, '0');
  return `Resets ${DAYS[d.getDay()]} ${d.getDate()} ${MONTHS[d.getMonth()]}, ${two(d.getHours())}:${two(d.getMinutes())}`;
}

/** Clamp future server timestamps to "just now" to avoid negative ages when
 * the server clock is ahead of the phone. */
function checkedAgo(at: number, now: number): string {
  const ms = now - at;
  if (ms < 60_000) return 'just now';
  if (ms < 3_600_000) return `${Math.floor(ms / 60_000)} min ago`;
  return `${Math.floor(ms / 3_600_000)} h ago`;
}

/** Reserve answer height through `.limit-row`'s `min-height` (name and two
 * lines). Limits arrive after Settings opens. Growing the row on arrival
 * would move the deploy-key panel during a tap or PIN entry. */
function buildLimitRow(spec: { key: string; name: string }): HTMLElement {
  const row = el('div', { className: 'limit-row' });
  row.setAttribute('data-limit', spec.key);
  // The ring displays a number with an accessible label. It is not an
  // action.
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

function setLine(line: HTMLElement, text: string | null): void {
  line.hidden = text === null;
  if ((line.textContent ?? '') !== (text ?? '')) line.textContent = text ?? '';
}

function applyLimitRow(row: HTMLElement, name: string, h: HarnessLimitsView | null): void {
  const pct = h?.weekly?.pct;
  const ring = row.querySelector('.limit-ring') as HTMLElement;
  const word = pct === undefined ? 'none' : String(pct);
  // Replace only a changed glyph, retaining the row and line nodes
  // throughout the screen's lifetime.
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
  // Display the server's failure sentence verbatim rather than inferring a
  // different cause on this client.
  setLine(row.querySelector('[data-limit-error]') as HTMLElement, h?.error ?? null);
}

/** Build enrolment and all persistent slots once for `applySettings` to
 * patch. */
function buildShell(h: SettingsHandlers): HTMLElement {
  const shell = el('div', { className: 'settings-screen' });
  shell.setAttribute('data-settings', '');

  const top = el('div', { className: 'session-top' });
  const back = el('button', { className: 'back-btn' });
  back.replaceChildren(backLabel('Workspaces'));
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

  const limits = group('Weekly limits');
  limits.hidden = true;
  for (const spec of LIMIT_ROWS) limits.appendChild(buildLimitRow(spec));
  // Use the same limits-refusal sentence as the landing.
  const refused = el('div', { className: 'setting-sub limits-refused' });
  refused.setAttribute('data-limits-refused', '');
  refused.hidden = true;
  limits.appendChild(refused);
  // Use a 44px Check again button instead of pull-to-refresh. Put the age
  // and unanswered status on this same line, with unanswered status in grey:
  // retry is the available action, and an extra row would move the
  // deploy-key panel despite the answer height reserved by `buildLimitRow`.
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
  // Separate key status from the enrolment action so an actionable button
  // cannot be mistaken for a status label.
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

  // Put the asynchronous device listing below enrolment. Its first response
  // and refreshes after revocation can grow the group, which must not move a
  // PIN field while the operator is typing.
  const devices = group('Devices');
  devices.setAttribute('data-settings-devices', '');
  const devHelp = el('div', {}, 'Devices paired with this server.');
  devHelp.style.cssText = 'font-size:13px;color:var(--muted);line-height:1.45;margin-bottom:10px;';
  devices.appendChild(devHelp);
  // Keep revoke errors outside device rows because a response can remove the
  // relevant row. Retain a separate slot after dismissal removes the error
  // line so the next outcome has somewhere to render.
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

/** A new check clears both rings. Old numbers would look like the
 * answer to the new request. */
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
    // Wrap the text in one span: separate flex items would discard spaces
    // around the bare separator while centring the 44px button's contents.
    const line = el('span', {});
    line.append(...parts.map(([cls, t]) => (cls ? el('span', { className: cls }, t) : document.createTextNode(t))));
    check.replaceChildren(line);
  }
}

function applySettings(shell: HTMLElement, v: SettingsView, h: SettingsHandlers): void {
  // Restore switches from the view and replace their handlers each render. A
  // checkbox toggles immediately, so reset it until the app supplies the
  // stored answer. Retain rows so expanded help remains open.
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
  // This informational group has no editable controls whose state or focus
  // needs preservation.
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
  // Show setup status only for `set` or `none`. During `unsent` and
  // `unconfirmed`, neither the no-key nor completed-setup sentence is
  // accurate.
  const stage = v.deployEnroll === undefined ? 'none' : keyStageOf(v.deployEnroll);
  const has = stage === 'set';
  status.hidden = stage === 'unsent' || stage === 'unconfirmed';
  status.textContent = status.hidden ? ''
    : has ? 'Deploy key set up on this device.' : 'No deploy key on this device.';
  status.setAttribute('data-has-deploy-key', String(has));

  const slot = shell.querySelector('[data-deploy-enroll-slot]') as HTMLElement;
  if (v.deployEnroll) {
    const existing = slot.querySelector('[data-deploy-enroll]') as HTMLElement | null;
    // Trust the returned node's identity to determine reuse. Inferring reuse
    // from a non-null previous node can retain stale DOM while discarding a
    // newly built replacement, falsely passing focus and value checks on the
    // old node.
    const node = renderDeployEnrollControl(h, v.deployEnroll, existing);
    if (node !== existing) {
      if (existing) existing.replaceWith(node);
      else slot.appendChild(node);
    }
  }

  const devErr = shell.querySelector('[data-devices-error-slot]') as HTMLElement;
  const lastError = v.devices?.lastError ?? null;
  // Retain the same error node so activity updates do not re-announce its
  // live region.
  const errKey = lastError === null ? null : `revoke:${v.devices?.lastErrorKey ?? lastError}`;
  if (errKey === null) {
    devErr.replaceChildren();
    devErr.removeAttribute('data-error-key');
  } else if (devErr.getAttribute('data-error-key') !== errKey) {
    devErr.replaceChildren();
    devErr.setAttribute('data-error-key', errKey);
    // Provide dismissal for the red error, with the control at the flex
    // row's end.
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
  // Keep the waiting placeholder until device rows arrive. A connected
  // enrolled phone should not receive an empty device listing.
  devEmpty.hidden = (v.devices?.rows.length ?? 0) > 0;
  if (v.devices) applyDevices(shell.querySelector('[data-devices-slot]') as HTMLElement, v.devices, v.now ?? Date.now(), h);
}

/** Do not call `root.replaceChildren()` on a reused shell. Every checked
 * engine, including jsdom, blurs a focused descendant even if the identical
 * node is immediately reattached. Activity updates arrive while PIN fields
 * are in use, so preserve their attachment throughout the refresh. */
export function renderSettings(root: HTMLElement, v: SettingsView, h: SettingsHandlers): void {
  let shell = root.querySelector('[data-settings]') as HTMLElement | null;
  if (!shell) {
    shell = buildShell(h);
    root.replaceChildren(shell);
  } else {
    for (const child of Array.from(root.children)) {
      if (child !== shell) child.remove();
    }
  }
  applySettings(shell, v, h);
}
