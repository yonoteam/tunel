// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { attachActivity, attachInteractions, noteDiagnosticAction, pct } from '../../src/diagnostics/sources.js';
import type { DiagEvent, StartEvent } from '../../src/diagnostics/schema.js';
import { mountPdfFrame } from '../../src/views/pdf-frame.js';
import { renderPreview } from '../../src/views/preview.js';
import { installTextZoom } from '../../src/views/text-zoom.js';
import {
  attachViewportLock, DOCUMENT_NUDGES, lockScreen, OFFSET_HOLD_MS, RELOCK_FRAMES, REVEAL_EVENT, WINDOW_NUDGES,
} from '../../src/views/viewport-lock.js';
import { fingersOn } from '../helpers/fingers.js';

const start: Omit<StartEvent, 'kind' | 't'> = {
  build: 'tunel-shell-test', display: 'home-screen', browser: 'safari', browser_major: 17,
  screen_w: 414, screen_h: 896, viewport_w: 414, viewport_h: 700, dpr_pct: 300,
  format_messages: true, thinking_animation: true,
};

function activity() {
  const events: DiagEvent[] = [];
  const tail = document.createElement('div');
  tail.setAttribute('data-tail', '');
  Object.defineProperties(tail, { scrollHeight: { value: 3000 }, clientHeight: { value: 600 } });
  document.body.append(tail);
  let frame: FrameRequestCallback | undefined;
  const source = attachActivity(document, {
    requestAnimationFrame(callback) { frame = callback; return 1; },
    cancelAnimationFrame() { frame = undefined; },
  }, (event) => events.push(event), start, () => ({ pane: 'resident', at: 'trace/test' }));
  return {
    events, pending: () => frame !== undefined, source,
    next(t: number) {
      const current = frame;
      frame = undefined;
      current?.(t);
    },
    scroll(y: number) {
      tail.scrollTop = y;
      tail.dispatchEvent(new Event('scroll'));
    },
    close() { source.close(); tail.remove(); },
  };
}

test('scroll_is_sampled_once_per_callback_and_only_while_moving', () => {
  const activitySource = activity();
  try {
    expect(activitySource.events).toEqual([{ kind: 'start', t: 0, ...start }]);
    activitySource.scroll(10);
    activitySource.scroll(20);
    expect(activitySource.events).toHaveLength(1);
    activitySource.next(0);
    activitySource.scroll(33);
    activitySource.next(16);
    activitySource.next(32);
    expect(activitySource.events.slice(1)).toEqual([
      { t: 0, kind: 'scroll', pane: 'resident', pane_no: 1, at: 'trace/test', top: 20, height: 3000, viewport: 600 },
      { t: 0, kind: 'scroll', pane: 'resident', pane_no: 1, top: 33, height: 3000, viewport: 600 },
    ]);
    expect(activitySource.pending()).toBe(false);
  } finally { activitySource.close(); }
});

test('a_gap_over_50_ms_is_recorded_and_the_baseline_resets_when_idle', () => {
  const activitySource = activity();
  try {
    activitySource.scroll(10);
    activitySource.next(5);
    activitySource.source.drawn();
    activitySource.next(56);
    activitySource.next(72);
    activitySource.scroll(20);
    activitySource.next(550);
    expect(activitySource.events.filter((event) => event.kind === 'callback-gap')).toEqual([
      { t: 0, kind: 'callback-gap', gap_ms: 51, activity: 'drawing' },
    ]);
    expect(activitySource.events.at(-1)).toMatchObject({ kind: 'scroll', at: 'trace/test' });
  } finally { activitySource.close(); }
});


function interactions(record?: (event: DiagEvent) => void) {
  const events: DiagEvent[] = [];
  const root = document.createElement('main');
  document.body.append(root);
  let frameNo = 0;
  const jobs = new Map<number, FrameRequestCallback>();
  const raf = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
    jobs.set(++frameNo, callback);
    return frameNo;
  });
  const cancel = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation((id) => { jobs.delete(id); });
  const attached = attachInteractions(root, window, record ?? ((event) => events.push(event)), DOCUMENT_NUDGES, WINDOW_NUDGES,
    { screen: 'workspaces' });
  return {
    root, events, attached,
    nextFrame(t = 50) {
      const queued = [...jobs.values()];
      jobs.clear();
      queued.forEach((callback) => callback(t));
    },
    close() {
      attached.close();
      raf.mockRestore();
      cancel.mockRestore();
      root.remove();
    },
  };
}

function pointer(node: EventTarget, name: string) {
  const event = new Event(name, { bubbles: true });
  Object.defineProperty(event, 'pointerId', { value: 1 });
  node.dispatchEvent(event);
}

// Mutation: report every lift as an end.
test('a_pinch_on_a_file_records_its_start_and_how_it_ended', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<div data-editor-path="notes.md"><div data-file-body></div></div>';
    const body = h.root.querySelector<HTMLElement>('[data-file-body]')!;
    installTextZoom(body);
    const finger = fingersOn(body);
    finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
    finger('pointermove', 2, 150); finger('pointercancel', 2, 150); finger('pointercancel', 1, 0);
    finger('pointerdown', 1, 0); finger('pointerdown', 2, 100);
    finger('pointermove', 2, 80); finger('pointermove', 2, 50); finger('pointerup', 1, 0);
    expect(h.events.filter((event) => event.kind === 'pinch')).toEqual([
      { kind: 'pinch', t: 0, phase: 'start', moves: 0, ratio_pct: 100, at: 'notes.md' },
      { kind: 'pinch', t: 0, phase: 'cancel', moves: 1, ratio_pct: 150, at: 'notes.md' },
      { kind: 'pinch', t: 0, phase: 'start', moves: 0, ratio_pct: 100, at: 'notes.md' },
      { kind: 'pinch', t: 0, phase: 'end', moves: 2, ratio_pct: 50, at: 'notes.md' },
    ]);
  } finally { h.close(); }
});

// Mutation: add the acted flag to an ended touch again.
test('an_ended_touch_carries_no_acted_key_and_the_action_stands_alone', async () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<button data-option="answer"></button><button data-approval-decline></button>';
    const answer = h.root.querySelector('[data-option]')!;
    const decline = h.root.querySelector('[data-approval-decline]')!;
    answer.addEventListener('click', () => noteDiagnosticAction(document, 'approval'));
    for (const node of [answer, decline]) {
      pointer(node, 'pointerdown');
      pointer(node, 'pointerup');
      (node as HTMLElement).click();
      await Promise.resolve();
      h.nextFrame();
    }
    const ends = h.events.filter((event) => event.kind === 'touch' && event.phase === 'end');
    expect(ends).toHaveLength(2);
    for (const end of ends) expect(Object.keys(end)).not.toContain('acted');
    expect(h.events.filter((event) => event.kind === 'action')).toEqual([{ kind: 'action', t: 0, name: 'approval' }]);
  } finally { h.close(); }
});

// Mutation: record only controls.
test('a touch on no control is recorded under its nearest data- name', async () => {
  const h = interactions();
  try {
    renderPreview(h.root, { modelId: 'm1', path: 'docs/slides.pdf', from: { kind: 'chat' }, checking: true },
      { onFileBack: () => {}, onPdfFailed: () => {} });
    const title = h.root.querySelector('[data-preview-title]')!;
    expect(title.textContent).toBe('slides.pdf');
    pointer(title, 'pointerdown');
    pointer(title, 'pointerup');
    await Promise.resolve();
    h.nextFrame();
    expect(h.events.filter((event) => event.kind === 'touch')).toMatchObject([
      { phase: 'start', control: 'data-preview-title' },
      { phase: 'end', control: 'data-preview-title' },
    ]);
  } finally { h.close(); }
});

// Mutation: omit the coordinates.
test('a_touch_start_says_where_it_landed', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<button data-preview-back></button>';
    const back = h.root.querySelector('[data-preview-back]')!;
    const touch = (id: number, x: number, y: number) => {
      const event = new Event('pointerdown', { bubbles: true });
      Object.defineProperties(event, { pointerId: { value: id }, clientX: { value: x }, clientY: { value: y } });
      back.dispatchEvent(event);
    };
    touch(1, 38.4, 84.6);
    expect(h.events.at(-1)).toMatchObject({ kind: 'touch', phase: 'start', control: 'data-preview-back', x: 38, y: 85 });
    touch(2, -3.2, -0.6);
    expect(h.events.at(-1)).toMatchObject({ kind: 'touch', phase: 'start', x: 0, y: 0 });
  } finally { h.close(); }
});

// Mutation: emit only when a gesture is current.
test('a_named_action_is_recorded_with_no_gesture_held', () => {
  const h = interactions();
  try {
    noteDiagnosticAction(document, 'back');
    expect(h.events.at(-1)).toEqual({ kind: 'action', t: 0, name: 'back' });
  } finally { h.close(); }
});

// Mutation: drop the outcome from the recorded action.
test('a_back_carries_its_outcome_when_one_is_given', () => {
  const h = interactions();
  try {
    noteDiagnosticAction(document, 'back', 'ignored-saving');
    expect(h.events.at(-1)).toEqual({ kind: 'action', t: 0, name: 'back', outcome: 'ignored-saving' });
  } finally { h.close(); }
});

function actionNameTypecheck(): void {
  // @ts-expect-error Every note names the handler that ran.
  noteDiagnosticAction(document);
}

test('a_throwing_recorder_never_stops_a_send', () => {
  const h = interactions(() => { throw new Error('test recorder failure'); });
  try {
    const button = document.createElement('button');
    button.setAttribute('data-send', '');
    h.root.append(button);
    const send = vi.fn(() => noteDiagnosticAction(document, 'send'));
    button.addEventListener('click', send);
    pointer(button, 'pointerdown');
    pointer(button, 'pointerup');
    button.click();
    h.nextFrame();
    expect(send).toHaveBeenCalledOnce();
  } finally { h.close(); }
});

test('focus_lost_to_a_rebuild_says_rebuild', () => {
  const h = interactions();
  try {
    const field = document.createElement('textarea');
    field.setAttribute('data-chat', '');
    field.value = 'draft';
    h.root.append(field);
    field.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    field.remove();
    h.attached.drawn(false, { screen: 'workspaces' });
    expect(h.events.filter((event) => event.kind === 'focus').at(-1))
      .toMatchObject({ kind: 'focus', change: 'lost', cause: 'rebuild', text: 'draft' });
  } finally { h.close(); }
});

test('secret_fields_are_never_read', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<input type="password" data-answer-text>'
      + '<details data-approval><i data-answer-secret></i><input data-answer-text></details>'
      + '<textarea data-pair-text data-chat></textarea><textarea data-chat></textarea>';
    const fields = [...h.root.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('input,textarea')];
    const protectedReads = fields.slice(0, 3).map((field) => vi.spyOn(field, 'value', 'get'));
    const blur = (field: HTMLElement) => field.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    fields.slice(0, 3).forEach(blur);
    expect(protectedReads.every((read) => read.mock.calls.length === 0)).toBe(true);
    const composer = fields[3]!;
    const bundle = JSON.stringify({ ws_url: 'wss://server/ws', token: 'test-token>>>', server_pub_hex: 'd'.repeat(64) });
    const base64 = Buffer.from(bundle, 'utf8').toString('base64');
    expect(base64).toMatch(/[+/]/);
    for (const [value, expected] of [
      [bundle, undefined],
      [Buffer.from(bundle, 'utf8').toString('base64url'), undefined],
      [base64, undefined],
      ['https://server/#pair=sensitive-fragment', undefined],
      ['ordinary draft', 'ordinary draft'],
    ] as const) {
      composer.value = value;
      blur(composer);
      const event = h.events.filter((e) => e.kind === 'focus').at(-1);
      expect(event).toMatchObject({ kind: 'focus', change: 'lost', field: 'data-chat' });
      expect(event?.kind === 'focus' ? event.text : null).toBe(expected);
    }
  } finally { h.close(); }
});

test('viewport_samples_at_the_session_nudge_points', () => {
  const viewport = new EventTarget();
  Object.assign(viewport, { height: 812.6, offsetTop: 1.4, scale: 1.004 });
  vi.stubGlobal('visualViewport', viewport);
  const h = interactions();
  try {
    document.dispatchEvent(new Event('focusout'));
    h.nextFrame();
    window.dispatchEvent(new Event('tunel-media-settled'));
    h.nextFrame();
    expect(h.events.filter((event) => event.kind === 'viewport')).toMatchObject([
      { height: 813, offset_top: 1, scale_pct: 100, trigger: 'focus', page_top: 0, scroll_y: 0, layout_h: 0 },
      { height: 813, offset_top: 1, scale_pct: 100, trigger: 'media-settled', page_top: 0, scroll_y: 0, layout_h: 0 },
    ]);
  } finally { h.close(); vi.unstubAllGlobals(); }
});

test('a_viewport_sample_carries_the_scroll_and_the_layout_height', () => {
  const viewport = new EventTarget();
  Object.assign(viewport, { height: 793, offsetTop: 59, pageTop: 120, scale: 1 });
  vi.stubGlobal('visualViewport', viewport);
  vi.stubGlobal('innerHeight', 700);
  vi.stubGlobal('scrollY', 61);
  vi.spyOn(document.documentElement, 'clientHeight', 'get').mockReturnValue(793);
  const h = interactions();
  try {
    viewport.dispatchEvent(new Event('scroll'));
    h.nextFrame();
    expect(h.events.at(-1)).toMatchObject({
      kind: 'viewport', offset_top: 59, page_top: 120, scroll_y: 61, layout_h: 793, trigger: 'scroll',
    });
  } finally { h.close(); vi.restoreAllMocks(); vi.unstubAllGlobals(); }
});

test('a_restored_page_is_pageshow_restored', () => {
  const h = interactions();
  try {
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    expect(h.events.at(-1)).toEqual({ kind: 'lifecycle', t: 0, change: 'pageshow-restored' });
  } finally { h.close(); }
});

test('the_pdf_viewer_reports_its_three_stages', () => {
  const h = interactions();
  vi.stubGlobal('fetch', vi.fn(async () => new Response(new Uint8Array())));
  const dispose = mountPdfFrame(h.root, 'test');
  try {
    const frame = h.root.querySelector('iframe')!;
    for (const stage of ['ready', 'rendered', 'fatal']) {
      window.dispatchEvent(new MessageEvent('message', { source: frame.contentWindow, data: { t: stage } }));
    }
    expect(h.events.filter((event) => event.kind !== 'layout')).toEqual(['ready', 'rendered', 'fatal'].map((pdf_stage) => ({
      t: 0, kind: 'error', category: 'pdf', pdf_stage,
    })));
  } finally { dispose(); vi.unstubAllGlobals(); h.close(); }
});

test('the_pdf_viewer_reports_what_it_did_and_a_malformed_report_is_dropped', () => {
  const h = interactions();
  vi.stubGlobal('fetch', vi.fn(async () => new Response(new Uint8Array())));
  const dispose = mountPdfFrame(h.root, 'test');
  try {
    const frame = h.root.querySelector('iframe')!;
    const report = (data: unknown) =>
      window.dispatchEvent(new MessageEvent('message', { source: frame.contentWindow, data }));
    report({ t: 'pinch', phase: 'start', moves: 0, ratio: 1 });
    report({ t: 'pinch', phase: 'end', moves: 12, ratio: 1.5 });
    report({ t: 'did', change: 'zoom', zoom: 1.5 });
    report({ t: 'did', change: 'resize', zoom: 1.5, width: 393, height: 640 });
    report({ t: 'did', change: 'drawn', zoom: 1.5, page: 2, ms: 180, canvasMib: 64 });
    // Each of these is off in one field.
    report({ t: 'pinch', phase: 'sideways', moves: 1, ratio: 1 });
    report({ t: 'pinch', phase: 'end', moves: -1, ratio: 1 });
    report({ t: 'did', change: 'drawn', zoom: 1, page: 1.5, ms: 3, canvasMib: 1 });
    report({ t: 'did', change: 'drawn', zoom: 1, page: 1, ms: 3 });
    report({ t: 'did', change: 'drawn', zoom: 1, page: 1, ms: 3, canvasMib: -1 });
    report({ t: 'did', change: 'drawn', zoom: Number.NaN, page: 1, ms: 3, canvasMib: 1 });
    report({ t: 'did', change: 'resize', zoom: 1, width: 393 });
    report({ t: 'did', change: 'scrolled', zoom: 1 });
    report(null);
    expect(h.events.filter((event) => event.kind !== 'layout')).toEqual([
      { t: 0, kind: 'pinch', phase: 'start', at: 'pdf', moves: 0, ratio_pct: 100 },
      { t: 0, kind: 'pinch', phase: 'end', at: 'pdf', moves: 12, ratio_pct: 150 },
      { t: 0, kind: 'pdf', change: 'zoom', zoom_pct: 150 },
      { t: 0, kind: 'pdf', change: 'resize', zoom_pct: 150, width: 393, height: 640 },
      { t: 0, kind: 'pdf', change: 'drawn', zoom_pct: 150, page: 2, ms: 180, canvas_mib: 64 },
    ]);
  } finally { dispose(); vi.unstubAllGlobals(); h.close(); }
});

function box(node: Element, x: number, y: number, w: number, h: number) {
  node.getBoundingClientRect = () => new DOMRect(x, y, w, h);
}

function pointAt(target: (x: number, y: number) => Element | null) {
  Object.defineProperty(document, 'elementFromPoint', { configurable: true, value: target });
  return () => { Reflect.deleteProperty(document, 'elementFromPoint'); };
}

const layouts = (events: DiagEvent[]) => events.filter((event) => event.kind === 'layout');

// Mutation: take the first sample at the first draw instead of on mounting.
test('mounting_takes_one_start_layout_and_a_route_change_a_screen_layout', () => {
  const h = interactions();
  try {
    expect(layouts(h.events)).toMatchObject([{ kind: 'layout', moment: 'start', screen: 'workspaces' }]);
    h.attached.drawn(false, { screen: 'workspaces' });
    expect(layouts(h.events)).toHaveLength(1);
    h.attached.drawn(true, { screen: 'file-edit', file_kind: 'tex' });
    h.attached.drawn(false, { screen: 'file-rendered', file_kind: 'tex' });
    expect(layouts(h.events).slice(1)).toMatchObject([
      { moment: 'screen', screen: 'file-edit', file_kind: 'tex' },
      { moment: 'screen', screen: 'file-rendered', file_kind: 'tex' },
    ]);
  } finally { h.close(); }
});

// Mutation: drop the clip to the scrolling ancestor.
test('a_layout_measures_the_column_header_back_field_and_sheet', () => {
  const restore = pointAt(() => document.querySelector('[data-file-back]'));
  const h = interactions();
  try {
    h.root.innerHTML = '<div class="files-column"><div class="bar" data-session-top><button data-file-back>Back</button></div>'
      + '<div class="scroller" style="overflow-y: auto"><input data-rename-input></div></div>'
      + '<div class="sheetwrap"></div>';
    const column = h.root.querySelector('.files-column')!;
    box(column, 0, 0, 393.4, 396.2);
    box(h.root.querySelector('.bar')!, 0, 0, 393, 48);
    box(h.root.querySelector('[data-file-back]')!, 8, 4, 60, 40);
    const scroller = h.root.querySelector<HTMLElement>('.scroller')!;
    box(scroller, 0, 48, 393, 100);
    const field = h.root.querySelector<HTMLInputElement>('[data-rename-input]')!;
    box(field, 16, 120, 361, 40);
    box(h.root.querySelector('.sheetwrap')!, 0, 0, 393, 793);
    Object.defineProperty(scroller, 'clientHeight', { value: 100 });
    Object.defineProperty(scroller, 'clientWidth', { value: 393 });
    field.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    expect(layouts(h.events).at(-1)).toMatchObject({
      moment: 'focus', screen: 'workspaces', column: [0, 0, 393, 396], header: [0, 0, 393, 48],
      back: [8, 4, 60, 40], back_hit: true, sheet: [0, 0, 393, 793], column_scroll: 0, scroll_y: 0,
      field: { name: 'data-rename-input', rect: [16, 120, 361, 40], clip: [16, 120, 361, 28] },
    });
  } finally { h.close(); restore(); }
});

// Mutation: find the bar through Back, or read the column's own scroll.
test('a_layout_finds_a_bar_with_no_back_and_reads_the_scrolling_body', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<main class="session-column"><div class="session-top" data-session-top>'
      + '<div class="workspaces-brand">Tunel</div><button data-open-settings>Settings</button></div>'
      + '<div class="screen-body"><input data-rename-input></div></main>';
    box(h.root.querySelector('.session-column')!, 0, 0, 414, 896);
    box(h.root.querySelector('[data-session-top]')!, 0, 0, 414, 45);
    const body = h.root.querySelector<HTMLElement>('.screen-body')!;
    box(body, 0, 45, 414, 851);
    Object.defineProperty(body, 'scrollTop', { configurable: true, value: 120 });
    const field = h.root.querySelector<HTMLInputElement>('[data-rename-input]')!;
    box(field, 16, 300, 382, 51);
    field.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    const sample = layouts(h.events).at(-1)!;
    expect(sample).toMatchObject({ moment: 'focus', column: [0, 0, 414, 896], header: [0, 0, 414, 45], column_scroll: 120 });
    expect(sample).not.toHaveProperty('back');
  } finally { h.close(); }
});

// Mutation: drop the reveal listener, or take the revealed sample at once.
test('a_reveal_write_takes_a_reveal_layout_and_a_revealed_one_a_frame_later', () => {
  const h = interactions();
  try {
    const moments = () => layouts(h.events).map((event) => event.moment).filter((m) => m === 'reveal' || m === 'revealed');
    document.dispatchEvent(new Event(REVEAL_EVENT));
    expect(moments()).toEqual(['reveal']);
    h.nextFrame();
    expect(moments()).toEqual(['reveal', 'revealed']);
    h.nextFrame();
    expect(moments()).toEqual(['reveal', 'revealed']);
  } finally { h.close(); }
});

// Mutation: sample on the first frame after the change.
test('a_viewport_change_takes_a_settled_layout_only_after_the_locks_frames', () => {
  const h = interactions();
  try {
    window.dispatchEvent(new Event('resize'));
    for (let frame = 0; frame < RELOCK_FRAMES; frame++) h.nextFrame();
    expect(layouts(h.events).filter((event) => event.moment === 'settled')).toHaveLength(0);
    h.nextFrame();
    expect(layouts(h.events).filter((event) => event.moment === 'settled')).toHaveLength(1);
    h.nextFrame();
    expect(layouts(h.events).filter((event) => event.moment === 'settled')).toHaveLength(1);
  } finally { h.close(); }
});

// Mutation: take the settled sample without waiting for the lock's held offset.
test('a_held_offset_that_qualifies_is_sampled_settled_with_the_column_moved', () => {
  const viewport = Object.assign(new EventTarget(), { height: 734, offsetTop: 0, scale: 1 });
  vi.stubGlobal('visualViewport', viewport);
  vi.spyOn(document.documentElement, 'clientHeight', 'get').mockReturnValue(793);
  const h = interactions();
  const lock = attachViewportLock(window);
  try {
    h.root.innerHTML = '<main class="session-column"><div class="session-top" data-session-top></div></main>';
    const column = h.root.querySelector<HTMLElement>('.session-column')!;
    // jsdom draws nothing: the column is where the lock's writes put it.
    column.getBoundingClientRect = () => new DOMRect(
      0, Number(/translateY\((\d+)px\)/.exec(column.style.transform)?.[1] ?? 0), 393, parseFloat(column.style.height));
    lockScreen(h.root);
    Object.assign(viewport, { offsetTop: 59 });
    viewport.dispatchEvent(new Event('scroll'));
    const settled = () => layouts(h.events).filter((event) => event.moment === 'settled');
    let t = 0;
    for (let frame = 0; frame <= RELOCK_FRAMES; frame++) h.nextFrame(t += 16);
    expect(settled(), 'sampled while the offset was held back').toHaveLength(0);
    while (t < 2 * OFFSET_HOLD_MS && settled().length === 0) h.nextFrame(t += 16);
    expect(settled()).toMatchObject([{ column: [0, 59, 393, 734] }]);
  } finally { lock.close(); h.close(); vi.restoreAllMocks(); vi.unstubAllGlobals(); }
});

function touchAt(node: Element, x: number, y: number) {
  const event = new Event('pointerdown', { bubbles: true });
  Object.defineProperties(event, { pointerId: { value: 1 }, clientX: { value: x }, clientY: { value: y } });
  node.dispatchEvent(event);
}

// Mutation: leave out the touch sample.
test('the_frame_after_a_touch_start_samples_the_control_and_whether_the_point_hits_it', () => {
  let under: Element | null = null;
  const restore = pointAt(() => under);
  const h = interactions();
  try {
    h.root.innerHTML = '<div data-files-row><span class="rowhit">notes.tex</span></div><div class="cover"></div>';
    const row = h.root.querySelector('[data-files-row]')!;
    box(row, 0, 100.4, 393, 44.6);
    under = h.root.querySelector('.rowhit');
    touchAt(h.root.querySelector('.rowhit')!, 20, 120);
    expect(h.events.filter((event) => event.kind === 'touch-sample')).toHaveLength(0);
    h.nextFrame();
    under = h.root.querySelector('.cover');
    touchAt(row, 20, 120);
    h.nextFrame();
    const starts = h.events.filter((event) => event.kind === 'touch' && event.phase === 'start');
    expect(h.events.filter((event) => event.kind === 'touch-sample')).toEqual([
      { kind: 'touch-sample', t: 0, gesture: starts[0]!.kind === 'touch' ? starts[0]!.gesture : -1,
        control: 'data-files-row', rect: [0, 100, 393, 45], hit: true },
      { kind: 'touch-sample', t: 0, gesture: starts[1]!.kind === 'touch' ? starts[1]!.gesture : -1,
        control: 'data-files-row', rect: [0, 100, 393, 45], hit: false },
    ]);
  } finally { h.close(); restore(); }
});

// Mutation: sample the control whether or not it is still in the page.
test('a_control_removed_before_the_next_frame_takes_no_touch_sample', () => {
  let under: Element | null = null;
  const restore = pointAt(() => under);
  const h = interactions();
  try {
    h.root.innerHTML = '<div data-files-row><span class="rowhit">notes.tex</span></div>';
    const row = h.root.querySelector('[data-files-row]')!;
    box(row, 0, 100, 393, 45);
    under = h.root.querySelector('.rowhit');
    touchAt(row, 20, 120);
    row.remove();
    under = null;
    h.nextFrame();
    expect(h.events.filter((event) => event.kind === 'touch' && event.phase === 'start')).toHaveLength(1);
    expect(h.events.filter((event) => event.kind === 'touch-sample')).toEqual([]);
  } finally { h.close(); restore(); }
});

// Mutation: leave out the editor's content from the focus fields.
test('the_editors_focus_is_noted_with_no_text_and_a_layout_at_the_caret', () => {
  const h = interactions();
  const range = Range.prototype as { getClientRects?: () => unknown };
  const held = range.getClientRects;
  range.getClientRects = () => [new DOMRect(40.2, 300, 2, 18)];
  try {
    h.root.innerHTML = '<div data-editor-host><div class="cm-content" contenteditable>draft text</div></div>';
    const content = h.root.querySelector<HTMLElement>('.cm-content')!;
    box(content, 0, 100, 393, 600);
    const selection = window.getSelection()!;
    const caret = document.createRange();
    caret.setStart(content.firstChild!, 3);
    caret.collapse(true);
    selection.removeAllRanges();
    selection.addRange(caret);
    content.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    expect(layouts(h.events).filter((event) => event.moment === 'focus')).toHaveLength(0);
    h.nextFrame();
    const focus = h.events.filter((event) => event.kind === 'focus');
    expect(focus).toEqual([{ kind: 'focus', t: 0, field: 'data-editor-host', change: 'gained' }]);
    expect(layouts(h.events).at(-1)).toMatchObject({
      moment: 'focus', field: { name: 'data-editor-host', rect: [40, 300, 2, 18] },
    });
    content.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    expect(h.events.filter((event) => event.kind === 'focus').at(-1))
      .toEqual({ kind: 'focus', t: 0, field: 'data-editor-host', change: 'lost' });
  } finally {
    if (held) range.getClientRects = held; else delete range.getClientRects;
    h.close();
  }
});

// Mutation: fall back to the content's box when the caret has no rectangle.
test('an_editor_focus_with_no_caret_rectangle_records_the_field_without_a_rect', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<div data-editor-host><div class="cm-content" contenteditable>draft</div></div>';
    const content = h.root.querySelector<HTMLElement>('.cm-content')!;
    box(content, 0, 100, 393, 600);
    window.getSelection()!.removeAllRanges();
    content.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    h.nextFrame();
    const field = layouts(h.events).at(-1)?.field;
    expect(field).toMatchObject({ name: 'data-editor-host', clip: [0, 100, 393, 600] });
    expect(field).not.toHaveProperty('rect');
  } finally { h.close(); }
});

// Mutation: restore the early return in the pointerdown handler.
test('a_tap_on_a_file_rows_unnamed_hit_button_is_named_after_the_row_with_its_path', () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<div data-entry="notes.md" data-kind="file" data-entry-path="docs/notes.md">'
      + '<button class="rowhit"></button></div><button class="lone"></button>';
    touchAt(h.root.querySelector('.rowhit')!, 10, 20);
    touchAt(h.root.querySelector('.lone')!, 10, 20);
    expect(h.events.filter((event) => event.kind === 'touch')).toEqual([
      { kind: 'touch', t: 0, phase: 'start', control: 'data-entry', gesture: 1, x: 10, y: 20, at: 'docs/notes.md' },
    ]);
  } finally { h.close(); }
});

test('a percentage is rounded and held between 10 and 1000', () => {
  expect(pct(5)).toBe(10);
  expect(pct(10)).toBe(10);
  expect(pct(250)).toBe(250);
  expect(pct(1000)).toBe(1000);
  expect(pct(5000)).toBe(1000);
  expect(pct(149.6)).toBe(150);
  expect(pct(0.5 * 100)).toBe(50);
});
