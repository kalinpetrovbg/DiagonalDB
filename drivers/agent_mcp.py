"""MCP 2025-06-18 stdio tools for a single authenticated local agent."""
import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).parent / "python"))
from diagonal_agents import AgentClient, PROTOCOL, ServerError, schema

VERSION = "2025-06-18"
MAX_FRAME = 65536
def record(names):
    fields = {name: {"type": "string"} for name in names}
    for key in ("id", "tenant", "agent", "requester", "executor"):
        if key in fields:
            fields[key]["pattern"] = PROTOCOL["patterns"]["name"]
    if "revision" in fields:
        fields["revision"]["pattern"] = PROTOCOL["patterns"]["revision"]
        fields["expected"]["pattern"] = PROTOCOL["patterns"]["expected"]
        fields["rule"]["enum"] = ["exact-v1"]
        fields["status"]["enum"] = ["PENDING", "MISMATCHED", "OVERDUE", "RESOLVED", "WITHDRAWN"]
        fields["reason"]["enum"] = ["-", "DEADLINE", "FAILED", "UNKNOWN", "TYPE", "VALUE"]
    if "event" in fields:
        fields["event"]["enum"] = ["OPENED", "CHANGED", "OVERDUE", "RESOLVED"]
    return {"type": "object", "properties": fields, "required": names,
            "additionalProperties": False}


ROW = {"oneOf": [record(["tenant", "agent"]), record(PROTOCOL["fields"]),
                 record(["event", *PROTOCOL["fields"]])]}
OUTPUT = {
    "type": "object",
    "oneOf": [
        {"required": ["revision", "peers", "rows"], "additionalProperties": False,
         "properties": {
             "revision": {"type": "string", "pattern": PROTOCOL["patterns"]["revision"]},
             "peers": {"type": "integer", "minimum": 0},
             "rows": {"type": "array", "items": ROW},
         }},
        {"required": ["error"], "additionalProperties": False,
         "properties": {"error": {"type": "object", "required": ["code"],
                                   "additionalProperties": False,
                                   "properties": {"code": {"enum": PROTOCOL["errors"]}}}}},
    ],
}
TOOLS = [{"name": "agent_" + op, "description": desc, "inputSchema": schema(op),
          "outputSchema": OUTPUT} for op, (desc, _) in PROTOCOL["operations"].items()]


def tool_result(data):
    return {"content": [{"type": "text", "text": json.dumps(data, ensure_ascii=True)}],
            "structuredContent": data, "isError": "error" in data}


class Bridge:
    def __init__(self, client):
        self.client = client
        self.initialized = self.ready = self.connected = False

    def execute(self, name, args):
        try:
            if not self.connected:
                self.client.connect()
                self.connected = True
            return tool_result(self.client.request(name, **args))
        except ServerError as e:
            return tool_result({"error": {"code": e.code}})
        except (ValueError, TypeError):
            return tool_result({"error": {"code": "INVALID_ARGUMENT"}})
        except OSError:
            self.connected = False
            self.client.close()
            # A write may have succeeded. The caller must reuse the same receipt key.
            return tool_result({"error": {"code": "UNAVAILABLE"}})

    def dispatch(self, message):
        def error(code, text):
            return {**base, "error": {"code": code, "message": text}}

        base = {"jsonrpc": "2.0", "id": None}
        if (not isinstance(message, dict) or message.get("jsonrpc") != "2.0"
                or not isinstance(message.get("method"), str)):
            return error(-32600, "Invalid Request")
        method = message["method"]
        params = message.get("params", {})
        if "id" not in message:
            if method == "notifications/initialized" and self.initialized:
                self.ready = True
            return None
        if type(message["id"]) not in (str, int):
            return error(-32600, "Invalid request ID")
        base["id"] = message["id"]
        if not isinstance(params, dict):
            return error(-32602, "Expected named arguments")
        if method == "initialize":
            if (self.initialized or not isinstance(params.get("protocolVersion"), str)
                    or not isinstance(params.get("capabilities"), dict)
                    or not isinstance(params.get("clientInfo"), dict)):
                return error(-32602, "Invalid initialization")
            self.initialized = True
            data = {"protocolVersion": VERSION, "capabilities": {"tools": {}},
                    "serverInfo": {"name": "diagonaldb-agents", "version": PROTOCOL["version"]}}
        elif method == "ping":
            data = {}
        elif not self.ready:
            return error(-32600, "Initialize this session before tool use")
        elif method == "tools/list":
            data = {"tools": TOOLS}
        elif method == "tools/call":
            name = params.get("name")
            args = params.get("arguments", {})
            if not isinstance(args, dict) or name not in [t["name"] for t in TOOLS]:
                return error(-32602, "Unknown tool or invalid arguments")
            data = self.execute(name.removeprefix("agent_"), args)
        else:
            return error(-32601, "Method not found")
        return {**base, "result": data}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--credential", type=Path, required=True)
    parser.add_argument("--port", type=int, default=7655)
    opts = parser.parse_args()
    credential = opts.credential.read_text(encoding="ascii").split()
    if len(credential) != 3:
        parser.error("Provide exactly one tenant, agent and token")
    bridge = Bridge(AgentClient(*credential, port=opts.port))
    try:
        while raw := sys.stdin.buffer.readline(MAX_FRAME + 1):
            if len(raw) > MAX_FRAME or not raw.endswith(b"\n"):
                return
            try:
                reply = bridge.dispatch(json.loads(raw))
            except (json.JSONDecodeError, UnicodeError, RecursionError, ValueError):
                reply = {"jsonrpc": "2.0", "id": None,
                         "error": {"code": -32700, "message": "Parse error"}}
            if reply is not None:
                print(json.dumps(reply, ensure_ascii=True), flush=True)
    finally:
        bridge.client.close()


if __name__ == "__main__":
    main()
