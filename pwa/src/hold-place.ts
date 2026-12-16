// Keeping a place across a re-layout: a zoom, a pinch on text, a turn of the
// phone. One calculation for the PDF viewer (whose block is a page, which
// scales as one piece) and for text (whose block is the innermost one at the
// reading height, because a message's parts and a file's lines re-wrap by
// different amounts). The viewer is its own bundle; the build compiles this
// source into both.

/** Notes how far across and down `block` the point (x, y) lies, as fractions. The returned call
 * says how far to scroll so that place is at the point again, or null when the block has left
 * the document or has no size. `clamp` keeps the fraction within the block (text zoom's rule
 * for fingers that are beside the block). */
export function holdPlace(block: Element, x: number, y: number, clamp = false): () => { dx: number; dy: number } | null {
  const was = block.getBoundingClientRect();
  // The root it is drawn in: a block taken out of it (a redrawn row) has
  // left, whether or not that root is the page's document.
  const root = block.getRootNode();
  if (was.width <= 0 && was.height <= 0) return () => null;
  // Along an axis the block has no extent, there is no fraction: the
  // point's distance from the block is kept, or, clamped, its edge. (The
  // history pane's empty spacer has no height, and a pane at its top has
  // its padding between its edge and the spacer.)
  const along = (at: number, start: number, size: number) => size > 0
    ? (clamp ? Math.max(0, Math.min(1, (at - start) / size)) : (at - start) / size)
    : null;
  const fx = along(x, was.left, was.width);
  const fy = along(y, was.top, was.height);
  const ox = clamp ? 0 : x - was.left;
  const oy = clamp ? 0 : y - was.top;
  return () => {
    if (block.getRootNode() !== root) return null;
    const now = block.getBoundingClientRect();
    return {
      dx: now.left + (fx === null ? ox : fx * now.width) - x,
      dy: now.top + (fy === null ? oy : fy * now.height) - y,
    };
  };
}

/** Text of its own: a child text node that is not only white space. */
function holdsText(node: Element): boolean {
  for (const child of node.childNodes) {
    if (child.nodeType === Node.TEXT_NODE && /\S/.test(child.textContent ?? '')) return true;
  }
  return false;
}

/** The child of `node` whose box crosses the height `y`, or the nearest one
 * above or below. A child with no box (not drawn) is passed over. */
function childAtHeight(node: Element, y: number): Element | null {
  let best: Element | null = null;
  let gap = Infinity;
  for (const child of node.children) {
    const r = child.getBoundingClientRect();
    if (r.width <= 0 && r.height <= 0) continue;
    const d = y < r.top ? r.top - y : y >= r.bottom ? y - r.bottom : 0;
    if (d === 0) return child;
    if (d < gap) { best = child; gap = d; }
  }
  return best;
}

/** The text block of `scroller` at the height `y`, whatever lies to its left. From the scroller
 * down: an element that holds text of its own (a child text node that is not only white space),
 * or has no element children, is the answer; otherwise the search goes on inside the child whose
 * box crosses `y`, or the nearest one above or below. So a paragraph of prose with a bold word
 * in it is the paragraph, never the bold word. It never looks at `x`, so the pane's padding, a
 * bubble's padding and a file line's gutter do not decide the answer. */
export function blockAtHeight(scroller: Element, y: number): Element | null {
  let node = childAtHeight(scroller, y);
  while (node && !holdsText(node) && node.children.length > 0) {
    const next = childAtHeight(node, y);
    if (!next) break;
    node = next;
  }
  return node;
}
