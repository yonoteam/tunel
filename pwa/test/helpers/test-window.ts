/** The only sanctioned sleep in a PWA test: an interval that is itself what
 *  the test is about — an outage held for a stretch, a token's lifetime waited
 *  out, or a stretch in which nothing may happen ahead of a negative
 *  assertion. `why` is for the reader. A sleep that stands in for something
 *  becoming true is a wait, and belongs in the walkthrough's `until` or
 *  `vi.waitFor`, which return the moment it is true. */
export async function testWindow(ms: number, why: string): Promise<void> {
  void why;
  await new Promise<void>((resolve) => { setTimeout(resolve, ms); });
}
