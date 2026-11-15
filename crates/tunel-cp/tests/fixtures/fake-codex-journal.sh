#!/usr/bin/env bash
# Stand-in for `codex app-server` that writes down what it was asked, for the
# shim's tests of what a resident on Ollama is started with. Into its working
# directory, which each test makes fresh:
#
#   codex-argv            its arguments, one per line
#   codex-requests.jsonl  every line the shim wrote to it
#
# It answers `initialize`, `model/list` (with a model only this fixture names,
# so a test can tell whether that list reached the control plane) and
# `thread/start`, then closes its stdout: nothing here models a turn.
set -euo pipefail

if [ "${1:-}" != "app-server" ]; then
  echo "fake-codex-journal: spawned as something other than an app-server: $*" >&2
  exit 64
fi
printf '%s\n' "$@" > codex-argv
: > codex-requests.jsonl

id_of() { printf '%s' "$1" | sed -n 's/^{"id":\([0-9][0-9]*\).*/\1/p'; }

while IFS= read -r line; do
  printf '%s\n' "$line" >> codex-requests.jsonl
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"fake-codex/0"}}\n' "$(id_of "$line")"
      ;;
    *'"method":"model/list"'*)
      printf '{"id":%s,"result":{"data":[{"id":"gpt-fake-from-model-list"}]}}\n' "$(id_of "$line")"
      ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"t-journal","sessionId":"t-journal"}}}\n' "$(id_of "$line")"
      exit 0
      ;;
  esac
done
