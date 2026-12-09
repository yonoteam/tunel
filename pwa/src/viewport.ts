export const VIEWPORT_LOCKED = 'width=device-width, initial-scale=1, maximum-scale=1, viewport-fit=cover';
export const VIEWPORT_ZOOMABLE = 'width=device-width, initial-scale=1, viewport-fit=cover';
export function applyViewport(doc: Document, zoomable: boolean): void {
  const meta = doc.querySelector('meta[name="viewport"]');
  const content = zoomable ? VIEWPORT_ZOOMABLE : VIEWPORT_LOCKED;
  if (meta && meta.getAttribute('content') !== content) meta.setAttribute('content', content);
}
