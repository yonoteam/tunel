/** What the app draws but did not write: messages from the operator, a
 *  resident or the coordinator, a sub-agent's prompt and result, resident,
 *  sub-agent, file and folder names, crumbs, paths, and the harness's or a
 *  record's own text, which a view marks `data-quoted`. The punctuation rules
 *  are about the app's wording only. A text node that mixes app words with a
 *  name is still the app's and stays checked. */
const NOT_APP_WORDING = [
  '.tline[data-role] > .tbubble',
  '[data-native-activity-prompt]',
  '[data-native-activity-result]',
  '.resident-name',
  '.spawned-nickname',
  '.dirrow .name',
  '.crumb',
  '.pathtext',
  '[data-quoted]',
].join(', ');

/** Check rendered prose, using DOM visibility rather than jsdom's empty layout boxes. */
export function assertVisibleProse(root: HTMLElement, screen: string): void {
  const findings: string[] = [];
  const name = (element: Element): string => {
    const parts: string[] = [];
    for (let at: Element | null = element; at; at = at.parentElement) {
      parts.unshift(at.localName + (at.id ? `#${at.id}` : '')
        + Array.from(at.classList, (c) => `.${c}`).join(''));
      if (at === root) break;
    }
    return parts.join(' > ');
  };
  const check = (element: Element, text: string): void => {
    if (/[—;']/.test(text)) findings.push(`${name(element)}: ${JSON.stringify(text.trim())}`);
  };
  const visit = (element: HTMLElement): void => {
    const style = getComputedStyle(element);
    if (element.hidden || style.display === 'none'
      || element.matches('script, style, template, code, pre, [data-codebox], [data-editor-host], [data-file-text], [data-reader-text]')
      || element.matches(NOT_APP_WORDING)) return;
    const visible = style.visibility !== 'hidden' && style.visibility !== 'collapse';
    if (element instanceof HTMLDetailsElement && !element.open) {
      const summary = Array.from(element.children).find((child) => child.localName === 'summary');
      if (summary) visit(summary as HTMLElement);
      return;
    }
    if (element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) {
      // Values belong to the operator. Only an empty field paints its placeholder.
      if (visible && element.type !== 'hidden' && !element.value) check(element, element.placeholder);
      return;
    }
    if (visible) {
      const text = Array.from(element.childNodes)
        .filter((node) => node.nodeType === Node.TEXT_NODE)
        .map((node) => node.textContent ?? '').join('');
      check(element, text);
    }
    for (const child of Array.from(element.children)) visit(child as HTMLElement);
  };
  visit(root);
  if (findings.length) throw new Error(`Visible prose on ${screen}:\n${findings.join('\n')}`);
}
