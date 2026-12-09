// Treat model-authored Markdown as untrusted because this origin holds the
// device's enrolment key. Preserve these constraints:
//
// - Elements are made with `createElement` and filled with `textContent`,
//   `append` and `setAttribute`. No markup string is ever parsed, so raw HTML
//   in a reply is drawn as its literal characters.
// - External anchors require an address parsed by `new URL` as `http:` or
//   `https:` and carry only `href`, `target` and `rel`. Resolved local paths
//   use `onPath` buttons. Rejected destinations retain their visible labels.
// - Parse without recursion on input structure or backtracking searches for
//   delimiter pairs. Scan blocks line by line with explicit stacks and cap
//   quote, list and inline element nesting at `MAX_NESTING`. Scan inline marks
//   once and pair with stacks whose entries are pushed and popped at most
//   once, keeping work proportional to input length.
//
// The subset: ATX headings (`#` and `##` draw as `h3`, deeper levels one step
// smaller, capped at `h6`), fenced code, GFM tables, block quotes, bulleted and
// numbered lists, rules, and paragraphs whose every line break is kept; inline
// code, bold, italics, links and backslash escapes.

import { el } from './parts.js';

/** The nesting cap bounds rendered nesting without discarding text beyond the limit. */
export const MAX_NESTING = 8;

/** Render wider table headers as paragraphs to preserve text without unbounded columns. */
export const MAX_TABLE_COLUMNS = 32;

export interface MarkdownOptions {
  /** Resolved buttons call this with file-root-relative paths. Without a
   *  handler, local links remain inert and code spans remain plain code. */
  onPath?: (path: string) => void;
  /** Candidate text to paths confirmed relative to the resident's file root.
   *  Absent or empty: no local path buttons. */
  resolved?: ReadonlyMap<string, string>;
}

interface MarkdownReaderOptions extends MarkdownOptions {
  /** Detached candidate reads use the same block and inline parsing as drawing. */
  candidates?: Map<Element, string>;
}

function pathCandidate(raw: string): string | null {
  const candidate = raw.replace(/:\d+(?:-\d+|:\d+)?$/, '');
  return candidate === '' || /\s/.test(candidate) || candidate.includes('://') || candidate.startsWith('~')
    ? null : candidate;
}

function linkCandidate(raw: string): string | null {
  const candidate = pathCandidate(raw);
  return candidate !== null && !hasUriScheme(candidate) ? candidate : null;
}

/** Candidate extraction uses the drawing parser so fences, escapes, tables
 *  and labels are interpreted consistently, in document order. */
export function pathCandidates(md: string): { text: string; candidate: string }[] {
  const root = el('div');
  const candidates = new Map<Element, string>();
  new BlockParser(root, { candidates }).run(md);
  return [...root.querySelectorAll('*')].flatMap((element) => {
    const candidate = candidates.get(element);
    return candidate === undefined ? [] : [{ text: element.textContent ?? '', candidate }];
  });
}

function codePathTarget(raw: string, opts: MarkdownOptions): string | null {
  const candidate = pathCandidate(raw);
  return candidate === null ? null : opts.resolved?.get(candidate) ?? null;
}

export function renderMarkdown(src: string, opts: MarkdownOptions = {}): HTMLElement {
  const root = el('div', { className: 'md' });
  new BlockParser(root, opts).run(src);
  return root;
}

function pathButton(path: string, onPath: (path: string) => void): HTMLButtonElement {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'path-link';
  button.setAttribute('data-path-link', path);
  button.onclick = () => onPath(path);
  return button;
}

/** Upgrade only resolved placeholders to preserve table, code-block and existing
 *  button nodes and their local scroll state. */
export function upgradeMarkdownPaths(root: HTMLElement, resolved: ReadonlyMap<string, string>, onPath: (path: string) => void): void {
  for (const slot of root.querySelectorAll<HTMLElement>('.path-link-placeholder[data-path-candidate]')) {
    const target = resolved.get(slot.getAttribute('data-path-candidate')!);
    if (target === undefined) continue;
    const button = pathButton(target, onPath);
    let into: HTMLElement = button;
    if (slot.hasAttribute('data-path-label')) {
      into = document.createElement('span');
      into.className = 'path-link-label';
      button.appendChild(into);
    }
    while (slot.firstChild) into.appendChild(slot.firstChild);
    slot.replaceWith(button);
  }
}


interface ListLevel {
  indent: number;
  ordered: boolean;
  /** The marker character (`-`, `*`, `+`, `.` or `)`): a change starts a new list. */
  marker: string;
  list: HTMLElement;
  parent: HTMLElement;
}

interface Fence {
  ch: string;
  len: number;
  indent: number;
  /** Strip this many quote markers from fenced lines. */
  depth: number;
  lines: string[];
  into: HTMLElement;
}

interface Table {
  cols: number;
  table: HTMLElement;
  body: HTMLElement | null;
}

const isSpace = (c: string | undefined): boolean =>
  c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f' || c === '\v';
const isDigit = (c: string | undefined): boolean => c !== undefined && c >= '0' && c <= '9';

/** The indentation count treats tabs as four columns rather than advancing to tab stops. */
function indentOf(s: string): { cols: number; at: number } {
  let cols = 0;
  let at = 0;
  while (at < s.length && (s[at] === ' ' || s[at] === '\t')) {
    cols += s[at] === '\t' ? 4 : 1;
    at++;
  }
  return { cols, at };
}

/** Strip up to `max` quote markers in one scan, allowing three spaces before
 *  each marker and one after it. Work is linear in the line's length. */
function peelQuotes(line: string, max: number): { depth: number; rest: string } {
  let i = 0;
  let depth = 0;
  while (depth < max) {
    let j = i;
    let spaces = 0;
    while (spaces < 3 && line[j] === ' ') { j++; spaces++; }
    if (line[j] !== '>') break;
    j++;
    if (line[j] === ' ') j++;
    i = j;
    depth++;
  }
  return { depth, rest: line.slice(i) };
}

/** The cell parser leaves escaped pipes in cells for the inline parser to unescape. */
function cellsOf(row: string): string[] {
  let s = row.trim();
  if (s.startsWith('|')) s = s.slice(1);
  if (s.endsWith('|') && !s.endsWith('\\|')) s = s.slice(0, -1);
  const cells: string[] = [];
  let start = 0;
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '\\') { i++; continue; }
    if (s[i] === '|') { cells.push(s.slice(start, i).trim()); start = i + 1; }
  }
  cells.push(s.slice(start).trim());
  return cells;
}

function separatorCells(line: string): number {
  if (!line.includes('|')) return 0;
  const cells = cellsOf(line);
  for (const c of cells) {
    let a = 0;
    let b = c.length;
    if (c[a] === ':') a++;
    if (b > a && c[b - 1] === ':') b--;
    if (b <= a) return 0;
    for (let k = a; k < b; k++) if (c[k] !== '-') return 0;
  }
  return cells.length;
}

function isRule(s: string): boolean {
  const ch = s[0];
  if (ch !== '-' && ch !== '*' && ch !== '_') return false;
  let n = 0;
  for (const c of s) {
    if (c === ch) n++;
    else if (c !== ' ' && c !== '\t') return false;
  }
  return n >= 3;
}

interface Item { ordered: boolean; marker: string; start: number; text: string }

function listItem(s: string): Item | null {
  const c = s[0];
  if ((c === '-' || c === '*' || c === '+') && (s.length === 1 || isSpace(s[1]))) {
    return { ordered: false, marker: c, start: 1, text: s.slice(1).trim() };
  }
  let i = 0;
  while (i < 9 && isDigit(s[i])) i++;
  if (i === 0) return null;
  const d = s[i];
  if ((d === '.' || d === ')') && (s.length === i + 1 || isSpace(s[i + 1]))) {
    return { ordered: true, marker: d, start: Number(s.slice(0, i)), text: s.slice(i + 1).trim() };
  }
  return null;
}

function fenceOpen(s: string): { ch: string; len: number } | null {
  const ch = s[0];
  if (ch !== '`' && ch !== '~') return null;
  let n = 0;
  while (s[n] === ch) n++;
  if (n < 3) return null;
  // A backtick in the info string makes this inline code rather than a fence.
  if (ch === '`' && s.indexOf('`', n) !== -1) return null;
  return { ch, len: n };
}

function fenceCloses(s: string, f: Fence): boolean {
  const t = s.trim();
  if (t.length < f.len) return false;
  for (const c of t) if (c !== f.ch) return false;
  return true;
}

function dedent(line: string, cols: number): string {
  let i = 0;
  while (i < cols && line[i] === ' ') i++;
  return line.slice(i);
}

class BlockParser {
  /** The container at index d has quote depth d. Index zero is the root. */
  private quotes: HTMLElement[];
  private para: string[] = [];
  private table: Table | null = null;
  private fence: Fence | null = null;
  private lists: ListLevel[] = [];
  /** Buffer lines for the current item until its inline text can be rendered. */
  private item: { li: HTMLElement; lines: string[] } | null = null;
  private blankInList = false;

  constructor(root: HTMLElement, private readonly opts: MarkdownReaderOptions) {
    this.quotes = [root];
  }

  private get depth(): number {
    return this.quotes.length - 1;
  }

  private get container(): HTMLElement {
    return this.quotes[this.depth]!;
  }

  run(src: string): void {
    for (const raw of src.split('\n')) {
      const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
      if (this.fence && this.fenceLine(line)) continue;
      const { depth, rest } = peelQuotes(line, Infinity);
      const capped = Math.min(depth, MAX_NESTING);
      if (capped !== this.depth) this.enterDepth(capped);
      this.blockLine(rest);
    }
    if (this.fence) this.closeFence();
    this.closeBlocks();
  }

  /** Leaving the opening quote depth closes the fence. Return false so the
   *  caller parses that line again as a block. */
  private fenceLine(line: string): boolean {
    const f = this.fence!;
    const { depth, rest } = peelQuotes(line, f.depth);
    if (depth < f.depth) {
      this.closeFence();
      return false;
    }
    if (fenceCloses(rest, f)) {
      this.closeFence();
      return true;
    }
    f.lines.push(dedent(rest, f.indent));
    return true;
  }

  private closeFence(): void {
    const f = this.fence!;
    this.fence = null;
    const pre = document.createElement('pre');
    const code = document.createElement('code');
    code.textContent = f.lines.join('\n');
    pre.append(code);
    f.into.append(pre);
  }

  private enterDepth(depth: number): void {
    this.closeBlocks();
    if (depth < this.depth) {
      this.quotes.length = depth + 1;
      return;
    }
    while (this.depth < depth) {
      const q = document.createElement('blockquote');
      this.container.append(q);
      this.quotes.push(q);
    }
  }

  private blockLine(line: string): void {
    const { cols, at } = indentOf(line);
    const body = line.slice(at).trimEnd();

    if (body === '') {
      this.closePara();
      this.closeTable();
      if (this.lists.length) this.blankInList = true;
      return;
    }

    const fence = fenceOpen(body);
    if (fence) {
      this.closePara();
      this.closeTable();
      let into = this.container;
      if (cols > 0 && this.item) {
        this.drawItemText();
        into = this.item.li;
      } else {
        this.closeLists();
      }
      this.fence = { ...fence, indent: cols, depth: this.depth, lines: [], into };
      return;
    }

    const heading = this.headingOf(body);
    if (heading) {
      this.closeBlocks();
      this.container.append(heading);
      return;
    }

    if (isRule(body)) {
      this.closeBlocks();
      this.container.append(document.createElement('hr'));
      return;
    }

    if (this.table) {
      if (body.includes('|')) {
        this.tableRow(body);
        return;
      }
      this.closeTable();
    }

    const item = listItem(body);
    if (item) {
      this.closePara();
      this.addItem(cols, item);
      return;
    }

    const sep = separatorCells(body);
    const header = this.para[this.para.length - 1];
    if (
      sep > 0 &&
      sep <= MAX_TABLE_COLUMNS &&
      header !== undefined &&
      header.includes('|') &&
      cellsOf(header).length === sep
    ) {
      this.para.pop();
      this.closePara();
      this.closeLists();
      this.openTable(header, sep);
      return;
    }

    if (this.item && (!this.blankInList || cols >= 2)) {
      this.item.lines.push(body);
      this.blankInList = false;
      return;
    }

    this.closeLists();
    this.para.push(body);
  }

  private headingOf(body: string): HTMLElement | null {
    let n = 0;
    while (n < body.length && body[n] === '#') n++;
    if (n === 0 || n > 6) return null;
    if (body.length > n && !isSpace(body[n])) return null;
    let text = body.slice(n).trim();
    let end = text.length;
    while (end > 0 && text[end - 1] === '#') end--;
    if (end === 0) text = '';
    else if (end < text.length && isSpace(text[end - 1])) text = text.slice(0, end).trimEnd();
    const h = document.createElement(`h${Math.min(6, Math.max(3, n + 1))}`);
    appendInline(text, h, this.opts);
    return h;
  }

  private openTable(header: string, cols: number): void {
    const wrap = el('div', { className: 'md-table' });
    const table = document.createElement('table');
    const thead = document.createElement('thead');
    const tr = document.createElement('tr');
    for (const c of cellsOf(header)) {
      const th = document.createElement('th');
      appendInline(c, th, this.opts);
      tr.append(th);
    }
    thead.append(tr);
    table.append(thead);
    wrap.append(table);
    this.container.append(wrap);
    this.table = { cols, table, body: null };
  }

  private tableRow(line: string): void {
    const t = this.table!;
    if (!t.body) {
      t.body = document.createElement('tbody');
      t.table.append(t.body);
    }
    const cells = cellsOf(line);
    const tr = document.createElement('tr');
    // Do not pad rows to header width: a wide header and many short rows
    // would otherwise multiply DOM cells without corresponding input content.
    const n = Math.min(cells.length, t.cols);
    for (let k = 0; k < n; k++) {
      const td = document.createElement('td');
      appendInline(cells[k]!, td, this.opts);
      tr.append(td);
    }
    t.body.append(tr);
  }

  private addItem(indent: number, item: Item): void {
    this.drawItemText();
    this.blankInList = false;
    let top = this.lists[this.lists.length - 1];
    if (top && indent >= top.indent + 2 && this.lists.length < MAX_NESTING && this.item) {
      top = this.openList(indent, item, this.item.li);
    } else {
      while (this.lists.length > 1 && indent < this.lists[this.lists.length - 1]!.indent) this.lists.pop();
      top = this.lists[this.lists.length - 1];
      if (!top) {
        top = this.openList(indent, item, this.container);
      } else if (top.ordered !== item.ordered || top.marker !== item.marker) {
        this.lists.pop();
        top = this.openList(top.indent, item, top.parent);
      }
    }
    const li = document.createElement('li');
    top.list.append(li);
    this.item = { li, lines: item.text === '' ? [] : [item.text] };
  }

  private openList(indent: number, item: Item, parent: HTMLElement): ListLevel {
    const list = document.createElement(item.ordered ? 'ol' : 'ul');
    if (item.ordered && item.start !== 1) (list as HTMLOListElement).start = item.start;
    parent.append(list);
    const level = { indent, ordered: item.ordered, marker: item.marker, list, parent };
    this.lists.push(level);
    return level;
  }

  private drawItemText(): void {
    if (!this.item || this.item.lines.length === 0) return;
    appendInline(this.item.lines.join('\n'), this.item.li, this.opts);
    this.item.lines = [];
  }

  private closePara(): void {
    if (this.para.length === 0) return;
    const p = document.createElement('p');
    appendInline(this.para.join('\n'), p, this.opts);
    this.container.append(p);
    this.para = [];
  }

  private closeTable(): void {
    this.table = null;
  }

  private closeLists(): void {
    this.drawItemText();
    this.item = null;
    this.lists = [];
    this.blankInList = false;
  }

  private closeBlocks(): void {
    this.closePara();
    this.closeTable();
    this.closeLists();
  }
}


type Tag = 'strong' | 'em';

type Tok =
  | { t: 'text'; s: string }
  | { t: 'code'; s: string }
  | {
      t: 'delim';
      ch: '*' | '_';
      rem: number;
      canOpen: boolean;
      canClose: boolean;
      /** Marks this run opens, innermost first (the order they were paired in). */
      opens: Tag[];
      /** Marks this run closes, innermost first. */
      closes: Tag[];
    }
  | { t: 'lopen'; matched: boolean; href: string | null; destination: string | null }
  | { t: 'lclose'; raw: string; url: string; matched: boolean };

const ASCII_PUNCT = '!"#$%&\'()*+,-./:;<=>?@[\\]^_`{|}~';

const isAlnum = (c: string | undefined): boolean =>
  c !== undefined && ((c >= '0' && c <= '9') || c.toLowerCase() !== c.toUpperCase());

function safeHref(raw: string): string | null {
  let u: URL;
  try {
    u = new URL(raw);
  } catch {
    return null;
  }
  return u.protocol === 'http:' || u.protocol === 'https:' ? u.href : null;
}

/** A destination with a URI scheme is never reinterpreted as a resident path. */
function hasUriScheme(raw: string): boolean {
  return /^[A-Za-z][A-Za-z0-9+.-]*:/.test(raw);
}

/** Positions of every backtick run, by run length, read in one pass, so that a
 *  code span's closing run is found without scanning ahead again. */
function backtickRuns(s: string): Map<number, { at: number[]; next: number }> {
  const runs = new Map<number, { at: number[]; next: number }>();
  for (let i = 0; i < s.length; ) {
    if (s[i] !== '`') { i++; continue; }
    let j = i;
    while (s[j] === '`') j++;
    const n = j - i;
    let r = runs.get(n);
    if (!r) { r = { at: [], next: 0 }; runs.set(n, r); }
    r.at.push(i);
    i = j;
  }
  return runs;
}

/** For each position, where a link address starting there ends: the index of
 *  the `)` that closes it, or -1 when whitespace or the end of the text comes
 *  first. Parentheses inside an address must balance, as in CommonMark, so
 *  `Foo_(bar))` ends at the second `)`.
 *
 *  Read in one pass from the right, so that no stretch of text is scanned
 *  again for each `](` in it. The closing `)` for a start at nesting level L
 *  (the count of `(` minus `)` before it) is the first `)` at or after it that
 *  is read at level L — level moves by one per parenthesis, so it cannot fall
 *  below L anywhere earlier. `next` holds that first `)` per level, and is
 *  emptied at whitespace, which no address crosses. */
function addressStops(s: string): Int32Array {
  const n = s.length;
  const level = new Int32Array(n + 1);
  for (let i = 0, l = 0; i < n; i++) {
    level[i] = l;
    if (s[i] === '(') l++;
    else if (s[i] === ')') l--;
  }
  const out = new Int32Array(n + 1).fill(-1);
  const next = new Map<number, number>();
  for (let q = n - 1; q >= 0; q--) {
    const c = s[q]!;
    if (isSpace(c)) {
      next.clear();
      continue;
    }
    if (c === ')') next.set(level[q]!, q);
    out[q] = next.get(level[q]!) ?? -1;
  }
  return out;
}

const INLINE_MARKS: ReadonlySet<string> = new Set(['\\', '`', '*', '_', '[', ']']);

function tokenize(s: string): Tok[] {
  const toks: Tok[] = [];
  let buf = '';
  const flush = (): void => {
    if (buf) { toks.push({ t: 'text', s: buf }); buf = ''; }
  };
  let runs: ReturnType<typeof backtickRuns> | null = null;
  let stops: Int32Array | null = null;

  for (let i = 0; i < s.length; ) {
    const c = s[i]!;

    if (c === '\\' && i + 1 < s.length && ASCII_PUNCT.includes(s[i + 1]!)) {
      buf += s[i + 1];
      i += 2;
      continue;
    }

    if (c === '`') {
      let j = i;
      while (s[j] === '`') j++;
      const n = j - i;
      runs ??= backtickRuns(s);
      const r = runs.get(n);
      let close = -1;
      if (r) {
        while (r.next < r.at.length && r.at[r.next]! < j) r.next++;
        if (r.next < r.at.length) close = r.at[r.next]!;
      }
      if (close === -1) {
        buf += s.slice(i, j);
        i = j;
        continue;
      }
      flush();
      let code = s.slice(j, close).replaceAll('\n', ' ');
      if (code.length >= 2 && code[0] === ' ' && code[code.length - 1] === ' ' && code.trim() !== '') {
        code = code.slice(1, -1);
      }
      toks.push({ t: 'code', s: code });
      i = close + n;
      continue;
    }

    if (c === '*' || c === '_') {
      let j = i;
      while (s[j] === c) j++;
      const before = s[i - 1];
      const after = s[j];
      let canOpen = after !== undefined && !isSpace(after);
      let canClose = before !== undefined && !isSpace(before);
      if (c === '_') {
        canOpen &&= !isAlnum(before);
        canClose &&= !isAlnum(after);
      }
      flush();
      toks.push({ t: 'delim', ch: c, rem: j - i, canOpen, canClose, opens: [], closes: [] });
      i = j;
      continue;
    }

    if (c === '[') {
      flush();
      toks.push({ t: 'lopen', matched: false, href: null, destination: null });
      i++;
      continue;
    }

    if (c === ']' && s[i + 1] === '(') {
      let start = i + 2;
      while (s[start] === ' ') start++;
      stops ??= addressStops(s);
      const stop = stops[start]!;
      if (stop !== -1) {
        flush();
        toks.push({ t: 'lclose', raw: s.slice(i, stop + 1), url: s.slice(start, stop), matched: false });
        i = stop + 1;
        continue;
      }
    }

    // A single slice avoids allocating a string fragment per character.
    let j = i + 1;
    while (j < s.length && !INLINE_MARKS.has(s[j]!)) j++;
    buf += s.slice(i, j);
    i = j;
  }
  flush();
  return toks;
}

/** Remove openers that would cross the pair just formed. */
function cut(stack: number[], index: number): void {
  while (stack.length && stack[stack.length - 1]! > index) stack.pop();
}

/** Pairs openers with closers, in two passes, each linear.
 *
 *  Links first, because a link's brackets bind tighter than emphasis: in
 *  `*a [b* c](url)` the link is `b* c`. Links do not nest — pairing one turns
 *  every earlier unpaired `[` into text — so link spans never overlap.
 *
 *  Then emphasis. A closer inside a link may only pair with an opener inside
 *  the same link, and an opener left unpaired when its link ends is dropped, so
 *  emphasis never crosses a link's edge. Every opener enters a stack at most
 *  once and leaves it at most once, and each pairing consumes at least one
 *  delimiter character. Pairs never cross: making one drops every unpaired
 *  opener inside it from the other stack. */
function pair(toks: Tok[]): void {
  const links: number[] = [];
  for (let idx = 0; idx < toks.length; idx++) {
    const tok = toks[idx]!;
    if (tok.t === 'lopen') {
      links.push(idx);
    } else if (tok.t === 'lclose') {
      const oi = links.pop();
      if (oi === undefined) continue;
      const o = toks[oi] as Extract<Tok, { t: 'lopen' }>;
      o.matched = true;
      o.href = safeHref(tok.url);
      o.destination = tok.url;
      tok.matched = true;
      links.length = 0;
    }
  }

  const stars: number[] = [];
  const unders: number[] = [];
  // Use the containing link's opener index as the pairing boundary, or -1 outside.
  let floor = -1;
  for (let idx = 0; idx < toks.length; idx++) {
    const tok = toks[idx]!;
    if (tok.t === 'lopen' && tok.matched) {
      floor = idx;
    } else if (tok.t === 'lclose' && tok.matched) {
      cut(stars, floor);
      cut(unders, floor);
      floor = -1;
    } else if (tok.t === 'delim') {
      const own = tok.ch === '*' ? stars : unders;
      const other = tok.ch === '*' ? unders : stars;
      if (tok.canClose) {
        while (tok.rem > 0 && own.length && own[own.length - 1]! > floor) {
          const oi = own[own.length - 1]!;
          const o = toks[oi] as Extract<Tok, { t: 'delim' }>;
          const k = o.rem >= 2 && tok.rem >= 2 ? 2 : 1;
          const tag: Tag = k === 2 ? 'strong' : 'em';
          o.rem -= k;
          tok.rem -= k;
          o.opens.push(tag);
          tok.closes.push(tag);
          if (o.rem === 0) own.pop();
          cut(other, oi);
        }
      }
      if (tok.rem > 0 && tok.canOpen) own.push(idx);
    }
  }
}

function appendText(into: HTMLElement, s: string): void {
  let from = 0;
  for (let nl = s.indexOf('\n'); nl !== -1; nl = s.indexOf('\n', from)) {
    if (nl > from) into.append(s.slice(from, nl));
    into.append(document.createElement('br'));
    from = nl + 1;
  }
  if (from < s.length) into.append(s.slice(from));
}

/** The inline renderer uses an explicit element stack to avoid recursion on input nesting. */
function appendInline(src: string, into: HTMLElement, opts: MarkdownReaderOptions): void {
  const toks = tokenize(src);
  pair(toks);
  const open: HTMLElement[] = [into];
  // Link syntax has its own scope. The element stack can contain repeated
  // entries at the nesting cap, so it cannot answer whether code is linked.
  let inLink = false;
  const top = (): HTMLElement => open[open.length - 1]!;
  for (const tok of toks) {
    switch (tok.t) {
      case 'text':
        appendText(top(), tok.s);
        break;
      case 'code': {
        const code = document.createElement('code');
        code.textContent = tok.s;
        const candidate = pathCandidate(tok.s);
        if (candidate !== null) opts.candidates?.set(code, candidate);
        const target = opts.onPath && !inLink
          ? codePathTarget(tok.s, opts) : null;
        if (target !== null && opts.onPath) {
          const b = pathButton(target, opts.onPath);
          b.append(code);
          top().append(b);
        } else {
          if (candidate !== null && !inLink && opts.onPath) {
            const slot = document.createElement('span');
            slot.className = 'path-link-placeholder';
            slot.setAttribute('data-path-candidate', candidate);
            slot.append(code);
            top().append(slot);
          } else top().append(code);
        }
        break;
      }
      case 'delim': {
        for (let k = 0; k < tok.closes.length; k++) open.pop();
        if (tok.rem > 0) appendText(top(), tok.ch.repeat(tok.rem));
        for (let k = tok.opens.length - 1; k >= 0; k--) {
          // Repeat the deepest element beyond the cap to balance closers
          // without creating more elements or discarding text.
          if (open.length > MAX_NESTING) {
            open.push(top());
            continue;
          }
          const e = document.createElement(tok.opens[k]!);
          top().append(e);
          open.push(e);
        }
        break;
      }
      case 'lopen': {
        const candidate = tok.destination === null ? null : linkCandidate(tok.destination);
        if (!tok.matched) {
          appendText(top(), '[');
        } else if (opts.candidates && tok.href === null && candidate !== null) {
          const label = document.createElement('span');
          opts.candidates.set(label, candidate);
          top().append(label);
          open.push(label);
          inLink = true;
        } else if (tok.href !== null) {
          const a = document.createElement('a');
          a.setAttribute('href', tok.href);
          a.setAttribute('target', '_blank');
          a.setAttribute('rel', 'noopener noreferrer');
          top().append(a);
          open.push(a);
          inLink = true;
        } else if (candidate !== null && opts.onPath) {
          const target = opts.resolved?.get(candidate) ?? null;
          if (target !== null) {
            const b = pathButton(target, opts.onPath);
            const label = document.createElement('span');
            label.className = 'path-link-label';
            b.append(label);
            top().append(b);
            open.push(label);
          } else {
            const slot = document.createElement('span');
            slot.className = 'path-link-placeholder';
            slot.setAttribute('data-path-candidate', candidate);
            slot.setAttribute('data-path-label', '');
            top().append(slot);
            open.push(slot);
          }
          inLink = true;
        } else {
          // Preserve a rejected link's label without a clickable element.
          open.push(top());
          inLink = true;
        }
        break;
      }
      case 'lclose':
        if (tok.matched) {
          open.pop();
          inLink = false;
        }
        else appendText(top(), tok.raw);
        break;
    }
  }
}
