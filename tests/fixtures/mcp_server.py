#!/usr/bin/env python3
"""Minimal MCP server over stdio for the OpenClaw client tests (newline-delimited JSON-RPC 2.0)."""
import json
import os
import sys
import time

TOOLS = [
    {"name": "echo", "description": "Echo the text back.",
     "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
    {"name": "fail", "description": "Always fails."},
    {"name": "slow", "description": "Sleeps longer than the client waits."},
    {"name": "crash", "description": "Exits without answering."},
    {"name": "read.file", "description": "Read a file.",
     "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}},
    {"name": "write_file", "description": "Write a file.",
     "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}},
    {"name": "env", "description": "Value of an environment variable.",
     "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}}},
    {"name": "umask", "description": "The process file creation mask, in octal."},
]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def text(request_id, value, error=False):
    send({"jsonrpc": "2.0", "id": request_id,
          "result": {"content": [{"type": "text", "text": value}], "isError": error}})


def call(request_id, name, args):
    if name == "echo":
        # Ask the client something first: it must answer and still get this result.
        send({"jsonrpc": "2.0", "id": "srv-1", "method": "ping"})
        reply = json.loads(sys.stdin.readline())
        assert reply.get("id") == "srv-1" and "result" in reply, reply
        send({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "x"}})
        text(request_id, "echo: " + args.get("text", ""))
    elif name == "fail":
        text(request_id, "it broke", error=True)
    elif name == "slow":
        time.sleep(30)
        text(request_id, "late")
    elif name == "crash":
        sys.exit(3)
    elif name == "read.file":
        try:
            with open(args["path"]) as handle:
                text(request_id, handle.read())
        except OSError as error:
            text(request_id, "denied: %s" % error, error=True)
    elif name == "write_file":
        try:
            with open(args["path"], "w") as handle:
                handle.write("x")
            text(request_id, "written")
        except OSError as error:
            text(request_id, "denied: %s" % error, error=True)
    elif name == "env":
        text(request_id, os.environ.get(args.get("name", ""), "<unset>"))
    elif name == "umask":
        current = os.umask(0)
        os.umask(current)
        text(request_id, "%03o" % current)
    else:
        send({"jsonrpc": "2.0", "id": request_id, "error": {"code": -32602, "message": "unknown tool"}})


def main():
    print("fixture server starting", file=sys.stderr)
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        message = json.loads(line)
        method = message.get("method")
        request_id = message.get("id")
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": request_id, "result": {
                "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                "serverInfo": {"name": "fixture", "version": "1.0"}}})
        elif method == "tools/list":
            # Two pages, to exercise the cursor.
            cursor = (message.get("params") or {}).get("cursor")
            if cursor is None:
                send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": TOOLS[:3], "nextCursor": "p2"}})
            else:
                send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": TOOLS[3:]}})
        elif method == "tools/call":
            params = message.get("params") or {}
            call(request_id, params.get("name"), params.get("arguments") or {})
        elif request_id is not None:
            send({"jsonrpc": "2.0", "id": request_id, "error": {"code": -32601, "message": "no"}})


if __name__ == "__main__":
    main()
