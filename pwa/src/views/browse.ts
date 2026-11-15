import { el, relativeTime } from './parts.js';
import type { Handlers, BrowseView, Harness, LaunchModelsView, LaunchOn, LaunchRow, Provider } from './types.js';
import { mountWheel, type Wheel } from './model-wheel.js';
import { openingId, orderWheel } from '../model/launch-models.js';
import { folderBasename, predictDefaultName } from '../model/default-name.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** A minimal inline icon, built with the SVG namespace directly — `el()`
 *  cannot be used here because `document.createElement` on an SVG tag name
 *  produces an unknown HTML element rather than a real, rendering one. */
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

/** Joins a listed name onto the path it was listed under. The control plane
 *  re-validates whatever this produces, so a malformed join is a refusal
 *  rather than a way out of the root. */
function childPath(path: string, name: string): string {
  return path.endsWith('/') ? `${path}${name}` : `${path}/${name}`;
}

/** The trail from the browse root down to `path`, each crumb carrying the
 *  absolute path it navigates to.
 *
 *  The root is labelled `~` rather than its real path: it is the operator's
 *  own home on their own server, and the full path is already shown beneath.
 *  A path that does not sit under the root yields a single crumb for itself —
 *  the server decides what is reachable, and the view never computes it.
 */
export function crumbsFor(path: string, root: string): { label: string; path: string }[] {
  // A root of exactly '/' is kept as-is; anything else has its trailing
  // slash(es) stripped before use. Joining below assumes a bare root has
  // none to begin with — feeding it '/' unstripped produced '//home',
  // '//home/op', … for every crumb, which is currently invisible only
  // because the server's own path resolution normalises repeated
  // separators before it ever reaches the filesystem. That is an accident
  // on the other end of the wire, not a guarantee this file gets to lean on.
  const trimmedRoot = root === '/' ? '/' : root.replace(/\/+$/, '');
  // Segment-wise, because `/home/opatt` shares a character prefix with
  // `/home/op` and is not inside it. The containment that matters is
  // decided in Rust; this one decides only what the trail says, and a trail
  // that lies about where you are is worth the three lines.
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

/** One child directory, as a stretched hit target rather than a bare button:
 *  `data-launch-here` already needs the row's own container to carry
 *  `data-dir`/`data-occupied`, and a `<button>` cannot contain another
 *  `<button>` without the browser splitting the DOM apart around it. */
function dirRow(
  path: string, e: { name: string; sessions: number; modified: number }, now: number,
  onBrowse: (path: string) => void,
): HTMLElement {
  const row = el('div', { className: 'dirrow' });
  row.setAttribute('data-dir', e.name);
  if (e.sessions > 0) row.setAttribute('data-occupied', '');

  // Occupied rows still descend: a directory whose resident is running is a
  // place to navigate through, and the launch itself is what refuses.
  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `Open ${e.name}`);
  hit.onclick = () => onBrowse(childPath(path, e.name));
  row.appendChild(hit);

  row.appendChild(folderIcon());

  const main = el('div', { className: 'main' });
  main.appendChild(el('div', { className: 'name' }, e.name));

  const meta = el('div', { className: 'meta' });
  // Assembled as parts joined by a separator, rather than a fixed two-slot
  // layout, because either can be absent: `modified` is 0 when the server
  // could not stat the directory (a symlink to nowhere, a permission
  // problem), and reporting a confident "19675 days ago" for that is worse
  // than saying nothing.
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

/** Whether a typed folder name can be created here, and what to tell the
 *  operator when it cannot.
 *
 *  This is not a security check and it is not the containment boundary —
 *  `crates/tunel-cp/src/browse.rs` remains the single interpreter of any
 *  device-supplied path, and the control plane re-validates whatever this
 *  produces. It exists because an empty or already-taken name previously
 *  reached `if (!name) return;` and did nothing at all: no error, no motion,
 *  nothing to diagnose. A refusal the operator can read is the whole point.
 */
export function validateFolderName(name: string, taken: string[]): { ok: boolean; hint: string } {
  const n = name.trim();
  if (n === '') return { ok: false, hint: 'Enter a folder name to create one.' };
  if (n === '.' || n === '..') return { ok: false, hint: 'Pick a name, not a path.' };
  if (n.includes('/')) return { ok: false, hint: 'A folder name can’t contain “/”.' };
  if (taken.includes(n)) return { ok: false, hint: `“${n}” already exists here. Pick another name.` };
  return { ok: true, hint: '' };
}

/** The same resident-name ceiling enforced by the control plane. */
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

/** Fast feedback mirroring the control plane's trim, length, and global-name
 *  uniqueness checks. The signed launch remains subject to server validation.
 *  A blank name is no name — the server names that launch after its folder —
 *  so it is valid here and carries no hint of its own. */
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

/** Full harness labels for the launch radio group. Every row opens a model
 *  wheel; the Ollama row runs Codex on a model Ollama serves. */
const HARNESS_CHOICES: { harness: Harness; provider?: Provider; label: string }[] = [
  { harness: 'claude-code', label: 'Claude Code' },
  { harness: 'codex', label: 'Codex' },
  { harness: 'codex', provider: 'ollama', label: 'Ollama' },
];

/** What the Ollama row says in place of a list it cannot offer. */
export const OLLAMA_UNREACHABLE = 'Ollama is not answering on this computer.';
export const OLLAMA_EMPTY = 'Ollama has no models yet. Pull one on this computer first.';

const sameRow = (a: LaunchRow, b: LaunchRow): boolean =>
  a.harness === b.harness && a.provider === b.provider;

/** The wheel mounted in each models slot, kept across renders so a redraw
 *  with the same answer patches it rather than rebuilding it under a finger. */
const wheels = new WeakMap<HTMLElement, Wheel>();

/** Draws the chosen row's models into its slot, and returns the wheel on
 *  screen, if one is. A view for another row is not drawn: until this row's
 *  arrives the slot reads as still asking. The wheel is mounted once per ask
 *  (choosing a row empties the slot first) and only patched after that, so a
 *  heartbeat redraw keeps its node and its scroll position. The slot is in
 *  the document and shown when the wheel is mounted, which `mountWheel`'s
 *  centring needs: an engine ignores `scrollTop` on a node it has not laid
 *  out. */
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
  // Claude Code and Codex with nothing to offer draw nothing: their launch
  // still goes, on the harness's own default.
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

/** One launch form keeps required choices, consequences, and final actions in
 *  the same visible flow. Optional capability detail is the only disclosure. */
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

  // Optional: left empty, the launch carries no name and the server gives it
  // the folder's. The placeholder, set per render, says which name that is.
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
    // A screen with no way to ask Ollama draws no row that would need it.
    if (provider !== undefined && !asks) continue;
    const choice = el('label', { className: 'launch-harness-choice' });
    const input = el('input') as HTMLInputElement;
    input.type = 'radio';
    input.name = 'launch-harness';
    input.value = harness;
    // The Ollama row's own word, so `[data-harness="codex"]` names exactly
    // one row. Its value is still the harness the launch signs.
    input.setAttribute('data-harness', provider === undefined ? harness : `${harness}-${provider}`);
    if (provider !== undefined) input.setAttribute('data-provider', provider);
    // The input keeps its 44px box, made transparent over a small drawn ring,
    // so the tap area and keyboard focus are the native control's own.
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
  // The chosen row's models: a wheel, or what stands in for one.
  const modelsSlot = el('div', { className: 'launch-models-slot' });
  modelsSlot.setAttribute('data-launch-models-slot', '');
  dock.appendChild(modelsSlot);

  const coordinatorLabel = el('label', { className: 'launch-coordinator' });
  const coordinatorInput = el('input') as HTMLInputElement;
  coordinatorInput.type = 'checkbox';
  coordinatorInput.setAttribute('data-coordinator', '');
  // The landing's edit-mode checkbox, reused: a transparent 44px input over
  // a drawn box.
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
  // '' is the placeholder app.ts sets in onOpenBrowser before the server's
  // first listing has come back — it does not name the root or anywhere else
  // yet. A tap on "Launch here" against it would ask to launch an empty path,
  // which every caller down to the wire refuses ("a launch must name a
  // directory"); offering that control before there is a real path to launch
  // into would only earn the user that confusing refusal.
  const loading = view.path === '';

  // Reuse the shell rather than rebuilding it. The control plane sends a
  // heartbeat every few seconds and `app.ts` re-renders on every frame, so
  // this function runs constantly while the user is standing still — and
  // destroying a focused input is what dismisses the keyboard on iOS, mid-word,
  // losing whatever had been typed. `renderModelDetail` guards its chat input
  // the same way and for the same reason.
  //
  // The one thing worth rebuilding for is crossing the loading boundary, since
  // the launch controls exist on one side of it and not the other. That happens
  // once, before anything can have been typed.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-browser-shell') === null
    || shell.getAttribute('data-loading') !== String(loading);

  if (fresh) {
    root.replaceChildren();
    shell = el('div');
    shell.setAttribute('data-browser-shell', '');
    shell.setAttribute('data-loading', String(loading));

    const back = el('button', { className: 'back-btn' }, '‹ Workspaces');
    back.setAttribute('data-close-browser', '');
    shell.appendChild(back);

    // The crumb trail and the full path both change on every listing, so
    // both live in slots refreshed below rather than being built once here —
    // rebuilding the shell for them would be the same iOS keyboard bug this
    // function exists to avoid, just moved from the chat input to the
    // new-directory one.
    shell.appendChild(el('div', { className: 'crumbs-slot' }));

    const here = el('div', { className: 'browse-path' });
    here.setAttribute('data-browse-path', '');
    shell.appendChild(here);

    // Slots refreshed below, so what changes can change without taking the
    // input with it.
    shell.appendChild(el('div', { className: 'error-slot' }));
    shell.appendChild(el('div', { className: 'notice-slot' }));
    shell.appendChild(el('div', { className: 'banner-slot' }));
    shell.appendChild(el('div', { className: 'entries-slot' }));

    if (loading) {
      const wait = el('div', { className: 'browse-loading' }, 'Loading…');
      wait.setAttribute('role', 'status');
      shell.appendChild(wait);
    } else {
      // Inputs and choices remain mounted across live listing refreshes, so a
      // heartbeat cannot dismiss the keyboard or erase an in-progress choice.
      shell.appendChild(launchComposition(h.onAskLaunchModels !== undefined).dock);
    }
    root.appendChild(shell);
  }

  const s = shell!;
  (s.querySelector('[data-browse-path]') as HTMLElement).textContent = view.path;

  const crumbsSlot = s.querySelector('.crumbs-slot') as HTMLElement;
  crumbsSlot.replaceChildren();
  if (!loading) {
    // Absent until the server has said where the root turned out to be; '/'
    // is a safe stand-in for a trail that has not been told its own top yet.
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
        // The crumb for where the user already is does not re-navigate —
        // tapping it should do nothing, not re-fetch the current listing.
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

  // How many residents are already in the folder being shown right now —
  // distinct from `sessions` on each entry, which counts a *child*. Read
  // fresh every render rather than baked into the shell, since another
  // device can start a session here while this one sits on the same listing.
  const hereSessions = view.here_sessions ?? 0;
  const occupiedWorkspace = view.occupied_workspace ?? hereSessions > 0;

  const bannerSlot = s.querySelector('.banner-slot') as HTMLElement;
  bannerSlot.replaceChildren();
  if (!loading && occupiedWorkspace) {
    const banner = el('div', { className: 'banner is-warn' });
    banner.setAttribute('data-occupied-warning', '');
    banner.setAttribute('role', 'status');
    const main = el('div', { className: 'b-main' });
    // Italic rather than bold, and the consequence on its own line: read on a
    // phone, a bold clause with the next sentence running straight on from it
    // is one dense block. The operator asked for both.
    main.appendChild(el('em', {}, 'This workspace already has a resident.'));
    banner.appendChild(main);
    // Opening the resident is the only way to reach its session controls from
    // here, so the banner's action is navigation. Absent when the app cannot
    // name the resident holding the folder: a button that opens nothing is
    // worse than a sentence.
    if (view.occupant !== undefined) {
      // `b-act`, not the full-width `btn`: a banner's action sits beside its
      // text. A `btn--wide` here is `width:100%`, and as a flex sibling it
      // claims the whole row, squeezing the sentence into a column narrow
      // enough to wrap to five hundred pixels of height and shove the listing
      // off the screen. Measured at 536px before this.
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

  // Re-pointed every render, by assignment rather than addEventListener: a
  // reused shell must not keep a handler aimed at a directory the user has
  // since navigated away from, nor accumulate one per render.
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
    // What this render knows of the chosen row's models. A handler choosing a
    // row moves it to `asking` at once, so the rest of that handler never
    // draws or judges by the answer to the previous ask.
    let modelsView = view.launchModels;
    let wheel: Wheel | undefined;
    const rowView = (): LaunchModelsView | undefined => {
      const row = selectedRow();
      return row !== undefined && modelsView !== undefined && sameRow(modelsView.row, row) ? modelsView : undefined;
    };
    // What the launch carries beyond the harness, read from the wheel at the
    // moment it is asked so a tap mid-turn sends the row in the band. `null`
    // when the Ollama row has no model to run: that launch cannot go. Claude
    // Code and Codex with no wheel carry no model, the harness's own default.
    const launchOn = (): LaunchOn | undefined | null => {
      const row = selectedRow();
      if (row === undefined) return undefined;
      const id = wheel?.centredId();
      if (row.provider !== undefined) return id === undefined ? null : { provider: row.provider, harnessModel: id };
      return id === undefined ? undefined : { harnessModel: id };
    };
    // The Ollama row with nothing to offer has no launch at all.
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
      // Nothing typed yet is not a refusal — it is the default instruction,
      // and colouring it halt would read as an error before anyone has done
      // anything. Invalid values get the halt colour; a valid name is already
      // visible in the field and needs no success caption or extra row.
      const untouched = nameInput.value.trim() === '';
      hint.className = `hint${untouched || ok ? '' : ' is-halt'}`;
      createBtn.disabled = !canCreate();
    };
    const judgeResident = () => {
      // What an empty field will be called: a prediction by the server's own
      // rule against every name this phone knows, never sent — the launch
      // carries no name and the server's answer is the truth. Create & launch
      // is named after the folder it creates, so a typed folder name is what
      // the prediction follows; otherwise it is the folder being shown.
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
        // Asked each time a row is chosen, so the list is as it stands now.
        // The previous answer is dropped with the old drawing, and the wheel
        // for this ask is mounted fresh when its answer arrives.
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
