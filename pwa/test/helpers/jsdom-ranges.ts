// jsdom's ranges have no geometry, which CodeMirror's measuring frame asks
// for once an editor is on the page. An empty answer is what a page that
// has not been laid out gives. Import this before mounting an editor in jsdom.
if (typeof Range !== 'undefined') {
  const range = Range.prototype as unknown as Record<string, unknown>;
  range.getClientRects ??= () => ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] });
  range.getBoundingClientRect ??= () => new DOMRect();
}
