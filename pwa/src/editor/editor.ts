// The phone's text editor, a CodeMirror 6 module the app loads only when a file
// is opened for editing (`dist/editor.js`), so the app bundle stays small.
//
// Exact bytes are the first concern. The file arrives in windows. Its line
// separator is decided at the first line break in any window and set with
// `EditorState.lineSeparator`, so `text()` joins the lines with the file's own
// separator and an untouched file comes back byte for byte. A `\r` that ends a
// window is held until the next window, so a CRLF split across two windows
// stays one line break. A file that mixes LF and CRLF is shown and edited as
// Linux text: every CRLF pair becomes LF, in what was loaded before the mix
// was seen and in every later window.
import {
  EditorView, lineNumbers, keymap, drawSelection, Decoration, WidgetType, ViewPlugin,
  type DecorationSet, type ViewUpdate,
} from '@codemirror/view';
import {
  Compartment, EditorSelection, EditorState, Text, Transaction, type ChangeSpec, type Extension,
  type TransactionSpec,
} from '@codemirror/state';
import { history, defaultKeymap, historyKeymap, undo as undoCommand } from '@codemirror/commands';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags as t } from '@lezer/highlight';
import { languageExtension, langFor, type EditorLang } from './langs.js';

export { langFor, type EditorLang };

export interface EditorHandle {
  /// The whole text, joined with the file's own line separator (LF for a
  /// file that mixes line ends).
  text(): string;
  /// A later window arrived. Not an undoable change. A trailing `\r` is held
  /// until the next window or `finishLoading()`.
  append(text: string): void;
  /// The last window has arrived. Flushes a held `\r`.
  finishLoading(): void;
  /// The document differs from the baseline (the loaded text, or the text
  /// last saved). Computed when called, never from a throttled notification.
  isDirty(): boolean;
  /// The current text becomes the baseline.
  markSaved(): void;
  /// Types at the selection. Never focuses the editor, so the keyboard stays closed.
  insertAtCursor(text: string): void;
  /// Positions are editor positions, where a line break counts as one.
  /// `history: false` keeps the change out of Undo, as loaded text is: words
  /// still being heard, replaced by the next guess. `cursorAfter` leaves the
  /// caret after the text, without focusing the editor.
  replaceSpan(from: number, to: number, text: string, opts?: { history?: boolean; cursorAfter?: boolean }): void;
  selection(): { from: number; to: number };
  undo(): boolean;
  /// Replaces the whole text with a kept draft, as one change Undo takes
  /// back. The text is split by the file's own separator, as loaded text is,
  /// so its bytes come back from `text()` unchanged. Applies even while the
  /// editor is read-only: a draft restored over a file that stopped loading
  /// is shown, never written.
  restore(text: string): void;
  setReadOnly(on: boolean): void;
  /// The text at client point `at` as a text-zoom pinch starts. The
  /// returned call, made whenever the text looks `k` times larger than then,
  /// scrolls that text back under the point. The editor draws only the
  /// lines near the screen and estimates the rest, so the scroll is left to it.
  holdAt(at: { x: number; y: number }): (k: number) => void;
  /// Scrolls the selection's head into view, `margin` clear of the
  /// scroller's edges, by the least move. Never focuses the editor.
  revealSelection(margin: number): void;
  destroy(): void;
}

type Separator = '\n' | '\r\n';

/// The line ends a text uses. A lone `\r` is not a line break here: CodeMirror
/// keeps it as part of the line with either separator, so it comes back unchanged.
export function lineEndingOf(text: string): '\n' | '\r\n' | 'mixed' {
  const k = breaksIn(text);
  if (k.crlf && k.lf) return 'mixed';
  return k.crlf ? '\r\n' : '\n';
}

function breaksIn(text: string): { crlf: boolean; lf: boolean; first: Separator | null } {
  let crlf = false;
  let lf = false;
  let first: Separator | null = null;
  for (let i = text.indexOf('\n'); i >= 0; i = text.indexOf('\n', i + 1)) {
    const kind: Separator = i > 0 && text.charCodeAt(i - 1) === 13 ? '\r\n' : '\n';
    first ??= kind;
    if (kind === '\r\n') crlf = true; else lf = true;
    if (crlf && lf) break;
  }
  return { crlf, lf, first };
}

/// Splits text a person typed, pasted or dictated at every kind of line break,
/// so the document joins it back with the file's own separator.
function typedText(s: string): Text {
  return Text.of(s.split(/\r\n|\r|\n/));
}

const style = HighlightStyle.define([
  { tag: [t.keyword, t.controlKeyword, t.definitionKeyword, t.modifier], color: 'var(--accent)', fontWeight: '600' },
  { tag: [t.typeName, t.className, t.namespace, t.standard(t.name)], color: 'var(--tok-ty)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--warn)' },
  { tag: [t.number, t.bool, t.atom], color: 'var(--tok-num)' },
  { tag: [t.comment, t.lineComment, t.blockComment, t.docComment], color: 'var(--muted)', fontStyle: 'italic' },
  { tag: t.heading, color: 'var(--accent)', fontWeight: '700' },
  { tag: [t.processingInstruction, t.meta, t.list, t.quote], color: 'var(--muted)' },
  { tag: t.emphasis, fontStyle: 'italic' }, { tag: t.strong, fontWeight: '700' },
  { tag: [t.tagName, t.macroName], color: 'var(--accent)', fontWeight: '600' },
  { tag: t.bracket, color: 'var(--ink-2)' },
]);

const theme = EditorView.theme({
  // The file reader's own text: 13px mono, line height 1.6, ink-2.
  '&': { height: '100%', fontSize: 'calc(13px * var(--text-zoom, 1))', backgroundColor: 'var(--surface)', color: 'var(--ink-2)' },
  '.cm-scroller': { fontFamily: 'var(--mono)', lineHeight: '1.6', overflow: 'auto' },
  '.cm-lineNumbers .cm-gutterElement': { minWidth: '3.2em', paddingRight: '8px' },
  '.cm-content': { padding: '10px 0 60px', caretColor: 'var(--accent)' },
  '.cm-gutters': { backgroundColor: 'var(--surface)', color: 'var(--line-2)', border: '0' },
  '&.cm-focused': { outline: 'none' },
  '.cm-resting-caret': {
    display: 'inline-block', width: '0', height: '1.25em', verticalAlign: 'text-bottom',
    borderLeft: '2px solid var(--accent)', margin: '0 -1px',
  },
  '.cm-cursor': { borderLeftColor: 'var(--accent)', borderLeftWidth: '2px' },
  '.cm-panels': { backgroundColor: 'var(--surface)', color: 'var(--muted)', border: '0' },
});

// When the keyboard is closed the editor loses focus and the browser stops
// drawing its cursor. Draw a steady one at the same place once the editor has
// been touched, so the operator can see where dictation will type.
class RestingCaret extends WidgetType {
  toDOM() {
    const s = document.createElement('span');
    s.className = 'cm-resting-caret';
    s.setAttribute('aria-hidden', 'true');
    return s;
  }
  ignoreEvent() { return true; }
}
const restingCaret = ViewPlugin.fromClass(class {
  decorations: DecorationSet;
  constructor(view: EditorView) { this.decorations = this.build(view); }
  update(u: ViewUpdate) {
    if (u.docChanged || u.selectionSet || u.focusChanged) this.decorations = this.build(u.view);
  }
  build(view: EditorView): DecorationSet {
    if (view.hasFocus || !view.dom.dataset.touched) return Decoration.none;
    const head = view.state.selection.main.head;
    return Decoration.set([Decoration.widget({ widget: new RestingCaret(), side: 1 }).range(head)]);
  }
}, { decorations: (v) => v.decorations });

// A typed or pasted line break is split by the document's separator only, so
// `\n` pasted into a CRLF file would stay inside a line and be written back as
// a lone LF. Split user input at every kind of line break instead.
const typedBreaks = EditorState.transactionFilter.of((tr) => {
  if (!tr.docChanged || !tr.isUserEvent('input')) return tr;
  let needs = false;
  tr.changes.iterChanges((_fa, _ta, _fb, _tb, inserted) => {
    if (needs) return;
    for (const iter = inserted.iterLines(); !iter.next().done;) {
      if (/[\r\n]/.test(iter.value)) { needs = true; break; }
    }
  });
  if (!needs) return tr;
  const specs: ChangeSpec[] = [];
  tr.changes.iterChanges((fromA, toA, _fb, _tb, inserted) => {
    specs.push({ from: fromA, to: toA, insert: typedText(inserted.sliceString(0, undefined, '\n')) });
  });
  const changes = tr.startState.changes(specs);
  const spec: TransactionSpec = {
    changes,
    selection: tr.startState.selection.map(changes, 1),
    effects: tr.effects,
    scrollIntoView: tr.scrollIntoView,
  };
  const event = tr.annotation(Transaction.userEvent);
  if (event) spec.userEvent = event;
  return spec;
});

export function mountEditor(
  parent: HTMLElement,
  opts: { text: string; lang: EditorLang; onDirty(dirty: boolean): void },
): EditorHandle {
  let separator: Separator | null = null;
  let mixed = false;
  let heldCR = false;
  let userReadOnly = false;
  let frame = 0;
  let notified = false;
  let destroyed = false;

  function ingest(chunk: string, last: boolean): string {
    let s = heldCR ? `\r${chunk}` : chunk;
    heldCR = false;
    if (!last && s.endsWith('\r')) {
      s = s.slice(0, -1);
      heldCR = true;
    }
    const k = breaksIn(s);
    separator ??= k.first;
    if ((separator === '\n' && k.crlf) || (separator === '\r\n' && k.lf)) mixed = true;
    if (mixed) {
      // Lines already loaded hold no line break, so only the separator changes.
      separator = '\n';
      s = s.replace(/\r\n/g, '\n');
    }
    return s;
  }
  // Until a line break has arrived there is nothing to split, and LF is
  // assumed for display only.
  const asLines = (s: string): Text => Text.of(s.split(separator ?? '\n'));

  const sepConf = new Compartment();
  const readOnlyConf = new Compartment();
  const readOnlyExtensions = (): Extension => [
    EditorState.readOnly.of(userReadOnly),
    EditorView.editable.of(!userReadOnly),
  ];

  // Everything the readers below need
  // (`separator`, `mixed`) is decided before the state is created.
  const first = asLines(ingest(opts.text, false));
  let baseline = first;

  const isDirty = () => !view.state.doc.eq(baseline);
  // The screen hears at most once per animation frame, and only when the
  // state flips. Leave decisions call `isDirty()` directly instead.
  const schedule = () => {
    if (frame || destroyed) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (destroyed) return;
      const dirty = isDirty();
      if (dirty !== notified) {
        notified = dirty;
        opts.onDirty(dirty);
      }
    });
  };

  const wraps = opts.lang === 'markdown' || opts.lang === 'latex';
  const view: EditorView = new EditorView({
    parent,
    state: EditorState.create({
      doc: first,
      extensions: [
        sepConf.of(EditorState.lineSeparator.of(separator ?? '\n')),
        readOnlyConf.of(readOnlyExtensions()),
        lineNumbers(),
        // Never pruned, so Undo always reaches the opening text.
        history({ minDepth: Infinity }),
        drawSelection(),
        // Wrap prose (Markdown, LaTeX) for reading on narrow screens. Code keeps its rows.
        wraps ? EditorView.lineWrapping : [],
        keymap.of([...defaultKeymap, ...historyKeymap]),
        languageExtension(opts.lang),
        syntaxHighlighting(style),
        theme,
        EditorState.tabSize.of(4),
        restingCaret,
        typedBreaks,
        EditorView.focusChangeEffect.of((_state, focusing) => {
          if (focusing) view.dom.dataset.touched = '1';
          return null;
        }),
        // Only unwrapped content may extend past its scroller's edge.
        EditorView.contentAttributes.of({
          autocapitalize: 'off', autocorrect: wraps ? 'on' : 'off', spellcheck: 'false',
          ...(wraps ? {} : { 'data-scrolls-x': '' }),
        }),
        EditorView.updateListener.of((u) => { if (u.docChanged) schedule(); }),
      ],
    }),
  });

  // Loaded text is not an edit: it joins the baseline and never the history.
  function appendLoaded(s: string, sepBefore: Separator | null) {
    if (s === '') return;
    const insert = asLines(s);
    const effects = [];
    if (separator !== sepBefore) {
      effects.push(sepConf.reconfigure(EditorState.lineSeparator.of(separator ?? '\n')));
    }
    view.dispatch({
      changes: { from: view.state.doc.length, insert },
      effects,
      annotations: Transaction.addToHistory.of(false),
    });
    baseline = baseline.append(insert);
  }

  function edit(from: number, to: number, s: string, moveCursor: boolean, history = true) {
    if (view.state.readOnly) return;
    const insert = typedText(s);
    view.dispatch({
      changes: { from, to, insert },
      ...(moveCursor ? { selection: EditorSelection.cursor(from + insert.length), scrollIntoView: true } : {}),
      ...(history ? {} : { annotations: Transaction.addToHistory.of(false) }),
      userEvent: 'input',
    });
  }

  return {
    text: () => view.state.doc.sliceString(0, undefined, view.state.lineBreak) + (heldCR ? '\r' : ''),
    append(chunk) {
      const sepBefore = separator;
      appendLoaded(ingest(chunk, false), sepBefore);
    },
    finishLoading() {
      if (!heldCR) return;
      heldCR = false;
      // A lone `\r` at the very end: line content with either separator.
      appendLoaded('\r', separator);
    },
    isDirty,
    markSaved() {
      baseline = view.state.doc;
      schedule();
    },
    insertAtCursor(s) {
      const { from, to } = view.state.selection.main;
      // No focus(): that would open the keyboard again.
      edit(from, to, s, true);
    },
    replaceSpan(from, to, s, opts) { edit(from, to, s, opts?.cursorAfter === true, opts?.history !== false); },
    selection() {
      const { from, to } = view.state.selection.main;
      return { from, to };
    },
    undo: () => undoCommand(view),
    restore(t) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: asLines(t) } });
    },
    setReadOnly(on) {
      userReadOnly = on;
      view.dispatch({ effects: readOnlyConf.reconfigure(readOnlyExtensions()) });
    },
    holdAt(at) {
      const pos = view.posAtCoords(at, false);
      const row = view.coordsAtPos(pos);
      const top = view.scrollDOM.getBoundingClientRect().top;
      // The point's place within its row grows with the text.
      const into = row ? at.y - row.top : 0;
      return (k) => view.dispatch({
        effects: EditorView.scrollIntoView(pos, { y: 'start', yMargin: at.y - top - into * k }),
      });
    },
    revealSelection(margin) {
      view.dispatch({
        effects: EditorView.scrollIntoView(view.state.selection.main.head, { y: 'nearest', yMargin: margin }),
      });
    },
    destroy() {
      destroyed = true;
      if (frame) cancelAnimationFrame(frame);
      frame = 0;
      view.destroy();
    },
  };
}
