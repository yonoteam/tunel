// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { attachActivity, attachInteractions, noteDiagnosticAction } from '../../src/diagnostics/sources.js';
import type { DiagEvent, StartEvent } from '../../src/diagnostics/schema.js';
import { mountPdfFrame } from '../../src/views/pdf-frame.js';
import { installTextZoom } from '../../src/views/text-zoom.js';
import { DOCUMENT_NUDGES, WINDOW_NUDGES } from '../../src/views/session.js';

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
  const attached = attachInteractions(root, window, record ?? ((event) => events.push(event)), DOCUMENT_NUDGES, WINDOW_NUDGES);
  return {
    root, events, attached,
    nextFrame() {
      const queued = [...jobs.values()];
      jobs.clear();
      queued.forEach((callback) => callback(50));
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
    const finger = (type: string, id: number, x: number) => {
      const event = new MouseEvent(type, { bubbles: true, clientX: x, clientY: 0 });
      Object.defineProperty(event, 'pointerId', { value: id });
      body.dispatchEvent(event);
    };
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

test('acted_follows_the_action_not_the_gesture', async () => {
  const h = interactions();
  try {
    h.root.innerHTML = '<div role="button" data-slider="" data-send=""><span data-slider-knob data-tap></span></div>'
      + '<button data-option="answer"></button><button data-approval-decline></button>';
    const knob = h.root.querySelector('[data-slider-knob]')!;
    const answer = h.root.querySelector('[data-option]')!;
    const decline = h.root.querySelector('[data-approval-decline]')!;
    let prepared = false;
    knob.addEventListener('pointerup', () => { if (prepared) noteDiagnosticAction(document); });
    answer.addEventListener('click', () => noteDiagnosticAction(document));
    for (const [node, click] of [[knob, false], [knob, false], [answer, true], [decline, true]] as const) {
      pointer(node, 'pointerdown');
      pointer(node, 'pointerup');
      if (click) (node as HTMLElement).click();
      await Promise.resolve();
      h.nextFrame();
      prepared = true;
    }
    const ends = h.events.filter((event) => event.kind === 'touch' && event.phase === 'end');
    expect(ends).toMatchObject([
      { control: 'data-send', acted: false }, { control: 'data-send', acted: true },
      { control: 'data-option', acted: true }, { control: 'data-approval-decline', acted: false },
    ]);
  } finally { h.close(); }
});

test('a_throwing_recorder_never_stops_a_send', () => {
  const h = interactions(() => { throw new Error('test recorder failure'); });
  try {
    const button = document.createElement('button');
    button.setAttribute('data-send', '');
    h.root.append(button);
    const send = vi.fn(() => noteDiagnosticAction(document));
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
    h.attached.drawn(false);
    expect(h.events.at(-1)).toMatchObject({ kind: 'focus', change: 'lost', cause: 'rebuild', text: 'draft' });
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
      const event = h.events.at(-1);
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
      { height: 813, offset_top: 1, scale_pct: 100, trigger: 'focus' },
      { height: 813, offset_top: 1, scale_pct: 100, trigger: 'media-settled' },
    ]);
  } finally { h.close(); vi.unstubAllGlobals(); }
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
    expect(h.events).toEqual(['ready', 'rendered', 'fatal'].map((pdf_stage) => ({
      t: 0, kind: 'error', category: 'pdf', pdf_stage,
    })));
  } finally { dispose(); vi.unstubAllGlobals(); h.close(); }
});
