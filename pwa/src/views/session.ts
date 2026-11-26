import { backBracket, backLabel, basename, el, residentDisplayName } from './parts.js';
import type { Handlers } from './types.js';
import {
  stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon,
  stoppedDivider,
} from './session-status.js';
import { refreshTail, isThinkingNow } from './session-tail.js';
import { DEFAULT_DISPLAY_PREFS } from '../store.js';
import { MEDIA_SETTLED_EVENT } from '../audio-capture.js';
import {
  composer, refreshSendState, restoreUndeliveredDraft, refreshStopSlot, refreshResumeSlot, refreshActionSlot,
  applyMode, refreshStatePill, refreshSessionContext, fitComposer,
} from './session-shell.js';
import { pathIcon } from './session-parts.js';
import { FOLDER_STROKE, FOLDER_VIEWBOX, contextGauge, folderBoxPx } from './gauge.js';
import { renderCompactSheet } from './compact-sheet.js';
import { renderModelSheet } from './model-sheet.js';
import { forgetDismissible, renderForgetConfirmation, renderForgetStatus } from './list.js';
import {
  captureBulkSelectionFocus, renderBulkRemovalControls, renderBulkSelectionControl,
} from './bulk-removal.js';
import { STATUS_PHRASE, statusDot, statusLabel, spawnedName } from './status-dot.js';
import type { SessionState } from './session-parts.js';
import { byRecency, unidentifiedChildId } from '../model/workspaces.js';
import { FOUND_HINT, FOUND_LABEL } from '../model/found-words.js';
import type { ActivityRow } from '../model/types.js';
// Preserve the public status exports while keeping their implementation in
// `session-status.ts`.
export { isDefiniteResumeRefusal } from './session-status.js';
export { stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon, stoppedDivider };
// Preserve imports used by callers and tests after separating the row and
// icon implementations into `session-parts.ts`.
export { COMPOSER_MAX_ROWS, GAP_PAGE, traceRow, chatFailureRow, pathIcon, crossIcon, sendIcon } from './session-parts.js';
export type { SessionState, SessionMode, TraceContext } from './session-parts.js';

/** Gears refresh independently of the tail's redraw plan. Reserve their strip
 * while animation is enabled so showing or hiding them does not move the
 * conversation. */
function refreshThinking(shell: HTMLElement, modelId: string, state: SessionState): void {
  const on = (state.display ?? DEFAULT_DISPLAY_PREFS).thinkingAnimation;
  shell.toggleAttribute('data-thinking-strip', on);
  const gears = shell.querySelector('.composer [data-thinking]') as HTMLElement | null;
  if (gears) gears.hidden = !(on && isThinkingNow(modelId, state));
}

/** Session removal uses the app's removal eligibility and list projection.
 * Preserve action and sheet nodes across unrelated trace renders so an open
 * confirmation retains focus. */
function refreshSessionRemoval(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const top = shell.querySelector('[data-session-top]') as HTMLElement | null;
  const slot = shell.querySelector('[data-session-remove-slot]') as HTMLElement | null;
  if (!top || !slot) return;

  const row = state.row?.id === modelId ? state.row : null;
  const eligible = state.canRemove === true && row !== null && state.removal !== undefined;
  let action = top.querySelector('[data-session-remove]') as HTMLButtonElement | null;
  if (eligible && row) {
    if (!action) {
      action = el('button', { className: 'btn btn--sm session-remove-action' }, 'Remove') as HTMLButtonElement;
      action.setAttribute('data-session-remove', modelId);
      action.addEventListener('click', () => h.onConfirmForget(modelId));
      top.appendChild(action);
    }
    const name = residentDisplayName(row);
    action.setAttribute('aria-label', `Remove ${name}`);
    action.title = `Remove ${name}`;
    action.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
      + 'flex:none;min-width:44px;min-height:44px;padding:0 10px;';
  } else {
    action?.remove();
  }

  const removal = state.removal;
  const confirming = eligible && removal?.confirming === modelId;
  if (!confirming || !row || !removal) {
    const forget = removal?.forget?.modelId === modelId ? removal.forget : undefined;
    if (!forget) {
      slot.replaceChildren();
      return;
    }
    const key = JSON.stringify([
      'outcome', modelId, row?.dir ?? state.dir ?? null,
      forget.state, forget.result ?? null, forget.repeat ?? null,
    ]);
    const existing = slot.firstElementChild as HTMLElement | null;
    if (existing?.getAttribute('data-removal-key') === key) return;
    const feedback = renderForgetStatus(forget,
      residentDisplayName(row ?? { id: modelId, dir: state.dir }));
    feedback.setAttribute('data-session-forget', '');
    feedback.setAttribute('data-removal-key', key);
    const shown = forgetDismissible(forget, feedback);
    if (shown) slot.replaceChildren(shown);
    else slot.replaceChildren();
    return;
  }

  const forget = removal.forget?.modelId === modelId ? removal.forget : undefined;
  const key = JSON.stringify([
    modelId, row.dir ?? null,
    forget?.state ?? null, forget?.result ?? null, forget?.repeat ?? null,
    removal.finishedRemovalCount ?? null,
  ]);
  const existing = slot.firstElementChild as HTMLElement | null;
  if (existing?.getAttribute('data-removal-key') === key) return;

  const confirmation = renderForgetConfirmation(row, h, forget, removal.finishedRemovalCount ?? 0);
  confirmation.setAttribute('data-session-remove-confirmation', '');
  confirmation.setAttribute('data-removal-key', key);
  slot.replaceChildren(confirmation);
}

/** A viewport loss above this threshold counts as bottom coverage. The
 * threshold exceeds browser-chrome changes (a URL bar is well under half of
 * it) but is below phone keyboard heights (the smallest iPhone keyboard is
 * around 216pt).
 *
 * Exclude pinch zoom by multiplying visual height by scale in the
 * comparison. Zoom divides CSS-pixel height without covering the home
 * indicator. */
const KEYBOARD_MIN_PX = 150;

/** Key listener cleanup by root so multiple rendered roots cannot detach each
 * other's listeners. Weak keys do not retain unused roots. */
const columnLock = new WeakMap<HTMLElement, () => void>();

/** The viewport lock is reapplied for this many animation frames after a nudge.
 * See `lockColumnToVisualViewport`. */
export const RELOCK_FRAMES = 4;

const DOCUMENT_NUDGES = ['focusin', 'focusout', 'visibilitychange'] as const;
const WINDOW_NUDGES = ['pageshow', 'scroll', MEDIA_SETTLED_EVENT] as const;

/** Size and position the fixed column from visual viewport height and offset.
 * Let the trace pane's `flex:1` consume the space left by headers, slots,
 * composer and sliders. Script-calculated fractions or measured remainders
 * failed on a phone despite passing the gates.
 *
 * On iOS the keyboard shrinks the visual viewport without changing `vh` or
 * the layout viewport. Focus scrolling moves an in-flow column off the top.
 * Fixing the column prevents document scrolling from carrying it away, while
 * `translateY` follows visual-viewport panning relative to the layout
 * viewport. Listen to visual `scroll` as well as `resize`: a pan or pinch
 * can change offset without changing height. Retain window `resize` for
 * layout-only changes.
 *
 * Keep a bottom-pinned reader at the newest records when the keyboard
 * reduces the pane height. Write styles only when height or offset changes,
 * without rounding. Redundant writes relayout during gestures. With the
 * previous sizer, a redundant write delayed the start of keyboard scrolling
 * by about 300ms. */
function lockColumnToVisualViewport(column: HTMLElement): () => void {
  const vv = window.visualViewport;
  if (!vv) return () => {};

  let wrote = '';
  let frame = 0;
  let framesLeft = 0;
  const release = (): void => {
    vv.removeEventListener('resize', apply);
    vv.removeEventListener('scroll', apply);
    window.removeEventListener('resize', apply);
    for (const type of DOCUMENT_NUDGES) document.removeEventListener(type, kick);
    for (const type of WINDOW_NUDGES) window.removeEventListener(type, kick);
    if (frame !== 0) cancelAnimationFrame(frame);
    frame = 0;
  };
  // Reread the viewport after focus, visibility, page, window-scroll and
  // media-settled events. A microphone permission sheet left the phone's
  // column at keyboard height and offset until another read. Missing
  // viewport events are inferred from that symptom. WebKit at iPhone metrics
  // reproduced the failure by restoring viewport values without dispatching
  // an event.
  //
  // Read immediately and for `RELOCK_FRAMES` afterward because viewport
  // values can update one or two frames after the event. Unchanged values
  // cause no writes.
  function kick(): void {
    if (window.scrollY !== 0) window.scrollTo(0, 0);
    apply();
    if (!column.isConnected) return;
    framesLeft = RELOCK_FRAMES;
    if (frame === 0 && framesLeft > 0) frame = requestAnimationFrame(again);
  }
  function again(): void {
    frame = 0;
    apply();
    framesLeft -= 1;
    if (framesLeft > 0 && column.isConnected) frame = requestAnimationFrame(again);
  }
  function apply(): void {
    // Other screens can detach the column without calling this cleanup.
    // Release on the next viewport event rather than requiring every
    // renderer to track these listeners. Until then, the listener can retain
    // the detached subtree.
    if (!column.isConnected) { release(); return; }
    const h = vv!.height;
    const y = vv!.offsetTop;
    const key = `${h}:${y}`;
    if (h <= 0 || key === wrote) return;
    wrote = key;
    const tail = column.querySelector<HTMLElement>('.trace-tail');
    // Measure bottom pinning before relayout, using the same 8px tolerance
    // as `refreshTail`.
    const atBottom = tail !== null && tail.scrollHeight - tail.scrollTop - tail.clientHeight < 8;
    column.style.height = `${h}px`;
    column.style.transform = y === 0 ? '' : `translateY(${y}px)`;
    // Remove home-indicator clearance when the keyboard covers the bottom.
    // The constant safe-area inset otherwise reserves 34px below the Stop
    // slider, plus the slot's 12px, producing a grey band above the keys on
    // a phone.
    //
    // Use a threshold because browser chrome also moves the visual viewport.
    // Multiply height by scale to exclude pinch zoom. Compare with
    // `documentElement.clientHeight`: iOS `window.innerHeight` follows
    // visual height under zoom and some keyboards, making the difference
    // zero while the keyboard is visible.
    const covered = document.documentElement.clientHeight - h * (vv!.scale || 1) > KEYBOARD_MIN_PX;
    column.toggleAttribute('data-bottom-covered', covered);
    if (tail && atBottom) tail.scrollTop = tail.scrollHeight;
  }
  vv.addEventListener('resize', apply, { passive: true });
  vv.addEventListener('scroll', apply, { passive: true });
  window.addEventListener('resize', apply, { passive: true });
  for (const type of DOCUMENT_NUDGES) document.addEventListener(type, kick, { passive: true });
  for (const type of WINDOW_NUDGES) window.addEventListener(type, kick, { passive: true });
  apply();
  return release;
}

/** Keep this path identical to the browse directory glyph so the header and
 * listing use the same folder shape. */
const FOLDER_D = 'M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z';

/** Open files relative to this resident's working directory. Omit the button
 * when `onOpenFiles` is absent, rather than exposing an inert control.
 *
 * Use a real button so `assertTargets` measures it. Keep the 44px target
 * geometry inline so target size does not depend on a matching cached
 * stylesheet. The CSP permits inline styles. The button's `flex:none`
 * prevents long titles from shrinking its target below 44px or pushing it
 * off-screen. The gauge supplies `margin-left:auto` before Files, and the
 * `min-width:0` title ellipsises as the header narrows. */
function filesButton(modelId: string, h: Handlers): HTMLElement | null {
  if (!h.onOpenFiles) return null;
  const btn = el('button', { className: 'files-btn' });
  // Expose the button's session identity to DOM inspection.
  btn.setAttribute('data-open-files', modelId);
  // Name the icon-only control for assistive technology.
  btn.setAttribute('aria-label', 'Files');
  btn.title = 'Files';
  btn.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
    + 'flex:none;width:44px;height:44px;border-radius:11px;'
    + 'margin-right:6px;color:var(--accent);';
  // Size the folder outline to 95% of the adjacent gauge ring's height. The
  // path occupies only 13.5 of 24 vertical units: a 20px box drew an 11px
  // folder beside a 31px ring. Crop to the outline and derive size from the
  // ring in `gauge.ts`. The gauge, first in this pair, provides the
  // automatic left margin.
  const { width, height } = folderBoxPx();
  const glyph = pathIcon([FOLDER_D]);
  glyph.setAttribute('viewBox', FOLDER_VIEWBOX);
  glyph.setAttribute('width', width.toFixed(2));
  glyph.setAttribute('height', height.toFixed(2));
  glyph.setAttribute('stroke-width', String(FOLDER_STROKE));
  glyph.setAttribute('data-folder-ink', '');
  glyph.style.width = `${width.toFixed(2)}px`;
  glyph.style.height = `${height.toFixed(2)}px`;
  btn.appendChild(glyph);
  btn.addEventListener('click', () => h.onOpenFiles!(modelId));
  return btn;
}

function refreshFilesButton(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const actions = shell.querySelector('[data-session-trailing-actions]') as HTMLElement | null;
  if (!actions) return;
  const existing = actions.querySelector('[data-open-files]');
  const allowed = h.onOpenFiles !== undefined
    && (state.native === undefined || state.native.controls.fileRoot);
  if (!allowed) { existing?.remove(); return; }
  if (!existing) {
    const button = filesButton(modelId, h);
    if (button) actions.appendChild(button);
  }
}

/** Reopen the last file opened from this resident. Hidden until
 * `h.lastFile` names one and `h.onOpenLastFile` exists. */
function lastFileButton(modelId: string, name: string, h: Handlers): HTMLElement {
  const btn = el('button', { className: 'files-btn' });
  btn.setAttribute('data-open-last-file', modelId);
  btn.setAttribute('aria-label', `Open ${name} again`);
  btn.title = `Open ${name} again`;
  btn.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
    + 'flex:none;width:44px;height:44px;border-radius:11px;'
    + 'margin-right:6px;color:var(--accent);';
  btn.appendChild(backBracket('right'));
  btn.addEventListener('click', () => h.onOpenLastFile?.(modelId));
  return btn;
}

function refreshLastFileButton(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const actions = shell.querySelector('[data-session-trailing-actions]') as HTMLElement | null;
  if (!actions) return;
  const existing = actions.querySelector('[data-open-last-file]') as HTMLElement | null;
  const files = actions.querySelector('[data-open-files]');
  const allowed = h.lastFile !== undefined && h.onOpenLastFile !== undefined && files !== null
    && (state.native === undefined || state.native.controls.fileRoot);
  if (!allowed) { existing?.remove(); return; }
  const name = h.lastFile!.slice(h.lastFile!.lastIndexOf('/') + 1);
  if (existing && existing.getAttribute('aria-label') === `Open ${name} again`) return;
  existing?.remove();
  files!.after(lastFileButton(modelId, name, h));
}

/** The chevron points down while the bottom sheet is open so it
 * continues to indicate the sheet's location. */
const CHEVRON_D = 'M6 9.5l6 6 6-6';

/** Nest the model-picker button inside the heading. A heading inside a button
 * is invalid HTML. Replacing the heading with a button would also lose the
 * heading in the accessibility tree and the `.session-top h2` shrink and
 * ellipsis styles, while introducing default button styling.
 *
 * Set the 44px minimum inline so `assertTargets` measures a valid control
 * instead of a roughly 22px heading. Keep the chevron `flex:none` so long
 * text shrinks without hiding the affordance. The connected ellipsis rules
 * for both elements belong in `.session-top h2 .title-btn` in `app.css`.
 *
 * The callers leave a plain heading when model selection is unavailable. */
function addModelPickerButton(heading: HTMLElement, modelId: string, label: HTMLElement, h: Handlers): void {
  const btn = el('button', { className: 'title-btn' }) as HTMLButtonElement;
  btn.setAttribute('data-model-picker', modelId);
  // Expose the icon-only modal action to assistive technology.
  btn.setAttribute('aria-haspopup', 'dialog');
  btn.setAttribute('aria-label', 'Model');
  btn.style.cssText = 'display:inline-flex;align-items:center;gap:4px;'
    + 'min-width:0;max-width:100%;min-height:44px;';
  const chev = pathIcon([CHEVRON_D]);
  chev.setAttribute('data-title-chevron', '');
  (chev as unknown as HTMLElement).style.flex = 'none';
  btn.append(label, chev);
  btn.addEventListener('click', () => h.onOpenModelPicker?.(modelId));
  heading.appendChild(btn);
}

function canSelectNativeModel(state: SessionState): boolean {
  return state.native === undefined || state.native.controls.modelSelection;
}

function sessionTitle(modelId: string, state: SessionState, h: Handlers): HTMLElement {
  const heading = el('h2');
  // Use a stable text element with or without a picker. The folder name can
  // arrive in an activity row after shell construction.
  const label = el('span', { className: 'title-text' });
  label.setAttribute('data-session-title', '');
  if (!h.onOpenModelPicker || !canSelectNativeModel(state)) {
    heading.appendChild(label);
    return heading;
  }
  addModelPickerButton(heading, modelId, label, h);
  return heading;
}

/** Patch title text without replacing a control during an active tap. Prefer
 * the projected title, falling back to the folder basename or resident id as
 * on the list. Activity rows can supply the directory after shell creation. */
function refreshSessionTitle(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const label = shell.querySelector('[data-session-title]') as HTMLElement | null;
  if (!label) return;
  const text = state.title ?? basename(state.dir, modelId);
  if (label.textContent !== text) label.textContent = text;
  const heading = label.closest('h2');
  if (!heading) return;
  const button = heading.querySelector('[data-model-picker]');
  const allowed = h.onOpenModelPicker !== undefined && canSelectNativeModel(state);
  if (allowed && !button) {
    label.remove();
    addModelPickerButton(heading, modelId, label, h);
  } else if (!allowed && button) {
    button.replaceWith(label);
  }
}

/** Rebuild the small gauge button on each refresh. It contains no editable
 * field or disclosure state. Keep its header slot stable across trace
 * renders. */
function refreshContextGauge(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const slot = shell.querySelector('[data-context-slot]') as HTMLElement | null;
  if (!slot) return;
  if (!h.onOpenContext || (state.native !== undefined && !state.native.controls.contextUsage)) {
    slot.replaceChildren();
    return;
  }
  slot.replaceChildren(contextGauge(
    modelId, state.row, h.onOpenContext, state.native?.controls.compaction ?? true,
  ));
}

function refreshNativeReadOnly(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const slot = shell.querySelector('[data-native-read-only-slot]') as HTMLElement | null;
  if (!slot) return;
  const readOnly = state.native !== undefined && !state.native.controls.directInput;
  if (!readOnly) { slot.replaceChildren(); return; }
  const line = el('div', { className: 'native-read-only' },
    'No measured direct-input route. This native conversation is read-only.');
  line.setAttribute('data-native-read-only', '');
  // Neither measured harness route accepts direct sub-agent input. Offer a
  // draft in the parent's conversation for relay instead. Preserve the relay
  // button node across renders so an active tap is not interrupted.
  const relay = state.native?.owner && state.row && h.onAskParentRelay ? state.native.owner : null;
  const existing = slot.querySelector<HTMLButtonElement>('[data-ask-parent-relay]');
  if (!relay) { slot.replaceChildren(line); return; }
  const button = existing ?? (el('button', { className: 'btn btn--wide' }) as HTMLButtonElement);
  button.setAttribute('data-ask-parent-relay', '');
  button.textContent = 'Ask the parent to relay';
  button.setAttribute('aria-label', `Ask ${relay.name} to relay a message`);
  button.style.minHeight = '44px';
  button.onclick = () => h.onAskParentRelay?.(relay.id, modelId);
  slot.replaceChildren(line, button);
}

function refreshNativeScopeCopy(shell: HTMLElement, state: SessionState): void {
  const slot = shell.querySelector('[data-native-scope-copy]') as HTMLElement | null;
  if (!slot) return;
  const isOwnerUnitFiles = state.native?.executionScope === 'owner-unit'
    && state.native.controls.fileRoot;
  slot.textContent = isOwnerUnitFiles ? 'The files root belongs to the owning execution unit.' : '';
  slot.hidden = !isOwnerUnitFiles;
}

function refreshPaneSwitch(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const slot = shell.querySelector('[data-session-pane-switch]') as HTMLElement;
  slot.replaceChildren();
  if (!state.spawnedPaneAvailable || !h.onOpenSpawnedPane || !h.onShowConversationPane) {
    slot.hidden = true;
    return;
  }
  slot.hidden = false;
  slot.setAttribute('role', 'tablist');
  slot.setAttribute('aria-label', 'Resident views');
  for (const [pane, label] of [
    ['conversation', 'Conversation'], ['spawned', 'Spawned'],
  ] as const) {
    const button = el('button', { className: 'session-pane-tab' }, label) as HTMLButtonElement;
    button.setAttribute('data-session-pane', pane);
    button.setAttribute('role', 'tab');
    button.setAttribute('aria-selected', String((state.pane ?? 'conversation') === pane));
    button.setAttribute('aria-pressed', String((state.pane ?? 'conversation') === pane));
    button.style.minHeight = '44px';
    button.addEventListener('click', () => pane === 'spawned'
      ? h.onOpenSpawnedPane!(modelId) : h.onShowConversationPane!(modelId));
    slot.appendChild(button);
  }
}

function refreshSpawnedEditAction(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  let button = shell.querySelector('[data-spawned-edit]') as HTMLButtonElement | null;
  const inSpawnedPane = (state.pane ?? 'conversation') === 'spawned';
  const active = state.bulkRemoval?.active === true
    && state.bulkRemoval.scope?.kind === 'children'
    && state.bulkRemoval.scope.parentId === modelId;
  const confirming = active && state.bulkRemoval?.confirming === true;
  const visible = inSpawnedPane && state.spawnedPaneAvailable && !confirming;
  if (!visible) {
    button?.remove();
    return;
  }
  if (!button) {
    const actions = shell.querySelector('[data-session-trailing-actions]') as HTMLElement | null;
    if (!actions) return;
    button = el('button', { className: 'spawned-edit-button' }, 'Edit') as HTMLButtonElement;
    button.type = 'button';
    button.setAttribute('data-spawned-edit', '');
    button.style.cssText = 'flex:none;min-width:44px;height:44px;padding:0 5px;';
    const files = actions.querySelector('[data-open-files]');
    if (files) actions.insertBefore(button, files);
    else actions.appendChild(button);
  }
  button.setAttribute('data-edit-residents', '');
  if (active) {
    button.textContent = 'Done';
    button.setAttribute('data-bulk-done', '');
    button.setAttribute('aria-label', 'Done editing spawned residents');
    button.onclick = () => h.onBulkExit?.();
  } else {
    button.removeAttribute('data-bulk-done');
    button.textContent = 'Edit';
    button.setAttribute('aria-label', 'Edit spawned residents');
    button.onclick = () => h.onBulkEdit?.({ kind: 'children', parentId: modelId });
  }
  button.disabled = h.onBulkEdit === undefined && !active;
}

function refreshSpawnedPane(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const pane = shell.querySelector('[data-spawned-pane]') as HTMLElement;
  const restoreBulkFocus = captureBulkSelectionFocus(pane);
  pane.replaceChildren();
  const inSpawnedPane = (state.pane ?? 'conversation') === 'spawned';
  pane.hidden = !inSpawnedPane;
  if (!inSpawnedPane) return;

  const spawned = state.spawnedPane;
  const gap = spawned?.gap;
  if (gap && gap.count > 0) {
    const marker = el('div', { className: 'gapmark native-gap' });
    marker.setAttribute('data-native-gap', '');
    marker.appendChild(el('span', { className: 'rule' }));
    const load = el('button', {}, `Show ${gap.count} earlier`) as HTMLButtonElement;
    load.setAttribute('data-expand-native-gap', '');
    load.style.minHeight = '44px';
    load.addEventListener('click', () => h.onExpandGap(`native-unattributed/${modelId}`));
    marker.appendChild(load);
    marker.appendChild(el('span', { className: 'rule' }));
    pane.appendChild(marker);
  }

  const children = el('section', { className: 'spawned-child-section' });
  children.setAttribute('aria-label', 'Immediate spawned sub-agents');
  const heading = el('div', { className: 'spawned-child-heading' });
  heading.appendChild(el('h3', {}, 'Spawned'));
  const allRows = state.allModels ?? spawned?.children ?? [];
  const finished = spawned?.finished;
  const displayedChildren = [...(spawned?.children ?? []), ...(finished?.rows ?? [])];
  const scope = { kind: 'children' as const, parentId: modelId };
  const bulkControls = renderBulkRemovalControls(
    scope, displayedChildren, allRows, state.bulkRemoval, h, state.bulkConnected ?? true,
  );
  bulkControls.setAttribute('data-spawned-bulk', modelId);
  // Keep Edit/Done in the stable header. A second copy here would add a row
  // and duplicate the action.
  bulkControls.querySelector('[data-edit-residents]')?.remove();
  bulkControls.querySelector('[data-bulk-done]')?.remove();
  heading.appendChild(bulkControls);
  children.appendChild(heading);
  const selecting = state.bulkRemoval?.active === true
    && state.bulkRemoval.scope?.kind === 'children'
    && state.bulkRemoval.scope.parentId === modelId ? state.bulkRemoval : undefined;
  if (!spawned || (displayedChildren.length === 0 && !spawned.unidentified
    && (finished?.total ?? 0) === 0)) {
    children.appendChild(el('p', { className: 'hint' }, 'No spawned residents.'));
  } else {
    const list = el('div', { className: 'spawned-child-list' });
    // Sort spawned children by `last_activity` so the most recently active is easiest
    // to locate. Names and arrival order do not identify recent activity.
    for (const child of byRecency(spawned.children)) {
      if (child.origin === 'found') {
        list.appendChild(foundRow(modelId, child, selecting !== undefined, h));
        continue;
      }
      list.appendChild(spawnedResidentRow(modelId, child, scope, allRows, selecting, h));
    }
    if (spawned.unidentified) list.appendChild(unidentifiedRow(modelId, selecting !== undefined, h));
    for (const child of finished?.rows ?? []) {
      list.appendChild(spawnedResidentRow(modelId, child, scope, allRows, selecting, h));
    }
    if ((finished?.total ?? 0) > 0 && finished) {
      list.appendChild(finishedChildrenRow(modelId, finished, h));
    }
    children.appendChild(list);
  }
  pane.appendChild(children);
  restoreBulkFocus();
}

function spawnedResidentRow(
  modelId: string, child: ActivityRow, scope: { kind: 'children'; parentId: string },
  allRows: readonly ActivityRow[], selecting: NonNullable<SessionState['bulkRemoval']> | undefined,
  h: Handlers,
): HTMLElement {
  const item = el('article', { className: 'spawned-child' });
  item.setAttribute('data-spawned-child', child.id);
  item.setAttribute('aria-label', statusLabel(child));
  item.appendChild(statusDot(child));
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }) as HTMLButtonElement;
  if (child.execution_kind === 'native' && child.native_task_label) {
    open.appendChild(el('span', { className: 'spawned-task-label' }, child.native_task_label));
    if (child.name !== child.native_task_label) {
      open.appendChild(el('span', { className: 'spawned-nickname' }, child.name));
    }
  } else open.textContent = child.name;
  open.setAttribute('data-open-spawned-child', child.id);
  open.setAttribute('aria-label', `Open ${spawnedName(child)}`);
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenSpawnedChild?.(modelId, child.id));
  item.appendChild(open);
  if (selecting) item.appendChild(renderBulkSelectionControl(child, scope, allRows, selecting, h));
  const kind = child.execution_kind === 'native' ? 'Native task' : 'Independent child';
  const nativeState = child.execution_kind === 'native' ? child.native_state : undefined;
  item.appendChild(el('p', { className: 'hint' }, `${kind} · ${nativeState ?? child.state}`));
  return item;
}

function finishedChildrenRow(
  modelId: string, finished: NonNullable<NonNullable<SessionState['spawnedPane']>['finished']>,
  h: Handlers,
): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-finished-summary' });
  item.setAttribute('data-finished-children', modelId);
  const dot = el('span', { className: 'status-dot' });
  dot.setAttribute('aria-hidden', 'true');
  dot.style.visibility = 'hidden';
  item.appendChild(dot);
  const title = finished.failed > 0
    ? `${finished.total} finished, ${finished.failed} failed`
    : `${finished.total} finished`;
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }, title) as HTMLButtonElement;
  open.style.minHeight = '44px';
  const after = finished.next;
  open.disabled = h.onListFinishedChildren === undefined
    || (finished.phase === 'walking' && after === undefined);
  open.addEventListener('click', () => h.onListFinishedChildren?.(modelId, finished.topId, after));
  item.appendChild(open);
  const hint = finished.phase === 'idle' ? 'Tap to list them.'
    : after !== undefined ? `Showing ${finished.rows.length}. Tap for more.` : undefined;
  if (hint !== undefined) item.appendChild(el('p', { className: 'hint' }, hint));
  return item;
}

/** A discovered Claude Code process has a read-only conversation and no
 * removal selection: Tunel has no removable resident record for it. Use its
 * working-folder name when supplied. Omit a nickname that is only the
 * generated id. */
function foundRow(modelId: string, child: ActivityRow, selecting: boolean, h: Handlers): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-found' });
  item.setAttribute('data-spawned-child', child.id);
  item.setAttribute('data-spawned-found', '');
  const named = child.name !== child.id ? child.name : undefined;
  item.setAttribute('aria-label', named !== undefined ? `${FOUND_LABEL}: ${named}` : FOUND_LABEL);
  item.appendChild(statusDot(child));
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }) as HTMLButtonElement;
  open.appendChild(el('span', { className: 'spawned-task-label' }, FOUND_LABEL));
  if (named !== undefined) open.appendChild(el('span', { className: 'spawned-nickname' }, named));
  open.setAttribute('data-open-found', child.id);
  open.setAttribute('aria-label', named !== undefined ? `Open ${FOUND_LABEL} (${named})` : `Open ${FOUND_LABEL}`);
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenFoundProcess?.(modelId, child.id));
  item.appendChild(open);
  item.appendChild(el('p', { className: 'hint' }, FOUND_HINT));
  return item;
}

/** Group records without an attributed sub-agent in a read-only conversation.
 * Place the unidentified row after the current children because it has no
 * activity timestamp for recency sorting. Finished rows may follow it. */
function unidentifiedRow(modelId: string, selecting: boolean, h: Handlers): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-unidentified' });
  const id = unidentifiedChildId(modelId);
  item.setAttribute('data-spawned-child', id);
  item.setAttribute('data-spawned-unidentified', '');
  item.setAttribute('aria-label', 'Unidentified sub-agent');
  // Use unknown status: these records do not establish whether their source
  // is still running.
  const dot = el('span', { className: 'status-dot is-unknown' });
  dot.setAttribute('data-status-dot', 'unknown');
  dot.appendChild(el('span', { className: 'vh' }, STATUS_PHRASE.unknown));
  item.appendChild(dot);
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }, 'Unidentified sub-agent') as HTMLButtonElement;
  open.setAttribute('data-open-spawned-child', id);
  open.setAttribute('aria-label', 'Open Unidentified sub-agent');
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenSpawnedChild?.(modelId, id));
  item.appendChild(open);
  item.appendChild(el('p', { className: 'hint' }, 'Not matched to a sub-agent · read-only'));
  return item;
}


/** Conversation nodes remain mounted across pane switches to retain drafts,
 * focus and pending controls. Hide them and disable interaction while
 * Spawned is selected so its list does not overlay active parent controls. */
function refreshConversationRegions(shell: HTMLElement, inSpawnedPane: boolean): void {
  for (const selector of [
    '[data-context-slot]', '[data-session-remove]', '[data-session-remove-slot]',
    '[data-session-context]', '.state-slot', '.resume-slot',
    '.trace-tail', '[data-native-read-only-slot]', '.composer', '.action-slot', '.stop-slot',
  ]) {
    const node = shell.querySelector<HTMLElement>(selector);
    if (node) node.hidden = inSpawnedPane;
  }
  // Capability refresh already set this slot's hidden state. Hide it for
  // Spawned, but preserve that capability-derived state for Conversation.
  if (inSpawnedPane) {
    const nativeScope = shell.querySelector<HTMLElement>('[data-native-scope-copy]');
    if (nativeScope) nativeScope.hidden = true;
  }
  const contextSlot = shell.querySelector<HTMLElement>('[data-context-slot]');
  if (contextSlot) contextSlot.style.display = inSpawnedPane ? 'none' : 'contents';
}

/** Append the compact sheet to the shell so it overlays the whole
 * conversation, like the list's removal sheet. */
function refreshCompactSheet(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const existing = shell.querySelector('[data-compact-wrap]');
  const contextAvailable = state.native === undefined || state.native.controls.contextUsage;
  const canCompact = (state.native === undefined || state.native.controls.compaction)
    && h.onCompact !== undefined;
  const open = state.compactOpen === true && h.onCloseCompact !== undefined
    && (contextAvailable || canCompact);
  if (!open) { existing?.remove(); return; }
  const sheet = renderCompactSheet(
    {
      modelId,
      ...(state.row !== undefined ? { row: state.row } : {}),
      ...(state.compact !== undefined ? { status: state.compact } : {}),
      canCompact,
    },
    { ...(canCompact ? { onCompact: h.onCompact! } : {}), onCloseCompact: h.onCloseCompact! },
  );
  if (existing) existing.replaceWith(sheet);
  else shell.appendChild(sheet);
}

/** Append the model sheet to the shell to overlay the whole conversation.
 * Remove it when closed: `assertTargets` skips controls inside collapsed
 * ancestors, so a zero-height retained sheet could escape target
 * measurement. */
function refreshModelSheet(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const existing = shell.querySelector('[data-model-sheet-wrap]');
  const open = state.modelPickerOpen === true && canSelectNativeModel(state)
    && h.onSetHarnessModel !== undefined
    && h.onCloseModelPicker !== undefined;
  if (!open) { existing?.remove(); return; }
  const sheet = renderModelSheet(
    {
      modelId,
      ...(state.row !== undefined ? { row: state.row } : {}),
      ...(state.harnessModel !== undefined ? { reported: state.harnessModel } : {}),
      ...(state.harnessModelSwitch !== undefined ? { status: state.harnessModelSwitch } : {}),
    },
    { onSetHarnessModel: h.onSetHarnessModel!, onCloseModelPicker: h.onCloseModelPicker! },
  );
  if (existing) existing.replaceWith(sheet);
  else shell.appendChild(sheet);
}

export function renderSession(
  root: HTMLElement, modelId: string, state: SessionState, h: Handlers,
  now: number = Date.now(),
): void {
  let shell = root.firstElementChild as HTMLElement | null;
  // Key the shell only by resident id. Patch mode as an attribute so
  // stopping does not replace the composer, lose a partial draft or focus,
  // or dismiss the iOS keyboard.
  const fresh = !shell || shell.getAttribute('data-session') !== modelId;
  if (fresh) {
    // Release the outgoing listeners because `visualViewport` retains them
    // after the shell is detached.
    columnLock.get(root)?.();
    columnLock.delete(root);
    root.replaceChildren();
    // Use a fixed column with the trace as its flexible child. See
    // `lockColumnToVisualViewport` for the iOS document-scrolling
    // constraint.
    shell = el('div', { className: 'session-column' });
    shell.setAttribute('data-session', modelId);
    // Keep navigation in the fixed, non-scrolling header and build it once
    // so an incoming frame cannot replace the Back control during a tap.
    const top = el('div', { className: 'session-top' });
    top.setAttribute('data-session-top', '');
    // Keep Back non-shrinking through `.session-top .back-btn`. Long titles
    // must ellipsise instead of squeezing navigation.
    const back = el('button', { className: 'back-btn' });
    back.replaceChildren(backLabel('Workspaces'));
    back.setAttribute('data-back', '');
    back.addEventListener('click', () => h.onBack());
    top.appendChild(back);
    top.appendChild(sessionTitle(modelId, state, h));
    // Place the gauge before Files to preserve the folder button's familiar
    // corner position.
    const gauge = el('div', { className: 'ctx-slot' });
    gauge.setAttribute('data-context-slot', '');
    gauge.style.cssText = 'display:contents;';
    top.appendChild(gauge);
    const trailingActions = el('div', { className: 'session-trailing-actions' });
    trailingActions.setAttribute('data-session-trailing-actions', '');
    const files = filesButton(modelId, h);
    if (files) trailingActions.appendChild(files);
    top.appendChild(trailingActions);
    shell.appendChild(top);
    const paneSwitch = el('div', { className: 'session-pane-switch' });
    paneSwitch.setAttribute('data-session-pane-switch', '');
    shell.appendChild(paneSwitch);
    const removalSlot = el('div', { className: 'session-remove-slot' });
    removalSlot.setAttribute('data-session-remove-slot', '');
    shell.appendChild(removalSlot);
    // Report per-turn model context once in a persistent header node.
    // `refreshSessionContext` updates text without rebuilding it.
    const context = el('div', { className: 'eyebrow session-context' });
    context.setAttribute('data-session-context', '');
    shell.appendChild(context);
    const nativeScopeCopy = el('div', { className: 'native-scope-copy' });
    nativeScopeCopy.setAttribute('data-native-scope-copy', '');
    shell.appendChild(nativeScopeCopy);
    shell.appendChild(el('div', { className: 'state-slot' }));
    shell.appendChild(el('div', { className: 'resume-slot' }));

    // The trace consumes remaining column height and scrolls internally so
    // an unbounded stream cannot push controls off-screen. Inline overflow
    // keeps it scrollable before stylesheet loading, including in jsdom. The
    // CSP permits it.
    const tail = el('div', { className: 'trace-tail trace' });
    tail.style.overflowY = 'auto';
    // Give device scroll and rebuild-count checks a stable selector
    // independent of presentation classes used for settled-history dimming.
    tail.setAttribute('data-tail', '');
    shell.appendChild(tail);
    const spawnedPane = el('div', { className: 'spawned-pane' });
    spawnedPane.setAttribute('data-spawned-pane', '');
    spawnedPane.hidden = true;
    shell.appendChild(spawnedPane);

    // Place Send below its text field and Stop below Send. Slots are queried
    // by selectors, so this order controls layout rather than lookup.
    //
    // Place Stop status after the slider: a new banner above it would move
    // the control under the thumb that just released it.
    const nativeReadOnly = el('div', { className: 'native-read-only-slot' });
    nativeReadOnly.setAttribute('data-native-read-only-slot', '');
    shell.appendChild(nativeReadOnly);
    shell.appendChild(composer(shell, modelId, h, state.draft));
    shell.appendChild(el('div', { className: 'action-slot' }));
    shell.appendChild(el('div', { className: 'stop-slot' }));
    root.appendChild(shell);
    // Measure the restored draft after attachment.
    fitComposer(shell);
    // Install the lock after attachment. Its self-cleanup treats an
    // unattached column as disconnected and would immediately release the
    // listeners.
    columnLock.set(root, lockColumnToVisualViewport(shell));
  }
  const back = shell!.querySelector('[data-back]') as HTMLButtonElement | null;
  if (back) {
    const label = state.backTarget === 'spawned' ? 'Spawned'
        : state.backTarget === 'conversation' ? 'Conversation' : 'Workspaces';
    if (back.textContent !== label) back.replaceChildren(backLabel(label));
  }
  // Returning to Conversation sometimes scrolled to the top instead of the
  // latest messages. Read the previous pane before updating it. On return,
  // pin to the newest records after layout, including when the shell was
  // first built in Spawned. Hiding the tail can reset its scroll offset in a
  // real engine. Ordinary Conversation refreshes still preserve reading
  // position.
  const pane = state.pane ?? 'conversation';
  const returningToConversation = pane === 'conversation' && shell!.getAttribute('data-pane') !== 'conversation';
  shell!.setAttribute('data-pane', pane);
  shell!.setAttribute('data-mode', state.mode);
  shell!.setAttribute('data-execution-kind', state.native ? 'native' : 'independent');
  if (state.native?.nativeGeneration !== undefined) {
    shell!.setAttribute('data-native-generation', String(state.native.nativeGeneration));
  } else {
    shell!.removeAttribute('data-native-generation');
  }
  refreshSessionTitle(shell!, modelId, state, h);
  refreshFilesButton(shell!, modelId, state, h);
  refreshLastFileButton(shell!, modelId, state, h);
  refreshPaneSwitch(shell!, modelId, state, h);
  refreshSpawnedEditAction(shell!, modelId, state, h);
  refreshSpawnedPane(shell!, modelId, state, h);
  refreshNativeReadOnly(shell!, modelId, state, h);
  refreshNativeScopeCopy(shell!, state);
  refreshSessionRemoval(shell!, modelId, state, h);
  refreshContextGauge(shell!, modelId, state, h);
  refreshCompactSheet(shell!, modelId, state, h);
  refreshModelSheet(shell!, modelId, state, h);
  refreshSessionContext(shell!, state);
  refreshStatePill(shell!, state);
  refreshStopSlot(shell!, state.stop);
  refreshResumeSlot(shell!, state);
  refreshActionSlot(shell!, modelId, state, h);
  if (pane === 'conversation') {
    const tail = shell!.querySelector('.trace-tail') as HTMLElement;
    // Unhide before measuring: `refreshTail` uses geometry for bottom
    // pinning, and hidden elements report zero dimensions.
    tail.hidden = false;
    refreshTail(shell!, modelId, state, h, fresh, now);
  }
  refreshThinking(shell!, modelId, state);
  restoreUndeliveredDraft(shell!, state.chat);
  applyMode(shell!, state);
  // Refresh after the field and action slot, including on first paint. An
  // empty field and a pending resume must disable Send immediately.
  refreshSendState(shell!);
  refreshConversationRegions(shell!, pane === 'spawned');
  // Pin after every conversation region is visible. The composer and sliders
  // reduce the flexible tail's height, so earlier pinning leaves newest
  // records below the fold. WebKit at iPhone metrics measured a 225px
  // shortfall, equal to the controls' height.
  if (returningToConversation) {
    const tail = shell!.querySelector('.trace-tail') as HTMLElement;
    tail.scrollTop = tail.scrollHeight;
  }
}
