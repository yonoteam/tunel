// @vitest-environment jsdom
import { afterEach, expect, test } from 'vitest';
import { assertVisibleProse } from './walkthrough/visible-prose.js';
import { recordBubble } from '../src/views/parts.js';
import { chatFailureRow, traceRow, type TraceContext } from '../src/views/session-parts.js';
import { toTraceItems, type TraceItem } from '../src/trace.js';
import type { Handlers } from '../src/views/types.js';
import { DEFAULT_DISPLAY_PREFS } from '../src/store.js';

afterEach(() => { document.body.replaceChildren(); });

function screen(html: string): HTMLElement {
  const root = document.createElement('main');
  root.id = 'screen';
  root.innerHTML = html;
  document.body.appendChild(root);
  return root;
}

test.each(['—', ';', "'"])('rejects visible prose with %s and names its screen and element', (mark) => {
  const root = screen(`<p class="notice">Read${mark} this.</p><button>Next${mark}</button>`);
  expect(() => assertVisibleProse(root, 'sample phone 1')).toThrow(
    `Visible prose on sample phone 1:\nmain#screen > p.notice: "Read${mark} this."\nmain#screen > button: "Next${mark}"`,
  );
});

test('scans nested prose without counting hidden descendants as parent text', () => {
  const root = screen('<p>Read <strong>this<span hidden>;</span></strong> safely.</p>');
  expect(() => assertVisibleProse(root, 'nested')).not.toThrow();
  root.querySelector('strong')!.append('—again');
  expect(() => assertVisibleProse(root, 'nested')).toThrow('main#screen > p > strong: "this—again"');
});

test('honors hidden ancestors and computed display and visibility without relying on geometry', () => {
  const root = screen('<style>.gone { display: none } .quiet { visibility: hidden }</style>'
    + '<div hidden><p>Hidden;</p></div><div class="gone"><b>Gone;</b></div><p class="quiet">Quiet;</p>');
  expect(() => assertVisibleProse(root, 'hidden')).not.toThrow();
  (root.querySelector('.gone') as HTMLElement).style.display = 'block';
  expect(() => assertVisibleProse(root, 'hidden')).toThrow('main#screen > div.gone > b: "Gone;"');
  (root.querySelector('.gone') as HTMLElement).style.display = 'none';
  root.querySelector('.quiet')!.innerHTML = 'Quiet;<b style="visibility:visible">Shown;</b>';
  expect(() => assertVisibleProse(root, 'hidden')).toThrow('main#screen > p.quiet > b: "Shown;"');
});

test('scans a closed disclosure summary and includes its body only when opened', () => {
  const root = screen('<details><summary>Read more</summary>Hidden;<p>Detail;</p></details>');
  expect(() => assertVisibleProse(root, 'disclosure')).not.toThrow();
  root.querySelector('summary')!.append('—');
  expect(() => assertVisibleProse(root, 'disclosure')).toThrow('details > summary: "Read more—"');
  root.querySelector('summary')!.textContent = 'Read more';
  root.querySelector('details')!.open = true;
  expect(() => assertVisibleProse(root, 'disclosure')).toThrow(
    'main#screen > details: "Hidden;"\nmain#screen > details > p: "Detail;"',
  );
});

test('excludes code and file bytes while retaining prose alongside inline code', () => {
  const root = screen('<p>Run <code>echo \'yes\';</code> safely.</p><pre>raw—bytes;</pre>'
    + '<div data-codebox>echo \'yes\';</div><div data-editor-host>file—bytes;</div>'
    + '<div data-file-text><p>Markdown—bytes;</p></div><div data-reader-text><span>reader\'s bytes;</span></div>');
  expect(() => assertVisibleProse(root, 'code')).not.toThrow();
  root.querySelector('p')!.append(' Then; continue.');
  expect(() => assertVisibleProse(root, 'code')).toThrow('main#screen > p: "Run  safely. Then; continue."');
});

test('checks painted placeholders, not keys, labels in attributes or typed values', () => {
  const root = screen('<p data-key="key;" title="title—">Ready.</p>'
    + '<input placeholder="Type; here"><textarea placeholder="Write—here"></textarea>'
    + '<input type="hidden" placeholder="Hidden;">');
  const input = root.querySelector('input')!;
  const textarea = root.querySelector('textarea')!;
  input.value = "operator's; text";
  textarea.value = 'file—bytes;';
  expect(() => assertVisibleProse(root, 'fields')).not.toThrow();
  input.value = '';
  textarea.value = '';
  expect(() => assertVisibleProse(root, 'fields')).toThrow(
    'main#screen > input: "Type; here"\nmain#screen > textarea: "Write—here"',
  );
});

// The rules are about the app's own wording. What people and models wrote,
// names, paths and the harness's own text are theirs and are not checked.
// Mutation: drop the skip from `assertVisibleProse`. The operator's bubble
// is reported.
test('skips a message bubble and still fails app wording beside it in the same row', () => {
  const root = screen('<div class="tline is-user" data-role="user"><div class="tlabel">You · 10:00</div>'
    + '<div class="tbubble">I\'m here; please continue.</div></div>');
  expect(() => assertVisibleProse(root, 'chat')).not.toThrow();
  root.querySelector('.tlabel')!.textContent = 'You; 10:00';
  expect(() => assertVisibleProse(root, 'chat')).toThrow(
    'Visible prose on chat:\nmain#screen > div.tline.is-user > div.tlabel: "You; 10:00"',
  );
});

test('a bubble outside a message row is still app wording', () => {
  const root = screen('<div class="tline is-note"><div class="tbubble">Read; this.</div></div>');
  expect(() => assertVisibleProse(root, 'note')).toThrow('main#screen > div.tline.is-note > div.tbubble: "Read; this."');
});

test.each([
  ['a resident message', '<div class="tline is-model" data-role="assistant"><div class="tbubble is-md"><p>It\'s done; next.</p></div></div>'],
  ['a coordinator message', '<div class="tline is-coordinator" data-role="coordinator"><div class="tbubble">Go—now; it\'s yours.</div></div>'],
  ['a sub-agent prompt', '<div class="tbubble" data-native-activity-prompt>Find it; don\'t stop.</div>'],
  ['a sub-agent result', '<div class="tbubble" data-native-activity-result>Found—it\'s here; done.</div>'],
  ['a resident name', '<button class="resident-name">bob\'s; repo</button>'],
  ['a sub-agent nickname', '<span class="spawned-nickname">it\'s—me</span>'],
  ['a file or folder name', '<div class="dirrow"><div class="main"><div class="name">notes; v2—final\'s.md</div></div></div>'],
  ['a crumb', '<button class="crumb">bob\'s</button>'],
  ['a path', '<span class="pathtext">a/b; c—d\'s</span>'],
  ['quoted harness text', '<p>Ran: <span data-quoted>echo a; echo b—c\'s</span></p>'],
])('skips %s, and the app words around it are still read', (_what, html) => {
  const root = screen(`${html}<p>Ready.</p>`);
  expect(() => assertVisibleProse(root, 'skips')).not.toThrow();
  root.lastElementChild!.textContent = 'Ready; go.';
  expect(() => assertVisibleProse(root, 'skips')).toThrow('main#screen > p: "Ready; go."');
});

test('keeps scanning app words in a text node beside a name', () => {
  const root = screen('<button>Remove <span class="resident-name">bob\'s</span> now.</button>');
  expect(() => assertVisibleProse(root, 'mixed')).not.toThrow();
  root.querySelector('button')!.lastChild!.textContent = ' now; really.';
  expect(() => assertVisibleProse(root, 'mixed')).toThrow('main#screen > button: "Remove  now; really."');
});

/** Every disclosure under `node`, opened, so its detail is read too. */
function opened(node: HTMLElement): HTMLElement {
  for (const d of [node, ...Array.from(node.querySelectorAll('details'))]) {
    if (d instanceof HTMLDetailsElement) d.open = true;
  }
  return node;
}

// Mutation: drop `data-quoted` from the detail node in `unfold`. The
// harness detail is reported.
test('an opened record with harness text behind it passes, and a semicolon in its lead fails', () => {
  const root = screen('');
  root.appendChild(opened(recordBubble({ key: 'q1', title: 'Tool', lead: 'Read this.', detail: 'echo a; it\'s—b', quoted: true })));
  expect(() => assertVisibleProse(root, 'record')).not.toThrow();
  root.replaceChildren(opened(recordBubble({ key: 'q2', title: 'Tool', lead: 'Read; this.', detail: 'echo a; b', quoted: true })));
  expect(() => assertVisibleProse(root, 'record')).toThrow(
    'Visible prose on record:\nmain#screen > details.unfold.record-bubble > div.unfold-text: "Read; this."',
  );
});

test('a detail in the app\'s own words stays scanned', () => {
  const root = screen('');
  root.appendChild(opened(recordBubble({ key: 'q3', title: 'Facts', detail: 'Before; after' })));
  expect(() => assertVisibleProse(root, 'facts')).toThrow('main#screen > details.unfold.record-bubble > div.unfold-text: "Before; after"');
});

// Mutation: stop marking the preview in `recordBubble`. The harness preview
// is reported.
test('a quoted harness preview passes, an app title with a dash fails and an app preview is read', () => {
  const root = screen('');
  root.appendChild(recordBubble({ key: 'q4', title: 'Bash', preview: 'echo a; it\'s—b', previewQuoted: true }));
  expect(() => assertVisibleProse(root, 'preview')).not.toThrow();
  root.replaceChildren(recordBubble({ key: 'q5', title: 'Started—now', preview: 'echo a; b', previewQuoted: true }));
  expect(() => assertVisibleProse(root, 'preview')).toThrow(
    'Visible prose on preview:\nmain#screen > div.record-bubble > div.record-row > span.record-title: "Started—now"',
  );
  root.replaceChildren(recordBubble({ key: 'q6', title: 'Started', preview: 'Now; later' }));
  expect(() => assertVisibleProse(root, 'preview')).toThrow('span.record-preview: "Now; later"');
});

const CTX: TraceContext = {
  modelId: 'm1', h: {} as Handlers, stateWord: 'running', settled: new Map(), offeredRule: new Set(),
  chosen: new Map(), display: DEFAULT_DISPLAY_PREFS,
};
const HARNESS = 'echo a; it\'s—b';
const RECORD = { type: 'x', note: HARNESS };

// The harness's and the records' own text, as each row draws it, opened.
// Mutation: drop the quoted flag from one row in `traceRow`. That row fails.
test.each<[string, TraceItem]>([
  ['a tool call', { kind: 'tool', name: 'Bash', summary: `Bash: ${HARNESS}`, detail: HARNESS }],
  ['a result', { kind: 'result', text: HARNESS }],
  ['an unknown record', { kind: 'raw', text: JSON.stringify({ type: 'x;y', subtype: HARNESS }) }],
  ['a sub-agent notice', { kind: 'raw', text: '{}', label: 'Sub-agent', lead: 'Read this.', detail: HARNESS }],
  ['a delegation', { kind: 'nativeDelegation', itemId: 'i1', childIds: [], raw: RECORD }],
  ['a sub-agent activity', { kind: 'nativeActivity', itemId: 'i1', activity: 'a', raw: RECORD, prompt: HARNESS, result: HARNESS }],
  ['an unverified source', { kind: 'nativeSourceUnverified', eventId: 'e1', diagnostic: 'Not verified.', raw: RECORD }],
  ['a spawn outcome', { kind: 'spawnOutcome', result: 'failed', eventId: 'e1', operationId: 'o1', reason: HARNESS, raw: RECORD }],
  ['a compaction', { kind: 'compaction', trigger: 'auto', preTokens: 10, postTokens: 5, summary: HARNESS }],
  ['a compaction with only its summary', { kind: 'compaction', summary: HARNESS }],
  ['a failed compaction', { kind: 'compaction', failed: true, record: RECORD }],
  ['a usage limit', { kind: 'usageLimit', resetsAt: 0, record: RECORD }],
  ['a lifecycle reason with no sentence', { kind: 'lifecycle', mark: 'stopped', tone: 'ended', label: 'Stopped', unmapped: HARNESS }],
  ['a write access record', { kind: 'grantPhase', operationId: 'o1', phase: 'failed', reason: HARNESS, raw: RECORD }],
  ['a parent reply to a sub-agent', { kind: 'nativePeerTurn', itemUuid: 'u1', answered: HARNESS, items: [], source: RECORD }],
])('%s: the harness text is not checked', (_what, item) => {
  const root = screen('');
  root.appendChild(opened(traceRow(item, 0, CTX)));
  expect(() => assertVisibleProse(root, 'trace')).not.toThrow();
});

// A note the harness wrote is its text; a note the app made is the app's.
// Mutation: drop `quoted` from the Codex warning note in `trace.ts`. The
// warning is reported.
test.each<[string, Record<string, unknown>]>([
  ['a warning', { method: 'warning', params: { threadId: 't', message: HARNESS } }],
  ['a config warning', { method: 'configWarning', params: { summary: HARNESS } }],
  ['a deprecation notice', { method: 'deprecationNotice', params: { summary: HARNESS } }],
  ['a reasoning note', { item: { type: 'reasoning', id: 'r1', summary: [HARNESS], content: [] } }],
  ['a plan', { item: { type: 'plan', id: 'p1', text: HARNESS } }],
])('%s from Codex is the harness text and is not checked', (_what, rec) => {
  const items = toTraceItems(rec, 'codex');
  expect(items.map((item) => item.kind)).toEqual(['note']);
  const root = screen('');
  root.appendChild(traceRow(items[0]!, 0, CTX));
  expect(() => assertVisibleProse(root, 'note')).not.toThrow();
});

test('a note the app made stays scanned', () => {
  const root = screen('');
  root.appendChild(traceRow({ kind: 'note', text: 'Read; this.' }, 0, CTX));
  expect(() => assertVisibleProse(root, 'note')).toThrow('span.record-preview: "Read; this."');
  const [made] = toTraceItems({ type: 'native_adapter_refused' });
  expect(made).toMatchObject({ kind: 'note' });
  expect(made).not.toHaveProperty('quoted');
});

// The diagnostic is the control plane's sentence, not the harness's.
test('an unverified source\'s diagnostic stays scanned', () => {
  const root = screen('');
  root.appendChild(traceRow({ kind: 'nativeSourceUnverified', eventId: 'e1', diagnostic: 'Not; verified.' }, 0, CTX));
  expect(() => assertVisibleProse(root, 'unverified')).toThrow('span.record-preview: "Not; verified."');
});

test('an undelivered message\'s reason with no sentence is quoted', () => {
  const root = screen('');
  root.appendChild(opened(chatFailureRow({ nonce: 'n1', text: 'Hi.', reason: HARNESS })));
  expect(() => assertVisibleProse(root, 'undelivered')).not.toThrow();
});
