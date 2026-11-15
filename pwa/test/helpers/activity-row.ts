import type { ActivityRow, NativeCapabilities } from '../../src/model/types.js';

export const noNativeCapabilities: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};

export const allNativeCapabilities: NativeCapabilities = {
  direct_input: true, cooperative_cancel: true, context_usage: true,
  model_selection: true, compaction: true, file_root: true,
};

export function activityRow(id: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, name: id, state: 'running', last_activity: 1, harness: 'claude-code',
    workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
    native_capabilities: noNativeCapabilities,
    ...fields,
  };
}
