// @vitest-environment jsdom
import { afterEach, expect, test } from 'vitest';
import { blockAtHeight, holdPlace } from '../src/hold-place.js';

interface Box { top: number; height: number; left?: number; width?: number }

/** Give `node` the rectangle `box` returns, read at each call so a test can
 * move it. */
function at<E extends Element>(node: E, box: () => Box): E {
  node.getBoundingClientRect = () => {
    const { top, height, left = 0, width = 414 } = box();
    return DOMRect.fromRect({ x: left, y: top, width, height });
  };
  return node;
}

function el(tag: string, box: Box, ...children: (Node | string)[]): HTMLElement {
  const node = document.createElement(tag);
  for (const child of children) node.append(child);
  return at(node, () => box);
}

afterEach(() => { document.body.replaceChildren(); });

// Mutation: keep the offset from the block's top in pixels.
test("the way back is the block's new top plus the same fraction of its new height", () => {
  let box: Box = { top: 100, height: 100 };
  const block = document.body.appendChild(at(document.createElement('p'), () => box));
  const back = holdPlace(block, 0, 150);
  box = { top: 300, height: 200 };
  expect(back()).toEqual({ dx: 0, dy: 250 });
});

// Mutation: hold a point beside a block with no height at the block's top
// (fraction 0). The history pane's empty spacer is such a block, and a pane
// at its top has its padding between its edge and the spacer: taking the
// edge to be at the spacer scrolled the padding away when the reader's rail
// narrowed the pane.
test('a point beside a block with no height keeps its distance from it', () => {
  let box: Box = { top: 155, height: 0 };
  const block = document.body.appendChild(at(document.createElement('div'), () => box));
  const back = holdPlace(block, 0, 146);
  expect(back()).toEqual({ dx: 0, dy: 0 });
  box = { top: 300, height: 0 };
  expect(back()).toEqual({ dx: 0, dy: 145 });
  // Clamped, as text zoom holds it, the block's edge goes to the point.
  expect(holdPlace(block, 0, 290, true)()).toEqual({ dx: 0, dy: 10 });
});

test('a block that has left the document holds nothing', () => {
  const block = document.body.appendChild(el('p', { top: 100, height: 100 }));
  const back = holdPlace(block, 0, 150);
  block.remove();
  expect(back()).toBeNull();
});

test('a point outside the block is held at its edge when clamped', () => {
  let box: Box = { top: 100, height: 100 };
  const block = document.body.appendChild(at(document.createElement('p'), () => box));
  const clamped = holdPlace(block, 0, 40, true);
  const free = holdPlace(block, 0, 40);
  box = { top: 300, height: 200 };
  // Clamped, the block's top edge goes back to the point: 300 - 40.
  expect(clamped()).toEqual({ dx: 0, dy: 260 });
  // Not clamped, the gap above it scales with the block: 300 - 0.6 * 200 - 40.
  expect(free()).toEqual({ dx: 0, dy: 140 });
});

/** The conversation's own nesting, with rectangles as measured at 414 px: a
 * pane with 14 px side padding, a row (label and bubble), a bubble with 13 px
 * padding and a 1 px border, and inside it p1, a pre and p2. */
function conversation() {
  const p1 = el('p', { top: 120, height: 60, left: 28, width: 358 }, 'The first paragraph of the reply.');
  const pre = el('pre', { top: 192, height: 140, left: 28, width: 358 },
    el('code', { top: 200, height: 124, left: 36, width: 342 }, 'let a = 1;\nlet b = 2;'));
  const p2 = el('p', { top: 344, height: 200, left: 28, width: 358 }, 'The second paragraph, long enough to wrap.');
  const md = el('div', { top: 120, height: 424, left: 28, width: 358 }, p1, '\n', pre, '\n', p2);
  const bubble = el('div', { top: 106, height: 452, left: 14, width: 386 }, md);
  const label = el('div', { top: 84, height: 18, left: 14, width: 386 }, 'Model · 12:00');
  const row = el('div', { top: 84, height: 474, left: 14, width: 386 }, label, bubble);
  const above = el('div', { top: -200, height: 270, left: 14, width: 386 },
    el('div', { top: -200, height: 18, left: 14, width: 386 }, 'You · 11:59'),
    el('div', { top: -180, height: 250, left: 14, width: 386 }, 'An earlier message.'));
  const pane = document.body.appendChild(el('div', { top: 0, height: 600, left: 0, width: 414 }, above, row));
  return { pane, row, bubble, md, p1, pre, p2 };
}

// Mutations: stop at the pane's children (the row); stop at the first element
// with padding (the bubble).
test('blockAtHeight goes down through padding to the block at that height', () => {
  const { pane, p2 } = conversation();
  document.elementFromPoint = () => { throw new Error('blockAtHeight measures by height alone'); };
  try {
    expect(blockAtHeight(pane, 400)).toBe(p2);
  } finally {
    delete (document as { elementFromPoint?: unknown }).elementFromPoint;
  }
});

// Mutation: go on to an element with no element children (the answer is the
// strong, as measured in WebKit).
test('blockAtHeight stops at a paragraph that holds text of its own', () => {
  const strong = el('strong', { top: 100, height: 20, left: 28, width: 60 }, 'Lead');
  const p = el('p', { top: 100, height: 500, left: 28, width: 358 }, strong,
    ' and a long run of plain prose that wraps across many lines below the lead.');
  const bubble = el('div', { top: 86, height: 528, left: 14, width: 386 }, p);
  const pane = document.body.appendChild(el('div', { top: 0, height: 700 }, el('div', { top: 86, height: 528 }, bubble)));
  expect(blockAtHeight(pane, 450)).toBe(p);
});

test('blockAtHeight does not take white space between blocks for text', () => {
  const { pane, bubble, p1 } = conversation();
  bubble.prepend('\n  ');
  bubble.append('\n');
  expect(blockAtHeight(pane, 150)).toBe(p1);
});

test('blockAtHeight takes the nearest block when the height falls in a gap', () => {
  const { pane, p1, pre } = conversation();
  // p1 ends at 180 and the pre starts at 192.
  expect(blockAtHeight(pane, 183)).toBe(p1);
  expect(blockAtHeight(pane, 189)).toBe(pre.firstElementChild);
});

test('blockAtHeight finds a file line whatever its gutter', () => {
  // As `files.ts` builds a window: a `.text` box of `.rline` rows, each a
  // gutter `.ln` and the line's text `.lt`.
  const line = (n: number, top: number) => {
    const row = el('div', { top, height: 21, left: 0, width: 414 },
      el('span', { top, height: 21, left: 0, width: 48 }, String(n)),
      el('span', { top, height: 21, left: 56, width: 340 }, `line ${n} of the file`));
    row.className = 'rline';
    return row;
  };
  const rows = [line(10, 0), line(11, 21), line(12, 42)];
  const box = el('div', { top: 0, height: 63, left: 0, width: 414 }, ...rows);
  box.className = 'text';
  const pane = document.body.appendChild(el('div', { top: 0, height: 300 }, box));
  const found = blockAtHeight(pane, 30);
  expect(found).not.toBeNull();
  expect(rows[1]!.contains(found)).toBe(true);
});
