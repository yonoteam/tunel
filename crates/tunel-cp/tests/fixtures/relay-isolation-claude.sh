#!/usr/bin/env bash
set -euo pipefail

# A Claude resident gets its MCP relay only when the binary answers
# `--version` the way Claude Code does. This version enables no other
# version-gated behaviour.
if [ "${1:-}" = "--version" ]; then
    printf '%s\n' '0.0.0-relay-fixture (Claude Code)'
    exit 0
fi

printf '%s\n' '{"type":"system","subtype":"init","session_id":"relay-probe-session"}'
python3 - "$TUNEL_MCP_RELAY_SOCKET" "$PWD/relay-peer.pid" "$PWD/relay-peer-model" "$PWD/adapter.path" <<'PY'
import json, os, socket, sys

own, pid_file, model_file, adapter_file = sys.argv[1:]
with open(pid_file, encoding="utf-8") as f:
    peer_pid = f.read().strip()
with open(model_file, encoding="utf-8") as f:
    peer_model_id = f.read().strip()
with open(adapter_file, encoding="utf-8") as f:
    adapter_path = f.read().strip()

def can_connect(path):
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(1)
    try:
        sock.connect(path)
        return True
    except OSError:
        return False
    finally:
        sock.close()

peer_relay = f"/proc/{peer_pid}/root/tmp/tunel-mcp-relay.sock"
peer_relay_visible = os.path.exists(peer_relay)
def rejected_forged_adapter_hello(path, claimed_model_id):
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(2)
    try:
        sock.connect(path)
        hello = json.dumps({"op": "hello", "model_id": claimed_model_id}) + "\n"
        sock.sendall(hello.encode())
        # Keep the write side open: a server that accepts this claimed identity
        # would wait for another frame, while the peer-authentication refusal
        # closes immediately before the claimed Hello can register it.
        return sock.recv(1) == b""
    except (ConnectionError, OSError, socket.timeout):
        return False
    finally:
        sock.close()

result = {
    "type": "assistant",
    "relay_probe": {
        "own_socket_exists": os.path.exists(own),
        "own_socket_mode": oct(os.stat(own).st_mode & 0o777) if os.path.exists(own) else None,
        "other_resident_socket_visible": peer_relay_visible,
        "other_resident_opened_socket": can_connect(peer_relay) if peer_relay_visible else False,
        "forged_adapter_hello_rejected": rejected_forged_adapter_hello(
            adapter_path, peer_model_id
        ),
    },
}
print(json.dumps(result), flush=True)
with open("relay-probe.json", "w", encoding="utf-8") as f:
    json.dump(result["relay_probe"], f)
PY
sleep 30
