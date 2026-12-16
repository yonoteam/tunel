// Confirmed only in simulator (WebKit, iPhone metrics) with synthetic pointer
// events. Whole-screen and PDF pinch, iOS focus zoom and physical touch remain
// unverified on a phone. The viewport assertion measures policy, not a pinch.
// Mutations: Settings heading size changed; page zoom always false, ignoring editor,
// or true for manifest apps; preview Back always Files; file origin named by
// pathname; PDF lastFile omitted; minimum zoom 100%; scale cached across opens.
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import type { Stack } from '../walkthrough/server.js';
import { deviceCanRun } from './prerequisites.js';
import { pdfFixture } from '../helpers/pdf-fixture.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const FRAME = 'iframe[data-app-frame]';
const IDEAS = '# Ideas\n\nA small review tool.\n\n[paper](../paper.pdf)\n\n[page](../site/page.html)\n';

function seedApps(stack: Stack): string {
  const work = path.join(stack.dir, 'work', 'alpha');
  for (const [name, body] of Object.entries({
    'site/page.html': '<!doctype html><meta name="viewport" content="width=device-width"><h1>ONE-WAY-PAGE</h1>',
    'app/tunel-app.toml': 'name = "Manifest app"\n[static]\nentry = "index.html"\n',
    'app/index.html': '<!doctype html><h1>ONE-WAY-APP</h1>',
    'paper.pdf': pdfFixture(1, 'paper'),
    'notes/ideas.md': IDEAS,
  })) {
    mkdirSync(path.dirname(path.join(work, name)), { recursive: true });
    writeFileSync(path.join(work, name), body);
  }
  return work;
}

async function viewport(screen: Screen): Promise<string> {
  return screen.page.evaluate(() => (document.querySelector('meta[name=viewport]') as HTMLMetaElement).content);
}

async function back(screen: Screen, selector: string, label: string): Promise<void> {
  expect(await screen.page.locator(selector).innerText()).toBe(label);
  const b = await screen.box(selector);
  expect(b.width, `${selector} width`).toBeGreaterThanOrEqual(44);
  expect(b.height, `${selector} height`).toBeGreaterThanOrEqual(44);
}

async function forward(screen: Screen, file: string): Promise<void> {
  await screen.waitForSelector('[data-open-last-file]');
  expect(await screen.page.locator('[data-open-last-file]').getAttribute('aria-label'))
    .toBe(`Open ${file.split('/').at(-1)} again`);
  expect(await screen.page.locator('[data-open-last-file]').getAttribute('data-last-file-path')).toBe(file);
}

async function waitForFrame(screen: Screen, text: string): Promise<void> {
  await screen.waitForSelector(FRAME);
  await screen.waitForFrameText(FRAME, text);
}

async function font(screen: Screen, selector: string): Promise<string> {
  return screen.page.locator(selector).first().evaluate(el => getComputedStyle(el).fontSize);
}

async function pinch(screen: Screen, start: number, end: number): Promise<void> {
  await screen.page.evaluate(({ start, end }) => {
    const body = document.querySelector('[data-file-body]')!;
    const send = (type: string, id: number, x: number) => body.dispatchEvent(new PointerEvent(type,
      { bubbles: true, pointerId: id, pointerType: 'touch', clientX: x, clientY: 240 }));
    send('pointerdown', 101, 80);
    send('pointerdown', 102, 80 + start);
    send('pointermove', 102, 80 + end);
    send('pointerup', 102, 80 + end);
    send('pointerup', 101, 80);
  }, { start, end });
}

// Check initial zoomed layout and the measured alignment after a mounted-editor
// pinch. This checks visible geometry, not whether requestMeasure is necessary.
// Mutation: displace the 50% editor gutters by 8px.
async function editorGeometry(screen: Screen, size: number) {
  const measure = () => screen.page.evaluate(() => {
    const lines = [...document.querySelectorAll('.cm-line')].slice(0, 3);
    const gutters = [...document.querySelectorAll('.cm-lineNumbers .cm-gutterElement')];
    if (lines.length !== 3 || lines.some((_, i) => !gutters.some(g => g.textContent === String(i + 1)))) return [];
    return lines.map((line, i) => {
      const a = line.getBoundingClientRect();
      const b = gutters.find(g => g.textContent === String(i + 1))!.getBoundingClientRect();
      return {
        line: i + 1, textY: a.y, textHeight: a.height, gutterY: b.y, gutterHeight: b.height,
        lineHeight: Number.parseFloat(getComputedStyle(line).lineHeight),
      };
    });
  });
  let geometry: Awaited<ReturnType<typeof measure>> = [];
  try {
    await screen.waitFor(async () => {
      geometry = await measure();
      return geometry.length === 3 && geometry.every(g =>
        Math.abs(g.textY - g.gutterY) < 1
        && Math.abs(g.textHeight - g.gutterHeight) < 1
        && Math.abs(g.textHeight - g.lineHeight) < 0.5);
    }, `editor lines and numbers to align at ${size}px`);
  } catch (error) {
    throw new Error(`${(error as Error).message}\nlast geometry: ${JSON.stringify(geometry)}`);
  }
  return geometry;
}

runIf('one-way-open', async () => {
  await deviceStory('one-way-open', async (stack, screen) => {
    const work = seedApps(stack);
    const modelId = await stack.startResident('alpha');
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    await screen.page.locator('[data-open-settings]').tap();
    await screen.waitForSelector('[data-settings] h2');
    // Measured on main 1d2c3a4f in WebKit at these same metrics.
    // Dropping :is from the Markdown reset survives: .session-top h2 wins.
    // Changing that winning size proves this baseline assertion detects drift.
    expect(await font(screen, '[data-settings] h2')).toBe('16px');
    await screen.page.locator('[data-settings-back]').tap();
    await screen.tap('alpha');
    await screen.waitForSelector('[data-chat]');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'See `site/page.html`. The app is `app/index.html`. The paper is `paper.pdf`.');
    const reply = async (file: string): Promise<void> => {
      const selector = `.tline.is-model [data-path-link="${file}"] code`;
      await screen.waitForSelector(selector);
      await screen.page.locator(selector).tap();
    };
    const shot = async (name: string): Promise<void> => {
      await screen.shot(name, { fullPage: false });
    };
    const chatBack = async (selector: string): Promise<void> => {
      await back(screen, selector, 'Chat');
      await screen.page.locator(selector).tap();
      await screen.waitForSelector('[data-chat]');
      expect(await viewport(screen)).toContain('maximum-scale=1');
    };

    await reply('site/page.html');
    await waitForFrame(screen, 'ONE-WAY-PAGE');
    expect(await viewport(screen)).not.toContain('maximum-scale');
    await back(screen, '[data-app-back]', 'Chat');
    await screen.assertNoOverflow();
    await shot('page-from-reply');
    await chatBack('[data-app-back]');
    await forward(screen, 'site/page.html');
    await shot('chat-with-forward');
    await screen.page.locator('[data-open-last-file]').tap();
    await waitForFrame(screen, 'ONE-WAY-PAGE');
    expect(await viewport(screen)).not.toContain('maximum-scale');
    await screen.page.locator('[data-app-switch]').tap();
    await screen.waitForSelector('[data-app-source-pane] .cm-line');
    expect(await viewport(screen)).toContain('maximum-scale=1');
    await back(screen, '[data-app-back]', 'Chat');
    await shot('page-source-locked');
    await screen.page.locator('[data-app-switch]').tap();
    await waitForFrame(screen, 'ONE-WAY-PAGE');
    expect(await viewport(screen)).not.toContain('maximum-scale');
    await chatBack('[data-app-back]');

    await reply('app/index.html');
    await waitForFrame(screen, 'ONE-WAY-APP');
    expect(await viewport(screen)).toContain('maximum-scale=1');
    await back(screen, '[data-app-back]', 'Chat');
    await shot('app-stays-locked');
    await chatBack('[data-app-back]');

    await reply('paper.pdf');
    await screen.waitForSelector('[data-preview-shell]');
    await back(screen, '[data-preview-back]', 'Chat');
    await shot('pdf-from-reply');
    await chatBack('[data-preview-back]');
    await forward(screen, 'paper.pdf');
    await shot('chat-with-forward-after-pdf');
    await screen.page.locator('[data-open-last-file]').tap();
    await screen.waitForSelector('[data-preview-shell][data-preview-file="paper.pdf"]');
    await chatBack('[data-preview-back]');

    await screen.page.locator('[data-open-files]').tap();
    await screen.waitForSelector('[data-entry="notes"]');
    await screen.tap('notes');
    await screen.waitForSelector('[data-entry="ideas.md"]');
    await screen.tap('ideas.md');
    await screen.waitForSelector('[data-file-rendered].md p');
    await back(screen, '[data-file-back]', 'Files');
    await shot('markdown-from-files');
    await screen.page.locator('[data-file-rendered] [data-path-link="paper.pdf"] .path-link-label').tap();
    await screen.waitForSelector('[data-preview-shell]');
    await back(screen, '[data-preview-back]', 'File');
    await shot('pdf-from-markdown');
    await screen.page.locator('[data-preview-back]').tap();
    await screen.waitForSelector('[data-file-rendered]');
    expect(await screen.page.locator('[data-file-path]').inputValue()).toBe('notes/ideas.md');
    await screen.page.locator('[data-file-rendered] [data-path-link="site/page.html"] .path-link-label').tap();
    await waitForFrame(screen, 'ONE-WAY-PAGE');
    await back(screen, '[data-app-back]', 'File');
    await shot('page-from-markdown');
    await screen.page.locator('[data-app-back]').tap();
    await screen.waitForSelector('[data-file-rendered].md p');
    expect(await screen.page.locator('[data-file-path]').inputValue()).toBe('notes/ideas.md');

    const locked = await viewport(screen);
    expect(locked).toContain('maximum-scale=1');
    const nav = await screen.box('[data-editor-screen] > [data-session-top]');
    await pinch(screen, 100, 200);
    await screen.waitFor(async () => await font(screen, '[data-file-rendered].md p') === '32px', 'Markdown text to double');
    expect((await screen.box('[data-editor-screen] > [data-session-top]')).height).toBe(nav.height);
    expect(await viewport(screen)).toBe(locked);
    await back(screen, '[data-file-back]', 'Files');
    await shot('markdown-zoomed');
    await screen.page.locator('[data-file-switch]').tap();
    await screen.waitForSelector('.cm-line');
    expect(await font(screen, '.cm-line')).toBe('26px');
    const at200 = await editorGeometry(screen, 26);
    const geometryPath = path.join(path.dirname(await screen.shot('editor-alignment', { fullPage: false })), 'editor-geometry.json');
    const tapped = screen.page.locator('.cm-line').nth(2);
    const before = await tapped.innerText();
    await tapped.tap();
    await screen.page.keyboard.type('Z');
    expect(await tapped.innerText()).toContain('Z');
    expect((await tapped.innerText()).replace('Z', '')).toBe(before);
    expect((await screen.page.locator('.cm-content').innerText()).split('Z')).toHaveLength(2);
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await back(screen, '[data-file-back]', 'Files');
    await shot('editor-zoomed');
    await pinch(screen, 200, 50);
    await screen.waitFor(async () => await font(screen, '.cm-line') === '6.5px', 'editor text to reach 50 percent');
    expect(await viewport(screen)).toBe(locked);
    const at50 = await editorGeometry(screen, 6.5);
    writeFileSync(geometryPath, JSON.stringify({ at200, at50 }, null, 2));
    await back(screen, '[data-file-back]', 'Files');
    await shot('editor-at-50');
    await screen.page.locator('[data-file-back]').tap();
    await screen.waitForSelector('[data-entry="ideas.md"]');
    expect(readFileSync(path.join(work, 'notes/ideas.md'), 'utf8').split('\n')[2]).toContain('Z');
    await screen.tap('ideas.md');
    await screen.waitForSelector('[data-file-rendered].md p');
    expect(await font(screen, '[data-file-rendered].md p')).toBe('16px');
    await back(screen, '[data-file-back]', 'Files');
    await shot('markdown-back-to-100');
  }, { appPorts: 4, framableAppPorts: true }, { device: 'iPhone XR' });
}, 180_000);
