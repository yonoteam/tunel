// The lead sentence that opens each disclosure, pinned word for word by
// `pwa/test/model/trace-words.test.ts`. Every screen that draws one of these
// leads reads it from this table. Pure data with no imports, so any model
// module can read it without an import cycle.

/** The lead sentence that opens each disclosure, before a blank line and the
 * raw detail. It is written for the resident reading a copied explanation.
 * Failure rows take theirs from `failureLead` in `trace-rows.ts`, and a landing
 * refusal's lead is its `refusalLine`. */
export const EXPLAIN_LEAD = {
  'unknown-record': 'This record has no wording in this app.',
  'sub-agent-notice': 'A sub-agent sent a notice this app does not show.',
  'sub-agent-error': 'A sub-agent reported an error.',
  'spawn-outcome': 'A sub-agent launch ended with this record.',
  'compaction-failed': 'The compaction ended with this record.',
  'usage-limit': 'This is the usage limit record.',
  'write-access-row': 'This is the write access record.',
  'write-access-card': 'The write access request names its owner and revisions.',
  'write-access-card-result': 'The write access answer came back with this result.',
  'lifecycle-unmapped': 'Tunel gave this reason for the change.',
  'row-reason-unmapped': 'Tunel gave this reason for the resident’s state.',
  undelivered: 'A message was not delivered to the resident.',
  disk: 'A filesystem the residents write to is low on space. Free space there before large writes.',
  'deploy-refused': 'The updater refused the deploy.',
  'deploy-rolled-back': 'The updater rolled the deploy back.',
  'deploy-rollback-failed': 'The updater could not restore the previous version.',
  'deploy-unknown-outcome': 'The updater reported an outcome this app does not know.',
  'revoke-unknown': 'The device could not be removed.',
  'folder-picker': 'The folder could not be listed.',
  explorer: 'The folder could not be opened.',
  'launch-unlisted': 'The launch was refused with this reason.',
  'app-bad-manifest': 'The app’s tunel-app.toml could not be read. Fix it, then open the app again.',
  'app-start-failed': 'The app’s command failed with this error.',
} as const satisfies Readonly<Record<string, string>>;

export type ExplainLead = keyof typeof EXPLAIN_LEAD;
