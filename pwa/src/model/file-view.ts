import { hasRenderedView } from './editor-doc.js';
import type { Origin } from './types.js';

export const APP_MANIFEST = 'tunel-app.toml';
export type FileView =
  | { readonly kind: 'app' }
  | { readonly kind: 'pdf' }
  | { readonly kind: 'text'; readonly rendered: boolean };

export function fileView(path: string): FileView {
  const name = path.slice(path.lastIndexOf('/') + 1);
  if (name === APP_MANIFEST || /\.html?$/i.test(name)) return { kind: 'app' };
  if (/\.pdf$/i.test(name)) return { kind: 'pdf' };
  return { kind: 'text', rendered: hasRenderedView(name) };
}

export function originLabel(from: Origin): 'Chat' | 'Files' | 'File' {
  return from.kind === 'chat' ? 'Chat' : from.kind === 'listing' ? 'Files' : 'File';
}
