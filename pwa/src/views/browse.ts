import { dismissible, el, FOLDER_D, helpButton, LOADING, message, helpRow, helpSlot, pathIcon, relativeTime, topBar, unfold, type Unfolding } from './parts.js';
import { EXPLAIN_LEAD } from '../model/trace-words.js';
import type { Handlers, BrowseView, Harness, LaunchModelsView, LaunchOn, LaunchRow, Provider } from './types.js';
import { mountWheel, type Wheel } from './model-wheel.js';
import { openingId, orderWheel } from '../model/launch-models.js';
import { folderBasename, MAX_RESIDENT_NAME_CHARS, predictDefaultName } from '../model/default-name.js';

/** The picker's own words. Its hints and the launch buttons draw these. */
export const LAUNCH_WORDS = {
  title: 'New resident',
  chooseHarness: 'Choose a harness.',
  folderLabel: 'Folder name',
  create: 'Create and launch',
} as const;

/** A launch button that cannot start yet. It is blocked with aria-disabled so a
 *  tap still reaches it and can say why. */
function setBlocked(b: HTMLButtonElement, blocked: boolean): void {
  if (blocked) b.setAttribute('aria-disabled', 'true');
  else b.removeAttribute('aria-disabled');
}

const chevronIcon = () => pathIcon(['M9 5l7 7-7 7'], 'i chev');
const folderIcon = () => pathIcon([FOLDER_D], 'i fold');

/** The control plane validates joined paths. A malformed join cannot bypass
 *  its root boundary. */
function childPath(path: string, name: string): string {
  return path.endsWith('/') ? `${path}${name}` : `${path}/${name}`;
}

/** Label the browse root `~` for brevity. The picker shows no absolute
 *  path: the operator reads where they are from the crumbs. For paths outside that root, display a single crumb rather than
 *  infer ancestry. The server remains authoritative for reachable paths. */
export function crumbsFor(path: string, root: string): { label: string; path: string }[] {
  // Keep `/` as the root crumb, but strip trailing slashes from other roots.
  // Joining must not produce `//home` and depend on server normalization.
  const trimmedRoot = root === '/' ? '/' : root.replace(/\/+$/, '');
  // Compare segments: `/home/opatt` is not under `/home/op`. This is display
  // ancestry only, independent of Rust's containment enforcement.
  const isUnder = (p: string, r: string): boolean => {
    const pSegs = p.split('/').filter(Boolean);
    const rSegs = r.split('/').filter(Boolean);
    return rSegs.every((seg, i) => pSegs[i] === seg);
  };
  if (!isUnder(path, trimmedRoot)) return [{ label: path, path }];
  const crumbs = [{ label: '~', path: trimmedRoot }];
  const base = trimmedRoot === '/' ? '' : trimmedRoot;
  const rest = path.slice(trimmedRoot.length).split('/').filter((s) => s !== '');
  let at = base;
  for (const seg of rest) {
    at = `${at}/${seg}`;
    crumbs.push({ label: seg, path: at });
  }
  return crumbs;
}

/** The directory row keeps metadata on its container and navigation on its child
 *  button. Nesting another button inside a button is invalid HTML and can make
 *  the browser split the row's DOM. */
function dirRow(
  path: string, e: { name: string; sessions: number; modified: number }, now: number,
  onBrowse: (path: string) => void,
): HTMLElement {
  const row = el('div', { className: 'dirrow' });
  row.setAttribute('data-dir', e.name);
  if (e.sessions > 0) row.setAttribute('data-occupied', '');

  // Existing residents must not prevent navigating through a directory.
  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `Open ${e.name}`);
  hit.onclick = () => onBrowse(childPath(path, e.name));
  row.appendChild(hit);

  row.appendChild(folderIcon());

  const main = el('div', { className: 'main' });
  main.appendChild(el('div', { className: 'name' }, e.name));

  const meta = el('div', { className: 'meta' });
  // Either metadata part may be absent. A zero modification time means stat
  // failed, such as for a broken symlink or denied access, not an epoch date.
  const parts: HTMLElement[] = [];
  if (e.sessions > 0) {
    const pill = el('span', { className: 'statepill is-live' });
    pill.appendChild(el('span', { className: 'dot' }));
    pill.appendChild(el('span', {}, `${e.sessions} resident${e.sessions === 1 ? '' : 's'} running`));
    parts.push(pill);
  }
  if (e.modified > 0) {
    parts.push(el('span', {}, `changed ${relativeTime(e.modified, now)}`));
  }
  parts.forEach((p, i) => {
    if (i > 0) meta.appendChild(el('span', { className: 'sep' }, '·'));
    meta.appendChild(p);
  });
  main.appendChild(meta);
  row.appendChild(main);

  row.appendChild(chevronIcon());
  return row;
}

/** Explain invalid names instead of silently ignoring creation. This is local
 *  feedback, not containment enforcement: `crates/tunel-cp/src/browse.rs`
 *  validates all device-supplied paths. */
export function validateFolderName(name: string, taken: string[]): { ok: boolean; hint: string } {
  const n = name.trim();
  if (n === '') return { ok: false, hint: 'Enter a folder name to create one.' };
  if (n === '.' || n === '..') return { ok: false, hint: 'Pick a name, not a path.' };
  if (n.includes('/')) return { ok: false, hint: 'A folder name can’t contain “/”.' };
  if (taken.includes(n)) return { ok: false, hint: `“${n}” already exists here. Pick another name.` };
  return { ok: true, hint: '' };
}

export const MAX_RESIDENT_NAME_LENGTH = MAX_RESIDENT_NAME_CHARS;

/** What the ? beside the name field says while a name is too long. */
export const NAME_LIMIT = `A name can have at most ${MAX_RESIDENT_NAME_LENGTH} characters.`;

/** JavaScript strings are UTF-16. Array iteration counts an unpaired
 *  surrogate as one scalar-looking item too, so reject malformed pairs before
 *  applying the scalar-value ceiling. */
function hasUnpairedSurrogate(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const unit = value.charCodeAt(i);
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = value.charCodeAt(i + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return true;
      i += 1;
    } else if (unit >= 0xdc00 && unit <= 0xdfff) {
      return true;
    }
  }
  return false;
}

/** Mirror server validation for immediate feedback without replacing it. Blank
 *  names are valid: the server chooses a name based on the launch folder. */
export function validateResidentName(
  name: string, taken: readonly string[],
): { ok: boolean; hint: string; tooLong?: true } {
  const n = name.trim();
  if (n === '') return { ok: true, hint: '' };
  if (hasUnpairedSurrogate(n)) {
    return { ok: false, hint: 'That name has an invalid character.' };
  }
  // The limit itself is behind the ? beside the field (`NAME_LIMIT`).
  if ([...n].length > MAX_RESIDENT_NAME_LENGTH) {
    return { ok: false, hint: 'That name is too long.', tooLong: true };
  }
  if (taken.includes(n)) return { ok: false, hint: `“${n}” is already used. Pick another name.` };
  return { ok: true, hint: '' };
}

const HARNESS_CHOICES: { harness: Harness; provider?: Provider; label: string }[] = [
  { harness: 'claude-code', label: 'Claude' },
  { harness: 'codex', label: 'Codex' },
  { harness: 'codex', provider: 'ollama', label: 'Ollama' },
];

export const OLLAMA_UNREACHABLE = 'Ollama is not answering on this computer.';
export const OLLAMA_EMPTY = 'Ollama has no models yet. Pull one on this computer first.';

const sameRow = (a: LaunchRow, b: LaunchRow): boolean =>
  a.harness === b.harness && a.provider === b.provider;

/** The wheel map preserves wheel nodes across redraws so unchanged answers do not interrupt gestures. */
const wheels = new WeakMap<HTMLElement, Wheel>();

/** The model renderer never displays another harness row's answer while this row is pending.
 *  Mount once per request, then patch to preserve node and scroll position.
 *  The slot must be attached and visible first: centring through `scrollTop`
 *  is ignored on nodes the browser has not laid out. */
function drawLaunchModels(
  slot: HTMLElement, row: LaunchRow | undefined, view: LaunchModelsView | undefined,
): Wheel | undefined {
  if (row === undefined) {
    slot.replaceChildren();
    slot.removeAttribute('data-drawn');
    wheels.delete(slot);
    return undefined;
  }
  const ollama = row.provider === 'ollama';
  const v: LaunchModelsView = view !== undefined && sameRow(view.row, row) ? view : { row, state: 'asking' };
  if (v.state === 'models' && v.models.length > 0) {
    const { rows, recentCount } = orderWheel(v.models, v.recent);
    const next = { rows, recentCount, opening: openingId(rows, v.recent, v.default) };
    const held = wheels.get(slot);
    if (held !== undefined && slot.getAttribute('data-drawn') === 'wheel') {
      held.update(next);
      return held;
    }
    slot.replaceChildren();
    slot.setAttribute('data-drawn', 'wheel');
    const group = el('fieldset', { className: 'launch-harness launch-models' });
    group.setAttribute('data-launch-models', '');
    group.appendChild(el('legend', {}, 'Model'));
    slot.appendChild(group);
    const wheel = mountWheel(group, next);
    wheels.set(slot, wheel);
    return wheel;
  }
  const key = JSON.stringify(v);
  if (slot.getAttribute('data-drawn') === key) return undefined;
  slot.replaceChildren();
  slot.setAttribute('data-drawn', key);
  wheels.delete(slot);
  const line = (text: string): HTMLElement => {
    const hint = el('div', { className: 'hint' }, text);
    hint.setAttribute('role', 'status');
    slot.appendChild(hint);
    return hint;
  };
  if (v.state === 'asking') line(LOADING);
  else if (v.state === 'refused') line(v.sentence).setAttribute('data-launch-models-refused', '');
  // Empty Claude Code and Codex offers still permit launch on the harness default.
  else if (ollama) {
    line(v.state === 'unreachable' ? OLLAMA_UNREACHABLE : OLLAMA_EMPTY)
      .setAttribute('data-ollama-models-note', '');
  }
  return undefined;
}

interface LaunchComposition {
  dock: HTMLElement;
  residentInput: HTMLInputElement;
  residentHint: HTMLElement;
  folderInput: HTMLInputElement;
  folderHint: HTMLElement;
  harnessHint: HTMLElement;
  harnessInputs: HTMLInputElement[];
  coordinatorInput: HTMLInputElement;
  launchHere: HTMLButtonElement;
  createLaunch: HTMLButtonElement;
}

/** The launch form keeps required choices, consequences and actions visible together. Disclose
 *  only optional capability details. */
function launchComposition(asks: boolean): LaunchComposition {
  const dock = el('div', { className: 'dock launch-dock' });
  const heading = el('div', { className: 'launch-heading' });
  heading.appendChild(el('h3', {}, 'Launch options'));
  dock.appendChild(heading);

  // An empty name delegates naming to the server. The placeholder predicts it.
  const residentField = el('label', { className: 'launch-field-label' }, 'Name (optional)');
  const residentInput = el('input') as HTMLInputElement;
  residentInput.setAttribute('data-resident-name', '');
  residentInput.setAttribute('aria-label', 'Name (optional)');
  residentInput.maxLength = 2 * MAX_RESIDENT_NAME_LENGTH;
  const residentBox = el('div', { className: 'field' });
  residentBox.appendChild(residentInput);
  // The ? beside the field is there while the name is too long.
  const nameLimit = helpButton({ about: 'Name', text: NAME_LIMIT });
  residentField.appendChild(helpRow(residentBox, nameLimit));
  helpSlot(nameLimit).hidden = true;
  dock.append(residentField, nameLimit.text);
  const residentHint = el('div', { className: 'hint' });
  residentHint.setAttribute('data-resident-name-hint', '');
  residentHint.setAttribute('aria-live', 'polite');
  dock.appendChild(residentHint);

  const harnessGroup = el('fieldset', { className: 'launch-harness' });
  harnessGroup.setAttribute('data-launch-options', '');
  harnessGroup.appendChild(el('legend', {}, 'Harness'));
  const harnessInputs: HTMLInputElement[] = [];
  for (const { harness, provider, label } of HARNESS_CHOICES) {
    // Omit Ollama when the screen cannot request models: it needs discovery,
    // while Claude Code and Codex can use a harness default.
    if (provider !== undefined && !asks) continue;
    const choice = el('label', { className: 'launch-harness-choice' });
    const input = el('input') as HTMLInputElement;
    input.type = 'radio';
    input.name = 'launch-harness';
    input.value = harness;
    // Give Ollama a distinct DOM marker while signing `codex` as the harness.
    input.setAttribute('data-harness', provider === undefined ? harness : `${harness}-${provider}`);
    if (provider !== undefined) input.setAttribute('data-provider', provider);
    // Keep a native 44px input target over the smaller decorative radio ring.
    const radio = el('span', { className: 'launch-radio' });
    radio.append(input, el('i'));
    choice.append(radio, el('span', {}, label));
    harnessGroup.appendChild(choice);
    harnessInputs.push(input);
  }
  dock.appendChild(harnessGroup);
  const harnessHint = el('div', { className: 'hint' });
  harnessHint.setAttribute('data-launch-harness-hint', '');
  harnessHint.setAttribute('aria-live', 'polite');
  dock.appendChild(harnessHint);
  const modelsSlot = el('div', { className: 'launch-models-slot' });
  modelsSlot.setAttribute('data-launch-models-slot', '');
  dock.appendChild(modelsSlot);

  const coordinatorLabel = el('label', { className: 'launch-coordinator' });
  const coordinatorInput = el('input') as HTMLInputElement;
  coordinatorInput.type = 'checkbox';
  coordinatorInput.setAttribute('data-coordinator', '');
  // Reuse the landing's checkbox styling for a native 44px target.
  const coordinatorBox = el('span', { className: 'bulk-row-select' });
  coordinatorBox.append(coordinatorInput, el('span', { className: 'bulk-row-box' }));
  coordinatorLabel.append(coordinatorBox, el('span', {}, 'Coordinator'));
  const coordinatorHelp = helpButton({ about: 'Coordinator', text: 'A coordinator can message other residents.' });
  dock.append(helpRow(coordinatorLabel, coordinatorHelp), coordinatorHelp.text);

  const launchHere = el('button', { className: 'btn btn--wide btn--accent' }, 'Launch here') as HTMLButtonElement;
  launchHere.setAttribute('data-launch-here', '');
  setBlocked(launchHere, true);
  dock.appendChild(launchHere);

  const folderField = el('label', { className: 'launch-field-label' }, LAUNCH_WORDS.folderLabel);
  const folderInput = el('input') as HTMLInputElement;
  folderInput.setAttribute('data-new-dir', '');
  folderInput.setAttribute('aria-label', LAUNCH_WORDS.folderLabel);
  folderInput.placeholder = 'New folder';
  const folderBox = el('div', { className: 'field' });
  folderBox.appendChild(folderInput);
  folderField.appendChild(folderBox);
  dock.appendChild(folderField);
  const folderHint = el('div', { className: 'hint' });
  folderHint.setAttribute('data-new-dir-hint', '');
  folderHint.setAttribute('aria-live', 'polite');
  dock.appendChild(folderHint);
  const createLaunch = el('button', { className: 'btn btn--wide btn--accent' }, LAUNCH_WORDS.create) as HTMLButtonElement;
  createLaunch.setAttribute('data-create-launch', '');
  setBlocked(createLaunch, true);
  dock.appendChild(createLaunch);

  return {
    dock, residentInput, residentHint, folderInput, folderHint, harnessHint, harnessInputs,
    coordinatorInput, launchHere, createLaunch,
  };
}

let refusalAppearances = 0;

function withUnfold(className: string, u: Unfolding): HTMLElement {
  const line = el('div', { className });
  line.appendChild(unfold(u));
  return line;
}

export function renderBrowser(root: HTMLElement, view: BrowseView, h: Handlers, now: number = Date.now()): void {
  // The empty path is the initial loading placeholder, not the root. Hide
  // launch controls until a listing supplies a path that launch can accept.
  const loading = view.path === '';

  // Preserve inputs across redraws to retain typed text and the iOS keyboard.
  // Rebuild at the loading boundary because launch controls are absent during
  // initial loading, before the operator can type into them.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-browser-shell') === null
    || shell.getAttribute('data-loading') !== String(loading);

  if (fresh) {
    root.replaceChildren();
    // The conversation's fixed column: the bar stays at the top while the
    // listing and the launch controls scroll in the one body below it.
    shell = el('div', { className: 'session-column' });
    shell.setAttribute('data-browser-shell', '');
    shell.setAttribute('data-loading', String(loading));
    shell.appendChild(topBar({
      back: { label: 'Workspaces', marker: 'data-close-browser', onClick: () => h.onCloseBrowser() },
      title: LAUNCH_WORDS.title,
    }));
    const body = el('div', { className: 'screen-body' });
    shell.appendChild(body);

    // Refresh crumbs separately so listing changes preserve inputs.
    body.appendChild(el('div', { className: 'crumbs-slot' }));

    body.appendChild(el('div', { className: 'error-slot' }));
    body.appendChild(el('div', { className: 'notice-slot' }));
    body.appendChild(el('div', { className: 'entries-slot' }));

    if (loading) {
      const wait = el('div', { className: 'browse-loading' }, LOADING);
      wait.setAttribute('role', 'status');
      body.appendChild(wait);
    } else {
      body.appendChild(launchComposition(h.onAskLaunchModels !== undefined).dock);
    }
    root.appendChild(shell);
  }

  const s = shell!;

  const crumbsSlot = s.querySelector('.crumbs-slot') as HTMLElement;
  crumbsSlot.replaceChildren();
  if (!loading) {
    // Use `/` until the server reports the browse root, without labelling it `~`.
    const rootPath = view.root ?? '/';
    const noRoot = view.root === undefined;
    const crumbs = crumbsFor(view.path, rootPath)
      .map((c, i) => (i === 0 && noRoot ? { ...c, label: '/' } : c));

    const crumbsEl = el('div', { className: 'crumbs' });
    crumbs.forEach((c, i) => {
      const isHere = i === crumbs.length - 1;
      const crumb = el('button', { className: 'crumb' }, c.label);
      crumb.setAttribute('data-crumb', '');
      if (isHere) {
        // The current crumb must not refetch its own listing.
        crumb.setAttribute('aria-current', 'page');
      } else {
        crumb.onclick = () => h.onBrowse(c.path);
      }
      crumbsEl.appendChild(crumb);
      if (!isHere) crumbsEl.appendChild(el('span', { className: 'slash' }, '/'));
    });
    crumbsSlot.appendChild(crumbsEl);
  }

  const errorSlot = s.querySelector('.error-slot') as HTMLElement;
  errorSlot.replaceChildren();
  if (view.error !== undefined) {
    // The error key names the folder and the server's words, which carry
    // its refusal word, so a different refusal starts closed.
    const line = view.errorDetail === undefined
      ? el('div', { className: 'browse-error' }, view.error)
      : withUnfold('browse-error', {
        key: `browse-error:${view.path}:${view.errorDetail}`, message: view.error,
        lead: EXPLAIN_LEAD['folder-picker'], detail: view.errorDetail,
      });
    line.setAttribute('data-browse-error', '');
    line.setAttribute('role', 'status');
    errorSlot.appendChild(line);
  }

  const noticeSlot = s.querySelector('.notice-slot') as HTMLElement;
  noticeSlot.replaceChildren();
  // A refusal that repeats word for word is a new appearance once progress or
  // nothing has been drawn in between, so an earlier dismissal does not hide it.
  if (view.notice === undefined || view.noticeTone !== 'refusal') noticeSlot.removeAttribute('data-refusal-n');
  else if (noticeSlot.getAttribute('data-refusal-n') === null) noticeSlot.setAttribute('data-refusal-n', String(++refusalAppearances));
  if (view.notice !== undefined) {
    // The browser keeps no launch nonce. A new launch replaces the notice
    // with its progress line first, so a refusal that repeats word for word
    // still starts closed.
    const refusal = view.noticeTone === 'refusal';
    const words = view.noticeDetail === undefined
      ? view.notice
      : unfold({
        key: `launch:${view.notice}:${view.noticeDetail}`, message: view.notice,
        lead: EXPLAIN_LEAD['launch-unlisted'], detail: view.noticeDetail,
      });
    const line = refusal ? message('halt', words) : el('div', { className: 'browse-notice' });
    if (!refusal) line.append(words);
    line.setAttribute('data-browse-notice', '');
    line.setAttribute('role', 'status');
    if (refusal) {
      const kept = dismissible(line, `launch:${noticeSlot.getAttribute('data-refusal-n')}:${view.notice}:${view.noticeDetail ?? ''}`);
      if (kept) noticeSlot.appendChild(kept);
    } else noticeSlot.appendChild(line);
  }

  const entriesSlot = s.querySelector('.entries-slot') as HTMLElement;
  entriesSlot.replaceChildren();
  for (const e of view.entries) {
    entriesSlot.appendChild(dirRow(view.path, e, now, h.onBrowse));
  }

  // Replace handlers on redraw so they neither accumulate nor retain old paths.
  (s.querySelector('[data-close-browser]') as HTMLElement).onclick = () => h.onCloseBrowser();

  if (!loading) {
    const nameInput = s.querySelector('[data-new-dir]') as HTMLInputElement;
    const residentInput = s.querySelector('[data-resident-name]') as HTMLInputElement;
    const residentHint = s.querySelector('[data-resident-name-hint]') as HTMLElement;
    const hint = s.querySelector('[data-new-dir-hint]') as HTMLElement;
    const harnessInputs = Array.from(s.querySelectorAll('[data-harness]')) as HTMLInputElement[];
    const coordinatorInput = s.querySelector('[data-coordinator]') as HTMLInputElement;
    const coordinatorHelp = s.querySelector('[data-help="Coordinator"]') as HTMLButtonElement;
    const nameLimit = s.querySelector('[data-help="Name"]') as HTMLButtonElement;
    const closeHelp = (q: HTMLButtonElement): void => {
      if (q.getAttribute('aria-expanded') === 'true') q.click();
    };
    const launchHere = s.querySelector('[data-launch-here]') as HTMLButtonElement;
    const createBtn = s.querySelector('[data-create-launch]') as HTMLButtonElement;
    const residentNames = view.resident_names ?? [];
    const taken = view.entries.map((e) => e.name);
    const lastPath = s.getAttribute('data-launch-form-path');
    if (lastPath !== view.path) {
      residentInput.value = '';
      nameInput.value = '';
      for (const input of harnessInputs) input.checked = false;
      coordinatorInput.checked = false;
      closeHelp(coordinatorHelp);
      s.setAttribute('data-launch-form-path', view.path);
    }

    const modelsSlot = s.querySelector('[data-launch-models-slot]') as HTMLElement;
    const asks = h.onAskLaunchModels !== undefined;
    const selectedInput = () => harnessInputs.find((input) => input.checked);
    const selectedHarness = (): Harness | undefined => selectedInput()?.value as Harness | undefined;
    const selectedRow = (): LaunchRow | undefined => {
      const input = selectedInput();
      if (input === undefined) return undefined;
      const provider = input.getAttribute('data-provider') === 'ollama' ? 'ollama' as const : undefined;
      return { harness: input.value as Harness, ...(provider ? { provider } : {}) };
    };
    const onOllama = () => selectedRow()?.provider === 'ollama';
    // Set `asking` on row changes before drawing or validating, so the previous
    // row's answer cannot determine the new row's launch state.
    let modelsView = view.launchModels;
    let wheel: Wheel | undefined;
    const rowView = (): LaunchModelsView | undefined => {
      const row = selectedRow();
      return row !== undefined && modelsView !== undefined && sameRow(modelsView.row, row) ? modelsView : undefined;
    };
    // Read the wheel at launch time, including mid-scroll. Ollama requires a
    // model, while Claude Code and Codex may launch with the harness default.
    // Null blocks launch. Undefined omits explicit model selection.
    const launchOn = (): LaunchOn | undefined | null => {
      const row = selectedRow();
      if (row === undefined) return undefined;
      const id = wheel?.centredId();
      if (row.provider !== undefined) return id === undefined ? null : { provider: row.provider, harnessModel: id };
      return id === undefined ? undefined : { harnessModel: id };
    };
    const nothingToRun = () => {
      const v = rowView();
      return onOllama() && v !== undefined
        && (v.state === 'unreachable' || (v.state === 'models' && v.models.length === 0));
    };
    const validResident = () => validateResidentName(residentInput.value, residentNames).ok;
    const validFolder = () => validateFolderName(nameInput.value, taken).ok;
    const chosen = () => selectedHarness() !== undefined && launchOn() !== null;
    const canLaunchHere = () => validResident() && chosen();
    const canCreate = () => validResident() && validFolder() && chosen();
    const drawModels = () => {
      wheel = drawLaunchModels(modelsSlot, asks ? selectedRow() : undefined, modelsView);
    };
    const judgeFolder = () => {
      const { ok, hint: msg } = validateFolderName(nameInput.value, taken);
      hint.textContent = msg;
      // Do not style an untouched field as an error. Valid text needs no
      // additional success caption because it is already visible in the field.
      const untouched = nameInput.value.trim() === '';
      hint.className = `hint${untouched || ok ? '' : ' is-halt'}`;
      setBlocked(createBtn, !canCreate());
    };
    const judgeResident = () => {
      // Predict using all known resident names and the new folder name when
      // supplied, otherwise the current folder. Do not send the prediction:
      // the server chooses the authoritative name when launch omits one.
      const newFolder = nameInput.value.trim();
      const predicted = predictDefaultName(newFolder !== '' ? newFolder : folderBasename(view.path), residentNames);
      residentInput.placeholder = predicted ?? '';
      const { ok, hint: msg, tooLong } = validateResidentName(residentInput.value, residentNames);
      (nameLimit.parentElement as HTMLElement).hidden = tooLong !== true;
      if (tooLong !== true) closeHelp(nameLimit);
      const untouched = residentInput.value.trim() === '';
      // The placeholder already names the default, so an untouched field says nothing.
      residentHint.textContent = untouched ? '' : msg;
      residentHint.className = `hint${untouched || ok ? '' : ' is-halt'}`;
      const chosen = selectedHarness();
      const harnessHint = s.querySelector('[data-launch-harness-hint]') as HTMLElement;
      // The hint is the answer to a tap, so choosing a harness takes it away.
      if (chosen) { harnessHint.textContent = ''; harnessHint.className = 'hint'; }
      setBlocked(launchHere, !canLaunchHere());
      setBlocked(createBtn, !canCreate());
      launchHere.hidden = nothingToRun();
      createBtn.hidden = nothingToRun();
    };
    nameInput.oninput = () => { judgeFolder(); judgeResident(); };
    residentInput.oninput = () => { judgeResident(); judgeFolder(); };
    for (const input of harnessInputs) {
      input.onchange = () => {
        // Refresh the offer on every row choice. Discard the previous wheel
        // before requesting a fresh list to avoid using stale models.
        const row = selectedRow();
        if (row !== undefined && h.onAskLaunchModels !== undefined) {
          drawLaunchModels(modelsSlot, undefined, undefined);
          modelsView = { row, state: 'asking' };
          h.onAskLaunchModels(row);
        }
        drawModels();
        judgeResident();
      };
    }
    coordinatorInput.onchange = judgeResident;
    drawModels();
    judgeFolder();
    judgeResident();
    const askForHarness = (): boolean => {
      if (selectedHarness() !== undefined) return false;
      const t = s.querySelector('[data-launch-harness-hint]') as HTMLElement;
      t.textContent = LAUNCH_WORDS.chooseHarness;
      t.className = 'hint is-halt';
      return true;
    };
    launchHere.onclick = () => {
      if (launchHere.getAttribute('aria-disabled') === 'true') { askForHarness(); return; }
      const harness = selectedHarness();
      if (!harness) return;
      const name = residentInput.value.trim();
      const coordinator = coordinatorInput.checked;
      const on = launchOn();
      if (on === null) return;
      h.onLaunch(view.path, false, harness, name, coordinator, ...(on ? [on] : []));
    };
    createBtn.onclick = () => {
      if (createBtn.getAttribute('aria-disabled') === 'true') { askForHarness(); return; }
      const harness = selectedHarness();
      if (!harness) return;
      const on = launchOn();
      if (on === null) return;
      h.onLaunch(childPath(view.path, nameInput.value.trim()), true,
        harness, residentInput.value.trim(), coordinatorInput.checked, ...(on ? [on] : []));
    };
  }
}
