// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { LOADING } from '../../src/views/parts.js';
import {
  renderPreview, type PreviewView, type PreviewHandlers,
} from '../../src/views/preview.js';

const h: PreviewHandlers & Record<string, ReturnType<typeof vi.fn>> = {
  onFileBack: vi.fn(),
  onPdfFailed: vi.fn(),
};

function handlers(): PreviewHandlers {
  return h;
}

beforeEach(() => {
  for (const f of Object.values(h)) f.mockClear();
  document.body.replaceChildren();
});

// The listing supplies the PDF's size and the server supplies its token.
const previewView = (over: Partial<PreviewView> = {}): PreviewView => ({
  modelId: 'dotfiles-db55', from: { kind: 'listing', folder: 'drafts/design/state-of-play' },
  path: 'drafts/design/state-of-play/state-of-play.pdf',
  total: 58 * 1024,
  kind: 'pdf',
  token: 'abc',
  ...over,
});

// Reuse the shell in the supplied root so redraws cannot reload the viewer.
function mount(v: PreviewView, hs: PreviewHandlers = h): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderPreview(root, v, hs);
  return root;
}

describe('the preview screen', () => {
  // Mutation: always draw Files, regardless of the origin.
  it('the PDF viewer’s Back says where it goes', () => {
    const root = mount(previewView());
    for (const [from, label] of [
      [{ kind: 'chat' }, 'Chat'], [{ kind: 'listing', folder: 'docs' }, 'Files'],
      [{ kind: 'file', path: 'notes/a.md' }, 'File'],
    ] as const) {
      renderPreview(root, previewView({ from }), h);
      const back = root.querySelector('[data-preview-back]') as HTMLElement;
      expect(back.textContent).toBe(label);
      back.click();
    }
    expect(h.onFileBack).toHaveBeenCalledTimes(3);
  });

  // Mutation: treat checking as an unanswered read.
  it('a PDF being read shows Loading… with no size', () => {
    const root = mount({ modelId: 'm1', path: 'paper.pdf', from: { kind: 'chat' }, checking: true });
    expect(root.querySelector('[data-preview-state="opening"]')?.textContent).toBe(LOADING);
    expect(root.querySelector('[data-preview-size]')).toBeNull();
  });

  it('draws no switch, no source control and no sentence over a PDF', () => {
    const root = mount(previewView({ kind: 'pdf' }));
    expect(root.querySelector('[data-scripts-switch]')).toBe(null);
    expect(root.querySelector('[data-preview-scripts]')).toBe(null);
    expect(root.querySelector('[data-preview-source]')).toBe(null);
    expect(root.querySelector('[data-preview-note]')).toBe(null);
    expect(root.querySelector('input')).toBe(null);
  });

  // A PDF framed as itself showed only its first page on the phone. pdf.js
  // draws every page, in a frame that may run scripts and nothing else.
  it('draws a PDF in the sandboxed viewer, in the body', () => {
    const root = mount(previewView({ kind: 'pdf', token: 'abc' }));
    const frames = root.querySelectorAll('iframe');
    expect(frames).toHaveLength(1);
    const f = frames[0]!;
    expect(f.hasAttribute('data-pdf-frame')).toBe(true);
    expect(f.getAttribute('sandbox')).toBe('allow-scripts');
    expect(f.getAttribute('src')).toBe('/pdf-viewer.html');
    expect(f.closest('.preview-body')).not.toBe(null);
    // The capability is fetched by the app, never handed to the frame as a URL.
    expect(root.innerHTML).not.toContain('/preview/abc');
    expect(root.querySelector('a')).toBe(null);
  });

  it('says nothing came back when the viewer cannot show the document', () => {
    const root = mount(previewView({ kind: 'pdf', token: 'abc' }));
    const f = root.querySelector('[data-pdf-frame]') as HTMLIFrameElement;
    window.dispatchEvent(new MessageEvent('message', { data: { t: 'fatal' }, source: f.contentWindow }));
    expect(h.onPdfFailed).toHaveBeenCalledWith('abc');
  });

  // The parser accepts only PDFs here. Reject unexpected kinds in the
  // view too, rather than offer or frame model-written pages on this origin.
  it('neither frames nor offers anything that is not a PDF', () => {
    for (const kind of ['html', 'txt', '']) {
      const root = mount(previewView({ kind, token: 'abc' }));
      expect(root.querySelector('iframe'), kind).toBe(null);
      expect(root.querySelector('a'), kind).toBe(null);
    }
  });

  // Never frame `/preview/undefined` while no token exists. Test both
  // an absent kind and an accepted PDF kind: the former fails the kind
  // guard first and stays green with the token guard deleted.
  it('frames nothing while the ask is still open', () => {
    expect(mount(previewView({ kind: undefined, token: undefined })).querySelector('iframe')).toBe(null);
    expect(mount(previewView({ kind: 'pdf', token: undefined })).querySelector('iframe')).toBe(null);
  });

  it('goes back to the files it was opened from', () => {
    const root = mount(previewView());
    (root.querySelector('[data-preview-back]') as HTMLElement).click();
    expect(h.onFileBack).toHaveBeenCalledTimes(1);
  });

  it('says which file this is, and not how big', () => {
    const root = mount(previewView({ path: 'docs/report.pdf', kind: 'pdf', total: 1_887_437 }));
    expect(root.querySelector('[data-preview-title]')?.textContent).toBe('report.pdf');
    expect(root.querySelector('[data-preview-pathtext]')?.textContent).toBe('docs/report.pdf');
    expect(root.querySelector('[data-preview-path]')?.textContent).not.toMatch(/\bKB|MB|B\b/);
  });

  it('says what was refused rather than showing an empty frame', () => {
    const root = mount(previewView({ refused: 'too_large', total: 40 * 1024 * 1024 }));
    expect(root.querySelector('iframe')).toBe(null);
    expect(root.querySelector('[data-preview-state]')?.getAttribute('data-preview-state')).toBe('refused');
  });

  // Preview failures have no detailed refusal response: a failed socket
  // handoff, unavailable worker, unservable path or descriptor transfer
  // can all produce no preview. Report the unanswered request without
  // guessing its cause. The server log carries diagnostic detail.
  it('says so when nothing came back at all', () => {
    const root = mount(previewView({ token: undefined, unanswered: true }));
    expect(root.querySelector('iframe')).toBe(null);
    const said = root.querySelector('[data-preview-status]');
    expect(said?.textContent).toBe('Couldn’t open. Try again.');
  });

  // Show waiting explicitly so an unanswered request can be distinguished
  // from a preview that is still opening.
  it('says it is waiting before the answer arrives', () => {
    const root = mount(previewView({ token: undefined, kind: undefined }));
    expect(root.querySelector('iframe')).toBe(null);
    expect(root.querySelector('[data-preview-status]')?.textContent).toBe(LOADING);
  });

  // A redraw must not reload the viewer: the reading position and zoom
  // live in the frame.
  it('keeps the same frame across a re-render', () => {
    const root = mount(previewView());
    const first = root.querySelector('[data-pdf-frame]');
    renderPreview(root, previewView(), h); // Simulate an unrelated redraw with the same preview.
    expect(root.querySelector('[data-pdf-frame]')).toBe(first);
    expect(root.querySelectorAll('iframe')).toHaveLength(1);
  });

  it('frames the new document when a different preview is opened', () => {
    const root = mount(previewView());
    const first = root.querySelector('[data-pdf-frame]');
    renderPreview(root, previewView({ path: 'docs/other.pdf', token: 'zzz' }), h);
    expect(root.querySelectorAll('iframe')).toHaveLength(1);
    expect(root.querySelector('[data-pdf-frame]')).not.toBe(first);
    expect(root.querySelector('[data-preview-title]')?.textContent).toBe('other.pdf');
  });

  // A new token for the same file is a new ask, so a new frame fetches it.
  it('frames a newer token for the same file afresh', () => {
    const root = mount(previewView());
    const first = root.querySelector('[data-pdf-frame]');
    renderPreview(root, previewView({ token: 'def' }), h);
    expect(root.querySelectorAll('iframe')).toHaveLength(1);
    expect(root.querySelector('[data-pdf-frame]')).not.toBe(first);
  });

  // Check target selectors here, not geometry. Without measured mode,
  // `assertTargets` skips jsdom's zero-height controls, and ignoring
  // its returned failures would never fail a test. The device story
  // and `check:targets` measure the actual 44px targets.
  it('gives every control something the target gates can select', () => {
    const root = mount(previewView());
    expect(root.querySelector('[data-preview-back]')!.tagName).toBe('BUTTON');
  });
});

// Preserve the size at the end of the path line by eliding the path
// in the middle and using a separate, nonshrinking size element.
// Overflow checks alone cannot detect ellipsis hiding the size.
// The target harness can detect a size box past the right edge,
// while these assertions check the shortened path text itself.
describe('the path line', () => {
  const long = 'drafts/design/state-of-play/history/2026/august/state-of-play.pdf';

  it('draws the path as the explorer does, after its ~/, and no size', () => {
    const root = mount(previewView({ path: 'docs/report.pdf', total: 58 * 1024 }));
    expect(root.querySelector('.pathglyph')?.textContent).toBe('~/');
    expect(root.querySelector('[data-preview-size]')).toBeNull();
    expect(root.querySelector('.pathsize')).toBeNull();
  });

  it('elides the middle of a long path, not its end', () => {
    const root = mount(previewView({ path: long, total: 58 * 1024 }));
    const shown = root.querySelector('[data-preview-pathtext]')!.textContent!;
    expect(shown.endsWith('state-of-play.pdf')).toBe(true);
    // Preserve the initial directory to orient the operator.
    expect(shown.startsWith('drafts')).toBe(true);
    expect(shown).toContain('…');
    expect(shown.length).toBeLessThan(long.length);
  });

  it('leaves a path that fits exactly as it is', () => {
    const root = mount(previewView({ path: 'docs/report.pdf', total: 1_887_437 }));
    expect(root.querySelector('[data-preview-pathtext]')?.textContent).toBe('docs/report.pdf');
  });
});

// Assert state through its attribute so behavioral checks do not
// depend on parsing the status wording.
describe('the state the screen is in', () => {
  it('names itself, rather than leaving the sentence to be parsed', () => {
    const at = (v: Partial<PreviewView>) =>
      mount(previewView(v)).querySelector('[data-preview-status]')?.getAttribute('data-preview-state');
    expect(at({ token: undefined, kind: undefined })).toBe('opening');
    expect(at({ token: undefined, unanswered: true })).toBe('unanswered');
    expect(at({ token: undefined, refused: 'too_large', total: 40 * 1024 * 1024 })).toBe('refused');
  });
});

// Replacing a live region can repeat its announcement on unrelated
// redraws. Check node identity because matching text in a replacement
// would not detect repeated screen-reader announcements.
describe('the live regions', () => {
  it('keeps the status line across a re-render rather than rebuilding it', () => {
    const waiting = previewView({ token: undefined, kind: undefined });
    const root = mount(waiting);
    const first = root.querySelector('[data-preview-status]');
    expect(first).not.toBe(null);
    renderPreview(root, waiting, h); // Simulate an unrelated redraw.
    expect(root.querySelector('[data-preview-status]')).toBe(first);
  });

  // Remove the frame when status becomes unanswered so no stale document
  // stays beneath the sentence.
  it('takes the frame away when there is no document', () => {
    const root = mount(previewView());
    expect(root.querySelector('[data-pdf-frame]')).not.toBe(null);
    renderPreview(root, previewView({ unanswered: true }), h);
    expect(root.querySelector('iframe')).toBe(null);
    expect(root.querySelector('[data-preview-status]')?.getAttribute('data-preview-state'))
      .toBe('unanswered');
  });
});

// Assert the complete bar control list. Checking only Back would
// miss an unintended extra control.
describe('the bar', () => {
  const controls = (v: Partial<PreviewView>) =>
    Array.from(mount(previewView(v)).querySelectorAll('.filesnav button, .filesnav input, .filesnav a'))
      .map((b) => (b.getAttribute('data-preview-back') !== null ? 'back'
        : `an unnamed control: ${b.outerHTML}`));

  it('carries the way back alone on a PDF', () => {
    expect(controls({ kind: 'pdf' })).toEqual(['back']);
  });

  it('carries the way back alone while the answer is still out', () => {
    expect(controls({ kind: undefined, token: undefined })).toEqual(['back']);
  });
});

// Mutation: restore either size-dependent preview refusal sentence.
it.each([40 * 1024 * 1024, undefined])('a PDF too large says so with size %s', (total) => {
  const root = mount(previewView({ refused: 'too_large', total }));
  expect(root.querySelector('[data-preview-status]')?.textContent).toBe('This file is too large to show.');
  expect(root.querySelector('iframe')).toBeNull();
});
