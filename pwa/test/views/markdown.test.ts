// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect } from 'vitest';
import { renderMarkdown, MAX_NESTING, MAX_TABLE_COLUMNS } from '../../src/views/markdown.js';

// The only elements the renderer may ever create. Kept here rather than
// exported from the module, so the module cannot widen it and pass its own test.
const ALLOWED = new Set(
  'div p br strong em code pre h3 h4 h5 h6 ul ol li blockquote hr table thead tbody tr th td a'.split(' '),
);

function tagsOf(root: HTMLElement): string[] {
  return [root, ...root.querySelectorAll('*')].map((e) => e.tagName.toLowerCase());
}

/** Renders, and fails the calling test at once if any element is outside the
 *  allowed set — so every input in this file is also an allowed-tag check. */
function render(src: string): HTMLElement {
  const root = renderMarkdown(src);
  const stray = tagsOf(root).filter((t) => !ALLOWED.has(t));
  expect(stray).toEqual([]);
  return root;
}

function depthOf(root: HTMLElement, tag: string): number {
  let deepest = 0;
  for (const e of root.querySelectorAll(tag)) {
    let d = 0;
    for (let n: Element | null = e; n && n !== root; n = n.parentElement) {
      if (n.tagName.toLowerCase() === tag) d++;
    }
    deepest = Math.max(deepest, d);
  }
  return deepest;
}

// A Claude reply as the design's mockup draws it.
const REPLY = `## Gate timings after the split

The slow vitest files are now spread over four shards. **All gates pass.**

| Gate | Before | After | Change |
| --- | ---: | ---: | --- |
| \`rust-tests\` | 4m 12s | 3m 58s | -6% |
| \`pwa-unit\` | 2m 40s | 1m 05s | -59% |
| \`walkthrough\` | 6m 31s | 3m 02s | -53% |
| \`device\` | 9m 10s | 8m 47s | -4% |

Next steps:

1. Merge \`gate-leftovers\` into \`main\`.
2. Re-run \`make check-everything\` on the merge.
3. Close \`d-slow-vitest\` on the [tracker](https://10.7.0.1:8443/).

> The device gate barely moved: it is bound by WebKit start-up, not by the tests.`;

/** One stored body from the 2026-10-20 capture fixture, by its `_shape`. */
function measured(shape: string): Record<string, unknown> {
  const path = join(__dirname, '../fixtures/harness-2026-10-20/trace-records.jsonl');
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (line.trim() === '') continue;
    const { _shape, ...body } = JSON.parse(line) as Record<string, unknown>;
    if (_shape === shape) return body;
  }
  throw new Error(`no fixture line for ${shape}`);
}

test('the mockup reply draws its table, heading, list, quote and bold', () => {
  const root = render(REPLY);
  expect(root.tagName).toBe('DIV');
  expect(root.className).toBe('md');
  const tables = root.querySelectorAll('table');
  expect(tables.length).toBe(1);
  expect([...tables[0]!.querySelectorAll('thead th')].map((th) => th.textContent)).toEqual([
    'Gate', 'Before', 'After', 'Change',
  ]);
  expect(tables[0]!.querySelectorAll('tbody tr').length).toBe(4);
  expect(tables[0]!.querySelector('tbody td code')?.textContent).toBe('rust-tests');
  expect(root.querySelector('h3')?.textContent).toBe('Gate timings after the split');
  const ol = root.querySelectorAll('ol');
  expect(ol.length).toBe(1);
  expect(ol[0]!.querySelectorAll('li').length).toBe(3);
  expect(root.querySelectorAll('blockquote').length).toBe(1);
  expect([...root.querySelectorAll('strong')].map((s) => s.textContent)).toContain('All gates pass.');
  const link = root.querySelector('a');
  expect(link?.textContent).toBe('tracker');
});

test('the measured Codex agentMessage table draws one table, one row per source row', () => {
  const item = measured('codex agentMessage table').item as { text: string };
  const sourceRows = item.text.split('\n').filter((l) => l.startsWith('|')).length - 2;
  expect(sourceRows).toBeGreaterThan(0);
  const root = render(item.text);
  const tables = root.querySelectorAll('table');
  expect(tables.length).toBe(1);
  expect(tables[0]!.querySelectorAll('tbody tr').length).toBe(sourceRows);
  expect(root.querySelector('strong')?.textContent).toBe('There are 3 files.');
});

test('raw HTML in a reply is its literal text, never an element', () => {
  const src = '<script>alert(1)</script>\n<img src=x onerror=alert(1)>';
  const root = render(src);
  expect(root.querySelector('script')).toBeNull();
  expect(root.querySelector('img')).toBeNull();
  expect(root.textContent).toContain('<script>');
  expect(root.textContent).toContain('<img src=x onerror=alert(1)>');
  // The same in every inline position: a heading, a cell, a list item, a quote.
  const nested = render(
    '### <script>x</script>\n\n| a |\n| - |\n| <img src=x onerror=alert(1)> |\n\n- <b>x</b>\n\n> <iframe>',
  );
  expect(nested.querySelector('script, img, b, iframe')).toBeNull();
  expect(nested.textContent).toContain('<iframe>');
  // And inside code, which is the one place the renderer fills an element
  // with `textContent` directly: a span and a fence.
  const code = render('a `<img src=x onerror=alert(1)>` b\n\n```\n<script>alert(1)</script>\n```');
  expect(code.querySelector('script, img')).toBeNull();
  expect([...code.querySelectorAll('code')].map((c) => c.textContent)).toEqual([
    '<img src=x onerror=alert(1)>',
    '<script>alert(1)</script>',
  ]);
});

test('a link that is not http or https is drawn as its words', () => {
  for (const url of [
    'JavaScript:alert(1)',
    ' javascript:alert(1)',
    'java\tscript:alert(1)',
    // These two reach the address check itself: the URL parser strips a
    // leading control character, and a percent-encoded colon is no scheme.
    '\u0001javascript:alert(1)',
    'javascript%3Aalert(1)',
    'data:text/html,x',
    'docs/readme.md',
  ]) {
    const root = render(`see [the words](${url}) here`);
    expect(root.querySelector('a'), url).toBeNull();
    expect(root.textContent, url).toContain('the words');
  }
});

test('an https link is a link with exactly href, rel and target', () => {
  const root = render('see [the site](https://example.com) here');
  const links = root.querySelectorAll('a');
  expect(links.length).toBe(1);
  const a = links[0]!;
  expect(a.getAttributeNames().sort()).toEqual(['href', 'rel', 'target']);
  expect(a.getAttribute('rel')).toBe('noopener noreferrer');
  expect(a.getAttribute('target')).toBe('_blank');
  expect(new URL(a.getAttribute('href')!).protocol).toBe('https:');
  expect(a.textContent).toBe('the site');
});

test('a link whose address holds balanced parentheses opens that whole address', () => {
  const root = render('see [Foo](https://en.wikipedia.org/wiki/Foo_(bar)) here');
  const a = root.querySelector('a')!;
  expect(a.getAttribute('href')).toBe('https://en.wikipedia.org/wiki/Foo_(bar)');
  expect(a.textContent).toBe('Foo');
  expect(root.textContent).toBe('see Foo here');

  const nested = render('[n](https://example.com/a(b(c)d)e)').querySelector('a')!;
  expect(nested.getAttribute('href')).toBe('https://example.com/a(b(c)d)e');

  // An unmatched closing parenthesis after the address is text again.
  const after = render('[x](https://example.com/a)b)');
  expect(after.querySelector('a')!.getAttribute('href')).toBe('https://example.com/a');
  expect(after.textContent).toBe('xb)');

  // An opening parenthesis that is never closed leaves no link at all.
  const open = render('[x](https://example.com/(a)');
  expect(open.querySelector('a')).toBeNull();
  expect(open.textContent).toBe('[x](https://example.com/(a)');

  // No address crosses a space, balanced or not.
  const spaced = render('[x](https://example.com/(a b))');
  expect(spaced.querySelector('a')).toBeNull();
  expect(spaced.textContent).toBe('[x](https://example.com/(a b))');
});

// Pathological inputs are small and fixed: just above the cap, never a stress
// size. None exceeds 20 KB and none is built quadratically.
const LIMIT = 20 * 1024;

test('twelve quote markers on one line nest exactly MAX_NESTING deep', () => {
  expect(MAX_NESTING).toBe(8);
  const root = render('>'.repeat(12) + ' deep');
  expect(depthOf(root, 'blockquote')).toBe(MAX_NESTING);
  expect(root.textContent).toContain('deep');
});

test('two hundred quote markers on one line hit the same cap', () => {
  const root = render('>'.repeat(200) + ' deep');
  expect(depthOf(root, 'blockquote')).toBe(MAX_NESTING);
  expect(root.textContent).toContain('deep');
});

test('a twelve-level indented list nests exactly MAX_NESTING deep', () => {
  const src = Array.from({ length: 12 }, (_, k) => '  '.repeat(k) + '- x' + k).join('\n');
  const root = render(src);
  expect(depthOf(root, 'ul')).toBe(MAX_NESTING);
  expect(root.querySelectorAll('li').length).toBe(12);
  expect(root.textContent).toContain('x11');
});

test('twelve nested emphasis marks nest at most MAX_NESTING deep, words kept', () => {
  // `*w _w *w … core … w* w_ w*`: twelve properly nested pairs.
  const marks = Array.from({ length: 12 }, (_, k) => (k % 2 ? '_' : '*'));
  const open = marks.map((m) => m + 'w ').join('');
  const close = [...marks].reverse().map((m) => ' w' + m).join('');
  const root = render(open + 'core' + close);
  let deepest = 0;
  for (const e of root.querySelectorAll('em, strong')) {
    let d = 0;
    for (let n: Element | null = e; n && n !== root; n = n.parentElement) {
      if (n.tagName === 'EM' || n.tagName === 'STRONG') d++;
    }
    deepest = Math.max(deepest, d);
  }
  expect(deepest).toBe(MAX_NESTING);
  expect(root.textContent).toContain('core');
  expect(root.textContent!.split('w').length - 1).toBe(24);
});

test('20 KB runs of emphasis, link and backtick marks return', () => {
  // Led by a word, so a run that would read as a rule stays a paragraph; the
  // whole rendered string, prefix included, stays within the limit.
  const PREFIX = 'x ';
  const fill = (unit: string): string =>
    PREFIX + unit.repeat(Math.floor((LIMIT - PREFIX.length) / unit.length));
  const runs = [
    fill('*_'),
    fill('**_ '),
    fill('_*a* '),
    fill('*'),
    fill('*a'),
    fill('['),
    fill('[a](h'),
    fill('](](h'),
    fill('](('),
    fill('](a)('),
    fill('[a](()'),
    fill('` `` ``` '),
  ];
  for (const src of runs) {
    expect(src.length).toBeLessThanOrEqual(LIMIT);
    const root = render(src);
    expect(root.textContent!.length).toBeGreaterThan(0);
  }
});

const elementCount = (root: HTMLElement): number => root.querySelectorAll('*').length + 1;

test('a wide header over many short rows draws work in proportion to the input', () => {
  for (const cols of [MAX_TABLE_COLUMNS, 2_500]) {
    const header = '|a'.repeat(cols) + '|';
    const sep = '|-'.repeat(cols) + '|';
    const rows = Array.from({ length: Math.floor((LIMIT - 2 * header.length) / 2) - 1 }, () => '|');
    const src = [header, sep, ...rows].join('\n');
    expect(src.length).toBeLessThanOrEqual(LIMIT);
    const root = render(src);
    expect(elementCount(root), `${cols} columns`).toBeLessThanOrEqual(src.length);
  }
});

test('a header wider than MAX_TABLE_COLUMNS is a paragraph, every word kept', () => {
  expect(MAX_TABLE_COLUMNS).toBe(32);
  const table = (cols: number): string =>
    [
      Array.from({ length: cols }, (_, k) => `| h${k} `).join('') + '|',
      '|---'.repeat(cols) + '|',
      Array.from({ length: cols }, (_, k) => `| c${k} `).join('') + '|',
    ].join('\n');
  const wide = render(table(MAX_TABLE_COLUMNS + 1));
  expect(wide.querySelector('table')).toBeNull();
  expect(wide.textContent).toContain(`h${MAX_TABLE_COLUMNS}`);
  expect(wide.textContent).toContain(`c${MAX_TABLE_COLUMNS}`);
  const fits = render(table(MAX_TABLE_COLUMNS));
  expect(fits.querySelectorAll('table').length).toBe(1);
  expect(fits.querySelectorAll('thead th').length).toBe(MAX_TABLE_COLUMNS);
});

test('a short row draws only its own cells', () => {
  const root = render('| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 |');
  const rows = [...root.querySelectorAll('tbody tr')].map((tr) => tr.querySelectorAll('td').length);
  expect(rows).toEqual([1, 3]);
});

test('emphasis, bold, code and escapes', () => {
  const root = render('a *em* b **strong** c `x *not em*` d \\*lit\\* e ***both*** snake_case_name');
  expect([...root.querySelectorAll('em')].map((e) => e.textContent)).toEqual(['em', 'both']);
  expect([...root.querySelectorAll('strong')].map((e) => e.textContent)).toEqual(['strong', 'both']);
  expect(root.querySelector('code')?.textContent).toBe('x *not em*');
  expect(root.textContent).toContain('*lit*');
  expect(root.textContent).toContain('snake_case_name');
  // Emphasis that crosses a link does not nest wrongly; it stays legible.
  const crossed = render('*a [b* c](https://example.com)');
  expect(crossed.querySelector('a')?.textContent).toBe('b* c');
});

test('a fenced block is verbatim inside pre > code', () => {
  const body = '<b>x</b>\n> not a quote\n# not a heading\n| a | b |\n|---|---|\n**raw**';
  const root = render('before\n\n```ts\n' + body + '\n```\n\nafter');
  const code = root.querySelector('pre > code');
  expect(code?.textContent).toBe(body);
  expect(root.querySelector('blockquote, h3, table, strong, b')).toBeNull();
  expect(root.querySelectorAll('p').length).toBe(2);
});

test('an unclosed fence runs to the end', () => {
  const root = render('text\n\n```\nline one\n\nline three');
  expect(root.querySelector('pre > code')?.textContent).toBe('line one\n\nline three');
});

test('pipes with no separator row are a paragraph', () => {
  const root = render('| a | b |\n| c | d |');
  expect(root.querySelector('table')).toBeNull();
  const p = root.querySelector('p');
  expect(p?.textContent).toBe('| a | b || c | d |');
  expect(p?.querySelectorAll('br').length).toBe(1);
});

test('a table is wrapped in div.md-table', () => {
  const root = render('| a | b |\n|---|---|\n| 1 | 2 |');
  const table = root.querySelector('table');
  expect(table?.parentElement?.tagName).toBe('DIV');
  expect(table?.parentElement?.className).toBe('md-table');
});

test('headings, rules, lists, quotes and line breaks', () => {
  const root = render(
    '# one\n#### four\n####### seven\n\n---\n\n- a\n- b\n  - nested\n\n3) third\n4) fourth\n\nline one\nline two\n\n> q1\n>\n> q2',
  );
  expect(root.querySelector('h3')?.textContent).toBe('one');
  expect(root.querySelector('h5')?.textContent).toBe('four');
  // Seven hashes is not a heading.
  expect(root.textContent).toContain('####### seven');
  expect(root.querySelectorAll('hr').length).toBe(1);
  expect(root.querySelector('ul > li > ul > li')?.textContent).toBe('nested');
  const ol = root.querySelector('ol') as HTMLOListElement;
  expect(ol.start).toBe(3);
  expect(ol.querySelectorAll('li').length).toBe(2);
  const para = [...root.querySelectorAll('p')].find((p) => p.textContent === 'line oneline two');
  expect(para?.querySelectorAll('br').length).toBe(1);
  expect(root.querySelectorAll('blockquote').length).toBe(1);
  expect(root.querySelectorAll('blockquote p').length).toBe(2);
});

// ---------- path links ----------

import { pathCandidates } from '../../src/views/markdown.js';

test('the_operator_case_draws_pdf_and_html_plain', () => {
  const got: string[] = [];
  const root = renderMarkdown('Use `pdf` and `html`, then `reports/run.html` or [the PDF](report.pdf).', {
    resolved: new Map(), onPath: (p) => got.push(p),
  });
  expect(root.querySelector('button.path-link')).toBeNull();
  expect(root.textContent).toBe('Use pdf and html, then reports/run.html or the PDF.');
  expect(got).toEqual([]);
});

test('a_resolved_code_span_is_a_path_button', () => {
  const got: string[] = [];
  const root = renderMarkdown('`README` and `src/main.ts:17:4` and `missing.txt`', {
    resolved: new Map([['README', 'docs/README'], ['src/main.ts', 'project/src/main.ts']]),
    onPath: (p) => got.push(p),
  });
  const buttons = [...root.querySelectorAll<HTMLButtonElement>('button.path-link')];
  expect(buttons.map((b) => b.dataset.pathLink)).toEqual(['docs/README', 'project/src/main.ts']);
  expect(buttons.map((b) => b.textContent)).toEqual(['README', 'src/main.ts:17:4']);
  buttons.forEach((b) => b.click());
  expect(got).toEqual(['docs/README', 'project/src/main.ts']);
  expect(root.querySelectorAll('code')).toHaveLength(3);
});

test('a_codex_word_label_link_keeps_its_label_and_drops_the_line_suffix', () => {
  const src = '[**implementation ledger**](/abs/project/ledger.md:12)';
  expect(pathCandidates(src)).toEqual([{ text: 'implementation ledger', candidate: '/abs/project/ledger.md' }]);
  const got: string[] = [];
  const root = renderMarkdown(src, {
    resolved: new Map([['/abs/project/ledger.md', 'ledger.md']]), onPath: (p) => got.push(p),
  });
  const button = root.querySelector<HTMLButtonElement>('button.path-link')!;
  expect(button?.textContent).toBe('implementation ledger');
  expect(button?.querySelector('strong')?.textContent).toBe('implementation ledger');
  expect(button?.dataset.pathLink).toBe('ledger.md');
  button.click();
  expect(got).toEqual(['ledger.md']);
});

test('prose_paths_are_never_candidates', () => {
  expect(pathCandidates('Read /abs/project/file.md and src/main.ts:12.\n\nreport.pdf is ready.')).toEqual([]);
});

test('candidates_list_code_spans_and_link_destinations_in_order', () => {
  const src = [
    '`README` and [the report](./report.pdf:2-7)',
    '## `src/main.ts:4:9`',
    '> [a **page**](/abs/page.html:12)',
    '- `dir/` and `../other` and `./local`',
    '',
    '```text',
    '`ignored.ts` [ignored](ignored.md)',
    '```',
    '',
    '\\`escaped.ts\\` [external](https://example.test/file.md) [mail](mailto:file.md)',
  ].join('\n');
  expect(pathCandidates(src)).toEqual([
    { text: 'README', candidate: 'README' },
    { text: 'the report', candidate: './report.pdf' },
    { text: 'src/main.ts:4:9', candidate: 'src/main.ts' },
    { text: 'a page', candidate: '/abs/page.html' },
    { text: 'dir/', candidate: 'dir/' },
    { text: '../other', candidate: '../other' },
    { text: './local', candidate: './local' },
  ]);
});

test('an_absent_map_links_nothing', () => {
  const got: string[] = [];
  const root = renderMarkdown('`README` `report.pdf` [the page](docs/page.html)', { onPath: (p) => got.push(p) });
  const buttons = [...root.querySelectorAll<HTMLButtonElement>('button.path-link')];
  expect(buttons).toHaveLength(0);
  buttons.forEach((b) => b.click());
  expect(got).toEqual([]);
});

test('short_external_destinations_are_not_path_candidates_but_README_line_numbers_are', () => {
  expect(pathCandidates('[word](http:12) [secure](https:12) [readme](README:12)')).toEqual([
    { text: 'readme', candidate: 'README' },
  ]);
  const root = renderMarkdown('[word](http:12)', { resolved: new Map([['http', 'http']]), onPath: () => {} });
  expect(root.querySelector('a')?.textContent).toBe('word');
  expect(root.querySelector('button')).toBeNull();
});

test('candidates_reject_only_the_named_forms_and_strip_only_line_suffixes', () => {
  for (const text of ['', ' ', 'two words', ' leading', 'trailing ', 'https://a/b', '~/file']) {
    expect(pathCandidates(`\`\`${text}\`\``), text).toEqual([]);
  }
  for (const [text, candidate] of [
    ['plain', 'plain'], ['pdf', 'pdf'], ['.html', '.html'], ['/etc/passwd', '/etc/passwd'],
    ['x:12', 'x'], ['x:12-19', 'x'], ['x:12:4', 'x'], ['x:abc', 'x:abc'],
    ['x#L12', 'x#L12'], ['x:12-', 'x:12-'], ['./x/', './x/'], ['javascript:foo', 'javascript:foo'],
  ]) {
    expect(pathCandidates(`\`${text}\``), text).toEqual([{ text, candidate }]);
  }
  expect(pathCandidates('[word](README:12)')).toEqual([{ text: 'word', candidate: 'README' }]);
  expect(pathCandidates('[word](./file.md:12)')).toEqual([{ text: 'word', candidate: './file.md' }]);
  for (const destination of ['javascript:foo/bar', 'file:/etc/passwd', 'data:text/html,x', '~/file']) {
    expect(pathCandidates(`[word](${destination})`), destination).toEqual([]);
    expect(renderMarkdown(`[word](${destination})`, {
      resolved: new Map([[destination, 'file']]), onPath: () => {},
    }).querySelector('button.path-link'), destination).toBeNull();
  }
});

test('a_path_code_span_is_a_button_that_opens_the_explorer', () => {
  const got: string[] = [];
  const root = renderMarkdown('see `src/app.ts` and `foo`', { resolved: new Map([['src/app.ts', 'src/app.ts']]), onPath: (p) => got.push(p) });
  const btns = root.querySelectorAll('button.path-link');
  expect(btns).toHaveLength(1);
  expect(btns[0]!.getAttribute('data-path-link')).toBe('src/app.ts');
  expect(btns[0]!.querySelector('code')!.textContent).toBe('src/app.ts');
  (btns[0] as HTMLElement).click();
  expect(got).toEqual(['src/app.ts']);
});

test('without_onPath_the_code_span_is_unchanged', () => {
  const root = renderMarkdown('see `src/app.ts`');
  expect(root.querySelector('button')).toBeNull();
  expect(root.querySelector('code')!.parentElement!.tagName).toBe('P');
});

test('a_link_keeps_working_as_before', () => {
  const root = renderMarkdown('[`src/app.ts`](https://x.example/a)', { onPath: () => {} });
  expect(root.querySelector('a')!.getAttribute('href')).toBe('https://x.example/a');
  expect(root.querySelector('button')).toBeNull();
});

test('an absolute local Markdown destination opens its relative file path', () => {
  const got: string[] = [];
  const root = renderMarkdown('[the report](/home/u/proj/reports/run.html)', {
    resolved: new Map([['/home/u/proj/reports/run.html', 'reports/run.html']]), onPath: (p) => got.push(p),
  });
  const buttons = root.querySelectorAll('button.path-link[data-path-link]');
  expect(buttons).toHaveLength(1);
  expect(buttons[0]!.getAttribute('data-path-link')).toBe('reports/run.html');
  expect(buttons[0]!.textContent).toBe('the report');
  (buttons[0] as HTMLButtonElement).click();
  expect(got).toEqual(['reports/run.html']);
});

test('a relative Markdown destination opens its relative file path', () => {
  const got: string[] = [];
  const root = renderMarkdown('[the report](reports/run.html)', { resolved: new Map([['reports/run.html', 'reports/run.html']]), onPath: (p) => got.push(p) });
  const buttons = root.querySelectorAll('button.path-link[data-path-link]');
  expect(buttons).toHaveLength(1);
  expect(buttons[0]!.getAttribute('data-path-link')).toBe('reports/run.html');
  expect(buttons[0]!.textContent).toBe('the report');
  (buttons[0] as HTMLButtonElement).click();
  expect(got).toEqual(['reports/run.html']);
});

test('a local Markdown destination preserves emphasis inside one path button', () => {
  const root = renderMarkdown('[**the report**](reports/run.html)', { resolved: new Map([['reports/run.html', 'reports/run.html']]), onPath: () => {} });
  expect(root.querySelectorAll('button.path-link')).toHaveLength(1);
  expect(root.querySelector('button.path-link strong')?.textContent).toBe('the report');
});

test('inline code inside a local Markdown link stays in its one visible-label button', () => {
  const got: string[] = [];
  const root = renderMarkdown('[`src/app.ts`](reports/run.html)', { resolved: new Map([['reports/run.html', 'reports/run.html']]), onPath: (p) => got.push(p) });
  const buttons = root.querySelectorAll('button.path-link');
  expect(buttons).toHaveLength(1);
  expect(buttons[0]!.getAttribute('data-path-link')).toBe('reports/run.html');
  expect(buttons[0]!.querySelector('code')?.textContent).toBe('src/app.ts');
  (buttons[0] as HTMLButtonElement).click();
  expect(got).toEqual(['reports/run.html']);
});

test('an unresolved out-of-directory absolute Markdown destination stays visible and inert', () => {
  const root = renderMarkdown('[`src/app.ts`](/etc/passwd)', {
    resolved: new Map(), onPath: () => {},
  });
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.querySelector('code')?.textContent).toBe('src/app.ts');
});

test('an unresolved absolute Markdown destination with dot-dot stays inert', () => {
  const root = renderMarkdown('[secret](/home/u/proj/../secret.txt)', {
    resolved: new Map(), onPath: () => {},
  });
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.textContent).toBe('secret');
});

test('an NBSP-prefixed scheme destination stays inert after trimming', () => {
  const root = renderMarkdown('[x](\u00a0javascript:foo/bar)', { onPath: () => {} });
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.textContent).toContain('x');
});

test('an NBSP-prefixed absolute escape stays inert after trimming', () => {
  const root = renderMarkdown('[x](\u00a0/home/u/proj/../secret.txt)', {
    resolved: new Map(), onPath: () => {},
  });
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.textContent).toContain('x');
});

test('a dot-slash absolute escape stays inert and keeps inline code', () => {
  const root = renderMarkdown('[`src/app.ts`](.//home/u/proj/../secret.txt)', {
    resolved: new Map(), onPath: () => {},
  });
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.querySelector('code')?.textContent).toBe('src/app.ts');
});

test('scheme destinations stay inert even when they look like local paths', () => {
  for (const destination of [
    'mailto:report.html', 'javascript:foo/bar', 'data:text/html,x', 'file:/etc/passwd',
  ]) {
    const root = renderMarkdown(`[report](${destination})`, { onPath: () => {} });
    expect(root.querySelector('a, button.path-link'), destination).toBeNull();
    expect(root.textContent, destination).toContain('report');
  }
});

test('a local Markdown destination without onPath remains inert label content', () => {
  const root = renderMarkdown('[the report](reports/run.html)');
  expect(root.querySelector('a, button.path-link')).toBeNull();
  expect(root.textContent).toBe('the report');
});
