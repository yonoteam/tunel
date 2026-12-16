// @vitest-environment jsdom
import { test, expect, vi, afterEach } from 'vitest';
import '../helpers/jsdom-ranges.js';
import {
  renderEditorScreen, lineDiff, linkSpellings, linkTargets, editorIn, editorCaughtUp, clearEditor,
  FAILED_SAVE_LINE, type EditorModule, type EditorScreenHandlers, type EditorScreenView,
} from '../../src/views/editor-screen.js';
import { hasRenderedView } from '../../src/model/editor-doc.js';
import { renderAppFrame, type AppFrameHandlers } from '../../src/views/app-frame.js';
import { EDGE_REFUSAL_SENTENCE } from '../../src/views/files.js';
import { mountEditor, langFor } from '../../src/editor/editor.js';
import type { AppScreenState, EditorDoc } from '../../src/model/types.js';
import { DictationController } from '../../src/dictation.js';

// The real editor: CodeMirror runs in jsdom for every path these tests take.
const module: EditorModule = { mountEditor, langFor };

const roots: HTMLElement[] = [];
afterEach(() => {
  while (roots.length) clearEditor(roots.pop()!);
  document.body.replaceChildren();
});

type Spied<T> = { [K in keyof T]: T[K] & ReturnType<typeof vi.fn> };

function handlers(): Spied<EditorScreenHandlers> {
  return {
    onFileBack: vi.fn(), onEditorSwitch: vi.fn(), onEditorDirty: vi.fn(), onEditorPath: vi.fn(),
    onOpenFile: vi.fn(), onEditorRetry: vi.fn(), onEditorConflict: vi.fn(), onPdfFailed: vi.fn(),
  } as Spied<EditorScreenHandlers>;
}

const TEXT = '# Weekly review\n\nSee `src/main.rs` and [the plan](plan.md).\n';

const doc = (over: Partial<EditorDoc> = {}): EditorDoc => ({
  modelId: 'weekly-1', path: 'notes/ideas.md', from: { kind: 'listing', folder: 'notes' },
  total: TEXT.length, loaded: TEXT, bytes: TEXT.length, complete: true, baseSha256: 'a'.repeat(64), ...over,
});

const view = (over: Partial<EditorScreenView> = {}): EditorScreenView => ({
  modelId: 'weekly-1', path: 'notes/ideas.md', resident: 'weekly', back: 'Files',
  doc: doc(), rendered: false, switchable: hasRenderedView('notes/ideas.md'), module, ...over,
});

function mount(v: EditorScreenView, h = handlers()): { root: HTMLElement; h: typeof h } {
  const root = document.createElement('div');
  document.body.appendChild(root);
  roots.push(root);
  renderEditorScreen(root, v, h);
  return { root, h };
}

// A control not shown is out of the page, not hidden.
const shown = (e: Element | null): boolean => e !== null && e.isConnected && !(e as HTMLElement).hidden
  && !(e.closest('[hidden]'));
const switchLabel = (root: HTMLElement) => root.querySelector('[data-file-switch]')?.closest('label') ?? null;
const undo = (root: HTMLElement) => root.querySelector('[data-file-undo]') as HTMLButtonElement | null;

test('the App switch is offered for Markdown and LaTeX, and the file types without a rendered view get none', () => {
  for (const [path, has] of [
    ['a/notes.md', true], ['README.markdown', true], ['NOTES.MD', true], ['paper/intro.tex', true],
    ['src/main.rs', false], ['plain.txt', false], ['.md', false],
  ] as const) {
    expect(hasRenderedView(path), path).toBe(has);
  }
  const md = mount(view()).root;
  expect(shown(switchLabel(md))).toBe(true);
  expect(switchLabel(md)!.textContent).toBe('App');
  const code = mount(view({
    path: 'src/main.rs', switchable: false, doc: doc({ path: 'src/main.rs' }),
  })).root;
  expect(shown(switchLabel(code))).toBe(false);
});

test('while Markdown has changes, Undo sits before App and takes back the last change', () => {
  const { root, h } = mount(view());
  expect(shown(undo(root))).toBe(false);
  const handle = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  handle.insertAtCursor('typed ');
  expect(handle.isDirty()).toBe(true);
  renderEditorScreen(root, view({ doc: doc({ dirty: true }) }), h);
  expect(shown(undo(root))).toBe(true);
  expect(shown(switchLabel(root))).toBe(true);
  expect(undo(root)!.nextElementSibling).toBe(switchLabel(root));
  expect(undo(root)!.getAttribute('aria-label')).toBe('Undo');
  undo(root)!.click();
  expect(handle.text()).toBe(TEXT);
  expect(handle.isDirty()).toBe(false);
});

test('the rendered view keeps the switch even when the last edit was kept unsaved, and shows no Undo', () => {
  const { root } = mount(view({ rendered: true, doc: doc({ dirty: true }) }));
  expect(shown(switchLabel(root))).toBe(true);
  expect((root.querySelector('[data-file-switch]') as HTMLInputElement).checked).toBe(true);
  expect(shown(undo(root))).toBe(false);
});

test('the screen has no Save and no Cancel, and its bottom bar holds exactly one microphone', () => {
  const { root } = mount(view({ doc: doc({ dirty: true }) }));
  const words = Array.from(root.querySelectorAll('button')).map((b) => b.textContent?.trim() ?? '');
  expect(words).not.toContain('Save');
  expect(words).not.toContain('Cancel');
  const bar = root.querySelector('.edit-bar') as HTMLElement;
  expect(bar.querySelectorAll('[data-dictate]').length).toBe(1);
  expect(bar.querySelectorAll('button, input').length).toBe(1);
  expect(shown(bar)).toBe(true);
});

test('the rendered view has no bottom bar', () => {
  const { root } = mount(view({ rendered: true }));
  expect(shown(root.querySelector('.edit-bar'))).toBe(false);
});

test('the conflict sheet uses the approved words exactly, and each answer is reported', () => {
  const conflict = {
    diskSha256: 'b'.repeat(64), base: 'a'.repeat(64), leaveTo: { kind: 'back' as const },
    save: { text: `${TEXT}mine\n`, textSha256: 'c'.repeat(64), uploadId: 'd'.repeat(32), parts: [`${TEXT}mine\n`] },
  };
  const { root, h } = mount(view({ doc: doc({ conflict }) }));
  const sheet = root.querySelector('[data-file-conflict]') as HTMLElement;
  expect(sheet.querySelector('h3')!.textContent).toBe('This file changed while you were editing');
  expect(sheet.querySelector('p')!.textContent)
    .toBe('weekly saved a new version of ideas.md after you opened it. Nothing is lost yet.');
  expect(Array.from(sheet.querySelectorAll('button')).map((b) => b.textContent))
    .toEqual(['Compare the two versions', 'Save my version', 'Use the version on disk']);
  (sheet.querySelector('[data-file-compare-btn]') as HTMLElement).click();
  (sheet.querySelector('[data-file-mine]') as HTMLElement).click();
  (sheet.querySelector('[data-file-disk]') as HTMLElement).click();
  expect(h.onEditorConflict.mock.calls).toEqual([['compare'], ['mine'], ['disk']]);
});

test('a version on disk past the ceiling offers only the version on disk', () => {
  const conflict = {
    diskSha256: '0'.repeat(64), base: 'a'.repeat(64), leaveTo: { kind: 'back' as const }, diskTooLarge: true as const,
    save: { text: 'mine', textSha256: 'c'.repeat(64), uploadId: 'd'.repeat(32), parts: ['mine'] },
  };
  const { root } = mount(view({ doc: doc({ conflict }) }));
  expect(Array.from(root.querySelectorAll('[data-file-sheet] button')).map((b) => b.textContent))
    .toEqual(['Use the version on disk']);
});

test('the compare sheet shows the differing lines, on disk in red and the operator\'s in green', () => {
  const conflict = {
    diskSha256: 'b'.repeat(64), base: 'a'.repeat(64), leaveTo: { kind: 'back' as const },
    diskText: 'one\ntwo\nthree\n',
    save: { text: 'one\nTWO\nthree\n', textSha256: 'c'.repeat(64), uploadId: 'd'.repeat(32), parts: ['x'] },
  };
  const { root } = mount(view({ doc: doc({ conflict }) }));
  const sheet = root.querySelector('[data-file-compare]') as HTMLElement;
  expect(sheet.querySelector('h3')!.textContent).toBe('Your version and the version on disk');
  expect(Array.from(sheet.querySelectorAll('[data-diff]')).map((r) => [r.getAttribute('data-diff'), r.textContent]))
    .toEqual([['head', 'Line 2'], ['del', '− two'], ['add', '+ TWO']]);
  expect(Array.from(sheet.querySelectorAll('p')).map((p) => p.textContent)).toContain('Red is on disk. Green is yours.');
  expect(Array.from(sheet.querySelectorAll('button')).map((b) => b.textContent))
    .toEqual(['Save my version', 'Use the version on disk']);
});

test('lineDiff finds a changed, an added and a removed line, and treats CRLF as a line end', () => {
  expect(lineDiff('a\r\nb\r\nc\r\n', 'a\r\nb\r\nc\r\n')).toEqual([]);
  expect(lineDiff('a\nb\nc\n', 'a\nc\nd\n')).toEqual([
    { kind: 'head', text: 'Line 2' }, { kind: 'del', text: '− b' },
    { kind: 'head', text: 'Line 4' }, { kind: 'add', text: '+ d' },
  ]);
});

test('a rendered Markdown file draws its heading as h3, and raw script markup as text', () => {
  const text = '# Plan\n\n<script>window.__ran = 1</script>\n';
  const { root } = mount(view({ rendered: true, doc: doc({ loaded: text, total: text.length, bytes: text.length }) }));
  const md = root.querySelector('[data-file-rendered]') as HTMLElement;
  expect(md.querySelector('h3')!.textContent).toBe('Plan');
  expect(md.querySelector('script')).toBeNull();
  expect(md.textContent).toContain('<script>window.__ran = 1</script>');
  expect((window as unknown as { __ran?: number }).__ran).toBeUndefined();
});

// Mutation: open a rendered link with a chat origin.
test('a rendered link calls the one open handler with its file origin', () => {
  const text = '[next](b.md)';
  const v = view({ modelId: 'm1', rendered: true, doc: doc({ modelId: 'm1', loaded: text, bytes: text.length, total: text.length }),
    links: new Map([['b.md', 'notes/b.md']]) });
  const { root, h } = mount(v);
  (root.querySelector('[data-path-link="notes/b.md"]') as HTMLElement).click();
  expect(h.onOpenFile).toHaveBeenCalledWith('m1', 'notes/b.md', { kind: 'file', path: 'notes/ideas.md' });
});

test('a link in the rendered view opens the file it was resolved to, and a later answer upgrades in place', () => {
  const h = handlers();
  const { root } = mount(view({ rendered: true }), h);
  const md = root.querySelector('[data-file-rendered]');
  expect(root.querySelector('[data-path-link]')).toBeNull();
  renderEditorScreen(root, view({ rendered: true, links: new Map([['src/main.rs', 'notes/src/main.rs']]) }), h);
  expect(root.querySelector('[data-file-rendered]')).toBe(md);
  (root.querySelector('[data-path-link="notes/src/main.rs"]') as HTMLElement).click();
  expect(h.onOpenFile).toHaveBeenCalledWith('weekly-1', 'notes/src/main.rs', { kind: 'file', path: 'notes/ideas.md' });
});

test('link candidates are asked relative to the file folder first, and that answer wins', () => {
  expect(linkSpellings('notes/ideas.md', 'plan.md')).toEqual(['notes/plan.md', 'plan.md']);
  expect(linkSpellings('ideas.md', 'plan.md')).toEqual(['plan.md']);
  expect(linkSpellings('notes/ideas.md', '/etc/x.md')).toEqual(['/etc/x.md']);
  const map = linkTargets('notes/ideas.md', ['plan.md', 'src/main.rs'], {
    'notes/plan.md': 'notes/plan.md', 'plan.md': 'plan.md', 'src/main.rs': 'src/main.rs',
  });
  expect([...map]).toEqual([['plan.md', 'notes/plan.md'], ['src/main.rs', 'src/main.rs']]);
});

test('the editor survives redraws, takes later windows, and holds the whole file once complete', () => {
  const h = handlers();
  const part = doc({ loaded: 'first\n', bytes: 6, total: 12, complete: false });
  const { root } = mount(view({ doc: part }), h);
  const host = root.querySelector('[data-editor-host]');
  const handle = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  expect(editorCaughtUp(root, part)).toBe(true);
  const whole = doc({ loaded: 'first\nsecond', bytes: 12, total: 12, complete: true });
  expect(editorCaughtUp(root, whole)).toBe(false);
  renderEditorScreen(root, view({ doc: whole }), h);
  expect(root.querySelector('[data-editor-host]')).toBe(host);
  expect(handle.text()).toBe('first\nsecond');
  expect(handle.isDirty()).toBe(false);
  expect(editorCaughtUp(root, whole)).toBe(true);
});

test('nothing is mounted before the first window or before the editor bundle has loaded', () => {
  const { root } = mount(view({ doc: doc({ loaded: '', bytes: 0, complete: false }) }));
  expect(root.querySelector('[data-editor-host]')).toBeNull();
  expect(root.querySelector('[data-file-loading]')!.textContent).toBe('Loading…');
  const r2 = mount(view({ module: null })).root;
  expect(r2.querySelector('[data-editor-host]')).toBeNull();
});

test('the same file read again from the start gets a fresh editor', () => {
  const h = handlers();
  const { root } = mount(view(), h);
  const first = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  first.insertAtCursor('mine ');
  renderEditorScreen(root, view({ doc: doc({ loaded: '', bytes: 0, complete: false }) }), h);
  renderEditorScreen(root, view({ doc: doc({ loaded: 'disk\n', bytes: 5, total: 5 }) }), h);
  const second = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  expect(second).not.toBe(first);
  expect(second.text()).toBe('disk\n');
});

test('the editor is read-only while a save is in flight, and editable again after', () => {
  const h = handlers();
  const { root } = mount(view(), h);
  const handle = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  const saving = { save: { text: TEXT, textSha256: 'c'.repeat(64), uploadId: 'd'.repeat(32), parts: [TEXT] }, next: 0, leaveTo: { kind: 'back' as const }, base: 'a'.repeat(64) };
  renderEditorScreen(root, view({ doc: doc({ saving }) }), h);
  handle.insertAtCursor('x');
  expect(handle.text()).toBe(TEXT);
  renderEditorScreen(root, view(), h);
  handle.insertAtCursor('x');
  expect(handle.text()).toBe(`x${TEXT}`);
});

test('a failed save says so above the editor, and a file that stopped loading shows the reader\'s sentence, read-only', () => {
  const h = handlers();
  const { root } = mount(view({ doc: doc({ failed: true }) }), h);
  expect(root.querySelector('[data-file-failed]')!.textContent).toBe(FAILED_SAVE_LINE);
  expect(FAILED_SAVE_LINE).toBe('This file was not saved. Your changes are kept.');
  renderEditorScreen(root, view(), h);
  expect(root.querySelector('[data-file-failed]')).toBeNull();
  renderEditorScreen(root, view({ doc: doc({ complete: false, stuck: 'not_text' }) }), h);
  expect(root.querySelector('[data-reader-refused]')!.textContent).toBe(EDGE_REFUSAL_SENTENCE);
  const handle = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
  handle.insertAtCursor('x');
  expect(handle.text()).toBe(TEXT);
});

// Mutation: draw the retry as a bare line again, with no icon and no text button.
test('an unanswered read is the red message with a Try again text button that asks again', () => {
  const { root, h } = mount(view({ doc: doc({ complete: false, unanswered: true }) }));
  const line = root.querySelector<HTMLElement>('[data-file-unanswered]')!;
  expect(line.classList.contains('is-halt')).toBe(true);
  expect(line.firstElementChild!.tagName.toLowerCase()).toBe('svg');
  const retry = line.querySelector<HTMLButtonElement>('[data-file-retry]')!;
  expect(retry.classList.contains('btn--text')).toBe(true);
  expect(line.lastElementChild).toBe(retry);
  retry.click();
  expect(h.onEditorRetry).toHaveBeenCalledOnce();
});

test('Back, the switch and a typed path are reported, and the switch follows the screen, not the tap', () => {
  const { root, h } = mount(view());
  (root.querySelector('[data-file-back]') as HTMLElement).click();
  expect(h.onFileBack).toHaveBeenCalledOnce();
  expect(root.querySelector('[data-file-back]')!.textContent).toBe('Files');
  const sw = root.querySelector('[data-file-switch]') as HTMLInputElement;
  expect(sw.checked).toBe(false);
  sw.click();
  expect(h.onEditorSwitch).toHaveBeenCalledWith(true);
  expect(sw.checked).toBe(false);
  const path = root.querySelector('[data-file-path]') as HTMLInputElement;
  expect(path.value).toBe('notes/ideas.md');
  path.value = 'notes/plan.md ';
  path.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
  expect(h.onEditorPath).toHaveBeenCalledWith('notes/plan.md');
});

test('the dirty notice reaches the screen from the editor', async () => {
  const { root, h } = mount(view());
  editorIn(root, 'weekly-1', 'notes/ideas.md')!.insertAtCursor('x');
  await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  expect(h.onEditorDirty).toHaveBeenCalledWith(true);
});

const app = (over: Partial<AppScreenState> = {}): AppScreenState => ({
  modelId: 'weekly-1', path: 'site/index.html', screen: 'ab'.repeat(16), openNonce: 'n1', generation: 0,
  from: { kind: 'listing', folder: 'site' }, ...over,
});

function appHandlers(): Spied<AppFrameHandlers> {
  return {
    ...handlers(), onJumpTo: vi.fn(), onReadWindow: vi.fn(), onReaderIdle: vi.fn(),
  } as Spied<AppFrameHandlers>;
}

test('the app view source is this editor, under the one bar, and its switch reports through the editor', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  roots.push(root);
  const h = appHandlers();
  const html = '<h1>Hi</h1>\n';
  const src = view({
    path: 'site/index.html', switchable: false, back: 'Back',
    doc: doc({ path: 'site/index.html', from: { kind: 'app' }, loaded: html, total: html.length, bytes: html.length }),
  });
  renderAppFrame(root, app(), h, 'https://10.7.0.1:8443/');
  const sw = root.querySelector('[data-app-switch]') as HTMLInputElement;
  expect(sw.checked).toBe(true);
  sw.click();
  expect(h.onEditorSwitch).toHaveBeenCalledWith(false);
  renderAppFrame(root, app(), h, 'https://10.7.0.1:8443/', src);
  const pane = root.querySelector('[data-app-source-pane]') as HTMLElement;
  expect(pane.querySelector('[data-app-bar]')).not.toBeNull();
  expect(editorIn(pane, 'weekly-1', 'site/index.html')!.text()).toBe(html);
  expect((root.querySelector('[data-app-shell]') as HTMLElement).hidden).toBe(true);
  expect(sw.checked).toBe(false);
  expect(pane.querySelectorAll('.edit-bar [data-dictate]').length).toBe(1);
  renderAppFrame(root, app(), h, 'https://10.7.0.1:8443/', { ...src, doc: { ...src.doc, dirty: true } });
  expect(shown(root.querySelector('[data-file-undo]'))).toBe(true);
  expect(shown(sw.closest('label'))).toBe(false);
  (root.querySelector('[data-app-back]') as HTMLElement).click();
  expect(h.onFileBack).toHaveBeenCalledOnce();
  renderAppFrame(root, app(), h, 'https://10.7.0.1:8443/');
  expect(root.querySelector('[data-app-source-pane]')).toBeNull();
  expect((root.querySelector('[data-app-shell]') as HTMLElement).hidden).toBe(false);
  expect(sw.checked).toBe(true);
});

const TEX_SOURCE = '\\section{Introduction}\n';
const texView = (over: Partial<EditorDoc> = {}, v: Partial<EditorScreenView> = {}): EditorScreenView => view({
  path: 'paper/intro.tex', rendered: true, switchable: true,
  doc: doc({
    path: 'paper/intro.tex', loaded: TEX_SOURCE, total: TEX_SOURCE.length, bytes: TEX_SOURCE.length,
    resolved: { 'paper/intro.pdf': 'paper/intro.pdf' }, ...over,
  }),
  ...v,
});

test('a .tex file on App shows its PDF in the sandboxed viewer, and keeps it across a redraw', () => {
  const { root } = mount(texView({ pdf: { token: 'tok' } }));
  const frame = root.querySelector('[data-file-body] > iframe[data-pdf-frame]') as HTMLIFrameElement;
  expect(frame).not.toBe(null);
  expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
  expect(root.querySelector('[data-file-rendered]'), 'the TeX source is not rendered as Markdown').toBe(null);
  expect(root.querySelector('[data-edit-bar]')!.hasAttribute('hidden')).toBe(true);
  expect(shown(switchLabel(root))).toBe(true);
  expect((root.querySelector('[data-file-switch]') as HTMLInputElement).checked).toBe(true);
  renderEditorScreen(root, texView({ pdf: { token: 'tok' } }), handlers());
  expect(root.querySelector('iframe[data-pdf-frame]')).toBe(frame);
});

test('a .tex file waits for its PDF without waiting for its own text, and says when nothing came back', () => {
  const waiting = mount(texView({ pdf: {}, complete: false, loaded: '', bytes: 0 })).root;
  expect(waiting.querySelector('[data-file-loading]')).not.toBe(null);
  expect(waiting.querySelector('iframe')).toBe(null);
  const none = mount(texView({ pdf: { unanswered: true } })).root;
  expect(none.querySelector('iframe')).toBe(null);
  expect(none.querySelector('[data-file-pdf-unanswered]')?.textContent).toBe('Couldn\u2019t open. Try again.');
});

test('the viewer\u2019s failure is reported with its token, and App off takes the frame away', () => {
  const { root, h } = mount(texView({ pdf: { token: 'tok' } }));
  const frame = root.querySelector('iframe[data-pdf-frame]') as HTMLIFrameElement;
  window.dispatchEvent(new MessageEvent('message', { data: { t: 'fatal' }, source: frame.contentWindow }));
  expect(h.onPdfFailed).toHaveBeenCalledWith('tok');
  renderEditorScreen(root, texView({ pdf: { token: 'tok' } }, { rendered: false }), h);
  expect(root.querySelector('iframe')).toBe(null);
  expect(root.querySelector('[data-editor-host]')).not.toBe(null);
});

test('a .tex file without its PDF has no switch', () => {
  const { root } = mount(texView({ resolved: undefined, pdfMissing: true }, { rendered: false, switchable: false }));
  expect(shown(switchLabel(root))).toBe(false);
  expect(root.querySelector('iframe')).toBe(null);
});

test('the editor microphone keeps the focus on pointerdown and taps on pointerup with the editor on screen', () => {
  const h = { ...handlers(), onDictationTap: vi.fn() };
  const { root } = mount(view(), h);
  const mic = root.querySelector('.edit-bar [data-dictate]') as HTMLButtonElement;
  expect(mic.disabled).toBe(false);
  expect(mic.getAttribute('aria-label')).toBe('Dictate');
  const down = new Event('pointerdown', { bubbles: true, cancelable: true });
  mic.dispatchEvent(down);
  expect(down.defaultPrevented).toBe(true);
  expect(h.onDictationTap).not.toHaveBeenCalled();
  const up = new Event('pointerup', { bubbles: true, cancelable: true });
  mic.dispatchEvent(up);
  expect(h.onDictationTap).toHaveBeenCalledTimes(1);
  const [modelId, target, event] = h.onDictationTap.mock.calls[0]!;
  expect(modelId).toBe('weekly-1');
  expect(event).toBe(up);
  expect(target).toMatchObject({
    kind: 'editor', button: mic, editor: editorIn(root, 'weekly-1', 'notes/ideas.md'),
    shell: root.querySelector('[data-editor-host]'), status: root.querySelector('.edit-bar [data-dictation-status]'),
  });
});

test('the editor microphone is off while the file is read-only, and while no handler is given', () => {
  const h = { ...handlers(), onDictationTap: vi.fn() };
  const stuck = mount(view({ doc: doc({ stuck: 'not_text' }) }), h).root;
  expect((stuck.querySelector('.edit-bar [data-dictate]') as HTMLButtonElement).disabled).toBe(true);
  const plain = mount(view()).root;
  expect((plain.querySelector('.edit-bar [data-dictate]') as HTMLButtonElement).disabled).toBe(true);
});

// A recording holds fixed positions in the text. Undoing an earlier edit
// under it would move the text, and the words would land in the wrong place.
test('Undo does nothing while a recording is going into the editor, and the words land where the caret was', async () => {
  vi.useFakeTimers();
  try {
    let pcm!: (bytes: Uint8Array) => void;
    const transport = {
      finish: vi.fn(async () => {}), cancel: vi.fn(async () => {}), settle: vi.fn(),
      begin: () => 'nonce', acceptReady: () => {}, append: () => {},
    };
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => {
        pcm = cb;
        return Promise.resolve({ interrupted: new Promise<never>(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) });
      },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    const h = { ...handlers(), onDictationTap: vi.fn((m: string, t: never, e: PointerEvent) => controller.tap(m, t, e)) };
    const { root } = mount(view(), h);
    const handle = editorIn(root, 'weekly-1', 'notes/ideas.md')!;
    handle.insertAtCursor('typed ');
    renderEditorScreen(root, view({ doc: doc({ dirty: true }) }), h);
    expect(shown(undo(root))).toBe(true);

    const mic = root.querySelector('.edit-bar [data-dictate]') as HTMLButtonElement;
    const tapMic = () => {
      const up = new Event('pointerup', { bubbles: true, cancelable: true });
      Object.defineProperties(up, { isPrimary: { value: true }, button: { value: 0 }, pointerId: { value: 1 } });
      mic.dispatchEvent(up);
    };
    tapMic();
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    expect(controller.state).toBe('recording');
    controller.accept({ kind: 'dictation-partial', modelId: 'weekly-1', requestId: 'request-1', revision: 1,
      text: 'big', audioThroughMs: 10 });
    expect(handle.text()).toBe(`typed big${TEXT}`);

    undo(root)?.click();
    expect(handle.text()).toBe(`typed big${TEXT}`);

    tapMic();
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    controller.accept({ kind: 'dictation-final', modelId: 'weekly-1', requestId: 'request-1', revision: 2,
      text: 'big red' });
    await Promise.resolve(); await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(handle.text()).toBe(`typed big red${TEXT}`);
    undo(root)!.click();
    expect(handle.text()).toBe(`typed ${TEXT}`);
    controller.dispose();
  } finally {
    vi.useRealTimers();
  }
});

test('an edited .tex with its PDF keeps App beside Undo', () => {
  const { root, h } = mount(texView({ pdf: { token: 'tok' } }, { rendered: false }));
  const handle = editorIn(root, 'weekly-1', 'paper/intro.tex')!;
  handle.insertAtCursor('x');
  renderEditorScreen(root, texView({ pdf: { token: 'tok' }, dirty: true }, { rendered: false }), h);
  expect(shown(undo(root))).toBe(true);
  expect(shown(switchLabel(root))).toBe(true);
  expect(undo(root)!.nextElementSibling).toBe(switchLabel(root));
});

test('the editor offers suggestions for prose and none for code', () => {
  const content = (path: string) => {
    const { root } = mount(view({ path, doc: doc({ path }), switchable: false }));
    return root.querySelector('.cm-content')!.getAttribute('autocorrect');
  };
  expect(content('notes/ideas.md')).toBe('on');
  expect(content('paper/intro.tex')).toBe('on');
  expect(content('src/main.py')).toBe('off');
});
