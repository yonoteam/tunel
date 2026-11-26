import { backLabel, el, relativeTime } from './parts.js';
import type { Handlers, BrowseView, Harness, LaunchModelsView, LaunchOn, LaunchRow, Provider } from './types.js';
import { mountWheel, type Wheel } from './model-wheel.js';
import { openingId, orderWheel } from '../model/launch-models.js';
import { folderBasename, predictDefaultName } from '../model/default-name.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The icon helper uses the SVG namespace. The HTML `el` helper cannot create rendering SVG nodes. */
function icon(paths: string[], className = 'i'): SVGElement {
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

const chevronIcon = () => icon(['M9 5l7 7-7 7'], 'i chev');
const folderIcon = () =>
  icon(['M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z'], 'i fold');

/** The control plane validates joined paths. A malformed join cannot bypass
 *  its root boundary. */
function childPath(path: string, name: string): string {
  return path.endsWith('/') ? `${path}${name}` : `${path}/${name}`;
}

/** Label the browse root `~` for brevity because the full path is shown
 *  separately. For paths outside that root, display a single crumb rather than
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
    pill.appendChild(el('span', {}, `${e.sessions} session${e.sessions === 1 ? '' : 's'} running`));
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

/** The resident name limit matches the control plane's limit in Unicode scalar values. */
export const MAX_RESIDENT_NAME_LENGTH = 80;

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
export function validateResidentName(name: string, taken: readonly string[]): { ok: boolean; hint: string } {
  const n = name.trim();
  if (n === '') return { ok: true, hint: '' };
  if (hasUnpairedSurrogate(n)) {
    return { ok: false, hint: 'That name has an invalid character.' };
  }
  if ([...n].length > MAX_RESIDENT_NAME_LENGTH) {
    return { ok: false, hint: `A resident name can be at most ${MAX_RESIDENT_NAME_LENGTH} characters.` };
  }
  if (taken.includes(n)) return { ok: false, hint: `“${n}” is already used. Pick another name.` };
  return { ok: true, hint: '' };
}

/** The Ollama option runs Codex using an Ollama-served model. */
const HARNESS_CHOICES: { harness: Harness; provider?: Provider; label: string }[] = [
  { harness: 'claude-code', label: 'Claude Code' },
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
  if (v.state === 'asking') line('Loading…');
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
  helpButton: HTMLButtonElement;
  helpContent: HTMLElement;
  launchHere: HTMLButtonElement;
  createLaunch: HTMLButtonElement;
}

/** The launch form keeps required choices, consequences and actions visible together. Disclose
 *  only optional capability details. */
function launchComposition(asks: boolean): LaunchComposition {
  const dock = el('div', { className: 'dock launch-dock' });
  const heading = el('div', { className: 'launch-heading' });
  heading.appendChild(el('h3', {}, 'Launch options'));
  const helpButton = el('button', { className: 'launch-help' }, '?') as HTMLButtonElement;
  helpButton.type = 'button';
  helpButton.setAttribute('data-launch-help', '');
  helpButton.setAttribute('aria-label', 'Launch option help');
  helpButton.setAttribute('aria-expanded', 'false');
  helpButton.setAttribute('aria-controls', 'launch-help-content');
  heading.appendChild(helpButton);
  dock.appendChild(heading);

  const helpContent = el('div', { className: 'launch-help-content' });
  helpContent.id = 'launch-help-content';
  helpContent.setAttribute('data-launch-help-content', '');
  helpContent.setAttribute('role', 'note');
  helpContent.hidden = true;
  helpContent.textContent = 'A coordinator can message other residents.';
  dock.appendChild(helpContent);

  // An empty name delegates naming to the server. The placeholder predicts it.
  const residentField = el('label', { className: 'launch-field-label' }, 'Name (optional)');
  const residentInput = el('input') as HTMLInputElement;
  residentInput.setAttribute('data-resident-name', '');
  residentInput.setAttribute('aria-label', 'Name (optional)');
  residentInput.maxLength = 2 * MAX_RESIDENT_NAME_LENGTH;
  residentField.appendChild(residentInput);
  dock.appendChild(residentField);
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
  const harnessHint = el('div', { className: 'hint' }, 'Choose a harness.');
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
  dock.appendChild(coordinatorLabel);

  const launchHere = el('button', { className: 'btn btn--wide btn--accent' }, 'Launch here') as HTMLButtonElement;
  launchHere.setAttribute('data-launch-here', '');
  launchHere.disabled = true;
  dock.appendChild(launchHere);

  const folderField = el('label', { className: 'launch-field-label' }, 'Folder name (required to create)');
  const folderInput = el('input') as HTMLInputElement;
  folderInput.setAttribute('data-new-dir', '');
  folderInput.setAttribute('aria-label', 'Folder name (required to create)');
  folderInput.placeholder = 'New folder';
  folderField.appendChild(folderInput);
  dock.appendChild(folderField);
  const folderHint = el('div', { className: 'hint' });
  folderHint.setAttribute('data-new-dir-hint', '');
  folderHint.setAttribute('aria-live', 'polite');
  dock.appendChild(folderHint);
  const createLaunch = el('button', { className: 'btn btn--wide btn--accent' }, 'Create & launch') as HTMLButtonElement;
  createLaunch.setAttribute('data-create-launch', '');
  createLaunch.disabled = true;
  dock.appendChild(createLaunch);

  return {
    dock, residentInput, residentHint, folderInput, folderHint, harnessHint, harnessInputs,
    coordinatorInput, helpButton, helpContent, launchHere, createLaunch,
  };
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
    shell = el('div');
    shell.setAttribute('data-browser-shell', '');
    shell.setAttribute('data-loading', String(loading));

    const back = el('button', { className: 'back-btn' });
    back.replaceChildren(backLabel('Workspaces'));
    back.setAttribute('data-close-browser', '');
    shell.appendChild(back);

    // Refresh crumbs and path separately so listing changes preserve inputs.
    shell.appendChild(el('div', { className: 'crumbs-slot' }));

    const here = el('div', { className: 'browse-path' });
    here.setAttribute('data-browse-path', '');
    shell.appendChild(here);

    shell.appendChild(el('div', { className: 'error-slot' }));
    shell.appendChild(el('div', { className: 'notice-slot' }));
    shell.appendChild(el('div', { className: 'banner-slot' }));
    shell.appendChild(el('div', { className: 'entries-slot' }));

    if (loading) {
      const wait = el('div', { className: 'browse-loading' }, 'Loading…');
      wait.setAttribute('role', 'status');
      shell.appendChild(wait);
    } else {
      shell.appendChild(launchComposition(h.onAskLaunchModels !== undefined).dock);
    }
    root.appendChild(shell);
  }

  const s = shell!;
  (s.querySelector('[data-browse-path]') as HTMLElement).textContent = view.path;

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
    const line = el('div', { className: 'browse-error' }, view.error);
    line.setAttribute('data-browse-error', '');
    line.setAttribute('role', 'status');
    errorSlot.appendChild(line);
  }

  const noticeSlot = s.querySelector('.notice-slot') as HTMLElement;
  noticeSlot.replaceChildren();
  if (view.notice !== undefined) {
    const line = el('div', { className: 'browse-notice' }, view.notice);
    line.setAttribute('data-browse-notice', '');
    line.setAttribute('role', 'status');
    noticeSlot.appendChild(line);
  }

  // This counts the current folder, unlike each child entry's `sessions`.
  // Refresh because another device may launch without navigation on this one.
  const hereSessions = view.here_sessions ?? 0;
  const occupiedWorkspace = view.occupied_workspace ?? hereSessions > 0;

  const bannerSlot = s.querySelector('.banner-slot') as HTMLElement;
  bannerSlot.replaceChildren();
  if (!loading && occupiedWorkspace) {
    const banner = el('div', { className: 'banner is-warn' });
    banner.setAttribute('data-occupied-warning', '');
    banner.setAttribute('role', 'status');
    const main = el('div', { className: 'b-main' });
    // Keep the warning italic and on its own line for phone readability,
    // as requested by the operator.
    main.appendChild(el('em', {}, 'This workspace already has a resident.'));
    banner.appendChild(main);
    // Offer navigation to session controls only when the resident id is known.
    if (view.occupant !== undefined) {
      // Use the banner action class. A full-width flex sibling squeezed the
      // sentence to a measured 536px height and pushed the listing offscreen.
      const open = el('button', { className: 'b-act' }, 'Open it');
      open.setAttribute('data-open-occupant', '');
      open.onclick = () => h.onOpenModel(view.occupant!);
      banner.appendChild(open);
    }
    bannerSlot.appendChild(banner);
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
    const helpButton = s.querySelector('[data-launch-help]') as HTMLButtonElement;
    const helpContent = s.querySelector('[data-launch-help-content]') as HTMLElement;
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
      helpContent.hidden = true;
      helpButton.setAttribute('aria-expanded', 'false');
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
      createBtn.disabled = !canCreate();
    };
    const judgeResident = () => {
      // Predict using all known resident names and the new folder name when
      // supplied, otherwise the current folder. Do not send the prediction:
      // the server chooses the authoritative name when launch omits one.
      const newFolder = nameInput.value.trim();
      const predicted = predictDefaultName(newFolder !== '' ? newFolder : folderBasename(view.path), residentNames);
      residentInput.placeholder = predicted ?? '';
      const { ok, hint: msg } = validateResidentName(residentInput.value, residentNames);
      const untouched = residentInput.value.trim() === '';
      residentHint.textContent = untouched && predicted !== undefined
        ? `Leave empty to use “${predicted}”.` : msg;
      residentHint.className = `hint${untouched || ok ? '' : ' is-halt'}`;
      const chosen = selectedHarness();
      const harnessHint = s.querySelector('[data-launch-harness-hint]') as HTMLElement;
      harnessHint.textContent = !chosen ? 'Choose a harness.' : '';
      harnessHint.className = 'hint';
      launchHere.disabled = !canLaunchHere();
      createBtn.disabled = !canCreate();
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
    helpButton.onclick = () => {
      const expanded = helpButton.getAttribute('aria-expanded') !== 'true';
      helpButton.setAttribute('aria-expanded', String(expanded));
      helpContent.hidden = !expanded;
    };
    drawModels();
    judgeFolder();
    judgeResident();
    launchHere.onclick = () => {
      if (launchHere.disabled) return;
      const harness = selectedHarness();
      if (!harness) return;
      const name = residentInput.value.trim();
      const coordinator = coordinatorInput.checked;
      const on = launchOn();
      if (on === null) return;
      h.onLaunch(view.path, false, harness, name, coordinator, ...(on ? [on] : []));
    };
    createBtn.onclick = () => {
      if (createBtn.disabled) return;
      const harness = selectedHarness();
      if (!harness) return;
      const on = launchOn();
      if (on === null) return;
      h.onLaunch(childPath(view.path, nameInput.value.trim()), true,
        harness, residentInput.value.trim(), coordinatorInput.checked, ...(on ? [on] : []));
    };
  }
}
