/** Use only when elapsed time is the condition under test: an outage,
 *  token lifetime, or interval preceding a negative assertion. Explain the
 *  condition in `why`. For state changes, use the walkthrough's `until` or
 *  `vi.waitFor` so the wait ends as soon as the condition holds. */
export async function testWindow(ms: number, why: string): Promise<void> {
  void why;
  await new Promise<void>((resolve) => { setTimeout(resolve, ms); });
}
