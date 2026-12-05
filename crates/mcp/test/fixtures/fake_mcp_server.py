#!/usr/bin/env python3
"""A minimal stdio MCP server: proves the client works against a real process.

Speaks newline-delimited JSON-RPC on stdin/stdout, answers `initialize`,
`tools/list` (in two pages, to exercise pagination), and `tools/call`.
"""
import json
import sys

TOOLS = [
    {
        "name": "echo",
        "description": "Echo the message back.",
        "inputSchema": {
            "type": "object",
            "properties": {"message": {"type": "string"}},
            "required": ["message"],
        },
    },
    {
        "name": "conf.settings.read",
        "description": "A name with a dot, to exercise sanitization.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "fail",
        "description": "Always returns a tool execution error.",
        "inputSchema": {"type": "object", "properties": {}},
    },
]


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except json.JSONDecodeError:
        continue

    method = msg.get("method")
    msg_id = msg.get("id")

    # A notification: no id, no response.
    if msg_id is None:
        continue

    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-server", "version": "0.0.1"},
        }})
    elif method == "tools/list":
        params = msg.get("params") or {}
        if params.get("cursor") == "page2":
            send({"jsonrpc": "2.0", "id": msg_id,
                  "result": {"tools": TOOLS[1:]}})
        else:
            send({"jsonrpc": "2.0", "id": msg_id,
                  "result": {"tools": TOOLS[:1], "nextCursor": "page2"}})
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "echo":
            send({"jsonrpc": "2.0", "id": msg_id, "result": {
                "content": [{"type": "text", "text": args.get("message", "")}],
                "isError": False,
            }})
        elif name == "fail":
            send({"jsonrpc": "2.0", "id": msg_id, "result": {
                "content": [{"type": "text", "text": "deliberate failure"}],
                "isError": True,
            }})
        else:
            send({"jsonrpc": "2.0", "id": msg_id, "error": {
                "code": -32601, "message": "unknown tool " + str(name)}})
    else:
        send({"jsonrpc": "2.0", "id": msg_id, "error": {
            "code": -32601, "message": "unknown method " + str(method)}})