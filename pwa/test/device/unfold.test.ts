// A closed disclosure in a red or yellow message keeps the message's own
// spacing: the same banner with and without it has the same height and its
// text starts at the same distance from the rounded edge. Measured in WebKit
// at the Home Screen app's size, against the shipped stylesheet.
//
// The banners are drawn by the real `unfold` and `dismissible` from
// `src/views/parts.ts`, bundled here and evaluated in the page, so this story
// does not wait for a later screen to draw one. The stylesheet is the built
// one the stack serves: build before running.
import { test, expect, afterEach } from 'vitest';
import * as esbuild from 'esbuild';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, HOME_SCREEN } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

async function partsBundle(): Promise<string> {
  const out = await esbuild.build({
    entryPoints: [path.resolve(__dirname, '../../src/views/parts.ts')],
    bundle: true, format: 'iife', globalName: 'TunelParts', target: 'es2022', write: false,
  });
  return `${out.outputFiles[0]!.text}\nwindow.TunelParts = TunelParts;`;
}

interface Measure {
  height: number; textLeft: number; textTop: number;
  summaryHeight: number | null; summaryTop: number | null; summaryLeft: number | null; summaryWidth: number | null;
}

// Mutation: give `.unfold-row` real vertical padding inside a banner (drop
// its negative margin). The banner with the closed disclosure grows taller.
runIf('a closed ▸ in a red or yellow message keeps the message’s spacing', async () => {
  await deviceStory('unfold-spacing', async (_stack, screen) => {
    await screen.open();
    const page = screen.page;
    expect(page.viewportSize()).toEqual({ width: 414, height: 896 });
    await page.waitForSelector('[data-home-top]');
    await page.evaluate(await partsBundle());
    await page.evaluate(() => {
      type Parts = typeof import('../../src/views/parts.js');
      const P = (window as unknown as { TunelParts: Parts }).TunelParts;
      // Drawn beside the app's root, never inside it, so no render of the
      // landing replaces these banners while they are measured.
      const stage = document.createElement('div');
      stage.setAttribute('data-unfold-stage', '');
      stage.style.cssText = 'position:fixed;inset:0;z-index:50;overflow:auto;background:var(--surface);padding-top:20px;';
      // The picker's red line is a plain block of words, not a statusbanner.
      const kinds = [
        { id: 'red', cls: 'statusbanner is-halt', main: 's-main', attr: null },
        { id: 'grey', cls: 'statusbanner is-pending', main: 's-main', attr: null },
        { id: 'picker', cls: 'browse-error', main: '', attr: null },
      ];
      for (const k of kinds) {
        for (const withUnfold of [false, true]) {
          const banner = P.el('div', { className: k.cls });
          banner.setAttribute('data-case', `${k.id}-${withUnfold ? 'unfold' : 'plain'}`);
          if (k.attr) {
            banner.setAttribute(k.attr, '');
            banner.style.display = 'flex';
            banner.style.alignItems = 'flex-start';
          }
          const main = P.el('div', { className: k.main });
          main.setAttribute('data-main', '');
          if (k.attr) main.style.flex = '1';
          if (withUnfold) {
            main.appendChild(P.unfold({
              key: `spacing-${k.id}`, message: 'Stop refused.', lead: 'Stop was refused.',
              detail: 'command: stop\nreason: unknown_field',
            }));
          } else {
            main.appendChild(document.createTextNode('Stop refused.'));
          }
          banner.appendChild(main);
          const drawn = P.dismissible(banner, `spacing-${k.id}-${String(withUnfold)}`)!;
          // The explorer draws its hint inside the padded hint slot.
          if (k.attr) {
            const slot = P.el('div', { className: 'hint-slot' });
            slot.appendChild(drawn);
            stage.appendChild(slot);
          } else {
            stage.appendChild(drawn);
          }
        }
      }
      document.body.appendChild(stage);
    });
    await screen.nextFrame();

    const measure = (sel: string) => page.evaluate((s: string): Measure => {
      const banner = document.querySelector(s) as HTMLElement;
      const b = banner.getBoundingClientRect();
      const summary = banner.querySelector('summary');
      // The first painted thing on the message's line: the triangle when
      // there is one, else the text itself.
      const msg = (banner.querySelector('.unfold-msg') ?? banner.querySelector('[data-main]'))!;
      const range = document.createRange();
      range.selectNodeContents(msg);
      const text = range.getClientRects()[0]!;
      const tri = banner.querySelector('.tri');
      const left = tri ? tri.getBoundingClientRect().left : text.left;
      const sr = summary?.getBoundingClientRect();
      return {
        height: b.height, textLeft: left - b.left, textTop: text.top - b.top,
        summaryHeight: sr ? sr.height : null, summaryTop: sr ? sr.top : null,
        summaryLeft: sr ? sr.left : null, summaryWidth: sr ? sr.width : null,
      };
    }, sel);

    const report: Record<string, Measure> = {};
    for (const id of ['red', 'grey', 'picker']) {
      const plain = await measure(`[data-case="${id}-plain"]`);
      const folded = await measure(`[data-case="${id}-unfold"]`);
      report[`${id}-plain`] = plain;
      report[`${id}-unfold`] = folded;
      expect(Math.abs(folded.height - plain.height), `${id}: height ${folded.height} vs ${plain.height}`).toBeLessThanOrEqual(1);
      expect(Math.abs(folded.textLeft - plain.textLeft), `${id}: left ${folded.textLeft} vs ${plain.textLeft}`).toBeLessThanOrEqual(1);
      expect(Math.abs(folded.textTop - plain.textTop), `${id}: top ${folded.textTop} vs ${plain.textTop}`).toBeLessThanOrEqual(1);
      // The target is still a finger's size.
      expect(folded.summaryHeight!, `${id}: summary height`).toBeGreaterThanOrEqual(44);
    }
    console.log(`unfold spacing (px): ${JSON.stringify(report)}`);
    await screen.shot('closed');

    // A tap near the top of the target, above the message's own line, opens
    // it: the hit area that the layout does not count is really there.
    const red = report['red-unfold']!;
    const lineTop = red.textTop;
    const y = red.summaryTop! + 2;
    const bannerTop = await page.$eval('[data-case="red-unfold"]', (n) => n.getBoundingClientRect().top);
    expect(y).toBeLessThan(bannerTop + lineTop);
    await page.touchscreen.tap(red.summaryLeft! + red.summaryWidth! / 2, y);
    await expect.poll(() => page.$eval('[data-case="red-unfold"] details.unfold', (d) => (d as HTMLDetailsElement).open)).toBe(true);
    await screen.nextFrame();
    await screen.assertNoOverflow();
    await screen.shot('red-open');
  }, {}, HOME_SCREEN);
}, 120_000);
