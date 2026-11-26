/** The editor's document, apart from navigation: loading by windows, what
 * the screen may do with it, and how a kept draft meets a newly loaded file.
 * The transitions that move between screens are in `navigation.ts`. */
import type { Draft, EditorDoc, OpenedFrom } from './types.js';

/** Mirrors `proto::payload::TOO_LARGE_TO_EDIT_SHA256`. A `changed` answer
 * carries it when the file on disk has grown past the editor's ceiling. It
 * marks that case and is not the hash of any file, so it is never compared
 * with a draft's hash. */
export const TOO_LARGE_TO_EDIT_SHA256 = '0'.repeat(64);

/** The `drafts` key for one resident's file. */
export function draftKey(modelId: string, path: string): string {
  return `${modelId}\u0000${path}`;
}

export function emptyDoc(modelId: string, path: string, from: OpenedFrom): EditorDoc {
  return { modelId, path, from, total: 0, loaded: '', bytes: 0, complete: false };
}

/** The editor takes no typing while a save is in flight or a conflict is
 * open, and never for a file whose loading stuck. */
export function editorReadOnly(doc: EditorDoc): boolean {
  return doc.saving !== undefined || doc.conflict !== undefined || doc.stuck !== undefined;
}

/** The UTF-8 length of a string, counted without an encoder. */
export function utf8Bytes(text: string): number {
  let n = 0;
  for (let i = 0; i < text.length; i += 1) {
    const c = text.charCodeAt(i);
    if (c < 0x80) n += 1;
    else if (c < 0x800) n += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      const d = text.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) { n += 4; i += 1; } else n += 3;
    } else n += 3;
  }
  return n;
}

/** What a kept draft means for a file loaded whole with hash `sha256`:
 * `drop` when the draft's own text is what is on disk (its save landed and
 * the answer was lost), `restore` with the editor's new text, `restoreAgainst`
 * when the draft was made against an older version (it is restored, and the
 * next save names that older version, so the server answers `changed` and
 * the conflict sheet opens rather than anything being overwritten), or
 * `keep` when it cannot be applied. */
export type DraftFit =
  | { readonly kind: 'drop' }
  | { readonly kind: 'restore'; readonly text: string }
  | { readonly kind: 'restoreAgainst'; readonly text: string; readonly base: string }
  | { readonly kind: 'keep' };

export function draftFitsWhole(draft: Draft, loaded: string, sha256: string): DraftFit {
  if (draft.kind === 'whole') {
    if (draft.textSha256 === sha256) return { kind: 'drop' };
    if (draft.baseSha256 === sha256) return { kind: 'restore', text: draft.text };
    return { kind: 'restoreAgainst', text: draft.text, base: draft.baseSha256 };
  }
  return partialFit(draft, loaded);
}

/** A partial draft applies when the loaded text still starts with the text
 * the edits were made on: the edits, then the rest of the file. */
export function partialFit(draft: Extract<Draft, { kind: 'partial' }>, loaded: string): DraftFit {
  if (loaded.length >= draft.loadedText.length && loaded.startsWith(draft.loadedText)) {
    return { kind: 'restore', text: draft.text + loaded.slice(draft.loadedText.length) };
  }
  return { kind: 'keep' };
}

function extension(path: string): string | null {
  const name = path.slice(path.lastIndexOf('/') + 1).toLowerCase();
  const dot = name.lastIndexOf('.');
  return dot <= 0 ? null : name.slice(dot + 1);
}

export function isMarkdown(path: string): boolean {
  const ext = extension(path);
  return ext === 'md' || ext === 'markdown';
}

/** File types with a rendered view on the file screen, which therefore open
 * on it: Markdown, drawn from its text, and LaTeX, whose rendered view is its
 * PDF. A `.tex` file without that PDF falls back to the editor once the PDF
 * is known to be missing. HTML's rendered view is the app view, which owns
 * its own switch. */
export function hasRenderedView(path: string): boolean {
  return isMarkdown(path) || extension(path) === 'tex';
}

/** The PDF a `.tex` file's App view shows: the file of the same name with
 * `.pdf` in the same folder, or null for any other file. */
export function texPdfSibling(path: string): string | null {
  if (extension(path) !== 'tex') return null;
  return `${path.slice(0, path.lastIndexOf('.'))}.pdf`;
}

/** The `.tex` file's PDF, once the resolver has confirmed it exists at
 * exactly its sibling path. The resolver also answers a name by its suffix
 * anywhere under the root, so an answer naming any other path is not it. */
export function pdfSiblingOf(doc: EditorDoc): string | null {
  const sibling = texPdfSibling(doc.path);
  return sibling !== null && doc.resolved?.[sibling] === sibling ? sibling : null;
}

/** Whether the file screen carries the App switch for this file: Markdown
 * always, a `.tex` file only with its PDF. */
export function switchable(doc: EditorDoc): boolean {
  return isMarkdown(doc.path) || pdfSiblingOf(doc) !== null;
}
