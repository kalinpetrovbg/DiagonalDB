"""Validate the supported protocol subset against two pinned upstream JSON schemas."""
import argparse
import hashlib
import json
from pathlib import Path
from urllib.request import urlopen

from jsonschema import Draft7Validator

from agent_mcp import Bridge, OUTPUT, PROTOCOL, VERSION, tool_result

A2A = ("https://raw.githubusercontent.com/a2aproject/A2A/v0.3.0/specification/json/a2a.json",
       "97d6e2435336836cd1d41dffacf83a1a97902b62b826ef14ec5704db85c95f17")
MCP = ("https://raw.githubusercontent.com/modelcontextprotocol/modelcontextprotocol/"
       "2025-06-18/schema/2025-06-18/schema.json",
       "05020a692319467847cdb1794b1306567f52860353b5ff2f2bc2b0140819305b")


def definition(source, path):
    url, digest = source
    if path:
        raw = path.read_bytes()
    else:
        with urlopen(url, timeout=30) as data:
            raw = data.read()
    if hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError(f"Unexpected upstream schema digest for {url}")
    schema = json.loads(raw)
    return lambda name, value: Draft7Validator(
        dict(schema, **{"$ref": "#/definitions/" + name})).validate(value)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--a2a", type=Path)
    parser.add_argument("--mcp", type=Path)
    options = parser.parse_args()
    task_check = definition(A2A, options.a2a)
    mcp_check = definition(MCP, options.mcp)
    tasks = json.loads(Path(__file__).with_name("agent-tasks.json").read_text())
    for task in tasks:
        task_check("Task", task)

    bridge = Bridge(None)
    startup = dict(jsonrpc="2.0", id=1, method="initialize",
                   params=dict(protocolVersion=VERSION, capabilities={},
                               clientInfo=dict(name="schema-check", version="1")))
    mcp_check("InitializeRequest", startup)
    mcp_check("InitializeResult", bridge.dispatch(startup)["result"])
    bridge.dispatch(dict(jsonrpc="2.0", method="notifications/initialized"))
    listed = bridge.dispatch(dict(jsonrpc="2.0", method="tools/list", id=2))["result"]
    mcp_check("ListToolsResult", listed)
    for tool in listed["tools"]:
        Draft7Validator.check_schema(tool["inputSchema"])
        Draft7Validator.check_schema(tool["outputSchema"])
        sample = {name: "1" for name in tool["inputSchema"]["required"]}
        if "expected" in sample:
            sample["expected"] = "i:100"
        if "outcome" in sample:
            sample["outcome"] = "FAILED"
        validator = Draft7Validator(tool["inputSchema"])
        validator.validate(sample)
        if validator.is_valid(dict(sample, reporter="another-agent")):
            raise ValueError("Reporter override accepted")
        mcp_check("CallToolRequest", dict(method="tools/call",
                                         params=dict(name=tool["name"], arguments=sample)))
    contract = dict(revision="4", id="issue-456", requester="sales", executor="inventory",
                    expected="i:100", reported="i:98", deadline="-", rule="exact-v1",
                    status="MISMATCHED", reason="VALUE")
    for data in [{"revision": "4", "peers": 0, "rows": []},
                 {"revision": "4", "peers": 1, "rows": [contract]},
                 {"revision": "4", "peers": 0, "rows": [dict(contract, event="OPENED")]},
                 {"revision": "2", "peers": 0, "rows": [dict(tenant="demo", agent="sales")]},
                 *[{"error": {"code": code}} for code in PROTOCOL["errors"]]]:
        mcp_check("CallToolResult", tool_result(data))
        Draft7Validator(OUTPUT).validate(data)
    print(f"Validated {len(tasks)} A2A tasks, {len(listed['tools'])} MCP tools and "
          f"{len(PROTOCOL['errors'])} typed errors.")


if __name__ == "__main__":
    main()
