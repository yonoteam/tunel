import type { Extension } from '@codemirror/state';
import { StreamLanguage } from '@codemirror/language';
import { markdown } from '@codemirror/lang-markdown';
import { rust } from '@codemirror/lang-rust';
import { html } from '@codemirror/lang-html';
import { javascript } from '@codemirror/lang-javascript';
import { css } from '@codemirror/lang-css';
import { stex } from '@codemirror/legacy-modes/mode/stex';
import { oCaml } from '@codemirror/legacy-modes/mode/mllike';
import { json } from '@codemirror/legacy-modes/mode/javascript';
import { toml } from '@codemirror/legacy-modes/mode/toml';
import { python } from '@codemirror/legacy-modes/mode/python';
import { shell } from '@codemirror/legacy-modes/mode/shell';

export type EditorLang =
  | 'markdown' | 'rust' | 'latex' | 'html' | 'ocaml' | 'javascript' | 'typescript'
  | 'css' | 'json' | 'toml' | 'python' | 'shell' | 'plain';

const BY_EXTENSION: Record<string, EditorLang> = {
  md: 'markdown', markdown: 'markdown',
  tex: 'latex',
  rs: 'rust',
  html: 'html', htm: 'html',
  ml: 'ocaml', mli: 'ocaml',
  ts: 'typescript', js: 'javascript',
  css: 'css', json: 'json', toml: 'toml', py: 'python', sh: 'shell',
};

/// The language a file is highlighted as, from its extension. Case is ignored
/// (`README.MD` is Markdown). A name with no extension, or a dot file such as
/// `.md` with nothing before the dot, is plain text.
export function langFor(path: string): EditorLang {
  const name = path.slice(path.lastIndexOf('/') + 1);
  const dot = name.lastIndexOf('.');
  if (dot <= 0) return 'plain';
  return BY_EXTENSION[name.slice(dot + 1).toLowerCase()] ?? 'plain';
}

export function languageExtension(lang: EditorLang): Extension {
  switch (lang) {
    case 'markdown': return markdown();
    case 'rust': return rust();
    case 'latex': return StreamLanguage.define(stex);
    case 'html': return html();
    case 'ocaml': return StreamLanguage.define(oCaml);
    case 'javascript': return javascript();
    case 'typescript': return javascript({ typescript: true });
    case 'css': return css();
    case 'json': return StreamLanguage.define(json);
    case 'toml': return StreamLanguage.define(toml);
    case 'python': return StreamLanguage.define(python);
    case 'shell': return StreamLanguage.define(shell);
    case 'plain': return [];
  }
}
