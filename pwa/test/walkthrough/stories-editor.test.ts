// @vitest-environment jsdom
//
// The file screen against real daemons: the editor opens a file whole, every
// way out writes the edit as a signed save, and a file a resident changed in
// the meantime is never overwritten without the operator's choice. Typing is
// an input transaction on the real editor (`insertAtCursor`), the same path a
// keyboard or dictation takes. jsdom cannot show the touch behaviour; the
// device layer and the phone do.
//
// Keep helpers in this file or a plain module. Importing a test file would
// register its stories again.
import { test, expect } from 'vitest';
import { cpSync, lstatSync, mkdirSync, readFileSync, readlinkSync, symlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { editorIn } from '../../src/views/editor-screen.js';
import type { EditorHandle } from '../../src/editor/editor.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

/** App stories frame from the compiled range, as `isFramableAppOrigin` requires. */
const FRAMED = { appPorts: 4, framableAppPorts: true } as const;

function work(stack: Stack, resident: string): string {
  return path.join(stack.dir, 'work', resident);
}

/** Write before launch so the files exist when the session starts. */
function seed(stack: Stack, resident: string, files: Record<string, string>): string {
  const dir = work(stack, resident);
  for (const [name, body] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    writeFileSync(path.join(dir, name), body);
  }
  return dir;
}

async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

async function tapEntry(phone: Phone, name: string): Promise<void> {
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`), 15000);
  phone.tap(`[data-entry="${name}"] .rowhit`);
}

/** The editor holding `path` once its whole text has arrived. */
async function editorWith(phone: Phone, modelId: string, file: string, text: string): Promise<EditorHandle> {
  await phone.until(`${file} is in the editor`, () => editorIn(phone.root, modelId, file)?.text() === text, 15000);
  return editorIn(phone.root, modelId, file)!;
}

const disk = (dir: string, name: string): string => readFileSync(path.join(dir, name), 'utf8');

runIf('editor-open-edit-leave-saves: a file opened from the listing is edited, Back saves it and returns to the folder', async () => {
  await story('editor-open-edit-leave-saves', async (stack) => {
    const dir = seed(stack, 'alpha', { 'src/lib.rs': 'fn main() {}\n', 'src/other.rs': '// other\n' });
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'src');
    await tapEntry(phone, 'lib.rs');
    const editor = await editorWith(phone, modelId, 'src/lib.rs', 'fn main() {}\n');
    // Code has no rendered view: no switch, no Save, no Cancel, Back says Files.
    expect(phone.$('[data-file-switch]')).toBeNull();
    expect(phone.$('[data-file-back]')!.textContent).toBe('Files');
    expect(phone.all('button').map((b) => b.textContent?.trim())).not.toContain('Save');
    expect(phone.$('[data-file-title]')!.textContent).toBe('lib.rs');

    editor.insertAtCursor('// checked\n');
    await phone.until('Undo is offered for the change', () => phone.$('[data-file-undo]'), 10000);
    phone.tap('[data-file-back]');
    await phone.until('the folder is back', () => phone.$('[data-files-shell]') && phone.$('[data-entry="other.rs"]'), 15000);
    expect(disk(dir, 'src/lib.rs')).toBe('// checked\nfn main() {}\n');
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('src');
    expect(phone.$('[data-editor-screen]')).toBeNull();

    // Opened and left untouched, a file is never written.
    writeFileSync(path.join(dir, 'src/other.rs'), '// other, as the resident left it\n');
    await tapEntry(phone, 'other.rs');
    await editorWith(phone, modelId, 'src/other.rs', '// other, as the resident left it\n');
    writeFileSync(path.join(dir, 'src/other.rs'), '// changed again on disk\n');
    phone.tap('[data-file-back]');
    await phone.until('the folder is back again', () => phone.$('[data-entry="lib.rs"]'), 15000);
    expect(disk(dir, 'src/other.rs')).toBe('// changed again on disk\n');
    expect(phone.$('[data-file-sheet] .sheet')).toBeNull();
  });
}, 120000);

runIf('editor-link-back-to-chat: a file opened from a reply goes back to the chat, saving on the way', async () => {
  await story('editor-link-back-to-chat', async (stack) => {
    const dir = seed(stack, 'beta', { 'notes/todo.txt': 'one\n' });
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
    await phone.untilTakesMessages(modelId);
    await stack.emitRecord(modelId, 'The list is in `notes/todo.txt`.');
    await phone.until('the reply links the file', () => phone.$('[data-path-link="notes/todo.txt"]'), 15000);
    phone.tap('[data-path-link="notes/todo.txt"]');
    const editor = await editorWith(phone, modelId, 'notes/todo.txt', 'one\n');
    expect(phone.$('[data-files-shell]')).toBeNull();
    expect(phone.$('[data-file-back]')!.textContent).toBe('Chat');
    editor.insertAtCursor('zero\n');
    phone.tap('[data-file-back]');
    await phone.until('the chat is back', () => phone.$('[data-chat]') && phone.$('[data-path-link="notes/todo.txt"]'), 15000);
    expect(disk(dir, 'notes/todo.txt')).toBe('zero\none\n');
    expect(phone.$('[data-files-shell]')).toBeNull();
  });
}, 120000);

runIf('editor-forward-reopens-last: the forward bracket in the chat header reopens the last file', async () => {
  await story('editor-forward-reopens-last', async (stack) => {
    seed(stack, 'gamma', { 'plan.txt': 'PLAN-TEXT\n' });
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
    // Nothing has been opened from this resident yet.
    expect(phone.$('[data-open-last-file]')).toBeNull();
    await phone.untilTakesMessages(modelId);
    await stack.emitRecord(modelId, 'See `plan.txt`.');
    await phone.until('the reply links the file', () => phone.$('[data-path-link="plan.txt"]'), 15000);
    phone.tap('[data-path-link="plan.txt"]');
    await editorWith(phone, modelId, 'plan.txt', 'PLAN-TEXT\n');
    phone.tap('[data-file-back]');
    await phone.until('the chat is back', () => phone.$('[data-chat]'), 15000);

    await phone.until('the forward bracket is in the header', () => phone.$('[data-open-last-file]'), 10000);
    expect(phone.$('[data-open-last-file]')!.getAttribute('aria-label')).toBe('Open plan.txt again');
    phone.tap('[data-open-last-file]');
    await editorWith(phone, modelId, 'plan.txt', 'PLAN-TEXT\n');
    // Forward reopens it as from the chat, so Back returns there.
    expect(phone.$('[data-file-back]')!.textContent).toBe('Chat');
    phone.tap('[data-file-back]');
    await phone.until('the chat is back again', () => phone.$('[data-chat]'), 15000);
  });
}, 120000);

runIf('editor-conflict-keeps-disk: a resident write between open and leave raises the sheet, and the version on disk is kept', async () => {
  await story('editor-conflict-keeps-disk', async (stack) => {
    const dir = seed(stack, 'delta', { 'draft.txt': 'line one\nline two\n' });
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'draft.txt');
    const editor = await editorWith(phone, modelId, 'draft.txt', 'line one\nline two\n');
    editor.insertAtCursor('mine\n');
    // The resident saves a new version while the operator is editing.
    writeFileSync(path.join(dir, 'draft.txt'), 'line one\nthe resident\'s line two\n');
    phone.tap('[data-file-back]');
    await phone.until('the conflict sheet is up', () => phone.$('[data-file-conflict]'), 15000);
    const sheet = phone.$('[data-file-conflict]')!;
    expect(sheet.querySelector('h3')!.textContent).toBe('This file changed while you were editing');
    expect(sheet.querySelector('p')!.textContent)
      .toBe('delta saved a new version of draft.txt after you opened it. Nothing is lost yet.');
    expect(Array.from(sheet.querySelectorAll('button')).map((b) => b.textContent))
      .toEqual(['Compare the two versions', 'Save my version', 'Use the version on disk']);
    // Nothing was written over the resident's version.
    expect(disk(dir, 'draft.txt')).toBe('line one\nthe resident\'s line two\n');

    phone.tap('[data-file-compare-btn]');
    await phone.until('the comparison is drawn', () => phone.$('[data-file-compare]'), 15000);
    expect(phone.all('[data-diff="del"]').map((r) => r.textContent)).toContain('− the resident\'s line two');
    expect(phone.all('[data-diff="add"]').map((r) => r.textContent)).toContain('+ mine');

    phone.tap('[data-file-disk]');
    await phone.until('the leave carried on to the folder', () => phone.$('[data-files-shell]') && phone.$('[data-entry="draft.txt"]'), 15000);
    expect(disk(dir, 'draft.txt')).toBe('line one\nthe resident\'s line two\n');
    // Opened again, it is the resident's version, with no draft of the operator's.
    await tapEntry(phone, 'draft.txt');
    await editorWith(phone, modelId, 'draft.txt', 'line one\nthe resident\'s line two\n');
    expect(phone.$('[data-file-failed]')).toBeNull();
  });
}, 120000);

runIf('editor-markdown-app-switch: Markdown opens rendered, App off edits it, and the saved text is what is rendered', async () => {
  await story('editor-markdown-app-switch', async (stack) => {
    const dir = seed(stack, 'epsilon', {
      'notes/ideas.md': '# Weekly review\n\nSee [the plan](plan.md).\n',
      'notes/plan.md': '# The plan\n',
    });
    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'notes');
    await tapEntry(phone, 'ideas.md');
    await phone.until('the rendered view is drawn', () => phone.$('[data-file-rendered] h3'), 15000);
    expect(phone.$('[data-file-rendered] h3')!.textContent).toBe('Weekly review');
    const sw = () => phone.$('[data-file-switch]') as HTMLInputElement;
    expect(sw().checked).toBe(true);
    expect(sw().closest('label')!.textContent).toBe('App');
    // The rendered view has no bottom bar.
    expect((phone.$('[data-edit-bar]') as HTMLElement).hidden).toBe(true);

    phone.tap('[data-file-switch]');
    const editor = await editorWith(phone, modelId, 'notes/ideas.md', '# Weekly review\n\nSee [the plan](plan.md).\n');
    expect(sw().checked).toBe(false);
    expect((phone.$('[data-edit-bar]') as HTMLElement).hidden).toBe(false);
    expect(phone.all('[data-edit-bar] [data-dictate]')).toHaveLength(1);
    editor.insertAtCursor('# Weekly review, dictated\n\n');
    // While there are changes, Undo stands where the switch was.
    await phone.until('Undo replaces the switch', () => phone.$('[data-file-undo]') && !phone.$('[data-file-switch]'), 10000);
    phone.tap('[data-file-undo]');
    await phone.until('the switch is back', () => phone.$('[data-file-switch]') && !phone.$('[data-file-undo]'), 10000);
    expect(editor.isDirty()).toBe(false);
    // With nothing changed, App on shows the rendered view and writes nothing.
    phone.tap('[data-file-switch]');
    await phone.until('the rendered view is back', () => phone.$('[data-file-rendered] h3'), 10000);
    expect(disk(dir, 'notes/ideas.md')).toBe('# Weekly review\n\nSee [the plan](plan.md).\n');

    // The switch is not on the bar while there are changes, so an edit is
    // saved by leaving: Back here.
    phone.tap('[data-file-switch]');
    const again = await editorWith(phone, modelId, 'notes/ideas.md', '# Weekly review\n\nSee [the plan](plan.md).\n');
    again.insertAtCursor('Added at the top.\n\n');
    await phone.until('Undo is offered again', () => phone.$('[data-file-undo]'), 10000);
    phone.tap('[data-file-back]');
    await phone.until('back at the folder', () => phone.$('[data-entry="plan.md"]'), 15000);
    expect(disk(dir, 'notes/ideas.md')).toBe('Added at the top.\n\n# Weekly review\n\nSee [the plan](plan.md).\n');

    await tapEntry(phone, 'ideas.md');
    await phone.until('the saved text is rendered', () => phone.$('[data-file-rendered]')?.textContent?.includes('Added at the top.'), 15000);
    // A link in the rendered view is resolved from the file's folder first,
    // and Back from the linked file returns to this one.
    await phone.until('the link resolves', () => phone.$('[data-path-link="notes/plan.md"]'), 15000);
    phone.tap('[data-path-link="notes/plan.md"]');
    await phone.until('the linked file is rendered', () => phone.$('[data-editor-path="notes/plan.md"] [data-file-rendered] h3'), 15000);
    expect(phone.$('[data-file-back]')!.textContent).toBe('ideas.md');
    phone.tap('[data-file-back]');
    await phone.until('back on the first file', () => phone.$('[data-editor-path="notes/ideas.md"] [data-file-rendered]'), 15000);
  });
}, 150000);

runIf('editor-html-switch-to-source-and-save: the App switch off edits the page, Back saves it, and on keeps the frame', async () => {
  // The stack's directory carries the story's name into socket paths, so a
  // shorter one keeps them under SUN_LEN.
  await story('editor-html-source', async (stack) => {
    const dir = work(stack, 'zeta');
    mkdirSync(dir, { recursive: true });
    cpSync(path.join(__dirname, 'fixtures', 'apps'), dir, { recursive: true });
    const page = readFileSync(path.join(dir, 'pages', 'page.html'), 'utf8');
    const modelId = await stack.startResident('zeta');
    const phone = new Phone(stack);
    await phone.open();
    const u = new URL(stack.httpsUrl);
    Object.assign(window.location, {
      href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
      host: u.host, hostname: u.hostname, port: u.port, pathname: '/',
    });
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'pages');
    await tapEntry(phone, 'page.html');
    await phone.until('the app is framed', () => phone.$('iframe[data-app-frame]')?.getAttribute('src'), 45000);
    const frame = phone.$('iframe[data-app-frame]');
    const appSwitch = () => phone.$('[data-app-switch]') as HTMLInputElement;
    expect(appSwitch().checked).toBe(true);

    phone.tap('[data-app-switch]');
    const editor = await editorWith(phone, modelId, 'pages/page.html', page);
    expect(phone.$('[data-app-source-pane] [data-editor-host]')).not.toBeNull();
    expect((phone.$('[data-app-shell]') as HTMLElement).hidden).toBe(true);
    editor.insertAtCursor('<!-- edited on the phone -->\n');
    await phone.until('Undo stands where the switch was', () => phone.$('[data-file-undo]') && !phone.$('[data-app-switch]'), 10000);

    // The app view's Back is a leave too: it saves, then stops the app.
    phone.tap('[data-app-back]');
    await phone.until('back at the folder', () => phone.$('[data-files-shell]') && phone.$('[data-entry="page.html"]'), 15000);
    expect(disk(dir, 'pages/page.html')).toBe(`<!-- edited on the phone -->\n${page}`);

    // Open it again: App off and on with no change writes nothing and keeps the frame.
    await tapEntry(phone, 'page.html');
    await phone.until('the app is framed again', () => phone.$('iframe[data-app-frame]')?.getAttribute('src'), 45000);
    const again = phone.$('iframe[data-app-frame]');
    expect(again).not.toBe(frame);
    phone.tap('[data-app-switch]');
    await editorWith(phone, modelId, 'pages/page.html', `<!-- edited on the phone -->\n${page}`);
    phone.tap('[data-app-switch]');
    await phone.until('the app is back', () => phone.$('[data-app-source-pane]') === null, 10000);
    expect(phone.$('iframe[data-app-frame]')).toBe(again);
    expect(appSwitch().checked).toBe(true);
    expect(disk(dir, 'pages/page.html')).toBe(`<!-- edited on the phone -->\n${page}`);
  }, FRAMED);
}, 150000);

runIf('editor-typed-path: a text file typed into the path field opens in the editor, and Back returns to its folder', async () => {
  await story('editor-typed-path', async (stack) => {
    seed(stack, 'eta', { 'src/lib.rs': 'fn lib() {}\n', 'top.txt': 'top\n' });
    const modelId = await stack.startResident('eta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await phone.until('the root is listed', () => phone.$('[data-entry="top.txt"]'), 15000);
    const input = phone.$('[data-files-path]') as HTMLInputElement;
    input.focus();
    input.value = 'src/lib.rs';
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await editorWith(phone, modelId, 'src/lib.rs', 'fn lib() {}\n');
    expect(phone.$('[data-reader]')).toBeNull();
    expect(phone.$('[data-file-back]')!.textContent).toBe('Files');
    phone.tap('[data-file-back]');
    await phone.until('the file\'s folder is listed', () =>
      phone.$('[data-files-shell]') && (phone.$('[data-files-path]') as HTMLInputElement).value === 'src'
      && phone.$('[data-entry="lib.rs"]'), 15000);
  });
}, 120000);

runIf('editor-failed-save-draft: a save that got no answer keeps the draft, which is back in the editor when the file is opened again', async () => {
  await story('editor-failed-save', async (stack) => {
    const dir = seed(stack, 'theta', { 'keep.txt': 'disk text\n' });
    const modelId = await stack.startResident('theta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'keep.txt');
    const editor = await editorWith(phone, modelId, 'keep.txt', 'disk text\n');
    // Every save part goes nowhere, and its deadline is now.
    let dropped = 0;
    phone.asThisDevice((conn) => {
      const hook = conn as unknown as { txSend(msg: { op: string; frame?: { type: string } }): void; writeAnswerTimeoutMs: number };
      const send = hook.txSend.bind(conn);
      hook.txSend = (msg) => { if (msg.frame?.type === 'write_file') { dropped++; return; } send(msg); };
      hook.writeAnswerTimeoutMs = 0;
    });
    editor.insertAtCursor('my words ');
    phone.tap('[data-file-back]');
    await phone.until('the leave went on without the save', () => phone.$('[data-entry="keep.txt"]') && !phone.$('[data-editor-screen]'), 15000);
    expect(dropped).toBeGreaterThan(0);
    expect(disk(dir, 'keep.txt')).toBe('disk text\n');

    // Opened again, the draft is in the editor, with the line saying so.
    await tapEntry(phone, 'keep.txt');
    const again = await editorWith(phone, modelId, 'keep.txt', 'my words disk text\n');
    expect(phone.$('[data-file-failed]')!.textContent).toContain('This file was not saved. Your changes are kept.');
    await phone.until('Undo is offered for the draft', () => phone.$('[data-file-undo]'), 10000);
    // Undo takes the draft back to the text on disk.
    phone.tap('[data-file-undo]');
    expect(again.text()).toBe('disk text\n');
  });
}, 120000);

runIf('editor-md-link-app: a page linked from rendered Markdown opens as its app, App off shows the page, and Back returns to the Markdown', async () => {
  await story('editor-md-app', async (stack) => {
    const dir = work(stack, 'iota');
    mkdirSync(dir, { recursive: true });
    cpSync(path.join(__dirname, 'fixtures', 'apps'), dir, { recursive: true });
    writeFileSync(path.join(dir, 'pages', 'guide.md'), '# Guide\n\nOpen [the page](page.html).\n');
    const page = readFileSync(path.join(dir, 'pages', 'page.html'), 'utf8');
    const modelId = await stack.startResident('iota');
    const phone = new Phone(stack);
    await phone.open();
    const u = new URL(stack.httpsUrl);
    Object.assign(window.location, {
      href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
      host: u.host, hostname: u.hostname, port: u.port, pathname: '/',
    });
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'pages');
    await tapEntry(phone, 'guide.md');
    await phone.until('the link resolves', () => phone.$('[data-path-link="pages/page.html"]'), 15000);
    phone.tap('[data-path-link="pages/page.html"]');
    await phone.until('the page opens as its app', () => phone.$('[data-app-shell]'), 15000);
    phone.tap('[data-app-switch]');
    await editorWith(phone, modelId, 'pages/page.html', page);
    expect(phone.$('[data-app-source-pane] [data-editor-host]')).not.toBeNull();
    phone.tap('[data-app-back]');
    await phone.until('the Markdown is back, rendered', () =>
      !phone.$('[data-app-shell]') && phone.$('[data-editor-path="pages/guide.md"] [data-file-rendered] h3'), 15000);
  }, FRAMED);
}, 150000);

runIf('editor-symlink: a file reached through a link opens under the name tapped, saves into the file it names, and the link stays a link', async () => {
  await story('editor-symlink', async (stack) => {
    const text = '# Top\n\nThe top file.\n';
    const dir = seed(stack, 'kappa', { 'docs/TOP.md': text });
    symlinkSync('docs/TOP.md', path.join(dir, 'TOP.md'));
    const isLink = () => lstatSync(path.join(dir, 'TOP.md')).isSymbolicLink() && readlinkSync(path.join(dir, 'TOP.md')) === 'docs/TOP.md';
    const rendered = (file: string) => phone.$(`[data-editor-path="${file}"] [data-file-rendered]`)?.textContent ?? '';
    const modelId = await stack.startResident('kappa');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    // From the listing: the server answers under the name the link resolves
    // to, and the editor still takes the text under the name tapped.
    await tapEntry(phone, 'TOP.md');
    await phone.until('the linked file is rendered', () => rendered('TOP.md').includes('The top file.'), 15000);
    expect(phone.$('[data-file-title]')!.textContent).toBe('TOP.md');
    phone.tap('[data-file-switch]');
    const editor = await editorWith(phone, modelId, 'TOP.md', text);
    editor.insertAtCursor('Edited through the link.\n');
    await phone.until('Undo is offered for the change', () => phone.$('[data-file-undo]'), 10000);
    phone.tap('[data-file-back]');
    await phone.until('the folder is back', () => phone.$('[data-files-shell]') && phone.$('[data-entry="docs"]'), 15000);
    expect(disk(dir, 'docs/TOP.md')).toBe(`Edited through the link.\n${text}`);
    expect(isLink()).toBe(true);

    // A typed path.
    const input = phone.$('[data-files-path]') as HTMLInputElement;
    input.focus();
    input.value = 'TOP.md';
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await phone.until('the typed link is rendered', () => rendered('TOP.md').includes('Edited through the link.'), 15000);
    phone.tap('[data-file-back]');
    await phone.until('the folder is back again', () => phone.$('[data-files-shell]') && phone.$('[data-entry="docs"]'), 15000);

    // Forward, from the chat header.
    phone.tap('[data-files-back]');
    await phone.until('the chat is back', () => phone.$('[data-chat]') && phone.$('[data-open-last-file]'), 15000);
    expect(phone.$('[data-open-last-file]')!.getAttribute('aria-label')).toBe('Open TOP.md again');
    phone.tap('[data-open-last-file]');
    await phone.until('forward renders the link', () => rendered('TOP.md').includes('Edited through the link.'), 15000);
    phone.tap('[data-file-back]');
    await phone.until('the chat is back again', () => phone.$('[data-chat]'), 15000);

    // A reply naming the link draws it as the file it resolves to.
    await phone.untilTakesMessages(modelId);
    await stack.emitRecord(modelId, 'Read `TOP.md` first.');
    await phone.until('the reply links the file', () => phone.$('[data-path-link="docs/TOP.md"]'), 15000);
    phone.tap('[data-path-link="docs/TOP.md"]');
    await phone.until('the reply link is rendered', () => rendered('docs/TOP.md').includes('Edited through the link.'), 15000);
    phone.tap('[data-file-back]');
    await phone.until('the chat is back a third time', () => phone.$('[data-chat]'), 15000);
    expect(isLink()).toBe(true);
  });
}, 150000);
