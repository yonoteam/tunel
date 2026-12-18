import { expect } from 'vitest';
import type { Screen } from './screen.js';

// Cached rows can appear before the opening subscription confirms earlier history.
export async function waitForHistoryReserve(screen: Screen, paneSelector: string): Promise<void> {
  const pane = screen.page.locator(paneSelector);
  await screen.waitFor(() => pane.evaluate((node) => {
    const spacer = node.querySelector(':scope > [data-history-spacer]');
    return (spacer?.getBoundingClientRect().height ?? 0) > 0;
  }), `a positive history reserve in ${paneSelector}`);
}

export async function assertEarlierSpacerSwap(
  screen: Screen, paneSelector: string, keyAttribute = 'data-history-row',
): Promise<{ added: number; height: number }> {
  expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
  await waitForHistoryReserve(screen, paneSelector);
  const pane = screen.page.locator(paneSelector);
  const before = await pane.evaluate((node, key) => {
    const tail = node as HTMLElement;
    const rows = [...tail.querySelectorAll(`:scope > [${key}]`)];
    const anchor = rows[Math.max(0, Math.floor(rows.length / 3) - 1)]!;
    const spacer = tail.querySelector(':scope > [data-history-spacer]')!;
    const rect = () => anchor.getBoundingClientRect().top;
    tail.scrollTop += rect() - tail.getBoundingClientRect().top + 2;
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop')!;
    const writes: number[] = [];
    Object.defineProperty(tail, 'scrollTop', {
      configurable: true,
      get() { return descriptor.get!.call(tail); },
      set(value: number) { writes.push(value); descriptor.set!.call(tail, value); },
    });
    const data = {
      first: rows[0]!.getAttribute(key)!, keys: rows.map((row) => row.getAttribute(key)!),
      anchor: anchor.getAttribute(key)!,
      offset: rect() - tail.getBoundingClientRect().top, prefix: rect() - spacer.getBoundingClientRect().bottom,
      reserve: spacer.getBoundingClientRect().height,
    };
    (tail as HTMLElement & { proofWrites: number[] }).proofWrites = writes;
    tail.dispatchEvent(new Event('scroll'));
    return data;
  }, keyAttribute);
  try {
    await screen.waitFor(async () => await pane.locator(`:scope > [${keyAttribute}]`).first().getAttribute(keyAttribute)
      !== before.first, 'the earlier window to land');
    const after = await pane.evaluate((node, { key, anchorKey }) => {
      const row = node.querySelector(`:scope > [${key}="${CSS.escape(anchorKey)}"]`)!;
      const spacer = node.querySelector(':scope > [data-history-spacer]')!;
      const top = row.getBoundingClientRect().top;
      return {
        keys: [...node.querySelectorAll(`:scope > [${key}]`)].map((item) => item.getAttribute(key)!),
        type: getComputedStyle(node).overflowAnchor,
        offset: top - node.getBoundingClientRect().top, prefix: top - spacer.getBoundingClientRect().bottom,
        reserve: spacer.getBoundingClientRect().height,
        writes: (node as HTMLElement & { proofWrites: number[] }).proofWrites,
      };
    }, { key: keyAttribute, anchorKey: before.anchor });
    const height = after.prefix - before.prefix;
    expect(after.type).toBe('none');
    expect(after.writes, JSON.stringify({ height, before: before.reserve, after: after.reserve, offset: after.offset - before.offset })).toEqual([]);
    expect(Math.abs(after.offset - before.offset)).toBeLessThanOrEqual(1);
    expect(height).toBeGreaterThan(0);
    expect(Math.abs(before.reserve - after.reserve - height)).toBeLessThanOrEqual(1);
    return { added: after.keys.filter((key) => !before.keys.includes(key)).length, height };
  } finally {
    await pane.evaluate((node) => {
      Reflect.deleteProperty(node, 'scrollTop');
      Reflect.deleteProperty(node, 'proofWrites');
    });
  }
}
