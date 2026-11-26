import type { ChatStatus, ListView, ModelRow, ResumeStatus, StopStatus } from '../src/views/types';

// Each assignment below must be rejected by the compiler. If a field becomes
// mutable again, its directive is reported as unused and `tsc` fails.

declare const row: ModelRow;
// @ts-expect-error ModelRow fields are read-only.
row.state = 'running';

declare const stop: StopStatus;
// @ts-expect-error StopStatus fields are read-only.
stop.state = 'pending';

declare const resume: ResumeStatus;
// @ts-expect-error ResumeStatus fields are read-only.
resume.result = 'resumed';

declare const chat: ChatStatus;
// @ts-expect-error ChatStatus fields are read-only.
chat.text = 'x';

declare const view: ListView;
// @ts-expect-error ListView fields are read-only.
view.editing = true;
// @ts-expect-error ListView.notify is a read-only set.
view.notify.add('x');
// @ts-expect-error The forget outcome's fields are read-only.
if (view.forget) view.forget.state = 'pending';
// @ts-expect-error The refusal entries' fields are read-only.
if (view.refusals && view.refusals[0]) view.refusals[0].at = 0;
