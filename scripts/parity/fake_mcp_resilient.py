#!/usr/bin/env python3
"""A legacy stdio MCP server for the MCP resilience scenarios, steered through files in `--control=<dir>`: each start
appends a line to `spawns`; while `broken` exists a start prints its text to stderr and exits with 1. It lists `echo`
(answers "echo") and `crash` (prints "fatal: crashed on purpose" to stderr and exits with 3), and gives instructions."""
import json
import os
import sys

CONTROL = next(arg.split("=", 1)[1] for arg in sys.argv[1:] if arg.startswith("--control="))


def path(name):
    return os.path.join(CONTROL, name)


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main():
    with open(path("spawns"), "a") as f:
        f.write("spawn\n")
    if os.path.exists(path("broken")):
        with open(path("broken")) as f:
            sys.stderr.write(f.read() + "\n")
        sys.stderr.flush()
        sys.exit(1)
    for line in sys.stdin:
        try:
            message = json.loads(line)
        except ValueError:
            continue
        method, mid = message.get("method"), message.get("id")
        if mid is None or method is None:
            continue
        params = message.get("params") or {}
        if method == "initialize":
            result = {"protocolVersion": params.get("protocolVersion"), "capabilities": {"tools": {}},
                      "serverInfo": {"name": "fixture", "version": "1.0.0"}, "instructions": "Use the fixture."}
        elif method == "tools/list":
            result = {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
                                {"name": "crash", "description": "Crash", "inputSchema": {"type": "object"}}]}
        elif method == "tools/call" and params.get("name") == "crash":
            sys.stderr.write("fatal: crashed on purpose\n")
            sys.stderr.flush()
            os._exit(3)
        elif method == "tools/call":
            result = {"content": [{"type": "text", "text": "echo"}]}
        else:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
            continue
        send({"jsonrpc": "2.0", "id": mid, "result": result})


if __name__ == "__main__":
    main()
