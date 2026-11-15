#!/usr/bin/env python3
"""Hermetic app-server wire fixture; no real harness, network or model turn.

The shapes are Codex 0.162.1's, as captured on
17 October 2026: a child is announced by
a subAgentActivity item on the thread that spawned it, and its own events
arrive on this connection tagged with its threadId."""
import json
import signal
import sys

signal.alarm(5)

def send(value):
    print(json.dumps(value), flush=True)

def activity(thread, kind, child, path):
    send({"method": "item/completed", "params": {"threadId": thread, "turnId": thread + "-turn",
        "item": {"type": "subAgentActivity", "id": "call-" + child + "-" + kind, "kind": kind,
                 "agentThreadId": child, "agentPath": path}}})

def message(thread, text):
    params = {"item": {"id": (thread or "none") + "-item", "type": "agentMessage", "text": text}}
    if thread:
        params["threadId"] = thread
    send({"method": "item/completed", "params": params})

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    if "id" not in request:
        continue
    result = {}
    if method == "initialize":
        assert params["capabilities"]["experimentalApi"] is True
        result = {"userAgent": "tunel/0.162.1 (fixture; x86_64)"}
    elif method == "model/list":
        result = {"data": []}
    elif method in ("thread/start", "thread/resume"):
        send({"id": request["id"], "result": {"thread": {"id": "owner", "turns": []}}})
        activity("owner", "started", "child", "/root/count_to_ten")
        send({"method": "thread/status/changed", "params": {"threadId": "child", "status": {"type": "active"}}})
        message("child", "child only")
        activity("child", "started", "grandchild", "/root/count_to_ten/inner")
        message("grandchild", "grandchild only")
        # “the sub-agent messages still flood the main conversation. They shouldn't.”
        # This raw response uses the OWNER thread, unlike ordinary child events.
        send({"method": "rawResponseItem/completed", "params": {"threadId": "owner", "turnId": "owner-turn",
            "item": {"type": "agent_message", "id": "amsg-count", "author": "/root/count_to_ten", "recipient": "/root",
                "content": [{"type": "input_text", "text": "child only: 1\n2\n3\n4\n5\n6\n7\n8\n9\n10"}]}}})
        message("sibling", "sibling only")
        message(None, "unverified only")
        activity("owner", "completed", "child", "/root/count_to_ten")
        sys.exit(0)
    send({"id": request["id"], "result": result})
