#!/usr/bin/env node
// Test-only MCP client used from deterministic fake harness turns. Requests
// pass through the real tunel-resident stdio bridge and the authenticated
// resident relay; no CP state or registry file is seeded here.
import { execFileSync } from 'node:child_process';

const [tool, encodedArguments = '{}', mode] = process.argv.slice(2);
const residentBin = process.env.TUNEL_TEST_RESIDENT_BIN;
if (!residentBin) throw new Error('TUNEL_TEST_RESIDENT_BIN is not configured');
if (!process.env.TUNEL_MCP_RELAY_SOCKET) {
  throw new Error('TUNEL_MCP_RELAY_SOCKET is not available to the synthetic fake harness');
}
const args = JSON.parse(encodedArguments);
// Both real harnesses put `_meta` on what they send, and the bridge once
// refused every such call while this client, sending none, kept passing. The
// shapes are the ones captured on
// 19 October 2026: Codex's `tools/list`
// params, and Claude's `tools/call` `_meta` (Codex's carries different keys in
// the same place).
const input = [
  JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18' } }),
  JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  JSON.stringify({ jsonrpc: '2.0', id: 'mr-tools', method: 'tools/list', params: { _meta: { progressToken: 0 } } }),
  JSON.stringify({
    jsonrpc: '2.0',
    id: 'mr-call',
    method: 'tools/call',
    params: {
      name: tool,
      arguments: args,
      _meta: { 'claudecode/toolUseId': 'toolu_synthetic', progressToken: 1 },
    },
  }),
].join('\n') + '\n';
const stdout = execFileSync(residentBin, ['--mcp-bridge'], {
  encoding: 'utf8',
  env: process.env,
  input,
  timeout: 40000,
  maxBuffer: 1024 * 1024,
});
const replies = stdout.split('\n').filter(Boolean).map((line) => JSON.parse(line));
const tools = replies.find((reply) => reply.id === 'mr-tools')?.result?.tools ?? [];
const result = replies.find((reply) => reply.id === 'mr-call');
if (mode === '--require-accepted-message') {
  const text = result?.result?.content?.[0]?.text;
  const parsed = typeof text === 'string' ? JSON.parse(text) : null;
  if (parsed?.status !== 'coordinator_message' || parsed?.outcome !== 'harness-accepted') {
    throw new Error(`coordinator reply was not accepted: ${text ?? 'no response'}`);
  }
}
process.stdout.write(JSON.stringify({
  tools: tools.map((item) => item.name),
  response: result ?? null,
}));
