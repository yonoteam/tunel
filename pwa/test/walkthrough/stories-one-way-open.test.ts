// @vitest-environment jsdom
// Mutations: omit app lastFile; route a reply PDF to Files; bypass preview backTo.
// The device story measures the screens; here real daemons supply apps and PDF bytes.
import { test, expect, vi } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { pdfFixture } from '../helpers/pdf-fixture.js';
import { EDIT_MAX_BYTES } from '../../src/model/editor-limits.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

function seedApps(stack: Stack): string {
  const work = path.join(stack.dir, 'work', 'alpha');
  const files = {
    'site/page.html': '<!doctype html><h1>ONE-WAY-PAGE</h1>',
    'paper.pdf': pdfFixture(1, 'paper'),
    'notes/a.md': '# Notes\n\n[paper](../paper.pdf)\n',
  };
  for (const [name, body] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(work, name)), { recursive: true });
    writeFileSync(path.join(work, name), body);
  }
  return work;
}

function seatOnStack(stack: Stack): void {
  const u = new URL(stack.httpsUrl);
  Object.assign(window.location, { href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
    host: u.host, hostname: u.hostname, port: u.port, pathname: '/' });
}

async function openChat(stack: Stack): Promise<{ phone: Phone; modelId: string }> {
  const modelId = await stack.startResident('alpha');
  const phone = new Phone(stack);
  await phone.open();
  seatOnStack(stack);
  await phone.until('alpha is listed', () => phone.$(`[data-model="${modelId}"]`));
  phone.openResident(modelId);
  await phone.until('chat is open', () => phone.$('[data-chat]'));
  await phone.untilTakesMessages(modelId);
  return { phone, modelId };
}

async function waitForFrame(phone: Phone): Promise<void> {
  // Noncompiled ports still run a real app; its settled refusal-to-frame proves
  // app_ready arrived, while process assertions below establish its lifetime.
  await phone.until('the app open has settled', () => {
    const status = phone.$('[data-app-status]');
    return phone.$('[data-app-frame]') || (status && status.getAttribute('data-app-state') === 'not-framable');
  });
}

async function tapEntry(phone: Phone, name: string): Promise<void> {
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`));
  phone.tap(`[data-entry="${name}"] .rowhit`);
}

async function pdfBytes(phone: Phone): Promise<string> {
  await phone.until('the PDF viewer is on screen', () => phone.$('iframe[data-pdf-frame]'));
  const frame = phone.$('iframe[data-pdf-frame]') as HTMLIFrameElement;
  expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
  expect(frame.getAttribute('src')).toBe('/pdf-viewer.html');
  const post = vi.spyOn(frame.contentWindow!, 'postMessage');
  try {
    window.dispatchEvent(new MessageEvent('message', { data: { t: 'ready' }, source: frame.contentWindow }));
    await phone.until('file bytes reach the viewer', () => post.mock.calls.length > 0);
    const [message, target, transfer] = post.mock.calls[0]! as unknown as [
      { t: string; bytes: ArrayBuffer }, string, ArrayBuffer[],
    ];
    expect(message.t).toBe('pdf');
    expect(target).toBe('*');
    expect(transfer).toEqual([message.bytes]);
    expect(phone.navigations).toEqual([]);
    return Buffer.from(message.bytes).toString('latin1');
  } finally { post.mockRestore(); }
}

runIf('open-page-from-reply', async () => {
  await story('open-page-from-reply', async (stack) => {
    const work = seedApps(stack);
    const { phone, modelId } = await openChat(stack);
    await stack.emitRecord(modelId, 'See `site/page.html`.');
    await phone.until('the reply links the page', () => phone.$('[data-path-link="site/page.html"]'));
    phone.tap('[data-path-link="site/page.html"]');
    await phone.until('the app opens', () => phone.$('[data-app-shell]'));
    await waitForFrame(phone);
    expect(phone.$('[data-app-back]')?.textContent).toBe('Chat');
    expect(stack.appProcesses().filter(p => p.cwd === path.join(work, 'site'))).toHaveLength(1);
    phone.tap('[data-app-back]');
    await phone.until('chat returns', () => phone.$('[data-chat]') && !phone.$('[data-app-shell]'));
    await phone.until('the app process has stopped', () => stack.appProcesses().length === 0);
    expect(phone.$('[data-open-last-file]')?.getAttribute('aria-label')).toBe('Open page.html again');
    phone.tap('[data-open-last-file]');
    await phone.until('forward opens the page again', () => phone.$('[data-app-shell]'));
    await waitForFrame(phone);
    expect(stack.appProcesses().filter(p => p.cwd === path.join(work, 'site'))).toHaveLength(1);
  }, { appPorts: 4 });
}, 120_000);

runIf('open-pdf-from-reply', async () => {
  await story('open-pdf-from-reply', async (stack) => {
    seedApps(stack);
    const { phone, modelId } = await openChat(stack);
    await stack.emitRecord(modelId, 'The paper is `paper.pdf`.');
    await phone.until('the reply links the PDF', () => phone.$('[data-path-link="paper.pdf"]'));
    phone.tap('[data-path-link="paper.pdf"]');
    await phone.until('the preview opens', () => phone.$('[data-preview-shell]'));
    expect(await pdfBytes(phone)).toBe(pdfFixture(1, 'paper'));
    expect(phone.$('[data-preview-back]')?.textContent).toBe('Chat');
    phone.tap('[data-preview-back]');
    await phone.until('chat returns', () => phone.$('[data-chat]'));
    expect(phone.$('[data-open-last-file]')?.getAttribute('aria-label')).toBe('Open paper.pdf again');
    phone.tap('[data-open-last-file]');
    expect(await pdfBytes(phone)).toBe(pdfFixture(1, 'paper'));
  });
}, 120_000);

runIf('open-pdf-from-markdown', async () => {
  await story('open-pdf-from-markdown', async (stack) => {
    seedApps(stack);
    const { phone, modelId } = await openChat(stack);
    phone.tap(`[data-open-files="${modelId}"]`);
    await tapEntry(phone, 'notes');
    await tapEntry(phone, 'a.md');
    await phone.until('the Markdown links the PDF', () => phone.$('[data-file-rendered] [data-path-link="paper.pdf"]'));
    phone.tap('[data-file-rendered] [data-path-link="paper.pdf"]');
    await phone.until('the preview opens', () => phone.$('[data-preview-shell]'));
    expect(phone.$('[data-preview-back]')?.textContent).toBe('File');
    expect(await pdfBytes(phone)).toBe(pdfFixture(1, 'paper'));
    phone.tap('[data-preview-back]');
    await phone.until('the original Markdown returns', () => phone.$('[data-file-rendered]'));
    expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe('notes/a.md');
    expect(phone.$('[data-file-rendered]')?.textContent).toContain('Notes');
  });
}, 120_000);

// Mutation: source-reader-drops-stack. A large first Source window used to
// discard the Markdown origin, so File Back reached Chat instead.
runIf('large-source-over-markdown-back', async () => {
  await story('large-source-over-markdown-back', async (stack) => {
    const work = seedApps(stack);
    const page = '<!doctype html><h1>LARGE-SOURCE-PAGE</h1>\n' + 'x'.repeat(EDIT_MAX_BYTES);
    writeFileSync(path.join(work, 'site/page.html'), page.slice(0, EDIT_MAX_BYTES + 1));
    const markdown = (heading: string) => `# ${heading}\n\n[page](../site/page.html)\n`;
    writeFileSync(path.join(work, 'notes/a.md'), markdown('Before'));
    const { phone, modelId } = await openChat(stack);
    phone.tap(`[data-open-files="${modelId}"]`);
    await tapEntry(phone, 'notes');
    await tapEntry(phone, 'a.md');
    for (const restoreApp of [false, true]) {
      await phone.until('Markdown links the large page', () => phone.$('[data-file-rendered] [data-path-link="site/page.html"]'));
      phone.tap('[data-file-rendered] [data-path-link="site/page.html"]');
      await waitForFrame(phone);
      phone.tap('[data-app-switch]');
      await phone.until('large Source is in the reader', () =>
        phone.$('[data-app-source-pane="reader"] .reader-slot')?.textContent?.includes('LARGE-SOURCE-PAGE'));
      expect(phone.$('[data-app-source-pane] [data-editor-host]')).toBeNull();
      expect(phone.$('[data-app-back]')?.textContent).toBe('File');
      if (restoreApp) {
        phone.tap('[data-app-switch]');
        await phone.until('the app is shown again', () => !phone.$('[data-app-source-pane]'));
        expect(phone.$('[data-app-back]')?.textContent).toBe('File');
      }
      const heading = restoreApp ? 'Fresh after App' : 'Fresh after Source';
      writeFileSync(path.join(work, 'notes/a.md'), markdown(heading));
      phone.tap('[data-app-back]');
      await phone.until('Back reaches a settled file or chat', () => phone.$('[data-file-rendered] h3') || phone.$('[data-chat]'));
      expect(phone.$('[data-file-rendered] h3')?.textContent).toBe(heading);
      expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe('notes/a.md');
      expect(phone.$('[data-app-shell]')).toBeNull();
      await phone.until('the app process has stopped', () => stack.appProcesses().length === 0);
    }
  }, { appPorts: 4 });
}, 120_000);
